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
