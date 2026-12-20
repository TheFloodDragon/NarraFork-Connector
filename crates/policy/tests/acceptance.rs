use connector_policy::PolicyStore;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Barrier,
};
use tempfile::TempDir;

const A: &str = "server-A";
const B: &str = "server-B";
const U: &str = "private-user-209400";
fn rig() -> (TempDir, PolicyStore) {
    let dir = TempDir::new().unwrap();
    let p = PolicyStore::open(dir.path()).unwrap();
    (dir, p)
}
fn ui(p: &mut PolicyStore, r: Value) -> Value {
    p.dispatch(&r).unwrap()
}
fn n(p: &mut PolicyStore, r: Value) -> Value {
    p.dispatch_native(&r).unwrap()
}
fn req(op: &str, s: &str, u: &str, e: u64, fields: Value) -> Value {
    let mut r = json!({"op":op,"serverId":s,"userId":u,"authEpoch":e});
    r.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    r
}
fn native(p: &mut PolicyStore, op: &str, fields: Value) -> Value {
    n(p, req(op, A, U, 7, fields))
}
fn scope(p: &mut PolicyStore, s: &str, u: &str, e: u64, panes: u32) {
    n(
        p,
        json!({"op":"device.scope","serverId":s,"selected":true,"visiblePanes":panes,"verified":true,"userId":u,"authEpoch":e}),
    );
}
fn device(p: &mut PolicyStore, fg: bool) {
    n(
        p,
        json!({"op":"device.update","foreground":fg,"locked":false,"online":true,"eligible":true,"powerSaving":false,"charging":true,"metered":false,"notificationPermission":true,"minuteOfDay":600}),
    );
}
fn start(p: &mut PolicyStore, fg: bool) {
    device(p, fg);
    scope(p, A, U, 7, if fg { 1 } else { 0 });
}
fn get(p: &mut PolicyStore, s: &str) -> Value {
    if s.is_empty() {
        ui(p, json!({"op":"policy.get","scope":"global"}))
    } else {
        ui(p, json!({"op":"policy.get","scope":"server","serverId":s}))
    }
}
fn set(p: &mut PolicyStore, s: &str, patch: Value) -> Value {
    let rev = get(p, s)["revision"].clone();
    let mut r = json!({"op":"policy.set","scope":"global","expectedRevision":rev,"patch":patch});
    if !s.is_empty() {
        r["scope"] = json!("server");
        r["serverId"] = json!(s);
    }
    ui(p, r)
}
fn ev(p: &mut PolicyStore, e: &str, fields: Value) -> Value {
    let mut r = fields;
    r["event"] = json!(e);
    native(p, "work.event", r)
}
#[test]
fn narrator_follow_defaults_on_without_granting_background_execution() {
    let (_dir, mut p) = rig();
    n(
        &mut p,
        json!({"op":"device.update","foreground":true,"locked":false,"online":true}),
    );
    scope(&mut p, A, U, 7, 0);
    assert!(p.foreground_narrator_work(A));
    assert!(!p.allowed(A, "messages"));
    n(&mut p, json!({"op":"device.update","powerSaving":true}));
    assert!(!p.foreground_narrator_work(A));
    n(&mut p, json!({"op":"device.update","powerSaving":false}));
    assert!(p.foreground_narrator_work(A));
    let defaults = get(&mut p, A);
    assert_eq!(defaults["settings"]["autoFollowActive"]["value"], true);
    let unread = &defaults["settings"]["autoFollowUnread"];
    assert_eq!(unread["value"], true);
    assert_eq!(unread["supported"], true);
    assert_eq!(unread["category"], "sync");
    assert_eq!(unread["advanced"], false);
    set(&mut p, "", json!({"autoFollowUnread": false}));
    set(&mut p, A, json!({"autoFollowUnread": true}));
    assert_eq!(
        get(&mut p, A)["settings"]["autoFollowUnread"]["value"],
        true
    );
    assert_eq!(
        get(&mut p, B)["settings"]["autoFollowUnread"]["value"],
        false
    );
    set(&mut p, A, json!({"autoFollowUnread": null}));
    assert_eq!(
        get(&mut p, A)["settings"]["autoFollowUnread"]["source"],
        "global"
    );
    assert!(!p.allowed(A, "messages"));
    set(&mut p, A, json!({"autoFollowActive":false}));
    assert_eq!(
        get(&mut p, A)["settings"]["autoFollowActive"]["value"],
        false
    );
    assert_eq!(
        get(&mut p, B)["settings"]["autoFollowActive"]["value"],
        true
    );
    set(&mut p, "", json!({"pauseAll":true}));
    assert!(!p.foreground_narrator_work(A));
    assert!(!p.allowed(A, "messages"));
}

#[test]
fn desktop_lifetime_and_server_preferences_have_independent_scopes() {
    let (_dir, mut p) = rig();
    let settings = &get(&mut p, "")["settings"];
    assert_eq!(settings["keepRunningOnClose"]["value"], false);
    assert_eq!(settings["askOnClose"]["value"], true);
    assert_eq!(settings["openMode"]["value"], "tab");
    assert_eq!(settings["background"]["value"], false);
    set(
        &mut p,
        "",
        json!({"keepRunningOnClose":true,"soundVolumeChat":60}),
    );
    set(&mut p, A, json!({"openMode":"window","soundVolumeChat":60}));
    set(&mut p, "", json!({"soundVolumeChat":30}));
    let a = get(&mut p, A);
    assert_eq!(a["settings"]["soundVolumeChat"]["source"], "server");
    assert_eq!(a["settings"]["soundVolumeChat"]["value"], 60);
    assert_eq!(get(&mut p, B)["settings"]["soundVolumeChat"]["value"], 30);
    assert_eq!(
        set(&mut p, A, json!({"soundVolumeChat":null}))["settings"]["soundVolumeChat"]["value"],
        30
    );
    let rev = get(&mut p, A)["revision"].clone();
    assert!(p.dispatch(&json!({"op":"policy.set","scope":"server","serverId":A,"expectedRevision":rev,"patch":{"keepRunningOnClose":false}})).is_err());
    assert_eq!(get(&mut p, A)["settings"]["background"]["value"], false);
}

#[test]
fn web_loading_preferences_are_opt_in_and_device_only() {
    let (dir, mut p) = rig();
    set(&mut p, "", json!({"pauseAll":true})); // A database saved before these preferences existed.
    let before = get(&mut p, "");
    let rows = &before["settings"];
    assert_eq!(rows["preloadWebPage"]["value"], false);
    assert_eq!(rows["backgroundWebRendering"]["value"], "off");
    assert_eq!(
        rows["backgroundWebRendering"]["choices"],
        json!(["off", "current", "all"])
    );
    for key in ["preloadWebPage", "backgroundWebRendering"] {
        assert_eq!(rows[key]["scope"], "globalOnly");
        assert_eq!(rows[key]["source"], "builtin");
        assert_eq!(get(&mut p, A)["settings"][key]["scope"], "globalOnly");
    }
    for patch in [
        json!({"preloadWebPage":true}),
        json!({"backgroundWebRendering":"current"}),
    ] {
        assert!(p
            .dispatch(&json!({"op":"policy.set","scope":"server","serverId":A,
            "expectedRevision":before["revision"],"patch":patch}))
            .is_err());
    }
    for patch in [
        json!({"preloadWebPage":"true"}),
        json!({"backgroundWebRendering":"connected"}),
    ] {
        assert!(p
            .dispatch(&json!({"op":"policy.set","scope":"global",
            "expectedRevision":before["revision"],"patch":patch}))
            .is_err());
    }
    assert_eq!(get(&mut p, ""), before);

    let current = set(
        &mut p,
        "",
        json!({"preloadWebPage":true,"backgroundWebRendering":"current"}),
    );
    assert_eq!(
        current["settings"]["backgroundWebRendering"]["value"],
        "current"
    );
    for key in ["background", "notifyDone", "sound"] {
        assert_eq!(current["settings"][key], rows[key]);
    }
    assert!(p
        .dispatch(&json!({"op":"policy.set","scope":"global",
        "expectedRevision":before["revision"],"patch":{"backgroundWebRendering":"off"}}))
        .is_err());
    set(&mut p, "", json!({"backgroundWebRendering":"all"}));
    drop(p);
    let mut p = PolicyStore::open(dir.path()).unwrap();
    let reopened = get(&mut p, "");
    assert_eq!(reopened["settings"]["preloadWebPage"]["value"], true);
    assert_eq!(
        reopened["settings"]["backgroundWebRendering"]["value"],
        "all"
    );
    let reset = ui(
        &mut p,
        json!({"op":"policy.reset","scope":"global","expectedRevision":reopened["revision"]}),
    );
    assert_eq!(reset["settings"]["preloadWebPage"]["value"], false);
    assert_eq!(reset["settings"]["backgroundWebRendering"]["value"], "off");
}
#[test]
fn global_shortcut_edits_cannot_silently_break_an_instance_binding() {
    let (_dir, mut p) = rig();
    set(&mut p, A, json!({"keySave":"Ctrl+G"}));
    let old = get(&mut p, "");
    let err=p.dispatch(&json!({"op":"policy.set","scope":"global","expectedRevision":old["revision"],"patch":{"keyDownloads":"Ctrl+G","askOnClose":false}}));
    assert!(err.is_err());
    assert_eq!(get(&mut p, ""), old);
    set(&mut p, A, json!({"keySave":""}));
    assert_eq!(
        set(&mut p, "", json!({"keyDownloads":"Ctrl+G"}))["settings"]["keyDownloads"]["value"],
        "Ctrl+G"
    );
}
fn caps(p: &mut PolicyStore, d: Value) {
    ev(p, "capabilities", json!({"domains":d}));
}
fn poll(p: &mut PolicyStore) -> Vec<Value> {
    native(p, "work.poll", json!({}))["jobs"]
        .as_array()
        .unwrap()
        .clone()
}
fn job(j: &[Value], k: &str) -> String {
    j.iter().find(|v| v["kind"] == k).unwrap()["jobId"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn interest(
    p: &mut PolicyStore,
    k: &str,
    t: &str,
    device: Option<&str>,
    on: bool,
) -> Result<Value, String> {
    let mut r = json!({"op":"policy.interest","serverId":A,"authEpoch":7,"kind":k,"targetId":t,"enabled":on});
    if let Some(d) = device {
        r["deviceId"] = json!(d);
    }
    p.dispatch(&r)
}
fn wait_event(b: &str) -> Value {
    json!({"kind":"waiting","detail":"permission","businessId":b,"targetId":"private-narrator-90413","source":"inbox","belongsToMe":true,"resolved":false,"visible":false})
}
fn aid(v: &Value) -> &str {
    v["actionId"].as_str().unwrap()
}
fn view(p: &mut PolicyStore, a: &str) -> Value {
    ui(p, json!({"op":"inbox.view","actionId":a}))
}
fn detail(p: &mut PolicyStore, a: &str, b: &str, verb: &str) -> Value {
    let ch = view(p, a);
    native(
        p,
        "inbox.revalidate",
        json!({"actionId":a,"challengeId":ch["challengeId"],"kind":"waiting","detail":"permission","businessId":b,"targetId":"private-narrator-90413","verb":verb,"belongsToMe":true,"accessible":true,"pending":true,"canAct":true}),
    )
}
fn confirm(p: &mut PolicyStore, ch: &Value, b: &str) -> Value {
    native(
        p,
        "inbox.confirm",
        json!({"confirmationId":ch["confirmationId"],"confirmed":true,"accessible":true,"canAct":true,"pending":true,"businessId":b,"targetId":"private-narrator-90413"}),
    )
}

#[test]
fn removal_is_separate_from_logout_and_keeps_other_sites_and_old_epoch_fence() {
    let (dir, mut p) = rig();
    let marker = dir.path().join("web-storage-marker");
    std::fs::write(&marker, b"site-owned").unwrap();
    start(&mut p, true);
    scope(&mut p, B, U, 7, 1);
    set(&mut p, A, json!({"chat":true}));
    set(&mut p, B, json!({"git":true}));
    assert!(p.verified_scope(A, 7, U));
    assert!(p.forget_server(A).is_err());
    n(
        &mut p,
        json!({"op":"device.revoke","serverId":A,"authEpoch":7}),
    );
    assert!(!p.verified_scope(A, 7, U));
    let before = get(&mut p, A);
    assert_eq!(before["settings"]["chat"]["override"], true);
    assert_eq!(before["resetKeys"], json!(["chat"]));
    p.forget_server(A).unwrap();
    let after = get(&mut p, A);
    assert_eq!(
        after["revision"].as_u64().unwrap(),
        before["revision"].as_u64().unwrap() + 1
    );
    assert!(after["settings"]["chat"]["override"].is_null());
    p.forget_server(A).unwrap();
    assert_eq!(get(&mut p, B)["revision"], after["revision"]);
    assert_eq!(get(&mut p, B)["settings"]["git"]["override"], true);
    assert!(p.verified_scope(B, 7, U));
    assert!(!p.verified_scope(A, 7, U));
    assert_eq!(std::fs::read(&marker).unwrap(), b"site-owned");
    assert!(p.dispatch_native(&json!({"op":"device.scope","serverId":A,"selected":true,"visiblePanes":1,"verified":true,"userId":U,"authEpoch":7})).is_err());
    scope(&mut p, A, "replacement", 8, 1);
    assert!(p.verified_scope(A, 8, "replacement"));
}
#[test]
fn settings_schema_reports_the_same_limits_as_the_scheduler() {
    let (_d, mut p) = rig();
    start(&mut p, false);
    set(
        &mut p,
        "",
        json!({"publicBudgetMiB":0,"messageBudgetMiB":40}),
    );
    let v = set(
        &mut p,
        A,
        json!({"background":true,"git":true,"gitLimit":0,"prefetch":true,"accelerate":false}),
    );
    let rows = &v["settings"];
    assert_eq!(rows["git"]["type"], "boolean");
    assert_eq!(rows["messageBudgetMiB"]["max"], 40);
    assert_eq!(rows["theme"]["choices"], json!(["system", "light", "dark"]));
    for (domain, why) in [
        ("git", "gitLimitZero"),
        ("prefetch", "accelerationOff"),
        ("prefetch", "publicBudgetZero"),
    ] {
        assert_eq!(rows[domain]["active"], false);
        assert!(!p.allowed(A, domain));
        assert!(rows[domain]["blockedReasons"]
            .as_array()
            .unwrap()
            .contains(&json!(why)));
    }
}
#[test]
fn one_scope_cannot_consume_another_scopes_notification_or_receipt() {
    let (_d, mut p) = rig();
    start(&mut p, true);
    set(&mut p, "", json!({"systemNotifications":true}));
    scope(&mut p, B, U, 7, 1);
    set(&mut p, A, json!({"allowApprove":true}));
    let a = aid(&native(&mut p, "inbox.ingest", wait_event("scope-check"))).to_owned();
    assert_eq!(
        n(
            &mut p,
            req(
                "inbox.presentable",
                B,
                U,
                7,
                json!({"actionId":a,"visible":true})
            )
        )["presentable"],
        false
    );
    assert_eq!(
        native(&mut p, "inbox.presentable", json!({"actionId":a}))["presentable"],
        true
    );
    let ch = view(&mut p, &a);
    let fields = json!({"actionId":a,"challengeId":ch["challengeId"],"kind":"waiting","detail":"permission","businessId":"scope-check","targetId":"private-narrator-90413","verb":"deny","belongsToMe":true,"accessible":true,"pending":true,"canAct":true});
    assert_eq!(
        n(&mut p, req("inbox.revalidate", B, U, 7, fields.clone()))["status"],
        "disabled"
    );
    let permit = native(&mut p, "inbox.revalidate", fields);
    let fields = json!({"confirmationId":permit["confirmationId"],"businessId":"scope-check","targetId":"private-narrator-90413","confirmed":true,"accessible":true,"canAct":true,"pending":true});
    assert_eq!(
        n(&mut p, req("inbox.confirm", B, U, 7, fields.clone()))["status"],
        "disabled"
    );
    let sent = native(&mut p, "inbox.confirm", fields);
    assert_eq!(sent["status"], "sendOnce");
    let fields = json!({"receiptId":sent["receiptId"],"outcome":"success"});
    assert_eq!(
        n(&mut p, req("inbox.receipt", B, U, 7, fields.clone()))["status"],
        "disabled"
    );
    assert_eq!(native(&mut p, "inbox.receipt", fields)["status"], "success");
}

#[test]
fn inheritance_explicit_off_reset_and_cold_start() {
    let (d, mut p) = rig();
    let pristine = get(&mut p, A);
    assert_eq!(pristine["settings"]["background"]["value"], false);
    assert_eq!(pristine["settings"]["status"]["value"], true);
    set(
        &mut p,
        "",
        json!({"background":true,"messages":true,"restoreSelected":true}),
    );
    set(&mut p, A, json!({"messages":false}));
    assert_eq!(get(&mut p, A)["settings"]["messages"]["source"], "server");
    assert_eq!(get(&mut p, B)["settings"]["messages"]["value"], true);
    set(&mut p, "", json!({"messages":false}));
    set(&mut p, "", json!({"messages":true}));
    assert_eq!(get(&mut p, A)["settings"]["messages"]["value"], false);
    drop(p);
    let mut p = PolicyStore::open(d.path()).unwrap();
    assert_eq!(get(&mut p, A)["settings"]["messages"]["override"], false);
    assert_eq!(
        n(&mut p, json!({"op":"device.state"}))["servers"],
        json!({})
    );
    assert!(!p.allowed(B, "status"));
    let v = set(&mut p, A, json!({"messages":null}));
    assert_eq!(v["settings"]["messages"]["source"], "global");
    assert!(v["settings"]["messages"]["override"].is_null());
    set(&mut p, "", json!({"messages":false}));
    assert_eq!(get(&mut p, A)["settings"]["messages"]["value"], false);
    start(&mut p, true);
    interest(&mut p, "mute", "private-narrator-90413", None, true).unwrap();
    let rev = set(&mut p, A, json!({"notifyChat":false}))["revision"].clone();
    ui(
        &mut p,
        json!({"op":"policy.reset","scope":"server","serverId":A,"expectedRevision":rev}),
    );
    assert_eq!(get(&mut p, A)["settings"]["notifyChat"]["value"], true);
    assert_eq!(
        native(&mut p, "inbox.ingest", wait_event("id-1"))["notify"],
        false
    );
}
#[test]
fn scopes_atomic_validation_and_hard_ceilings() {
    let (_d, mut p) = rig();
    for patch in [
        json!({"background":true,"pauseAll":false}),
        json!({"quietStart":42}),
        json!({"chat":"on"}),
        json!({"gitIntervalSeconds":299}),
        json!({"rememberPassword":true}),
        json!({"privateBudgetMiB":1}),
        json!({"protoHint":{}}),
    ] {
        assert!(p.dispatch(&json!({"op":"policy.set","scope":"server","serverId":A,"expectedRevision":0,"patch":patch})).is_err());
    }
    assert_eq!(get(&mut p, A)["revision"], 0);
    assert!(p
        .dispatch(&json!({"op":"policy.get","scope":"account","serverId":A}))
        .is_err());
    assert!(p
        .dispatch(&json!({"op":"policy.get","scope":"server","serverId":A,"userId":U}))
        .is_err());
    assert!(p.dispatch(&json!({"op":"policy.set","scope":"global","serverId":A,"expectedRevision":0,"patch":{"chat":true}})).is_err());
    set(&mut p, A, json!({"messageBudgetMiB":100}));
    let v = set(&mut p, "", json!({"privateBudgetMiB":48}));
    assert_eq!(v["settings"]["messageBudgetMiB"]["value"], 48);
    let v = get(&mut p, A);
    assert_eq!(v["settings"]["messageBudgetMiB"]["value"], 48);
    assert_eq!(v["settings"]["messageBudgetMiB"]["override"], 100);
    assert!(v["settings"]["messageBudgetMiB"]["blockedReasons"]
        .as_array()
        .unwrap()
        .contains(&json!("globalCeiling")));
    set(&mut p, "", json!({"offlineLeaseMinutes":4}));
    let rev = get(&mut p, A)["revision"].clone();
    assert!(p.dispatch(&json!({"op":"policy.set","scope":"server","serverId":A,"expectedRevision":rev,"patch":{"offlineLeaseMinutes":5}})).is_err());
}
#[test]
fn independent_writers_compare_and_swap_not_last_writer_wins() {
    let (d, mut p) = rig();
    let barrier = Arc::new(Barrier::new(3));
    let mut threads = vec![];
    for s in [A, B] {
        let dir = d.path().to_owned();
        let b = barrier.clone();
        threads.push(std::thread::spawn(move||{let mut p=PolicyStore::open(&dir).unwrap();b.wait();p.dispatch(&json!({"op":"policy.set","scope":"server","serverId":s,"expectedRevision":0,"patch":{"background":true}}))}));
    }
    barrier.wait();
    let r: Vec<_> = threads.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(r.iter().filter(|v| v.is_ok()).count(), 1);
    assert_eq!(
        r.iter()
            .filter(|v| v.as_ref().err().map(String::as_str) == Some("revisionConflict"))
            .count(),
        1
    );
    assert_eq!(get(&mut p, A)["revision"], 1);
}
#[test]
fn unknown_database_fails_closed_and_does_not_touch_web_profile() {
    let d = TempDir::new().unwrap();
    let path = d.path().join("connector-policy.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE newer(marker TEXT);INSERT INTO newer VALUES('unchanged');PRAGMA user_version=99;").unwrap();
    drop(db);
    assert!(PolicyStore::open(d.path()).is_err());
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("SELECT marker FROM newer", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "unchanged"
    );
}
#[test]
fn device_hard_gates_do_not_select_or_destroy_web_session() {
    let (_d, mut p) = rig();
    start(&mut p, true);
    set(&mut p, A, json!({"chat":true}));
    assert!(!p.allowed(A, "chat"));
    assert_eq!(
        n(&mut p, json!({"op":"device.state"}))["servers"][A]["foregroundAllowed"],
        true
    );
    set(
        &mut p,
        "",
        json!({"unmeteredOnly":true,"chargingOnly":true}),
    );
    set(&mut p, A, json!({"background":true}));
    assert!(p.allowed(A, "chat"));
    assert!(!p.allowed(B, "status"));
    for (k, bad, good, reason) in [
        ("metered", true, false, "metered"),
        ("charging", false, true, "notCharging"),
        ("powerSaving", true, false, "powerSaving"),
        ("eligible", false, true, "ineligible"),
    ] {
        let mut d = json!({"op":"device.update"});
        d[k] = json!(bad);
        let v = n(&mut p, d.clone());
        assert!(!p.allowed(A, "chat"));
        assert!(v["servers"][A]["blockedReasons"]
            .as_array()
            .unwrap()
            .contains(&json!(reason)));
        assert_eq!(v["servers"][A]["foregroundAllowed"], true);
        d[k] = json!(good);
        n(&mut p, d);
        assert!(p.allowed(A, "chat"));
    }
    set(&mut p, "", json!({"pauseAll":true}));
    assert!(!p.allowed(A, "chat"));
    set(&mut p, "", json!({"pauseAll":false}));
    assert!(p.allowed(A, "chat"));
    assert!(!p.allowed(B, "chat"));
    let v = n(&mut p, json!({"op":"device.update","locked":true}));
    assert_eq!(v["servers"][A]["needsRevalidation"], true);
    n(&mut p, json!({"op":"device.update","locked":false}));
    assert!(!p.allowed(A, "chat"));
    scope(&mut p, A, U, 7, 0);
    assert!(p.allowed(A, "chat"));
    n(
        &mut p,
        json!({"op":"device.scope","serverId":A,"selected":false,"visiblePanes":0}),
    );
    assert!(!p.allowed(A, "chat"));
    assert_eq!(get(&mut p, A)["settings"]["background"]["override"], true);
    scope(&mut p, A, U, 7, 1);
    assert!(p.allowed(A, "chat"));
}
#[test]
fn work_is_pull_only_cancellable_and_domain_specific() {
    let (_d, mut p) = rig();
    start(&mut p, false);
    caps(&mut p, json!(["status", "chat", "messages", "review"]));
    ev(&mut p, "connected", json!({}));
    assert!(poll(&mut p).is_empty());
    set(&mut p, A, json!({"background":true,"chat":true}));
    assert!(poll(&mut p).is_empty());
    ev(&mut p, "connected", json!({}));
    ev(&mut p, "attentionChanged", json!({}));
    let j = poll(&mut p);
    assert_eq!(j.len(), 2);
    let c = job(&j, "chatUnread");
    let h = job(&j, "inboxCounts");
    let ca = p.lease(&c).unwrap();
    let st = p.lease(&h).unwrap();
    let actual = Arc::new(AtomicUsize::new(0));
    let f = actual.clone();
    ca.on_cancel(move || {
        f.fetch_add(1, Ordering::SeqCst);
    });
    let v = set(&mut p, A, json!({"chat":false}));
    assert!(v["cancelled"].as_array().unwrap().contains(&json!(c)));
    assert_eq!(actual.load(Ordering::SeqCst), 1);
    assert!(ca.is_cancelled());
    assert!(!st.is_cancelled());
    let f = actual.clone();
    ca.on_cancel(move || {
        f.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(actual.load(Ordering::SeqCst), 2);
    let v = set(&mut p, "", json!({"pauseAll":true}));
    assert!(v["cancelled"].as_array().unwrap().contains(&json!(h)));
    assert!(st.is_cancelled());
    assert!(p
        .dispatch_native(&req("work.finish", A, U, 7, json!({"jobId":c})))
        .is_err());
    for _ in 0..20 {
        ev(&mut p, "reconnected", json!({}));
        assert!(poll(&mut p).is_empty());
    }
}
#[test]
fn scope_replacement_and_shutdown_cancel_actual_transport_hook() {
    let (d, mut p) = rig();
    start(&mut p, false);
    set(&mut p, A, json!({"background":true}));
    caps(&mut p, json!(["status"]));
    ev(&mut p, "attentionChanged", json!({}));
    let key = job(&poll(&mut p), "inboxCounts");
    let l = p.lease(&key).unwrap();
    scope(&mut p, A, U, 8, 0);
    assert!(l.is_cancelled());
    assert!(p
        .dispatch_native(&req("work.poll", A, U, 7, json!({})))
        .is_err());
    let mut other = PolicyStore::open(d.path()).unwrap();
    n(
        &mut other,
        json!({"op":"device.revoke","serverId":A,"authEpoch":8}),
    );
    assert!(!p.allowed(A, "status"));
    assert!(p
        .dispatch_native(&req("work.poll", A, U, 8, json!({})))
        .is_err());
    assert!(p.dispatch_native(&json!({"op":"device.scope","serverId":A,"selected":true,"visiblePanes":1,"verified":true,"userId":U,"authEpoch":8})).is_err());
}
#[test]
fn domain_limits_capabilities_pins_and_persistent_cadence() {
    let (d, mut p) = rig();
    start(&mut p, false);
    set(
        &mut p,
        A,
        json!({"background":true,"git":true,"tasks":true,"review":true}),
    );
    assert!(poll(&mut p).is_empty());
    caps(&mut p, json!(["git", "tasks", "review"]));
    for w in ["w-one", "w-two", "w-three"] {
        interest(&mut p, "pinGit", w, Some("d1"), true).unwrap();
        ev(
            &mut p,
            "gitWorkspace",
            json!({"deviceId":"d1","targetId":w}),
        );
    }
    assert!(interest(&mut p, "pinGit", "w-four", Some("d1"), true).is_err());
    ev(
        &mut p,
        "gitWorkspace",
        json!({"deviceId":"other","targetId":"w-one"}),
    );
    let j = poll(&mut p);
    assert_eq!(j.len(), 2);
    let g = job(&j, "gitStatus");
    let t = job(&j, "taskSummary");
    assert_eq!(
        j.iter().find(|r| r["jobId"] == g).unwrap()["deviceId"],
        "d1"
    );
    native(&mut p, "work.summary", json!({"jobId":g,"state":"unknown"}));
    native(
        &mut p,
        "work.summary",
        json!({"jobId":t,"state":"truncated","lastResult":"failed"}),
    );
    assert!(poll(&mut p).is_empty());
    ev(&mut p, "reviewChanged", json!({}));
    let v = job(&poll(&mut p), "ownReviewQueue");
    native(&mut p, "work.summary", json!({"jobId":v,"state":"denied"}));
    let sums = native(&mut p, "work.inspect", json!({}));
    assert_eq!(sums["summaries"]["taskSummary"]["lowerBound"], true);
    assert!(sums["summaries"]["ownReviewQueue"]
        .get("reviewCount")
        .is_none());
    drop(p);
    let mut p = PolicyStore::open(d.path()).unwrap();
    start(&mut p, false);
    caps(&mut p, json!(["git", "tasks"]));
    ev(
        &mut p,
        "gitWorkspace",
        json!({"deviceId":"d1","targetId":"w-one"}),
    );
    assert!(poll(&mut p).is_empty());
}
#[test]
fn outline_requires_real_pane_and_closing_only_that_page_aborts() {
    let (_d, mut p) = rig();
    start(&mut p, true);
    caps(&mut p, json!(["outline"]));
    ev(&mut p, "outlineVisible", json!({"targetId":"page-a"}));
    let j = job(&poll(&mut p), "visibleOutline");
    let l = p.lease(&j).unwrap();
    ev(&mut p, "outlineClosed", json!({"targetId":"page-b"}));
    assert!(!l.is_cancelled());
    ev(&mut p, "outlineClosed", json!({"targetId":"page-a"}));
    assert!(l.is_cancelled());
    scope(&mut p, A, U, 7, 0);
    ev(&mut p, "outlineVisible", json!({"targetId":"page-a"}));
    assert!(poll(&mut p).is_empty());
}
fn room(p: &mut PolicyStore, room: &str) {
    ev(p, "chatRoom", json!({"targetId":room}));
}
fn page(
    p: &mut PolicyStore,
    rows: Value,
    next: Option<u64>,
    expected: Option<u64>,
    damaged: bool,
) -> Value {
    let j = poll(p);
    let id = job(&j, "chatPage");
    assert_eq!(j[0]["beforeSeq"], json!(expected));
    native(
        p,
        "work.chatPage",
        json!({"jobId":id,"rows":rows,"nextBeforeSeq":next,"invalidated":damaged}),
    )
}
#[test]
fn chat_deduplicates_tuple_and_only_follows_server_cursor_three_pages() {
    let (_d, mut p) = rig();
    start(&mut p, false);
    set(&mut p, A, json!({"background":true,"chat":true}));
    caps(&mut p, json!(["chat"]));
    room(&mut p, "x");
    let r = page(
        &mut p,
        json!([{"seq":10,"id":"ten"},{"seq":10,"id":"ten"}]),
        Some(10),
        None,
        false,
    );
    assert_eq!(r["added"].as_array().unwrap().len(), 1);
    assert_eq!(r["moreScheduled"], false);
    room(&mut p, "x");
    let r = page(
        &mut p,
        json!([{"seq":90,"id":"a"},{"seq":90,"id":"b"}]),
        Some(85),
        None,
        false,
    );
    assert_eq!(r["added"].as_array().unwrap().len(), 2);
    assert_eq!(r["moreScheduled"], true);
    let r = page(
        &mut p,
        json!([{"seq":75,"id":"c"}]),
        Some(72),
        Some(85),
        false,
    );
    assert_eq!(r["moreScheduled"], true);
    let r = page(
        &mut p,
        json!([{"seq":55,"id":"d"}]),
        Some(50),
        Some(72),
        false,
    );
    assert_eq!(r["pages"], 3);
    assert_eq!(r["needsRebuild"], true);
    assert!(poll(&mut p).is_empty());
    room(&mut p, "y");
    let r = page(&mut p, json!([{"seq":10,"id":"ten"}]), None, None, false);
    assert_eq!(r["added"].as_array().unwrap().len(), 1);
    room(&mut p, "y");
    let r = page(&mut p, json!([{"seq":10,"id":"ten"}]), None, None, true);
    assert_eq!(r["added"], json!([]));
    assert_eq!(r["needsRebuild"], true);
}
#[test]
fn three_delivery_sources_claim_once_scope_and_epoch_do_not_leak() {
    let (d, mut p) = rig();
    start(&mut p, true);
    set(&mut p, "", json!({"systemNotifications":true}));
    scope(&mut p, B, U, 7, 1);
    let b = "private-business-7373";
    let first = native(&mut p, "inbox.ingest", wait_event(b));
    let a = aid(&first).to_owned();
    assert_eq!(a.len(), 32);
    assert!(a
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(first["notify"], true);
    for source in ["attention", "activity"] {
        let mut e = wait_event(b);
        e["source"] = json!(source);
        let v = native(&mut p, "inbox.ingest", e);
        assert_eq!(v["actionId"], a);
        assert_eq!(v["notify"], false);
    }
    let r = native(&mut p, "inbox.presentable", json!({"actionId":a}));
    assert_eq!(r["notification"], json!({"actionId":a}));
    assert_eq!(r["sound"], true);
    assert_eq!(
        native(&mut p, "inbox.presentable", json!({"actionId":a}))["presentable"],
        false
    );
    let other = n(&mut p, req("inbox.ingest", B, U, 7, wait_event(b)));
    assert_ne!(aid(&other), a);
    assert_ne!(
        aid(&native(
            &mut p,
            "inbox.ingest",
            wait_event("different-request")
        )),
        a
    );
    assert!(!format!("{}", ui(&mut p, json!({"op":"inbox.list","serverId":A}))).contains(b));
    drop(p);
    let disk = std::fs::read(d.path().join("connector-policy.sqlite3")).unwrap();
    for raw in [b, U, "private-narrator-90413"] {
        assert!(!disk.windows(raw.len()).any(|w| w == raw.as_bytes()));
    }
    let mut p = PolicyStore::open(d.path()).unwrap();
    assert_eq!(view(&mut p, &a)["status"], "disabled");
    start(&mut p, true);
    assert_eq!(view(&mut p, &a)["status"], "revalidate");
    let mut candidate = json!({"actionId":a,"kind":"waiting","businessId":"another-business","targetId":"private-narrator-90413"});
    assert_eq!(
        native(&mut p, "inbox.match", candidate.clone())["matched"],
        false
    );
    candidate["businessId"] = json!(b);
    assert_eq!(native(&mut p, "inbox.match", candidate)["matched"], true);
    let replay = native(&mut p, "inbox.ingest", wait_event(b));
    assert_eq!(replay["notify"], false);
    scope(&mut p, A, U, 8, 1);
    assert_eq!(view(&mut p, &a)["status"], "disabled");
    let redelivered = n(&mut p, req("inbox.ingest", A, U, 8, wait_event(b)));
    assert_ne!(aid(&redelivered), a);
    assert_eq!(redelivered["notify"], false);
    assert_eq!(view(&mut p, &a)["status"], "disabled");
}
#[test]
fn no_os_permission_muted_visible_and_nonhuman_work_still_block_with_legacy_quiet() {
    let (_d, mut p) = rig();
    start(&mut p, true);
    set(&mut p, "", json!({"systemNotifications":true}));
    n(
        &mut p,
        json!({"op":"device.update","notificationPermission":false}),
    );
    let v = native(&mut p, "inbox.ingest", wait_event("no-os"));
    assert_eq!(v["notify"], false);
    let l = ui(&mut p, json!({"op":"inbox.list","serverId":A}));
    assert_eq!(l["items"].as_array().unwrap().len(), 1);
    n(
        &mut p,
        json!({"op":"device.update","notificationPermission":true,"minuteOfDay":23*60}),
    );
    set(&mut p, "", json!({"quietEnabled":true}));
    assert_eq!(
        native(
            &mut p,
            "inbox.ingest",
            wait_event("legacy-quiet-no-longer-blocks")
        )["notify"],
        true
    );
    n(&mut p, json!({"op":"device.update","minuteOfDay":8*60}));
    for (k, v) in [
        ("visible", json!(true)),
        ("backgroundTask", json!(true)),
        ("parked", json!(true)),
        ("resolved", json!(true)),
        ("detail", json!("reflection")),
    ] {
        let mut e = wait_event(k);
        e[k] = v;
        assert_eq!(native(&mut p, "inbox.ingest", e)["notify"], false);
    }
    let v = native(&mut p, "inbox.ingest", wait_event("mute-after-queue"));
    assert_eq!(v["notify"], true);
    interest(&mut p, "mute", "private-narrator-90413", None, true).unwrap();
    assert_eq!(
        native(&mut p, "inbox.presentable", json!({"actionId":aid(&v)}))["presentable"],
        false
    );
    interest(&mut p, "mute", "private-narrator-90413", None, false).unwrap();
    let v = native(&mut p, "inbox.ingest", wait_event("target-became-visible"));
    assert_eq!(
        native(
            &mut p,
            "inbox.presentable",
            json!({"actionId":aid(&v),"visible":true})
        )["presentable"],
        false
    );
    let mut e = wait_event("no-os");
    e["belongsToMe"] = json!(false);
    let v = native(&mut p, "inbox.ingest", e);
    assert!(v["withdraw"].is_string());
    n(&mut p, json!({"op":"device.update","locked":true}));
    assert_eq!(
        ui(&mut p, json!({"op":"inbox.list","serverId":A}))["items"],
        json!([])
    );
}
#[test]
fn action_requires_fresh_target_native_confirmation_and_no_write_replay() {
    let (d, mut p) = rig();
    start(&mut p, true);
    let a = aid(&native(&mut p, "inbox.ingest", wait_event("approve-a"))).to_owned();
    assert_eq!(
        detail(&mut p, &a, "approve-a", "approve")["status"],
        "disabled"
    );
    assert_eq!(
        detail(&mut p, &a, "wrong-target", "deny")["status"],
        "disabled"
    );
    set(&mut p, A, json!({"allowApprove":true}));
    let ch = detail(&mut p, &a, "approve-a", "approve");
    assert_eq!(ch["status"], "confirm");
    set(&mut p, A, json!({"allowApprove":false}));
    assert_eq!(confirm(&mut p, &ch, "approve-a")["status"], "disabled");
    assert_eq!(
        detail(&mut p, &a, "approve-a", "deny")["status"],
        "disabled"
    );
    set(&mut p, A, json!({"allowApprove":true}));
    let ch = detail(&mut p, &a, "approve-a", "deny");
    let sent = confirm(&mut p, &ch, "approve-a");
    assert_eq!(sent["status"], "sendOnce");
    assert_eq!(confirm(&mut p, &ch, "approve-a")["status"], "disabled");
    let unknown = native(
        &mut p,
        "inbox.receipt",
        json!({"receiptId":sent["receiptId"],"outcome":"unknown"}),
    );
    assert_eq!(unknown["retry"], false);
    assert_eq!(
        detail(&mut p, &a, "approve-a", "deny")["status"],
        "disabled"
    );
    drop(p);
    let mut p = PolicyStore::open(d.path()).unwrap();
    start(&mut p, true);
    assert_eq!(
        detail(&mut p, &a, "approve-a", "deny")["status"],
        "disabled"
    );
    assert_eq!(detail(&mut p, &a, "approve-a", "view")["status"], "open");
    let l = ui(&mut p, json!({"op":"inbox.list","serverId":A}));
    assert_eq!(l["items"][0]["read"], true);
    assert_eq!(l["items"][0]["resolved"], false);
    assert_eq!(l["items"][0]["writeState"], "uncertain");
    let a = aid(&native(
        &mut p,
        "inbox.ingest",
        wait_event("permission-gone"),
    ))
    .to_owned();
    let ch = detail(&mut p, &a, "permission-gone", "deny");
    let sent = confirm(&mut p, &ch, "permission-gone");
    let r = native(
        &mut p,
        "inbox.receipt",
        json!({"receiptId":sent["receiptId"],"outcome":"gone"}),
    );
    assert_eq!(r["withdraw"], a);
    assert_eq!(view(&mut p, &a)["status"], "disabled");
}
#[test]
fn chat_business_watermark_is_distinct_from_notice_seen_and_presentation() {
    let (d, mut p) = rig();
    start(&mut p, true);
    let a=aid(&native(&mut p,"inbox.ingest",json!({"kind":"chat","detail":"chat","source":"chat","businessId":"chat-12","targetId":"room-1","belongsToMe":true,"resolved":false,"visible":false,"watermark":12}))).to_owned();
    let db = Connection::open(d.path().join("connector-policy.sqlite3")).unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM read_watermarks", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(count(), 0);
    native(&mut p, "inbox.presentable", json!({"actionId":a}));
    assert_eq!(count(), 0);
    let mut request = json!({"actionId":a,"kind":"chat","detail":"chat","businessId":"chat-12","targetId":"room-1","belongsToMe":true,"accessible":true,"pending":true,"canAct":true,"verb":"markRead","watermark":13});
    request["challengeId"] = view(&mut p, &a)["challengeId"].clone();
    assert_eq!(
        native(&mut p, "inbox.revalidate", request.clone())["status"],
        "disabled"
    );
    request["watermark"] = json!(12);
    request["challengeId"] = view(&mut p, &a)["challengeId"].clone();
    let permit = native(&mut p, "inbox.revalidate", request);
    let sent = native(
        &mut p,
        "inbox.confirm",
        json!({"confirmationId":permit["confirmationId"],"businessId":"chat-12","targetId":"room-1","confirmed":true,"accessible":true,"canAct":true,"pending":true,"watermark":12}),
    );
    assert_eq!(count(), 0);
    native(
        &mut p,
        "inbox.receipt",
        json!({"receiptId":sent["receiptId"],"outcome":"success"}),
    );
    assert_eq!(
        db.query_row("SELECT watermark FROM read_watermarks", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        12
    );
    let l = ui(&mut p, json!({"op":"inbox.list","serverId":A}));
    assert_eq!(l["items"][0]["resolved"], true);
    assert_eq!(l["items"][0]["read"], false);
}
#[test]
fn ui_cannot_forge_native_facts_actions_or_urls() {
    let (_d, mut p) = rig();
    for req in [
        json!({"op":"device.update","locked":false}),
        json!({"op":"device.scope","serverId":A,"selected":true,"verified":true}),
        json!({"op":"inbox.ingest"}),
        json!({"op":"inbox.confirm"}),
        json!({"op":"work.poll"}),
        json!({"op":"inbox.view","actionId":"12345"}),
        json!({"op":"inbox.view","actionId":"00000000000000000000000000000000","targetUrl":"https://invalid.test/"}),
    ] {
        assert!(p.dispatch(&req).is_err());
    }
    start(&mut p, true);
    let mut e = wait_event("raw");
    e["body"] = json!("must-not-store");
    assert!(p.dispatch_native(&req("inbox.ingest", A, U, 7, e)).is_err());
    let mut e = wait_event("plan");
    e["detail"] = json!("plan");
    let a = aid(&native(&mut p, "inbox.ingest", e)).to_owned();
    let ch = view(&mut p, &a);
    assert_eq!(
        native(
            &mut p,
            "inbox.revalidate",
            json!({"actionId":a,"challengeId":ch["challengeId"],"kind":"waiting","detail":"plan","businessId":"plan","targetId":"private-narrator-90413","verb":"deny","belongsToMe":true,"accessible":true,"pending":true,"canAct":true})
        )["status"],
        "disabled"
    );
    n(
        &mut p,
        json!({"op":"device.revoke","serverId":A,"authEpoch":7}),
    );
    scope(&mut p, A, "other-user", 8, 1);
    assert_eq!(view(&mut p, &a)["status"], "disabled");
}

#[test]
fn hidden_compatibility_settings_survive_reopen_and_selective_reset() {
    let (dir, mut p) = rig();
    let global = json!({"git":true,"tasks":true,"prefetch":true,"gitLimit":2,
        "gitIntervalSeconds":600,"taskIntervalSeconds":900,"publicBudgetMiB":256,"accelerate":false,
        "notifyDone":false,"notifyReview":false,"allowApprove":true,
        "soundVolumeDone":20,"soundToneDone":"bell","soundVolumeReview":30,"soundToneReview":"pulse"});
    set(&mut p, "", global.clone());
    set(&mut p, "", json!({"messages":false}));
    let server = json!({"git":false,"tasks":false,"prefetch":false,"gitLimit":1,
        "gitIntervalSeconds":1200,"taskIntervalSeconds":1800,"accelerate":true,
        "notifyDone":true,"notifyReview":true,"allowApprove":false,
        "soundVolumeDone":40,"soundToneDone":"pulse","soundVolumeReview":50,"soundToneReview":"chime"});
    set(&mut p, A, server.clone());
    set(&mut p, A, json!({"messages":false,"sound":false}));
    set(&mut p, B, json!({"messages":true}));
    drop(p);
    let mut p = PolicyStore::open(dir.path()).unwrap();
    let reset = set(&mut p, A, json!({"messages":null,"sound":null}));
    assert_eq!(reset["settings"]["messages"]["override"], Value::Null);
    assert_eq!(reset["settings"]["sound"]["override"], Value::Null);
    for (key, value) in server.as_object().unwrap() {
        assert_eq!(
            &reset["settings"][key]["override"], value,
            "hidden server setting {key}"
        );
    }
    set(&mut p, "", json!({"messages":null}));
    drop(p);
    let mut p = PolicyStore::open(dir.path()).unwrap();
    let device = get(&mut p, "");
    for (key, value) in global.as_object().unwrap() {
        assert_eq!(
            &device["settings"][key]["override"], value,
            "hidden device setting {key}"
        );
    }
    let other = get(&mut p, B);
    assert_eq!(other["settings"]["messages"]["override"], true);
    let local = get(&mut p, A);
    for (key, value) in server.as_object().unwrap() {
        assert_eq!(
            &local["settings"][key]["override"], value,
            "hidden server setting {key} after reopen"
        );
    }
}

#[test]
fn desktop_close_pair_is_atomic_device_only_and_revision_guarded() {
    let (_dir, mut p) = rig();
    for (ask, keep) in [(true, false), (false, false), (false, true)] {
        let old = get(&mut p, "");
        let saved = set(
            &mut p,
            "",
            json!({"askOnClose":ask,"keepRunningOnClose":keep}),
        );
        assert_eq!(
            saved["revision"].as_u64().unwrap(),
            old["revision"].as_u64().unwrap() + 1
        );
        assert_eq!(saved["settings"]["askOnClose"]["value"], ask);
        assert_eq!(saved["settings"]["keepRunningOnClose"]["value"], keep);
        // A write reply also carries schedule metadata; compare stable policy reads for rollback.
        let committed = get(&mut p, "");
        assert_eq!(committed["revision"], saved["revision"]);
        assert_eq!(committed["settings"], saved["settings"]);
        assert!(p
            .dispatch(
                &json!({"op":"policy.set","scope":"global","expectedRevision":old["revision"],
            "patch":{"askOnClose":!ask,"keepRunningOnClose":!keep}})
            )
            .is_err());
        assert_eq!(get(&mut p, ""), committed);
        assert!(p
            .dispatch(
                &json!({"op":"policy.set","scope":"global","expectedRevision":saved["revision"],
            "patch":{"askOnClose":!ask,"keepRunningOnClose":"invalid"}})
            )
            .is_err());
        assert_eq!(
            get(&mut p, ""),
            committed,
            "rejecting the second boolean rolls back the entire pair"
        );
        assert!(p.dispatch(&json!({"op":"policy.set","scope":"server","serverId":A,"expectedRevision":saved["revision"],
            "patch":{"askOnClose":!ask,"keepRunningOnClose":!keep}})).is_err());
        assert_eq!(get(&mut p, ""), committed);
    }
}

#[test]
fn legacy_quiet_values_survive_reopen_without_suppressing_alerts_or_sound() {
    let (dir, mut p) = rig();
    let legacy = json!({"quietEnabled":true,"quietStart":1320,"quietEnd":420});
    set(&mut p, "", legacy.clone());
    let revision = get(&mut p, "")["revision"].clone();
    drop(p);
    let mut p = PolicyStore::open(dir.path()).unwrap();
    let restored = get(&mut p, "");
    assert_eq!(
        restored["revision"], revision,
        "retirement must not migrate or erase values"
    );
    for (key, value) in legacy.as_object().unwrap() {
        assert_eq!(&restored["settings"][key]["override"], value);
    }
    n(
        &mut p,
        json!({"op":"device.update","foreground":true,"locked":false,"online":true,
        "eligible":true,"notificationPermission":true}),
    );
    scope(&mut p, A, U, 7, 1);
    set(&mut p, "", json!({"systemNotifications":true}));
    for (index, minute) in [None, Some(0), Some(420), Some(600), Some(1320), Some(1439)]
        .into_iter()
        .enumerate()
    {
        if let Some(minute) = minute {
            n(&mut p, json!({"op":"device.update","minuteOfDay":minute}));
        }
        let policy = get(&mut p, A);
        for key in ["sound", "notifyWaiting"] {
            assert_eq!(policy["settings"][key]["active"], true);
            assert!(!policy["settings"][key]["blockedReasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "quietHours"));
        }
        let event = native(
            &mut p,
            "inbox.ingest",
            wait_event(&format!("legacy-quiet-{index}")),
        );
        assert_eq!(
            event["notify"], true,
            "legacy clock values must not suppress a verified event"
        );
        let presented = native(&mut p, "inbox.presentable", json!({"actionId":aid(&event)}));
        assert_eq!(presented["presentable"], true);
        assert_eq!(presented["sound"], true);
    }
    let preserved = get(&mut p, "");
    for (key, value) in legacy.as_object().unwrap() {
        assert_eq!(&preserved["settings"][key]["override"], value);
    }
    n(
        &mut p,
        json!({"op":"device.update","notificationPermission":false}),
    );
    assert_eq!(
        native(
            &mut p,
            "inbox.ingest",
            wait_event("legacy-quiet-permission-denied")
        )["notify"],
        false
    );
    assert_eq!(get(&mut p, A)["settings"]["sound"]["active"], false);
}
