//! Native reader for one verified (local server ID, first-party subject, auth epoch).
//! Inputs from IPC are object IDs and validated page edges, never documents, frames or grants.
use connector_net::{NetError, ReadRoute, ResourceId, Server, Window};
use connector_sync::{
    scheduler::{Device, Priority, Scheduler},
    store::{Limits, Store},
    AccessClass, HttpWindow, Identity, PageKey, Pane, Protocol, ReadTicket, ReaderStatus,
    ReaderView, Session, SocketScope, SyncError,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{watch, Semaphore};

mod discovery;
mod socket;
#[cfg(all(test, debug_assertions))]
mod tests;

type Result<T> = std::result::Result<T, String>;
type Hint = Arc<dyn Fn(&'static str) + Send + Sync>;
type AccessLost = Arc<dyn Fn(Option<&str>) + Send + Sync>;
type WindowId = (String, PageKey);
const MAX_PANES: usize = 64;
const MAX_FLIGHTS: usize = 32;
const MAX_READS_PER_WINDOW: usize = 24;
const RATE_WINDOW: Duration = Duration::from_secs(10);
const COALESCE: Duration = Duration::from_secs(2);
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
        "revision":revision,"gap":true,"readOnly":true,"stream":[],"tracking":"untracked"})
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
    priority: Priority,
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
struct Inner {
    session: Session,
    bound: Option<Server>,
    phase: Phase,
    panes: BTreeMap<String, Demand>,
    flights: BTreeMap<WindowId, Arc<Flight>>,
    history: VecDeque<Instant>,
    scheduler: Scheduler,
    streaming: bool,
    discovery: bool,
    unsupported: bool,
    coverage: Option<(usize, bool)>,
    suppressed: BTreeSet<String>,
    family: Option<Protocol>,
    hot: usize,
    total: usize,
    untracked: usize,
    run: Option<Arc<SocketRun>>,
    scope: Option<SocketScope>,
    next_socket: Option<Instant>,
    ever_connected: bool,
    hint: Option<Hint>,
    access_lost: Option<AccessLost>,
    limits: Option<Limits>,
}
impl Inner {
    fn new(session: Session) -> Self {
        Self {
            session,
            bound: None,
            phase: Phase::Active,
            panes: BTreeMap::new(),
            flights: BTreeMap::new(),
            history: VecDeque::new(),
            scheduler: Scheduler::default(),
            streaming: false,
            discovery: false,
            unsupported: false,
            coverage: None,
            suppressed: BTreeSet::new(),
            family: None,
            hot: if MOBILE { 6 } else { 12 },
            total: if MOBILE { 16 } else { 48 },
            untracked: 0,
            run: None,
            scope: None,
            next_socket: None,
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
                priority: Priority::Visible,
                tail: None,
                tracking: Tracking::None,
                denied: false,
                unavailable: false,
                last_success: None,
            },
        );
        Ok(pane)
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
        self.untracked = self.panes.len();
    }
    fn clear_proofs(&mut self) {
        self.family = None;
        self.coverage = None;
        self.suppressed.clear();
        self.scheduler = Scheduler::default();
        for d in self.panes.values_mut() {
            self.scheduler.release(d.pane.epoch());
            d.tail = None;
            d.tracking = Tracking::None;
            d.last_success = None;
        }
    }
    fn pause(&mut self) {
        if self.phase == Phase::Cancelled {
            return;
        }
        self.phase = Phase::Paused;
        self.stop_socket();
        self.forget_flights(None);
        self.clear_proofs();
        self.session.disconnect();
    }
    fn freeze(&mut self) {
        self.phase = Phase::Cancelled;
        self.stop_socket();
        self.forget_flights(None);
        self.clear_proofs();
        let _ = self.session.lock(now());
        self.bound = None;
    }
    fn deny(&mut self, id: &str) {
        self.forget_flights(Some(id));
        let _ = self.session.deny(id, now());
        if let Some(d) = self.panes.get_mut(id) {
            d.denied = true;
            d.tail = None;
            d.last_success = None;
            d.tracking = Tracking::None;
            self.scheduler.release(d.pane.epoch());
        }
    }
    fn domain_unavailable(&mut self) {
        self.unsupported = true;
        self.stop_socket();
        self.clear_proofs();
        self.forget_flights(None);
        let ids: Vec<_> = self.panes.keys().cloned().collect();
        for n in ids {
            let _ = self.session.deny(&n, now());
        }
    }
    fn tail_success(&mut self, pane: &Pane, family: Protocol) {
        if self.family.is_some_and(|f| f != family) {
            // Mixed authoritative wire families on a single verified deployment are not a
            // negotiated protocol change. Hide old panes until the host revalidates it.
            self.domain_unavailable();
            return;
        }
        self.family = Some(family);
        if let Some(d) = self.panes.get_mut(pane.narrator_id()) {
            d.tail = Some((family, Instant::now()));
            let _ = self
                .scheduler
                .retain(pane.epoch(), pane.narrator_id(), d.priority);
        }
    }
    fn project(&mut self, pane: &Pane, key: PageKey, online: bool) -> Result<Value> {
        if self.phase == Phase::Cancelled {
            return Ok(hidden(ReaderStatus::Locked, self.session.revision()));
        }
        if !self.holds(pane) {
            return Err("staleReader".into());
        }
        let d = &self.panes[pane.narrator_id()];
        if d.denied {
            return Ok(hidden(ReaderStatus::LostAccess, self.session.revision()));
        }
        if d.unavailable || self.unsupported {
            return Ok(hidden(ReaderStatus::Unavailable, self.session.revision()));
        }
        let online = online && self.phase == Phase::Active;
        let when = now();
        let mut view: ReaderView = self
            .session
            .view(pane, key, when, online)
            .map_err(sync_error)?;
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
        result["readOnly"] = true.into();
        result["tracking"] = (if !surface {
            "untracked"
        } else {
            match tracking {
                Tracking::None => "untracked",
                Tracking::Pending => "awaitingAck",
                Tracking::Messages => "messages",
            }
        })
        .into();
        result["stream"] = if key == PageKey::Tail && surface && tracking == Tracking::Messages {
            serde_json::to_value(self.session.stream_view(pane, when).map_err(sync_error)?)
                .map_err(|_| "readerProjection")?
        } else {
            json!([])
        };
        result["untracked"] = self.untracked.into();
        result["discovery"] = self.coverage.map_or_else(||json!({"state":"notChecked"}),|(remaining,truncated)|json!({"state":"checked","remaining":remaining,"truncated":truncated}));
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
        s.stop_socket();
        s.clear_proofs();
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
        self.changed.send_replace(());
        Ok(())
    }
    /// This is a native transport policy, not an IPC capability. A subsequent authorized
    /// Tail is necessary before a connection is attempted after toggling this policy.
    pub fn allow_streaming(&self, enable: bool) {
        let mut s = self.inner();
        if s.streaming != enable {
            s.streaming = enable;
            s.stop_socket();
            s.clear_proofs();
            s.forget_flights(None);
            self.changed.send_replace(());
        }
    }
    /// A separate native message-work policy. Reducing it also cancels any discovery GET or
    /// candidate tail already in progress. Only the next explicitly authorized Tail restarts.
    pub fn set_discovery(&self, enable: bool) {
        let mut s = self.inner();
        if s.discovery == enable {
            return;
        }
        s.discovery = enable;
        s.stop_socket();
        s.clear_proofs();
        Self::drop_candidates(&mut s);
        self.changed.send_replace(());
    }
    fn drop_candidates(s: &mut Inner) {
        let ids: Vec<_> = s
            .panes
            .iter()
            .filter(|(_, d)| d.priority == Priority::RunningOrWaiting)
            .map(|(n, _)| n.clone())
            .collect();
        for n in ids {
            s.forget_flights(Some(&n));
            if let Some(d) = s.panes.remove(&n) {
                s.scheduler.release(d.pane.epoch());
                s.session.close(&d.pane);
            }
        }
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
    pub fn release(&self, narrator: &str) {
        let mut s = self.inner();
        s.forget_flights(Some(narrator));
        if s.discovery && s.suppressed.len() < MAX_PANES && s.panes.contains_key(narrator) {
            s.suppressed.insert(narrator.to_owned());
        }
        if let Some(d) = s.panes.remove(narrator) {
            s.scheduler.release(d.pane.epoch());
            s.session.close(&d.pane);
        }
        if !s
            .panes
            .values()
            .any(|d| d.tail.is_some() && d.priority != Priority::RunningOrWaiting)
        {
            s.stop_socket();
            Self::drop_candidates(&mut s);
            s.clear_proofs();
        }
        self.changed.send_replace(());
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
    pub async fn read(
        self: &Arc<Self>,
        net: &Server,
        narrator: &str,
        before: Option<i64>,
    ) -> Result<Value> {
        ResourceId::parse(narrator).map_err(|_| "invalidNarrator")?;
        let key = page_key(before)?;
        let (pane, flight, leader) = {
            let mut s = self.inner();
            if s.phase != Phase::Active {
                drop(s);
                return self.snapshot(narrator, before);
            }
            if s.unsupported {
                return Ok(hidden(ReaderStatus::Unavailable, s.session.revision()));
            }
            s.check_net(net)?;
            let pane = s.open(narrator)?;
            s.suppressed.remove(narrator);
            if let Some(d) = s.panes.get_mut(narrator) {
                d.priority = Priority::Visible;
            }
            if s.panes[narrator].tail.is_some() {
                let _ = s
                    .scheduler
                    .retain(pane.epoch(), narrator, Priority::Visible);
            }
            if s.panes[narrator].denied || s.panes[narrator].unavailable {
                return s.project(&pane, key, true);
            }
            s.session
                .set_anchor(&pane, key, None, before.is_some(), false)
                .map_err(sync_error)?;
            if s.panes[narrator]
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
        let mut start_socket = false;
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
                                start_socket = true;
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
                Err(NetError::Offline | NetError::Timeout | NetError::Tls | NetError::Redirect) => {
                    s.pause()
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
        if start_socket {
            self.maybe_start(net);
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
        s.stop_socket();
        s.forget_flights(None);
    }
}
