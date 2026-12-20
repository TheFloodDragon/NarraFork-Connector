//! Invalidations carry no data or authority. Inbox facts come from typed, leased GETs.
mod activation;
mod conditional;
mod decision;
mod projection;
#[cfg(test)]
mod tests;
mod worker;

use connector_net::{NetError, PermissionDecision, ReadRoute, ResourceId, Server};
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
type Completed = Arc<dyn Fn(&str, &str) + Send + Sync>;
type OwnerCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;
type Sent<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
const DECISION_TTL: Duration = Duration::from_secs(300);
type Hint = Arc<dyn Fn(&'static str) + Send + Sync>;
type Admission = Arc<dyn Fn() -> bool + Send + Sync>;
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
    fn read_explicit(&self, route: ReadRoute) -> Returned<'_> {
        self.read(route)
    }
    fn supports_decisions(&self) -> bool {
        false
    }
    fn verify_decision<'a>(&'a self, _subject: &'a str) -> Returned<'a> {
        Box::pin(async { Err(NetError::PolicyDenied) })
    }
    fn conditional_send<'a>(
        &'a self,
        _quick: &'a projection::Quick,
        _operation: &'a str,
        _admission: Admission,
    ) -> Returned<'a> {
        Box::pin(async { Err(NetError::PolicyDenied) })
    }
    fn detail(&self, route: ReadRoute) -> Returned<'_>;
    fn secure(&self) -> bool;
    fn decide<'a>(
        &'a self,
        request: &'a ResourceId,
        verb: PermissionDecision,
        allowed: &'a (dyn Fn() -> bool + Sync),
    ) -> Sent<'a>;
}
impl Transport for Server {
    fn supports_decisions(&self) -> bool {
        self.supports_attention_decisions()
    }
    fn verify_decision<'a>(&'a self, subject: &'a str) -> Returned<'a> {
        Box::pin(async move {
            self.check_decision_identity(subject).await?;
            Ok(Value::Null)
        })
    }
    fn read_explicit(&self, route: ReadRoute) -> Returned<'_> {
        Box::pin(async move {
            let reply = self.read_foreground(route).await?;
            serde_json::from_slice(reply.body()).map_err(|_| NetError::Protocol)
        })
    }
    fn conditional_send<'a>(
        &'a self,
        quick: &'a projection::Quick,
        operation: &'a str,
        admission: Admission,
    ) -> Returned<'a> {
        Box::pin(async move {
            self.decide_attention(
                &quick.attention_id,
                quick.verb,
                &quick.revision,
                operation,
                admission,
            )
            .await
        })
    }
    fn identity(&self, subject: &str) -> Result<()> {
        self.with_verified_token(subject, |_| ())
    }
    fn read(&self, route: ReadRoute) -> Returned<'_> {
        Box::pin(async move {
            let reply = Server::read(self, route).await?;
            serde_json::from_slice(reply.body()).map_err(|_| NetError::Protocol)
        })
    }
    fn detail(&self, route: ReadRoute) -> Returned<'_> {
        Box::pin(async move {
            let reply = self.read_foreground(route).await?;
            serde_json::from_slice(reply.body()).map_err(|_| NetError::Protocol)
        })
    }
    fn secure(&self) -> bool {
        self.permits_permission_decisions()
    }
    fn decide<'a>(
        &'a self,
        request: &'a ResourceId,
        verb: PermissionDecision,
        allowed: &'a (dyn Fn() -> bool + Sync),
    ) -> Sent<'a> {
        Box::pin(self.decide_permission(request, verb, allowed))
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SystemNotice {
    pub action_id: String,
    pub sound: bool,
    pub kind: &'static str,
    pub detail: &'static str,
    pub can_decide: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quick: Option<QuickAction>,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuickAction {
    pub action_id: String,
    pub verb: &'static str,
    pub summary: String,
}

#[derive(Clone)]
struct Known {
    domain: &'static str,
    notice: projection::Notice,
    target: String,
    business: String,
    detail: &'static str,
    offer: Option<projection::Offer>,
    // Eligibility is only issued on actual delivery. It is not a disk capability.
    issued: Option<(Instant, u64)>,
}
impl Known {
    fn new(domain: &'static str, n: &projection::Notice) -> Self {
        Self {
            domain,
            notice: n.clone(),
            target: n.target.clone(),
            business: n.business.clone(),
            detail: n.detail,
            offer: n.offer.clone(),
            issued: None,
        }
    }
}
#[derive(Default)]
struct Local {
    last_activation: Option<Instant>,
    classes: BTreeMap<&'static str, &'static str>,
    claims: VecDeque<(String, &'static str)>,
    known: BTreeMap<String, Known>,
    actions: BTreeMap<String, conditional::Grant>,
    presented: std::collections::BTreeSet<String>,
    withdrawn: VecDeque<String>,
    denied: std::collections::BTreeSet<String>,
    deny_all: bool,
    chat_proof: Option<(Instant, projection::Activities)>,
    access_lost: bool,
    callback: Option<Callback>,
    delivered_callback: bool,
}
impl Local {
    fn retire(&mut self, ids: &[String]) {
        for id in ids {
            self.presented.remove(id);
            if !self.withdrawn.contains(id) && self.withdrawn.len() < MAX_TRACKED {
                self.withdrawn.push_back(id.clone());
            }
        }
        self.actions
            .retain(|_, grant| !ids.contains(&grant.notice_id));
        self.claims.retain(|(id, _)| !ids.contains(id));
    }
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
    owner: std::sync::OnceLock<OwnerCheck>,
    viewing: std::sync::OnceLock<OwnerCheck>,
}
impl Binding {
    fn owns(&self, target: &str) -> bool {
        self.owner.get().is_some_and(|check| check(target))
    }
    fn viewing(&self, detail: &str, target: &str) -> bool {
        matches!(detail, "permission" | "plan" | "question" | "done")
            && self.viewing.get().is_some_and(|check| check(target))
    }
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
            let shown = l.presented.iter().cloned().collect::<Vec<_>>();
            l.retire(&shown);
            l.actions.clear();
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
        self.retire(ids);
    }
    fn reconcile_notices(
        &self,
        p: &mut PolicyStore,
        kind: &str,
        present: Vec<Value>,
    ) -> Result<()> {
        let v = self.native(
            p,
            json!({"op":"inbox.reconcile","kind":kind,"present":present}),
        )?;
        let ids = v["withdrawnActionIds"]
            .as_array()
            .ok_or(NetError::Protocol)?
            .iter()
            .filter_map(Value::as_str)
            .filter(|id| opaque(id))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        self.retire(&ids);
        Ok(())
    }
    fn retire(&self, ids: &[String]) {
        let mut l = self.local();
        for id in ids {
            l.known.remove(id);
            l.retire(std::slice::from_ref(id));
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
        viewing: bool,
    ) {
        if self.stopped() || !p.feed_allowed(&self.server, domain) {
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
        let visible = p.device_state().0 && viewing;
        let r = json!({"op":"inbox.ingest","kind":notice.kind,"detail":notice.detail,"source":notice.source,
            "businessId":notice.business,"targetId":notice.target,"watermark":notice.seq,"belongsToMe":true,"resolved":false,"visible":visible,"baseline":!ring});
        let Ok(v) = self.native(p, r) else { return };
        let Some(aid) = v["actionId"].as_str().filter(|a| opaque(a)) else {
            return;
        };
        if let Some(old) = v["withdraw"].as_str().filter(|a| opaque(a)) {
            if self.local().known.contains_key(old) || old != aid {
                self.retire(&[old.to_owned()]);
            }
            if old == aid {
                return;
            }
        }
        let mut l = self.local();
        if l.known
            .get(aid)
            .is_some_and(|old| old.offer != notice.offer || old.notice.quick != notice.quick)
        {
            drop(l);
            self.withdraw(p, &[aid.to_owned()]);
            return;
        }
        if l.known.len() < MAX_TRACKED {
            l.known
                .entry(aid.into())
                .or_insert_with(|| Known::new(domain, notice));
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
        previous: Option<&Feed>,
    ) -> Self {
        Self::start_inner(
            policy,
            server_id,
            epoch,
            subject,
            Arc::new(server),
            stop,
            previous,
        )
    }
    fn start_inner(
        policy: Arc<Mutex<PolicyStore>>,
        server: String,
        epoch: u64,
        subject: String,
        net: Arc<dyn Transport>,
        stop: watch::Receiver<bool>,
        previous: Option<&Feed>,
    ) -> Self {
        // Only a paused reader of the same re-verified binding can resume. Never
        // revive a candidate, recipient proof, or already consumed gesture.
        let mut local = Local::default();
        if let Some(old) = previous.map(|f| &f.binding).filter(|b| {
            b.stopped()
                && b.server == server
                && b.epoch == epoch
                && b.subject == subject
                && Arc::ptr_eq(&b.policy, &policy)
        }) {
            let mut prior = old.local();
            if !prior.access_lost {
                local.known = std::mem::take(&mut prior.known);
                local.withdrawn = std::mem::take(&mut prior.withdrawn);
                local.denied = std::mem::take(&mut prior.denied);
                local.deny_all = prior.deny_all;
            }
        }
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
            local: Mutex::new(local),
            runtime: runtime.clone(),
            activation: Semaphore::new(1),
            owner: Default::default(),
            viewing: Default::default(),
        });
        let w = binding.clone();
        let task = runtime.spawn(async move {
            let mut stop = stop;
            tokio::select! {biased; _=stop.wait_for(|v|*v)=>{}, _=worker::run(w)=>{}}
        });
        Self { binding, task }
    }
    pub(crate) fn set_viewing(&self, callback: OwnerCheck) {
        let _ = self.binding.viewing.set(callback);
    }
    pub(crate) fn set_owner_check(&self, callback: OwnerCheck) {
        let _ = self.binding.owner.set(callback);
    }
    /// Reader emits only verified active -> successful unread transitions. A
    /// positive change supersedes the previous revision; an empty one revokes it.
    pub(crate) fn completed_handle(&self) -> Completed {
        let weak = Arc::downgrade(&self.binding);
        Arc::new(move |target, revision| {
            let Some(b) = weak.upgrade() else { return };
            if ResourceId::parse(target).is_err()
                || (!revision.is_empty() && !projection::id(revision))
            {
                return;
            }
            let viewing = b.viewing("done", target);
            let Ok(mut p) = b.policy() else { return };
            if b.live().is_err() || !p.verified_scope(&b.server, b.epoch, &b.subject) {
                return;
            }
            let old = b
                .local()
                .known
                .iter()
                .filter(|(_, n)| n.detail == "done" && n.target == target && n.business != revision)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            b.withdraw(&mut p, &old);
            if !revision.is_empty() {
                b.stage(
                    &mut p,
                    "status",
                    &projection::Notice::done(target, revision),
                    true,
                    viewing,
                );
            }
        })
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
    pub(crate) async fn conditional_decide(&self, action_id: &str) -> Value {
        conditional::execute(&self.binding, action_id).await
    }
    pub(crate) fn suppress_notifications(&self) {
        let mut local = self.binding.local();
        let ids = local.presented.iter().cloned().collect::<Vec<_>>();
        local.retire(&ids);
        local.claims.clear();
        local.actions.clear();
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
    /// Preserve ordinary permission buttons separately from version-bound plan decisions.
    /// No remote target or revision is included in an OS activation payload.
    pub(crate) fn system_notifications(&self) -> Vec<SystemNotice> {
        let b = &self.binding;
        {
            let Ok(mut p) = b.policy() else {
                self.suppress_notifications();
                return vec![];
            };
            if p.dispatch_native(&json!({"op":"device.state"})).is_err() || b.live().is_err() {
                self.suppress_notifications();
                return vec![];
            }
            let mut local = b.local();
            let obsolete = local
                .presented
                .iter()
                .filter(|aid| {
                    let allowed = local.known.get(*aid).is_some_and(|k| {
                        p.notification_allowed(&b.server, k.notice.kind, k.notice.detail, &k.target)
                    });
                    !allowed
                        || local.actions.values().any(|g| {
                            g.notice_id == **aid
                                && (g.expired() || g.policy_revision != p.policy_revision())
                        })
                })
                .cloned()
                .collect::<Vec<_>>();
            local.retire(&obsolete);
        }
        let claims = std::mem::take(&mut b.local().claims);
        let mut out = Vec::new();
        for (aid, domain) in claims {
            let Some(known) = b.local().known.get(&aid).cloned() else {
                continue;
            };
            let n = &known.notice;
            // Reader callbacks must run before acquiring policy/feed locks.
            let viewing = b.viewing(n.detail, &n.target);
            let Ok(mut p) = b.policy() else {
                return out;
            };
            let visible = p.device_state().0 && viewing;
            if !p.feed_allowed(&b.server, domain)
                || (domain == "chat" && !p.feed_allowed(&b.server, "status"))
            {
                continue;
            }
            let Ok(v) = b.native(
                &mut p,
                json!({"op":"inbox.presentable","actionId":aid,"visible":visible}),
            ) else {
                continue;
            };
            if !visible
                && v["presentable"] == true
                && v["notification"]["actionId"] == aid
                && b.live().is_ok()
            {
                let quick = conditional::offer(b, &mut p, &aid, n);
                let mut local = b.local();
                let Some(known) = local
                    .known
                    .get_mut(&aid)
                    .filter(|k| v["detail"] == k.detail)
                else {
                    continue;
                };
                let mut request_label = None;
                if n.kind == "waiting"
                    && n.detail == "permission"
                    && v["canDecide"] == true
                    && b.net.secure()
                {
                    if let (Some(offer), Some(revision)) = (&known.offer, v["revision"].as_u64()) {
                        known.issued = Some((Instant::now(), revision));
                        request_label = Some(format!("{} #{}", offer.tool, &aid[..8]));
                    }
                }
                local.presented.insert(aid.clone());
                out.push(SystemNotice {
                    action_id: aid,
                    sound: v["sound"] == true,
                    kind: n.kind,
                    detail: n.detail,
                    can_decide: request_label.is_some(),
                    request_label,
                    quick,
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
                let allowed = ok && p.feed_allowed(&b.server, d);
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
            "done":"unreadTransition","reviewNotices":"countOnly","outline":"personalInbox",
            "readOnly":true,"nativeDecisions":"singlePermissionOnly"})
    }
}
impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort();
    }
}
