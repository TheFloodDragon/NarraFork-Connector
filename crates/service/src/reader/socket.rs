//! One logical worker per Reader. The network crate also owns the physical per-mount slot.
use super::*;
use connector_net::{LegacyWsPolicy, NarratorSocket, WsChildAnchor, WsCoordinates};
use connector_sync::scheduler::InterestKind;
use serde::Deserialize;
use std::{collections::BTreeSet, sync::Weak};

const ONLINE_PROOF: Duration = Duration::from_secs(15 * 60);
pub(super) const MAX_FAILURES: u8 = 6;
const ACK_DEADLINE: Duration = Duration::from_secs(15);
const RECHECK: Duration = Duration::from_secs(3);

impl Inner {
    pub(super) fn run_current(&self, run: &Arc<SocketRun>) -> bool {
        self.phase == Phase::Active
            && self.streaming
            && self.hot != 0
            && self.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, run))
    }
}
impl Reader {
    pub(super) fn maybe_start(self: &Arc<Self>, net: &Server) {
        let (run, changes) = {
            let mut s = self.inner();
            if s.phase != Phase::Active
                || !s.streaming
                || s.run.is_some()
                || s.hot == 0
                || s.check_net(net).is_err()
                || s.next_socket.is_some_and(|t| t > Instant::now())
                || s.socket_failures >= MAX_FAILURES
                || !s
                    .plan
                    .desired
                    .iter()
                    .any(|n| s.panes.get(n).is_some_and(eligible))
            {
                return;
            }
            let run = Arc::new(SocketRun {
                stop: watch::channel(false).0,
            });
            s.run = Some(run.clone());
            (run, self.changed.subscribe())
        };
        tokio::spawn(worker(Arc::downgrade(self), net.clone(), run, changes));
    }
    // Only invalidated, still-demanded tails are recovered automatically. An earlier window
    // remains marked for review until the user explicitly opens it with read_foreground.
    fn recover_one(self: &Arc<Self>, net: &Server, run: &Arc<SocketRun>) -> bool {
        let work = {
            let mut s = self.inner();
            if !s.run_current(run) || s.check_net(net).is_err() {
                return false;
            }
            s.replan(now(), Instant::now());
            let Some((pane, key)) = s.session.next_refresh() else {
                return false;
            };
            if key != PageKey::Tail || !s.plan.desired.iter().any(|id| id == pane.narrator_id()) {
                return true;
            }
            let id = (pane.narrator_id().to_owned(), key);
            match Self::flight(&mut s, id.clone(), pane) {
                Ok((f, true)) => Some((id, f)),
                _ => None,
            }
        };
        if let Some((id, flight)) = work {
            self.spawn_tail(net, run, id, flight);
        }
        true
    }
    fn spawn_tail(
        self: &Arc<Self>,
        net: &Server,
        run: &Arc<SocketRun>,
        id: WindowId,
        flight: Arc<Flight>,
    ) {
        let reader = self.clone();
        let net = net.clone();
        let mut stop = run.stop.subscribe();
        tokio::spawn(async move {
            // The guard inside drive_read tears down the actual request when the scope closes.
            tokio::select! {biased;_=stop.wait_for(|v|*v)=>{},_=reader.drive_read(&net,&id,&flight,false)=>{}}
            // An already-cancelled run can win before drive_read was polled at all.
            let mut s = reader.inner();
            if s.flights.get(&id).is_some_and(|f| Arc::ptr_eq(f, &flight)) {
                s.flights.remove(&id);
                flight.signal.send_replace(FlightState::Stale);
            }
        });
    }
}
pub(super) fn eligible(d: &Demand) -> bool {
    !d.denied && !d.unavailable && d.tail.is_some_and(|(_, t)| t.elapsed() < ONLINE_PROOF)
}
struct Active {
    pane: Pane,
    request: String,
    sent: Instant,
    acked: bool,
}
type Book = BTreeMap<String, Active>;

async fn worker(
    weak: Weak<Reader>,
    net: Server,
    run: Arc<SocketRun>,
    changes: watch::Receiver<()>,
) {
    let mut stop = run.stop.subscribe();
    let result = tokio::select! { biased;
        _=stop.wait_for(|v|*v)=>Err(NetError::Cancelled),
        r=connected(&weak,&net,&run,changes)=>r,
    };
    let Some(reader) = weak.upgrade() else { return };
    let notify = {
        let mut s = reader.inner();
        if !s.run_current(&run) {
            return;
        }
        s.stop_socket();
        match result {
            Ok(()) => {
                s.next_socket = None;
                None
            }
            Err(
                NetError::RequiresProbe
                | NetError::Unauthorized(_)
                | NetError::Forbidden
                | NetError::AccountMismatch
                | NetError::NotVerified
                | NetError::Tls
                | NetError::Redirect,
            ) => {
                s.freeze();
                s.access_lost.clone()
            }
            Err(NetError::Cancelled) if !net.is_disconnected() && s.check_net(&net).is_err() => {
                s.freeze();
                s.access_lost.clone()
            }
            Err(
                NetError::PolicyDenied
                | NetError::UnsupportedPlatform
                | NetError::NotFound
                | NetError::WrongContentType,
            ) => {
                s.socket_failures = MAX_FAILURES;
                s.next_socket = None;
                None
            }
            Err(e) => {
                // The coordinator gets a fresh authorized tail before reconnecting.
                s.clear_proofs();
                s.socket_failures = s.socket_failures.saturating_add(1);
                let seconds = match e {
                    NetError::RateLimited { retry_after_secs } => retry_after_secs.max(1),
                    _ => (3_u64 << s.socket_failures.saturating_sub(1).min(5)).min(60) + s.jitter(),
                };
                s.next_socket = Instant::now().checked_add(Duration::from_secs(seconds));
                if matches!(e, NetError::RateLimited { .. }) && s.next_socket.is_some() {
                    s.socket_failures = s.socket_failures.min(MAX_FAILURES - 1);
                } else if s.next_socket.is_none() {
                    s.socket_failures = MAX_FAILURES;
                }
                None
            }
        }
    };
    if let Some(f) = notify {
        f(None);
    }
    reader.changed.send_replace(());
}
async fn connected(
    weak: &Weak<Reader>,
    net: &Server,
    run: &Arc<SocketRun>,
    mut changes: watch::Receiver<()>,
) -> std::result::Result<(), NetError> {
    let mut ws = net.open_socket(LegacyWsPolicy::AllowQueryToken).await?;
    let (scope, hint) = {
        let r = weak.upgrade().ok_or(NetError::Cancelled)?;
        let mut s = r.inner();
        if !s.run_current(run)
            || s.check_net(net).is_err()
            || !s
                .plan
                .desired
                .iter()
                .any(|n| s.panes.get(n).is_some_and(eligible))
        {
            return Err(NetError::Cancelled);
        }
        let scope = s.session.open_socket().map_err(|_| NetError::Cancelled)?;
        s.scope = Some(scope);
        let which = if s.ever_connected {
            "reconnected"
        } else {
            "connected"
        };
        s.ever_connected = true;
        (scope, s.hint.clone().map(|f| (f, which)))
    };
    if let Some((f, which)) = hint {
        f(which);
    }
    let mut book = Book::new();
    let mut replan = true;
    let mut check_after = None;
    let mut next_check = Instant::now();
    let mut timer = tokio::time::interval(Duration::from_secs(1));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if replan {
            if !reconcile(weak, net, run, &scope, &mut ws, &mut book).await? {
                return Ok(());
            }
        }
        tokio::select! {
            c=changes.changed()=>{if c.is_err(){return Err(NetError::Cancelled);}replan=true;}
            _=timer.tick()=>{
                let r=weak.upgrade().ok_or(NetError::Cancelled)?;
                {let mut s=r.inner();if !s.run_current(run)||s.check_net(net).is_err(){return Err(NetError::Cancelled);}
                    if s.session.tick(now()).is_err(){return Err(NetError::RequiresProbe);} }
                if book.values().any(|b|!b.acked&&b.sent.elapsed()>=ACK_DEADLINE){return Err(NetError::Timeout);}
                if check_after.is_some_and(|t:Instant|t<=Instant::now()) && Instant::now()>=next_check {
                    check_after=if r.recover_one(net,run){Some(Instant::now()+RECHECK)}else{None};next_check=Instant::now()+RECHECK;
                }
                replan=true;
            }
            f=ws.next()=>{
                let f=f?;let r=weak.upgrade().ok_or(NetError::Cancelled)?;
                let outcome=ingest(&r,net,run,&scope,&mut book,f.as_bytes())?;
                if outcome.refresh {check_after.get_or_insert_with(||Instant::now()+Duration::from_millis(500));}
                replan=outcome.replan;
            }
        }
    }
}
async fn reconcile(
    weak: &Weak<Reader>,
    net: &Server,
    run: &Arc<SocketRun>,
    scope: &SocketScope,
    ws: &mut NarratorSocket,
    book: &mut Book,
) -> std::result::Result<bool, NetError> {
    let (remove, scheduled) = {
        let r = weak.upgrade().ok_or(NetError::Cancelled)?;
        let mut s = r.inner();
        if !s.run_current(run) || s.check_net(net).is_err() {
            return Err(NetError::Cancelled);
        }
        let wall = now();
        s.replan(wall, Instant::now());
        s.session.tick(wall).map_err(|_| NetError::RequiresProbe)?;
        let desired: BTreeSet<_> = s.plan.desired.iter().collect();
        let remove: Vec<_> = book
            .iter()
            .filter(|(id, b)| {
                !desired.contains(id)
                    || !s.holds(&b.pane)
                    || !s.panes.get(*id).is_some_and(eligible)
                    || !s
                        .session
                        .subscription_current(scope, &b.pane, &b.request, wall)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &remove {
            if let Some(b) = book.remove(id) {
                let _ = s.session.unsubscribe(scope, &b.pane);
            }
            if let Some(d) = s.panes.get_mut(id) {
                d.tracking = Tracking::None;
            }
        }
        (remove, s.plan.desired.clone())
    };
    if !remove.is_empty() {
        let ids: Vec<_> = remove.iter().map(String::as_str).collect();
        ws.unsubscribe(&ids).await?;
    }
    for id in &scheduled {
        if book.values().filter(|b| !b.acked).count() >= 2 {
            break;
        }
        if book.contains_key(id) {
            continue;
        }
        let (pane, mut sub) = {
            let r = weak.upgrade().ok_or(NetError::Cancelled)?;
            let mut s = r.inner();
            if !s.run_current(run) || s.check_net(net).is_err() {
                return Err(NetError::Cancelled);
            }
            s.replan(now(), Instant::now());
            if !s.plan.desired.contains(id) {
                continue;
            }
            let Some(pane) = s
                .panes
                .get(id)
                .filter(|d| eligible(d))
                .map(|d| d.pane.clone())
            else {
                if let Some((window, flight)) = Reader::prepare_tail(&mut s, id, Instant::now()) {
                    r.spawn_tail(net, run, window, flight);
                }
                continue;
            };
            let sub = match s
                .session
                .subscribe(scope, &pane, InterestKind::Messages, now())
            {
                Ok(sub) => sub,
                Err(SyncError::Busy) => break,
                Err(SyncError::Locked | SyncError::Storage) => return Err(NetError::RequiresProbe),
                Err(_) => continue,
            };
            (pane, sub)
        };
        let coord = WsCoordinates {
            version: sub.version,
            parent_last_message_id: sub.parent_last_message_id().map(str::to_owned),
            child_anchors: sub
                .child_anchors()
                .map(|(tool, n, m)| WsChildAnchor {
                    parent_tool_use_id: tool.to_owned(),
                    narrator_id: n.map(str::to_owned),
                    last_message_id: m.map(str::to_owned),
                })
                .collect(),
        };
        let sent = ws.subscribe_messages(id, Some(coord)).await;
        let keep = {
            let r = weak.upgrade().ok_or(NetError::Cancelled)?;
            let mut s = r.inner();
            if !s.run_current(run) || s.check_net(net).is_err() {
                return Err(NetError::Cancelled);
            }
            s.replan(now(), Instant::now());
            match sent {
                Ok(ref request)
                    if s.holds(&pane)
                        && s.plan.desired.contains(id)
                        && s.panes.get(id).is_some_and(eligible) =>
                {
                    s.session
                        .associate_request_id(scope, &mut sub, request.as_str())
                        .map_err(|_| NetError::Protocol)?;
                    s.panes.get_mut(id).expect("current pane").tracking = Tracking::Pending;
                    book.insert(
                        id.clone(),
                        Active {
                            pane,
                            request: request.as_str().to_owned(),
                            sent: Instant::now(),
                            acked: false,
                        },
                    );
                    true
                }
                Ok(_) => {
                    let _ = s.session.unsubscribe(scope, &pane);
                    false
                }
                Err(NetError::Busy) => {
                    let _ = s.session.unsubscribe(scope, &pane);
                    break;
                }
                Err(e) => {
                    let _ = s.session.unsubscribe(scope, &pane);
                    return Err(e);
                }
            }
        };
        if !keep {
            ws.unsubscribe(&[id.as_str()]).await?;
        }
    }
    Ok(!scheduled.is_empty())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    narrator_id: Option<&'a str>,
    subscription_request_id: Option<&'a str>,
}
struct Effects {
    refresh: bool,
    replan: bool,
}
fn feed_event(name: &str) -> Option<&'static str> {
    match name {
        "human_attention_changed" => Some("human_attention_changed"),
        "notification_center_changed" => Some("notification_center_changed"),
        "chat:unread_changed" => Some("chat:unread_changed"),
        "knowledge:review_inbox_changed" => Some("knowledge:review_inbox_changed"),
        _ => None,
    }
}
fn ingest(
    r: &Reader,
    net: &Server,
    run: &Arc<SocketRun>,
    scope: &SocketScope,
    book: &mut Book,
    body: &[u8],
) -> std::result::Result<Effects, NetError> {
    let h = serde_json::from_slice::<Header>(body).map_err(|_| NetError::Protocol)?;
    let mut hint = None;
    let mut loss = None;
    let mut effect = Effects {
        refresh: false,
        replan: false,
    };
    {
        let mut s = r.inner();
        if !s.run_current(run) || s.scope.as_ref() != Some(scope) || s.check_net(net).is_err() {
            return Err(NetError::Cancelled);
        }
        if let Some(event) = feed_event(h.kind) {
            hint = s.hint.clone().map(|f| (f, event));
        } else {
            // Feed the untouched first-party frame. Only an exact sent request, target, socket
            // and successfully decoded ACK can change the UI tracking indicator.
            let applied = s.session.ingest(scope, body, now());
            match applied {
                Err(SyncError::Locked | SyncError::Storage) => {
                    s.freeze();
                    loss = Some((s.access_lost.clone(), None));
                }
                Err(SyncError::Denied) => {
                    if let Some(n) = h.narrator_id {
                        s.deny(n);
                        book.remove(n);
                        loss = Some((s.access_lost.clone(), Some(n)));
                        effect.replan = true;
                    } else {
                        s.freeze();
                        loss = Some((s.access_lost.clone(), None));
                    }
                }
                Err(SyncError::BackPressure | SyncError::RateLimited) => {
                    return Err(NetError::Limit)
                }
                Err(SyncError::NeedsRefresh | SyncError::Stale) => effect.refresh = true,
                Err(_) => return Err(NetError::Protocol),
                Ok(()) => {
                    if let Some((n, b)) =
                        h.narrator_id.and_then(|n| book.get_mut(n).map(|b| (n, b)))
                    {
                        if matches!(h.kind, "sync_ok" | "catch_up")
                            && h.subscription_request_id == Some(b.request.as_str())
                            && s.holds(&b.pane)
                        {
                            b.acked = true;
                            s.socket_failures = 0;
                            if let Some(d) = s.panes.get_mut(n) {
                                d.tracking = Tracking::Messages;
                            }
                            effect.replan = true;
                        }
                    }
                    effect.refresh = matches!(
                        h.kind,
                        "sync_ok"
                            | "catch_up"
                            | "message"
                            | "message_updated"
                            | "message_upserted"
                            | "messages_deleted"
                            | "full_reload"
                            | "status_change"
                    );
                }
            }
        }
    }
    if let Some((f, e)) = hint {
        f(e);
    }
    if let Some((Some(f), n)) = loss {
        f(n);
    }
    Ok(effect)
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use crate::reader::tests::fixture;

    #[tokio::test]
    async fn scope_and_real_positive_request_field_gate_streaming_not_page_handoff() {
        let (_owner, net, r) = fixture(vec![]).await;
        let (pane, run, scope, mut book) = {
            let mut s = r.inner();
            s.streaming = true;
            let pane = s.open("alpha").unwrap();
            let doc=br#"{"narratorId":"alpha","messages":[],"minSeq":null,"maxSeq":null,"hasPrev":false,"hasNext":false,"messageVersion":9}"#;
            let t = s.session.begin_read(&pane, PageKey::Tail, now()).unwrap();
            s.session
                .finish_read(&t, HttpWindow::ok(doc, None), now())
                .unwrap();
            s.tail_success(&pane, Protocol::Tree);
            let run = Arc::new(SocketRun {
                stop: watch::channel(false).0,
            });
            s.run = Some(run.clone());
            let scope = s.session.open_socket().unwrap();
            s.scope = Some(scope);
            let mut sub = s
                .session
                .subscribe(&scope, &pane, InterestKind::Messages, now())
                .unwrap();
            s.session
                .associate_request_id(&scope, &mut sub, "wire-17")
                .unwrap();
            s.panes.get_mut("alpha").unwrap().tracking = Tracking::Pending;
            let book = BTreeMap::from([(
                "alpha".into(),
                Active {
                    pane: pane.clone(),
                    request: "wire-17".into(),
                    sent: Instant::now(),
                    acked: false,
                },
            )]);
            (pane, run, scope, book)
        };
        let wrong = br#"{"type":"sync_ok","narratorId":"alpha","requestId":"wire-17","version":9}"#;
        assert!(
            ingest(&r, &net, &run, &scope, &mut book, wrong)
                .unwrap()
                .refresh
        );
        assert!(!book["alpha"].acked);
        let late=br#"{"type":"sync_ok","narratorId":"alpha","subscriptionRequestId":"wire-99","version":9}"#;
        assert!(
            ingest(&r, &net, &run, &scope, &mut book, late)
                .unwrap()
                .refresh
        );
        assert!(!book["alpha"].acked);
        let actual=br#"{"type":"sync_ok","narratorId":"alpha","subscriptionRequestId":"wire-17","version":9}"#;
        assert!(
            ingest(&r, &net, &run, &scope, &mut book, actual)
                .unwrap()
                .replan
        );
        let view = r.inner().project(&pane, PageKey::Tail, true).unwrap();
        assert_eq!(view["tracking"], "untracked");
        assert_eq!(view["status"], "syncing");
        assert_eq!(view["gap"], true);
        let denied = br#"{"type":"subscribe_denied","narratorId":"alpha","requestId":"wire-17"}"#;
        assert!(
            ingest(&r, &net, &run, &scope, &mut book, denied)
                .unwrap()
                .replan
        );
        assert_eq!(r.snapshot("alpha", None).unwrap()["status"], "lostAccess");
        r.pause();
        assert!(matches!(
            ingest(&r, &net, &run, &scope, &mut book, actual),
            Err(NetError::Cancelled)
        ));
    }
}
