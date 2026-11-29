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
fn fixture(script: Vec<SyntheticReply>) -> (TempDir, Services) {
    let dir = tempdir().unwrap();
    let policy = Arc::new(Mutex::new(PolicyStore::open(dir.path()).unwrap()));
    let n = Network::scripted_fixture(script).unwrap();
    let services = Services::new(dir.path(), policy, n).unwrap();
    (dir, services)
}
fn device(s: &Services, locked: bool, online: bool, foreground: bool) {
    let r = json!({"op":"device.update","locked":locked,"online":online,"foreground":foreground});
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
    let mut got = String::new();
    assert_eq!(
        s.mfa(ID, 7, 1, b"123456", true, |u| {
            got = u.to_owned();
            Ok(())
        }),
        0
    );
    assert_eq!(got, "me-subject");
    let mut copy = vec![0x42; 16384];
    let size = s.session_copy(ID, 7, &mut copy, true);
    assert_eq!(&copy[..size as usize], b"nfs_not_a_credential");
    let r = s.request(&reader(ID)).unwrap();
    assert_eq!(r["status"], "syncing");
    assert_eq!(r["rows"][0]["blocks"][0]["text"], "synthetic reading");
    device(&s, true, true, true);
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
    device(&s, false, false, true);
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
    device(&s, true, true, true);
    assert_eq!(result.recv_timeout(Duration::from_secs(2)).unwrap(), -2);
    never.notify_one();
    thread.join().unwrap();
    assert_eq!(binds.load(Ordering::SeqCst), 0);
    assert!(!s.is_verified(ID, 1));
    assert_eq!(s.request(&reader(ID)).unwrap()["rows"], json!([]));
}
