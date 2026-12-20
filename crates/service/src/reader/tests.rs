use super::*;
use connector_net::{fixtures::SyntheticReply, Endpoint, Network, SessionToken};
use std::sync::atomic::{AtomicUsize, Ordering};

const TAIL: &str = "/api/narrators/n1/pretext-document?limit=40";
const EARLIER: &str = "/api/narrators/n1/pretext-document?beforeSeq=4&limit=40";
fn reply(path: &str, code: u16, body: Value) -> SyntheticReply {
    SyntheticReply::json("GET", path, code, &body.to_string()).unwrap()
}
pub(super) fn doc(n: &str, id: &str, seq: i64, older: bool) -> Value {
    json!({"narratorId":n,"messages":[{"narratorId":n,"id":id,"seq":seq,"role":"user","contentJson":[{"type":"text","text":"synthetic reader row"}],"parentToolUseId":null}],
        "minSeq":seq,"maxSeq":seq,"hasNext":older,"hasPrev":!older,"messageVersion":7})
}
fn identity() -> Identity {
    Identity::new("local-fixture", "subject-one", 7).unwrap()
}
pub(super) async fn fixture(script: Vec<SyntheticReply>) -> (Network, Server, Arc<Reader>) {
    let mut pre = vec![
        reply(
            "/api/health",
            200,
            json!({"status":"ok","version":"fixture"}),
        ),
        reply(
            "/api/auth/status",
            200,
            json!({"hasUsers":true,"registrationOpen":false}),
        ),
        reply("/api/auth/me", 200, json!({"id":"subject-one"})),
    ];
    pre.extend(script);
    let net = Network::scripted_fixture(pre).unwrap();
    let server = net
        .select(
            Endpoint::parse("https://connector-fixture.invalid/").unwrap(),
            None,
        )
        .unwrap();
    server.probe().await.unwrap();
    server
        .restore(SessionToken::new("nfs_fixture_only".into()).unwrap())
        .await
        .unwrap();
    let reader = Arc::new(Reader::new(identity()));
    reader.bind_transport(&server).unwrap();
    (net, server, reader)
}
#[tokio::test]
async fn genuine_transport_tail_then_exclusive_history_no_store_or_offline_replay() {
    let (_owner, net, r) = fixture(vec![
        reply(TAIL, 200, doc("n1", "tail-row", 4, false))
            .header("Cache-Control", "private, no-store")
            .unwrap(),
        reply(EARLIER, 200, doc("n1", "prior-row", 2, true)),
    ])
    .await;
    assert!(r.read(&net, "n1", Some(99)).await.is_err());
    let (a, b) = tokio::join!(r.read(&net, "n1", None), r.read(&net, "n1", None));
    for v in [a.unwrap(), b.unwrap()] {
        assert_eq!(v["status"], "syncing");
        assert_eq!(v["beforeSeq"], 4);
        assert!(v["confirmedAt"].is_i64());
        assert_eq!(v["rows"][0]["blocks"][0]["text"], "synthetic reader row");
        assert_eq!(v["tracking"], "untracked");
    }
    let prev = r.read(&net, "n1", Some(4)).await.unwrap();
    assert_eq!(prev["rows"][0]["id"], "prior-row");
    assert!(prev["beforeSeq"].is_null());
    assert_eq!(r.snapshot("n1", None).unwrap()["status"], "locked");
    r.pause();
    let page = r.read(&net, "n1", Some(4)).await.unwrap();
    assert_eq!(page["status"], "locked");
    assert_eq!(page["rows"], json!([]));
}
#[tokio::test]
async fn denial_hides_only_the_object_and_unauthorized_freezes_the_binding() {
    let (_owner, net, r) = fixture(vec![
        reply(TAIL, 200, doc("n1", "one", 4, false)),
        reply(EARLIER, 403, json!({})),
        reply(
            "/api/narrators/n2/pretext-document?limit=40",
            401,
            json!({}),
        ),
    ])
    .await;
    let mask = Arc::new(AtomicUsize::new(0));
    let m = mask.clone();
    r.set_access_lost(Arc::new(move |id| {
        if id == Some("n1") {
            m.fetch_or(1, Ordering::SeqCst);
        } else if id.is_none() {
            m.fetch_or(2, Ordering::SeqCst);
        }
    }));
    assert_eq!(
        r.read(&net, "n1", None).await.unwrap()["rows"][0]["id"],
        "one"
    );
    assert_eq!(
        r.read(&net, "n1", Some(4)).await.unwrap()["status"],
        "lostAccess"
    );
    assert_eq!(r.snapshot("n1", None).unwrap()["rows"], json!([]));
    assert_eq!(mask.load(Ordering::SeqCst), 1);
    assert_eq!(r.read(&net, "n2", None).await.unwrap()["status"], "locked");
    assert_eq!(mask.load(Ordering::SeqCst), 3);
}
#[tokio::test]
async fn exact_postgres_denial_stops_the_domain_but_rate_limit_is_not_a_denial() {
    let (_owner, net, r) = fixture(vec![reply(
        TAIL,
        503,
        json!({"code":"POSTGRES_UNSUPPORTED"}),
    )])
    .await;
    assert_eq!(
        r.read(&net, "n1", None).await.unwrap()["status"],
        "unavailable"
    );
    assert_eq!(
        r.read(&net, "another", None).await.unwrap()["status"],
        "unavailable"
    );
    let (_owner, net, r) = fixture(vec![reply(TAIL, 429, json!({}))
        .header("Retry-After", "100")
        .unwrap()])
    .await;
    assert!(r
        .read(&net, "n1", None)
        .await
        .unwrap_err()
        .contains("RateLimited"));
    assert!(r
        .read(&net, "n1", None)
        .await
        .unwrap_err()
        .contains("RateLimited"));
    assert!(r.inner().phase == Phase::Active);
}
#[tokio::test]
async fn wrong_handle_even_with_matching_subject_and_released_ticket_are_stale() {
    let (_a, one, r) = fixture(vec![]).await;
    let (_b, two, other) = fixture(vec![]).await;
    assert!(r.bind_transport(&two).is_err());
    assert!(r.read(&two, "n1", None).await.is_err());
    assert!(other.read(&one, "n1", None).await.is_err());
    let id = ("n1".into(), PageKey::Tail);
    let (pane, f, t) = {
        let mut s = r.inner();
        let p = s.open("n1").unwrap();
        let (f, _) = Reader::flight(&mut s, id.clone(), p.clone()).unwrap();
        let t = s.session.begin_read(&p, PageKey::Tail, now()).unwrap();
        (p, f, t)
    };
    r.release("n1", None);
    let mut s = r.inner();
    let next = s.open("n1").unwrap();
    assert_ne!(next.epoch(), pane.epoch());
    assert!(!s.flight_current(&id, &f));
    assert!(*f.signal.borrow() == FlightState::Stale);
    assert!(s
        .session
        .finish_read(
            &t,
            HttpWindow::ok(
                &serde_json::to_vec(&doc("n1", "late", 4, false)).unwrap(),
                None
            ),
            now()
        )
        .is_err());
    assert_eq!(
        s.project(&next, PageKey::Tail, true).unwrap()["status"],
        "firstSync"
    );
}
#[test]
fn bounded_local_rate_window_and_bad_identifiers() {
    let r = Reader::new(identity());
    let mut s = r.inner();
    let t = Instant::now();
    for _ in 0..MAX_READS_PER_WINDOW {
        s.issue(t).unwrap();
    }
    assert!(s.issue(t).is_err());
    assert!(s.issue(t + RATE_WINDOW).is_ok());
    drop(s);
    assert!(r.snapshot("../switch", None).is_err());
    assert!(r.snapshot("n1", Some(i64::MAX)).is_err());
    assert!(r.set_budget(3, 2).is_err());
}

#[tokio::test]
async fn policy_changes_and_cache_clear_drop_tickets_not_login_or_denial() {
    let (_owner, net, r) = fixture(vec![
        reply(TAIL, 200, doc("n1", "one", 4, false)),
        reply(TAIL, 200, doc("n1", "two", 4, false)),
    ])
    .await;
    let first = r.read(&net, "n1", None).await.unwrap();
    assert_eq!(first["rows"][0]["id"], "one");
    let id = ("n1".to_owned(), PageKey::Tail);
    let f = {
        let mut s = r.inner();
        let p = s.open("n1").unwrap();
        Reader::flight(&mut s, id, p).unwrap().0
    };
    r.configure_work(
        Follow {
            active: true,
            ..Follow::default()
        },
        false,
    );
    assert!(*f.signal.borrow() == FlightState::Waiting);
    r.configure_work(Follow::default(), false);
    r.apply_cache_limits(Limits {
        lease_secs: 60,
        ..Limits::default()
    })
    .unwrap();
    r.clear_cache().unwrap();
    assert!(r.inner().check_net(&net).is_ok());
    assert_eq!(r.snapshot("n1", None).unwrap()["status"], "firstSync");
    let v = r.read(&net, "n1", None).await.unwrap();
    assert_eq!(v["rows"][0]["id"], "two");
    assert_eq!(
        v["expiresAt"].as_i64().unwrap() - v["confirmedAt"].as_i64().unwrap(),
        900
    );
    r.deny("n1");
    assert_eq!(
        r.read(&net, "n1", None).await.unwrap()["status"],
        "lostAccess"
    );
    r.pause();
    r.clear_cache().unwrap();
    assert_eq!(r.read(&net, "n1", None).await.unwrap()["status"], "locked");
    r.disable_cache();
    r.clear_cache().unwrap();
    assert!(r.bind_transport(&net).is_err());
}

#[test]
fn recent_deadline_and_reasons_are_independent_of_cache_and_socket() {
    let r = Reader::new(identity());
    let t = Instant::now();
    let wall = 10_000;
    let page = json!({"status":"syncing","confirmedAt":wall});
    let mut s = r.inner();
    s.views.insert(
        7,
        Viewport {
            narrator: "story".to_owned(),
            manual: true,
        },
    );
    s.follow.active = true;
    s.active.ids.insert(
        "story".into(),
        discovery::Evidence {
            at: t,
            revision: None,
            owned: false,
        },
    );
    s.note_view("story", 7, &page, wall, t);
    s.note_view("story", 7, &page, wall + 30, t + Duration::from_secs(30));
    assert_eq!(s.recent["story"].at, wall);
    assert_eq!(s.priorities(wall, t)["story"], Priority::Visible);
    s.views.remove(&7);
    assert_eq!(s.priorities(wall, t)["story"], Priority::RunningOrWaiting);
    s.clear_discovery();
    assert_eq!(
        s.priorities(wall + 899, t + Duration::from_secs(899))["story"],
        Priority::Recent
    );
    assert!(!s
        .priorities(wall + 900, t + Duration::from_secs(900))
        .contains_key("story"));
    assert!(s.recent.contains_key("story"));
    assert!(!s.priorities(wall - 1, t).contains_key("story"));
}

#[test]
fn viewing_is_exact_and_stops_before_background_tracking() {
    let reader = Reader::new(identity());
    assert!(!reader.is_viewing("n1"));
    let first = reader.open_view("n1", true, false).unwrap();
    assert!(reader.is_viewing("n1"));
    assert!(!reader.is_viewing("n2"));
    reader.release("n1", first["paneHandle"].as_u64());
    assert!(!reader.is_viewing("n1"));
    reader.open_view("n2", false, false).unwrap();
    assert!(reader.is_viewing("n2"));
    reader.hide_views();
    assert!(!reader.is_viewing("n2"));
    let _busy = reader.inner();
    assert!(!reader.is_viewing("n2"));
}
