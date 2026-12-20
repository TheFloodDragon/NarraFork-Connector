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
        s.close(&p);
        s.disconnect();
        assert_eq!(
            s.cached_tail("n1", 914).unwrap().status,
            ReaderStatus::Locked
        );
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
    s.set_cache_limits(
        Limits {
            lease_secs: 0,
            ..Limits::default()
        },
        3,
    )
    .unwrap();
    s.disconnect();
    s.reconnect(&identity(), 4).unwrap();
    assert!(s.next_refresh().is_none());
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
    let ws = s.open_socket().unwrap();
    let mut sub = s.subscribe(&ws, &p, InterestKind::Messages, 1).unwrap();
    s.associate_request_id(&ws, &mut sub, "r1").unwrap();
    for (now, lease_secs) in [(2, 300), (3, 0)] {
        if now == 3 {
            read(&mut s, &p, PageKey::Tail, &b, None, 2).unwrap();
        }
        assert_eq!(
            s.cached_tail("n1", now).unwrap().status,
            ReaderStatus::Offline
        );
        let stale = s.begin_read(&p, PageKey::Tail, now).unwrap();
        s.set_cache_limits(
            Limits {
                lease_secs,
                ..Limits::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(
            s.finish_read(
                &stale,
                HttpWindow::ok(&serde_json::to_vec(&tree("n1", 5, "stale")).unwrap(), None),
                now
            ),
            Err(SyncError::Stale)
        );
        assert!(s
            .view(&p, PageKey::Tail, now, false)
            .unwrap()
            .rows
            .is_empty());
        assert_eq!(
            text(s.view(&p, PageKey::Tail, now, true).unwrap()),
            ["before"]
        );
    }
    json_frame(&mut s, &ws, &fixture("a")["events"][2]["frame"], 3).unwrap();
    let online = s.view(&p, PageKey::Tail, 3, true).unwrap();
    assert_eq!(online.rows.len(), 2);
    assert_eq!(online.expires_at, Some(902));
    read(&mut s, &p, PageKey::Tail, &b, None, 4).unwrap();
    assert_eq!(
        text(s.view(&p, PageKey::Tail, 4, true).unwrap()),
        ["before"]
    );
    assert!(s.view(&p, PageKey::Tail, 4, false).unwrap().rows.is_empty());
}
#[test]
fn prepared_tail_needs_current_nonempty_authorized_rest_and_expected_version() {
    let mut s = Session::memory(identity());
    let p = s.open("n1", AccessClass::OnlineOnly, 1).unwrap();
    assert!(!s.online_tail_ready(&p, 1, None));
    read(
        &mut s,
        &p,
        PageKey::Tail,
        &tree("n1", 5, "ready"),
        Some("no-store"),
        2,
    )
    .unwrap();
    assert!(s.online_tail_ready(&p, 2, Some(10)));
    assert!(!s.online_tail_ready(&p, 2, Some(11)));
    assert!(s.online_tail_ready(&p, 901, None));
    assert!(!s.online_tail_ready(&p, 902, None));
    read(
        &mut s,
        &p,
        PageKey::Tail,
        &tree("n1", 5, "renewed"),
        None,
        903,
    )
    .unwrap();
    assert!(s.online_tail_ready(&p, 903, None));
    s.deny("n1", 904).unwrap();
    assert!(!s.online_tail_ready(&p, 904, None));
    s.close(&p);
    assert!(!s.online_tail_ready(&p, 905, None));
}

#[test]
fn offline_lease_and_online_rest_proof_have_independent_cutoffs() {
    for lease_secs in [0, 300, 900] {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = stored(
            &tmp.path().join("cache.sqlite"),
            Arc::new(TestVault::default()),
            100,
        );
        s.set_cache_limits(
            Limits {
                lease_secs,
                ..Limits::default()
            },
            100,
        )
        .unwrap();
        let owned = obj(&mut s, "owned", 100);
        let online_only = s.open("n1", AccessClass::OnlineOnly, 100).unwrap();
        read(
            &mut s,
            &owned,
            PageKey::Tail,
            &tree("owned", 5, "owned"),
            None,
            100,
        )
        .unwrap();
        let f = fixture("b");
        read(
            &mut s,
            &online_only,
            PageKey::Tail,
            &f["events"][0]["body"],
            Some("no-store"),
            100,
        )
        .unwrap();

        let offline = s.view(&owned, PageKey::Tail, 100, false).unwrap();
        if lease_secs == 0 {
            assert_eq!(offline.status, ReaderStatus::Locked);
        } else {
            assert_eq!(offline.status, ReaderStatus::Offline);
            assert_eq!(offline.expires_at, Some(100 + lease_secs as i64));
            assert_eq!(text(offline), ["owned"]);
        }
        assert_eq!(
            s.view(&online_only, PageKey::Tail, 100, false)
                .unwrap()
                .status,
            ReaderStatus::Locked
        );
        if lease_secs == 300 {
            assert_eq!(
                s.view(&owned, PageKey::Tail, 399, false).unwrap().status,
                ReaderStatus::Offline
            );
            assert_eq!(
                s.view(&owned, PageKey::Tail, 400, false).unwrap().status,
                ReaderStatus::Locked
            );
        }
        let sock = s.open_socket().unwrap();
        let sub = s
            .subscribe(&sock, &online_only, InterestKind::Messages, 998)
            .unwrap();
        let ack = json!({"type":"sync_ok","narratorId":"n1","version":10,"subscriptionRequestId":sub.request_id});
        json_frame(&mut s, &sock, &ack, 998).unwrap();
        let snapshot = json!({"type":"streaming_snapshot","narratorId":"n1","protocol":2,"streamingBlocks":[{"type":"text","blockId":"b-open","text":"in flight"}],"toolChunks":[]});
        json_frame(&mut s, &sock, &snapshot, 999).unwrap();
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        s.enqueue(&sock, &bytes, 999).unwrap();
        for pane in [&owned, &online_only] {
            let online = s.view(pane, PageKey::Tail, 999, true).unwrap();
            assert_eq!(online.status, ReaderStatus::Syncing);
            assert_eq!(online.expires_at, Some(1000));
            assert!(!online.rows.is_empty());
        }
        assert_eq!(s.stream_view(&online_only, 999).unwrap().len(), 1);

        // A new REST response may replace the expired proof, but no old WS data may.
        let renewal = s.begin_read(&online_only, PageKey::Tail, 999).unwrap();
        s.tick(1000).unwrap();
        assert_eq!(s.drain_one(&sock, 1000), Ok(false));
        assert_eq!(s.ingest(&sock, &bytes, 1000), Err(SyncError::Stale));
        assert!(s.stream_view(&online_only, 1000).unwrap().is_empty());
        for pane in [&owned, &online_only] {
            assert!(s
                .view(pane, PageKey::Tail, 1000, true)
                .unwrap()
                .rows
                .is_empty());
        }
        assert_eq!(
            s.cached_tail("owned", 1000).unwrap().status,
            ReaderStatus::Locked
        );
        s.finish_read(
            &renewal,
            HttpWindow::ok(
                &serde_json::to_vec(&f["events"][0]["body"]).unwrap(),
                Some("no-store"),
            ),
            1000,
        )
        .unwrap();
        assert_eq!(
            s.view(&online_only, PageKey::Tail, 1000, true)
                .unwrap()
                .expires_at,
            Some(1900)
        );
        assert!(s
            .subscribe(&sock, &online_only, InterestKind::Messages, 1000)
            .is_ok());
    }
}

#[test]
fn expired_subscription_still_applies_a_correlated_denial() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("cache.sqlite");
    let keys = Arc::new(TestVault::default());
    let mut s = stored(&path, keys.clone(), 100);
    let p = obj(&mut s, "n1", 100);
    read(&mut s, &p, PageKey::Tail, &tree("n1", 6, "tail"), None, 100).unwrap();
    let mut earlier = tree("n1", 5, "still within its offline lease");
    earlier["hasNext"] = json!(true);
    let history = PageKey::Before(6);
    read(&mut s, &p, history, &earlier, None, 500).unwrap();
    let ws = s.open_socket().unwrap();
    let sub = s.subscribe(&ws, &p, InterestKind::Messages, 998).unwrap();
    s.tick(1000).unwrap();
    assert_eq!(
        s.view(&p, history, 1000, false).unwrap().status,
        ReaderStatus::Offline
    );
    let denied = json!({"type":"subscribe_denied","narratorId":"n1","requestId":sub.request_id});
    assert_eq!(
        json_frame(&mut s, &ws, &denied, 1000),
        Err(SyncError::Denied)
    );
    assert_eq!(
        s.cached_tail("n1", 1000).unwrap().status,
        ReaderStatus::LostAccess
    );
    let db = Store::open(path, keys, Limits::default()).unwrap();
    assert_eq!(
        db.usage(Access::new(&identity(), 1000, DeviceState::Unlocked))
            .unwrap()
            .identity_bytes,
        0
    );
}

#[test]
fn disconnect_drops_runtime_and_late_callbacks_but_reloads_only_encrypted_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = stored(
        &tmp.path().join("cache.sqlite"),
        Arc::new(TestVault::default()),
        100,
    );
    let f = fixture("b");
    let p = obj(&mut s, "n1", 100);
    let transient = s.open("temp", AccessClass::OnlineOnly, 100).unwrap();
    let doc = s.new_document(&p).unwrap();
    s.document_ready(&p, doc).unwrap();
    read(
        &mut s,
        &p,
        PageKey::Tail,
        &f["events"][0]["body"],
        None,
        100,
    )
    .unwrap();
    read(
        &mut s,
        &transient,
        PageKey::Tail,
        &tree("temp", 5, "transient"),
        None,
        100,
    )
    .unwrap();
    assert_eq!(
        s.view(&p, PageKey::Tail, 100, true).unwrap().status,
        ReaderStatus::Online
    );
    let ws = s.open_socket().unwrap();
    let mut sub = s.subscribe(&ws, &p, InterestKind::Messages, 100).unwrap();
    s.associate_request_id(&ws, &mut sub, "r1").unwrap();
    json_frame(&mut s, &ws, &f["events"][2]["frame"], 101).unwrap();
    let snap = json!({"type":"streaming_snapshot","narratorId":"n1","protocol":2,"streamingBlocks":[{"type":"text","blockId":"b-open","text":"temporary stream"}],"toolChunks":[]});
    json_frame(&mut s, &ws, &snap, 101).unwrap();
    s.enqueue(&ws, &serde_json::to_vec(&snap).unwrap(), 101)
        .unwrap();
    assert_eq!(s.view(&p, PageKey::Tail, 101, true).unwrap().rows.len(), 2);
    assert_eq!(s.stream_view(&p, 101).unwrap().len(), 1);
    let location = s.begin_location(&p, "n1", "m1", 101).unwrap();
    let ticket = s.begin_read(&p, PageKey::Tail, 101).unwrap();
    s.disconnect();

    assert!(s.next_refresh().is_none());
    assert!(matches!(s.open_socket(), Err(SyncError::Offline)));
    assert_eq!(s.document_ready(&p, doc), Err(SyncError::Stale));
    assert!(s.stream_view(&p, 102).unwrap().is_empty());
    let cached = s.view(&p, PageKey::Tail, 102, false).unwrap();
    assert_eq!(cached.status, ReaderStatus::Offline);
    assert_eq!(cached.confirmed_at, Some(100));
    assert_eq!(cached.rows.len(), 1);
    assert!(cached.gap);
    assert_eq!(
        s.view(&transient, PageKey::Tail, 102, false)
            .unwrap()
            .status,
        ReaderStatus::Locked
    );

    s.reconnect(&identity(), 103).unwrap();
    assert_eq!(s.drain_one(&ws, 103), Err(SyncError::Stale));
    assert_eq!(s.document_ready(&p, doc), Err(SyncError::Stale));
    assert_eq!(
        s.finish_location(&location, HttpWindow::status(401), 103),
        Err(SyncError::Stale)
    );
    assert_eq!(
        s.finish_read(&ticket, HttpWindow::status(401), 103),
        Err(SyncError::Stale)
    );
    let ws = s.open_socket().unwrap();
    assert_eq!(s.drain_one(&ws, 103), Ok(false));
    assert!(matches!(
        s.subscribe(&ws, &p, InterestKind::Messages, 103),
        Err(SyncError::NeedsRefresh)
    ));
    read(
        &mut s,
        &p,
        PageKey::Tail,
        &f["events"][0]["body"],
        None,
        103,
    )
    .unwrap();
    assert_ne!(
        s.view(&p, PageKey::Tail, 103, true).unwrap().status,
        ReaderStatus::Online
    );
    assert!(s.subscribe(&ws, &p, InterestKind::Messages, 103).is_ok());
}

#[test]
fn closed_pane_cache_preview_has_no_implicit_grant_or_downgrade() {
    let tmp = tempfile::tempdir().unwrap();
    let keys = Arc::new(TestVault::default());
    let mut s = stored(&tmp.path().join("cache.sqlite"), keys.clone(), 10);
    let p = obj(&mut s, "n1", 10);
    read(&mut s, &p, PageKey::Tail, &tree("n1", 1, "saved"), None, 10).unwrap();
    s.close(&p);
    assert_eq!(
        s.cached_tail("missing", 11).unwrap().status,
        ReaderStatus::Locked
    );
    let cache = s.cached_tail("n1", 11).unwrap();
    assert_eq!(cache.status, ReaderStatus::Offline);
    assert_eq!(cache.confirmed_at, Some(10));
    assert_eq!(text(cache), ["saved"]);
    s.disconnect();
    assert_eq!(text(s.cached_tail("n1", 12).unwrap()), ["saved"]);

    // A local purge failure closes the gate; revalidating identity must not revive the data.
    let root = keys.0.lock().unwrap().remove(&KeyId::Catalog).unwrap();
    assert_eq!(s.deny("n1", 13), Err(SyncError::Storage));
    keys.0.lock().unwrap().insert(KeyId::Catalog, root);
    assert_eq!(
        s.cached_tail("n1", 13).unwrap().status,
        ReaderStatus::Locked
    );
    s.reconnect(&identity(), 14).unwrap();
    assert_eq!(
        s.cached_tail("n1", 14).unwrap().status,
        ReaderStatus::Locked
    );
}

#[test]
fn closed_pane_preview_cannot_survive_store_lock_or_a_backward_clock() {
    for device_lock in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cache.sqlite");
        let keys = Arc::new(TestVault::default());
        let mut s = stored(&path, keys.clone(), 10);
        let p = obj(&mut s, "n1", 10);
        read(&mut s, &p, PageKey::Tail, &tree("n1", 1, "saved"), None, 10).unwrap();
        s.close(&p);
        s.disconnect();
        assert_eq!(
            s.cached_tail("n1", 11).unwrap().status,
            ReaderStatus::Offline
        );
        let other = Store::open(&path, keys, Limits::default()).unwrap();
        let who = identity();
        if device_lock {
            other
                .lock_device(Access::new(&who, 12, DeviceState::Locked))
                .unwrap();
        } else {
            other
                .effective_limits(Access::new(&who, 13, DeviceState::Unlocked))
                .unwrap();
        }
        assert_eq!(
            s.cached_tail("n1", 12).unwrap().status,
            ReaderStatus::Locked
        );
    }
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

#[test]
fn restored_store_alone_cannot_resurrect_cache_after_failed_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let keys = Arc::new(TestVault::default());
    let mut session = stored(&path, keys.clone(), 10);
    let pane = obj(&mut session, "n1", 10);
    read(
        &mut session,
        &pane,
        PageKey::Tail,
        &tree("n1", 1, "saved"),
        None,
        10,
    )
    .unwrap();
    let root = keys.0.lock().unwrap().remove(&KeyId::Catalog).unwrap();
    assert_eq!(session.deny("n1", 11), Err(SyncError::Storage));
    assert_eq!(session.lock(11), Err(SyncError::Storage));
    drop(session);
    keys.0.lock().unwrap().insert(KeyId::Catalog, root);
    let mut reopened = stored(&path, keys, 12);
    assert_eq!(
        reopened.cached_tail("n1", 12).unwrap().status,
        ReaderStatus::Locked
    );
}

#[test]
fn new_tail_cannot_revive_an_expired_subscription_receipt() {
    let mut s = Session::memory(identity());
    let p = obj(&mut s, "n1", 10);
    read(&mut s, &p, PageKey::Tail, &tree("n1", 5, "first"), None, 10).unwrap();
    let ws = s.open_socket().unwrap();
    let old = s.subscribe(&ws, &p, InterestKind::Messages, 10).unwrap();
    json_frame(&mut s, &ws, &json!({"type":"sync_ok","narratorId":"n1","subscriptionRequestId":old.request_id,"version":10}), 11).unwrap();
    assert!(s.subscription_current(&ws, &p, &old.request_id, 11));
    assert!(s.tracks_messages(&p, 11));
    read(
        &mut s,
        &p,
        PageKey::Tail,
        &tree("n1", 5, "fresh"),
        None,
        911,
    )
    .unwrap();
    assert!(!s.subscription_current(&ws, &p, &old.request_id, 911));
    assert!(!s.tracks_messages(&p, 911));
    let current = s.subscribe(&ws, &p, InterestKind::Messages, 911).unwrap();
    assert_ne!(current.request_id, old.request_id);
    assert!(s.subscription_current(&ws, &p, &current.request_id, 911));
}
