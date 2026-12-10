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
fn preloading_only_reuses_an_existing_web_binding() {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(dir.path()).unwrap();
    let s = add(&e, "preload");
    let id = s["id"].as_str().unwrap();
    let epoch = s["authEpoch"].as_u64().unwrap();
    let auto = json!({"op":"openExistingWeb", "serverId":id, "authEpoch":epoch});
    assert_eq!(invoke(&e, auto.clone(), false)["error"], "notSelected");
    ok(&e, json!({"op":"connect", "serverId":id}));
    assert_eq!(
        invoke(&e, auto.clone(), false)["error"],
        "webModeNotSelected"
    );
    let db = rusqlite::Connection::open(dir.path().join("servers.sqlite3")).unwrap();
    let mode = || -> Option<String> {
        db.query_row("SELECT login_mode FROM servers WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(mode(), None);
    let wrong = json!({"op":"open", "serverId":id, "authEpoch":epoch+1});
    assert_eq!(invoke(&e, wrong, false)["error"], "staleIdentity");
    assert_eq!(mode(), None);
    ok(&e, json!({"op":"open", "serverId":id, "authEpoch":epoch}));
    assert_eq!(ok(&e, auto.clone())["profile"], s["profile"]);
    let missing_epoch = json!({"op":"openExistingWeb", "serverId":id});
    assert_eq!(invoke(&e, missing_epoch, false)["error"], "invalidRequest");
    ok(&e, json!({"op":"disconnect", "serverId":id}));
    assert_eq!(invoke(&e, auto.clone(), false)["error"], "notSelected");
    let p = ok(&e, json!({"op":"logout", "serverId":id}));
    assert_eq!(invoke(&e, auto.clone(), false)["error"], "cleanupPending");
    assert_eq!(
        invoke(
            &e,
            json!({"op":"cleaned", "serverId":id, "profile":p["profile"], "authEpoch":p["authEpoch"]}),
            true
        )["ok"],
        true
    );
    ok(&e, json!({"op":"connect", "serverId":id}));
    assert_eq!(invoke(&e, auto, false)["error"], "staleIdentity");
    assert_eq!(mode(), None);
    let fresh = p["authEpoch"].as_u64().unwrap();
    // A native-mode reservation must also survive an automatic attempt unchanged.
    assert_ne!(e.restore(id, fresh, b"synthetic", true), -7);
    assert_eq!(
        invoke(
            &e,
            json!({"op":"openExistingWeb", "serverId":id, "authEpoch":fresh}),
            false
        )["error"],
        "webModeNotSelected"
    );
    assert_eq!(mode().as_deref(), Some("native"));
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

#[test]
fn proxy_settings_are_durable_but_do_not_change_the_running_route() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    let direct = json!({"mode":"direct"});
    assert_eq!(
        ok(&engine, json!({"op":"network.get"})),
        json!({
            "proxy": direct, "activeProxy": direct, "restartRequired": false
        })
    );
    let server = add(&engine, "route-test");
    let proxy = json!({"mode":"http","host":"127.0.0.1","port":8080});
    let saved = ok(&engine, json!({"op":"network.set","proxy":proxy}));
    assert_eq!(saved["proxy"], proxy);
    assert_eq!(saved["activeProxy"], direct);
    assert_eq!(saved["restartRequired"], true);
    assert_eq!(ok(&engine, json!({"op":"list"})), json!([server]));
    drop(engine);
    let restarted = Engine::open(dir.path()).unwrap();
    assert_eq!(
        ok(&restarted, json!({"op":"network.get"})),
        json!({
            "proxy": proxy, "activeProxy": proxy, "restartRequired": false
        })
    );
    let reset = ok(&restarted, json!({"op":"network.set","proxy":direct}));
    assert_eq!(reset["restartRequired"], true);
    assert_eq!(reset["activeProxy"], proxy);
    drop(restarted);
    let restarted = Engine::open(dir.path()).unwrap();
    assert_eq!(
        ok(&restarted, json!({"op":"network.get"}))["activeProxy"],
        direct
    );
}

#[test]
fn invalid_proxy_settings_cannot_overwrite_the_saved_route() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    let proxy = json!({"mode":"socks5","host":"proxy.example","port":1080});
    ok(&engine, json!({"op":"network.set","proxy":proxy}));
    for invalid in [
        json!({"mode":"system"}),
        json!({"mode":"direct","host":"unused.invalid"}),
        json!({"mode":"http","host":"http://proxy.example","port":8080}),
        json!({"mode":"http","host":"user:password@proxy.example","port":8080}),
        json!({"mode":"http","host":"proxy.example/path","port":8080}),
        json!({"mode":"socks5","host":"proxy.example\r\nInjected: true","port":1080}),
        json!({"mode":"socks5","host":"proxy.example","port":0}),
        json!({"mode":"socks5","host":"proxy.example","port":65536}),
        json!({"mode":"socks5","host":"proxy.example","port":"1080"}),
        json!({"mode":"http","host":"proxy.example","port":8080,"password":"private"}),
        json!(null),
    ] {
        let result = invoke(&engine, json!({"op":"network.set","proxy":invalid}), false);
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(result["error"], "invalidProxy", "{result}");
        assert_eq!(ok(&engine, json!({"op":"network.get"}))["proxy"], proxy);
    }
    assert_eq!(
        invoke(
            &engine,
            json!({"op":"network.get","serverId":"unexpected"}),
            false
        )["error"],
        "invalidRequestFields"
    );
    assert_eq!(
        invoke(
            &engine,
            json!({"op":"network.set","proxy":proxy,"applyNow":true}),
            false
        )["error"],
        "invalidRequestFields"
    );
    assert_eq!(
        invoke(&engine, json!({"op":"network.set","proxy":proxy}), true)["error"],
        "unknownOperation"
    );
}

#[test]
fn existing_registry_migrates_with_direct_routing_and_preserves_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    let server = add(&engine, "preserved");
    drop(engine);
    {
        let db = rusqlite::Connection::open(dir.path().join("servers.sqlite3")).unwrap();
        db.execute_batch("DROP TABLE network_settings; PRAGMA user_version=2;")
            .unwrap();
    }
    let upgraded = Engine::open(dir.path()).unwrap();
    assert_eq!(ok(&upgraded, json!({"op":"list"})), json!([server]));
    assert_eq!(
        ok(&upgraded, json!({"op":"network.get"}))["activeProxy"],
        json!({"mode":"direct"})
    );
}

#[test]
fn malformed_persisted_route_is_not_silently_replaced_by_direct() {
    let dir = tempfile::tempdir().unwrap();
    drop(Engine::open(dir.path()).unwrap());
    {
        let db = rusqlite::Connection::open(dir.path().join("servers.sqlite3")).unwrap();
        db.execute(
            "UPDATE network_settings SET proxy=?1 WHERE id=1",
            ["{\"mode\":\"socks5\",\"host\":\"proxy.example\",\"port\":0}"],
        )
        .unwrap();
    }
    assert!(matches!(Engine::open(dir.path()), Err(error) if error == "invalidProxy"));
}

#[test]
fn each_running_engine_keeps_its_startup_proxy_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let first = Engine::open(dir.path()).unwrap();
    let second = Engine::open(dir.path()).unwrap();
    let proxy = json!({"mode":"socks5","host":"127.0.0.1","port":1080});
    ok(&first, json!({"op":"network.set","proxy":proxy}));
    let status = ok(&second, json!({"op":"network.get"}));
    assert_eq!(status["proxy"], proxy);
    assert_eq!(status["activeProxy"], json!({"mode":"direct"}));
    assert_eq!(status["restartRequired"], true);
    let third = Engine::open(dir.path()).unwrap();
    assert_eq!(
        ok(&third, json!({"op":"network.get"}))["activeProxy"],
        proxy
    );
}

#[test]
fn http_addresses_are_canonical_and_separate_from_https_identity() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    let plain = ok(
        &engine,
        json!({"op":"add","url":"HTTP://NF.EXAMPLE:80/work"}),
    );
    let duplicate = ok(&engine, json!({"op":"add","url":"http://nf.example/work/"}));
    let secure = ok(
        &engine,
        json!({"op":"add","url":"https://nf.example/work/"}),
    );
    assert_eq!(plain["url"], "http://nf.example/work/");
    assert_eq!(plain["name"], "nf.example");
    assert_eq!(plain["id"], duplicate["id"]);
    assert_ne!(plain["id"], secure["id"]);
    assert_ne!(plain["profile"], secure["profile"]);
    assert_eq!(plain["selected"], false);
}

#[test]
fn proxy_hosts_are_canonical_before_hosts_receive_the_settings() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(dir.path()).unwrap();
    for (host, expected) in [
        ("PROXY.Example", "proxy.example"),
        ("[0:0:0:0:0:0:0:1]", "::1"),
    ] {
        let saved = ok(
            &engine,
            json!({"op":"network.set","proxy":{"mode":"socks5","host":host,"port":1080}}),
        );
        assert_eq!(saved["proxy"]["host"], expected);
    }
}
