//! Native reader for one verified (local server ID, first-party subject, auth epoch).
//! Inputs from IPC are object IDs and validated page edges, never documents, frames or grants.
use connector_net::{NetError, ReadRoute, ResourceId, Server, Window};
use connector_sync::{
    online::ShareReferences,
    scheduler::{Priority, Scheduler},
    store::{Limits, Store},
    AccessClass, HttpWindow, Identity, PageKey, Pane, Protocol, ReadTicket, ReaderStatus,
    ReaderView, Session, SocketScope, SyncError,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{watch, Semaphore};

mod discovery;
mod shares;
mod socket;
#[cfg(all(test, debug_assertions))]
mod tests;

type Result<T> = std::result::Result<T, String>;
type Hint = Arc<dyn Fn(&'static str) + Send + Sync>;
type AccessLost = Arc<dyn Fn(Option<&str>) + Send + Sync>;
type Completed = Arc<dyn Fn(&str, &str) + Send + Sync>;
type WindowId = (String, PageKey);
const MAX_PANES: usize = 64;
const MAX_FLIGHTS: usize = 32;
const MAX_READS_PER_WINDOW: usize = 24;
const RATE_WINDOW: Duration = Duration::from_secs(10);
const COALESCE: Duration = Duration::from_secs(2);
const RECENT_SECS: i64 = 15 * 60;
const MAX_RECENT: usize = 50;
const MAX_CANDIDATES: usize = 320;
const ACTIVE_EVIDENCE: Duration = Duration::from_secs(180);
const QUANTUM: Duration = Duration::from_secs(30);
static NEXT_VIEW: AtomicU64 = AtomicU64::new(1);
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const MOBILE: bool = cfg!(any(
    target_os = "android",
    target_os = "ios",
    target_env = "ohos"
));

fn now() -> i64 {
    // Negative is deliberately rejected by Session, including on a pre-epoch system clock.
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(-1)
}
fn sync_error(e: SyncError) -> String {
    format!("reader{e}")
}
fn page_key(before: Option<i64>) -> Result<PageKey> {
    match before {
        None => Ok(PageKey::Tail),
        Some(n @ 1..=MAX_SAFE) => Ok(PageKey::Before(n)),
        _ => Err("invalidReaderEdge".into()),
    }
}
fn hidden(status: ReaderStatus, revision: u64) -> Value {
    json!({"status":status,"confirmedAt":null,"expiresAt":null,"rows":[],"beforeSeq":null,"anchorLost":false,
        "revision":revision,"gap":true,"readOnly":true,"stream":[],"tracking":"untracked","onlineShares":[]})
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Phase {
    Active,
    Paused,
    Cancelled,
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum Tracking {
    None,
    Pending,
    Messages,
}
struct Demand {
    pane: Pane,
    retry_tail: Option<Instant>,
    refresh_tail: bool,
    tail: Option<(Protocol, Instant)>,
    tracking: Tracking,
    denied: bool,
    unavailable: bool,
    last_success: Option<(PageKey, Instant)>,
}
#[derive(Copy, Clone, PartialEq, Eq)]
enum FlightState {
    Waiting,
    Published,
    Stale,
}
struct Flight {
    signal: watch::Sender<FlightState>,
    pane: Pane,
}
struct SocketRun {
    stop: watch::Sender<bool>,
}
/// Host views are separate from the one shared data pane for each narrator.
struct Viewport {
    narrator: String,
    manual: bool,
}
#[derive(Clone, Copy)]
struct RecentVisit {
    at: i64,
    mono: Instant,
}
impl RecentVisit {
    fn until(self) -> i64 {
        self.at.saturating_add(RECENT_SECS)
    }
    fn remaining(self, wall: i64, mono: Instant) -> Duration {
        if wall < self.at || wall >= self.until() {
            return Duration::ZERO;
        }
        Duration::from_secs((self.until() - wall) as u64).min(
            Duration::from_secs(RECENT_SECS as u64)
                .saturating_sub(mono.saturating_duration_since(self.mono)),
        )
    }
}
/// Automatic document access and completion metadata are separate policy decisions.
#[derive(Default, Clone, Copy, Eq, PartialEq)]
pub(crate) struct Follow {
    pub active: bool,
    pub unread: bool,
    pub notify_done: bool,
}
#[derive(Default)]
struct FollowPlan {
    priorities: BTreeMap<String, Priority>,
    desired: Vec<String>,
    // Learning the protocol must not rotate away a just-fetched window when the
    // effective capacity did not change (e.g. a one-slot or legacy deployment).
    limits: Option<usize>,
    planned_at: Option<Instant>,
}
struct Inner {
    session: Session,
    shares: ShareReferences,
    bound: Option<Server>,
    phase: Phase,
    panes: BTreeMap<String, Demand>,
    views: BTreeMap<u64, Viewport>,
    legacy: BTreeSet<String>,
    recent: BTreeMap<String, RecentVisit>,
    active: discovery::Scan,
    unread: discovery::Scan,
    flights: BTreeMap<WindowId, Arc<Flight>>,
    history: VecDeque<Instant>,
    scheduler: Scheduler,
    plan: FollowPlan,
    follow: Follow,
    streaming: bool,
    coordinator: Option<Arc<SocketRun>>,
    next_scan: Option<Instant>,
    unsupported: bool,
    completed: Option<Completed>,
    // ID-only withdrawal ledger: survives a same-binding pause, never a revocation.
    notified: BTreeMap<String, Instant>,
    suppressed: BTreeSet<String>,
    family: Option<Protocol>,
    hot: usize,
    total: usize,
    untracked: usize,
    run: Option<Arc<SocketRun>>,
    scope: Option<SocketScope>,
    next_socket: Option<Instant>,
    socket_failures: u8,
    ever_connected: bool,
    hint: Option<Hint>,
    access_lost: Option<AccessLost>,
    limits: Option<Limits>,
}
impl Inner {
    fn new(session: Session) -> Self {
        let shares = ShareReferences::new(session.identity().clone());
        Self {
            session,
            shares,
            bound: None,
            phase: Phase::Active,
            panes: BTreeMap::new(),
            views: BTreeMap::new(),
            legacy: BTreeSet::new(),
            recent: BTreeMap::new(),
            active: discovery::Scan::default(),
            unread: discovery::Scan::default(),
            flights: BTreeMap::new(),
            history: VecDeque::new(),
            scheduler: Scheduler::default(),
            plan: FollowPlan::default(),
            follow: Follow::default(),
            streaming: false,
            coordinator: None,
            next_scan: None,
            unsupported: false,
            completed: None,
            notified: BTreeMap::new(),
            suppressed: BTreeSet::new(),
            family: None,
            hot: if MOBILE { 6 } else { 12 },
            total: if MOBILE { 16 } else { 48 },
            untracked: 0,
            run: None,
            scope: None,
            next_socket: None,
            socket_failures: 0,
            ever_connected: false,
            hint: None,
            access_lost: None,
            limits: None,
        }
    }
    fn open(&mut self, id: &str) -> Result<Pane> {
        if let Some(d) = self.panes.get(id) {
            return Ok(d.pane.clone());
        }
        if self.panes.len() >= MAX_PANES {
            return Err("readerPaneBudget".into());
        }
        // First-party history proves read access to this window, not ordinary ownership.
        let pane = self
            .session
            .open(id, AccessClass::OnlineOnly, now())
            .map_err(sync_error)?;
        self.panes.insert(
            id.to_owned(),
            Demand {
                pane: pane.clone(),
                retry_tail: None,
                refresh_tail: false,
                tail: None,
                tracking: Tracking::None,
                denied: false,
                unavailable: false,
                last_success: None,
            },
        );
        Ok(pane)
    }
    fn view_current(&self, n: &str, handle: u64) -> bool {
        self.views.get(&handle).is_some_and(|v| v.narrator == n)
    }
    fn note_view(&mut self, n: &str, handle: u64, value: &Value, wall: i64, mono: Instant) {
        if wall < 0
            || !matches!(
                value["status"].as_str(),
                Some("online" | "syncing" | "offline")
            )
            || !value["confirmedAt"].is_i64()
        {
            return;
        }
        let Some(v) = self.views.get_mut(&handle) else {
            return;
        };
        if v.narrator != n || !std::mem::take(&mut v.manual) {
            return;
        }
        self.recent
            .insert(n.to_owned(), RecentVisit { at: wall, mono });
        if self.recent.len() > MAX_RECENT {
            let oldest = self
                .recent
                .iter()
                .min_by_key(|(_, r)| r.mono)
                .map(|(id, _)| id.clone());
            if let Some(id) = oldest {
                self.recent.remove(&id);
            }
        }
    }
    fn visible(&self, id: &str) -> bool {
        self.legacy.contains(id) || self.views.values().any(|v| v.narrator == id)
    }
    fn priorities(&self, wall: i64, mono: Instant) -> BTreeMap<String, Priority> {
        let mut desired = BTreeMap::new();
        for (n, visit) in &self.recent {
            if !visit.remaining(wall, mono).is_zero() {
                desired.insert(n.clone(), Priority::Recent);
            }
        }
        for (warm, scan, priority) in [
            (self.follow.unread, &self.unread, Priority::CompletedUnread),
            (self.follow.active, &self.active, Priority::RunningOrWaiting),
        ] {
            if !warm {
                continue;
            }
            for (n, evidence) in &scan.ids {
                if mono.saturating_duration_since(evidence.at) < ACTIVE_EVIDENCE {
                    desired.insert(n.clone(), priority);
                }
            }
        }
        for n in self
            .legacy
            .iter()
            .chain(self.views.values().map(|v| &v.narrator))
        {
            desired.insert(n.clone(), Priority::Visible);
        }
        desired
    }
    fn drop_pane(&mut self, id: &str) {
        self.shares.forget(id);
        self.forget_flights(Some(id));
        if let Some(d) = self.panes.remove(id) {
            self.session.close(&d.pane);
        }
    }
    fn replan(&mut self, wall: i64, mono: Instant) {
        self.active.expire(mono);
        self.unread.expire(mono);
        let demand = self.priorities(wall, mono);
        let limit = match self.family {
            Some(Protocol::Blocks) => self.hot.min(self.total),
            _ => self.hot.min(self.total).min(5),
        };
        let ready: BTreeMap<_, _> = demand
            .iter()
            .filter(|(n, p)| {
                (self.streaming || **p != Priority::Recent)
                    && !self.suppressed.contains(*n)
                    && self
                        .panes
                        .get(*n)
                        .is_none_or(|d| !d.denied && !d.unavailable)
            })
            .map(|(n, &p)| (n.clone(), p))
            .collect();
        if self.plan.priorities != ready
            || self.plan.limits != Some(limit)
            || self
                .plan
                .planned_at
                .is_none_or(|at| mono.saturating_duration_since(at) >= QUANTUM)
        {
            // HTTP warm-up and WS share one hot budget. The HTTP-only path does not
            // turn MRU history into network demand or grant permission to open a socket.
            self.plan.desired = if self.streaming || self.follow.active || self.follow.unread {
                self.scheduler.messages(&ready, limit)
            } else {
                vec![]
            };
            self.plan.priorities = ready;
            self.plan.limits = Some(limit);
            self.plan.planned_at = Some(mono);
        }
        let cold: Vec<_> = self
            .panes
            .keys()
            .filter(|n| !self.visible(n) && !self.plan.desired.contains(n))
            .cloned()
            .collect();
        for id in cold {
            self.drop_pane(&id);
        }
        self.untracked = demand
            .keys()
            .filter(|n| {
                !self
                    .panes
                    .get(*n)
                    .is_some_and(|d| d.tracking == Tracking::Messages)
            })
            .count();
    }
    fn next_expiry(&self, wall: i64, mono: Instant) -> Option<Instant> {
        self.recent
            .values()
            .filter_map(|r| {
                let span = r.remaining(wall, mono);
                (!span.is_zero()).then(|| mono + span)
            })
            .chain(
                self.active
                    .ids
                    .values()
                    .chain(self.unread.ids.values())
                    .map(|e| e.at + ACTIVE_EVIDENCE)
                    .filter(|&t| t > mono),
            )
            .min()
    }
    fn holds(&self, pane: &Pane) -> bool {
        self.panes
            .get(pane.narrator_id())
            .is_some_and(|d| d.pane.epoch() == pane.epoch())
    }
    fn flight_current(&self, id: &WindowId, f: &Arc<Flight>) -> bool {
        self.phase == Phase::Active
            && self.holds(&f.pane)
            && self.flights.get(id).is_some_and(|v| Arc::ptr_eq(v, f))
    }
    fn forget_flights(&mut self, id: Option<&str>) {
        self.flights.retain(|(n, _), f| {
            if id.is_none_or(|id| id == n) {
                f.signal.send_replace(FlightState::Stale);
                false
            } else {
                true
            }
        });
    }
    fn stop_socket(&mut self) {
        if let Some(run) = self.run.take() {
            run.stop.send_replace(true);
        }
        if let Some(scope) = self.scope.take() {
            let _ = self.session.socket_lost(&scope);
        }
        for d in self.panes.values_mut() {
            d.tracking = Tracking::None;
        }
    }
    fn stop_coordinator(&mut self) {
        if let Some(run) = self.coordinator.take() {
            run.stop.send_replace(true);
        }
    }
    fn clear_proofs(&mut self) {
        self.shares.clear();
        self.family = None;
        self.plan = FollowPlan::default();
        for d in self.panes.values_mut() {
            d.tail = None;
            d.retry_tail = None;
            d.refresh_tail = false;
            d.tracking = Tracking::None;
            d.last_success = None;
        }
    }
    fn clear_discovery(&mut self) {
        self.active.clear();
        self.unread.clear();
        self.next_scan = None;
    }
    fn pause(&mut self) {
        if self.phase == Phase::Cancelled {
            return;
        }
        self.phase = Phase::Paused;
        self.stop_coordinator();
        self.stop_socket();
        self.forget_flights(None);
        self.clear_discovery();
        self.clear_proofs();
        self.session.disconnect();
    }
    fn freeze(&mut self) {
        self.pause();
        self.phase = Phase::Cancelled;
        self.views.clear();
        self.legacy.clear();
        self.recent.clear();
        self.notified.clear();
        let _ = self.session.lock(now());
        self.bound = None;
    }
    fn deny(&mut self, id: &str) {
        self.shares.forget(id);
        self.forget_flights(Some(id));
        self.recent.remove(id);
        self.active.remove(id);
        self.unread.remove(id);
        self.notified.remove(id);
        if self.suppressed.len() < MAX_CANDIDATES {
            self.suppressed.insert(id.to_owned());
        }
        if self.session.deny(id, now()).is_err() {
            self.freeze();
            return;
        }
        if let Some(d) = self.panes.get_mut(id) {
            d.denied = true;
            d.tail = None;
            d.last_success = None;
            d.tracking = Tracking::None;
        }
    }
    fn domain_unavailable(&mut self) {
        self.unsupported = true;
        self.stop_coordinator();
        self.stop_socket();
        self.clear_discovery();
        self.clear_proofs();
        self.forget_flights(None);
        let ids: Vec<_> = self.panes.keys().cloned().collect();
        for n in ids {
            self.deny(&n);
        }
    }
    fn tail_success(&mut self, pane: &Pane, family: Protocol) {
        if self.family.is_some_and(|f| f != family) {
            // Mixed wire families are not a negotiated deployment change.
            self.domain_unavailable();
            return;
        }
        self.family = Some(family);
        if let Some(d) = self.panes.get_mut(pane.narrator_id()) {
            d.tail = Some((family, Instant::now()));
            d.refresh_tail = false;
            d.retry_tail = None;
            self.suppressed.remove(pane.narrator_id());
        }
    }
    fn jitter(&self) -> u64 {
        self.session
            .identity()
            .server_id()
            .bytes()
            .fold(0_u64, |v, b| (v * 31 + u64::from(b)) % 4)
    }
    fn project(&mut self, pane: &Pane, key: PageKey, online: bool) -> Result<Value> {
        if self.phase == Phase::Cancelled {
            return Ok(hidden(ReaderStatus::Locked, self.session.revision()));
        }
        if !self.holds(pane) {
            return Err("staleReader".into());
        }
        let d = &self.panes[pane.narrator_id()];
        if d.unavailable || self.unsupported {
            return Ok(hidden(ReaderStatus::Unavailable, self.session.revision()));
        }
        if d.denied {
            return Ok(hidden(ReaderStatus::LostAccess, self.session.revision()));
        }
        let online = online && self.phase == Phase::Active;
        if online
            && !self
                .bound
                .as_ref()
                .is_some_and(|net| self.check_net(net).is_ok())
        {
            return Ok(hidden(ReaderStatus::Locked, self.session.revision()));
        }
        let when = now();
        let mut view: ReaderView = match self.session.view(pane, key, when, online) {
            Ok(view) => view,
            Err(SyncError::NoEarlierPage) if !online => {
                return Ok(hidden(ReaderStatus::Locked, self.session.revision()));
            }
            Err(error) => return Err(sync_error(error)),
        };
        let tracking = if online { d.tracking } else { Tracking::None };
        let surface = matches!(view.status, ReaderStatus::Syncing | ReaderStatus::Online) && online;
        // A temporarily growing overlay may exceed the host window before its merged
        // REST refresh completes. Keep the first row/earlier-page boundary stable.
        let omitted = view.rows.len().saturating_sub(100);
        if omitted != 0 {
            view.rows.truncate(100);
            view.gap = true;
        }
        let mut result = serde_json::to_value(&view).map_err(|_| "readerProjection")?;
        result["omittedRows"] = omitted.into();
        result["source"] = if surface {
            json!("online")
        } else if matches!(view.status, ReaderStatus::Offline) {
            json!("cache")
        } else {
            Value::Null
        };
        result["tracking"] = (if !surface || key != PageKey::Tail {
            "untracked"
        } else {
            match tracking {
                Tracking::Pending => "awaitingAck",
                Tracking::Messages if !view.gap && self.session.tracks_messages(pane, when) => {
                    "messages"
                }
                Tracking::None | Tracking::Messages => "untracked",
            }
        })
        .into();
        result["stream"] = if result["tracking"] == "messages" {
            serde_json::to_value(self.session.stream_view(pane, when).map_err(sync_error)?)
                .map_err(|_| "readerProjection")?
        } else {
            json!([])
        };
        result["onlineShares"] = if surface {
            let visible: Vec<_> = view
                .rows
                .iter()
                .filter(|row| row.stream == pane.narrator_id())
                .map(|row| row.id.as_str())
                .collect();
            serde_json::to_value(self.shares.project(
                pane.narrator_id(),
                key,
                &visible,
                Instant::now(),
            ))
            .map_err(|_| "readerProjection")?
        } else {
            json!([])
        };
        result["untracked"] = self.untracked.into();
        result["readOnly"] = true.into();
        result["discovery"] = self.active.status(self.unsupported);
        result["unreadDiscovery"] = self.unread.status(self.unsupported);
        Ok(result)
    }
    fn check_net(&self, net: &Server) -> Result<()> {
        let bound = self.bound.as_ref().ok_or("readerTransportNotBound")?;
        if !bound.same_connection(net) {
            return Err("readerTransportMismatch".into());
        }
        if !net.is_verified_subject(self.session.identity().user_id()) {
            return Err("readerNotVerified".into());
        }
        Ok(())
    }
    fn issue(&mut self, stamp: Instant) -> Result<()> {
        while self
            .history
            .front()
            .is_some_and(|t| stamp.saturating_duration_since(*t) >= RATE_WINDOW)
        {
            self.history.pop_front();
        }
        if self.history.len() >= MAX_READS_PER_WINDOW {
            return Err("readerRateLimited".into());
        }
        self.history.push_back(stamp);
        Ok(())
    }
}

pub(crate) struct Reader {
    state: Mutex<Inner>,
    permits: Semaphore,
    changed: watch::Sender<()>,
}
impl Reader {
    pub fn new(identity: Identity) -> Self {
        Self::from_session(Session::memory(identity))
    }
    fn from_session(session: Session) -> Self {
        Self {
            state: Mutex::new(Inner::new(session)),
            permits: Semaphore::new(2),
            changed: watch::channel(()).0,
        }
    }
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn bind_transport(&self, net: &Server) -> Result<()> {
        let mut s = self.inner();
        if s.phase != Phase::Active {
            return Err("readerInactive".into());
        }
        if s.bound.is_some() {
            return s.check_net(net);
        }
        if !net.is_verified_subject(s.session.identity().user_id()) {
            return Err("readerNotVerified".into());
        }
        s.bound = Some(net.clone());
        Ok(())
    }
    pub fn install_store(&self, store: Store) -> Result<()> {
        let mut s = self.inner();
        if s.phase != Phase::Active {
            return Err("readerInactive".into());
        }
        s.check_net(s.bound.as_ref().ok_or("readerTransportNotBound")?)?;
        s.stop_socket();
        s.forget_flights(None);
        s.clear_proofs();
        s.panes.clear();
        s.session.disconnect();
        let session = Session::with_store(s.session.identity().clone(), store, now())
            .and_then(|mut next| {
                if let Some(limits) = s.limits {
                    next.set_cache_limits(limits, now())?;
                }
                Ok(next)
            })
            .map_err(sync_error);
        match session {
            Ok(next) => s.session = next,
            Err(e) => {
                s.freeze();
                return Err(e);
            }
        }
        self.changed.send_replace(());
        Ok(())
    }
    /// The caller supplies limits already intersected with device and per-NF data policy.
    pub fn apply_cache_limits(&self, limits: Limits) -> Result<()> {
        let mut s = self.inner();
        if s.phase == Phase::Cancelled {
            return Err("readerInactive".into());
        }
        if s.limits == Some(limits) {
            return Ok(());
        }
        // Changing disk policy does not cancel an existing online subscription.
        s.forget_flights(None);
        if let Err(e) = s.session.set_cache_limits(limits, now()) {
            s.freeze();
            return Err(sync_error(e));
        }
        s.limits = Some(limits);
        self.changed.send_replace(());
        Ok(())
    }
    /// The host erases the detached encrypted files/slots after this returns. A paused or
    /// revoked instance remains so; clearing the cache never revalidates a credential.
    pub fn clear_cache(&self) -> Result<()> {
        let mut s = self.inner();
        s.stop_socket();
        s.clear_proofs();
        s.forget_flights(None);
        s.panes.clear();
        s.session = Session::memory(s.session.identity().clone());
        if let Some(limits) = s.limits {
            if let Err(e) = s.session.set_cache_limits(limits, now()) {
                s.freeze();
                return Err(sync_error(e));
            }
        }
        match s.phase {
            Phase::Paused => s.session.disconnect(),
            Phase::Cancelled => {
                let _ = s.session.lock(now());
            }
            Phase::Active => {}
        }
        self.changed.send_replace(());
        Ok(())
    }
    pub fn set_hint(&self, f: Hint) {
        self.inner().hint = Some(f);
    }
    /// A stable revision signals a completed turn. An empty revision retracts a prior
    /// notification after explicit contrary evidence, never just a missing page.
    pub fn set_completed(&self, f: Completed) {
        self.inner().completed = Some(f);
    }
    pub fn set_access_lost(&self, f: AccessLost) {
        self.inner().access_lost = Some(f);
    }
    pub fn set_budget(&self, hot: usize, total: usize) -> Result<()> {
        if hot > 50 || total > 100 || hot > total {
            return Err("invalidReaderBudget".into());
        }
        let mut s = self.inner();
        s.hot = hot.min(if MOBILE { 6 } else { 12 });
        s.total = total.min(if MOBILE { 16 } else { 48 });
        if s.hot == 0 {
            s.stop_socket();
        }
        s.replan(now(), Instant::now());
        self.changed.send_replace(());
        Ok(())
    }
    /// A background demand, legacy read or prefetched tail is not a visible reader.
    /// Notification delivery can hold the policy lock: never wait for a reader here.
    pub(crate) fn is_viewing(&self, target: &str) -> bool {
        self.state.try_lock().is_ok_and(|s| {
            s.phase == Phase::Active && s.views.values().any(|view| view.narrator == target)
        })
    }
    pub fn hide_views(&self) {
        let mut s = self.inner();
        s.shares.clear();
        s.views.clear();
        s.legacy.clear();
        s.replan(now(), Instant::now());
        self.changed.send_replace(());
    }
    /// Called only after an independent first-party `/me` and the binding CAS succeed.
    /// No plaintext or tail/socket evidence survives pause, but the current cache and MRU can.
    pub fn resume(&self, net: &Server, identity: &Identity) -> Result<()> {
        let mut s = self.inner();
        if s.phase != Phase::Paused
            || s.session.identity() != identity
            || !net.is_verified_subject(identity.user_id())
        {
            return Err("readerNotVerified".into());
        }
        s.session.reconnect(identity, now()).map_err(sync_error)?;
        s.phase = Phase::Active;
        s.bound = Some(net.clone());
        s.next_socket = None;
        s.socket_failures = 0;
        self.changed.send_replace(());
        Ok(())
    }
    pub fn suspended_cache_secs(&self) -> u64 {
        self.inner().session.suspended_cache_secs(now())
    }
    pub fn detach_suspended_store(&self) -> bool {
        let mut s = self.inner();
        if s.phase != Phase::Paused {
            return false;
        }
        s.session.detach_suspended_store();
        true
    }
    pub fn is_paused(&self) -> bool {
        self.inner().phase == Phase::Paused
    }
    pub fn tracking_status(&self) -> Value {
        let s = self.inner();
        json!({"discovery":s.active.status(s.unsupported), "unreadDiscovery":s.unread.status(s.unsupported),
            "warmingActive":s.follow.active, "warmingUnread":s.follow.unread,
            "completionMetadata":s.follow.notify_done,
            "untracked":s.untracked,"streamingAllowed":s.streaming})
    }
    pub fn pause(&self) {
        self.inner().pause();
        self.changed.send_replace(());
    }
    pub fn cancel(&self) {
        self.inner().freeze();
        self.changed.send_replace(());
    }
    /// End this instance before tighter private-storage policy can be observed. Rebuild
    /// with a fresh grant; the old native core cannot return an already-rendered value.
    pub fn disable_cache(&self) {
        self.cancel();
    }
    pub fn deny(&self, narrator: &str) {
        self.inner().deny(narrator);
        self.changed.send_replace(());
    }
    pub fn release(&self, narrator: &str, handle: Option<u64>) {
        let mut s = self.inner();
        if let Some(h) = handle {
            if !s.view_current(narrator, h) {
                return;
            }
            s.views.remove(&h);
        } else {
            s.legacy.remove(narrator);
        }
        if !s.visible(narrator) {
            s.shares.forget(narrator);
        }
        s.replan(now(), Instant::now());
        if !s.priorities(now(), Instant::now()).contains_key(narrator) {
            s.drop_pane(narrator);
        }
        self.changed.send_replace(());
    }
    pub fn recent(&self, online: bool) -> Value {
        let mut s = self.inner();
        let wall = now();
        let prepared = if online {
            s.prepared_unread(wall, Instant::now())
        } else {
            Vec::new()
        };
        let mut items: Vec<_> = s.recent.iter().filter(|(_, r)| wall >= r.at).collect();
        items.sort_by(|(n1, a), (n2, b)| b.mono.cmp(&a.mono).then_with(|| n1.cmp(n2)));
        json!({"items": items.into_iter().map(|(n, r)| json!({"narratorId":n,"lastViewedAt":r.at,"trackingUntil":r.until()})).collect::<Vec<_>>(),
            "preparedUnread": prepared})
    }
    pub fn forget_recent(&self, narrator: Option<&str>) {
        let mut s = self.inner();
        if let Some(n) = narrator {
            s.recent.remove(n);
        } else {
            s.recent.clear();
        }
        s.replan(now(), Instant::now());
        self.changed.send_replace(());
    }
    pub fn open_view(&self, narrator: &str, manual: bool, online: bool) -> Result<Value> {
        ResourceId::parse(narrator).map_err(|_| "invalidNarrator")?;
        let mut s = self.inner();
        if s.phase == Phase::Cancelled {
            return Ok(
                json!({"paneHandle":null,"preview":hidden(ReaderStatus::Locked, s.session.revision())}),
            );
        }
        if s.views.len() >= MAX_PANES {
            return Err("readerPaneBudget".into());
        }
        let handle = NEXT_VIEW
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n <= MAX_SAFE as u64).then(|| n + 1)
            })
            .map_err(|_| "readerPaneExhausted")?;
        let preview = Self::cached(&mut s, narrator, online)?;
        s.views.insert(
            handle,
            Viewport {
                narrator: narrator.to_owned(),
                manual,
            },
        );
        s.note_view(narrator, handle, &preview, now(), Instant::now());
        self.changed.send_replace(());
        Ok(json!({"paneHandle":handle,"preview":preview}))
    }
    fn cached(s: &mut Inner, narrator: &str, online: bool) -> Result<Value> {
        if s.unsupported {
            return Ok(hidden(ReaderStatus::Unavailable, s.session.revision()));
        }
        if let Some(d) = s.panes.get(narrator) {
            if d.denied {
                return Ok(hidden(ReaderStatus::LostAccess, s.session.revision()));
            }
            if online && s.phase == Phase::Active && d.tail.is_some() {
                // An online-only pane is not an offline cache entry. Project the current
                // authorized window under the same ACL and expiry gates as reader.preview.
                let pane = d.pane.clone();
                return s.project(&pane, PageKey::Tail, true);
            }
        }
        let view = s.session.cached_tail(narrator, now()).map_err(sync_error)?;
        if matches!(view.status, ReaderStatus::Offline) {
            let mut result = serde_json::to_value(view).map_err(|_| "readerProjection")?;
            result["source"] = "cache".into();
            result["readOnly"] = true.into();
            result["tracking"] = "untracked".into();
            return Ok(result);
        }
        let status = match view.status {
            ReaderStatus::Locked if online => ReaderStatus::FirstSync,
            status => status,
        };
        Ok(hidden(status, view.revision))
    }
    pub fn preview(
        &self,
        narrator: &str,
        handle: u64,
        before: Option<i64>,
        online: bool,
    ) -> Result<Value> {
        let key = page_key(before)?;
        let mut s = self.inner();
        if !s.view_current(narrator, handle) {
            return Ok(hidden(ReaderStatus::Locked, s.session.revision()));
        }
        if let Some(p) = s.panes.get(narrator).map(|d| d.pane.clone()) {
            return s.project(&p, key, online);
        }
        if key == PageKey::Tail {
            return Self::cached(&mut s, narrator, online);
        }
        Ok(hidden(ReaderStatus::Locked, s.session.revision()))
    }
    /// Invoked only after the service rechecks its outer publication generations.
    pub fn finish_view(
        &self,
        narrator: &str,
        handle: u64,
        before: Option<i64>,
        result: Value,
    ) -> Result<Value> {
        let mut s = self.inner();
        if !s.view_current(narrator, handle) {
            return Ok(hidden(ReaderStatus::Locked, s.session.revision()));
        }
        // ACL events (including a child's revocation) can arrive between the HTTP completion
        // and the service publication lock. Re-project at the current Session gate before IPC.
        let value = if result["confirmedAt"].is_i64() {
            if s.phase != Phase::Active {
                return Ok(hidden(ReaderStatus::Locked, s.session.revision()));
            }
            let Some(pane) = s.panes.get(narrator).map(|d| d.pane.clone()) else {
                return Ok(hidden(ReaderStatus::Locked, s.session.revision()));
            };
            s.project(&pane, page_key(before)?, true)?
        } else {
            result
        };
        if before.is_none() {
            s.note_view(narrator, handle, &value, now(), Instant::now());
            self.changed.send_replace(());
        }
        Ok(value)
    }
    /// No network, no new authorization and no online-only plaintext, even if a Server exists.
    pub fn snapshot(&self, narrator: &str, before: Option<i64>) -> Result<Value> {
        ResourceId::parse(narrator).map_err(|_| "invalidNarrator")?;
        let key = page_key(before)?;
        let mut s = self.inner();
        let Some(pane) = s.panes.get(narrator).map(|d| d.pane.clone()) else {
            return Ok(hidden(
                if s.phase == Phase::Active {
                    ReaderStatus::FirstSync
                } else {
                    ReaderStatus::Locked
                },
                s.session.revision(),
            ));
        };
        s.project(&pane, key, false)
    }
    #[cfg(all(test, debug_assertions))]
    pub async fn read(
        self: &Arc<Self>,
        net: &Server,
        narrator: &str,
        before: Option<i64>,
    ) -> Result<Value> {
        self.read_scoped(net, narrator, before, None).await
    }
    pub async fn read_scoped(
        self: &Arc<Self>,
        net: &Server,
        narrator: &str,
        before: Option<i64>,
        handle: Option<u64>,
    ) -> Result<Value> {
        ResourceId::parse(narrator).map_err(|_| "invalidNarrator")?;
        let key = page_key(before)?;
        let (pane, flight, leader) = {
            let mut s = self.inner();
            if handle.is_some_and(|h| !s.view_current(narrator, h)) {
                return Ok(hidden(ReaderStatus::Locked, s.session.revision()));
            }
            if s.phase != Phase::Active {
                drop(s);
                return if let Some(h) = handle {
                    self.preview(narrator, h, before, false)
                } else {
                    self.snapshot(narrator, before)
                };
            }
            if s.unsupported {
                return Ok(hidden(ReaderStatus::Unavailable, s.session.revision()));
            }
            s.check_net(net)?;
            let pane = s.open(narrator)?;
            if handle.is_none() {
                s.legacy.insert(narrator.to_owned());
            }
            if s.panes[narrator].denied || s.panes[narrator].unavailable {
                return s.project(&pane, key, true);
            }
            s.session
                .set_anchor(&pane, key, None, before.is_some(), false)
                .map_err(sync_error)?;
            if (key != PageKey::Tail || !s.panes[narrator].refresh_tail)
                && s.panes[narrator]
                    .last_success
                    .is_some_and(|(k, t)| k == key && t.elapsed() < COALESCE)
            {
                return s.project(&pane, key, true);
            }
            let id = (narrator.to_owned(), key);
            let (flight, leader) = Self::flight(&mut s, id, pane.clone())?;
            (pane, flight, leader)
        };
        let id = (narrator.to_owned(), key);
        if leader {
            self.drive_read(net, &id, &flight, true).await?;
        } else {
            let mut rx = flight.signal.subscribe();
            let status = *rx
                .wait_for(|st| *st != FlightState::Waiting)
                .await
                .map_err(|_| "staleReader")?;
            if status != FlightState::Published {
                return Err("staleReader".into());
            }
        }
        let mut s = self.inner();
        if handle.is_some_and(|h| !s.view_current(narrator, h)) {
            return Ok(hidden(ReaderStatus::Locked, s.session.revision()));
        }
        // Recheck after the last await. An invalidated transport is never sufficient for any
        // online projection, even if its old HTTP future yielded a successful body.
        if s.phase == Phase::Active {
            s.check_net(net)?;
        }
        s.project(&pane, key, true)
    }
    fn flight(s: &mut Inner, id: WindowId, pane: Pane) -> Result<(Arc<Flight>, bool)> {
        if let Some(f) = s.flights.get(&id) {
            return Ok((f.clone(), false));
        }
        if s.flights.len() >= MAX_FLIGHTS {
            return Err("readerQueueFull".into());
        }
        let f = Arc::new(Flight {
            signal: watch::channel(FlightState::Waiting).0,
            pane,
        });
        s.flights.insert(id, f.clone());
        Ok((f, true))
    }
    async fn drive_read(
        self: &Arc<Self>,
        net: &Server,
        id: &WindowId,
        f: &Arc<Flight>,
        foreground: bool,
    ) -> Result<()> {
        let mut guard = ReadGuard {
            reader: self,
            id: id.clone(),
            flight: f.clone(),
            ticket: None,
            published: false,
        };
        let mut cancel = f.signal.subscribe();
        let _permit = tokio::select! { biased;
            _=cancel.wait_for(|v| *v!=FlightState::Waiting)=>return Err("staleReader".into()),
            p=self.permits.acquire()=>p.map_err(|_| "readerStopped")?,
        };
        let ticket = {
            let mut s = self.inner();
            if !s.flight_current(id, f) {
                return Err("staleReader".into());
            }
            s.check_net(net)?;
            s.issue(Instant::now())?;
            s.session
                .begin_read(&f.pane, id.1, now())
                .map_err(sync_error)?
        };
        guard.ticket = Some(ticket.clone());
        let req = ticket.request();
        let window = match req.before_seq {
            None => Window::Tail,
            Some(n) if foreground => Window::Before {
                seq: u64::try_from(n).map_err(|_| "invalidReaderEdge")?,
                message_version: req.message_version,
            },
            Some(_) => return Err("readerForegroundOnly".into()),
        };
        let route = ReadRoute::Document {
            narrator: ResourceId::parse(&req.narrator_id).map_err(|_| "invalidNarrator")?,
            window,
            limit: u16::from(req.limit),
        };
        let reply = tokio::select! { biased;
            _=cancel.wait_for(|v| *v!=FlightState::Waiting)=>return Err("staleReader".into()),
            r=async { if req.before_seq.is_some() {net.read_foreground(route).await} else {net.read(route).await} }=>r,
        };
        let mut loss = None;
        {
            let mut s = self.inner();
            if !s.flight_current(id, f) {
                return Err("staleReader".into());
            }
            match reply {
                Ok(r) => {
                    s.check_net(net)?;
                    let result = s.session.finish_read(
                        &ticket,
                        HttpWindow {
                            status: 200,
                            content_type: r.content_type(),
                            cache_control: r.cache_control(),
                            body: r.body(),
                            retry_after_secs: None,
                        },
                        now(),
                    );
                    match result {
                        Ok(()) => {
                            // Keep capabilities out of the normal sync projection/cache. Capture
                            // only after its complete, authorized HTTP window was accepted.
                            if s.visible(&id.0)
                                && s.shares
                                    .capture(
                                        &id.0,
                                        id.1,
                                        req.limit,
                                        net.endpoint().canonical(),
                                        r.body(),
                                        Instant::now(),
                                    )
                                    .is_err()
                            {
                                s.shares.forget(&id.0);
                            }
                            if let Some(d) = s.panes.get_mut(&id.0) {
                                d.last_success = Some((id.1, Instant::now()));
                            }
                            if id.1 == PageKey::Tail {
                                #[derive(serde::Deserialize)]
                                struct Family {
                                    protocol: Option<u64>,
                                }
                                // Read only after the complete family-specific window has been validated.
                                let family = match serde_json::from_slice::<Family>(r.body())
                                    .map(|p| p.protocol)
                                {
                                    Ok(None) => Protocol::Tree,
                                    Ok(Some(2)) => Protocol::Blocks,
                                    _ => return Err("readerUnsupported".into()),
                                };
                                s.tail_success(&f.pane, family);
                            }
                        }
                        Err(SyncError::Unsupported) => {
                            Self::unavailable(&mut s, &id.0);
                        }
                        Err(SyncError::Locked | SyncError::Storage) => {
                            s.freeze();
                            loss = Some((s.access_lost.clone(), None));
                        }
                        Err(SyncError::NeedsRefresh) => {}
                        Err(e) => return Err(sync_error(e)),
                    }
                }
                Err(NetError::Forbidden | NetError::NotFound) => {
                    s.deny(&id.0);
                    loss = Some((s.access_lost.clone(), Some(id.0.clone())));
                }
                Err(
                    NetError::Unauthorized(_)
                    | NetError::NotVerified
                    | NetError::AccountMismatch
                    | NetError::RequiresProbe,
                ) => {
                    s.freeze();
                    loss = Some((s.access_lost.clone(), None));
                }
                Err(NetError::Cancelled) => return Err("staleReader".into()),
                Err(NetError::PostgresUnsupported) => s.domain_unavailable(),
                Err(NetError::Tls | NetError::Redirect) => {
                    s.freeze();
                    loss = Some((s.access_lost.clone(), None));
                }
                Err(NetError::Conflict) => {
                    let _ = s
                        .session
                        .finish_read(&ticket, HttpWindow::status(409), now());
                }
                Err(NetError::RateLimited { retry_after_secs }) => {
                    let mut reply = HttpWindow::status(429);
                    reply.retry_after_secs = Some(retry_after_secs);
                    let _ = s.session.finish_read(&ticket, reply, now());
                    return Err("readerRateLimited".into());
                }
                Err(
                    NetError::WrongContentType
                    | NetError::Limit
                    | NetError::Protocol
                    | NetError::UnsupportedPlatform,
                ) => {
                    Self::unavailable(&mut s, &id.0);
                }
                Err(e) => {
                    let _ = s
                        .session
                        .finish_read(&ticket, HttpWindow::status(502), now());
                    return Err(format!("reader{e}"));
                }
            }
            guard.published = true;
        }
        drop(guard);
        if let Some((Some(cb), n)) = loss {
            cb(n.as_deref());
        }
        self.changed.send_replace(());
        Ok(())
    }
    fn unavailable(s: &mut Inner, n: &str) {
        s.deny(n);
        if let Some(d) = s.panes.get_mut(n) {
            d.denied = false;
            d.unavailable = true;
        }
    }
}
/// Waking joiners and releasing the sync ticket must also happen if the caller aborts its future.
struct ReadGuard<'a> {
    reader: &'a Reader,
    id: WindowId,
    flight: Arc<Flight>,
    ticket: Option<ReadTicket>,
    published: bool,
}
impl Drop for ReadGuard<'_> {
    fn drop(&mut self) {
        let mut s = self.reader.inner();
        if let Some(t) = self.ticket.as_ref() {
            s.session.cancel_read(t);
        }
        if s.flights
            .get(&self.id)
            .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
        {
            s.flights.remove(&self.id);
            self.flight.signal.send_replace(if self.published {
                FlightState::Published
            } else {
                FlightState::Stale
            });
        }
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        let s = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        s.stop_coordinator();
        s.stop_socket();
        s.forget_flights(None);
    }
}
