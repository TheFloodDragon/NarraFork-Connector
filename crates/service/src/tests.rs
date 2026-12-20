use super::*;
use connector_net::fixtures::SyntheticReply;
use tempfile::{tempdir, TempDir};
const ID: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "1123456789abcdef0123456789abcdef";
const URL: &str = "https://connector-fixture.invalid/mount/";
fn reply(method: &str, rel: &str, body: Value) -> SyntheticReply {
    SyntheticReply::json(method, &format!("/mount/{rel}"), 200, &body.to_string()).unwrap()
}
fn probe() -> Vec<SyntheticReply> {
    vec![
        reply(
            "GET",
            "api/health",
            json!({"status":"ok","version":"fixture"}),
        ),
        reply(
            "GET",
            "api/auth/status",
            json!({"hasUsers":true,"registrationOpen":false}),
        ),
    ]
}
fn me(id: &str) -> SyntheticReply {
    reply("GET", "api/auth/me", json!({"id":id}))
}
fn set_follow(p: &mut PolicyStore, enabled: bool) {
    let revision = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    p.dispatch(
        &json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"autoFollowActive":enabled,"autoFollowUnread":false}}),
    )
    .unwrap();
}
fn fixture(script: Vec<SyntheticReply>) -> (TempDir, Services) {
    let dir = tempdir().unwrap();
    let mut policy = PolicyStore::open(dir.path()).unwrap();
    // Existing command-sequence fixtures script only the explicitly requested reads.
    set_follow(&mut policy, false);
    let policy = Arc::new(Mutex::new(policy));
    let n = Network::scripted_fixture(script).unwrap();
    let services = Services::new(dir.path(), policy, n).unwrap();
    (dir, services)
}
fn device(s: &Services, locked: bool, online: bool, foreground: bool) {
    let r = json!({"op":"device.update","locked":locked,"online":online,"foreground":foreground,"powerSaving":false});
    s.core.policy.lock().unwrap().dispatch_native(&r).unwrap();
    s.reconcile(&r).unwrap();
}
fn visible(s: &Services, id: &str) {
    let r = json!({"op":"device.scope","serverId":id,"selected":true,"visiblePanes":1});
    s.apply_scope(&r).unwrap();
    s.reconcile(&r).unwrap();
}
fn reader(id: &str) -> Value {
    json!({"op":"reader.view","serverId":id,"narratorId":"story"})
}

#[test]
fn login_snapshot_never_promotes_historical_subject_or_timestamp_to_proof() {
    let (_dir, s) = fixture(vec![]);
    device(&s, false, true, false);
    s.select(ID, URL, 7, Some("historical-account")).unwrap();
    let scope = s.core.scope(ID).unwrap();
    {
        let mut st = lock(&scope.state);
        st.verified = true;
        st.verified_at = Some(1700000000000);
        st.auth_until = Some(Instant::now() + TOKEN_TTL);
        st.login_state = LoginState::Verified;
    }
    let snapshot = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(snapshot.login_state, LoginState::Unverified);
    assert_eq!(snapshot.verified_at, Some(1700000000000));
    assert!(s.login_snapshot(ID, 8).is_err());
    let status = s
        .request(&json!({"op":"service.status","serverId":ID}))
        .unwrap();
    assert_eq!(status["verified"], false);
    assert_eq!(status["loginState"], "unverified");
    assert_eq!(status["probe"], "deferred");
    device(&s, false, false, false);
    let offline = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(offline.login_state, LoginState::Offline);
    assert_eq!(offline.verified_at, snapshot.verified_at);
    device(&s, true, false, false);
    let locked = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(locked.login_state, LoginState::Locked);
    assert_eq!(locked.verified_at, None);
}

#[test]
fn local_verification_expiry_is_not_server_sign_out() {
    let mut script = probe();
    script.push(me("account"));
    let (_dir, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, None).unwrap();
    assert_eq!(s.restore(ID, 7, b"nfs_fixture", true, |_| Ok(())), 0);
    let before = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(before.login_state, LoginState::Verified);
    let scope = s.core.scope(ID).unwrap();
    lock(&scope.state).auth_until = Some(Instant::now() - Duration::from_millis(1));
    let after = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(after.login_state, LoginState::Expired);
    assert_eq!(after.verified_at, before.verified_at);
    assert!(!s.is_verified(ID, 7));
    let status = s
        .request(&json!({"op":"service.status","serverId":ID}))
        .unwrap();
    assert_eq!(status["verified"], false);
    assert_eq!(status["loginState"], "expired");
    assert_eq!(status["tracking"], Value::Null);
    assert_eq!(status["feed"], Value::Null);
}

#[test]
fn expired_mfa_challenge_cannot_grant_identity_or_be_replayed() {
    let mut script = probe();
    script.push(reply(
        "POST",
        "api/auth/login",
        json!({"mfaRequired":true,"mfaToken":"fixture-challenge","methods":["totp"]}),
    ));
    let (_dir, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, None).unwrap();
    assert_eq!(
        s.authenticate(ID, 7, b"fixture", b"fixture-password", true, |_| panic!()),
        1
    );
    let scope = s.core.scope(ID).unwrap();
    lock(&scope.state).challenge.as_mut().unwrap().1 = Instant::now() - Duration::from_millis(1);
    assert_eq!(
        s.login_snapshot(ID, 7).unwrap().login_state,
        LoginState::Expired
    );
    assert_eq!(s.mfa(ID, 7, 1, b"123456", true, |_| panic!()), -2);
    assert_eq!(
        s.login_snapshot(ID, 7).unwrap().login_state,
        LoginState::Expired
    );
    assert_eq!(s.login_snapshot(ID, 7).unwrap().verified_at, None);
    assert!(!s.is_verified(ID, 7));
}

#[test]
fn authentication_denial_and_service_failure_have_distinct_login_states() {
    for (code, state) in [
        (401, LoginState::SignedOut),
        (403, LoginState::Unavailable),
        (503, LoginState::Unavailable),
    ] {
        let mut script = probe();
        script.push(
            SyntheticReply::json("GET", "/mount/api/auth/me", code, "{\"error\":\"fixture\"}")
                .unwrap(),
        );
        let (_dir, s) = fixture(script);
        device(&s, false, true, true);
        s.select(ID, URL, 7, Some("account")).unwrap();
        assert!(s.restore(ID, 7, b"nfs_fixture", true, |_| panic!()) < 0);
        assert_eq!(s.login_snapshot(ID, 7).unwrap().login_state, state);
        assert_eq!(s.login_snapshot(ID, 7).unwrap().verified_at, None);
        assert!(!s.is_verified(ID, 7));
    }
}

#[test]
fn selection_defers_network_until_trusted_facts_and_ignores_claimed_subject() {
    let (_d, s) = fixture(vec![]);
    s.select(ID, URL, 1, None).unwrap();
    assert_eq!(
        s.request(&json!({"op":"service.status","serverId":ID}))
            .unwrap()["probe"],
        "deferred"
    );
    let lie = json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":1,"userId":"client-claim","authEpoch":1,"verified":true});
    assert_eq!(s.trusted_scope(&lie).unwrap()["verified"], false);
    s.apply_scope(&lie).unwrap();
    assert_eq!(s.restore(ID, 1, b"nfs_test", true, |_| panic!()), -2);
    assert_eq!(s.request(&reader(ID)).unwrap()["status"], "locked");
    assert!(s
        .request(&json!({"op":"reader.view","serverId":ID,"narratorId":"story","token":"no"}))
        .is_err());
    assert!(s
        .native(&json!({"op":"service.streaming","serverId":ID,"authEpoch":1,"allow":true}))
        .is_err());
}

#[test]
fn password_mfa_and_real_me_bind_reader_no_store_and_lock_erases_access() {
    let mut script = probe();
    script.extend([
        reply("POST","api/auth/login",json!({"mfaRequired":true,"mfaToken":"fixture-challenge","methods":["totp"]})),
        reply("POST","api/auth/mfa/verify",json!({"token":"nfs_not_a_credential","user":{"id":"untrusted"}})),me("me-subject"),
        reply("GET","api/narrators/story/pretext-document?limit=40",json!({"narratorId":"story","messages":[{"narratorId":"story","id":"m1","seq":1,"role":"user","contentJson":[{"type":"text","text":"synthetic reading"}],"parentToolUseId":null}],"minSeq":1,"maxSeq":1,"hasNext":false,"hasPrev":false,"messageVersion":1})).header("Cache-Control","no-store").unwrap()]);
    let (_d, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, None).unwrap();
    visible(&s, ID);
    assert_eq!(
        s.authenticate(ID, 7, b"tester", b"fixture-pass", false, |_| panic!()),
        -1
    );
    assert_eq!(
        s.authenticate(ID, 7, b"tester", b"fixture-pass", true, |_| panic!()),
        1
    );
    assert!(!s.is_verified(ID, 7));
    let pending = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(pending.login_state, LoginState::Mfa);
    assert_eq!(pending.verified_at, None);
    let mut got = String::new();
    assert_eq!(
        s.mfa(ID, 7, 1, b"123456", true, |u| {
            got = u.to_owned();
            Ok(())
        }),
        0
    );
    assert_eq!(got, "me-subject");
    let verified = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(verified.login_state, LoginState::Verified);
    assert!(verified.verified_at.is_some_and(|t| t > 0));
    let status = s
        .request(&json!({"op":"service.status","serverId":ID}))
        .unwrap();
    assert_eq!(status["loginState"], "verified");
    assert_eq!(status["verifiedAt"], json!(verified.verified_at));
    let mut copy = vec![0x42; 16384];
    let size = s.session_copy(ID, 7, &mut copy, true);
    assert_eq!(&copy[..size as usize], b"nfs_not_a_credential");
    let r = s.request(&reader(ID)).unwrap();
    assert_eq!(r["status"], "syncing");
    assert_eq!(r["rows"][0]["blocks"][0]["text"], "synthetic reading");
    device(&s, true, true, true);
    assert_eq!(
        s.login_snapshot(ID, 7).unwrap().login_state,
        LoginState::Locked
    );
    assert_eq!(s.login_snapshot(ID, 7).unwrap().verified_at, None);
    assert_eq!(s.session_copy(ID, 7, &mut copy, true), -2);
    assert!(copy.iter().all(|b| *b == 0));
    assert!(s.request(&reader(ID)).unwrap()["rows"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn wrong_me_never_binds_and_a_stale_socket_cannot_cancel_a_reselected_scope() {
    let mut script = probe();
    script.push(me("other-subject"));
    script.extend(probe());
    script.push(me("bound"));
    let (_d, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 4, Some("bound")).unwrap();
    visible(&s, ID);
    assert_eq!(s.restore(ID, 4, b"nfs_fixture", true, |_| panic!()), -7);
    let mismatch = s.login_snapshot(ID, 4).unwrap();
    assert_eq!(mismatch.login_state, LoginState::Mismatch);
    assert_eq!(mismatch.verified_at, None);
    let old = s.core.scope(ID).unwrap();
    s.disconnect(ID, URL, false).unwrap();
    s.select(ID, URL, 4, Some("bound")).unwrap();
    visible(&s, ID);
    assert_eq!(
        s.restore(ID, 4, b"nfs_fixture", true, |u| {
            assert_eq!(u, "bound");
            Ok(())
        }),
        0
    );
    Core::freeze(&Arc::downgrade(&s.core), &Arc::downgrade(&old), 0);
    assert!(s.is_verified(ID, 4));
    assert!(!s.is_verified(OTHER, 4));
    let verified = s.login_snapshot(ID, 4).unwrap();
    device(&s, false, false, true);
    let offline = s.login_snapshot(ID, 4).unwrap();
    assert_eq!(offline.login_state, LoginState::Offline);
    assert_eq!(offline.verified_at, verified.verified_at);
    assert!(!s.is_verified(ID, 4));
    assert_eq!(s.request(&reader(ID)).unwrap()["rows"], json!([]));
}

#[test]
fn a_cas_refusal_after_online_me_does_not_release_any_private_result() {
    let mut script = probe();
    script.push(me("bound"));
    let (_d, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 4, Some("bound")).unwrap();
    let zero = json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0});
    s.apply_scope(&zero).unwrap();
    s.reconcile(&zero).unwrap();
    assert!(lock(&s.core.scope(ID).unwrap().state).net.is_some());
    visible(&s, ID);
    let mut invoked = 0;
    assert_eq!(
        s.restore(ID, 4, b"nfs_fixture", true, |u| {
            invoked += 1;
            assert_eq!(u, "bound");
            Err("staleIdentity".into())
        }),
        -2
    );
    assert_eq!(invoked, 1);
    assert!(!s.is_verified(ID, 4));
    let mut out = [88; 16384];
    assert_eq!(s.session_copy(ID, 4, &mut out, true), -2);
    assert!(out.iter().all(|b| *b == 0));
    assert_eq!(s.request(&reader(ID)).unwrap()["rows"], json!([]));
}

#[test]
fn cache_key_is_bound_to_verified_epoch_and_survives_only_in_the_os_wrapped_catalog() {
    let mut script = probe();
    script.push(me("owner"));
    let (_d, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 1, None).unwrap();
    visible(&s, ID);
    let key = [13; 32];
    assert_eq!(s.cache_key(ID, 1, &key, true), -2);
    assert_eq!(s.restore(ID, 1, b"nfs_fixture", true, |_| Ok(())), 0);
    assert_eq!(s.cache_key(ID, 2, &key, true), -2);
    assert_eq!(s.cache_key(ID, 1, &key, false), -1);
    assert_eq!(s.cache_key(ID, 1, &key, true), 0);
    assert_eq!(s.cache_key(ID, 1, &[14; 32], true), -4);
    assert_eq!(s.cache_key(ID, 1, &key, true), 0);
    assert_eq!(
        s.request(&json!({"op":"reader.clear","serverId":ID}))
            .unwrap()["cleared"],
        true
    );
    assert!(!key_store::has_store(&s.core.root, ID, 1).unwrap());
    assert!(s.is_verified(ID, 1));
    assert_eq!(s.cache_key(ID, 1, &key, true), 0);
    s.disconnect(ID, URL, false).unwrap();
    assert!(key_store::has_store(&s.core.root, ID, 1).unwrap());
    s.disconnect(ID, URL, true).unwrap();
    assert!(!key_store::has_store(&s.core.root, ID, 1).unwrap());
}

#[test]
fn locking_while_the_first_party_me_is_in_flight_aborts_without_waiting_or_binding() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    use tokio::sync::Notify;
    let started = Arc::new(Notify::new());
    let never = Arc::new(Notify::new());
    let mut script = probe();
    script.push(
        me("delayed")
            .notify_started(started.clone())
            .wait_for(never.clone()),
    );
    let (_dir, s) = fixture(script);
    let s = Arc::new(s);
    device(&s, false, true, true);
    s.select(ID, URL, 1, None).unwrap();
    visible(&s, ID);
    let binds = Arc::new(AtomicUsize::new(0));
    let (done, result) = mpsc::channel();
    let worker = s.clone();
    let writes = binds.clone();
    let thread = std::thread::spawn(move || {
        let rc = worker.restore(ID, 1, b"nfs_test", true, |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        done.send(rc).unwrap()
    });
    s.driver.handle.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), started.notified())
            .await
            .unwrap()
    });
    assert_eq!(
        s.login_snapshot(ID, 1).unwrap().login_state,
        LoginState::Checking
    );
    assert_eq!(s.login_snapshot(ID, 1).unwrap().verified_at, None);
    device(&s, true, true, true);
    assert_eq!(result.recv_timeout(Duration::from_secs(2)).unwrap(), -2);
    never.notify_one();
    thread.join().unwrap();
    assert_eq!(binds.load(Ordering::SeqCst), 0);
    assert!(!s.is_verified(ID, 1));
    assert_eq!(s.request(&reader(ID)).unwrap()["rows"], json!([]));
}

#[test]
fn scoped_reader_does_not_need_an_original_web_pane_and_only_manual_open_records_recent() {
    let mut script = probe();
    script.push(me("reader-account"));
    script.push(reply(
        "GET",
        "api/narrators/story/pretext-document?limit=40",
        json!({
            "narratorId":"story","messages":[],"minSeq":null,"maxSeq":null,
            "hasPrev":false,"hasNext":false,"messageVersion":1
        }),
    ));
    let (_d, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(())), 0);
    let begin = |manual| {
        s.request(&json!({"op":"reader.open","serverId":ID,"narratorId":"story","manual":manual}))
            .unwrap()["paneHandle"]
            .as_u64()
            .unwrap()
    };
    let rows = || {
        s.request(&json!({"op":"reader.recent","serverId":ID}))
            .unwrap()["items"]
            .clone()
    };
    let read = |h| {
        s.request(&json!({"op":"reader.view","serverId":ID,"narratorId":"story","paneHandle":h}))
            .unwrap()
    };
    let preview = |h| {
        s.request(&json!({"op":"reader.preview","serverId":ID,"narratorId":"story","paneHandle":h}))
            .unwrap()
    };
    let release = |h| {
        s.request(&json!({"op":"reader.release","serverId":ID,"narratorId":"story","paneHandle":h}))
            .unwrap()
    };
    let restored = begin(false);
    assert_eq!(read(restored)["source"], "online");
    assert_eq!(rows(), json!([]));
    let manual = begin(true);
    assert_ne!(manual, restored);
    assert_eq!(preview(manual)["source"], "online");
    // The manual open can now render its verified online preview immediately.
    let recent = rows();
    assert_eq!(read(manual)["source"], "online");
    assert_eq!(rows(), recent);
    assert_eq!(recent[0]["narratorId"], "story");
    assert_eq!(
        recent[0]["trackingUntil"].as_i64().unwrap() - recent[0]["lastViewedAt"].as_i64().unwrap(),
        900
    );
    release(restored);
    assert_eq!(preview(restored)["status"], "locked");
    assert_eq!(preview(manual)["source"], "online");
    release(manual);
    assert_eq!(rows(), recent);
    device(&s, true, true, true);
    assert_eq!(rows(), json!([]));
    assert_eq!(preview(manual)["status"], "locked");
}

#[test]
fn verified_selection_can_discover_without_web_pane_or_legacy_consent() {
    let mut script = probe();
    script.push(me("reader-account"));
    for state in ["working", "waiting"] {
        script.push(reply("GET", &format!("api/narrators?standalone=all&status={state}&limit=40"), json!({"items":[{"id":state,"status":state}],"totalCount":1,"hasMore":false,"nextCursor":null})));
    }
    for state in ["waiting", "working"] {
        script.push(reply(
            "GET",
            &format!("api/narrators/{state}/pretext-document?limit=40"),
            json!({"narratorId":state,"messages":[],"minSeq":null,"maxSeq":null,
                "hasPrev":false,"hasNext":false,"messageVersion":1}),
        ));
    }
    let (_d, s) = fixture(script);
    set_follow(&mut lock(&s.core.policy), true);
    device(&s, false, true, true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(())), 0);
    let scope = s.core.scope(ID).unwrap();
    let reader = lock(&scope.state).private.as_ref().unwrap().reader.clone();
    s.driver.handle.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let status = reader.tracking_status();
                if status["discovery"]["state"] == "checked" {
                    assert_eq!(status["discovery"]["candidates"], 2);
                    assert_eq!(status["streamingAllowed"], false);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    });
    set_follow(&mut lock(&s.core.policy), false);
    s.reconcile(&json!({"op":"policy.set"})).unwrap();
    assert_eq!(reader.tracking_status()["discovery"]["state"], "disabled");
    assert!(s.is_verified(ID, 2));
}

#[test]
fn status_background_can_request_completion_metadata_but_not_documents() {
    let (_d, s) = fixture(vec![]);
    let mut p = lock(&s.core.policy);
    let revision = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    let patch = json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"background":true,"status":true,"notifyDone":true,"messages":false,
            "autoFollowActive":true,"autoFollowUnread":true}});
    p.dispatch(&patch).unwrap();
    p.dispatch_native(
        &json!({"op":"device.update","foreground":false,"locked":false,
        "eligible":true,"online":true,"powerSaving":false}),
    )
    .unwrap();
    p.dispatch_native(&json!({"op":"device.scope","serverId":ID,"selected":true,
        "verified":true,"userId":"subject","authEpoch":7,"visiblePanes":0}))
        .unwrap();
    drop(p);
    s.select(ID, URL, 7, Some("subject")).unwrap();
    let scope = s.core.scope(ID).unwrap();
    let reader = Arc::new(Reader::new(
        connector_sync::Identity::new(ID, "subject", 7).unwrap(),
    ));
    let configure = || {
        let facts = s.core.facts(ID).unwrap();
        assert!(!facts.messages && !facts.reader_foreground);
        s.core
            .configure_reader(&scope, &reader, true, facts)
            .unwrap();
        reader.tracking_status()
    };
    let on = configure();
    assert_eq!(on["completionMetadata"], true);
    assert_eq!(on["warmingUnread"], false);
    assert_eq!(on["warmingActive"], false);
    assert_eq!(on["streamingAllowed"], false);
    assert_eq!(on["unreadDiscovery"]["state"], "notChecked");
    let mut p = lock(&s.core.policy);
    let revision = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    p.dispatch(
        &json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"notifyDone":false}}),
    )
    .unwrap();
    drop(p);
    let off = configure();
    assert_eq!(off["completionMetadata"], false);
    assert_eq!(off["discovery"]["state"], "disabled");
    assert_eq!(off["unreadDiscovery"]["state"], "disabled");
}

#[test]
fn unread_only_policy_warms_reader_open_and_preview_before_any_web_view() {
    let mut script = probe();
    script.push(me("reader-account"));
    script.push(reply(
        "GET",
        "api/narrators?standalone=all&status=idle&limit=40",
        json!({"items":[{"id":"story","status":"idle","substatus":["unread"],"errorMessage":null}],
            "hasMore":false,"totalCount":1,"nextCursor":null}),
    ));
    script.push(reply("GET", "api/narrators/story/pretext-document?limit=40", json!({
        "narratorId":"story","messages":[{"id":"m1","narratorId":"story","role":"assistant","seq":1,
        "contentJson":[{"type":"text","text":"completed turn"}],"parentToolUseId":null}],
        "minSeq":1,"maxSeq":1,"hasPrev":false,"hasNext":false,"messageVersion":2
    })).header("Cache-Control", "no-store").unwrap());
    let (_d, s) = fixture(script);
    let mut p = lock(&s.core.policy);
    let revision = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    p.dispatch(
        &json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"autoFollowUnread":true}}),
    )
    .unwrap();
    drop(p);
    device(&s, false, true, true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(())), 0);
    let recent = || {
        s.request(&json!({"op":"reader.recent","serverId":ID}))
            .unwrap()
    };
    s.driver.handle.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), async {
            while recent()["preparedUnread"] != json!(["story"]) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    });
    assert_eq!(recent(), json!({"items":[],"preparedUnread":["story"]}));
    let opened = s
        .request(&json!({"op":"reader.open","serverId":ID,"narratorId":"story","manual":false}))
        .unwrap();
    let v = &opened["preview"];
    assert_eq!(v["discovery"]["state"], "disabled");
    assert_eq!(v["unreadDiscovery"]["candidates"], 1);
    assert_eq!(v["rows"][0]["blocks"][0]["text"], "completed turn");
    assert_eq!(v["source"], "online");
    let preview = || {
        s.request(&json!({"op":"reader.preview","serverId":ID,"narratorId":"story","paneHandle":opened["paneHandle"]})).unwrap()
    };
    assert_eq!(preview()["rows"], v["rows"]);
    device(&s, true, true, true);
    assert_eq!(preview()["rows"], json!([]));
    assert_eq!(recent(), json!({"items":[],"preparedUnread":[]}));
}

#[test]
fn ordinary_network_suspend_rechecks_identity_and_does_not_reuse_plaintext() {
    let mut script = probe();
    let tail = |word: &str| {
        reply(
            "GET",
            "api/narrators/story/pretext-document?limit=40",
            json!({
                "narratorId":"story","messages":[{"id":"m1","narratorId":"story","role":"assistant","seq":1,"contentJson":[{"type":"text","text":word}],"parentToolUseId":null}],
                "minSeq":1,"maxSeq":1,"hasPrev":false,"hasNext":false,"messageVersion":2
            }),
        )
    };
    script.extend([me("same-account"), tail("before")]);
    script.extend(probe());
    script.extend([me("same-account"), tail("after")]);
    let (_d, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    let restore = || s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(()));
    assert_eq!(restore(), 0);
    assert_eq!(s.cache_key(ID, 2, &[13; 32], true), 0);
    let handle = s
        .request(&json!({"op":"reader.open","serverId":ID,"narratorId":"story","manual":true}))
        .unwrap()["paneHandle"]
        .clone();
    let query = |op| {
        s.request(&json!({"op":op,"serverId":ID,"narratorId":"story","paneHandle":handle}))
            .unwrap()
    };
    let recents = || {
        s.request(&json!({"op":"reader.recent","serverId":ID}))
            .unwrap()["items"]
            .clone()
    };
    assert_eq!(
        query("reader.view")["rows"][0]["blocks"][0]["text"],
        "before"
    );
    let recent = recents();
    device(&s, false, false, true);
    assert_eq!(
        s.request(&json!({"op":"service.status","serverId":ID}))
            .unwrap()["cacheKeyMounted"],
        false
    );
    assert!(key_store::has_store(&s.core.root, ID, 2).unwrap());
    assert_eq!(query("reader.preview")["rows"], json!([]));
    assert_eq!(recents(), recent);
    device(&s, false, true, true);
    assert_eq!(query("reader.preview")["rows"], json!([]));
    assert_eq!(restore(), 0);
    assert_eq!(query("reader.preview")["rows"], json!([]));
    assert_eq!(
        query("reader.view")["rows"][0]["blocks"][0]["text"],
        "after"
    );
    assert_eq!(recents(), recent);
}

#[test]
fn foreground_reverification_after_permitted_background_keeps_same_bound_reader() {
    let mut script = probe();
    script.push(me("same-account"));
    let (_d, s) = fixture(script);
    let settings = {
        let mut policy = lock(&s.core.policy);
        let revision = policy
            .dispatch(&json!({"op":"policy.get","scope":"global"}))
            .unwrap()["revision"]
            .clone();
        let change = json!({"op":"policy.set","scope":"global","expectedRevision":revision,"patch":{"background":true,"status":false,"messages":true}});
        policy.dispatch(&change).unwrap();
        change
    };
    s.reconcile(&settings).unwrap();
    let applied = |fg| {
        let facts = json!({"op":"device.update","foreground":fg,"online":true,"locked":false,"powerSaving":false,"eligible":true});
        lock(&s.core.policy).dispatch_native(&facts).unwrap();
        s.reconcile(&facts).unwrap();
    };
    applied(true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(())), 0);
    let scope = s.core.scope(ID).unwrap();
    let reader = lock(&scope.state).private.as_ref().unwrap().reader.clone();
    applied(false);
    assert!(s.is_verified(ID, 2));
    applied(true);
    assert!(!s.is_verified(ID, 2));
    assert!(reader.is_paused());
    assert!(Arc::ptr_eq(
        &reader,
        &lock(&scope.state).private.as_ref().unwrap().reader
    ));
}

#[test]
fn compatibility_only_domains_do_not_keep_background_connections_alive() {
    let (_d, s) = fixture(vec![]);
    let set = |patch: Value| {
        let mut p = lock(&s.core.policy);
        let revision = p
            .dispatch(&json!({"op":"policy.get","scope":"global"}))
            .unwrap()["revision"]
            .clone();
        p.dispatch(
            &json!({"op":"policy.set","scope":"global","expectedRevision":revision,"patch":patch}),
        )
        .unwrap();
    };
    set(
        json!({"background":true,"status":false,"messages":false,"chat":false,"review":false,
        "git":true,"tasks":true,"prefetch":true}),
    );
    {
        let mut p = lock(&s.core.policy);
        p.dispatch_native(
            &json!({"op":"device.update","foreground":false,"online":true,
            "locked":false,"eligible":true,"powerSaving":false}),
        )
        .unwrap();
        p.dispatch_native(&json!({"op":"device.scope","serverId":ID,"selected":true,
            "verified":true,"userId":"subject","authEpoch":7,"visiblePanes":0}))
            .unwrap();
        for domain in ["git", "tasks", "prefetch"] {
            // Existing values remain readable by the shared policy API, but have no service executor.
            assert!(p.allowed(ID, domain));
        }
    }
    let facts = s.core.facts(ID).unwrap();
    assert!(!facts.background);
    assert!(!facts.messages);
    for domain in ["status", "messages", "chat", "review"] {
        let mut patch = json!({"status":false,"messages":false,"chat":false,"review":false});
        patch[domain] = json!(true);
        set(patch);
        let facts = s.core.facts(ID).unwrap();
        assert!(
            facts.background,
            "supported domain {domain} must still retain its connection"
        );
        assert_eq!(facts.messages, domain == "messages");
    }
    set(json!({"status":false,"messages":false,"chat":false,"review":false}));
    {
        let mut p = lock(&s.core.policy);
        p.dispatch_native(&json!({"op":"device.update","foreground":true}))
            .unwrap();
        assert!(
            !p.foreground_narrator_work(ID),
            "returning to the foreground still requires revalidation"
        );
        p.dispatch_native(&json!({"op":"device.scope","serverId":ID,"selected":true,
            "verified":true,"userId":"subject","authEpoch":7,"visiblePanes":0}))
            .unwrap();
    }
    let facts = s.core.facts(ID).unwrap();
    assert!(!facts.background);
    assert!(
        facts.reader_foreground,
        "foreground automatic tracking remains independently eligible after revalidation"
    );
}

#[test]
fn scheduled_restore_needs_an_existing_binding_and_an_eligible_window() {
    let mut script = probe();
    script.push(me("same-account"));
    let (_dir, s) = fixture(script);
    let job = json!({"op":"device.update","foreground":false,"eligible":true,
        "online":true,"locked":false,"powerSaving":false});
    let scope = json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0});
    s.select(ID, URL, 2, Some("same-account")).unwrap();
    let policy = |patch: Value| {
        let mut p = lock(&s.core.policy);
        let revision = p
            .dispatch(&json!({"op":"policy.get","scope":"global"}))
            .unwrap()["revision"]
            .clone();
        p.dispatch(
            &json!({"op":"policy.set","scope":"global","expectedRevision":revision,"patch":patch}),
        )
        .unwrap();
    };
    let facts = |value: &Value| {
        lock(&s.core.policy).dispatch_native(value).unwrap();
        s.reconcile(value).unwrap();
    };
    facts(&job);
    policy(json!({"background":true,"messages":true,"status":false}));
    s.apply_scope(&scope).unwrap();
    let restore = || {
        s.restore(ID, 2, b"nfs_fixture", true, |u| {
            assert_eq!(u, "same-account");
            Ok(())
        })
    };
    // The remembered public user ID alone is not an authenticated binding.
    assert_eq!(restore(), -2);
    let mut prior = scope.clone();
    prior["userId"] = json!("same-account");
    prior["authEpoch"] = json!(2);
    prior["verified"] = json!(true);
    lock(&s.core.policy).dispatch_native(&prior).unwrap();
    s.apply_scope(&scope).unwrap();
    assert!(!s.is_verified(ID, 2));
    assert_eq!(
        s.authenticate(ID, 2, b"tester", b"fixture-pass", true, |_| panic!()),
        -2
    );
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", false, |_| panic!()), -1);
    for setting in ["pauseAll", "chargingOnly"] {
        policy(json!({(setting): true}));
        assert_eq!(restore(), -2);
        policy(json!({(setting): false}));
    }
    for (key, value) in [("eligible", false), ("locked", true), ("online", false)] {
        let mut blocked = job.clone();
        blocked[key] = json!(value);
        facts(&blocked);
        assert_eq!(restore(), -2);
        facts(&job);
    }
    policy(json!({"background":false}));
    assert_eq!(restore(), -2);
    policy(json!({"background":true}));
    assert_eq!(restore(), 0);
    assert!(s.is_verified(ID, 2));
    assert_eq!(s.request(&reader(ID)).unwrap()["status"], "locked");
    let mut output = [0; 16384];
    assert!(s.session_copy(ID, 2, &mut output, true) < 0);
    assert!(output.iter().all(|b| *b == 0));
    facts(&json!({"op":"device.update", "eligible":false}));
    assert!(!s.is_verified(ID, 2));
}
