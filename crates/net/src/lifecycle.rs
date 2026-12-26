use crate::{
    auth::{valid_subject, AuthGate, ChallengeState},
    http::{self, Call, Dialer, Purpose},
    routes::{attention_decision_url, AttentionId},
    ws, Endpoint, NetError, Probe, ReadReply, ReadRoute, SessionToken,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, Weak,
    },
    time::Duration,
};
use tokio::sync::{watch, OnceCell, Semaphore};
use tokio::time::Instant;
use zeroize::Zeroizing;

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
pub(crate) struct Lifetime(watch::Sender<bool>);
impl Lifetime {
    pub(crate) fn new() -> Self {
        Self(watch::channel(false).0)
    }
    pub(crate) fn cancel(&self) {
        self.0.send_replace(true);
    }
    pub(crate) fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }
    pub(crate) async fn cancelled(&self) {
        let mut r = self.0.subscribe();
        let _ = r.wait_for(|v| *v).await;
    }
    pub(super) fn check(&self) -> Result<(), NetError> {
        if self.is_cancelled() {
            Err(NetError::Cancelled)
        } else {
            Ok(())
        }
    }
    pub(super) async fn run<T>(
        &self,
        f: impl Future<Output = Result<T, NetError>>,
    ) -> Result<T, NetError> {
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(NetError::Cancelled),
            res = f => {
                // These failures intentionally stopped this lifetime. Preserve their safe diagnostic,
                // but never publish successful data from a cancelled or superseded scope.
                if !matches!(&res, Err(NetError::Tls | NetError::Redirect | NetError::AccountMismatch)) { self.check()?; }
                res
            }
        }
    }
}

#[derive(Default)]
struct Backoff {
    blocked: Option<(Instant, Duration)>,
    failures: u32,
}
impl Backoff {
    fn remaining(&self) -> Option<u64> {
        let (start, delay) = self.blocked?;
        let d = delay.saturating_sub(start.elapsed());
        (!d.is_zero()).then(|| d.as_secs().saturating_add(u64::from(d.subsec_nanos() != 0)))
    }
    fn check(&self) -> Result<(), NetError> {
        match self.remaining() {
            Some(n) => Err(NetError::RateLimited {
                retry_after_secs: n,
            }),
            None => Ok(()),
        }
    }
    fn fail(&mut self, e: NetError) {
        let delay = match e {
            NetError::RateLimited {
                retry_after_secs: n,
            } => Duration::from_secs(n.max(1)),
            NetError::ServiceUnavailable | NetError::Timeout | NetError::Offline => {
                let base = 500u64 << self.failures.min(6);
                self.failures = self.failures.saturating_add(1);
                let mut rand = [0; 2];
                let _ = getrandom::fill(&mut rand);
                Duration::from_millis(base + u64::from(u16::from_ne_bytes(rand)) % base)
            }
            _ => return,
        };
        if self
            .blocked
            .is_none_or(|(t, d)| d.saturating_sub(t.elapsed()) < delay)
        {
            self.blocked = Some((Instant::now(), delay));
        }
    }
    fn ok(&mut self) {
        if self.remaining().is_none() {
            *self = Self::default();
        }
    }
}

#[derive(Default)]
struct Shared {
    bound: Mutex<Option<String>>,
    socket: AtomicBool,
    backoff: Mutex<Backoff>,
}
/// The physical socket owns this until its IO has been dropped, even across a quick reconnect.
pub(crate) struct SocketSlot {
    shared: Arc<Shared>,
    server: Weak<Inner>,
    authorized: Lifetime,
    marker: Arc<()>,
}
impl SocketSlot {
    pub(crate) fn failed(&self, e: NetError) {
        lock(&self.shared.backoff).fail(e);
        if matches!(e, NetError::RequiresProbe | NetError::Unauthorized(_)) {
            if let Some(i) = self.server.upgrade() {
                let mut s = lock(&i.state);
                if !i.life.is_cancelled()
                    && s.authorized
                        .as_ref()
                        .is_some_and(|l| l.0.same_channel(&self.authorized.0))
                {
                    s.ws_probe = Some(self.marker.clone());
                    if let Some(l) = s.authorized.take() {
                        l.cancel();
                    }
                    i.pool.clear();
                }
            }
        }
    }
    pub(crate) fn probe_notice(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let server = self.server.clone();
        let marker = self.marker.clone();
        move || {
            server.upgrade().is_some_and(|i| {
                let s = lock(&i.state);
                !i.life.is_cancelled()
                    && s.ws_probe.as_ref().is_some_and(|m| Arc::ptr_eq(m, &marker))
            })
        }
    }
}
impl Drop for SocketSlot {
    fn drop(&mut self) {
        self.shared.socket.store(false, Ordering::Release);
    }
}
struct Entry {
    shared: Arc<Shared>,
    current: Weak<Inner>,
}

/// Keep one registry per trusted application process. Selection itself has zero network traffic.
pub struct Network {
    entries: Mutex<HashMap<String, Entry>>,
    dialer: Arc<dyn Dialer>,
}
impl Default for Network {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            dialer: Arc::new(crate::proxy::Platform::default()),
        }
    }
}
impl Network {
    /// Select one immutable process-wide route. Proxy failures never fall back to direct traffic.
    pub fn with_proxy(config: crate::ProxyConfig) -> Result<Self, NetError> {
        Self::with_proxy_credentials(config, None)
    }

    pub fn with_proxy_credentials(
        config: crate::ProxyConfig,
        credentials: Option<crate::ProxyCredentials>,
    ) -> Result<Self, NetError> {
        Ok(Self {
            entries: Mutex::default(),
            dialer: Arc::new(crate::proxy::Platform::with_credentials(
                config,
                credentials,
            )?),
        })
    }

    /// A saved authenticated route with unreadable credentials remains offline until restart.
    pub fn with_unavailable_proxy_credentials() -> Self {
        Self {
            entries: Mutex::default(),
            dialer: Arc::new(crate::proxy::UnavailableCredentials),
        }
    }
    #[cfg(any(test, all(debug_assertions, feature = "test-fixtures")))]
    pub(super) fn synthetic(dialer: Arc<dyn Dialer>) -> Self {
        Self {
            entries: Mutex::default(),
            dialer,
        }
    }
    pub fn select(&self, ep: Endpoint, expected_subject: Option<&str>) -> Result<Server, NetError> {
        if expected_subject.is_some_and(|s| !valid_subject(s)) {
            return Err(NetError::InvalidInput);
        }
        let mut entries = lock(&self.entries);
        entries.retain(|_, e| {
            e.current.strong_count() != 0
                || e.shared.socket.load(Ordering::Acquire)
                || lock(&e.shared.bound).is_some()
                || lock(&e.shared.backoff).remaining().is_some()
        });
        if !entries.contains_key(ep.canonical()) && entries.len() >= 256 {
            return Err(NetError::Limit);
        }
        let e = entries
            .entry(ep.canonical().to_owned())
            .or_insert_with(|| Entry {
                shared: Arc::default(),
                current: Weak::new(),
            });
        {
            let mut binding = lock(&e.shared.bound);
            if let Some(want) = expected_subject {
                if binding.as_deref().is_some_and(|b| b != want) {
                    return Err(NetError::AccountMismatch);
                }
                if binding.is_none() {
                    *binding = Some(want.into());
                }
            }
        }
        if let Some(old) = e.current.upgrade() {
            if !old.life.is_cancelled() {
                return Ok(Server(old));
            }
        }
        let inner = Arc::new(Inner {
            ep,
            shared: e.shared.clone(),
            dialer: self.dialer.clone(),
            life: Lifetime::new(),
            state: Mutex::new(State::default()),
            proof: OnceCell::new(),
            auth: AuthGate::default(),
            http: Semaphore::new(2),
            pool: crate::pool::Pool::default(),
        });
        e.current = Arc::downgrade(&inner);
        Ok(Server(inner))
    }
    /// Only after an explicit local logout/removal and durable epoch/vault cleanup. Does not send HTTP.
    pub fn forget_binding(&self, ep: &Endpoint) {
        let mut entries = lock(&self.entries);
        if let Some(e) = entries.get_mut(ep.canonical()) {
            if let Some(i) = e.current.upgrade() {
                i.stop();
            }
            *lock(&e.shared.bound) = None;
        }
    }
}
impl Drop for Network {
    fn drop(&mut self) {
        for e in lock(&self.entries).values() {
            if let Some(i) = e.current.upgrade() {
                i.stop();
            }
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    pub token: Option<Arc<SessionToken>>,
    pub subject: Option<String>,
    pub authorized: Option<Lifetime>,
    ws_probe: Option<Arc<()>>,
    pub challenge: Option<ChallengeState>,
}
pub(super) struct Inner {
    pub ep: Endpoint,
    shared: Arc<Shared>,
    dialer: Arc<dyn Dialer>,
    pub life: Lifetime,
    pub state: Mutex<State>,
    pub proof: OnceCell<Probe>,
    pub auth: AuthGate,
    http: Semaphore,
    pool: crate::pool::Pool,
}
impl Inner {
    fn stop(&self) {
        let mut s = lock(&self.state);
        self.life.cancel();
        self.pool.clear();
        if let Some(l) = s.authorized.take() {
            l.cancel();
        }
        *s = State::default();
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
pub struct Server(pub(super) Arc<Inner>);

/// A single existing tool permission. There is intentionally no caller-supplied URL,
/// body, answer, rule, plan edit, bulk mode, or retry option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Approve,
    Deny,
}
impl PermissionDecision {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
        }
    }
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LegacyWsPolicy {
    #[default]
    DenyQueryToken,
    AllowQueryToken,
}
impl Server {
    /// Immutable selected mount; this does not grant access or accept a caller-supplied route.
    pub fn endpoint(&self) -> &Endpoint {
        &self.0.ep
    }
    pub fn disconnect(&self) {
        self.0.stop();
    }
    pub fn is_disconnected(&self) -> bool {
        self.0.life.is_cancelled()
    }
    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub fn is_verified_subject(&self, id: &str) -> bool {
        let s = lock(&self.0.state);
        !self.is_disconnected() && s.authorized.is_some() && s.subject.as_deref() == Some(id)
    }
    pub(super) fn access(&self) -> Result<(Arc<SessionToken>, Lifetime), NetError> {
        let s = lock(&self.0.state);
        self.0.life.check()?;
        Ok((
            s.token.clone().ok_or(NetError::NotVerified)?,
            s.authorized.clone().ok_or(NetError::NotVerified)?,
        ))
    }
    pub(super) fn expected(&self) -> Option<String> {
        lock(&self.0.shared.bound).clone()
    }
    pub(super) fn invalidate(&self) {
        let mut s = lock(&self.0.state);
        if let Some(l) = s.authorized.take() {
            l.cancel();
        }
        self.0.pool.clear();
        s.challenge = None;
        s.ws_probe = None;
    }
    pub(super) fn invalidate_current(&self, life: &Lifetime) {
        let mut s = lock(&self.0.state);
        if s.authorized
            .as_ref()
            .is_some_and(|active| active.0.same_channel(&life.0))
        {
            if let Some(active) = s.authorized.take() {
                active.cancel();
            }
            self.0.pool.clear();
            s.challenge = None;
        }
    }
    pub(super) fn publish(
        &self,
        subject: String,
        token: Arc<SessionToken>,
    ) -> Result<crate::Verified, NetError> {
        let mut s = lock(&self.0.state);
        self.0.life.check()?;
        let mut binding = lock(&self.0.shared.bound);
        if binding.as_deref().is_some_and(|id| id != subject) {
            self.0.life.cancel();
            self.0.pool.clear();
            if let Some(l) = s.authorized.take() {
                l.cancel();
            }
            *s = State::default();
            return Err(NetError::AccountMismatch);
        }
        if s.token
            .as_ref()
            .is_some_and(|old| old.wire() != token.wire())
        {
            if let Some(l) = s.authorized.take() {
                l.cancel();
            }
        }
        if s.authorized.is_none() {
            self.0.pool.clear();
        }
        s.authorized.get_or_insert_with(Lifetime::new);
        *binding = Some(subject.clone());
        s.subject = Some(subject.clone());
        s.token = Some(token);
        s.challenge = None;
        Ok(crate::Verified(subject))
    }
    /// Do not forward these bytes through IPC/JSON. The short synchronous callback must not reenter
    /// this server; write through the host's epoch-checked vault or a verified one-shot main-frame handoff.
    pub fn with_verified_token<R>(
        &self,
        expected_subject: &str,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, NetError> {
        let s = lock(&self.0.state);
        self.0.life.check()?;
        if s.authorized.is_none() {
            return Err(NetError::NotVerified);
        }
        if s.subject.as_deref() != Some(expected_subject) {
            return Err(NetError::AccountMismatch);
        }
        Ok(f(s
            .token
            .as_ref()
            .ok_or(NetError::NotVerified)?
            .wire()
            .as_bytes()))
    }
    pub(super) async fn call(&self, spec: Call<'_>) -> Result<http::Reply, NetError> {
        self.call_with_life(spec, &self.0.life).await
    }
    pub(super) async fn call_with_life(
        &self,
        spec: Call<'_>,
        scope: &Lifetime,
    ) -> Result<http::Reply, NetError> {
        self.0.life.check()?;
        scope.check()?;
        lock(&self.0.shared.backoff).check()?;
        let _permit = self.0.http.try_acquire().map_err(|_| NetError::Busy)?;
        let result = self
            .0
            .life
            .run(async {
                tokio::time::timeout(
                    Duration::from_secs(15),
                    http::send(
                        &self.0.ep,
                        self.0.dialer.as_ref(),
                        &self.0.pool,
                        spec,
                        scope.clone(),
                        &self.0.life,
                    ),
                )
                .await
                .map_err(|_| NetError::Timeout)?
            })
            .await;
        match &result {
            Err(e) => {
                lock(&self.0.shared.backoff).fail(*e);
                if matches!(e, NetError::Tls | NetError::Redirect) {
                    self.disconnect();
                }
            }
            Ok(_) => lock(&self.0.shared.backoff).ok(),
        }
        result
    }
    pub async fn read(&self, route: ReadRoute) -> Result<ReadReply, NetError> {
        if route.foreground_only() {
            return Err(NetError::PolicyDenied);
        }
        self.read_inner(route).await
    }
    /// For the trusted host's explicit foreground view (some GETs migrate server-side preferences).
    pub async fn read_foreground(&self, route: ReadRoute) -> Result<ReadReply, NetError> {
        self.read_inner(route).await
    }
    async fn read_inner(&self, route: ReadRoute) -> Result<ReadReply, NetError> {
        let (token, life) = self.access()?;
        let r = life
            .run(self.call_with_life(
                Call {
                    url: route.url(&self.0.ep)?,
                    purpose: Purpose::Read,
                    token: Some(token.wire()),
                    body: None,
                    limit: route.byte_limit(),
                    admission: None,
                },
                &life,
            ))
            .await;
        if matches!(r, Err(NetError::Unauthorized(_))) {
            self.invalidate_current(&life);
        }
        r.map(|r| r.data)
    }
    pub fn supports_attention_decisions(&self) -> bool {
        self.0.ep.canonical().starts_with("https://")
    }
    /// Verify the currently authorized bearer without rotating the live session or mounting data.
    /// Used only for an explicit, one-shot native decision, never by background status polling.
    pub async fn check_decision_identity(&self, subject: &str) -> Result<(), NetError> {
        if !self.supports_attention_decisions() || !self.is_verified_subject(subject) {
            return Err(NetError::PolicyDenied);
        }
        let (token, life) = self.access()?;
        let mut url = url::Url::parse(self.0.ep.canonical()).map_err(|_| NetError::InvalidInput)?;
        url.path_segments_mut()
            .map_err(|_| NetError::InvalidInput)?
            .pop_if_empty()
            .extend(["api", "auth", "me"]);
        let result = life
            .run(self.call_with_life(
                Call {
                    url,
                    purpose: Purpose::Me,
                    token: Some(token.wire()),
                    body: None,
                    limit: 64 * 1024,
                    admission: None,
                },
                &life,
            ))
            .await;
        if matches!(result, Err(NetError::Unauthorized(_))) {
            self.invalidate_current(&life);
        }
        let reply = result?;
        #[derive(serde::Deserialize)]
        struct Me {
            id: String,
        }
        let me: Me = serde_json::from_slice(reply.data.body()).map_err(|_| NetError::Protocol)?;
        life.check()?;
        if me.id != subject {
            self.disconnect();
            return Err(NetError::AccountMismatch);
        }
        Ok(())
    }
    /// Submit one Connector conditional human-attention decision. The caller supplies only
    /// opaque IDs and a server-issued revision; the server rechecks ownership and freshness.
    pub async fn decide_attention(
        &self,
        attention: &str,
        verb: &str,
        revision: &str,
        operation_id: &str,
        admission: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Value, NetError> {
        let attention = AttentionId::parse(attention)?;
        if !self.supports_attention_decisions() {
            return Err(NetError::PolicyDenied);
        }
        let target_matches = match verb {
            "confirmOutline" => attention.as_str().starts_with("outline:p:"),
            "approvePlan" | "executeDraft" => attention.as_str().starts_with("permission:"),
            _ => false,
        };
        if !target_matches
            || !revision
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || revision.len() != 64
            || !operation_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || operation_id.len() != 32
        {
            return Err(NetError::InvalidInput);
        }
        let (token, life) = self.access()?;
        let body = serde_json::to_vec(&json!({
            "verb": verb,
            "revision": revision,
            "operationId": operation_id,
        }))
        .map_err(|_| NetError::InvalidInput)?;
        let result = life
            .run(self.call_with_life(
                Call {
                    url: attention_decision_url(&self.0.ep, &attention)?,
                    purpose: Purpose::AttentionDecision,
                    token: Some(token.wire()),
                    body: Some(Zeroizing::new(body)),
                    limit: 64 * 1024,
                    admission: Some(admission),
                },
                &life,
            ))
            .await;
        if matches!(result, Err(NetError::Unauthorized(_))) {
            self.invalidate_current(&life);
        }
        let reply = result?;
        serde_json::from_slice(reply.data.body()).map_err(|_| NetError::Protocol)
    }
    fn reserve_socket(&self, life: &Lifetime) -> Result<SocketSlot, NetError> {
        life.check()?;
        lock(&self.0.shared.backoff).check()?;
        self.0
            .shared
            .socket
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| NetError::Busy)?;
        Ok(SocketSlot {
            shared: self.0.shared.clone(),
            server: Arc::downgrade(&self.0),
            authorized: life.clone(),
            marker: Arc::new(()),
        })
    }
    /// Old servers require a token in the WS/WSS query. A proxy or server may log it; opt out by default.
    pub async fn open_socket(
        &self,
        policy: LegacyWsPolicy,
    ) -> Result<ws::NarratorSocket, NetError> {
        if policy != LegacyWsPolicy::AllowQueryToken {
            return Err(NetError::PolicyDenied);
        }
        let (token, life) = self.access()?;
        if !self.0.dialer.permits_socket() {
            return Err(NetError::PolicyDenied);
        }
        let slot = self.reserve_socket(&life)?;
        let res = life
            .run(async {
                tokio::time::timeout(
                    Duration::from_secs(15),
                    ws::connect(
                        &self.0.ep,
                        self.0.dialer.as_ref(),
                        token.wire(),
                        life.clone(),
                        slot,
                    ),
                )
                .await
                .map_err(|_| NetError::Timeout)?
            })
            .await;
        if let Err(e) = res.as_ref() {
            lock(&self.0.shared.backoff).fail(*e);
            if matches!(e, NetError::Redirect | NetError::Tls) {
                self.disconnect();
            } else if matches!(e, NetError::Unauthorized(_)) {
                self.invalidate_current(&life);
            }
        }
        res
    }
}

#[cfg(test)]
mod singleton_tests {
    use super::*;
    #[test]
    fn retiring_socket_excludes_reselection_but_not_a_second_mount() {
        let n = Network::default();
        let ep = Endpoint::parse("https://fixture.invalid/a").unwrap();
        let a = n.select(ep.clone(), Some("u")).unwrap();
        let first = a.reserve_socket(&a.0.life).unwrap();
        assert!(matches!(a.reserve_socket(&a.0.life), Err(NetError::Busy)));
        a.disconnect();
        let again = n.select(ep, Some("u")).unwrap();
        assert!(matches!(
            again.reserve_socket(&again.0.life),
            Err(NetError::Busy)
        ));
        let b = n
            .select(
                Endpoint::parse("https://fixture.invalid/b").unwrap(),
                Some("u"),
            )
            .unwrap();
        let other = b.reserve_socket(&b.0.life).unwrap();
        drop(first);
        assert!(again.reserve_socket(&again.0.life).is_ok());
        drop(other);
    }
}
