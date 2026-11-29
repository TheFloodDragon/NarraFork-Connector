use connector_app::Engine;
use serde_json::{json, Value};
fn invoke(e: &Engine, r: Value, native: bool) -> Value {
    let raw = r.to_string();
    serde_json::from_str(&if native {
        e.call_native(&raw)
    } else {
        e.call(&raw)
    })
    .unwrap()
}
fn ok(e: &Engine, r: Value) -> Value {
    let v = invoke(e, r, false);
    assert_eq!(v["ok"], true, "{v}");
    v["data"].clone()
}
fn add(e: &Engine, name: &str) -> Value {
    ok(
        e,
        json!({"op":"add","name":name,"url":format!("https://{name}.invalid/")}),
    )
}
fn set(e: &Engine, scope: &str, server: Option<&str>, patch: Value) {
    let mut r = json!({"op":"policy.get","scope":scope});
    if let Some(s) = server {
        r["serverId"] = json!(s);
    }
    let rev = ok(e, r.clone())["revision"].clone();
    r["op"] = json!("policy.set");
    r["expectedRevision"] = rev;
    r["patch"] = patch;
    ok(e, r);
}

#[test]
fn restoring_selection_is_opt_in_and_does_not_restore_online_authority() {
    let d = tempfile::tempdir().unwrap();
    let e = Engine::open(d.path()).unwrap();
    let a = add(&e, "work");
    let b = add(&e, "home");
    let id = a["id"].as_str().unwrap();
    set(&e, "server", Some(id), json!({"background":true}));
    set(&e, "global", None, json!({"restoreSelected":true}));
    assert!(!e.server(id).unwrap().selected);
    ok(&e, json!({"op":"connect","serverId":id}));
    drop(e);
    let e = Engine::open(d.path()).unwrap();
    assert!(e.server(id).unwrap().selected);
    assert!(!e.server(b["id"].as_str().unwrap()).unwrap().selected);
    let status = ok(&e, json!({"op":"service.status","serverId":id}));
    assert_eq!(status["probe"], "deferred");
    assert_eq!(status["verified"], false);
    let r = invoke(
        &e,
        json!({"op":"device.scope","serverId":id,"selected":true,"visiblePanes":1,"verified":true,"userId":"untrusted"}),
        true,
    );
    assert_eq!(r["ok"], true);
    assert!(e.server(id).unwrap().user_id.is_none());
    assert_eq!(
        ok(
            &e,
            json!({"op":"reader.view","serverId":id,"narratorId":"room1"})
        )["rows"],
        json!([])
    );
    assert_eq!(
        ok(&e, json!({"op":"inbox.list","serverId":id}))["locked"],
        true
    );
}

#[test]
fn explicit_logout_preserves_settings_but_rotates_only_its_profile() {
    let d = tempfile::tempdir().unwrap();
    let e = Engine::open(d.path()).unwrap();
    let a = add(&e, "work");
    let b = add(&e, "home");
    let id = a["id"].as_str().unwrap();
    set(&e, "server", Some(id), json!({"background":true}));
    ok(&e, json!({"op":"connect","serverId":id}));
    ok(&e, json!({"op":"open","serverId":id}));
    for op in ["assets.usage", "assets.clear", "reader.clear"] {
        ok(&e, json!({"op":op,"serverId":id}));
    }
    assert_eq!(e.server(id).unwrap().profile, a["profile"]);
    ok(&e, json!({"op":"layout.get"}));
    let p = ok(&e, json!({"op":"logout","serverId":id}));
    let result = invoke(
        &e,
        json!({"op":"cleaned","serverId":id,"profile":p["profile"],"authEpoch":p["authEpoch"]}),
        true,
    );
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        ok(
            &e,
            json!({"op":"policy.get","scope":"server","serverId":id})
        )["settings"]["background"]["source"],
        "server"
    );
    assert_ne!(e.server(id).unwrap().profile, a["profile"]);
    assert_eq!(
        e.server(b["id"].as_str().unwrap()).unwrap().profile,
        b["profile"]
    );
    let stale = invoke(
        &e,
        json!({"op":"device.revoke","serverId":id,"authEpoch":p["authEpoch"]}),
        true,
    );
    assert_eq!(stale["error"], "staleIdentity");
}

#[test]
fn web_login_cannot_be_overlaid_with_a_second_independent_native_identity() {
    let d = tempfile::tempdir().unwrap();
    let e = Engine::open(d.path()).unwrap();
    let a = add(&e, "work");
    let id = a["id"].as_str().unwrap();
    ok(&e, json!({"op":"connect","serverId":id}));
    ok(&e, json!({"op":"open","serverId":id}));
    let epoch = a["authEpoch"].as_u64().unwrap();
    assert_eq!(e.restore(id, epoch, b"synthetic", true), -7);
    e.shutdown();
    drop(e);
    let e = Engine::open(d.path()).unwrap();
    ok(&e, json!({"op":"connect","serverId":id}));
    assert_eq!(e.authenticate(id, epoch, b"test", b"synthetic", true), -7);
    let p = ok(&e, json!({"op":"logout","serverId":id}));
    assert_eq!(
        invoke(
            &e,
            json!({"op":"cleaned","serverId":id,"profile":p["profile"],"authEpoch":p["authEpoch"]}),
            true
        )["ok"],
        true
    );
    ok(&e, json!({"op":"connect","serverId":id}));
    let n = p["authEpoch"].as_u64().unwrap();
    assert_ne!(e.restore(id, n, b"synthetic", true), -7);
    assert_eq!(
        invoke(&e, json!({"op":"open","serverId":id}), false)["error"],
        "identityModeConflict"
    );
}

#[test]
fn globally_paused_system_does_not_select_servers_or_mount_an_unverified_layout() {
    let d = tempfile::tempdir().unwrap();
    let e = Engine::open(d.path()).unwrap();
    let a = add(&e, "work");
    let id = a["id"].as_str().unwrap();
    set(
        &e,
        "server",
        Some(id),
        json!({"background":true,"messages":true}),
    );
    set(&e, "global", None, json!({"pauseAll":true}));
    assert!(!e.server(id).unwrap().selected);
    let state = invoke(&e, json!({"op":"device.state"}), true);
    assert_eq!(state["data"]["device"]["locked"], true);
    assert_eq!(
        ok(&e, json!({"op":"layout.get"}))["layout"]["windows"],
        json!([])
    );
    assert_eq!(
        invoke(
            &e,
            json!({"op":"service.notice","serverId":id,"authEpoch":1,"actionId":"abcd"}),
            false
        )["error"],
        "unknownOperation"
    );
}

#[test]
fn diagnostic_export_has_only_aggregate_counts() {
    let d = tempfile::tempdir().unwrap();
    let e = Engine::open(d.path()).unwrap();
    let a = add(&e, "personal-workstation");
    ok(&e, json!({"op":"connect","serverId":a["id"]}));
    let r = ok(&e, json!({"op":"diagnostics.export"}));
    assert_eq!(r.as_object().unwrap().len(), 7);
    assert_eq!(
        r["counts"],
        json!({"servers":1,"selected":1,"pendingCleanup":0})
    );
    assert!(r["signedReleaseVerified"].is_null());
    for k in ["id", "url", "name", "profile"] {
        assert!(!r.to_string().contains(a[k].as_str().unwrap()));
    }
    assert_eq!(
        invoke(
            &e,
            json!({"op":"diagnostics.export","url":"untrusted"}),
            false
        )["error"],
        "invalidRequestFields"
    );
}
