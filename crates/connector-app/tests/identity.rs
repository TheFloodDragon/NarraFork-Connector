use connector_app::Engine;
use serde_json::{json, Value};
use std::sync::{Arc, Barrier};

fn call(e: &Engine, v: Value) -> Value {
    serde_json::from_str(&e.call(&v.to_string())).unwrap()
}
fn native(e: &Engine, v: Value) -> Value {
    serde_json::from_str(&e.call_native(&v.to_string())).unwrap()
}
fn add(e: &Engine, url: &str) -> Value {
    call(e, json!({"op":"add","url":url,"name":"Lab"}))["data"].clone()
}

#[test]
fn canonical_addresses_are_unique_across_threads_and_connections() {
    let d = tempfile::tempdir().unwrap();
    let barrier = Arc::new(Barrier::new(6));
    let handles: Vec<_> = (0..6)
        .map(|i| {
            let p = d.path().to_owned();
            let b = barrier.clone();
            std::thread::spawn(move || {
                let e = Engine::open(&p).unwrap();
                b.wait();
                add(
                    &e,
                    if i % 2 == 0 {
                        "HTTPS://NF.EXAMPLE:443/work"
                    } else {
                        "https://nf.example/work/"
                    },
                )
            })
        })
        .collect();
    let rows: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    for s in &rows {
        assert!(s["id"].is_string());
        assert_eq!(s["id"], rows[0]["id"]);
        assert_eq!(s["profile"], rows[0]["profile"]);
        assert_eq!(s["selected"], false)
    }
    let e = Engine::open(d.path()).unwrap();
    assert_eq!(
        call(&e, json!({"op":"list"}))["data"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_ne!(
        rows[0]["profile"],
        add(&e, "https://nf.example/leisure/")["profile"]
    );
}

#[test]
fn close_disconnect_and_cold_start_reuse_the_partition_but_do_not_select_other_servers() {
    let d = tempfile::tempdir().unwrap();
    let (id, profile, epoch);
    {
        let e = Engine::open(d.path()).unwrap();
        let a = add(&e, "https://nf.example/a");
        let b = add(&e, "https://nf.example/b");
        id = a["id"].clone();
        profile = a["profile"].clone();
        epoch = a["authEpoch"].clone();
        assert_eq!(
            call(&e, json!({"op":"open","serverId":id}))["error"],
            "notSelected"
        );
        assert_eq!(
            call(&e, json!({"op":"connect","serverId":id}))["data"]["selected"],
            true
        );
        assert_eq!(
            call(&e, json!({"op":"rename","serverId":id,"name":"Renamed"}))["data"]["profile"],
            profile
        );
        assert_eq!(
            call(&e, json!({"op":"open","serverId":b["id"]}))["error"],
            "notSelected"
        );
        assert_eq!(
            call(&e, json!({"op":"disconnect","serverId":id}))["data"]["authEpoch"],
            epoch
        );
    }
    let e = Engine::open(d.path()).unwrap();
    let rec = e.server(id.as_str().unwrap()).unwrap();
    assert!(!rec.selected);
    assert_eq!(rec.profile, profile);
    assert_eq!(rec.auth_epoch, epoch);
}

#[test]
fn incomplete_cleanup_blocks_reuse_and_only_its_exact_native_receipt_rotates_the_profile() {
    let d = tempfile::tempdir().unwrap();
    let (a, b, pending);
    {
        let e = Engine::open(d.path()).unwrap();
        a = add(&e, "https://nf.example/a");
        b = add(&e, "https://nf.example/b");
        pending = call(&e, json!({"op":"logout","serverId":a["id"]}))["data"].clone();
        assert_eq!(pending["cleanup"], "logout");
        assert_ne!(pending["authEpoch"], a["authEpoch"]);
        assert_eq!(
            call(&e, json!({"op":"logout","serverId":a["id"]}))["data"],
            pending
        );
    }
    let e = Engine::open(d.path()).unwrap();
    assert_eq!(
        call(&e, json!({"op":"connect","serverId":a["id"]}))["error"],
        "cleanupPending"
    );
    let mut receipt = json!({"op":"cleaned","serverId":a["id"],"profile":b["profile"],"authEpoch":pending["authEpoch"]});
    assert_eq!(native(&e, receipt.clone())["error"], "staleCleanup");
    receipt["profile"] = a["profile"].clone();
    assert_eq!(call(&e, receipt.clone())["error"], "unknownOperation");
    let result = native(&e, receipt.clone());
    assert_eq!(result["ok"], true);
    assert_ne!(result["data"]["profile"], a["profile"]);
    assert_eq!(result["data"]["id"], a["id"]);
    assert_eq!(native(&e, receipt)["error"], "staleCleanup");
    assert_eq!(
        e.server(b["id"].as_str().unwrap()).unwrap().profile,
        b["profile"]
    );
}

#[test]
fn remove_can_upgrade_a_pending_logout_without_reusing_identity() {
    let d = tempfile::tempdir().unwrap();
    let e = Engine::open(d.path()).unwrap();
    let a = add(&e, "https://nf.example");
    call(&e, json!({"op":"logout","serverId":a["id"]}));
    let p = call(&e, json!({"op":"remove","serverId":a["id"]}))["data"].clone();
    assert_eq!(p["cleanup"], "remove");
    assert!(native(
        &e,
        json!({"op":"cleaned","serverId":p["id"],"authEpoch":p["authEpoch"],"profile":p["profile"]})
    )["data"]
        .is_null());
    let next = add(&e, "https://nf.example");
    assert_ne!(next["id"], a["id"]);
    assert_ne!(next["profile"], a["profile"]);
}

#[test]
fn unsupported_registry_does_not_overwrite_future_data_or_disclose_errors() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("servers.sqlite3");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE future(id); INSERT INTO future VALUES(15); PRAGMA user_version=50;",
    )
    .unwrap();
    drop(c);
    assert!(matches!(Engine::open(d.path()),Err(e) if e=="unsupportedRegistry"));
    let c = rusqlite::Connection::open(path).unwrap();
    assert_eq!(
        c.query_row("SELECT id FROM future", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        15
    );
}

#[test]
fn login_snapshot_is_read_only_and_historical_binding_is_never_current_authority() {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(dir.path()).unwrap();
    let s = add(&e, "https://fixture.invalid/mount/");
    let id = s["id"].as_str().unwrap();
    let row = |e: &Engine| call(e, json!({"op":"list"}))["data"][0].clone();
    assert_eq!(row(&e)["loginState"], "locked");
    assert_eq!(row(&e)["loginMode"], Value::Null);
    let update = |locked, online| {
        let r = native(
            &e,
            json!({"op":"device.update","locked":locked,"online":online,"foreground":false,"powerSaving":false}),
        );
        assert_eq!(r["ok"], true, "{r}");
    };
    update(false, true);
    assert_eq!(row(&e)["loginState"], "disconnected");
    let db = rusqlite::Connection::open(dir.path().join("servers.sqlite3")).unwrap();
    db.execute("UPDATE servers SET login_mode='native',user_id='historical-account',verified_at=1700000000000 WHERE id=?1", [id]).unwrap();
    assert_eq!(call(&e, json!({"op":"connect","serverId":id}))["ok"], true);
    let current = row(&e);
    assert_eq!(current["loginMode"], "native");
    assert_eq!(current["loginState"], "unverified");
    assert_eq!(current["userId"], "historical-account");
    assert_eq!(current["verifiedAt"], 1700000000000u64);
    let status = call(&e, json!({"op":"service.status","serverId":id}))["data"].clone();
    for key in ["loginMode", "loginState", "verifiedAt"] {
        assert_eq!(status[key], current[key]);
    }
    assert_eq!(status["verified"], false);
    assert_eq!(status["probe"], "deferred");
    assert_eq!(row(&e), current);
    update(false, false);
    assert_eq!(row(&e)["loginState"], "offline");
    assert_eq!(row(&e)["verifiedAt"], current["verifiedAt"]);
    update(true, true);
    assert_eq!(row(&e)["loginState"], "locked");
    assert_eq!(row(&e)["userId"], Value::Null);
    assert_eq!(row(&e)["verifiedAt"], Value::Null);
    update(false, true);
    assert_eq!(
        call(&e, json!({"op":"disconnect","serverId":id}))["ok"],
        true
    );
    assert_eq!(row(&e)["loginState"], "disconnected");
    assert_eq!(row(&e)["verifiedAt"], current["verifiedAt"]);
    let stale = call(
        &e,
        json!({"op":"service.status","serverId":id,"verified":true}),
    );
    assert_eq!(stale["error"], "invalidRequestFields");
    drop(e);
    let reopened = Engine::open(dir.path()).unwrap();
    assert_eq!(
        reopened.server(id).unwrap().verified_at,
        Some(1700000000000)
    );
    assert_eq!(row(&reopened)["loginState"], "locked");
}

#[test]
fn original_page_mode_remains_unknown_and_cleanup_clears_its_history() {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(dir.path()).unwrap();
    let s = add(&e, "https://fixture.invalid/subpath/");
    let id = s["id"].as_str().unwrap();
    assert_eq!(
        native(
            &e,
            json!({"op":"device.update","locked":false,"online":true,"foreground":false,"powerSaving":false})
        )["ok"],
        true
    );
    assert_eq!(call(&e, json!({"op":"connect","serverId":id}))["ok"], true);
    assert_eq!(
        call(&e, json!({"op":"list"}))["data"][0]["loginState"],
        "signedOut"
    );
    assert_eq!(call(&e, json!({"op":"open","serverId":id}))["ok"], true);
    let before = call(&e, json!({"op":"list"}))["data"][0].clone();
    assert_eq!(before["loginMode"], "web");
    assert_eq!(before["loginState"], "webUnknown");
    let status = call(&e, json!({"op":"service.status","serverId":id}))["data"].clone();
    assert_eq!(status["loginMode"], "web");
    assert_eq!(status["loginState"], "webUnknown");
    assert_eq!(status["verified"], false);
    assert_eq!(status["probe"], "deferred");
    let pending = call(&e, json!({"op":"logout","serverId":id}))["data"].clone();
    let cleared = call(&e, json!({"op":"list"}))["data"][0].clone();
    assert_eq!(cleared["loginState"], "cleanup");
    assert_eq!(cleared["userId"], Value::Null);
    assert_eq!(cleared["verifiedAt"], Value::Null);
    assert_eq!(
        native(
            &e,
            json!({"op":"cleaned","serverId":id,"authEpoch":pending["authEpoch"],"profile":pending["profile"]})
        )["ok"],
        true
    );
    let after = call(&e, json!({"op":"list"}))["data"][0].clone();
    assert_eq!(after["loginMode"], Value::Null);
    assert_eq!(after["loginState"], "disconnected");
    assert_ne!(after["profile"], before["profile"]);
}

#[test]
fn no_management_command_can_supply_an_identity_and_errors_never_echo_the_request() {
    let d = tempfile::tempdir().unwrap();
    let e = Engine::open(d.path()).unwrap();
    let secret = "not-a-real-secret";
    let error =
        e.call(&json!({"op":"add","url":format!("https://user:{secret}@nf.invalid/")}).to_string());
    assert!(!error.contains(secret));
    assert!(error.contains("invalidEndpoint"));
    assert_eq!(
        call(
            &e,
            json!({"op":"device.scope","verified":true,"userId":"other"})
        )["error"],
        "unknownOperation"
    );
    assert_eq!(
        call(&e, json!({"op":"bind","userId":"other"}))["error"],
        "unknownOperation"
    );
}
