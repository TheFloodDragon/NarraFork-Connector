use connector_policy::PolicyStore;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

const SERVER: &str = "quick-server";
const USER: &str = "fixture-user";
const TARGET: &str = "fixture-narrator";
const BUSINESS: &str = "fixture-business";
const EPOCH: u64 = 7;

fn native(p: &mut PolicyStore, request: Value) -> Value {
    p.dispatch_native(&request).unwrap()
}
fn actor(op: &str) -> Value {
    json!({"op":op,"serverId":SERVER,"userId":USER,"authEpoch":EPOCH})
}
fn device(p: &mut PolicyStore, foreground: bool) {
    native(
        p,
        json!({"op":"device.update","foreground":foreground,"locked":false,"online":true,
        "notificationPermission":true,"powerSaving":false,"eligible":false,"metered":true,"charging":false}),
    );
}
fn scope(p: &mut PolicyStore, user: &str, epoch: u64, verified: bool) {
    native(
        p,
        json!({"op":"device.scope","serverId":SERVER,"selected":true,"visiblePanes":0,
        "userId":user,"authEpoch":epoch,"verified":verified}),
    );
}
fn set(p: &mut PolicyStore, global: bool, patch: Value) {
    let mut request = json!({"op":"policy.get","scope":if global {"global"} else {"server"}});
    if !global {
        request["serverId"] = json!(SERVER);
    }
    let revision = p.dispatch(&request).unwrap()["revision"].clone();
    request["op"] = json!("policy.set");
    request["expectedRevision"] = revision;
    request["patch"] = patch;
    p.dispatch(&request).unwrap();
}
fn fixture() -> (TempDir, PolicyStore) {
    let dir = TempDir::new().unwrap();
    let mut p = PolicyStore::open(dir.path()).unwrap();
    device(&mut p, true);
    scope(&mut p, USER, EPOCH, true);
    set(&mut p, true, json!({"systemNotifications":true}));
    set(
        &mut p,
        false,
        json!({"notifyServer":true,"notifyPlan":true,"notifyOutline":true,
        "quickPlan":true,"quickOutline":true}),
    );
    (dir, p)
}
fn ingest(p: &mut PolicyStore, detail: &str, resolved: bool) -> String {
    let mut request = actor("inbox.ingest");
    request.as_object_mut().unwrap().extend(json!({"kind":"waiting","detail":detail,"source":"attention",
        "businessId":BUSINESS,"targetId":TARGET,"belongsToMe":true,"resolved":resolved,"visible":false})
        .as_object().unwrap().clone());
    native(p, request)["actionId"].as_str().unwrap().to_owned()
}
fn present(p: &mut PolicyStore, aid: &str) {
    let mut request = actor("inbox.presentable");
    request["actionId"] = json!(aid);
    assert_eq!(native(p, request)["presentable"], true);
}
fn quick(p: &PolicyStore, aid: &str, verb: &str, claim: bool) -> Value {
    let mut request = actor(if claim {
        "inbox.quickClaim"
    } else {
        "inbox.quickEligible"
    });
    request["actionId"] = json!(aid);
    request["businessId"] = json!(BUSINESS);
    request["targetId"] = json!(TARGET);
    request["verb"] = json!(verb);
    if claim {
        request["expectedRevision"] = json!(p.policy_revision());
    }
    request
}
fn state(dir: &TempDir, aid: &str) -> (String, bool) {
    Connection::open(dir.path().join("connector-policy.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT write_state,presented FROM notices WHERE aid=?1",
            [aid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

#[test]
fn eligible_is_read_only_and_claim_requires_a_presented_notification() {
    let (dir, mut p) = fixture();
    let aid = ingest(&mut p, "outline", false);
    let request = quick(&p, &aid, "confirmOutline", false);
    let eligible = native(&mut p, request.clone());
    assert_eq!(
        eligible,
        json!({"allowed":true,"revision":p.policy_revision()})
    );
    assert_eq!(native(&mut p, request), eligible);
    assert_eq!(state(&dir, &aid), (String::new(), false));
    let request = quick(&p, &aid, "confirmOutline", true);
    assert_eq!(native(&mut p, request)["status"], "disabled");
    assert_eq!(state(&dir, &aid), (String::new(), false));
    present(&mut p, &aid);
    let request = quick(&p, &aid, "confirmOutline", true);
    let sent = native(&mut p, request.clone());
    assert_eq!(sent["status"], "sendOnce");
    let receipt = sent["receiptId"].as_str().unwrap();
    assert_eq!(receipt.len(), 32);
    assert!(receipt
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(sent.as_object().unwrap().len(), 2);
    assert_eq!(state(&dir, &aid), ("uncertain".into(), true));
    assert_eq!(native(&mut p, request)["status"], "disabled");
    let request = quick(&p, &aid, "confirmOutline", false);
    assert_eq!(native(&mut p, request)["allowed"], false);
}

#[test]
fn one_native_click_does_not_enable_background_or_manufacture_foreground() {
    let (_dir, mut p) = fixture();
    let aid = ingest(&mut p, "plan", false);
    present(&mut p, &aid);
    device(&mut p, false);
    scope(&mut p, USER, EPOCH, true);
    set(
        &mut p,
        true,
        json!({"pauseAll":true,"unmeteredOnly":true,"chargingOnly":true}),
    );
    assert_eq!(p.device_state(), (false, false, true));
    assert!(!p.allowed(SERVER, "status"));
    assert!(!p.feed_allowed(SERVER, "status"));
    let request = quick(&p, &aid, "approvePlan", false);
    assert_eq!(native(&mut p, request)["allowed"], true);
    let request = quick(&p, &aid, "approvePlan", true);
    assert_eq!(native(&mut p, request)["status"], "sendOnce");
    assert_eq!(p.device_state(), (false, false, true));
    assert!(!p.allowed(SERVER, "status"));
}

#[test]
fn only_matching_plan_or_outline_verbs_are_eligible() {
    for (detail, verb, allowed) in [
        ("outline", "confirmOutline", true),
        ("plan", "approvePlan", true),
        ("plan", "executeDraft", true),
        ("outline", "approvePlan", false),
        ("outline", "executeDraft", false),
        ("plan", "confirmOutline", false),
        ("permission", "approvePlan", false),
        ("permission", "approve", false),
        ("question", "confirmOutline", false),
        ("reflection", "approvePlan", false),
        ("plan", "delete", false),
    ] {
        let (_dir, mut p) = fixture();
        let aid = ingest(&mut p, detail, false);
        let request = quick(&p, &aid, verb, false);
        assert_eq!(
            native(&mut p, request)["allowed"],
            allowed,
            "{detail}/{verb}"
        );
    }
}

#[test]
fn notification_and_quick_switches_are_independent_and_revoked_before_claim() {
    for (global, patch) in [
        (true, json!({"systemNotifications":false})),
        (false, json!({"notifyServer":false})),
        (false, json!({"notifyOutline":false})),
        (false, json!({"quickOutline":false})),
    ] {
        let (dir, mut p) = fixture();
        let aid = ingest(&mut p, "outline", false);
        present(&mut p, &aid);
        let claim = quick(&p, &aid, "confirmOutline", true);
        set(&mut p, global, patch);
        let request = quick(&p, &aid, "confirmOutline", false);
        assert_eq!(native(&mut p, request)["allowed"], false);
        assert_eq!(native(&mut p, claim)["status"], "disabled");
        assert_eq!(state(&dir, &aid).0, "");
    }
    for patch in [json!({"notifyPlan":false}), json!({"quickPlan":false})] {
        let (_dir, mut p) = fixture();
        let aid = ingest(&mut p, "plan", false);
        present(&mut p, &aid);
        set(&mut p, false, patch);
        let request = quick(&p, &aid, "executeDraft", false);
        assert_eq!(native(&mut p, request)["allowed"], false);
    }
    let (_dir, mut p) = fixture();
    set(
        &mut p,
        false,
        json!({"notifyWaiting":false,"quickPlan":false}),
    );
    let aid = ingest(&mut p, "outline", false);
    let request = quick(&p, &aid, "confirmOutline", false);
    assert_eq!(native(&mut p, request)["allowed"], true);
}

#[test]
fn actor_target_and_revision_mismatches_never_claim_a_write() {
    let (dir, mut p) = fixture();
    let aid = ingest(&mut p, "outline", false);
    present(&mut p, &aid);
    for patch in [
        json!({"serverId":"other-server"}),
        json!({"userId":"other-user"}),
        json!({"authEpoch":8}),
        json!({"businessId":"other-business"}),
        json!({"targetId":"other-narrator"}),
        json!({"actionId":"0".repeat(32)}),
        json!({"expectedRevision":0}),
    ] {
        let mut request = quick(&p, &aid, "confirmOutline", true);
        request
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert_eq!(native(&mut p, request)["status"], "disabled");
        assert_eq!(state(&dir, &aid).0, "");
    }
    let mut other = PolicyStore::open(dir.path()).unwrap();
    set(&mut other, true, json!({"language":"en"}));
    let old = quick(&p, &aid, "confirmOutline", true);
    assert_eq!(native(&mut p, old)["status"], "disabled");
    let request = quick(&p, &aid, "confirmOutline", false);
    let eligible = native(&mut p, request);
    assert_eq!(eligible["revision"], p.policy_revision());
    assert_eq!(eligible["allowed"], true);
    assert_eq!(state(&dir, &aid).0, "");
}

#[test]
fn current_lock_network_permission_selection_and_proof_fail_closed() {
    for update in [
        json!({"locked":true}),
        json!({"online":false}),
        json!({"notificationPermission":false}),
    ] {
        let (dir, mut p) = fixture();
        let aid = ingest(&mut p, "plan", false);
        present(&mut p, &aid);
        let mut request = update;
        request["op"] = json!("device.update");
        native(&mut p, request);
        let request = quick(&p, &aid, "approvePlan", false);
        assert_eq!(native(&mut p, request)["allowed"], false);
        let request = quick(&p, &aid, "approvePlan", true);
        assert_eq!(native(&mut p, request)["status"], "disabled");
        assert_eq!(state(&dir, &aid).0, "");
    }
    for selected in [true, false] {
        let (_dir, mut p) = fixture();
        let aid = ingest(&mut p, "outline", false);
        native(
            &mut p,
            json!({"op":"device.scope","serverId":SERVER,"selected":selected,"visiblePanes":0,
            "userId":USER,"authEpoch":EPOCH,"verified":false}),
        );
        let request = quick(&p, &aid, "confirmOutline", false);
        assert_eq!(native(&mut p, request)["allowed"], false);
    }
}

#[test]
fn current_target_mute_is_checked_even_without_a_policy_revision_change() {
    let (dir, mut p) = fixture();
    let aid = ingest(&mut p, "outline", false);
    present(&mut p, &aid);
    let revision = p.policy_revision();
    let mut other = PolicyStore::open(dir.path()).unwrap();
    device(&mut other, false);
    scope(&mut other, USER, EPOCH, true);
    other.dispatch(&json!({"op":"policy.interest","serverId":SERVER,"authEpoch":EPOCH,"kind":"mute","targetId":TARGET,"enabled":true})).unwrap();
    assert_eq!(other.policy_revision(), revision);
    let request = quick(&p, &aid, "confirmOutline", false);
    assert_eq!(native(&mut p, request)["allowed"], false);
    let request = quick(&p, &aid, "confirmOutline", true);
    assert_eq!(native(&mut p, request)["status"], "disabled");
    assert_eq!(state(&dir, &aid).0, "");
}

#[test]
fn a_changed_account_or_epoch_cannot_reuse_old_notice_or_quick_consent() {
    for user in [USER, "different-user"] {
        let (_dir, mut p) = fixture();
        let aid = ingest(&mut p, "plan", false);
        present(&mut p, &aid);
        let old = quick(&p, &aid, "approvePlan", true);
        scope(&mut p, user, EPOCH + 1, true);
        assert_eq!(native(&mut p, old)["status"], "disabled");
        let mut current = quick(&p, &aid, "approvePlan", false);
        current["userId"] = json!(user);
        current["authEpoch"] = json!(EPOCH + 1);
        assert_eq!(native(&mut p, current)["allowed"], false);
    }
}

#[test]
fn quick_receipts_use_existing_outcomes_and_never_reenable_unknown_or_completed_writes() {
    for outcome in ["success", "handled", "gone", "denied", "unknown"] {
        let (dir, mut p) = fixture();
        let aid = ingest(&mut p, "plan", false);
        present(&mut p, &aid);
        let request = quick(&p, &aid, "executeDraft", true);
        let sent = native(&mut p, request);
        let mut receipt = actor("inbox.receipt");
        receipt["receiptId"] = sent["receiptId"].clone();
        receipt["outcome"] = json!(outcome);
        let result = native(&mut p, receipt.clone());
        assert_eq!(result["status"], outcome);
        assert_eq!(result["retry"], false);
        assert_eq!(native(&mut p, receipt)["status"], "disabled");
        let request = quick(&p, &aid, "executeDraft", true);
        assert_eq!(native(&mut p, request)["status"], "disabled");
        if outcome == "unknown" {
            assert_eq!(state(&dir, &aid).0, "uncertain");
        }
    }
}

#[test]
fn changed_receipt_keeps_the_local_notice_unresolved_but_prohibits_another_write() {
    let (dir, mut p) = fixture();
    let aid = ingest(&mut p, "plan", false);
    present(&mut p, &aid);
    let request = quick(&p, &aid, "approvePlan", true);
    let sent = native(&mut p, request);
    let mut receipt = actor("inbox.receipt");
    receipt["receiptId"] = sent["receiptId"].clone();
    receipt["outcome"] = json!("changed");
    let result = native(&mut p, receipt);
    assert_eq!(result["status"], "changed");
    assert_eq!(result["retry"], false);
    assert_eq!(result["withdraw"], aid);
    assert_eq!(state(&dir, &aid).0, "changed");
    let listed = p
        .dispatch(&json!({"op":"inbox.list","serverId":SERVER}))
        .unwrap();
    assert_eq!(listed["items"][0]["resolved"], false);
    assert_eq!(listed["items"][0]["writeState"], "changed");
    assert_eq!(
        p.dispatch(&json!({"op":"inbox.view","actionId":aid}))
            .unwrap()["status"],
        "revalidate"
    );
    assert_eq!(ingest(&mut p, "plan", false), aid);
    let request = quick(&p, &aid, "approvePlan", false);
    assert_eq!(native(&mut p, request)["allowed"], false);
    let request = quick(&p, &aid, "approvePlan", true);
    assert_eq!(native(&mut p, request)["status"], "disabled");
    drop(p);
    let mut p = PolicyStore::open(dir.path()).unwrap();
    device(&mut p, false);
    scope(&mut p, USER, EPOCH, true);
    let request = quick(&p, &aid, "approvePlan", true);
    assert_eq!(native(&mut p, request)["status"], "disabled");
    assert_eq!(state(&dir, &aid).0, "changed");
}

#[test]
fn resolved_notices_and_failed_storage_checks_never_become_quick_authority() {
    let (dir, mut p) = fixture();
    let resolved = ingest(&mut p, "outline", true);
    let request = quick(&p, &resolved, "confirmOutline", false);
    assert_eq!(native(&mut p, request)["allowed"], false);
    let request = quick(&p, &resolved, "confirmOutline", true);
    assert_eq!(native(&mut p, request)["status"], "disabled");
    let event = json!({"op":"inbox.ingest","serverId":SERVER,"userId":USER,"authEpoch":EPOCH,
        "kind":"waiting","detail":"outline","source":"attention","businessId":"other-business",
        "targetId":TARGET,"belongsToMe":true,"resolved":false,"visible":false});
    let aid = native(&mut p, event)["actionId"]
        .as_str()
        .unwrap()
        .to_owned();
    present(&mut p, &aid);
    let db = Connection::open(dir.path().join("connector-policy.sqlite3")).unwrap();
    db.execute_batch("DROP TABLE interests;").unwrap();
    assert!(!p.notification_allowed(SERVER, "waiting", "outline", TARGET));
    for claim in [true, false] {
        let mut request = quick(&p, &aid, "confirmOutline", claim);
        request["businessId"] = json!("other-business");
        let result = native(&mut p, request);
        assert_eq!(
            if claim {
                result["status"] == "disabled"
            } else {
                result["allowed"] == false
            },
            true
        );
        assert_eq!(state(&dir, &aid).0, "");
    }
    db.execute_batch("DROP TABLE config_meta;").unwrap();
    for claim in [true, false] {
        let request = quick(&p, &aid, "confirmOutline", claim);
        let result = native(&mut p, request);
        assert_eq!(
            if claim {
                result["status"] == "disabled"
            } else {
                result["allowed"] == false
            },
            true
        );
        assert_eq!(state(&dir, &aid).0, "");
    }
}

#[test]
fn reopening_an_uncertain_write_never_restores_a_request_or_receipt() {
    let (dir, mut p) = fixture();
    let aid = ingest(&mut p, "outline", false);
    present(&mut p, &aid);
    let request = quick(&p, &aid, "confirmOutline", true);
    let sent = native(&mut p, request);
    drop(p);
    let mut p = PolicyStore::open(dir.path()).unwrap();
    device(&mut p, false);
    scope(&mut p, USER, EPOCH, true);
    let request = quick(&p, &aid, "confirmOutline", true);
    assert_eq!(native(&mut p, request)["status"], "disabled");
    let mut receipt = actor("inbox.receipt");
    receipt["receiptId"] = sent["receiptId"].clone();
    receipt["outcome"] = json!("success");
    assert_eq!(native(&mut p, receipt)["status"], "disabled");
    assert_eq!(state(&dir, &aid).0, "uncertain");
}

#[test]
fn separate_connections_can_claim_at_most_once() {
    let (dir, mut p) = fixture();
    let aid = ingest(&mut p, "plan", false);
    present(&mut p, &aid);
    let revision = p.policy_revision();
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let path = dir.path().to_owned();
            let aid = aid.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut p = PolicyStore::open(&path).unwrap();
                device(&mut p, false);
                scope(&mut p, USER, EPOCH, true);
                let mut request = quick(&p, &aid, "approvePlan", true);
                request["expectedRevision"] = json!(revision);
                barrier.wait();
                native(&mut p, request)
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        results.iter().filter(|r| r["status"] == "sendOnce").count(),
        1
    );
    assert_eq!(
        results.iter().filter(|r| r["status"] == "disabled").count(),
        1
    );
    assert_eq!(state(&dir, &aid).0, "uncertain");
}

#[test]
fn malformed_native_requests_and_ordinary_json_dispatch_never_grant_quick_actions() {
    let (dir, mut p) = fixture();
    let aid = ingest(&mut p, "outline", false);
    present(&mut p, &aid);
    for claim in [true, false] {
        let request = quick(&p, &aid, "confirmOutline", claim);
        assert!(p.dispatch(&request).is_err());
        for patch in [
            json!({"actionId":"invalid"}),
            json!({"targetId":"https://invalid.test/private"}),
            json!({"verb":"approve"}),
            json!({"authEpoch":null}),
            json!({"token":"must-not-echo"}),
        ] {
            let mut invalid = request.clone();
            invalid
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            let result = native(&mut p, invalid);
            assert!(!result.to_string().contains("must-not-echo"));
            assert_eq!(
                if claim {
                    result["status"] == "disabled"
                } else {
                    result["allowed"] == false
                },
                true
            );
        }
    }
    for expected in [
        Value::Null,
        json!("1"),
        json!(-1),
        json!(1.5),
        json!(1u64 << 53),
    ] {
        let mut request = quick(&p, &aid, "confirmOutline", true);
        request["expectedRevision"] = expected;
        assert_eq!(native(&mut p, request)["status"], "disabled");
    }
    let mut request = quick(&p, &aid, "confirmOutline", true);
    request.as_object_mut().unwrap().remove("expectedRevision");
    assert_eq!(native(&mut p, request)["status"], "disabled");
    let mut request = quick(&p, &aid, "confirmOutline", false);
    request["expectedRevision"] = json!(p.policy_revision());
    assert_eq!(native(&mut p, request)["allowed"], false);
    assert_eq!(state(&dir, &aid).0, "");
}

#[test]
fn ordinary_confirmation_does_not_inherit_quick_plan_permissions() {
    let (_dir, mut p) = fixture();
    let aid = ingest(&mut p, "plan", false);
    native(
        &mut p,
        json!({"op":"device.scope","serverId":SERVER,"selected":true,"visiblePanes":1,
        "userId":USER,"authEpoch":EPOCH,"verified":true}),
    );
    let challenge = p
        .dispatch(&json!({"op":"inbox.view","actionId":aid}))
        .unwrap();
    let mut request = actor("inbox.revalidate");
    request.as_object_mut().unwrap().extend(json!({"actionId":aid,"challengeId":challenge["challengeId"],
        "businessId":BUSINESS,"targetId":TARGET,"kind":"waiting","detail":"plan","verb":"approvePlan",
        "belongsToMe":true,"accessible":true,"pending":true,"canAct":true}).as_object().unwrap().clone());
    assert_eq!(native(&mut p, request)["status"], "disabled");
}

#[test]
fn notification_allowed_and_revision_are_read_only_current_projections() {
    let (_dir, mut p) = fixture();
    let revision = p.policy_revision();
    assert!(p.notification_allowed(SERVER, "waiting", "outline", TARGET));
    assert!(!p.notification_allowed("missing-server", "waiting", "outline", TARGET));
    assert!(!p.notification_allowed(SERVER, "waiting", "reflection", TARGET));
    assert!(!p.notification_allowed(SERVER, "chat", "plan", TARGET));
    assert!(!p.notification_allowed(SERVER, "waiting", "outline", "https://invalid.test/"));
    assert_eq!(p.policy_revision(), revision);
    set(&mut p, false, json!({"notifyOutline":false}));
    assert!(p.policy_revision() > revision);
    assert!(!p.notification_allowed(SERVER, "waiting", "outline", TARGET));
    assert!(p.notification_allowed(SERVER, "waiting", "plan", TARGET));
    native(&mut p, json!({"op":"device.update","locked":true}));
    assert!(!p.notification_allowed(SERVER, "waiting", "plan", TARGET));
}

#[test]
fn standalone_collapses_preferences_without_promoting_account_consent_to_device_defaults() {
    let (_dir, mut p) = fixture();
    p.collapse_to_global(Some(SERVER)).unwrap();
    let global = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap();
    assert!(global["settings"].get("quickOutline").is_none());
    assert!(global["settings"].get("quickPlan").is_none());
    let scoped = p
        .dispatch(&json!({"op":"policy.get","scope":"server","serverId":SERVER}))
        .unwrap();
    assert_eq!(scoped["settings"]["quickPlan"]["override"], true);
    assert_eq!(scoped["settings"]["quickOutline"]["source"], "server");
    assert_eq!(scoped["settings"]["notifyServer"]["source"], "global");
    let revision = p.policy_revision();
    p.collapse_to_global(Some(SERVER)).unwrap();
    assert_eq!(p.policy_revision(), revision);
    native(
        &mut p,
        json!({"op":"device.revoke","serverId":SERVER,"authEpoch":EPOCH}),
    );
    let after = p
        .dispatch(&json!({"op":"policy.get","scope":"server","serverId":SERVER}))
        .unwrap();
    assert_eq!(after["settings"]["quickPlan"]["value"], false);
}
