//! Explicitly opt-in: installs a real NF release in a temporary profile and exercises the same
//! controller used by Manager. No renderer, external profile, LAN binding or forced stop.
use crate::{hosted::Hosted, profile::location};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

fn wait_for(service: &Hosted, phase: &str, seconds: u64) -> Value {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut previous = None;
    loop {
        let view = service.status().unwrap();
        let current = (
            view["phase"].clone(),
            view["pid"].clone(),
            view["received"].as_u64().unwrap_or(0) / (16 << 20),
        );
        if previous.as_ref() != Some(&current) {
            eprintln!(
                "phase={} pid={} port={} MiB={}",
                current.0,
                current.1,
                view["port"],
                current.2 * 16
            );
            previous = Some(current);
        }
        if view["phase"] == phase {
            return view;
        }
        assert!(
            view["phase"] != "error" && Instant::now() < deadline,
            "waiting for {phase}: {} error={} logs={}",
            view["phase"],
            view["error"],
            view["logs"]
        );
        thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn offline_setup_configures_only_the_selected_profile_and_rejects_invalid_changes() {
    let dir = tempfile::tempdir().unwrap();
    let default = dir.path().join(".narrafork/.connector");
    let parent = dir.path().join("selected");
    fs::create_dir(&parent).unwrap();
    let paths = location::open(&default, || Ok(Some(parent.clone())))
        .unwrap()
        .unwrap();
    let service = Hosted::open(paths.clone(), |_| {}).unwrap();
    let first = wait_for(&service, "missing", 10);
    assert_eq!(first["host"], "127.0.0.1");
    assert_eq!(first["port"], 7778);
    assert!(service.request(json!({"op":"hosted.start"})).is_err());
    service
        .request(json!({"op":"hosted.configure","host":"::1","port":31234}))
        .unwrap();
    for (host, port) in [
        ("localhost", 0),
        ("127.0.0.1", 80),
        ("::1", 65536),
        ("example.org", 31234),
    ] {
        assert!(
            service
                .request(json!({"op":"hosted.configure","host":host,"port":port}))
                .is_err()
        );
    }
    service.shutdown().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while service.settled_exit().is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(service.settled_exit(), Some(true));
    drop(service);
    let resumed = location::open(&default, || unreachable!())
        .unwrap()
        .unwrap();
    assert!(resumed.root.join("hosted.json").is_file());
    let service = Hosted::open(resumed, |_| {}).unwrap();
    let saved = wait_for(&service, "missing", 10);
    assert_eq!(saved["port"], 31234);
    assert_eq!(saved["host"], "::1");
    assert!(!saved.to_string().contains("selected"));
    assert!(!default.exists());
}

#[test]
fn incomplete_successor_blocks_cold_fallback_and_preserves_both_records() {
    let dir = tempfile::tempdir().unwrap();
    let default = dir.path().join(".narrafork/.connector");
    let paths = location::open(&default, || Ok(Some(default.parent().unwrap().to_owned())))
        .unwrap()
        .unwrap();
    let saved = paths.root.join("hosted.json");
    let handoff = paths.runtime.join("handoff.json");
    let initial = json!({
        "schemaVersion":1,"source":"github","host":"127.0.0.1","port":7778,
        "artifact":{
            "relative":"versions/old/service.exe", "version":"1.0.0", "size":1024,
            "sha256":"a".repeat(64), "sha512":format!("{}==", "A".repeat(86)), "prerelease":false
        }
    })
    .to_string();
    let pending = json!({
        "schemaVersion":1,"version":"1.0.1","relative":"versions/new/service.exe",
        "sha512":null,"size":null
    })
    .to_string();
    fs::write(&saved, &initial).unwrap();
    fs::write(&handoff, &pending).unwrap();
    let service = Hosted::open(paths, |_| {}).unwrap();
    let failed = wait_for(&service, "error", 10);
    assert_eq!(failed["error"], "hostedUpdateInterrupted");
    assert!(failed["pid"].is_null());
    assert_eq!(fs::read_to_string(saved).unwrap(), initial);
    assert_eq!(fs::read_to_string(handoff).unwrap(), pending);
}

#[test]
#[ignore = "downloads and runs the current compatible NF release; requires Windows with network access"]
fn real_install_port_conflict_restart_and_cold_start() {
    let dir = tempfile::tempdir().unwrap();
    let default = dir.path().join(".narrafork/.connector");
    let parent = dir.path().join("本机 服务");
    fs::create_dir(&parent).unwrap();
    let paths = location::open(&default, || Ok(Some(parent.clone())))
        .unwrap()
        .unwrap();
    let service = Hosted::open(paths.clone(), |_| {}).unwrap();
    wait_for(&service, "missing", 10);
    let busy = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let preferred = busy.local_addr().unwrap().port();
    service
        .request(json!({"op":"hosted.configure", "host":"127.0.0.1", "port": preferred}))
        .unwrap();
    let source = std::env::var("NF_TEST_INSTALL_SOURCE").unwrap_or_else(|_| "github".into());
    service
        .request(json!({"op":"hosted.install", "source":source}))
        .unwrap();
    if source == "official" && std::env::var_os("NF_TEST_EXPECT_MISSING_PACKAGE").is_some() {
        let missing = wait_for(&service, "error", 60);
        assert_eq!(missing["error"], "bootstrapSourceUnavailable");
        assert_eq!(missing["source"], "official");
        assert_eq!(missing["installed"], false);
        assert!(missing["pid"].is_null());
        assert_eq!(
            fs::read_dir(paths.runtime.join("versions"))
                .unwrap()
                .count(),
            0
        );
        return;
    }
    let running = wait_for(&service, "running", 600);
    assert_ne!(running["port"], preferred);
    assert_eq!(
        running["url"],
        format!("http://127.0.0.1:{}/", running["port"])
    );
    assert!(running["lanUrls"].as_array().unwrap().is_empty());
    assert!(paths.server_home.join("narrafork.db").is_file());
    assert!(!default.exists());
    let settings: Value =
        serde_json::from_slice(&fs::read(paths.server_home.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(
        settings["paths"]["defaultProjectDir"],
        json!(paths.workspaces)
    );
    service.request(json!({"op":"hosted.restart"})).unwrap();
    let restarted = wait_for(&service, "running", 90);
    assert_ne!(restarted["pid"], running["pid"]);
    assert_eq!(restarted["url"], running["url"]);
    service.request(json!({"op":"hosted.stop"})).unwrap();
    wait_for(&service, "stopped", 45);
    assert_eq!(service.settled_exit(), Some(true));
    drop(service);
    let resumed = location::open(&default, || unreachable!())
        .unwrap()
        .unwrap();
    let cold = Hosted::open(resumed, |_| {}).unwrap();
    let again = wait_for(&cold, "running", 90);
    assert_eq!(again["url"], running["url"]);
    assert_eq!(again["version"], running["version"]);
    cold.shutdown().unwrap();
    wait_for(&cold, "stopped", 45);
    assert_eq!(cold.settled_exit(), Some(true));
    assert!(!paths.server_home.join("narrafork.lock").exists());
}
