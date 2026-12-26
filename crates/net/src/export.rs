//! User-initiated data export only. The server remains the administrator authority; this
//! client never infers an admin role, changes providers, or exposes a grant through JSON.
use crate::{
    download::{DownloadKind, Ticket},
    http::{Call, Purpose, ReadReply},
    Endpoint, Lifetime, NetError, Server, SessionToken,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use url::Url;
use zeroize::Zeroizing;

const LIMIT: usize = 16 * 1024;
const PROVIDERS_PURPOSE: &str = "storage.export.providers";
const MAX_SAFE: u64 = (1 << 53) - 1;
type Admission = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ExportSelection {
    pub requests: bool,
    pub sessions: bool,
    pub providers: bool,
}
impl ExportSelection {
    pub fn validate(self) -> Result<(), NetError> {
        if self.requests || self.sessions || self.providers {
            Ok(())
        } else {
            Err(NetError::InvalidInput)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepUpMethod {
    Totp,
    BackupCode,
}
impl StepUpMethod {
    fn wire(self) -> &'static str {
        match self {
            Self::Totp => "totp",
            Self::BackupCode => "backup_code",
        }
    }
}

/// Safe capabilities only. A passkey-only account is not downgraded to password-only.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepUpMethods {
    pub totp: bool,
    pub backup_code: bool,
    pub passkey: bool,
}
impl StepUpMethods {
    pub fn supports(self, method: StepUpMethod) -> bool {
        match method {
            StepUpMethod::Totp => self.totp,
            StepUpMethod::BackupCode => self.backup_code,
        }
    }
    pub fn has_native_method(self) -> bool {
        self.totp || self.backup_code
    }
}

/// Owned native arguments, intentionally neither Clone nor Serialize.
pub struct StepUpInput {
    method: StepUpMethod,
    password: Zeroizing<String>,
    code: Zeroizing<String>,
}
impl StepUpInput {
    pub fn new(method: StepUpMethod, password: String, code: String) -> Result<Self, NetError> {
        let password = Zeroizing::new(password);
        let code = Zeroizing::new(code);
        if password.is_empty()
            || password.encode_utf16().take(201).count() > 200
            || code.is_empty()
            || code.len() > 20
            || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || (method == StepUpMethod::Totp
                && (code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit())))
        {
            return Err(NetError::InvalidInput);
        }
        Ok(Self {
            method,
            password,
            code,
        })
    }
}
impl fmt::Debug for StepUpInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StepUpInput([redacted])")
    }
}

pub struct ExportPassphrase(Zeroizing<String>);
impl ExportPassphrase {
    pub fn new(value: String) -> Result<Self, NetError> {
        let value = Zeroizing::new(value);
        // The upstream zod limits count UTF-16 units, not UTF-8 bytes.
        if !(10..=1024).contains(&value.encode_utf16().take(1025).count()) {
            return Err(NetError::InvalidInput);
        }
        Ok(Self(value))
    }
}
impl fmt::Debug for ExportPassphrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExportPassphrase([redacted])")
    }
}

/// Returned only to the native Engine's download worker. No UI projection, persistence,
/// arbitrary URL constructor, bearer, passphrase, or step-up grant is exposed here.
pub struct ExportTarget(Zeroizing<String>);
impl ExportTarget {
    pub fn target_for_download(&self) -> &str {
        &self.0
    }

    /// The caller has just rechecked the original narrator's first-party permission.
    /// Only the closed public byte route is admitted, not a share preview or arbitrary URL.
    pub fn from_reader_share(endpoint: &Endpoint, share_id: &str) -> Result<Self, NetError> {
        if !(1..=128).contains(&share_id.len())
            || !share_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(NetError::InvalidInput);
        }
        let target = Zeroizing::new(format!("{}api/shares/{share_id}", endpoint.canonical()));
        if Ticket::parse(endpoint.canonical(), &target)
            .is_none_or(|t| t.kind() != DownloadKind::Share)
        {
            return Err(NetError::InvalidInput);
        }
        Ok(Self(target))
    }
}
impl fmt::Debug for ExportTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExportTarget([native-only])")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportError {
    Network(NetError),
    InvalidSelection,
    StepUpRequired,
    SecondFactorRequired,
    NativeMethodUnavailable,
    StepUpRejected,
    GrantExpired,
}
impl From<NetError> for ExportError {
    fn from(value: NetError) -> Self {
        Self::Network(value)
    }
}

#[derive(Serialize)]
struct StepUpWire<'a> {
    purpose: &'static str,
    password: &'a str,
    method: &'static str,
    code: &'a str,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TicketWire<'a> {
    requests: bool,
    sessions: bool,
    providers: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    step_up_token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    passphrase: Option<&'a str>,
}
fn step_up_body(input: &StepUpInput) -> Result<Zeroizing<Vec<u8>>, NetError> {
    serde_json::to_vec(&StepUpWire {
        purpose: PROVIDERS_PURPOSE,
        password: &input.password,
        method: input.method.wire(),
        code: &input.code,
    })
    .map(Zeroizing::new)
    .map_err(|_| NetError::InvalidInput)
}
fn ticket_body(
    selection: ExportSelection,
    token: Option<&str>,
    passphrase: Option<&ExportPassphrase>,
) -> Result<Zeroizing<Vec<u8>>, NetError> {
    serde_json::to_vec(&TicketWire {
        requests: selection.requests,
        sessions: selection.sessions,
        providers: selection.providers,
        step_up_token: token,
        passphrase: passphrase.map(|p| p.0.as_str()),
    })
    .map(Zeroizing::new)
    .map_err(|_| NetError::InvalidInput)
}
fn fixed(endpoint: &Endpoint, path: &'static str) -> Result<Url, NetError> {
    Url::parse(endpoint.canonical())
        .and_then(|url| url.join(path))
        .map_err(|_| NetError::InvalidInput)
}
fn wire_token(s: &str) -> bool {
    (16..=512).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn wall_millis() -> Result<u64, ExportError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .ok_or(ExportError::GrantExpired)
}

impl Server {
    // The native host owns any cleartext warning/consent. Preserve its selected
    // HTTP or HTTPS endpoint exactly; transport failure never changes scheme or mount.
    async fn export_call(
        &self,
        token: &SessionToken,
        life: &Lifetime,
        path: &'static str,
        purpose: Purpose<'_>,
        body: Option<Zeroizing<Vec<u8>>>,
        admission: Admission,
    ) -> Result<ReadReply, NetError> {
        let result = life
            .run(self.call_with_life(
                Call {
                    url: fixed(&self.0.ep, path)?,
                    purpose,
                    token: Some(token.wire()),
                    body,
                    limit: LIMIT,
                    admission: Some(admission.clone()),
                },
                life,
            ))
            .await;
        if matches!(result, Err(NetError::Unauthorized(reason)) if reason != crate::AuthFailure::ChallengeRejected)
        {
            self.invalidate_current(life);
        }
        let response = result?;
        life.check()?;
        if !admission() {
            return Err(NetError::PolicyDenied);
        }
        Ok(response.data)
    }
    async fn export_methods_with(
        &self,
        token: &SessionToken,
        life: &Lifetime,
        admission: Admission,
    ) -> Result<StepUpMethods, NetError> {
        #[derive(Deserialize)]
        struct Methods<'a> {
            #[serde(borrow)]
            methods: Vec<&'a str>,
        }
        let reply = self
            .export_call(
                token,
                life,
                "api/auth/step-up/methods",
                Purpose::ExportMethods,
                None,
                admission,
            )
            .await?;
        let methods: Methods<'_> =
            serde_json::from_slice(reply.body()).map_err(|_| NetError::Protocol)?;
        if methods.methods.len() > 3 {
            return Err(NetError::Protocol);
        }
        let mut out = StepUpMethods::default();
        for method in methods.methods {
            let field = match method {
                "totp" => &mut out.totp,
                "backup_code" => &mut out.backup_code,
                "passkey" => &mut out.passkey,
                _ => return Err(NetError::Protocol),
            };
            if std::mem::replace(field, true) {
                return Err(NetError::Protocol);
            }
        }
        Ok(out)
    }
    pub async fn export_methods(&self, admission: Admission) -> Result<StepUpMethods, NetError> {
        let (token, life) = self.access()?;
        self.export_methods_with(&token, &life, admission).await
    }

    /// A single explicit native action, never retried. The authenticated server's
    /// `/storage/export/ticket` still runs requireAdmin and spends the purpose-bound grant.
    pub async fn prepare_export(
        &self,
        selection: ExportSelection,
        input: Option<StepUpInput>,
        passphrase: Option<ExportPassphrase>,
        admission: Admission,
    ) -> Result<ExportTarget, ExportError> {
        selection
            .validate()
            .map_err(|_| ExportError::InvalidSelection)?;
        if selection.providers != input.is_some() || selection.providers != passphrase.is_some() {
            return Err(ExportError::StepUpRequired);
        }
        let (token, life) = self.access()?;
        let grant = if let Some(input) = input {
            let methods = self
                .export_methods_with(&token, &life, admission.clone())
                .await?;
            if !methods.totp && !methods.backup_code && !methods.passkey {
                return Err(ExportError::SecondFactorRequired);
            }
            if !methods.supports(input.method) {
                return Err(ExportError::NativeMethodUnavailable);
            }
            let reply = self
                .export_call(
                    &token,
                    &life,
                    "api/auth/step-up",
                    Purpose::ExportStepUp,
                    Some(step_up_body(&input)?),
                    admission.clone(),
                )
                .await
                .map_err(|error| match error {
                    NetError::Unauthorized(crate::AuthFailure::ChallengeRejected) => {
                        ExportError::StepUpRejected
                    }
                    _ => ExportError::Network(error),
                })?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Grant<'a> {
                token: &'a str,
                expires_at: u64,
            }
            let grant: Grant<'_> =
                serde_json::from_slice(reply.body()).map_err(|_| NetError::Protocol)?;
            if !wire_token(grant.token)
                || !grant.token.starts_with("nfsu_")
                || grant.expires_at > MAX_SAFE
            {
                return Err(NetError::Protocol.into());
            }
            let now = wall_millis()?;
            if grant.expires_at <= now {
                return Err(ExportError::GrantExpired);
            }
            // Never retain a grant. It is spent immediately by the next fixed POST on this lifetime.
            Some((Zeroizing::new(grant.token.to_owned()), grant.expires_at))
        } else {
            None
        };
        life.check()?;
        if grant
            .as_ref()
            .is_some_and(|(_, until)| wall_millis().is_ok_and(|now| now >= *until))
        {
            return Err(ExportError::GrantExpired);
        }
        let body = ticket_body(
            selection,
            grant.as_ref().map(|(g, _)| g.as_str()),
            passphrase.as_ref(),
        )?;
        let reply = self
            .export_call(
                &token,
                &life,
                "api/storage/export/ticket",
                Purpose::ExportTicket,
                Some(body),
                admission,
            )
            .await
            .map_err(|error| match error {
                NetError::Unauthorized(crate::AuthFailure::ChallengeRejected) => {
                    ExportError::StepUpRequired
                }
                _ => ExportError::Network(error),
            })?;
        #[derive(Deserialize)]
        struct Issued<'a> {
            ticket: &'a str,
        }
        let issued: Issued<'_> =
            serde_json::from_slice(reply.body()).map_err(|_| NetError::Protocol)?;
        if !wire_token(issued.ticket) {
            return Err(NetError::Protocol.into());
        }
        let target = Zeroizing::new(format!(
            "{}api/storage/export/download?ticket={}",
            self.0.ep.canonical(),
            issued.ticket
        ));
        if Ticket::parse(self.0.ep.canonical(), &target)
            .is_none_or(|t| t.kind() != DownloadKind::ExportTicket)
        {
            return Err(NetError::Protocol.into());
        }
        life.check()?;
        Ok(ExportTarget(target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fixtures::SyntheticReply, Network};
    use serde_json::json;
    use std::time::Duration;

    const URL: &str = "https://connector-fixture.invalid/mount/";
    const TICKET: &str = "synthetic_export_ticket_123";
    fn reply(method: &str, path: &str, status: u16, body: serde_json::Value) -> SyntheticReply {
        SyntheticReply::json(method, &format!("/mount/{path}"), status, &body.to_string()).unwrap()
    }
    async fn server(tail: Vec<SyntheticReply>) -> (Network, Server) {
        server_at(URL, tail).await
    }
    async fn server_at(url: &str, tail: Vec<SyntheticReply>) -> (Network, Server) {
        let mut script = vec![
            reply(
                "GET",
                "api/health",
                200,
                json!({"status":"ok","version":"fixture"}),
            ),
            reply(
                "GET",
                "api/auth/status",
                200,
                json!({"hasUsers":true,"registrationOpen":false}),
            ),
            reply("GET", "api/auth/me", 200, json!({"id":"account"})),
        ];
        script.extend(tail);
        let net = Network::scripted_fixture(script).unwrap();
        let s = net.select(Endpoint::parse(url).unwrap(), None).unwrap();
        s.probe().await.unwrap();
        s.restore(SessionToken::new("nfs_fixture".into()).unwrap())
            .await
            .unwrap();
        (net, s)
    }
    fn selection(providers: bool) -> ExportSelection {
        ExportSelection {
            requests: true,
            sessions: false,
            providers,
        }
    }
    fn input() -> StepUpInput {
        StepUpInput::new(
            StepUpMethod::Totp,
            "fixture-password".into(),
            "123456".into(),
        )
        .unwrap()
    }
    fn passphrase() -> ExportPassphrase {
        ExportPassphrase::new("fixture-passphrase".into()).unwrap()
    }
    #[test]
    fn secrets_have_no_json_projection_and_go_only_in_fixed_post_bodies() {
        let credentials = input();
        let seal = passphrase();
        assert_eq!(format!("{credentials:?}"), "StepUpInput([redacted])");
        assert_eq!(format!("{seal:?}"), "ExportPassphrase([redacted])");
        let step: serde_json::Value =
            serde_json::from_slice(&step_up_body(&credentials).unwrap()).unwrap();
        assert_eq!(
            step,
            json!({"purpose":"storage.export.providers", "password":"fixture-password", "method":"totp", "code":"123456"})
        );
        let post: serde_json::Value = serde_json::from_slice(
            &ticket_body(selection(true), Some("nfsu_fixture_grant"), Some(&seal)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            post,
            json!({"requests":true,"sessions":false,"providers":true,"stepUpToken":"nfsu_fixture_grant","passphrase":"fixture-passphrase"})
        );
        assert!(
            !fixed(&Endpoint::parse(URL).unwrap(), "api/storage/export/ticket")
                .unwrap()
                .as_str()
                .contains('?')
        );
        assert!(ExportPassphrase::new("short".into()).is_err());
        assert!(StepUpInput::new(StepUpMethod::Totp, "pwd".into(), "123abc".into()).is_err());
        assert!(selection(false).validate().is_ok());
        assert!(ExportSelection {
            requests: false,
            sessions: false,
            providers: false
        }
        .validate()
        .is_err());
    }
    #[tokio::test]
    async fn synthetic_selection_and_providers_flow_never_returns_a_grant() {
        let (net, s) = server(vec![reply(
            "POST",
            "api/storage/export/ticket",
            200,
            json!({"ticket":TICKET}),
        )])
        .await;
        let target = s
            .prepare_export(selection(false), None, None, Arc::new(|| true))
            .await
            .unwrap();
        assert_eq!(
            target.target_for_download(),
            format!("{URL}api/storage/export/download?ticket={TICKET}")
        );
        assert!(!format!("{target:?}").contains(TICKET));
        drop(net);
        let (_net, s) = server(vec![
            reply("GET", "api/auth/step-up/methods", 200, json!({"methods":["totp","backup_code"]})),
            reply("POST", "api/auth/step-up", 200, json!({"token":"nfsu_fixture_grant_123", "expiresAt":wall_millis().unwrap()+Duration::from_secs(60).as_millis() as u64})),
            reply("POST", "api/storage/export/ticket", 200, json!({"ticket":TICKET})),
        ]).await;
        let target = s
            .prepare_export(
                selection(true),
                Some(input()),
                Some(passphrase()),
                Arc::new(|| true),
            )
            .await
            .unwrap();
        assert!(!target.target_for_download().contains("nfsu_"));
        assert!(!target.target_for_download().contains("fixture-passphrase"));
    }
    #[tokio::test]
    async fn forbidden_missing_factor_passkey_only_and_expired_grant_are_explicit() {
        let (_net, s) = server(vec![reply(
            "POST",
            "api/storage/export/ticket",
            403,
            json!({}),
        )])
        .await;
        assert!(matches!(
            s.prepare_export(selection(false), None, None, Arc::new(|| true))
                .await,
            Err(ExportError::Network(NetError::Forbidden))
        ));
        for (methods, error) in [
            (json!([]), ExportError::SecondFactorRequired),
            (json!(["passkey"]), ExportError::NativeMethodUnavailable),
        ] {
            let (_net, s) = server(vec![reply(
                "GET",
                "api/auth/step-up/methods",
                200,
                json!({"methods":methods}),
            )])
            .await;
            assert!(
                matches!(s.prepare_export(selection(true), Some(input()), Some(passphrase()), Arc::new(|| true)).await, Err(e) if e == error)
            );
        }
        let (_net, s) = server(vec![
            reply(
                "GET",
                "api/auth/step-up/methods",
                200,
                json!({"methods":["totp"]}),
            ),
            reply(
                "POST",
                "api/auth/step-up",
                200,
                json!({"token":"nfsu_fixture_grant_123", "expiresAt":1}),
            ),
        ])
        .await;
        assert!(matches!(
            s.prepare_export(
                selection(true),
                Some(input()),
                Some(passphrase()),
                Arc::new(|| true)
            )
            .await,
            Err(ExportError::GrantExpired)
        ));
    }
    #[tokio::test]
    async fn selected_http_mount_supports_plain_and_provider_exports_without_scheme_changes() {
        const HTTP: &str = "http://connector-fixture.invalid/mount/";
        for providers in [false, true] {
            let mut script = Vec::new();
            if providers {
                script.extend([
                    reply("GET", "api/auth/step-up/methods", 200, json!({"methods":["totp"]})),
                    reply("POST", "api/auth/step-up", 200,
                        json!({"token":"nfsu_fixture_http_grant", "expiresAt":wall_millis().unwrap()+60_000})),
                ]);
            }
            script.push(reply(
                "POST",
                "api/storage/export/ticket",
                200,
                json!({"ticket":TICKET}),
            ));
            let (_net, s) = server_at(HTTP, script).await;
            let target = s
                .prepare_export(
                    selection(providers),
                    providers.then(input),
                    providers.then(passphrase),
                    Arc::new(|| true),
                )
                .await
                .unwrap();
            assert_eq!(s.endpoint().canonical(), HTTP);
            assert_eq!(
                target.target_for_download(),
                format!("{HTTP}api/storage/export/download?ticket={TICKET}")
            );
            assert!(!target.target_for_download().contains("nfsu_"));
        }
        // Redirects cannot silently migrate an HTTPS-selected export onto HTTP (or another mount).
        let (_net, s) = server(vec![reply(
            "POST",
            "api/storage/export/ticket",
            307,
            json!({}),
        )
        .header(
            "Location",
            "http://connector-fixture.invalid/mount/api/storage/export/ticket",
        )
        .unwrap()])
        .await;
        assert!(matches!(
            s.prepare_export(selection(false), None, None, Arc::new(|| true))
                .await,
            Err(ExportError::Network(NetError::Redirect))
        ));
        assert_eq!(s.endpoint().canonical(), URL);
        assert!(s.is_disconnected());
    }
    #[tokio::test]
    async fn cancellation_and_closed_ticket_parser_do_not_fall_back() {
        let (_net, s) = server(vec![]).await;
        assert!(matches!(
            s.prepare_export(selection(false), None, None, Arc::new(|| false))
                .await,
            Err(ExportError::Network(NetError::PolicyDenied))
        ));
        for ticket in [
            "",
            "https://other.invalid/",
            "safe_ticket_123456?extra=1",
            "safe_ticket_123456#fragment",
        ] {
            let (_net, s) = server(vec![reply(
                "POST",
                "api/storage/export/ticket",
                200,
                json!({"ticket":ticket}),
            )])
            .await;
            assert!(matches!(
                s.prepare_export(selection(false), None, None, Arc::new(|| true))
                    .await,
                Err(ExportError::Network(NetError::Protocol))
            ));
        }
        let ep = Endpoint::parse(URL).unwrap();
        assert!(ExportTarget::from_reader_share(&ep, "fixture-share").is_ok());
        for share in ["../share", "id/preview", "id?token=x", "id#x"] {
            assert!(ExportTarget::from_reader_share(&ep, share).is_err());
        }
    }
}
