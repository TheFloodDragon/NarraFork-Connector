use crate::{
    http::{Call, Purpose, Reply},
    lifecycle::lock,
    Endpoint, NetError, PermissionDecision, Server,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    future::Future,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use url::Url;
use zeroize::Zeroizing;

const AUTH_LIMIT: usize = 32 * 1024;
fn alphabet(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}
fn valid_bearer(s: &str) -> bool {
    if s.len() > 4096 {
        return false;
    }
    if let Some(v) = s.strip_prefix("nfs_") {
        return !v.is_empty() && v.bytes().all(alphabet);
    }
    let mut p = s.split('.');
    (0..3).all(|_| {
        p.next()
            .is_some_and(|x| !x.is_empty() && x.bytes().all(alphabet))
    }) && p.next().is_none()
}
pub(super) fn valid_subject(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(alphabet)
}
macro_rules! secret {
    ($name:ident,$check:expr) => {
        pub struct $name(Zeroizing<String>);
        impl $name {
            pub fn new(value: String) -> Result<Self, NetError> {
                let value = Zeroizing::new(value);
                if !($check)(value.as_str()) {
                    return Err(NetError::InvalidInput);
                }
                Ok(Self(value))
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "([redacted])"))
            }
        }
    };
}
secret!(SessionToken, valid_bearer);
secret!(Password, |s: &str| !s.is_empty()
    && s.encode_utf16().take(129).count() <= 128);
secret!(VerificationCode, |s: &str| !s.is_empty()
    && s.len() <= 20
    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
impl SessionToken {
    pub(crate) fn wire(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub version: String,
    pub commit: Option<String>,
    pub has_users: bool,
    pub registration_open: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified(pub(super) String);
impl Verified {
    pub fn subject(&self) -> &str {
        &self.0
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MfaMethod {
    Totp,
    BackupCode,
}
#[derive(Clone)]
pub struct MfaChallenge {
    marker: Arc<()>,
    totp: bool,
    backup: bool,
    passkey: bool,
}
impl MfaChallenge {
    pub fn supports(&self, method: MfaMethod) -> bool {
        match method {
            MfaMethod::Totp => self.totp,
            MfaMethod::BackupCode => self.backup,
        }
    }
    pub fn offers_passkey(&self) -> bool {
        self.passkey
    }
}
impl fmt::Debug for MfaChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MfaChallenge([local handle])")
    }
}
pub(super) struct ChallengeState {
    handle: MfaChallenge,
    value: Zeroizing<String>,
}
#[derive(Debug, Clone)]
pub enum AuthOutcome {
    Verified(Verified),
    Mfa(MfaChallenge),
    OpenSite,
}

// Match overlapping calls by the actual in-memory input, not a public account label or a guessable
// digest. MFA proofs are single-use; a second verifier never joins a different code's result.
enum Key {
    Verify(Arc<SessionToken>),
    Login(String, Arc<Password>),
    Mfa,
}
impl Key {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Verify(a), Self::Verify(b)) => a.wire() == b.wire(),
            (Self::Login(u, a), Self::Login(v, b)) => u == v && *a.0 == *b.0,
            _ => false,
        }
    }
}
type Outcome = Result<AuthOutcome, NetError>;
struct Flight {
    key: Key,
    result: watch::Sender<Option<Outcome>>,
}
#[derive(Default)]
pub(super) struct AuthGate(Mutex<Option<Arc<Flight>>>);
struct Leader<'a> {
    gate: &'a AuthGate,
    flight: Arc<Flight>,
}
impl Drop for Leader<'_> {
    fn drop(&mut self) {
        let mut guard = lock(&self.gate.0);
        if self.flight.result.borrow().is_none() {
            self.flight
                .result
                .send_replace(Some(Err(NetError::Cancelled)));
        }
        if guard.as_ref().is_some_and(|x| Arc::ptr_eq(x, &self.flight)) {
            *guard = None;
        }
    }
}
impl AuthGate {
    async fn run(&self, key: Key, run: impl Future<Output = Outcome>) -> Outcome {
        let (flight, leader) = {
            let mut g = lock(&self.0);
            if let Some(f) = g.as_ref() {
                if !f.key.same(&key) {
                    return Err(NetError::Busy);
                }
                (f.clone(), false)
            } else {
                let f = Arc::new(Flight {
                    key,
                    result: watch::channel(None).0,
                });
                *g = Some(f.clone());
                (f, true)
            }
        };
        if leader {
            let _guard = Leader {
                gate: self,
                flight: flight.clone(),
            };
            let result = run.await;
            flight.result.send_replace(Some(result.clone()));
            result
        } else {
            let mut rx = flight.result.subscribe();
            let borrowed = rx
                .wait_for(Option::is_some)
                .await
                .map_err(|_| NetError::Cancelled)?;
            borrowed.as_ref().cloned().ok_or(NetError::Cancelled)?
        }
    }
}
#[derive(Deserialize)]
struct Health {
    status: String,
    version: String,
    commit: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    has_users: bool,
    registration_open: bool,
}
#[derive(Deserialize)]
struct Me {
    id: String,
}
// The login result's user/role is intentionally ignored. Only the authenticated /me establishes identity.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginResponse {
    token: Option<String>,
    mfa_required: Option<bool>,
    mfa_token: Option<String>,
    methods: Option<Vec<String>>,
}
#[derive(Serialize)]
struct LoginWire<'a> {
    username: &'a str,
    password: &'a str,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MfaWire<'a> {
    mfa_token: &'a str,
    method: &'static str,
    code: &'a str,
}

fn fixed(ep: &Endpoint, rel: &'static str) -> Result<Url, NetError> {
    Url::parse(ep.canonical())
        .map_err(|_| NetError::InvalidInput)?
        .join(rel)
        .map_err(|_| NetError::InvalidInput)
}
fn wire<T: Serialize>(body: &T) -> Result<Zeroizing<Vec<u8>>, NetError> {
    serde_json::to_vec(body)
        .map(Zeroizing::new)
        .map_err(|_| NetError::InvalidInput)
}
fn decode<'a, T: Deserialize<'a>>(value: &'a [u8]) -> Result<T, NetError> {
    serde_json::from_slice(value).map_err(|_| NetError::Protocol)
}
fn as_verified(outcome: AuthOutcome) -> Result<Verified, NetError> {
    if let AuthOutcome::Verified(v) = outcome {
        Ok(v)
    } else {
        Err(NetError::Protocol)
    }
}
#[derive(Serialize)]
struct EmptyDecision {}
#[derive(Deserialize)]
struct DecisionReply {
    ok: bool,
}

impl Server {
    async fn fixed_call(
        &self,
        rel: &'static str,
        purpose: Purpose<'_>,
        token: Option<&SessionToken>,
        body: Option<Zeroizing<Vec<u8>>>,
    ) -> Result<Reply, NetError> {
        self.call(Call {
            url: fixed(&self.0.ep, rel)?,
            purpose,
            token: token.map(SessionToken::wire),
            body,
            limit: AUTH_LIMIT,
            admission: None,
        })
        .await
    }
    pub fn permits_permission_decisions(&self) -> bool {
        self.0.ep.canonical().starts_with("https://")
    }
    /// Send one existing permission decision through a fixed first-party route.
    /// No caller-provided URL or body is accepted, and this operation is never retried.
    pub async fn decide_permission(
        &self,
        request: &crate::ResourceId,
        decision: PermissionDecision,
        still_allowed: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), NetError> {
        if !self.permits_permission_decisions() || !still_allowed() {
            return Err(NetError::PolicyDenied);
        }
        let mut url = fixed(&self.0.ep, "api/narrators/permissions/")?;
        url.path_segments_mut()
            .map_err(|_| NetError::InvalidInput)?
            .pop_if_empty()
            .push(request.as_str())
            .push(decision.verb());
        let (token, life) = self.access()?;
        let result = life
            .run(self.call_with_life(
                Call {
                    url,
                    purpose: Purpose::PermissionDecision(still_allowed),
                    token: Some(token.wire()),
                    body: Some(wire(&EmptyDecision {})?),
                    limit: AUTH_LIMIT,
                    admission: None,
                },
                &life,
            ))
            .await;
        if matches!(result, Err(NetError::Unauthorized(_))) {
            self.invalidate_current(&life);
        }
        let reply = result?;
        if !decode::<DecisionReply>(reply.data.body())?.ok {
            return Err(NetError::Protocol);
        }
        Ok(())
    }
    /// No cookies, token or client cert. Both checks must succeed on this exact selected mount.
    pub async fn probe(&self) -> Result<Probe, NetError> {
        self.0
            .life
            .run(async {
                self.0
                    .proof
                    .get_or_try_init(|| async {
                        let h = self
                            .fixed_call("api/health", Purpose::Public, None, None)
                            .await?;
                        let health: Health = decode(h.data.body())?;
                        if health.status != "ok" {
                            return Err(NetError::ServiceUnavailable);
                        }
                        if health.version.is_empty()
                            || health.version.len() > 128
                            || !health
                                .version
                                .bytes()
                                .all(|b| alphabet(b) || b".+".contains(&b))
                            || health.commit.as_ref().is_some_and(|v| {
                                v.len() > 64 || !v.bytes().all(|b| b.is_ascii_hexdigit())
                            })
                        {
                            return Err(NetError::Protocol);
                        }
                        let s = self
                            .fixed_call("api/auth/status", Purpose::Public, None, None)
                            .await?;
                        let status: Status = decode(s.data.body())?;
                        Ok(Probe {
                            version: health.version,
                            commit: health.commit,
                            has_users: status.has_users,
                            registration_open: status.registration_open,
                        })
                    })
                    .await
                    .cloned()
            })
            .await
    }
    fn ready(&self) -> Result<(), NetError> {
        self.0.life.check()?;
        self.0
            .proof
            .get()
            .map(|_| ())
            .ok_or(NetError::RequiresProbe)
    }
    /// Call immediately on an identity-invalidating host/server signal. The candidate is retained only
    /// for the fixed /me check. In-flight reads and the socket lose authorization synchronously.
    pub fn require_revalidation(&self) {
        // A previously sent authorization decision cannot restore a session after this signal.
        if lock(&self.0.auth.0).is_some() {
            self.disconnect();
        } else {
            self.invalidate();
        }
    }
    pub async fn restore(&self, token: SessionToken) -> Result<Verified, NetError> {
        self.verify(Arc::new(token)).await
    }
    pub async fn verify_current(&self) -> Result<Verified, NetError> {
        self.ready()?;
        let token = lock(&self.0.state)
            .token
            .clone()
            .ok_or(NetError::NotVerified)?;
        self.verify(token).await
    }
    async fn verify(&self, token: Arc<SessionToken>) -> Result<Verified, NetError> {
        self.ready()?;
        self.0
            .life
            .run(self.0.auth.run(Key::Verify(token.clone()), async {
                // Verification is a new authority decision. Never keep the prior account visible through a failure.
                self.invalidate();
                let v = self.confirm(token).await?;
                Ok(AuthOutcome::Verified(v))
            }))
            .await
            .and_then(as_verified)
    }
    async fn subject_of(
        &self,
        token: &SessionToken,
    ) -> Result<(String, Option<SessionToken>), NetError> {
        let me = self
            .fixed_call("api/auth/me", Purpose::Me, Some(token), None)
            .await?;
        let me_id: Me = decode(me.data.body())?;
        if !valid_subject(&me_id.id) {
            return Err(NetError::Protocol);
        }
        if self.expected().is_some_and(|bound| bound != me_id.id) {
            self.disconnect();
            return Err(NetError::AccountMismatch);
        }
        Ok((me_id.id, me.renewal))
    }
    async fn confirm(&self, mut token: Arc<SessionToken>) -> Result<Verified, NetError> {
        let (subject, renewal) = self.subject_of(&token).await?;
        if let Some(new) = renewal.filter(|r| r.wire() != token.wire()) {
            let (confirmed, _) = self.subject_of(&new).await?;
            if confirmed != subject {
                self.disconnect();
                return Err(NetError::AccountMismatch);
            }
            token = Arc::new(new);
        }
        self.publish(subject, token)
    }
    /// Only call on an explicit native user gesture. There is no unattended password/OTP retry API.
    pub async fn login(&self, username: &str, password: Password) -> Result<AuthOutcome, NetError> {
        self.ready()?;
        if username.is_empty()
            || username.encode_utf16().take(51).count() > 50
            || username.chars().any(char::is_control)
        {
            return Err(NetError::InvalidInput);
        }
        let password = Arc::new(password);
        self.0
            .life
            .run(
                self.0
                    .auth
                    .run(Key::Login(username.to_owned(), password.clone()), async {
                        if lock(&self.0.state).authorized.is_some() {
                            return Err(NetError::Busy);
                        }
                        self.invalidate();
                        let body = wire(&LoginWire {
                            username,
                            password: &password.0,
                        })?;
                        let reply = self
                            .fixed_call("api/auth/login", Purpose::Login, None, Some(body))
                            .await?;
                        self.login_result(reply, true).await
                    }),
            )
            .await
    }
    async fn login_result(
        &self,
        reply: Reply,
        may_challenge: bool,
    ) -> Result<AuthOutcome, NetError> {
        let response: LoginResponse = decode(reply.data.body())?;
        match (
            response.token.map(Zeroizing::new),
            response.mfa_required,
            response.mfa_token.map(Zeroizing::new),
            response.methods,
        ) {
            (Some(t), None | Some(false), None, None) => {
                if !valid_bearer(&t) {
                    return Err(NetError::Protocol);
                }
                let token = Arc::new(SessionToken(t));
                self.confirm(token).await.map(AuthOutcome::Verified)
            }
            (None, Some(true), Some(value), Some(methods)) if may_challenge => {
                if value.is_empty()
                    || value.len() > 4096
                    || !value.bytes().all(|b| b.is_ascii_graphic())
                    || methods.is_empty()
                    || methods.len() > 8
                {
                    return Err(NetError::Protocol);
                }
                let handle = MfaChallenge {
                    marker: Arc::new(()),
                    totp: methods.iter().any(|m| m == "totp"),
                    backup: methods.iter().any(|m| m == "backup_code"),
                    passkey: methods.iter().any(|m| m == "passkey"),
                };
                if !handle.totp && !handle.backup {
                    return Ok(AuthOutcome::OpenSite);
                }
                let mut s = lock(&self.0.state);
                self.0.life.check()?;
                s.challenge = Some(ChallengeState {
                    handle: handle.clone(),
                    value,
                });
                Ok(AuthOutcome::Mfa(handle))
            }
            _ => Err(NetError::Protocol),
        }
    }
    pub async fn verify_mfa(
        &self,
        challenge: MfaChallenge,
        method: MfaMethod,
        code: VerificationCode,
    ) -> Result<Verified, NetError> {
        self.ready()?;
        if !challenge.supports(method)
            || match method {
                MfaMethod::Totp => code.0.len() != 6 || !code.0.bytes().all(|b| b.is_ascii_digit()),
                MfaMethod::BackupCode => code.0.len() < 8,
            }
        {
            return Err(NetError::InvalidInput);
        }
        self.0
            .life
            .run(self.0.auth.run(Key::Mfa, async {
                let secret = {
                    let mut s = lock(&self.0.state);
                    self.0.life.check()?;
                    if !s
                        .challenge
                        .as_ref()
                        .is_some_and(|r| Arc::ptr_eq(&r.handle.marker, &challenge.marker))
                    {
                        return Err(NetError::Cancelled);
                    }
                    s.challenge.take().ok_or(NetError::Cancelled)?.value
                };
                let body = wire(&MfaWire {
                    mfa_token: &secret,
                    method: match method {
                        MfaMethod::Totp => "totp",
                        MfaMethod::BackupCode => "backup_code",
                    },
                    code: &code.0,
                })?;
                let reply = self
                    .fixed_call("api/auth/mfa/verify", Purpose::Mfa, None, Some(body))
                    .await?;
                self.login_result(reply, false).await
            }))
            .await
            .and_then(as_verified)
    }
}
