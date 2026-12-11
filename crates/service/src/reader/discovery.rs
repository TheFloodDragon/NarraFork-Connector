//! A bounded pass over the selected account: IDs only, in memory, never an ACL grant.
use super::*;
use connector_net::{Cursor, NarratorStatus};
use connector_sync::scheduler::{ActivityState, Discovery};
use std::sync::Weak;

const PAGES_PER_STATE: usize = 2;
const ACTIVE_POLL: Duration = Duration::from_secs(45);
const IDLE_POLL: Duration = Duration::from_secs(60);
const TAIL_RETRY: Duration = Duration::from_secs(5);

impl Reader {
    /// Discovery only needs authorized HTTP; opening a socket still needs separate consent.
    pub fn configure_work(self: &Arc<Self>, discover: bool, stream: bool) {
        let start = {
            let mut s = self.inner();
            if s.discovery != discover {
                s.stop_coordinator();
                s.clear_discovery();
                s.discovery = discover;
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
                || !(discover || stream)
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
impl Inner {
    fn scan_current(&self, run: &Arc<SocketRun>) -> bool {
        self.discovery && self.coordinator_current(run)
    }
    fn coordinator_current(&self, run: &Arc<SocketRun>) -> bool {
        self.phase == Phase::Active
            && !self.unsupported
            && self
                .coordinator
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(r, run))
    }
    fn accept_discovery(&mut self, completed: Discovery, at: Instant) {
        let partial = completed.truncated() || completed.remaining() != 0;
        if !partial {
            self.active_ids.clear();
        }
        for id in completed.ids() {
            if !self.suppressed.contains(id) {
                self.active_ids.insert(id.to_owned(), at);
            }
        }
        while self.active_ids.len() > MAX_CANDIDATES {
            if let Some(id) = self
                .active_ids
                .iter()
                .min_by_key(|(_, t)| *t)
                .map(|(n, _)| n.clone())
            {
                self.active_ids.remove(&id);
            }
        }
        self.coverage = Some((completed.remaining(), partial));
        self.scan_stale = false;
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
            let scan = s.discovery && !s.scan_blocked && s.next_scan.is_none_or(|n| n <= t);
            let mut next = s.next_expiry(wall, t);
            if s.discovery && !s.scan_blocked {
                next = earliest(next, s.next_scan);
            }
            let mut tail = None;
            if s.run.is_none()
                && s.streaming
                && s.socket_failures < socket::MAX_FAILURES
                && !s.plan.desired.is_empty()
            {
                if let Some(deadline) = s.next_socket.filter(|&d| d > t) {
                    next = earliest(next, Some(deadline));
                } else if !scan {
                    let ids = s.plan.desired.clone();
                    if !ids
                        .iter()
                        .any(|n| s.panes.get(n).is_some_and(socket::eligible))
                    {
                        for n in ids {
                            if let Some(f) = Reader::prepare_tail(&mut s, &n, t) {
                                tail = Some(f);
                                break;
                            }
                            let retry = s
                                .panes
                                .get(&n)
                                .and_then(|d| d.retry_tail)
                                .filter(|&d| d > t);
                            next = earliest(next, retry);
                        }
                    }
                }
                next = earliest(next, s.plan.planned_at.map(|p| p + QUANTUM));
            }
            (scan, tail, next)
        };
        if scan {
            let outcome = pass(weak, net, run).await;
            if !publish_scan(&r, net, run, outcome) {
                return;
            }
            continue;
        }
        if let Some((id, flight)) = bootstrap {
            let _ = r.drive_read(net, &id, &flight, false).await;
            continue;
        }
        r.maybe_start(net);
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

fn publish_scan(
    r: &Reader,
    net: &Server,
    run: &Arc<SocketRun>,
    outcome: std::result::Result<Discovery, NetError>,
) -> bool {
    let notification = {
        let mut s = r.inner();
        if !s.scan_current(run) {
            return false;
        }
        let t = Instant::now();
        match outcome {
            Ok(d) if s.check_net(net).is_ok() => {
                s.accept_discovery(d, t);
                let interval = if s.active_ids.is_empty() {
                    IDLE_POLL
                } else {
                    ACTIVE_POLL
                };
                s.next_scan = Some(t + interval + Duration::from_secs(s.jitter()));
                None
            }
            Err(NetError::PostgresUnsupported) => {
                s.domain_unavailable();
                return false;
            }
            Err(
                NetError::Unauthorized(_)
                | NetError::NotVerified
                | NetError::AccountMismatch
                | NetError::RequiresProbe
                | NetError::Tls
                | NetError::Redirect,
            ) => {
                s.freeze();
                s.access_lost.clone()
            }
            Err(
                NetError::Forbidden
                | NetError::NotFound
                | NetError::WrongContentType
                | NetError::Protocol
                | NetError::UnsupportedPlatform,
            ) => {
                // Denial of a collection is not denial of individual authorized windows.
                s.scan_blocked = true;
                s.scan_stale = true;
                None
            }
            Err(NetError::RateLimited { retry_after_secs }) => {
                s.scan_stale = true;
                s.next_scan = t.checked_add(Duration::from_secs(retry_after_secs.max(1)));
                s.scan_blocked = s.next_scan.is_none();
                None
            }
            _ => {
                s.scan_stale = true;
                s.next_scan = Some(t + IDLE_POLL);
                None
            }
        }
    };
    r.changed.send_replace(());
    if let Some(notify) = notification {
        notify(None);
        return false;
    }
    true
}
async fn pass(
    weak: &Weak<Reader>,
    net: &Server,
    run: &Arc<SocketRun>,
) -> std::result::Result<Discovery, NetError> {
    let mut pass = Discovery::new(PAGES_PER_STATE).map_err(|_| NetError::InvalidInput)?;
    while let Some(req) = pass.next_request() {
        let state = req.state;
        let cursor = req.cursor.map(str::to_owned);
        let route = ReadRoute::Narrators {
            status: match state {
                ActivityState::Working => NarratorStatus::Running,
                ActivityState::Waiting => NarratorStatus::Waiting,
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

    #[tokio::test]
    async fn no_viewport_or_socket_needed_to_discover_but_ids_do_not_grant_read() {
        let (_owner, _net, r) = fixture(vec![
            page("working", None, "a", Some("opaque"), 2),
            page("working", Some("opaque"), "b", None, 2),
            page("waiting", None, "c", None, 1),
        ])
        .await;
        let mut changed = r.changed.subscribe();
        r.configure_work(true, false);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if r.inner().coverage.is_some() {
                    break;
                }
                changed.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        {
            let s = r.inner();
            assert_eq!(s.coverage, Some((0, false)));
            assert_eq!(
                s.active_ids.keys().map(String::as_str).collect::<Vec<_>>(),
                ["a", "b", "c"]
            );
            assert!(s.views.is_empty() && s.panes.is_empty() && s.run.is_none());
        }
        assert_eq!(r.snapshot("a", None).unwrap()["status"], "firstSync");
        r.configure_work(false, false);
        assert!(r.inner().active_ids.is_empty());
    }

    #[tokio::test]
    async fn disabling_discovery_cancels_the_pass_before_any_late_publication() {
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let (_owner, _net, r) = fixture(vec![page("working", None, "a", None, 1)
            .notify_started(started.clone())
            .wait_for(finish.clone())])
        .await;
        r.configure_work(true, false);
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let run = r.inner().coordinator.clone().unwrap();
        r.configure_work(false, false);
        finish.notify_one();
        assert!(*run.stop.borrow());
        assert!(!publish_scan(
            &r,
            &_net,
            &run,
            Ok(Discovery::new(2).unwrap())
        ));
        let s = r.inner();
        assert!(s.active_ids.is_empty() && s.coverage.is_none() && s.coordinator.is_none());
    }
}
