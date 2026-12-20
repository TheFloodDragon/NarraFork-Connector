use super::*;
use connector_net::AuthFailure;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use tempfile::TempDir;

fn attention(n: &str, t: &str, r: &str, act: bool) -> Value {
    json!({"id":format!("permission:{r}"),"narratorId":n,"requestId":r,"toolCallId":t,"canAct":act,
        "source":"permission","kind":"permission","summary":"do not project","narratorTitle":"secret title"})
}
fn addressed(n: &str, t: &str) -> Value {
    json!({"id":"n1","narratorId":n,"kind":"permission_request","sourceKey":t,"sourceState":"active","readAt":null,
        "link":{"type":"narrator","narratorId":n},"preview":"private","title":"secret title"})
}
fn activity_room(r: &str, m: &str) -> Value {
    json!({"id":"private-activity","kind":"chat_message","sourceKey":m,"sourceState":"active",
    "readAt":null,"link":{"type":"chat_room","roomId":r},"preview":"private body"})
}
fn message(room: &str, id: &str, seq: u64, sender: &str) -> Value {
    json!({"kind":"text","roomId":room,"id":id,"seq":seq,"deletedAt":null,
    "sender":{"id":sender},"contentText":"PRIVATE BODY"})
}
fn page(rows: Vec<Value>) -> Value {
    json!({"items":rows,"nextCursor":null})
}

struct TestNet {
    ready: AtomicBool,
    reads: Mutex<Vec<ReadRoute>>,
    atts: Mutex<Value>,
    activity: Mutex<Value>,
    unread: Mutex<Value>,
    room: Mutex<Value>,
    error: Mutex<Option<NetError>>,
    stall: AtomicBool,
    started: tokio::sync::Notify,
    dropped: AtomicUsize,
    writes: AtomicUsize,
    verifies: AtomicUsize,
    write_error: Mutex<Option<NetError>>,
    bad_receipt: AtomicBool,
}
impl Default for TestNet {
    fn default() -> Self {
        Self {
            ready: AtomicBool::new(true),
            reads: Mutex::default(),
            atts: Mutex::new(page(vec![])),
            activity: Mutex::new(page(vec![])),
            unread: Mutex::new(json!({"dmTotal":0,"dmTotalCapped":false,"byRoom":{}})),
            room: Mutex::new(json!({"messages":[],"hasMore":false,"nextBeforeSeq":null})),
            error: Mutex::default(),
            stall: AtomicBool::new(false),
            started: Default::default(),
            dropped: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            verifies: AtomicUsize::new(0),
            write_error: Mutex::new(None),
            bad_receipt: AtomicBool::new(false),
        }
    }
}
impl Transport for TestNet {
    fn supports_decisions(&self) -> bool {
        true
    }
    fn verify_decision<'a>(&'a self, subject: &'a str) -> Returned<'a> {
        Box::pin(async move {
            self.verifies.fetch_add(1, Ordering::SeqCst);
            self.identity(subject)?;
            Ok(Value::Null)
        })
    }
    fn conditional_send<'a>(
        &'a self,
        quick: &'a projection::Quick,
        operation: &'a str,
        admission: Admission,
    ) -> Returned<'a> {
        Box::pin(async move {
            if !admission() {
                return Err(NetError::PolicyDenied);
            }
            self.writes.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = *self.write_error.lock().unwrap() {
                return Err(error);
            }
            if self.bad_receipt.load(Ordering::SeqCst) {
                return Ok(json!({"ok":true}));
            }
            Ok(
                json!({"ok":true,"attentionId":quick.attention_id,"verb":quick.verb,
                "revision":quick.revision,"operationId":operation}),
            )
        })
    }
    fn identity(&self, subject: &str) -> Result<()> {
        if subject != "alice" {
            Err(NetError::AccountMismatch)
        } else if !self.ready.load(Ordering::Acquire) {
            Err(NetError::NotVerified)
        } else {
            Ok(())
        }
    }
    fn read(&self, route: ReadRoute) -> Returned<'_> {
        Box::pin(async move {
            self.reads.lock().unwrap().push(route.clone());
            self.started.notify_one();
            struct Guard<'a>(&'a AtomicUsize);
            impl Drop for Guard<'_> {
                fn drop(&mut self) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
            if self.stall.load(Ordering::Acquire) {
                let _guard = Guard(&self.dropped);
                std::future::pending::<()>().await;
            }
            if let Some(e) = *self.error.lock().unwrap() {
                return Err(e);
            }
            Ok(match route {
                ReadRoute::HumanAttention { .. } => self.atts.lock().unwrap().clone(),
                ReadRoute::HumanAttentionDetail { attention } => {
                    let rows = self.atts.lock().unwrap();
                    let Some(item) = rows["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|r| r["id"] == attention.as_str())
                    else {
                        return Err(NetError::NotFound);
                    };
                    json!({"item":item})
                }
                ReadRoute::Notifications { .. } => self.activity.lock().unwrap().clone(),
                ReadRoute::NotificationCounts => {
                    json!({"unreadActivities":2,"activitiesLowerBound":false})
                }
                ReadRoute::ChatUnread => self.unread.lock().unwrap().clone(),
                ReadRoute::ChatMessages { .. } => self.room.lock().unwrap().clone(),
                ReadRoute::KnowledgeReviewCount => json!({"count":4,"capped":true}),
                _ => panic!("unexpected route"),
            })
        })
    }
}
struct Env {
    f: Feed,
    net: Arc<TestNet>,
    _dir: TempDir,
    stop: watch::Sender<bool>,
    t: Instant,
}
impl Env {
    fn new(background: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut p = PolicyStore::open(dir.path()).unwrap();
        p.dispatch_native(&json!({"op":"device.update","foreground":false,"locked":false,"eligible":true,"online":true,"powerSaving":false,"notificationPermission":true})).unwrap();
        p.dispatch_native(&json!({"op":"device.scope","serverId":"server","visiblePanes":0,"userId":"alice","authEpoch":1,"selected":true,"verified":true})).unwrap();
        p.dispatch(&json!({"op":"policy.set","scope":"server","serverId":"server","expectedRevision":0,"patch":{"background":background,"chat":true,"review":true,"git":true,"tasks":true}})).unwrap();
        p.dispatch(&json!({"op":"policy.set","scope":"global","expectedRevision":1,"patch":{"systemNotifications":true}})).unwrap();
        let net = Arc::new(TestNet::default());
        let (stop, rx) = watch::channel(false);
        let f = Feed::start_inner(
            Arc::new(Mutex::new(p)),
            "server".into(),
            1,
            "alice".into(),
            net.clone(),
            rx,
        );
        // Drive one production cycle at a time; only its local monotonic hint budget uses this clock.
        f.task.abort();
        Self {
            f,
            net,
            _dir: dir,
            stop,
            t: Instant::now(),
        }
    }
    fn policy(&self) -> MutexGuard<'_, PolicyStore> {
        self.f.binding.policy().unwrap()
    }
    fn set(&self, patch: Value) {
        let mut p = self.policy();
        let rev = p
            .dispatch(&json!({"op":"policy.get","scope":"server","serverId":"server"}))
            .unwrap()["revision"]
            .clone();
        p.dispatch(&json!({"op":"policy.set","scope":"server","serverId":"server","expectedRevision":rev,"patch":patch})).unwrap();
    }
    fn inbox(&self) -> Vec<Value> {
        self.policy()
            .dispatch(&json!({"op":"inbox.list","serverId":"server"}))
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn add(&self, n: &str, t: &str, r: &str) {
        self.net.atts.lock().unwrap()["items"]
            .as_array_mut()
            .unwrap()
            .push(attention(n, t, r, true));
        self.net.activity.lock().unwrap()["items"]
            .as_array_mut()
            .unwrap()
            .push(addressed(n, t));
    }
    async fn tick(&self, s: &mut worker::Schedule, seconds: u64) {
        worker::cycle(&self.f.binding, s, self.t + Duration::from_secs(seconds))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn off_unselected_and_old_epoch_send_zero_business_requests() {
    let e = Env::new(false);
    let mut s = Default::default();
    for i in 0..=10 {
        e.f.hint("notification_center_changed");
        e.f.hint("knowledge:review_inbox_changed");
        e.tick(&mut s, i * 60).await;
    }
    assert!(e.net.reads.lock().unwrap().is_empty());
    assert!(e.inbox().is_empty());
    e.set(json!({"background":true}));
    e.policy().dispatch_native(&json!({"op":"device.scope","serverId":"server","visiblePanes":0,"selected":true,"userId":"alice","authEpoch":2,"verified":true})).unwrap();
    assert!(worker::cycle(&e.f.binding, &mut s, e.t).await.is_err());
    assert!(e.net.reads.lock().unwrap().is_empty());
    e.policy()
        .dispatch_native(
            &json!({"op":"device.scope","serverId":"server","visiblePanes":0,"selected":false}),
        )
        .unwrap();
    let _ = worker::cycle(&e.f.binding, &mut s, e.t).await;
    assert!(e.net.reads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tray_pause_with_zero_windows_stops_reads_without_erasing_instance_consent() {
    let e = Env::new(true); // verified instance, zero visible panes, foreground=false
    let mut schedule = Default::default();
    let pause = |enabled| {
        let mut policy = e.policy();
        let rev = policy
            .dispatch(&json!({"op":"policy.get","scope":"global"}))
            .unwrap()["revision"]
            .clone();
        policy.dispatch(&json!({"op":"policy.set","scope":"global","expectedRevision":rev,"patch":{"pauseAll":enabled}})).unwrap();
    };
    let reads = || e.net.reads.lock().unwrap().len();
    e.tick(&mut schedule, 0).await;
    let before = reads();
    assert!(before > 0);
    pause(true);
    e.add("paused", "tool", "request");
    e.f.hint("human_attention_changed");
    e.tick(&mut schedule, 20).await;
    e.tick(&mut schedule, 660).await;
    assert_eq!(reads(), before);
    assert!(e.inbox().is_empty());
    pause(false);
    e.tick(&mut schedule, 700).await;
    assert!(reads() > before);
    assert_eq!(e.inbox().len(), 1);
    assert!(e.f.system_actions().is_empty()); // resume establishes a quiet baseline
    let resumed = reads();
    e.policy()
        .dispatch_native(
            &json!({"op":"device.update","locked":true,"foreground":false,"eligible":false}),
        )
        .unwrap();
    e.f.hint("notification_center_changed");
    let _ = worker::cycle(&e.f.binding, &mut schedule, e.t + Duration::from_secs(1100)).await;
    assert_eq!(reads(), resumed);
}

#[tokio::test]
async fn recipient_and_attention_must_match_and_only_live_new_events_ring() {
    let e = Env::new(true);
    let mut s = Default::default();
    e.add("one", "t1", "r1");
    e.net.atts.lock().unwrap()["items"]
        .as_array_mut()
        .unwrap()
        .extend([
            attention("team", "t2", "r2", true),
            attention("noact", "t3", "r3", false),
        ]);
    e.net.activity.lock().unwrap()["items"]
        .as_array_mut()
        .unwrap()
        .extend([addressed("wrong", "t2"), addressed("noact", "t3")]);
    e.tick(&mut s, 0).await;
    assert_eq!(e.inbox().len(), 1);
    assert!(e.f.system_actions().is_empty());
    let st = e.f.status();
    assert_eq!(st["summaries"]["inboxCounts"]["pendingCount"], 2);
    assert_eq!(st["summaries"]["inboxCounts"]["activityUnread"], 2);
    assert_eq!(st["git"], "unsupportedBackgroundRoute");
    assert_eq!(st["domains"]["review"], "notChecked");
    let n = e.net.reads.lock().unwrap().len();
    e.add("live", "tl", "rl");
    for _ in 0..100 {
        (e.f.hint_handle())("human_attention_changed");
    }
    e.tick(&mut s, 14).await;
    assert_eq!(n, e.net.reads.lock().unwrap().len());
    e.tick(&mut s, 16).await;
    let ids = e.f.system_notifications();
    assert_eq!(ids.len(), 1);
    assert!(opaque(&ids[0].action_id) && ids[0].sound);
    assert_eq!(ids[0].kind, "waiting");
    assert_eq!(
        serde_json::to_value(&ids[0]).unwrap(),
        json!({"actionId":ids[0].action_id,"sound":true,"kind":"waiting","detail":"permission"})
    );
    assert!(e.f.system_notifications().is_empty());
    assert_eq!(e.inbox().len(), 2);
    e.f.hint("human_attention_changed");
    e.tick(&mut s, 32).await;
    assert!(e.f.system_actions().is_empty());
    e.add("afterreconnect", "tr", "rr");
    e.f.hint("reconnected");
    e.tick(&mut s, 48).await;
    assert_eq!(e.inbox().len(), 3);
    assert!(e.f.system_actions().is_empty());
    e.add("revoked", "t-del", "r-del");
    e.f.hint("human_attention_changed");
    e.tick(&mut s, 64).await;
    e.f.deny_target("revoked");
    assert_eq!(e.f.withdrawn_actions().len(), 1);
    assert!(e.f.system_actions().is_empty());
    assert_eq!(e.inbox().len(), 3);
    e.f.hint("human_attention_changed");
    e.tick(&mut s, 80).await;
    assert_eq!(e.inbox().len(), 3);
    assert!(!e.f.status().to_string().contains("secret"));
    assert!(!json!(e.inbox()).to_string().contains("private"));
}

#[tokio::test]
async fn fresh_dm_requires_current_user_activity_room_id_message_watermark_and_nonself_sender() {
    let e = Env::new(true);
    let mut s = Default::default();
    e.tick(&mut s, 0).await;
    *e.net.unread.lock().unwrap() = json!({"dmTotal":8,"dmTotalCapped":true,"byRoom":{"room1":8}});
    *e.net.activity.lock().unwrap() = page(vec![
        activity_room("room1", "m2"),
        activity_room("room1", "m3"),
        activity_room("other", "m4"),
    ]);
    *e.net.room.lock().unwrap() = json!({"messages":[message("room1","m1",2,"other"),message("room1","m2",4,"colleague"),message("room1","m3",6,"alice"),message("room1","m4",8,"colleague")],"hasMore":false,"nextBeforeSeq":null});
    e.f.hint("chat:unread_changed");
    e.tick(&mut s, 16).await;
    e.tick(&mut s, 18).await;
    let inbox = e.inbox();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["kind"], "chat");
    let key = inbox[0]["actionId"].as_str().unwrap();
    assert_eq!(e.f.binding.local().known[key].business, "m2");
    e.set(json!({"chat":false}));
    assert!(e.f.system_actions().is_empty());
    assert!(e.net.reads.lock().unwrap().iter().any(|r| matches!(
        r,
        ReadRoute::ChatMessages {
            before_seq: None,
            ..
        }
    )));
}

#[tokio::test]
async fn changing_the_domain_drops_blocked_get_before_any_followup_or_ingest() {
    let e = Env::new(true);
    e.set(json!({"chat":false}));
    e.net.stall.store(true, Ordering::Release);
    let b = e.f.binding.clone();
    let task =
        tokio::spawn(
            async move { worker::cycle(&b, &mut Default::default(), Instant::now()).await },
        );
    tokio::time::timeout(Duration::from_secs(3), e.net.started.notified())
        .await
        .unwrap();
    e.set(json!({"status":false}));
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(e.net.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(e.net.reads.lock().unwrap().len(), 1);
    assert!(e.inbox().is_empty());
}

#[tokio::test]
async fn watch_stop_drops_network_and_an_unauthorized_status_freezes_entire_binding_once() {
    let e = Env::new(true);
    e.net.stall.store(true, Ordering::Release);
    let b = &e.f.binding;
    let f = Feed::start_inner(
        b.policy.clone(),
        b.server.clone(),
        b.epoch,
        b.subject.clone(),
        e.net.clone(),
        e.stop.subscribe(),
    );
    tokio::time::timeout(Duration::from_secs(3), e.net.started.notified())
        .await
        .unwrap();
    e.stop.send_replace(true);
    tokio::time::timeout(Duration::from_secs(3), async {
        while e.net.dropped.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(f.system_notifications().is_empty());
    assert_eq!(e.net.reads.lock().unwrap().len(), 1);
    let a = Env::new(true);
    *a.net.error.lock().unwrap() = Some(NetError::Unauthorized(AuthFailure::Unknown));
    let b = &a.f.binding;
    let f = Feed::start_inner(
        b.policy.clone(),
        b.server.clone(),
        b.epoch,
        b.subject.clone(),
        a.net.clone(),
        a.stop.subscribe(),
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        while !f.binding.local().access_lost {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let signaled = Arc::new(tokio::sync::Notify::new());
    let ct = count.clone();
    let cb = signaled.clone();
    f.set_access_lost(Arc::new(move || {
        ct.fetch_add(1, Ordering::SeqCst);
        cb.notify_one();
    }));
    tokio::time::timeout(Duration::from_secs(3), signaled.notified())
        .await
        .unwrap();
    f.binding.freeze();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(a.inbox().is_empty());
    assert_eq!(a.net.reads.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn review_requires_a_real_hint_and_count_alone_cannot_push() {
    let e = Env::new(true);
    let mut s = Default::default();
    e.tick(&mut s, 0).await;
    e.f.hint("fake_review_changed");
    e.tick(&mut s, 2).await;
    assert!(!e
        .net
        .reads
        .lock()
        .unwrap()
        .contains(&ReadRoute::KnowledgeReviewCount));
    e.f.hint("knowledge:review_inbox_changed");
    e.tick(&mut s, 3).await;
    let st = e.f.status();
    assert_eq!(st["domains"]["review"], "truncated");
    assert_eq!(st["summaries"]["ownReviewQueue"]["reviewCount"], 4);
    assert!(e.inbox().is_empty());
    assert!(e.f.system_notifications().is_empty());
    *e.net.error.lock().unwrap() = Some(NetError::Forbidden);
    e.f.hint("human_attention_changed");
    e.tick(&mut s, 16).await;
    assert_eq!(e.f.status()["domains"]["status"], "denied");
    assert!(e.f.status()["summaries"]["inboxCounts"]
        .get("pendingCount")
        .is_none());
}

#[test]
fn malformed_or_cross_room_rows_are_never_read_watermarks() {
    let v =
        json!({"messages":[message("foreign","m",1,"other")],"nextBeforeSeq":null,"hasMore":false});
    assert!(projection::chat_page(&v, "room", None, "alice").is_err());
    let v = json!({"messages":[message("room","m",5,"other")],"nextBeforeSeq":2,"hasMore":true});
    assert!(projection::chat_page(&v, "room", None, "alice").is_err());
    assert!(
        projection::unread(&json!({"dmTotal":2,"dmTotalCapped":false,"byRoom":{"room":-1}}))
            .is_err()
    );
    let mut reflected = attention("x", "tool", "req", true);
    reflected["kind"] = json!("reflection");
    let att = projection::attention(&page(vec![reflected])).unwrap();
    assert!(att
        .targeted(&projection::activities(&page(vec![addressed("x", "tool")])).unwrap())
        .is_empty());
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn verified_server_serves_exact_mount_readonly_http_into_local_inbox() {
    use connector_net::{fixtures::SyntheticReply, Endpoint, Network, SessionToken};
    fn get(rel: &str, v: Value) -> SyntheticReply {
        SyntheticReply::json("GET", &format!("/team/api/{rel}"), 200, &v.to_string()).unwrap()
    }
    let net = Network::scripted_fixture(vec![
        get("health", json!({"status":"ok","version":"1.0"})),
        get(
            "auth/status",
            json!({"hasUsers":true,"registrationOpen":false}),
        ),
        get("auth/me", json!({"id":"alice"})),
        get(
            "narrators/human-attention?limit=40",
            page(vec![attention("N1", "T1", "R1", true)]),
        ),
        get(
            "notifications?status=unread&limit=40",
            page(vec![addressed("N1", "T1")]),
        ),
        get(
            "notifications/unread-count",
            json!({"unreadActivities":1,"activitiesLowerBound":false}),
        ),
    ])
    .unwrap();
    let server = net
        .select(
            Endpoint::parse("https://connector-fixture.invalid/team/").unwrap(),
            Some("alice"),
        )
        .unwrap();
    server.probe().await.unwrap();
    let current = server
        .restore(SessionToken::new("nfs_synthetic".into()).unwrap())
        .await
        .unwrap();
    let env = Env::new(true);
    env.set(json!({"chat":false}));
    let feed = Feed::start(
        env.f.binding.policy.clone(),
        "server".into(),
        1,
        current.subject().into(),
        server,
        env.stop.subscribe(),
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        while env.inbox().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        feed.status()["summaries"]["inboxCounts"]["activityUnread"],
        1
    );
    assert_eq!(env.inbox()[0]["kind"], "waiting");
    assert!(feed.system_actions().is_empty());
}

fn foreground(e: &Env) {
    let mut p = e.policy();
    p.dispatch_native(&json!({"op":"device.update","foreground":true}))
        .unwrap();
    p.dispatch_native(&json!({"op":"device.scope","serverId":"server","userId":"alice","authEpoch":1,"visiblePanes":0,"selected":true,"verified":true})).unwrap();
}

#[tokio::test]
async fn cold_click_needs_foreground_fresh_recipient_and_a_real_match() {
    let e = Env::new(true);
    let mut s = Default::default();
    e.add("N-click", "tool-click", "req-click");
    e.tick(&mut s, 0).await;
    let aid = e.inbox()[0]["actionId"].as_str().unwrap().to_owned();
    let n = e.net.reads.lock().unwrap().len();
    assert_eq!(
        e.f.activate(&aid).await,
        json!({"status":"unavailable","fallback":"inbox"})
    );
    assert_eq!(e.net.reads.lock().unwrap().len(), n);
    foreground(&e);
    e.set(json!({"background":false}));
    e.f.binding.local().known.clear();
    // User read the activity in the Web UI. The authoritative, independently pending
    // decision can still be viewed after restart, and no private preview is returned.
    e.net.activity.lock().unwrap()["items"][0]["readAt"] = json!(5);
    assert_eq!(
        e.f.activate(&aid).await,
        json!({"status":"open","targetKind":"narrator","targetId":"N-click"})
    );
    assert_eq!(e.inbox()[0]["read"], true);
    assert_eq!(e.inbox()[0]["resolved"], false);
    assert_eq!(e.net.reads.lock().unwrap().len() - n, 2);
    e.f.binding.local().last_activation = None;
    *e.net.atts.lock().unwrap() = page(vec![]);
    assert_eq!(
        e.f.activate(&aid).await,
        json!({"status":"unavailable","fallback":"inbox"})
    );
    e.f.binding.local().last_activation = None;
    e.add("N-click", "tool-click", "req-click");
    e.f.deny_target("N-click");
    let n = e.net.reads.lock().unwrap().len();
    assert_eq!(
        e.f.activate(&aid).await,
        json!({"status":"unavailable","fallback":"inbox"})
    );
    assert_eq!(e.net.reads.lock().unwrap().len(), n);
}

#[tokio::test]
async fn cold_chat_click_matches_one_room_and_original_message_without_touching_read_watermark() {
    let e = Env::new(true);
    let mut s = Default::default();
    *e.net.activity.lock().unwrap() = page(vec![activity_room("R-click", "msg-click")]);
    *e.net.unread.lock().unwrap() =
        json!({"dmTotal":1,"dmTotalCapped":false,"byRoom":{"R-click":1}});
    *e.net.room.lock().unwrap() = json!({"messages":[message("R-click","msg-click",41,"other")],"hasMore":false,"nextBeforeSeq":null});
    e.tick(&mut s, 0).await;
    e.tick(&mut s, 2).await;
    let aid = e.inbox()[0]["actionId"].as_str().unwrap().to_owned();
    foreground(&e);
    e.f.binding.local().known.clear();
    let n = e.net.reads.lock().unwrap().len();
    assert_eq!(
        e.f.activate(&aid).await,
        json!({"status":"open","targetKind":"room","targetId":"R-click"})
    );
    assert_eq!(e.net.reads.lock().unwrap().len() - n, 2);
    e.f.binding.local().last_activation = None;
    e.net.room.lock().unwrap()["messages"][0]["seq"] = json!(42);
    assert_eq!(
        e.f.activate(&aid).await,
        json!({"status":"unavailable","fallback":"inbox"})
    );
}

#[path = "decision_tests.rs"]
mod decisions;
