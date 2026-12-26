//! Selected-instance application services for native hosts. Durable binding is not an access grant.
#![forbid(unsafe_code)]
mod auth;
mod driver;
pub mod exports;
mod feed;
mod key_store;
mod reader;
mod requests;
#[cfg(all(test, debug_assertions))]
mod tests;

pub use connector_net::download;
#[cfg(target_os = "android")]
pub use connector_net::init_android_verifier;
use connector_net::{Endpoint, MfaChallenge, NetError, Network, Server};
pub use connector_net::{ProxyConfig, ProxyCredentials};
use connector_policy::PolicyStore;
use driver::Driver;
use feed::Feed;
use reader::Reader;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::watch};

type Result<T> = std::result::Result<T, String>;
const MAX_SERVERS: usize = 256;
const MAX_EPOCH: u64 = 9_007_199_254_740_991;
const MFA_TTL: Duration = Duration::from_secs(120);
const TOKEN_TTL: Duration = Duration::from_secs(30 * 60);
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn valid_id(v: &str) -> bool {
    v.len() == 32
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn epoch_ok(n: u64) -> bool {
    (1..=MAX_EPOCH).contains(&n)
}
fn net_code(e: NetError) -> i32 {
    match e {
        NetError::InvalidInput => -1,
        NetError::Cancelled | NetError::NotVerified | NetError::PolicyDenied => -2,
        NetError::Forbidden | NetError::Unauthorized(_) => -4,
        NetError::RateLimited { .. } => -5,
        NetError::Busy | NetError::Limit => -6,
        NetError::AccountMismatch => -7,
        NetError::UnsupportedPlatform => -8,
        _ => -3,
    }
}
fn policy_err<T>(_: T) -> String {
    "policyUnavailable".into()
}
/// A read-only identity projection. Historical timestamps are not authorization.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum LoginState {
    Locked,
    Cleanup,
    Disconnected,
    Offline,
    Checking,
    Verified,
    #[default]
    Unverified,
    WebUnknown,
    SignedOut,
    Mfa,
    Expired,
    Unavailable,
    Mismatch,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginSnapshot {
    pub auth_epoch: u64,
    pub login_state: LoginState,
    pub verified_at: Option<u64>,
}
#[derive(Clone, Copy, Default)]
enum ProbePhase {
    #[default]
    Deferred,
    Running,
    Confirmed,
    Failed(i32),
}
struct BoundReader {
    reader: Arc<Reader>,
    feed: Arc<Feed>,
    stop: watch::Sender<bool>,
}
#[derive(Default)]
struct State {
    exports: exports::ExportState,
    dead: bool,
    generation: u64,
    view_generation: u64,
    auth_busy: bool,
    session_retirement: auth::SessionRetirement,
    probe: ProbePhase,
    net: Option<Server>,
    challenge: Option<(MfaChallenge, Instant)>,
    bound: Option<String>,
    verified: bool,
    login_state: LoginState,
    verified_at: Option<u64>,
    auth_until: Option<Instant>,
    private: Option<BoundReader>,
    ws_opt_in: bool,
    was_foreground: bool,
    cache_mounted: bool,
    timer: Option<tokio::task::AbortHandle>,
}
struct Scope {
    id: String,
    endpoint: Endpoint,
    epoch: u64,
    state: Mutex<State>,
}
#[derive(Clone, Copy)]
struct Facts {
    foreground: bool,
    locked: bool,
    online: bool,
    visible: bool,
    background: bool,
    messages: bool,
    reader_foreground: bool,
}
impl Facts {
    fn interactive(self) -> bool {
        self.foreground && self.online && !self.locked
    }
}
struct Core {
    scopes: Mutex<BTreeMap<String, Arc<Scope>>>,
    policy: Arc<Mutex<PolicyStore>>,
    net: Network,
    handle: Handle,
    root: PathBuf,
}
impl Core {
    fn scope(&self, id: &str) -> Result<Arc<Scope>> {
        lock(&self.scopes)
            .get(id)
            .cloned()
            .ok_or_else(|| "notSelected".into())
    }
    fn facts(&self, id: &str) -> Result<Facts> {
        let p = self.policy.lock().map_err(policy_err)?;
        let (foreground, locked, online) = p.device_state();
        let visible = p.visible_panes(id) > 0;
        let messages = p.allowed(id, "messages");
        // Compatibility settings without a production executor must not keep
        // an authenticated connection alive after the foreground is gone.
        let background = messages
            || ["status", "chat", "review"]
                .iter()
                .any(|d| p.allowed(id, d));
        Ok(Facts {
            foreground,
            locked,
            online,
            visible,
            background,
            messages,
            reader_foreground: p.foreground_narrator_work(id),
        })
    }
    fn set_proof(&self, s: &Scope, st: &State, yes: bool) -> Result<()> {
        let mut p = self.policy.lock().map_err(policy_err)?;
        let visible = p.visible_panes(&s.id);
        let mut r = json!({"op":"device.scope","serverId":s.id,"visiblePanes":visible,"selected":true,"verified":yes});
        if let Some(u) = &st.bound {
            r["userId"] = json!(u);
            r["authEpoch"] = json!(s.epoch);
        }
        p.dispatch_native(&r)?;
        Ok(())
    }
    fn transport(&self, s: &Scope, st: &mut State) -> std::result::Result<Server, NetError> {
        if st.dead {
            return Err(NetError::Cancelled);
        }
        if let Some(n) = &st.net {
            if !n.is_disconnected() {
                return Ok(n.clone());
            }
        }
        let n = self.net.select(s.endpoint.clone(), st.bound.as_deref())?;
        st.net = Some(n.clone());
        Ok(n)
    }
    fn probe(self: &Arc<Self>, s: &Arc<Scope>) -> Result<()> {
        let mut st = lock(&s.state);
        if st.dead || !self.facts(&s.id)?.interactive() || !matches!(st.probe, ProbePhase::Deferred)
        {
            return Ok(());
        }
        let n = match self.transport(s, &mut st) {
            Ok(net) => net,
            Err(e) => {
                st.probe = ProbePhase::Failed(net_code(e));
                return Err("transportUnavailable".into());
            }
        };
        let generation = st.generation;
        st.probe = ProbePhase::Running;
        let weak = Arc::downgrade(s);
        self.handle.spawn(async move {
            let r = n.probe().await;
            if let Some(s) = weak.upgrade() {
                let mut st = lock(&s.state);
                if !st.dead && st.generation == generation {
                    st.probe = match r {
                        Ok(_) => ProbePhase::Confirmed,
                        Err(e) => ProbePhase::Failed(net_code(e)),
                    };
                }
            }
        });
        Ok(())
    }
    // Fence publication and invalidate reader work before cancelling the transport. Otherwise
    // a socket worker can mistake an ordinary suspend for credential revocation.
    fn stop(&self, s: &Arc<Scope>, st: &mut State, offline: bool, update_policy: bool) {
        st.exports.clear();
        st.generation = st.generation.checked_add(1).unwrap_or_else(|| {
            st.dead = true;
            u64::MAX
        });
        st.auth_busy = false;
        st.session_retirement = Default::default();
        st.verified = false;
        st.login_state = LoginState::Unverified;
        // Keep only the last success time, never the authority it once represented.
        st.auth_until = None;
        st.challenge = None;
        if let Some(task) = st.timer.take() {
            task.abort();
        }
        if let Some(b) = st.private.as_ref() {
            b.stop.send_replace(true);
            if offline {
                b.reader.pause();
            } else {
                b.reader.cancel();
            }
        }
        if let Some(n) = st.net.take() {
            n.disconnect();
        }
        if !offline {
            st.private = None;
            st.cache_mounted = false;
        } else {
            self.reap_suspended_cache(s, st);
        }
        st.probe = ProbePhase::Deferred;
        if update_policy && !st.dead {
            let _ = self.set_proof(s, st, false);
        }
    }
    fn reap_suspended_cache(&self, scope: &Arc<Scope>, st: &mut State) {
        if !st.cache_mounted || st.dead {
            return;
        }
        let Some(reader) = st.private.as_ref().map(|p| &p.reader) else {
            return;
        };
        if !reader.is_paused() {
            return;
        }
        if let Some(task) = st.timer.take() {
            task.abort();
        }
        let delay = reader.suspended_cache_secs();
        if delay == 0 {
            st.cache_mounted = !reader.detach_suspended_store();
            return;
        }
        let generation = st.generation;
        let scope = Arc::downgrade(scope);
        st.timer = Some(
            self.handle
                .spawn(async move {
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    if let Some(scope) = scope.upgrade() {
                        let mut st = lock(&scope.state);
                        if st.generation == generation
                            && st.cache_mounted
                            && st
                                .private
                                .as_ref()
                                .is_some_and(|p| p.reader.detach_suspended_store())
                        {
                            st.cache_mounted = false;
                        }
                    }
                })
                .abort_handle(),
        );
    }
    fn freeze(weak: &Weak<Core>, scope: &Weak<Scope>, generation: u64) {
        if let (Some(c), Some(s)) = (weak.upgrade(), scope.upgrade()) {
            let mut st = lock(&s.state);
            if !st.dead && generation == st.generation {
                c.stop(&s, &mut st, false, true);
            }
        }
    }
}

/// One owner for all native callers in an Engine. A browser never receives this interface.
pub struct Services {
    core: Arc<Core>,
    driver: Driver,
}
impl Services {
    pub fn open(root: &Path, policy: Arc<Mutex<PolicyStore>>) -> Result<Self> {
        Self::open_with_proxy(root, policy, ProxyConfig::default())
    }
    pub fn open_with_proxy(
        root: &Path,
        policy: Arc<Mutex<PolicyStore>>,
        proxy: ProxyConfig,
    ) -> Result<Self> {
        Self::open_with_proxy_credentials(root, policy, proxy, None)
    }
    pub fn open_with_proxy_credentials(
        root: &Path,
        policy: Arc<Mutex<PolicyStore>>,
        proxy: ProxyConfig,
        credentials: Option<ProxyCredentials>,
    ) -> Result<Self> {
        let net = Network::with_proxy_credentials(proxy, credentials)
            .map_err(|_| "invalidProxy".to_owned())?;
        Self::new(root, policy, net)
    }
    pub fn open_with_unavailable_proxy_credentials(
        root: &Path,
        policy: Arc<Mutex<PolicyStore>>,
    ) -> Result<Self> {
        Self::new(root, policy, Network::with_unavailable_proxy_credentials())
    }
    fn new(root: &Path, policy: Arc<Mutex<PolicyStore>>, net: Network) -> Result<Self> {
        let driver = Driver::new()?;
        Ok(Self {
            core: Arc::new(Core {
                scopes: Mutex::new(BTreeMap::new()),
                policy,
                net,
                handle: driver.handle.clone(),
                root: root.to_owned(),
            }),
            driver,
        })
    }
    pub fn select(&self, id: &str, url: &str, epoch: u64, bound: Option<&str>) -> Result<()> {
        if !valid_id(id) || !epoch_ok(epoch) {
            return Err("invalidSelection".into());
        }
        let endpoint = Endpoint::parse(url).map_err(|_| "invalidEndpoint".to_owned())?;
        let scope = {
            let mut all = lock(&self.core.scopes);
            if let Some(old) = all.get(id) {
                let st = lock(&old.state);
                if old.epoch != epoch
                    || old.endpoint != endpoint
                    || st.dead
                    || bound.zip(st.bound.as_deref()).is_some_and(|(a, b)| a != b)
                {
                    return Err("staleSelection".into());
                }
                old.clone()
            } else {
                if all.len() >= MAX_SERVERS {
                    return Err("serverBudget".into());
                }
                let s = Arc::new(Scope {
                    id: id.into(),
                    endpoint,
                    epoch,
                    state: Mutex::new(State {
                        bound: bound.map(str::to_owned),
                        ..Default::default()
                    }),
                });
                all.insert(id.into(), s.clone());
                s
            }
        };
        self.core.probe(&scope)
    }
    pub fn disconnect(&self, id: &str, url: &str, forget: bool) -> Result<()> {
        let endpoint = Endpoint::parse(url).map_err(|_| "invalidEndpoint".to_owned())?;
        let mut all = lock(&self.core.scopes);
        if all.get(id).is_some_and(|s| s.endpoint != endpoint) {
            return Err("staleSelection".into());
        }
        if let Some(s) = all.remove(id) {
            let mut st = lock(&s.state);
            st.dead = true;
            self.core.stop(&s, &mut st, false, false);
        }
        if forget {
            self.core.net.forget_binding(&endpoint);
            drop(all);
            key_store::clear(&self.core.root, id)?;
        }
        Ok(())
    }
}
impl Drop for Services {
    fn drop(&mut self) {
        let mut all = lock(&self.core.scopes);
        for (_, s) in std::mem::take(&mut *all) {
            let mut st = lock(&s.state);
            st.dead = true;
            self.core.stop(&s, &mut st, false, false);
        }
    }
}
