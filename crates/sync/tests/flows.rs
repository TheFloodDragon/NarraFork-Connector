use connector_sync::{scheduler::*, store::*, *};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct TestVault(Mutex<HashMap<KeyId, [u8; 32]>>);
impl KeyProvider for TestVault {
    fn load(&self, id: &KeyId) -> Result<Option<CacheKey>, KeyError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(id)
            .copied()
            .map(CacheKey::from_bytes))
    }
    fn create(&self, id: &KeyId, key: &CacheKey) -> Result<(), KeyError> {
        use std::collections::hash_map::Entry;
        match self.0.lock().unwrap().entry(*id) {
            Entry::Occupied(_) => Err(KeyError::AlreadyExists),
            Entry::Vacant(e) => {
                e.insert(*key.as_bytes());
                Ok(())
            }
        }
    }
    fn remove(&self, id: &KeyId) -> Result<(), KeyError> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}
fn identity() -> Identity {
    Identity::new("nf-1", "user-1", 1).unwrap()
}
fn stored(path: &Path, keys: Arc<TestVault>, now: i64) -> Session {
    Session::with_store(
        identity(),
        Store::open(path, keys, Limits::default()).unwrap(),
        now,
    )
    .unwrap()
}
fn tree(n: &str, seq: i64, msg: &str) -> Value {
    json!({"messages":[{"id":"m1","narratorId":n,"role":"assistant","seq":seq,"contentJson":[{"type":"text","text":msg}],"children":[]}],"minSeq":seq,"maxSeq":seq,"hasPrev":true,"hasNext":false,"messageVersion":10})
}
fn obj(s: &mut Session, n: &str, t: i64) -> Pane {
    s.open(n, AccessClass::OwnedOrdinary, t).unwrap()
}
fn read(
    s: &mut Session,
    p: &Pane,
    key: PageKey,
    body: &Value,
    cache: Option<&str>,
    now: i64,
) -> Result<(), SyncError> {
    let ticket = s.begin_read(p, key, now)?;
    s.finish_read(
        &ticket,
        HttpWindow::ok(&serde_json::to_vec(body).unwrap(), cache),
        now,
    )
}
fn text(view: ReaderView) -> Vec<String> {
    view.rows
        .iter()
        .flat_map(|r| {
            r.blocks.iter().filter_map(|b| {
                if let ReaderBlock::Text { text } = b {
                    Some(text.clone())
                } else {
                    None
                }
            })
        })
        .collect()
}
fn fixture(name: &str) -> Value {
    serde_json::from_str(match name {
        "a" => include_str!("../../../fixtures/protocol/a-tree.json"),
        _ => include_str!("../../../fixtures/protocol/b-block.json"),
    })
    .unwrap()
}
fn json_frame(s: &mut Session, ws: &SocketScope, v: &Value, now: i64) -> Result<(), SyncError> {
    s.ingest(ws, &serde_json::to_vec(v).unwrap(), now)
}

#[test]
fn both_fixed_read_and_catch_shapes_are_correlated_without_extending_lease() {
    for family in ["a", "b"] {
        let f = fixture(family);
        let mut s = Session::memory(identity());
        let p = obj(&mut s, "n1", 100);
        read(
            &mut s,
            &p,
            PageKey::Tail,
            &f["events"][0]["body"],
            None,
            100,
        )
        .unwrap();
        let ws = s.open_socket().unwrap();
        assert!(matches!(s.open_socket(), Err(SyncError::Busy)));
        let mut sub = s.subscribe(&ws, &p, InterestKind::Messages, 101).unwrap();
        assert_eq!(sub.parent_last_message_id(), Some("m1"));
        s.associate_request_id(&ws, &mut sub, "r1").unwrap();
        json_frame(&mut s, &ws, &f["events"][2]["frame"], 102).unwrap();
        let v = s.view(&p, PageKey::Tail, 102, true).unwrap();
        assert_eq!(v.rows.len(), 2);
        assert_eq!(v.confirmed_at, Some(100));
        assert_eq!(v.expires_at, Some(1000));
        assert!(v.gap);
        let ack =
            json!({"type":"sync_ok","narratorId":"n1","subscriptionRequestId":"r1","version":10});
        json_frame(&mut s, &ws, &ack, 103).unwrap();
        assert!(s.view(&p, PageKey::Tail, 103, true).unwrap().gap);
        assert_eq!(
            json_frame(&mut s, &ws, &f["events"][2]["frame"], 104),
            Err(SyncError::NeedsRefresh)
        );
        assert_eq!(s.next_refresh().unwrap().1, PageKey::Tail);
        assert!(s.next_refresh().is_none());
        assert!(s
            .view(&p, PageKey::Tail, 1000, true)
            .unwrap()
            .rows
            .is_empty());
    }
}

#[test]
fn block_edits_replace_all_blocks_and_unknown_deletions_request_only_current_window() {
    let f = fixture("b");
    let base = &f["events"][0]["body"];
    let mut s = Session::memory(identity());
    let p = obj(&mut s, "n1", 1);
    let mut grown = base.clone();
    let mut extra = grown["blocks"][0].clone();
    extra["id"] = json!("bExtra");
    extra["ordinal"] = json!(1);
    extra["elements"][0]["text"] = json!("removed-block");
    grown["messages"][0]["blockIds"]
        .as_array_mut()
        .unwrap()
        .push(json!("bExtra"));
    grown["blocks"].as_array_mut().unwrap().push(extra);
    read(&mut s, &p, PageKey::Tail, &grown, None, 1).unwrap();
    let sock = s.open_socket().unwrap();
    let sub = s.subscribe(&sock, &p, InterestKind::Messages, 2).unwrap();
    json_frame(&mut s,&sock,&json!({"type":"sync_ok","narratorId":"n1","version":10,"subscriptionRequestId":sub.request_id}),2).unwrap();
    let mut updated = base["blocks"].clone();
    updated[0]["elements"][0]["text"] = json!("edited-body");
    updated[0]["revision"] = json!(1);
    let event = json!({"type":"message_upserted","narratorId":"n1","protocol":2,"cause":"message_updated","messages":base["messages"],"blocks":updated});
    assert_eq!(
        json_frame(&mut s, &sock, &event, 3),
        Err(SyncError::NeedsRefresh)
    );
    assert_eq!(
        text(s.view(&p, PageKey::Tail, 3, true).unwrap()),
        ["edited-body"]
    );
    assert_eq!(
        json_frame(
            &mut s,
            &sock,
            &json!({"type":"unknown_block_deleted","narratorId":"n1"}),
            4
        ),
        Err(SyncError::NeedsRefresh)
    );
    assert_eq!(s.next_refresh().unwrap().1, PageKey::Tail);
    assert!(s.next_refresh().is_none());
}

#[test]
fn streaming_is_memory_only_snapshots_replace_and_invalid_offsets_never_append() {
    let f = fixture("b");
    let mut s = Session::memory(identity());
    let p = obj(&mut s, "n1", 1);
    read(&mut s, &p, PageKey::Tail, &f["events"][0]["body"], None, 1).unwrap();
    let ws = s.open_socket().unwrap();
    let sub = s.subscribe(&ws, &p, InterestKind::Messages, 2).unwrap();
    json_frame(&mut s,&ws,&json!({"type":"sync_ok","narratorId":"n1","version":10,"subscriptionRequestId":sub.request_id}),2).unwrap();
    let opened = json!({"type":"block_opened","narratorId":"n1","blockId":"b-open","elementId":"e1","kind":"output","messageId":null});
    json_frame(&mut s, &ws, &opened, 3).unwrap();
    let d = json!({"type":"block_delta","narratorId":"n1","blockId":"b-open","elementId":"e1","kind":"output","text":"delta","textOffset":0,"revision":1});
    json_frame(&mut s, &ws, &d, 3).unwrap();
    assert_eq!(s.stream_view(&p, 3).unwrap().len(), 1);
    assert!(!text(s.view(&p, PageKey::Tail, 3, true).unwrap()).contains(&"delta".into()));
    assert_eq!(json_frame(&mut s, &ws, &d, 3), Err(SyncError::NeedsRefresh));
    assert!(s.stream_view(&p, 3).unwrap().is_empty());
    let snap = json!({"type":"streaming_snapshot","narratorId":"n1","protocol":2,"streamingBlocks":[{"type":"text","blockId":"b-open","text":"replacement"}],"toolChunks":[]});
    json_frame(&mut s, &ws, &snap, 4).unwrap();
    assert!(
        matches!(&s.stream_view(&p,4).unwrap()[0].block,ReaderBlock::Text{text}if text=="replacement")
    );
    json_frame(
        &mut s,
        &ws,
        &json!({"type":"streaming_reset","narratorId":"n1"}),
        4,
    )
    .unwrap();
    assert!(s.stream_view(&p, 4).unwrap().is_empty());
}

#[test]
fn strict_history_empty_anchor_and_matching_document_only() {
    let mut s = Session::memory(identity());
    let p = obj(&mut s, "n1", 10);
    let d1 = s.new_document(&p).unwrap();
    let t = s.begin_read(&p, PageKey::Tail, 10).unwrap();
    let d2 = s.new_document(&p).unwrap();
    assert_eq!(s.document_ready(&p, d1), Err(SyncError::Stale));
    s.document_ready(&p, d2).unwrap();
    let b = tree("n1", 6, "old");
    s.finish_read(
        &t,
        HttpWindow::ok(&serde_json::to_vec(&b).unwrap(), None),
        11,
    )
    .unwrap();
    assert_ne!(
        s.view(&p, PageKey::Tail, 11, true).unwrap().status,
        ReaderStatus::Online
    );
    read(&mut s, &p, PageKey::Tail, &b, None, 12).unwrap();
    assert_eq!(
        s.view(&p, PageKey::Tail, 12, true).unwrap().status,
        ReaderStatus::Online
    );
    assert!(matches!(
        s.begin_read(&p, PageKey::Before(99), 12),
        Err(SyncError::NoEarlierPage)
    ));
    let k = PageKey::Before(6);
    s.set_anchor(&p, k, Some(("n1", "m-before")), true, false)
        .unwrap();
    let mut old = tree("n1", 5, "older");
    old["hasNext"] = json!(true);
    old["messages"][0]["id"] = json!("m-before");
    read(&mut s, &p, k, &old, None, 13).unwrap();
    let v = s.view(&p, k, 13, true).unwrap();
    assert_eq!(v.before_seq, Some(5));
    assert!(!v.anchor_lost);
    assert_ne!(v.status, ReaderStatus::Online);
    let t = s.begin_read(&p, k, 14).unwrap();
    assert_eq!(
        s.finish_read(&t, HttpWindow::status(409), 14),
        Err(SyncError::NeedsRefresh)
    );
    let (_, only) = s.next_refresh().unwrap();
    assert_eq!(only, k);
    assert!(s.next_refresh().is_none());
    let empty = json!({"messages":[],"hasNext":true,"hasPrev":true,"minSeq":null,"maxSeq":null,"messageVersion":11});
    read(&mut s, &p, k, &empty, None, 15).unwrap();
    let v = s.view(&p, k, 15, true).unwrap();
    assert!(v.anchor_lost);
    assert!(v.before_seq.is_none());
}

#[test]
fn disk_restart_lease_cutoff_no_store_retroactively_purges_and_user_isolated() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("cache.sqlite");
    let keys = Arc::new(TestVault::default());
    {
        let mut s = stored(&db, keys.clone(), 10);
        let p = obj(&mut s, "n1", 10);
        read(
            &mut s,
            &p,
            PageKey::Tail,
            &tree("n1", 5, "private-canary"),
            None,
            10,
        )
        .unwrap();
        s.disconnect();
        assert_eq!(
            text(s.view(&p, PageKey::Tail, 909, false).unwrap()),
            ["private-canary"]
        );
        assert!(s
            .view(&p, PageKey::Tail, 910, false)
            .unwrap()
            .rows
            .is_empty());
    }
    {
        let mut s = stored(&db, keys.clone(), 911);
        let p = obj(&mut s, "n1", 911);
        read(
            &mut s,
            &p,
            PageKey::Tail,
            &tree("n1", 5, "second"),
            None,
            911,
        )
        .unwrap();
    }
    {
        let mut s = stored(&db, keys.clone(), 912);
        let p = obj(&mut s, "n1", 912);
        assert_eq!(
            text(s.view(&p, PageKey::Tail, 912, false).unwrap()),
            ["second"]
        );
        read(
            &mut s,
            &p,
            PageKey::Tail,
            &tree("n1", 5, "volatile-only"),
            Some("private, No-Store"),
            913,
        )
        .unwrap();
        assert_eq!(
            text(s.view(&p, PageKey::Tail, 913, true).unwrap()),
            ["volatile-only"]
        );
        assert!(s
            .view(&p, PageKey::Tail, 913, false)
            .unwrap()
            .rows
            .is_empty());
    }
    {
        let mut s = stored(&db, keys.clone(), 915);
        let p = obj(&mut s, "n1", 915);
        assert!(s
            .view(&p, PageKey::Tail, 915, false)
            .unwrap()
            .rows
            .is_empty());
        let wrong = Identity::new("nf-1", "someone-else", 2).unwrap();
        assert!(Session::with_store(
            wrong,
            Store::open(&db, keys.clone(), Limits::default()).unwrap(),
            915
        )
        .is_err());
    }
}

#[test]
fn unknown_shared_revoke_parent_child_and_late_actor_callbacks() {
    let mut s = Session::memory(identity());
    let p = obj(&mut s, "n1", 100);
    s.allow_child(&p, "tool1", "n2", 100).unwrap();
    let mut body = tree("n1", 6, "root");
    body["messages"][0]["children"] = json!([{"id":"m1","narratorId":"n2","parentToolUseId":"tool1","role":"assistant","seq":2,"contentJson":[{"type":"text","text":"child"}]}]);
    read(&mut s, &p, PageKey::Tail, &body, None, 100).unwrap();
    assert_eq!(
        text(s.view(&p, PageKey::Tail, 100, true).unwrap()),
        ["root", "child"]
    );
    let old = s.begin_read(&p, PageKey::Tail, 101).unwrap();
    let ws = s.open_socket().unwrap();
    assert_eq!(
        json_frame(
            &mut s,
            &ws,
            &json!({"type":"narrator_access_changed","narratorId":"n2"}),
            101
        ),
        Err(SyncError::Denied)
    );
    let v = s.view(&p, PageKey::Tail, 101, true).unwrap();
    assert_eq!(v.status, ReaderStatus::LostAccess);
    assert!(v.rows.is_empty());
    assert_eq!(
        s.finish_read(
            &old,
            HttpWindow::ok(&serde_json::to_vec(&body).unwrap(), None),
            101
        ),
        Err(SyncError::Stale)
    );
    let q = s.open("normal", AccessClass::OnlineOnly, 102).unwrap();
    read(
        &mut s,
        &q,
        PageKey::Tail,
        &tree("normal", 2, "shared"),
        None,
        102,
    )
    .unwrap();
    assert!(s
        .view(&q, PageKey::Tail, 102, false)
        .unwrap()
        .rows
        .is_empty());
    let t = s.begin_read(&q, PageKey::Tail, 103).unwrap();
    assert_eq!(
        s.finish_read(&t, HttpWindow::status(401), 103),
        Err(SyncError::Locked)
    );
    assert_eq!(
        s.view(&q, PageKey::Tail, 103, true).unwrap().status,
        ReaderStatus::Locked
    );
}

#[test]
fn bounded_and_cancellable_work_does_not_cross_panes_or_capabilities() {
    let mut s = Session::memory(identity());
    let a = obj(&mut s, "a", 1);
    let a2 = obj(&mut s, "a", 1);
    let b = obj(&mut s, "b", 1);
    let c = obj(&mut s, "c", 1);
    let ta = s.begin_read(&a, PageKey::Tail, 1).unwrap();
    assert!(matches!(
        s.begin_read(&a2, PageKey::Tail, 1),
        Err(SyncError::Busy)
    ));
    let tb = s.begin_read(&b, PageKey::Tail, 1).unwrap();
    assert!(matches!(
        s.begin_read(&c, PageKey::Tail, 1),
        Err(SyncError::Busy)
    ));
    s.close(&a);
    assert_eq!(
        s.finish_read(&ta, HttpWindow::status(401), 2),
        Err(SyncError::Stale)
    );
    s.cancel_read(&tb);
    let tc = s.begin_read(&c, PageKey::Tail, 2).unwrap();
    assert_eq!(
        s.finish_read(
            &tc,
            HttpWindow {
                retry_after_secs: Some(40),
                ..HttpWindow::status(429)
            },
            2
        ),
        Err(SyncError::RateLimited)
    );
    assert!(matches!(
        s.begin_read(&b, PageKey::Tail, 41),
        Err(SyncError::RateLimited)
    ));
    let tb = s.begin_read(&b, PageKey::Tail, 42).unwrap();
    let unsupported = json!({"code":"POSTGRES_UNSUPPORTED"});
    assert_eq!(
        s.finish_read(
            &tb,
            HttpWindow {
                body: &serde_json::to_vec(&unsupported).unwrap(),
                ..HttpWindow::status(503)
            },
            42
        ),
        Err(SyncError::Unsupported)
    );
    assert!(matches!(
        s.begin_read(&c, PageKey::Tail, 42),
        Err(SyncError::Unsupported)
    ));
}

#[test]
fn backpressure_cancel_socket_and_proactively_hide_denial_even_at_capacity() {
    let mut s = Session::memory(identity());
    let p = obj(&mut s, "n1", 1);
    read(&mut s, &p, PageKey::Tail, &tree("n1", 5, "body"), None, 1).unwrap();
    let ws = s.open_socket().unwrap();
    for _ in 0..256 {
        s.enqueue(&ws, br#"{"type":"ping"}"#, 1).unwrap();
    }
    assert_eq!(
        s.enqueue(&ws, br#"{"type":"subscribe_denied","narratorId":"n1"}"#, 1),
        Err(SyncError::Denied)
    );
    assert_eq!(
        s.view(&p, PageKey::Tail, 1, true).unwrap().status,
        ReaderStatus::LostAccess
    );
    assert_eq!(
        s.enqueue(&ws, br#"{"type":"ping"}"#, 1),
        Err(SyncError::BackPressure)
    );
    assert_eq!(s.drain_one(&ws, 1), Err(SyncError::Stale));
    let fresh = s.open_socket().unwrap();
    assert!(s.drain_one(&fresh, 1).is_ok_and(|did| !did));
}

#[test]
fn tightened_limit_cancels_pending_and_never_replays_volatile_data() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = stored(
        &tmp.path().join("cache.sqlite"),
        Arc::new(TestVault::default()),
        1,
    );
    let p = obj(&mut s, "n1", 1);
    let b = tree("n1", 5, "before");
    read(&mut s, &p, PageKey::Tail, &b, None, 1).unwrap();
    let stale = s.begin_read(&p, PageKey::Tail, 2).unwrap();
    s.set_cache_limits(
        Limits {
            per_identity_bytes: 0,
            ..Limits::default()
        },
        2,
    )
    .unwrap();
    assert_eq!(
        s.finish_read(
            &stale,
            HttpWindow::ok(&serde_json::to_vec(&b).unwrap(), None),
            2
        ),
        Err(SyncError::Stale)
    );
    assert!(s.view(&p, PageKey::Tail, 2, false).unwrap().rows.is_empty());
    read(&mut s, &p, PageKey::Tail, &b, None, 3).unwrap();
    assert_eq!(
        text(s.view(&p, PageKey::Tail, 3, true).unwrap()),
        ["before"]
    );
    assert!(s.view(&p, PageKey::Tail, 3, false).unwrap().rows.is_empty());
}
#[test]
fn escaped_denial_and_ambiguous_routes_hide_before_next_render() {
    for (bytes, state) in [
        (
            br#"{"type":"subscribe_\u0064enied","narratorId":"n1"}"#.as_slice(),
            ReaderStatus::LostAccess,
        ),
        (
            br#"{"type":"ping","type":"narrator_access_changed","narratorId":"n1"}"#,
            ReaderStatus::Locked,
        ),
    ] {
        let mut s = Session::memory(identity());
        let p = obj(&mut s, "n1", 1);
        read(&mut s, &p, PageKey::Tail, &tree("n1", 5, "secret"), None, 1).unwrap();
        let ws = s.open_socket().unwrap();
        assert!(s.enqueue(&ws, bytes, 2).is_err());
        let v = s.view(&p, PageKey::Tail, 2, true).unwrap();
        assert_eq!(v.status, state);
        assert!(v.rows.is_empty());
    }
}
#[test]
fn five_active_panes_use_one_socket_and_only_two_pending_catchups() {
    let mut s = Session::memory(identity());
    let ws = s.open_socket().unwrap();
    let mut ids = Vec::new();
    for i in 0..5 {
        let id = format!("n{i}");
        let p = obj(&mut s, &id, 1);
        read(&mut s, &p, PageKey::Tail, &tree(&id, 5, "row"), None, 1).unwrap();
        ids.push(p);
    }
    let a = s
        .subscribe(&ws, &ids[0], InterestKind::Messages, 1)
        .unwrap();
    let b = s
        .subscribe(&ws, &ids[1], InterestKind::Messages, 1)
        .unwrap();
    assert!(matches!(
        s.subscribe(&ws, &ids[2], InterestKind::Messages, 1),
        Err(SyncError::Busy)
    ));
    for req in [a, b] {
        json_frame(&mut s,&ws,&json!({"type":"sync_ok","narratorId":req.narrator_id,"subscriptionRequestId":req.request_id,"version":10}),2).unwrap();
    }
    for p in &ids[2..] {
        let req = s.subscribe(&ws, p, InterestKind::Messages, 2).unwrap();
        json_frame(&mut s,&ws,&json!({"type":"sync_ok","narratorId":req.narrator_id,"subscriptionRequestId":req.request_id,"version":10}),2).unwrap();
    }
    assert!(matches!(s.open_socket(), Err(SyncError::Busy)));
    assert!(matches!(
        s.subscribe(&ws, &ids[0], InterestKind::Activity, 2),
        Err(SyncError::Unsupported)
    ));
}
#[test]
fn foreground_location_reads_an_authorized_page_and_rejects_old_navigation() {
    let mut s = Session::memory(identity());
    let p = obj(&mut s, "n1", 1);
    read(
        &mut s,
        &p,
        PageKey::Tail,
        &tree("n1", 9, "current"),
        None,
        1,
    )
    .unwrap();
    let old = s.begin_location(&p, "n1", "older", 2).unwrap();
    s.new_document(&p).unwrap();
    assert!(matches!(
        s.finish_location(&old, HttpWindow::status(404), 2),
        Err(SyncError::Stale)
    ));
    let t = s.begin_location(&p, "n1", "older", 2).unwrap();
    let result = br#"{"messageId":"older","topLevelMessageId":"older","seq":4}"#;
    let k = s
        .finish_location(&t, HttpWindow::ok(result, None), 2)
        .unwrap();
    assert_eq!(k, PageKey::Before(5));
    let mut page = tree("n1", 4, "authoritative older row");
    page["hasNext"] = json!(true);
    page["messages"][0]["id"] = json!("older");
    read(&mut s, &p, k, &page, None, 3).unwrap();
    assert!(!s.view(&p, k, 3, true).unwrap().anchor_lost);
}
#[test]
fn scheduler_distinct_union_fair_rotation_and_paged_discovery() {
    let mut d = Discovery::new(2).unwrap();
    let p = json!({"items":[{"id":"n1","status":"working"},{"id":"n2","status":"working"}],"totalCount":4,"hasMore":true,"nextCursor":"cursor1"});
    d.accept(
        ActivityState::Working,
        None,
        &serde_json::to_vec(&p).unwrap(),
    )
    .unwrap();
    assert_eq!(d.next_request().unwrap().cursor, Some("cursor1"));
    let p = json!({"items":[{"id":"n3","status":"working"}],"totalCount":4,"hasMore":true,"nextCursor":"cursor2"});
    d.accept(
        ActivityState::Working,
        Some("cursor1"),
        &serde_json::to_vec(&p).unwrap(),
    )
    .unwrap();
    d.accept(
        ActivityState::Waiting,
        None,
        br#"{"items":[],"hasMore":false,"nextCursor":null,"totalCount":0}"#,
    )
    .unwrap();
    assert!(d.truncated());
    assert_eq!(d.remaining(), 1);
    let mut s = Scheduler::default();
    s.replace_discovery(d);
    s.retain(1, "n1", Priority::Visible).unwrap();
    s.retain(2, "n1", Priority::Pinned).unwrap();
    for i in 3..63 {
        s.retain(i, &format!("other{i}"), Priority::Recent).unwrap();
    }
    let a = s.plan(Device::Desktop, Some(Protocol::Tree), true, true);
    assert_eq!(a.messages.len(), 5);
    assert!(a.activity.is_empty());
    assert_eq!(a.messages[0], "n1");
    assert!(a.untracked > 0);
    let mut seen = HashSet::new();
    for _ in 0..60 {
        let x = s.plan(Device::Mobile, Some(Protocol::Blocks), true, true);
        assert_eq!((x.messages.len(), x.activity.len()), (6, 10));
        for i in x.messages {
            seen.insert(i);
        }
    }
    assert_eq!(seen.len(), 63);
    let off = s.plan(Device::Mobile, Some(Protocol::Blocks), true, false);
    assert!(off.messages.is_empty() && off.activity.is_empty());
}
