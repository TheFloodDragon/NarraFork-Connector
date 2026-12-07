//! Invalidations carry no data or authority. Inbox facts come from typed, leased GETs.
mod activation;
mod projection;
#[cfg(test)]
mod tests;
mod worker;

use connector_net::{NetError, ReadRoute, Server};
use connector_policy::PolicyStore;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    sync::{watch, Semaphore},
    task::JoinHandle,
};

type Result<T> = std::result::Result<T, NetError>;
type Returned<'a> = Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>>;
type Callback = Arc<dyn Fn() + Send + Sync>;
type Hint = Arc<dyn Fn(&'static str) + Send + Sync>;
const STATUS: u8 = 1;
const CHAT: u8 = 2;
const REVIEW: u8 = 4;
const RECOVER: u8 = 8;
const DOMAINS: [(u8, &str); 3] = [(STATUS, "status"), (CHAT, "chat"), (REVIEW, "review")];
const MAX_CLAIMS: usize = 128;
const MAX_TRACKED: usize = 256;
const PROOF_TTL: Duration = Duration::from_secs(30);

// Tests can count/stall reads, but release callers cannot inject a transport or URL.
trait Transport: Send + Sync {
    fn identity(&self, subject: &str) -> Result<()>;
    fn read(&self, route: ReadRoute) -> Returned<'_>;
}
impl Transport for Server {
    fn identity(&self, subject: &str) -> Result<()> {
        self.with_verified_token(subject, |_| ())
    }
    fn read(&self, route: ReadRoute) -> Returned<'_> {
        Box::pin(async move {
            let reply = Server::read(self, route).await?;
            serde_json::from_slice(reply.body()).map_err(|_| NetError::Protocol)
        })
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SystemNotice {
    pub action_id: String,
    pub sound: bool,
    pub kind: &'static str,
}

struct Known {
    domain: &'static str,
    target: String,
    business: String,
}
#[derive(Default)]
struct Local {
    last_activation: Option<Instant>,
    classes: BTreeMap<&'static str, &'static str>,
    claims: VecDeque<(String, &'static str)>,
    known: BTreeMap<String, Known>,
    withdrawn: VecDeque<String>,
    denied: std::collections::BTreeSet<String>,
    deny_all: bool,
    chat_proof: Option<(Instant, projection::Activities)>,
    access_lost: bool,
    callback: Option<Callback>,
    delivered_callback: bool,
}
struct Binding {
    server: String,
    epoch: u64,
    subject: String,
    policy: Arc<Mutex<PolicyStore>>,
    net: Arc<dyn Transport>,
    stop: watch::Receiver<bool>,
    hints: Arc<AtomicU8>,
    local: Mutex<Local>,
    runtime: Handle,
    activation: Semaphore,
}
impl Binding {
    fn stopped(&self) -> bool {
        *self.stop.borrow() || self.stop.has_changed().is_err()
    }
    fn policy(&self) -> Result<MutexGuard<'_, PolicyStore>> {
        self.policy.lock().map_err(|_| NetError::PolicyDenied)
    }
    fn live(&self) -> Result<()> {
        if self.stopped() {
            return Err(NetError::Cancelled);
        }
        if self.local().access_lost {
            return Err(NetError::NotVerified);
        }
        self.net.identity(&self.subject)
    }
    fn native(&self, p: &mut PolicyStore, mut request: Value) -> Result<Value> {
        request["serverId"] = json!(self.server);
        request["userId"] = json!(self.subject);
        request["authEpoch"] = json!(self.epoch);
        p.dispatch_native(&request)
            .map_err(|_| NetError::PolicyDenied)
    }
    fn local(&self) -> MutexGuard<'_, Local> {
        self.local.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn freeze(&self) {
        let cb = {
            let mut l = self.local();
            l.access_lost = true;
            l.claims.clear();
            l.known.clear();
            l.chat_proof = None;
            l.classes.clear();
            if l.delivered_callback {
                None
            } else {
                let cb = l.callback.take();
                l.delivered_callback = cb.is_some();
                cb
            }
        };
        // The host may hold its scope lock while installing the callback.
        if let Some(cb) = cb {
            self.runtime.spawn(async move { cb() });
        }
    }
    fn invalidate(&self, p: &mut PolicyStore, domain: &str, room: Option<&str>) {
        let ids: Vec<_> = {
            let mut l = self.local();
            if domain == "status" {
                l.chat_proof = None;
            }
            l.known
                .iter()
                .filter(|(_, n)| n.domain == domain && room.is_none_or(|r| n.target == r))
                .map(|(id, _)| id.clone())
                .collect()
        };
        self.withdraw(p, &ids);
    }
    fn withdraw(&self, p: &mut PolicyStore, ids: &[String]) {
        for aid in ids {
            let _ = self.native(p, json!({"op":"inbox.invalidate","actionId":aid}));
        }
        let mut l = self.local();
        for id in ids {
            l.known.remove(id);
            if !l.withdrawn.contains(id) && l.withdrawn.len() < MAX_TRACKED {
                l.withdrawn.push_back(id.clone());
            }
        }
        l.claims.retain(|(id, _)| !ids.contains(id));
    }
    fn stage(
        &self,
        p: &mut PolicyStore,
        domain: &'static str,
        notice: &projection::Notice,
        ring: bool,
    ) {
        if self.stopped() || !p.allowed(&self.server, domain) {
            return;
        }
        {
            let l = self.local();
            if l.deny_all
                || l.denied.contains(&notice.target)
                || (l.known.len() >= MAX_TRACKED
                    && !l.known.values().any(|n| {
                        n.domain == domain
                            && n.target == notice.target
                            && n.business == notice.business
                    }))
            {
                return;
            }
        }
        let visible = p.device_state().0 && p.visible_panes(&self.server) > 0;
        let r = json!({"op":"inbox.ingest","kind":notice.kind,"detail":notice.detail,"source":notice.source,
            "businessId":notice.business,"targetId":notice.target,"watermark":notice.seq,"belongsToMe":true,"resolved":false,"visible":visible});
        let Ok(v) = self.native(p, r) else { return };
        let Some(aid) = v["actionId"].as_str().filter(|a| opaque(a)) else {
            return;
        };
        let mut l = self.local();
        if l.known.len() < MAX_TRACKED || l.known.contains_key(aid) {
            l.known.insert(
                aid.into(),
                Known {
                    domain,
                    target: notice.target.clone(),
                    business: notice.business.clone(),
                },
            );
        }
        if ring
            && !visible
            && v["notify"] == true
            && l.claims.len() < MAX_CLAIMS
            && l.known.contains_key(aid)
        {
            l.claims.push_back((aid.into(), domain));
        }
    }
}
fn opaque(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn signal(hints: &AtomicU8, event: &str) {
    let bits = match event {
        "connected" | "reconnected" => RECOVER,
        "human_attention_changed" => STATUS,
        "notification_center_changed" | "chat:unread_changed" => STATUS | CHAT,
        "knowledge:review_inbox_changed" => REVIEW,
        "leftRoom" => RECOVER | CHAT,
        _ => 0,
    };
    if bits != 0 {
        hints.fetch_or(bits, Ordering::AcqRel);
    }
}
fn auth_lost(e: NetError) -> bool {
    matches!(
        e,
        NetError::Unauthorized(_) | NetError::AccountMismatch | NetError::NotVerified
    )
}

pub(crate) struct Feed {
    binding: Arc<Binding>,
    task: JoinHandle<()>,
}
impl Feed {
    pub(crate) fn start(
        policy: Arc<Mutex<PolicyStore>>,
        server_id: String,
        epoch: u64,
        subject: String,
        server: Server,
        stop: watch::Receiver<bool>,
    ) -> Self {
        Self::start_inner(policy, server_id, epoch, subject, Arc::new(server), stop)
    }
    fn start_inner(
        policy: Arc<Mutex<PolicyStore>>,
        server: String,
        epoch: u64,
        subject: String,
        net: Arc<dyn Transport>,
        stop: watch::Receiver<bool>,
    ) -> Self {
        let hints = Arc::new(AtomicU8::new(0));
        let runtime = Handle::current();
        let binding = Arc::new(Binding {
            server,
            epoch,
            subject,
            policy,
            net,
            stop: stop.clone(),
            hints,
            local: Mutex::default(),
            runtime: runtime.clone(),
            activation: Semaphore::new(1),
        });
        let w = binding.clone();
        let task = runtime.spawn(async move {
            let mut stop = stop;
            tokio::select! {biased; _=stop.wait_for(|v|*v)=>{}, _=worker::run(w)=>{}}
        });
        Self { binding, task }
    }
    pub(crate) fn hint_handle(&self) -> Hint {
        let hints = self.binding.hints.clone();
        Arc::new(move |event| signal(&hints, event))
    }
    #[allow(dead_code)]
    pub(crate) fn hint(&self, event: &str) {
        signal(&self.binding.hints, event)
    }
    pub(crate) fn set_access_lost(&self, cb: Callback) {
        let lost = {
            let mut l = self.binding.local();
            if l.delivered_callback {
                return;
            }
            l.callback = Some(cb);
            l.access_lost
        };
        if lost {
            self.binding.freeze();
        }
    }
    pub(crate) fn deny_target(&self, target: &str) {
        if !projection::id(target) {
            return;
        }
        let b = &self.binding;
        let Ok(mut p) = b.policy() else { return };
        let ids = {
            let mut l = b.local();
            if l.denied.len() < MAX_TRACKED {
                l.denied.insert(target.into());
            } else {
                l.deny_all = true;
            }
            l.known
                .iter()
                .filter(|(_, n)| l.deny_all || n.target == target)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>()
        };
        b.withdraw(&mut p, &ids);
    }
    pub(crate) fn withdrawn_actions(&self) -> Vec<String> {
        self.binding.local().withdrawn.drain(..).collect()
    }
    pub(crate) async fn activate(&self, action_id: &str) -> Value {
        match activation::open(&self.binding, action_id).await {
            Ok(v) => v,
            Err(e) => {
                if auth_lost(e) {
                    self.binding.freeze();
                }
                json!({"status":"unavailable","fallback":"inbox"})
            }
        }
    }
    /// No URL, credential, private title, text, target or server identifier reaches the OS.
    /// The enum-like category is for local audio selection only, never the OS payload.
    pub(crate) fn system_notifications(&self) -> Vec<SystemNotice> {
        let b = &self.binding;
        let Ok(mut p) = b.policy() else { return vec![] };
        if b.live().is_err() {
            b.local().claims.clear();
            return vec![];
        }
        let claims = std::mem::take(&mut b.local().claims);
        let mut out = Vec::new();
        for (aid, domain) in claims {
            let visible = p.device_state().0 && p.visible_panes(&b.server) > 0;
            if !p.allowed(&b.server, domain)
                || (domain == "chat" && !p.allowed(&b.server, "status"))
            {
                continue;
            }
            let Ok(v) = b.native(
                &mut p,
                json!({"op":"inbox.presentable","actionId":aid,"visible":visible}),
            ) else {
                continue;
            };
            let kind = match v["kind"].as_str() {
                Some("done") => "done",
                Some("waiting") => "waiting",
                Some("chat") => "chat",
                Some("review") => "review",
                _ => continue,
            };
            if !visible
                && v["presentable"] == true
                && v["notification"]["actionId"].as_str() == Some(&aid)
                && b.live().is_ok()
            {
                out.push(SystemNotice {
                    action_id: aid,
                    sound: v["sound"] == true,
                    kind,
                });
            }
        }
        out
    }
    #[allow(dead_code)]
    pub(crate) fn system_actions(&self) -> Vec<String> {
        self.system_notifications()
            .into_iter()
            .map(|n| n.action_id)
            .collect()
    }
    pub(crate) fn status(&self) -> Value {
        let b = &self.binding;
        let (mut view, mut summary) = (json!({}), json!({}));
        if let Ok(mut p) = b.policy() {
            let obs = if b.live().is_ok() {
                b.native(&mut p, json!({"op":"work.inspect"})).ok()
            } else {
                None
            };
            let ok = obs.is_some();
            let obs = obs.unwrap_or(Value::Null);
            let l = b.local();
            for (_, d) in DOMAINS {
                let allowed = ok && p.allowed(&b.server, d);
                view[d] = json!(if !allowed {
                    "disabled"
                } else {
                    l.classes.get(d).copied().unwrap_or("notChecked")
                });
                let k = match d {
                    "chat" => "chatUnread",
                    "review" => "ownReviewQueue",
                    _ => "inboxCounts",
                };
                if allowed && obs["summaries"][k].is_object() {
                    summary[k] = obs["summaries"][k].clone();
                }
            }
        }
        json!({"domains":view,"summaries":summary,"git":"unsupportedBackgroundRoute","tasks":"unsupportedBackgroundRoute",
            "done":"unsupportedOwnershipEvidence","reviewNotices":"countOnly","outline":"foregroundWebOnly","readOnly":true})
    }
}
impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort();
    }
}
