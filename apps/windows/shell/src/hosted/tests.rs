use super::*;
use crate::managed_process::LockedImage;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha512};
use std::fs;

fn listener(bind: &str, endpoint: &str) -> Listener {
    Listener {
        bind: bind.parse().unwrap(),
        endpoint: endpoint.parse().unwrap(),
        dual_stack: false,
    }
}

#[test]
fn live_rebind_updates_the_verified_origin_and_never_persists_a_low_port() {
    let dir = tempfile::tempdir().unwrap();
    let paths = crate::profile::ensure_layout(&dir.path().join(".connector")).unwrap();
    let (hosted, mut worker, _receiver) = Hosted::controller(paths.clone(), |_| {});
    let shared = hosted.shared.clone();
    let (tx, rx) = mpsc::channel();
    worker.notify = Box::new(move |event| {
        if matches!(event, Event::Unavailable) {
            let view = shared.view.lock().unwrap();
            assert!(view.url.is_none());
            assert!(view.lan_urls.is_empty());
            tx.send(view.phase).unwrap();
        }
    });
    for (host, bind, endpoint) in [
        ("0.0.0.0", "0.0.0.0:7778", "127.0.0.1:7778"),
        ("::", "[::]:7778", "[::1]:7778"),
        ("::1", "[::1]:7778", "[::1]:7778"),
        ("127.0.0.1", "127.0.0.1:7890", "127.0.0.1:7890"),
    ] {
        let actual = listener(bind, endpoint);
        worker.publish_ready(11, actual, "1.0.0".into(), None);
        let view = hosted.status().unwrap();
        assert_eq!(view["url"], format!("http://{endpoint}/"));
        assert_eq!(view["host"], host);
        assert_eq!(view["port"], actual.bind.port());
        if actual.bind.ip().is_loopback() {
            assert_eq!(view["lanUrls"], json!([]));
        }
        let saved = Config::load(&paths).unwrap();
        assert_eq!(saved.host, host);
        assert_eq!(saved.port, actual.bind.port());
    }
    worker.publish_ready(11, listener("[::]:80", "[::1]:80"), "1.0.0".into(), None);
    assert_eq!(rx.try_recv().unwrap(), "error");
    assert_eq!(
        hosted.status().unwrap()["error"],
        "invalidHostedConfiguration"
    );
    let mut invalid = worker.config.clone();
    invalid.port = 1023;
    assert!(invalid.save(&paths).is_err());
    let saved = Config::load(&paths).unwrap();
    assert_eq!((saved.host.as_str(), saved.port), ("127.0.0.1", 7890));
    worker.publish_ready(
        11,
        listener("[::1]:1024", "[::1]:1024"),
        "1.0.0".into(),
        None,
    );
    worker.stop();
    assert_eq!(rx.try_recv().unwrap(), "stopping");
    assert!(rx.try_recv().is_err());
}

// An inert PE header exercises the real image lease and digest paths without launching a process.
fn successor(paths: &StandalonePaths, pid: u32, version: &str) -> HandoffImage {
    let filename = format!("narrafork-{version}-windows-x64.exe");
    let path = paths.runtime.join("versions").join(&filename);
    let mut bytes = vec![0u8; 512];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
    bytes[64..70].copy_from_slice(b"PE\0\0\x64\x86");
    bytes[70..74].copy_from_slice(&pid.to_le_bytes());
    fs::write(&path, &bytes).unwrap();
    let updates = paths.server_home.join("updates");
    fs::create_dir_all(&updates).unwrap();
    fs::write(updates.join("placed-update.json"), json!({
        "version": version, "fileName": filename, "newBinaryPath": path,
        "placed": true, "sha512": STANDARD.encode(Sha512::digest(&bytes)), "sizeBytes": bytes.len(),
    }).to_string()).unwrap();
    HandoffImage {
        pid,
        version: format!("{version}+test"),
        image: Arc::new(LockedImage::open(&path).unwrap()),
    }
}

fn ready(proof: &HandoffImage) -> ProcessState {
    ProcessState::Ready {
        pid: proof.pid,
        listener: listener("127.0.0.1:7778", "127.0.0.1:7778"),
        version: proof.version.clone(),
        image: proof.image.path().to_owned(),
    }
}

#[test]
fn stopping_during_a_second_logless_handoff_freezes_the_ready_image_before_signalling() {
    let dir = tempfile::tempdir().unwrap();
    let paths = crate::profile::ensure_layout(&dir.path().join(".connector")).unwrap();
    let (_hosted, mut worker, _receiver) = Hosted::controller(paths.clone(), |_| {});
    worker.confirmed_pid = Some(1);
    let second = successor(&paths, 2, "1.0.1");
    assert_eq!(
        worker.record_snapshot(&ProcessState::Handoff { previous_pid: 1 }, Some(&second)),
        None
    );
    let cancel = AtomicBool::new(false);
    let artifact =
        runtime::confirm_update(&paths, &second.image, &second.version, None, &cancel).unwrap();
    worker.publish_ready(
        2,
        listener("127.0.0.1:7778", "127.0.0.1:7778"),
        second.version.clone(),
        Some(artifact),
    );
    assert_eq!(worker.confirmed_pid, Some(2));
    worker.stop_since = Some(Instant::now());
    let third = successor(&paths, 3, "1.0.2");
    assert_eq!(worker.record_snapshot(&ready(&third), None), None);
    assert_eq!(worker.record_snapshot(&ready(&third), Some(&second)), None);
    // If an atomic save cannot commit, leave the signal unarmed and retry the same proof.
    let intent = paths.runtime.join("handoff.json");
    fs::rename(&intent, paths.runtime.join("previous.json")).unwrap();
    fs::create_dir(&intent).unwrap();
    assert_eq!(worker.record_snapshot(&ready(&third), Some(&third)), None);
    fs::remove_dir(&intent).unwrap();
    assert_eq!(
        worker.record_snapshot(&ready(&third), Some(&third)),
        Some(3)
    );
    // Simulate a graceful exit with no live lock, manifest or placed record left behind.
    fs::remove_file(paths.server_home.join("updates/placed-update.json")).unwrap();
    let saved = Config::load(&paths).unwrap();
    let recovered = runtime::prepare(&paths, &saved, &cancel).unwrap().unwrap();
    assert_eq!(recovered.artifact.version, "1.0.2");
    assert_eq!(recovered.image.path(), third.image.path());
}
