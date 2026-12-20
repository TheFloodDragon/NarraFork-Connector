//! Bounded per-binding HTTP discovery. An ID and its revision are scheduling hints, not
//! an ACL grant. Only an individually authorized document GET can populate a preview.
use super::*;
use connector_net::{Cursor, NarratorStatus};
use connector_sync::scheduler::{ActivityState, Discovery};
use std::sync::Weak;

const PAGES_PER_STATE: usize = 2;
const ACTIVE_POLL: Duration = Duration::from_secs(45);
const IDLE_POLL: Duration = Duration::from_secs(60);
const TAIL_RETRY: Duration = Duration::from_secs(5);

pub(super) struct Evidence {
    pub(super) at: Instant,
    pub(super) revision: Option<String>,
    pub(super) owned: bool,
}
#[derive(Default)]
pub(super) struct Scan {
    pub(super) enabled: bool,
    pub(super) ids: BTreeMap<String, Evidence>,
    blocked: bool,
    stale: bool,
    coverage: Option<(usize, bool)>,
    checked_at: Option<Instant>,
}
impl Scan {
    pub(super) fn clear(&mut self) {
        *self = Self {
            enabled: self.enabled,
            ..Self::default()
        };
    }
    fn configure(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.clear();
            self.enabled = enabled;
        }
    }
    fn allowed(&self) -> bool {
        self.enabled && !self.blocked
    }
    fn confirmed(&self, id: &str, at: Instant) -> Option<&Evidence> {
        let evidence = self.ids.get(id)?;
        (self.allowed()
            && !self.stale
            && Some(evidence.at) == self.checked_at
            && at.saturating_duration_since(evidence.at) < ACTIVE_EVIDENCE)
            .then_some(evidence)
    }
    pub(super) fn expire(&mut self, now: Instant) {
        self.ids
            .retain(|_, e| now.saturating_duration_since(e.at) < ACTIVE_EVIDENCE);
    }
    pub(super) fn remove(&mut self, id: &str) {
        self.ids.remove(id);
    }
    pub(super) fn status(&self, unsupported: bool) -> Value {
        let state = match () {
            _ if unsupported || self.blocked => "unavailable",
            _ if !self.enabled => "disabled",
            _ if self.stale => "stale",
            _ if self.coverage.is_some() => "checked",
            _ => "notChecked",
        };
        // For idle, `remaining` counts unexamined idle rows, not a fabricated unread count.
        json!({"state":state,"remaining":self.coverage.map(|v|v.0),
            "truncated":self.coverage.map(|v|v.1 || self.stale),"candidates":self.ids.len()})
    }
}

impl Reader {
    /// Optional, presentation-only owner evidence. Feed may already hold a policy
    /// lock: never wait for the reader, and never grant access or action authority.
    pub fn owner_check(self: &Arc<Self>) -> Arc<dyn Fn(&str) -> bool + Send + Sync> {
        let weak = Arc::downgrade(self);
        Arc::new(move |id| {
            let Some(reader) = weak.upgrade() else {
                return false;
            };
            let Ok(s) = reader.state.try_lock() else {
                return false;
            };
            let at = Instant::now();
            s.phase == Phase::Active
                && !s.unsupported
                && !s.suppressed.contains(id)
                && s.bound.as_ref().is_some_and(|net| s.check_net(net).is_ok())
                && [&s.active, &s.unread]
                    .iter()
                    .any(|scan| scan.confirmed(id, at).is_some_and(|e| e.owned))
        })
    }
    /// Discovery only needs authorized HTTP; opening a socket still needs separate consent.
    pub fn configure_work(self: &Arc<Self>, follow: Follow, stream: bool) {
        let start = {
            let mut s = self.inner();
            if s.follow != follow {
                s.stop_coordinator();
                s.active.configure(follow.active || follow.notify_done);
                s.unread.configure(follow.unread || follow.notify_done);
                s.follow = follow;
                s.next_scan = None;
                s.plan.limits = None;
            }
            if s.streaming != stream {
                s.stop_coordinator();
                s.streaming = stream;
                s.plan.limits = None;
                s.next_socket = None;
                s.socket_failures = 0;
                if !stream {
                    s.stop_socket();
                }
            }
            s.replan(now(), Instant::now());
            if s.phase != Phase::Active
                || s.unsupported
                || s.coordinator.is_some()
                || !(s.active.enabled || s.unread.enabled || stream)
            {
                None
            } else {
                s.bound
                    .clone()
                    .filter(|net| s.check_net(net).is_ok())
                    .map(|net| {
                        let run = Arc::new(SocketRun {
                            stop: watch::channel(false).0,
                        });
                        s.coordinator = Some(run.clone());
                        (net, run, self.changed.subscribe())
                    })
            }
        };
        self.changed.send_replace(());
        if let Some((net, run, changes)) = start {
            tokio::spawn(coordinate(Arc::downgrade(self), net, run, changes));
        }
    }
    pub(super) fn prepare_tail(
        s: &mut Inner,
        target: &str,
        at: Instant,
    ) -> Option<(WindowId, Arc<Flight>)> {
        let window = (target.to_owned(), PageKey::Tail);
        if s.flights.len() >= 2
            || s.flights.contains_key(&window)
            || ResourceId::parse(target).is_err()
            || s.panes
                .get(target)
                .is_some_and(|d| d.denied || d.unavailable || d.retry_tail.is_some_and(|t| t > at))
        {
            return None;
        }
        let pane = s.open(target).ok()?;
        s.panes.get_mut(target)?.retry_tail = Some(at + TAIL_RETRY);
        let (flight, started) = Self::flight(s, window.clone(), pane).ok()?;
        started.then_some((window, flight))
    }
}

type Outcome = std::result::Result<Discovery, NetError>;
#[derive(Default)]
struct Results {
    active: Option<Outcome>,
    unread: Option<Outcome>,
}
impl Scan {
    fn publish(
        &mut self,
        outcome: &Option<Outcome>,
        suppressed: &BTreeSet<String>,
        panes: &mut BTreeMap<String, Demand>,
        subject: &str,
        warm: bool,
        at: Instant,
    ) {
        let Some(outcome) = outcome else { return };
        let completed = match outcome {
            Ok(d) => d,
            Err(e) => {
                self.stale = true;
                // Unsupported collection filters must not disable another pass or manual reads.
                self.blocked = matches!(
                    e,
                    NetError::Forbidden
                        | NetError::NotFound
                        | NetError::WrongContentType
                        | NetError::Protocol
                        | NetError::UnsupportedPlatform
                        | NetError::HttpStatus(400 | 405 | 422 | 501)
                );
                if self.blocked {
                    self.ids.clear();
                }
                return;
            }
        };
        let partial = completed.truncated() || completed.remaining() != 0;
        if !partial {
            self.ids.retain(|id, _| completed.contains(id));
        }
        for (id, candidate) in completed.candidates() {
            if suppressed.contains(id) || ResourceId::parse(id).is_err() {
                continue;
            }
            let revision = candidate.revision.clone();
            let previous = self.ids.insert(
                id.to_owned(),
                Evidence {
                    at,
                    revision,
                    owned: candidate.owned_by(subject),
                },
            );
            if let Some(d) = panes.get_mut(id).filter(|_| warm) {
                // An active → idle change can happen inside a still-valid REST lease. Fetch
                // the final window rather than treating a cached partial answer as complete.
                let changed = previous.is_none_or(|old| old.revision != candidate.revision);
                let unversioned = candidate.revision.is_none()
                    && d.tracking != Tracking::Messages
                    && d.tail
                        .is_some_and(|(_, t)| at.saturating_duration_since(t) >= QUANTUM);
                d.refresh_tail |= changed || unversioned;
            }
        }
        self.coverage = Some((completed.remaining(), partial));
        self.checked_at = Some(at);
        self.stale = false;
    }
}
impl Inner {
    pub(super) fn prepared_unread(&mut self, wall: i64, at: Instant) -> Vec<String> {
        if self.phase != Phase::Active
            || self.unsupported
            || !self.follow.unread
            || !self
                .bound
                .as_ref()
                .is_some_and(|net| self.check_net(net).is_ok())
        {
            return Vec::new();
        }
        self.panes
            .iter()
            .filter_map(|(id, d)| {
                // Retained/truncated demand alone is not evidence of current unread.
                let evidence = self.unread.confirmed(id, at)?;
                if self.suppressed.contains(id) || d.refresh_tail || !socket::eligible(d) {
                    return None;
                }
                let min_version = evidence.revision.as_deref().and_then(|v| v.parse().ok());
                self.session
                    .online_tail_ready(&d.pane, wall, min_version)
                    .then(|| id.clone())
            })
            .take(MAX_RECENT)
            .collect()
    }
    fn scan_current(&self, run: &Arc<SocketRun>) -> bool {
        (self.active.allowed() || self.unread.allowed()) && self.coordinator_current(run)
    }
    fn coordinator_current(&self, run: &Arc<SocketRun>) -> bool {
        self.phase == Phase::Active
            && !self.unsupported
            && self
                .coordinator
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(r, run))
    }
    fn accept_discovery(&mut self, results: &Results, at: Instant) -> Vec<(String, String)> {
        self.active.expire(at);
        self.unread.expire(at);
        let mut events = Vec::new();
        let subject = self.session.identity().user_id();
        let active = results.active.as_ref().and_then(|r| r.as_ref().ok());
        if let Some(Ok(d)) = &results.unread {
            for id in d.excluded() {
                self.active.remove(id);
                self.unread.remove(id);
                if self.notified.remove(id).is_some() {
                    events.push((id.to_owned(), String::new()));
                }
            }
            for (id, c) in d.candidates() {
                // Never notify for historical unread on startup, a disappeared item, or
                // conflicting evidence from non-atomic pages fetched during the same pass.
                let prior_owned = self.active.confirmed(id, at).is_some_and(|e| e.owned);
                self.active.remove(id);
                if !c.owned_by(subject) && self.notified.remove(id).is_some() {
                    events.push((id.to_owned(), String::new()));
                }
                if self.follow.notify_done
                    && prior_owned
                    && c.owned_by(subject)
                    && !active.is_some_and(|active| active.contains(id))
                    && !self.suppressed.contains(id)
                    && c.work_finished
                {
                    if let Some(rev) = &c.revision {
                        self.notified.insert(id.to_owned(), at);
                        if self.notified.len() > MAX_CANDIDATES {
                            if let Some(oldest) = self
                                .notified
                                .iter()
                                .min_by_key(|(_, when)| *when)
                                .map(|(n, _)| n.clone())
                            {
                                self.notified.remove(&oldest);
                            }
                        }
                        events.push((id.to_owned(), rev.clone()));
                    }
                }
            }
        }
        self.unread.publish(
            &results.unread,
            &self.suppressed,
            &mut self.panes,
            subject,
            self.follow.unread,
            at,
        );
        if let Some(active) = active {
            for id in active.ids() {
                self.unread.remove(id);
                if self.notified.remove(id).is_some() {
                    events.push((id.to_owned(), String::new()));
                }
            }
        }
        self.active.publish(
            &results.active,
            &self.suppressed,
            &mut self.panes,
            subject,
            self.follow.active,
            at,
        );
        while self.active.ids.len() + self.unread.ids.len() > MAX_CANDIDATES {
            let Some((id, _)) = self
                .unread
                .ids
                .iter()
                .chain(&self.active.ids)
                .min_by_key(|(_, e)| e.at)
            else {
                break;
            };
            let id = id.clone();
            self.active.remove(&id);
            self.unread.remove(&id);
        }
        events
    }
}

async fn coordinate(
    weak: Weak<Reader>,
    net: Server,
    run: Arc<SocketRun>,
    changes: watch::Receiver<()>,
) {
    let mut stopped = run.stop.subscribe();
    tokio::select! { biased;
        _ = stopped.wait_for(|v| *v) => {},
        _ = work(&weak, &net, &run, changes) => {},
    }
    if let Some(r) = weak.upgrade() {
        let mut s = r.inner();
        if s.coordinator.as_ref().is_some_and(|p| Arc::ptr_eq(p, &run)) {
            s.coordinator = None;
        }
    }
}

async fn work(
    weak: &Weak<Reader>,
    net: &Server,
    run: &Arc<SocketRun>,
    mut changes: watch::Receiver<()>,
) {
    loop {
        let Some(r) = weak.upgrade() else { return };
        let (scan, bootstrap, wake_at) = {
            let mut s = r.inner();
            if !s.coordinator_current(run) || s.check_net(net).is_err() {
                return;
            }
            let t = Instant::now();
            let wall = now();
            s.replan(wall, t);
            let mut next = s.next_expiry(wall, t);
            let scan = if s.active.allowed() || s.unread.allowed() {
                next = earliest(next, s.next_scan);
                s.next_scan
                    .is_none_or(|n| n <= t)
                    .then_some((s.active.allowed(), s.unread.allowed()))
            } else {
                None
            };
            let mut tail = None;
            if !s.plan.desired.is_empty() {
                next = earliest(next, s.plan.planned_at.map(|p| p + QUANTUM));
                let socket_due =
                    s.run.is_none() && s.streaming && s.socket_failures < socket::MAX_FAILURES;
                let socket_backoff = s.next_socket.filter(|&d| d > t);
                if socket_due {
                    next = earliest(next, socket_backoff);
                }
                let needs_proof = socket_due
                    && socket_backoff.is_none()
                    && !s
                        .plan
                        .desired
                        .iter()
                        .any(|id| s.panes.get(id).is_some_and(socket::eligible));
                if scan.is_none() {
                    for id in s.plan.desired.clone() {
                        let discovered = (s.follow.active && s.active.ids.contains_key(&id))
                            || (s.follow.unread && s.unread.ids.contains_key(&id));
                        // Never poll a visible or recent *only* pane without a socket. An
                        // existing reader/WS flight wins, and each GET still needs its own ACL.
                        if !needs_proof
                            && (!discovered
                                || s.panes
                                    .get(&id)
                                    .is_some_and(|d| socket::eligible(d) && !d.refresh_tail))
                        {
                            continue;
                        }
                        if let Some(f) = Reader::prepare_tail(&mut s, &id, t) {
                            // A failed passive GET should not spend the foreground rate
                            // budget retrying every few seconds. WS bootstraps separately.
                            if !needs_proof {
                                if let Some(d) = s.panes.get_mut(&id) {
                                    d.retry_tail = Some(t + ACTIVE_POLL);
                                }
                            }
                            tail = Some(f);
                            break;
                        }
                        let retry = s
                            .panes
                            .get(&id)
                            .and_then(|d| d.retry_tail)
                            .filter(|&d| d > t);
                        next = earliest(next, retry);
                    }
                }
            }
            (scan, tail, next)
        };
        if let Some((active, unread)) = scan {
            let mut results = Results::default();
            if active {
                results.active = Some(pass(weak, net, run, false).await);
            }
            if unread && !results.errors().any(stop_pass) {
                results.unread = Some(pass(weak, net, run, true).await);
            }
            if !publish_scan(&r, net, run, results) {
                return;
            }
            continue;
        }
        // Start a consented stream as soon as one proof exists, not after every
        // passive tail completes. The coordinator and socket share the same flights.
        r.maybe_start(net);
        if let Some((id, flight)) = bootstrap {
            let _ = r.drive_read(net, &id, &flight, false).await;
            continue;
        }
        drop(r);
        if let Some(next) = wake_at {
            tokio::select! {
                c = changes.changed() => if c.is_err() { return; },
                _ = tokio::time::sleep_until(next.into()) => {},
            }
        } else if changes.changed().await.is_err() {
            return;
        }
    }
}

fn earliest(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        _ => a.or(b),
    }
}

impl Results {
    fn errors(&self) -> impl Iterator<Item = NetError> + '_ {
        self.active
            .iter()
            .chain(&self.unread)
            .filter_map(|r| r.as_ref().err().copied())
    }
}
fn stop_pass(error: NetError) -> bool {
    matches!(
        error,
        NetError::Unauthorized(_)
            | NetError::NotVerified
            | NetError::AccountMismatch
            | NetError::RequiresProbe
            | NetError::Tls
            | NetError::Redirect
            | NetError::PostgresUnsupported
            | NetError::RateLimited { .. }
            | NetError::Cancelled
    )
}
fn publish_scan(r: &Reader, net: &Server, run: &Arc<SocketRun>, results: Results) -> bool {
    let mut s = r.inner();
    if !s.scan_current(run) {
        return false;
    }
    let t = Instant::now();
    let retry = match results.errors().find(|&e| stop_pass(e)) {
        Some(NetError::PostgresUnsupported) => {
            s.domain_unavailable();
            return false;
        }
        Some(NetError::RateLimited { retry_after_secs }) => {
            Some(Duration::from_secs(retry_after_secs.max(1)))
        }
        Some(NetError::Cancelled) => return false,
        Some(_) => {
            s.freeze();
            let notify = s.access_lost.clone();
            drop(s);
            r.changed.send_replace(());
            if let Some(notify) = notify {
                notify(None);
            }
            return false;
        }
        None => None,
    };
    if s.check_net(net).is_err() {
        return false;
    }
    let events = s.accept_discovery(&results, t);
    let interval = if s.active.ids.is_empty() {
        IDLE_POLL
    } else {
        ACTIVE_POLL
    };
    s.next_scan = t.checked_add(retry.unwrap_or(interval + Duration::from_secs(s.jitter())));
    if s.next_scan.is_none() {
        // Even an unrepresentable Retry-After must not cause a busy loop.
        s.active.blocked = s.active.enabled;
        s.unread.blocked = s.unread.enabled;
    }
    s.replan(now(), t);
    let completed = s.completed.clone();
    drop(s);
    r.changed.send_replace(());
    if let Some(notify) = completed {
        for (id, revision) in events {
            if *run.stop.borrow() {
                return false;
            }
            notify(&id, &revision);
        }
    }
    true
}
async fn pass(weak: &Weak<Reader>, net: &Server, run: &Arc<SocketRun>, unread: bool) -> Outcome {
    let mut pass = if unread {
        Discovery::unread(PAGES_PER_STATE)
    } else {
        Discovery::new(PAGES_PER_STATE)
    }
    .map_err(|_| NetError::InvalidInput)?;
    while let Some(req) = pass.next_request() {
        let state = req.state;
        let cursor = req.cursor.map(str::to_owned);
        let route = ReadRoute::Narrators {
            status: match state {
                ActivityState::Working => NarratorStatus::Running,
                ActivityState::Waiting => NarratorStatus::Waiting,
                ActivityState::Idle => NarratorStatus::Idle,
            },
            cursor: cursor.as_deref().map(Cursor::parse).transpose()?,
            limit: u16::from(req.limit),
        };
        let r = weak.upgrade().ok_or(NetError::Cancelled)?;
        let _slot = r.permits.acquire().await.map_err(|_| NetError::Cancelled)?;
        {
            let mut s = r.inner();
            if !s.scan_current(run) || s.check_net(net).is_err() {
                return Err(NetError::Cancelled);
            }
            s.issue(Instant::now()).map_err(|_| NetError::Busy)?;
        }
        let reply = net.read(route).await?;
        {
            let s = r.inner();
            if !s.scan_current(run) || s.check_net(net).is_err() {
                return Err(NetError::Cancelled);
            }
        }
        // Discovery data (including no-store responses) is never given to the private store.
        pass.accept(state, cursor.as_deref(), reply.body())
            .map_err(|_| NetError::Protocol)?;
    }
    Ok(pass)
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use crate::reader::tests::fixture;
    use connector_net::fixtures::SyntheticReply;
    use tokio::sync::Notify;

    fn page(
        status: &str,
        request: Option<&str>,
        id: &str,
        next: Option<&str>,
        count: usize,
    ) -> SyntheticReply {
        let path = format!(
            "/api/narrators?standalone=all&status={status}&limit=40{}",
            request.map(|s| format!("&cursor={s}")).unwrap_or_default()
        );
        let value = json!({"items":[{"id":id,"status":status}],"totalCount":count,"hasMore":next.is_some(),"nextCursor":next});
        SyntheticReply::json("GET", &path, 200, &value.to_string())
            .unwrap()
            .header("Cache-Control", "no-store")
            .unwrap()
    }

    async fn wait_for(r: &Reader, ready: impl Fn(&Inner) -> bool) {
        let mut changed = r.changed.subscribe();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !ready(&r.inner()) {
                changed.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    }
    const IDLE: &str = "/api/narrators?standalone=all&status=idle&limit=40";
    fn idle(items: Value) -> SyntheticReply {
        let count = items.as_array().unwrap().len();
        let body = json!({"items":items,"hasMore":false,"nextCursor":null,"totalCount":count});
        SyntheticReply::json("GET", IDLE, 200, &body.to_string()).unwrap()
    }
    fn tail(id: &str) -> SyntheticReply {
        let path = format!("/api/narrators/{id}/pretext-document?limit=40");
        let body = crate::reader::tests::doc(id, "final-row", 4, false);
        SyntheticReply::json("GET", &path, 200, &body.to_string())
            .unwrap()
            .header("Cache-Control", "no-store")
            .unwrap()
    }
    #[tokio::test]
    async fn standalone_unread_warms_only_authorized_hot_tails_and_open_hits_without_io() {
        let (_owner, net, r) = fixture(vec![
            idle(json!([
                {"id":"err","status":"idle","substatus":["unread"],"errorMessage":"failure"},
                {"id":"n1","status":"idle","substatus":["unread"],"messageVersion":7},
                {"id":"n2","status":"idle","substatus":["unread"]},
                {"id":"n1","status":"idle","substatus":["unread"],"messageVersion":7},
                {"id":"read","status":"idle","substatus":[]}
            ])),
            tail("n1"),
        ])
        .await;
        r.set_budget(1, 1).unwrap();
        r.configure_work(
            Follow {
                unread: true,
                ..Follow::default()
            },
            false,
        );
        wait_for(&r, |s| s.panes.get("n1").is_some_and(socket::eligible)).await;
        {
            let s = r.inner();
            assert!(!s.active.enabled && s.run.is_none() && s.views.is_empty());
            assert_eq!(s.unread.ids.len(), 2);
            assert_eq!(s.panes.len(), 1);
            assert_eq!(s.history.len(), 2);
        }
        assert_eq!(r.recent(true), json!({"items":[],"preparedUnread":["n1"]}));
        assert_eq!(r.recent(false)["preparedUnread"], json!([]));
        assert_eq!(r.snapshot("n1", None).unwrap()["rows"], json!([]));
        let opened = r.open_view("n1", true, true).unwrap();
        let h = opened["paneHandle"].as_u64().unwrap();
        let v = &opened["preview"];
        assert_eq!(v["status"], "syncing");
        assert_eq!(v["source"], "online");
        assert_eq!(v["tracking"], "untracked");
        assert_eq!(v["rows"][0]["id"], "final-row");
        assert_eq!(
            v["expiresAt"].as_i64().unwrap() - v["confirmedAt"].as_i64().unwrap(),
            900
        );
        assert_eq!(r.preview("n1", h, None, true).unwrap()["rows"], v["rows"]);
        assert_eq!(r.preview("n1", h, None, false).unwrap()["rows"], json!([]));
        assert_eq!(
            r.read_scoped(&net, "n1", None, Some(h)).await.unwrap()["rows"],
            v["rows"]
        );
        assert_eq!(r.inner().history.len(), 2);
        assert_eq!(r.recent(true)["items"][0]["narratorId"], "n1");
        assert!(r
            .inner()
            .prepared_unread(now(), Instant::now() + ACTIVE_EVIDENCE)
            .is_empty());
        r.pause();
        assert_eq!(r.recent(true)["preparedUnread"], json!([]));
        assert_eq!(r.preview("n1", h, None, true).unwrap()["rows"], json!([]));
        assert!(r.inner().unread.ids.is_empty());
    }
    #[tokio::test]
    async fn block_protocol_and_revalidation_replace_the_final_window_then_remove_read_items() {
        let row = |rev| {
            idle(json!([{"id":"n1","status":"idle","substatus":["unread"],"messageVersion":rev}]))
        };
        let block = |rev, text| {
            let body = json!({"protocol":2,"minSeq":6,"maxSeq":6,"hasPrev":true,"hasNext":false,"messageVersion":rev,
                "messages":[{"id":"m1","narratorId":"n1","role":"assistant","seq":6,"parentMessageId":null,"blockIds":["b1"]}],
                "blocks":[{"id":"b1","messageId":"m1","ordinal":0,"kind":"output","subtype":null,"phase":"done",
                    "revision":0,"wireId":null,"attemptId":null,"elements":[{"type":"text","text":text}],"hasOriginal":false}]});
            SyntheticReply::json(
                "GET",
                "/api/narrators/n1/pretext-document?limit=40",
                200,
                &body.to_string(),
            )
            .unwrap()
        };
        let (_owner, _net, r) = fixture(vec![
            row(6),
            block(6, "initial"),
            row(6),
            row(7),
            block(7, "replacement"),
            idle(json!([{"id":"n1","status":"idle","substatus":[]}])),
        ])
        .await;
        let rescan = || {
            r.inner().next_scan = None;
            r.changed.send_replace(());
        };
        r.configure_work(
            Follow {
                unread: true,
                ..Follow::default()
            },
            false,
        );
        wait_for(&r, |s| s.panes.get("n1").is_some_and(socket::eligible)).await;
        assert_eq!(r.recent(true)["preparedUnread"], json!(["n1"]));
        rescan();
        wait_for(&r, |s| s.history.len() == 3 && s.next_scan.is_some()).await;
        assert_eq!(r.inner().history.len(), 3); // no second GET for an unchanged version
        rescan();
        wait_for(&r, |s| s.history.len() == 5 && s.flights.is_empty()).await;
        let open = r.open_view("n1", false, true).unwrap();
        assert_eq!(
            open["preview"]["rows"][0]["blocks"][0]["text"],
            "replacement"
        );
        rescan();
        wait_for(&r, |s| s.unread.ids.is_empty()).await;
        assert_eq!(r.recent(true)["preparedUnread"], json!([]));
        let h = open["paneHandle"].as_u64().unwrap();
        assert_eq!(
            r.preview("n1", h, None, true).unwrap()["rows"],
            open["preview"]["rows"]
        );
        r.release("n1", Some(h));
        assert!(r.inner().panes.is_empty());
    }
    #[tokio::test]
    async fn foreground_joins_running_warmup_and_never_sees_list_content() {
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let (_owner, net, r) = fixture(vec![
            idle(json!([{"id":"n1","status":"idle","substatus":["unread"],"title":"private list title"}])),
            tail("n1").notify_started(started.clone()).wait_for(finish.clone()),
        ]).await;
        r.configure_work(
            Follow {
                unread: true,
                ..Follow::default()
            },
            false,
        );
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let opened = r.open_view("n1", true, true).unwrap();
        let h = opened["paneHandle"].as_u64().unwrap();
        assert_eq!(opened["preview"]["rows"], json!([]));
        assert!(!opened.to_string().contains("private list title"));
        let (read, ()) = tokio::join!(r.read_scoped(&net, "n1", None, Some(h)), async {
            tokio::task::yield_now().await;
            assert_eq!(r.inner().flights.len(), 1);
            finish.notify_one();
        });
        assert_eq!(read.unwrap()["rows"][0]["id"], "final-row");
        assert_eq!(r.inner().history.len(), 2);
    }
    #[tokio::test]
    async fn unsupported_idle_filter_does_not_block_active_http_warmup() {
        let (_owner, _net, r) = fixture(vec![
            page("working", None, "n1", None, 1),
            page("waiting", None, "n2", None, 1),
            SyntheticReply::json("GET", IDLE, 404, "{}").unwrap(),
            tail("n1"),
            tail("n2"),
        ])
        .await;
        r.configure_work(
            Follow {
                active: true,
                unread: true,
                notify_done: false,
            },
            false,
        );
        wait_for(&r, |s| s.panes.get("n2").is_some_and(socket::eligible)).await;
        assert_eq!(r.tracking_status()["discovery"]["state"], "checked");
        assert_eq!(
            r.tracking_status()["unreadDiscovery"]["state"],
            "unavailable"
        );
        assert_eq!(
            r.open_view("n1", false, true).unwrap()["preview"]["rows"][0]["id"],
            "final-row"
        );
        r.configure_work(
            Follow {
                active: true,
                ..Follow::default()
            },
            false,
        );
        assert_eq!(r.inner().active.ids.len(), 2);
        assert_eq!(r.tracking_status()["unreadDiscovery"]["state"], "disabled");
    }
    #[tokio::test]
    async fn tightening_to_metadata_only_drops_warmed_content_but_allows_manual_reads() {
        let unread =
            || idle(json!([{"id":"n1","status":"idle","substatus":["unread"],"messageVersion":7}]));
        let (_owner, net, r) = fixture(vec![
            unread(),
            tail("n1"),
            page("working", None, "n2", None, 1),
            page("waiting", None, "n3", None, 1),
            unread(),
            tail("n1"),
        ])
        .await;
        r.configure_work(
            Follow {
                unread: true,
                ..Follow::default()
            },
            false,
        );
        wait_for(&r, |s| s.panes.get("n1").is_some_and(socket::eligible)).await;
        assert_eq!(r.recent(true)["preparedUnread"], json!(["n1"]));
        r.configure_work(
            Follow {
                notify_done: true,
                ..Follow::default()
            },
            false,
        );
        wait_for(&r, |s| s.history.len() >= 5 && s.next_scan.is_some()).await;
        assert_eq!(r.recent(true)["preparedUnread"], json!([]));
        assert!(r.inner().panes.is_empty());
        assert_eq!(r.inner().history.len(), 5);
        let open = r.open_view("n1", true, true).unwrap();
        assert_eq!(open["preview"]["rows"], json!([]));
        let handle = open["paneHandle"].as_u64().unwrap();
        let manual = r.read_scoped(&net, "n1", None, Some(handle)).await.unwrap();
        assert_eq!(manual["rows"][0]["id"], "final-row");
        assert_eq!(r.recent(true)["preparedUnread"], json!([]));
    }
    #[tokio::test]
    async fn rejected_warmup_never_surfaces_or_requeues_a_denied_object() {
        let list = || idle(json!([{"id":"n1","status":"idle","substatus":["unread"]}]));
        let denied = SyntheticReply::json(
            "GET",
            "/api/narrators/n1/pretext-document?limit=40",
            403,
            "{}",
        )
        .unwrap();
        let (_owner, _net, r) = fixture(vec![list(), denied, list()]).await;
        r.configure_work(
            Follow {
                unread: true,
                ..Follow::default()
            },
            false,
        );
        wait_for(&r, |s| s.suppressed.contains("n1")).await;
        r.inner().next_scan = None;
        r.changed.send_replace(());
        wait_for(&r, |s| s.history.len() >= 3 && s.next_scan.is_some()).await;
        assert_eq!(r.inner().history.len(), 3);
        assert!(r.inner().unread.ids.is_empty());
        assert_eq!(r.recent(true), json!({"items":[],"preparedUnread":[]}));
        assert_eq!(
            r.open_view("n1", true, true).unwrap()["preview"]["rows"],
            json!([])
        );
    }
    #[tokio::test]
    async fn disabling_unread_releases_its_window_and_cancels_pending_warmup() {
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let (_owner, _net, r) = fixture(vec![
            idle(json!([{"id":"n1","status":"idle","substatus":["unread"]}])),
            tail("n1")
                .notify_started(started.clone())
                .wait_for(finish.clone()),
        ])
        .await;
        r.configure_work(
            Follow {
                unread: true,
                ..Follow::default()
            },
            false,
        );
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        r.configure_work(Follow::default(), false);
        finish.notify_one();
        tokio::task::yield_now().await;
        assert!(r.inner().flights.is_empty());
        assert!(r.inner().panes.is_empty());
        assert_eq!(
            r.open_view("n1", false, true).unwrap()["preview"]["rows"],
            json!([])
        );
    }
    #[tokio::test]
    async fn no_viewport_or_socket_needed_to_discover_but_ids_do_not_grant_read() {
        let (_owner, _net, r) = fixture(vec![
            page("working", None, "a", Some("opaque"), 2),
            page("working", Some("opaque"), "b", None, 2),
            page("waiting", None, "c", None, 1),
        ])
        .await;
        r.set_budget(0, 0).unwrap();
        r.configure_work(
            Follow {
                active: true,
                ..Follow::default()
            },
            false,
        );
        wait_for(&r, |s| s.active.coverage.is_some()).await;
        {
            let s = r.inner();
            assert_eq!(s.active.coverage, Some((0, false)));
            assert_eq!(
                s.active.ids.keys().map(String::as_str).collect::<Vec<_>>(),
                ["a", "b", "c"]
            );
            assert!(s.views.is_empty() && s.panes.is_empty() && s.run.is_none());
        }
        assert_eq!(r.snapshot("a", None).unwrap()["status"], "firstSync");
        r.configure_work(Follow::default(), false);
        assert!(r.inner().active.ids.is_empty());
    }

    #[tokio::test]
    async fn status_only_observes_owned_completions_without_any_body_or_socket() {
        let statuses = |state: &str, items: Value| {
            let path = format!("/api/narrators?standalone=all&status={state}&limit=40");
            let body =
                json!({"totalCount":items.as_array().unwrap().len(),"items":items,"hasMore":false});
            SyntheticReply::json("GET", &path, 200, &body.to_string()).unwrap()
        };
        let done = |id: &str, owner: &str| {
            json!({"id":id, "ownerUserId": owner, "status":"idle", "substatus":["unread"],
            "activeBackgroundWorkCount":0, "lastMessageAt":"2026-05-23T02:03:04.005Z"})
        };
        let (_owner, _net, r) = fixture(vec![
            statuses(
                "working",
                json!([
                    {"id":"shared","ownerUserId":"other","status":"working"},
                    {"id":"transferred","ownerUserId":"subject-one","status":"working"},
                    {"id":"unproven","status":"working"}
                ]),
            ),
            statuses(
                "waiting",
                json!([{"id":"mine","ownerUserId":"subject-one","status":"waiting"}]),
            ),
            idle(json!([done("historical", "subject-one")])),
            statuses("working", json!([])),
            statuses("waiting", json!([])),
            idle(json!([
                done("shared", "other"),
                done("mine", "subject-one"),
                done("transferred", "other"),
                done("unproven", "subject-one")
            ])),
        ])
        .await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let out = events.clone();
        let owns = r.owner_check();
        r.set_completed(Arc::new(move |id, rev| {
            out.lock().unwrap().push(format!("{id}:{rev}"))
        }));
        r.configure_work(
            Follow {
                notify_done: true,
                ..Follow::default()
            },
            false,
        );
        wait_for(&r, |s| s.unread.coverage.is_some()).await;
        assert!(events.lock().unwrap().is_empty());
        assert!(owns("mine") && owns("historical") && !owns("unproven") && !owns("shared"));
        {
            let mut s = r.inner();
            assert!(!owns("mine")); // never wait behind another reader/policy lock
            assert!(s.plan.desired.is_empty() && s.panes.is_empty() && s.run.is_none());
            s.next_scan = None;
        }
        r.changed.send_replace(());
        wait_for(&r, |s| s.history.len() >= 6 && s.next_scan.is_some()).await;
        assert_eq!(*events.lock().unwrap(), ["mine:2026-05-23T02:03:04.005Z"]);
        assert_eq!(r.recent(true), json!({"items":[],"preparedUnread":[]}));
        assert!(!owns("transferred") && !owns("shared"));
        {
            let s = r.inner();
            assert!(s.plan.desired.is_empty() && s.panes.is_empty() && s.run.is_none());
            assert_eq!(s.history.len(), 6);
            assert_eq!(s.untracked, 0);
        }
        r.pause();
        assert!(!owns("mine"));
    }

    fn scans(active: &[&str], idle: Value) -> Results {
        let mut a = Discovery::new(2).unwrap();
        let mut u = Discovery::unread(2).unwrap();
        let working: Vec<_> = active
            .iter()
            .map(|n| json!({"id":n,"status":"working","ownerUserId":"subject-one"}))
            .collect();
        let page = |items: Value| {
            serde_json::to_vec(&json!({
                "totalCount":items.as_array().unwrap().len(),"items":items,"hasMore":false
            }))
            .unwrap()
        };
        a.accept(ActivityState::Working, None, &page(json!(working)))
            .unwrap();
        a.accept(ActivityState::Waiting, None, &page(json!([])))
            .unwrap();
        u.accept(ActivityState::Idle, None, &page(idle)).unwrap();
        Results {
            active: Some(Ok(a)),
            unread: Some(Ok(u)),
        }
    }
    #[tokio::test]
    async fn only_verified_transitions_alert_and_only_explicit_evidence_withdraws() {
        let (_owner, net, r) = fixture(vec![tail("n1")]).await;
        let run = Arc::new(SocketRun {
            stop: watch::channel(false).0,
        });
        {
            let mut s = r.inner();
            s.follow = Follow {
                active: true,
                unread: true,
                notify_done: true,
            };
            s.active.enabled = true;
            s.unread.enabled = true;
            s.coordinator = Some(run.clone());
        }
        let events = Arc::new(Mutex::new(Vec::new()));
        let out = events.clone();
        let weak = Arc::downgrade(&r);
        r.set_completed(Arc::new(move |id, rev| {
            assert!(weak.upgrade().unwrap().state.try_lock().is_ok());
            out.lock().unwrap().push(format!("{id}:{rev}"));
        }));
        let publish = |active: &[&str], idle: Value| {
            assert!(publish_scan(&r, &net, &run, scans(active, idle)))
        };
        let done = |id: &str, rev: u64| {
            json!({"id":id,"status":"idle","substatus":["unread"],
            "messageVersion":rev,"activeBackgroundWorkCount":0,"ownerUserId":"subject-one"})
        };
        publish(
            &["n1", "n2", "n3", "n4", "n5"],
            json!([done("historic", 1)]),
        );
        assert!(events.lock().unwrap().is_empty());
        r.read(&net, "n1", None).await.unwrap();
        assert!(!r.inner().panes["n1"].refresh_tail);
        publish(
            &["n3"],
            json!([
                done("n1", 8),
                {"id":"n2","status":"idle","substatus":["unread"],"messageVersion":2,"activeBackgroundWorkCount":1},
                done("n3", 2),
                {"id":"n4","status":"idle","substatus":["unread"],"messageVersion":2},
                {"id":"n5","status":"idle","substatus":["unread"],"activeBackgroundWorkCount":0}
            ]),
        );
        assert!(r.inner().panes["n1"].refresh_tail);
        assert_eq!(r.inner().plan.priorities["n3"], Priority::RunningOrWaiting);
        publish(&[], json!([done("n1", 8)]));
        publish(&[], json!([])); // absence alone never means read
        publish(&[], json!([{"id":"n1","status":"idle"}]));
        assert_eq!(*events.lock().unwrap(), ["n1:8"]);
        publish(&[], json!([{"id":"n1","status":"idle","substatus":[]}]));
        publish(&["n1"], json!([]));
        publish(&[], json!([done("n1", 12)]));
        publish(&["n1"], json!([]));
        assert_eq!(*events.lock().unwrap(), ["n1:8", "n1:", "n1:12", "n1:"]);
        r.pause();
        assert!(!publish_scan(
            &r,
            &net,
            &run,
            scans(&[], json!([done("n1", 13)]))
        ));
        assert_eq!(events.lock().unwrap().len(), 4);
    }
    #[tokio::test]
    async fn disabling_discovery_cancels_the_pass_before_any_late_publication() {
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let (_owner, _net, r) = fixture(vec![page("working", None, "a", None, 1)
            .notify_started(started.clone())
            .wait_for(finish.clone())])
        .await;
        r.configure_work(
            Follow {
                active: true,
                ..Follow::default()
            },
            false,
        );
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let run = r.inner().coordinator.clone().unwrap();
        r.configure_work(Follow::default(), false);
        finish.notify_one();
        assert!(*run.stop.borrow());
        assert!(!publish_scan(
            &r,
            &_net,
            &run,
            Results {
                active: Some(Ok(Discovery::new(2).unwrap())),
                unread: None
            }
        ));
        let s = r.inner();
        assert!(s.active.ids.is_empty() && s.active.coverage.is_none() && s.coordinator.is_none());
    }
}
