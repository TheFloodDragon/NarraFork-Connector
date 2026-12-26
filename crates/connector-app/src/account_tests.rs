use super::*;
use crate::registry::Registry;
use tempfile::{tempdir, TempDir};

fn json_call(engine: &Engine, request: Value, native: bool) -> Value {
    let raw = if native {
        engine.call_native(&request.to_string())
    } else {
        engine.call(&request.to_string())
    };
    serde_json::from_str(&raw).unwrap()
}
fn device(engine: &Engine, foreground: bool, locked: bool, online: bool) {
    let result = json_call(
        engine,
        json!({"op":"device.update","foreground":foreground,
        "locked":locked,"online":online,"powerSaving":false}),
        true,
    );
    assert_eq!(result["ok"], true, "{result}");
}
fn view(engine: &Engine, server: &Server) -> Value {
    let result = json_call(
        engine,
        json!({"op":"account.get","serverId":server.id}),
        false,
    );
    assert_eq!(result["ok"], true, "{result}");
    result["data"].clone()
}
fn configure(engine: &Engine, server: &Server, enabled: bool) {
    let result = json_call(
        engine,
        json!({"op":"account.configure","serverId":server.id,
        "authEpoch":server.auth_epoch,"startupAutoLogin":enabled}),
        false,
    );
    assert_eq!(result["ok"], true, "{result}");
}
fn startup(engine: &Engine, server: &Server) -> Value {
    json_call(
        engine,
        json!({"op":"account.startup","serverId":server.id,"authEpoch":server.auth_epoch}),
        true,
    )
}
fn grant(engine: &Engine, server: &Server) -> u64 {
    device(engine, true, false, true);
    let result = startup(engine, server);
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["data"]["action"], "restoreSession");
    result["data"]["attempt"].as_u64().unwrap()
}
fn saved_engine() -> (TempDir, Engine, Server) {
    let dir = tempdir().unwrap();
    let mut registry = Registry::open(dir.path()).unwrap();
    let server = registry
        .add("https://account-fixture.invalid/mount/", None)
        .unwrap();
    registry.select(&server.id, true).unwrap();
    registry
        .reserve(&server.id, server.auth_epoch, "native")
        .unwrap();
    // Seed only historical metadata. These tests never treat this synthetic record as service proof.
    registry
        .bind_source(
            &server.id,
            server.auth_epoch,
            "fixture-account",
            Some(PASSWORD_SOURCE),
        )
        .unwrap();
    let server = registry
        .set_credentials_saved(&server.id, server.auth_epoch, true)
        .unwrap();
    drop(registry);
    let mut engine = Engine::open(dir.path()).unwrap();
    // Metadata/startup fixtures must never dial a real endpoint, even for the public selection probe.
    engine.services = connector_service::Services::open_with_unavailable_proxy_credentials(
        dir.path(),
        engine.policy.clone(),
    )
    .unwrap();
    (dir, engine, server)
}

#[test]
fn startup_requires_native_admission_saved_pair_and_interactive_facts() {
    let (_dir, engine, server) = saved_engine();
    assert!(!engine.server(&server.id).unwrap().selected);
    assert_eq!(view(&engine, &server)["credentialsSaved"], true);
    assert_eq!(view(&engine, &server)["startupAutoLogin"], true);
    assert_eq!(view(&engine, &server)["startupEligible"], false);
    assert_eq!(startup(&engine, &server)["error"], "startupNotInteractive");
    for (foreground, locked, online) in [
        (false, false, true),
        (true, true, true),
        (true, false, false),
    ] {
        device(&engine, foreground, locked, online);
        assert_eq!(startup(&engine, &server)["error"], "startupNotInteractive");
        assert_eq!(view(&engine, &server)["startupAttempted"], false);
    }
    device(&engine, true, false, true);
    assert_eq!(view(&engine, &server)["startupEligible"], true);
    assert_eq!(
        json_call(
            &engine,
            json!({"op":"account.startup","serverId":server.id,
        "authEpoch":server.auth_epoch}),
            false
        )["error"],
        "unknownOperation"
    );
    let before = json_call(&engine, json!({"op":"policy.get","scope":"global"}), false)["data"]
        ["settings"]
        .clone();
    let attempt = grant(&engine, &server);
    assert!((1..=MAX_ID).contains(&attempt));
    assert!(engine.server(&server.id).unwrap().selected);
    assert_eq!(view(&engine, &server)["startupAttempted"], true);
    assert_eq!(startup(&engine, &server)["error"], "startupNotEligible");
    let after = json_call(&engine, json!({"op":"policy.get","scope":"global"}), false)["data"]
        ["settings"]
        .clone();
    assert_eq!(before, after);
    for setting in [
        "background",
        "messages",
        "systemNotifications",
        "restoreSelected",
        "preloadWebPage",
    ] {
        assert_eq!(after[setting]["value"], false);
    }
    assert!(!engine.services.is_verified(&server.id, server.auth_epoch));
}

#[test]
fn only_absent_session_or_explicit_invalid_session_grants_one_password_phase() {
    let (_dir, engine, server) = saved_engine();
    let attempt = grant(&engine, &server);
    assert_eq!(
        engine.startup_authenticate(&server.id, server.auth_epoch, attempt, b"user", b"pass"),
        -2
    );
    assert_eq!(
        engine.startup_restore(&server.id, server.auth_epoch, attempt, b""),
        3
    );
    assert_eq!(
        engine.startup_restore(&server.id, server.auth_epoch, attempt, b""),
        -2
    );
    // Invalid saved input still consumes the permitted password phase; no automatic replay.
    assert_eq!(
        engine.startup_authenticate(&server.id, server.auth_epoch, attempt, b"", b"pass"),
        -1
    );
    assert_eq!(
        engine.startup_authenticate(&server.id, server.auth_epoch, attempt, b"user", b"pass"),
        -2
    );
    assert_eq!(startup(&engine, &server)["error"], "startupNotEligible");
    assert!(!engine.services.is_verified(&server.id, server.auth_epoch));

    let (_other_dir, other, record) = saved_engine();
    let attempt = grant(&other, &record);
    assert_eq!(
        other.startup_restore(
            &record.id,
            record.auth_epoch,
            attempt,
            b"legacy.jwt.session"
        ),
        -1
    );
    assert_eq!(
        other.startup_authenticate(&record.id, record.auth_epoch, attempt, b"user", b"pass"),
        -2
    );
    assert_eq!(startup(&other, &record)["error"], "startupNotEligible");
}

#[test]
fn disabled_preference_persists_and_is_not_changed_by_resaving_credentials() {
    let (dir, engine, server) = saved_engine();
    let attempt = grant(&engine, &server);
    assert_eq!(
        engine.startup_restore(&server.id, server.auth_epoch, attempt, b""),
        3
    );
    configure(&engine, &server, false);
    assert_eq!(
        engine.startup_authenticate(&server.id, server.auth_epoch, attempt, b"u", b"p"),
        -2
    );
    assert_eq!(view(&engine, &server)["startupAutoLogin"], false);
    lock(&engine.registry)
        .unwrap()
        .set_credentials_saved(&server.id, server.auth_epoch, true)
        .unwrap();
    assert_eq!(view(&engine, &server)["startupAutoLogin"], false);
    drop(engine);
    let reopened = Engine::open(dir.path()).unwrap();
    assert_eq!(view(&reopened, &server)["credentialsSaved"], true);
    assert_eq!(view(&reopened, &server)["startupAutoLogin"], false);
    configure(&reopened, &server, true);
    device(&reopened, true, false, true);
    // Enabling after this process snapshot does not create a second startup.
    assert_eq!(startup(&reopened, &server)["error"], "startupNotEligible");
}

#[test]
fn lock_offline_disconnect_and_removed_saved_pair_revoke_issued_grants() {
    for reason in ["lock", "offline", "background", "disconnect", "forget"] {
        let (_dir, engine, server) = saved_engine();
        let attempt = grant(&engine, &server);
        assert_eq!(
            engine.startup_restore(&server.id, server.auth_epoch, attempt, b""),
            3
        );
        match reason {
            "lock" => device(&engine, true, true, true),
            "offline" => device(&engine, true, false, false),
            "background" => device(&engine, false, false, true),
            "disconnect" => {
                engine.select_server(&server.id, false).unwrap();
                engine.select_server(&server.id, true).unwrap();
            }
            "forget" => assert_eq!(
                engine.credentials_saved(&server.id, server.auth_epoch, false, false, true),
                0
            ),
            _ => unreachable!(),
        }
        device(&engine, true, false, true);
        assert_eq!(
            engine.startup_authenticate(&server.id, server.auth_epoch, attempt, b"u", b"p"),
            -2,
            "{reason}"
        );
        assert_eq!(
            startup(&engine, &server)["error"],
            "startupNotEligible",
            "{reason}"
        );
    }
}

#[test]
fn startup_fence_checks_epoch_profile_mount_expiry_and_does_not_retry() {
    let (_dir, engine, server) = saved_engine();
    let mut runtime = Runtime::new(std::slice::from_ref(&server));
    let attempt = runtime.issue(&server).unwrap();
    for variant in [
        "epoch",
        "profile",
        "mount",
        "cleanup",
        "disabled",
        "missingPair",
    ] {
        let mut stale = server.clone();
        match variant {
            "epoch" => stale.auth_epoch += 1,
            "profile" => stale.profile = "f".repeat(32),
            "mount" => stale.url = "https://account-fixture.invalid/other/".into(),
            "cleanup" => stale.cleanup = Some("logout".into()),
            "disabled" => stale.startup_auto_login = false,
            "missingPair" => stale.credentials_saved = false,
            _ => unreachable!(),
        }
        assert!(
            !runtime.permits(&stale, attempt, Phase::SessionReady),
            "{variant}"
        );
    }
    runtime
        .startup
        .get_mut(&server.id)
        .unwrap()
        .grant
        .as_mut()
        .unwrap()
        .until = Instant::now();
    assert!(!runtime.permits(&server, attempt, Phase::SessionReady));
    assert!(runtime.issue(&server).is_err());
    let mut unsaved = server.clone();
    unsaved.credentials_saved = false;
    unsaved.saved_credentials_source = None;
    let startup_before_save = Runtime::new(std::slice::from_ref(&unsaved));
    assert!(!startup_before_save.eligible(&server));
    assert!(!engine.services.is_verified(&server.id, server.auth_epoch));
}

#[test]
fn native_cancel_blocks_late_binders_without_erasing_durable_pair_or_subject() {
    let (_dir, engine, server) = saved_engine();
    device(&engine, true, false, true);
    engine.select_server(&server.id, true).unwrap();
    let fence = engine
        .account_manual_login(&server.id, server.auth_epoch, false)
        .unwrap();
    let before = engine.server(&server.id).unwrap();
    assert_eq!(engine.cancel_auth(&server.id, server.auth_epoch), 0);
    assert!(engine
        .bind_credential_source(
            &server.id,
            server.auth_epoch,
            fence,
            "fixture-account",
            WEB_SOURCE
        )
        .is_err());
    assert_eq!(
        engine.account_auth_result(&server.id, server.auth_epoch, fence, WEB_SOURCE, 0),
        -2
    );
    let after = engine.server(&server.id).unwrap();
    assert_eq!(after.user_id, before.user_id);
    assert_eq!(after.credential_source, before.credential_source);
    assert!(after.credentials_saved);
    assert!(!engine.services.is_verified(&server.id, server.auth_epoch));
}

#[test]
fn disabling_startup_revokes_pending_and_inflight_saved_mfa_only() {
    let (_dir, engine, server) = saved_engine();
    let attempt = grant(&engine, &server);
    assert_eq!(
        engine.startup_restore(&server.id, server.auth_epoch, attempt, b""),
        3
    );
    let phase = engine
        .startup_begin(&server.id, server.auth_epoch, attempt, true)
        .unwrap();
    assert_eq!(
        engine.startup_finish(&server.id, server.auth_epoch, attempt, phase, 1),
        1
    );
    let (source, fence) = engine
        .account_mfa_source(&server.id, server.auth_epoch)
        .unwrap();
    assert_eq!(source, SAVED_PASSWORD_SOURCE);
    assert!(engine
        .account_mfa_source(&server.id, server.auth_epoch)
        .is_err());
    configure(&engine, &server, false);
    assert!(engine
        .bind_credential_source(
            &server.id,
            server.auth_epoch,
            fence,
            "fixture-account",
            source
        )
        .is_err());
    assert_eq!(
        engine.account_auth_result(&server.id, server.auth_epoch, fence, source, 0),
        -2
    );

    let manual = engine
        .account_manual_login(&server.id, server.auth_epoch, false)
        .unwrap();
    assert_eq!(
        engine.account_auth_result(&server.id, server.auth_epoch, manual, PASSWORD_SOURCE, 1),
        1
    );
    let (_, manual) = engine
        .account_mfa_source(&server.id, server.auth_epoch)
        .unwrap();
    configure(&engine, &server, false);
    assert!(lock(&engine.accounts).unwrap().current(&server.id, manual));
    assert!(engine
        .bind_credential_source(
            &server.id,
            server.auth_epoch,
            manual,
            "fixture-account",
            PASSWORD_SOURCE
        )
        .is_ok());
    assert_eq!(
        engine.account_auth_result(&server.id, server.auth_epoch, manual, PASSWORD_SOURCE, 0),
        0
    );
}

#[test]
fn background_session_restore_does_not_consume_unissued_startup_or_gain_new_permissions() {
    let (_dir, engine, server) = saved_engine();
    engine.select_server(&server.id, true).unwrap();
    // No trusted device facts yet: still forbidden, but must not steal the later foreground startup.
    assert_eq!(
        engine.restore(&server.id, server.auth_epoch, b"nfs_fixture", true),
        -2
    );
    assert_eq!(view(&engine, &server)["startupAttempted"], false);
    device(&engine, false, false, true);
    let fence = engine
        .account_manual_login(&server.id, server.auth_epoch, true)
        .unwrap();
    device(&engine, false, false, true);
    assert!(lock(&engine.accounts).unwrap().current(&server.id, fence));
    device(&engine, false, true, true);
    assert!(!lock(&engine.accounts).unwrap().current(&server.id, fence));
    device(&engine, true, false, true);
    assert_eq!(view(&engine, &server)["startupEligible"], true);
    assert!(!engine.services.is_verified(&server.id, server.auth_epoch));
}

#[test]
fn vault_receipts_are_complete_native_only_and_history_is_not_sufficient_proof() {
    let (_dir, engine, server) = saved_engine();
    for (user, password) in [(true, false), (false, true)] {
        assert_eq!(
            engine.credentials_saved(&server.id, server.auth_epoch, user, password, true),
            -1
        );
    }
    assert_eq!(
        engine.credentials_saved(&server.id, server.auth_epoch, true, true, false),
        -4
    );
    assert_eq!(
        engine.credentials_saved(&server.id, server.auth_epoch, true, true, true),
        -2
    );
    assert_eq!(
        json_call(
            &engine,
            json!({"op":"credentials.saved","serverId":server.id,
        "authEpoch":server.auth_epoch,"username":"not-a-secret","password":"not-a-secret"}),
            true
        )["error"],
        "unknownOperation"
    );
    assert_eq!(
        engine.credentials_saved(&server.id, server.auth_epoch + 1, false, false, true),
        -2
    );
    assert_eq!(
        engine.credentials_saved(&server.id, server.auth_epoch, false, false, true),
        0
    );
    let metadata = view(&engine, &server);
    assert_eq!(metadata["credentialsSaved"], false);
    assert_eq!(metadata["savedCredentialsSource"], Value::Null);
    assert_eq!(metadata["startupAutoLogin"], true);
    for key in ["password", "username", "token", "session"] {
        assert!(metadata.get(key).is_none());
    }
}

#[test]
fn same_subject_sources_coexist_but_cannot_change_subject_or_grant_service_access() {
    let (_dir, engine, server) = saved_engine();
    let mut registry = lock(&engine.registry).unwrap();
    registry.select(&server.id, true).unwrap();
    let opened = registry
        .reserve(&server.id, server.auth_epoch, "web")
        .unwrap();
    assert!(opened.web_enabled && opened.native_enabled);
    let shared = registry
        .bind_source(
            &server.id,
            server.auth_epoch,
            "fixture-account",
            Some(WEB_SOURCE),
        )
        .unwrap();
    assert_eq!(shared.credential_source.as_deref(), Some(WEB_SOURCE));
    assert!(shared.web_session_authorized);
    assert_eq!(
        registry
            .bind_source(
                &server.id,
                server.auth_epoch,
                "other-account",
                Some(WEB_SOURCE)
            )
            .unwrap_err(),
        "identityChanged"
    );
    let resumed = registry
        .bind_source(
            &server.id,
            server.auth_epoch,
            "fixture-account",
            Some(SESSION_SOURCE),
        )
        .unwrap();
    assert!(resumed.web_session_authorized);
    assert_eq!(
        resumed.saved_credentials_source.as_deref(),
        Some(PASSWORD_SOURCE)
    );
    drop(registry);
    assert!(!engine.services.is_verified(&server.id, server.auth_epoch));
    configure(&engine, &server, false);
    let pending = engine.begin_cleanup(&server.id, false).unwrap();
    let cleared = engine.server(&server.id).unwrap();
    assert!(!cleared.credentials_saved && !cleared.web_session_authorized);
    assert!(cleared.credential_source.is_none() && cleared.saved_credentials_source.is_none());
    assert!(!cleared.startup_auto_login);
    let clean = engine
        .finish_cleanup(&json!({"op":"cleaned","serverId":server.id,
        "authEpoch":pending["authEpoch"],"profile":pending["profile"]}))
        .unwrap();
    assert_ne!(clean["profile"], server.profile);
    assert_eq!(clean["webEnabled"], false);
    assert_eq!(clean["nativeEnabled"], false);
    assert_eq!(clean["startupAutoLogin"], false);
}

#[test]
fn candidate_and_settings_admission_rejects_wrong_partitions_and_json_secrets() {
    let (_dir, engine, server) = saved_engine();
    engine.select_server(&server.id, true).unwrap();
    let profile = server.profile.as_bytes();
    let mount = server.url.as_bytes();
    assert_eq!(
        engine.webview_session(
            &server.id,
            server.auth_epoch,
            profile,
            mount,
            b"nfs_fixture",
            true
        ),
        -2
    );
    lock(&engine.registry)
        .unwrap()
        .reserve(&server.id, server.auth_epoch, "web")
        .unwrap();
    assert_eq!(
        engine.webview_session(
            &server.id,
            server.auth_epoch,
            profile,
            b"https://account-fixture.invalid/other/",
            b"nfs_fixture",
            true
        ),
        -2
    );
    assert_eq!(
        engine.webview_session(
            &server.id,
            server.auth_epoch,
            b"00000000000000000000000000000000",
            mount,
            b"nfs_fixture",
            true
        ),
        -2
    );
    assert_eq!(
        engine.webview_session(
            &server.id,
            server.auth_epoch,
            profile,
            mount,
            b"nfs_fixture",
            false
        ),
        -4
    );
    assert_eq!(
        engine.webview_session(
            &server.id,
            server.auth_epoch + 1,
            profile,
            mount,
            b"nfs_fixture",
            true
        ),
        -2
    );
    for token in [
        b"header.payload.signature".as_slice(),
        b"oauth2_token",
        b"share_fixture",
        b"mfa_fixture",
    ] {
        assert_eq!(
            engine.webview_session(&server.id, server.auth_epoch, profile, mount, token, true),
            -1
        );
    }
    let metadata = view(&engine, &server);
    assert_eq!(metadata["webSessionAuthorized"], false);
    for request in [
        json!({"op":"account.get","serverId":server.id,"token":"untrusted"}),
        json!({"op":"account.configure","serverId":server.id,"authEpoch":server.auth_epoch,"startupAutoLogin":true,"credentialsSaved":true}),
    ] {
        assert_eq!(
            json_call(&engine, request, false)["error"],
            "invalidRequestFields"
        );
    }
    assert_eq!(
        json_call(
            &engine,
            json!({"op":"account.configure","serverId":server.id,
        "authEpoch":server.auth_epoch+1,"startupAutoLogin":false}),
            false
        )["error"],
        "staleIdentity"
    );
}

#[test]
fn captured_then_cancelled_or_locked_requests_never_reach_http_on_first_entry() {
    use std::{io::ErrorKind, net::TcpListener};
    for reason in [
        "cancel",
        "lock",
        "offline",
        "disconnect",
        "anotherAdmission",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/mount/", listener.local_addr().unwrap());
        let dir = tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let record = json_call(&engine, json!({"op":"add","url":url}), false);
        assert_eq!(record["ok"], true);
        let id = record["data"]["id"].as_str().unwrap();
        let epoch = record["data"]["authEpoch"].as_u64().unwrap();
        engine.select_server(id, true).unwrap(); // Locked: selecting must defer its public probe.
        let server = lock(&engine.registry)
            .unwrap()
            .reserve(id, epoch, "web")
            .unwrap();
        device(&engine, true, false, true); // No visible panes: still no preload/probe request.
        let before = json_call(&engine, json!({"op":"service.status","serverId":id}), false);
        assert_eq!(before["data"]["probe"], "deferred");
        let captured = engine.auth_fence(id, epoch);
        assert!(captured > 0);
        match reason {
            "cancel" => assert_eq!(engine.cancel_auth(id, epoch), 0),
            "lock" => device(&engine, true, true, true),
            "offline" => device(&engine, true, false, false),
            "disconnect" => {
                device(&engine, true, true, true);
                engine.select_server(id, false).unwrap();
                engine.select_server(id, true).unwrap();
            }
            "anotherAdmission" => {
                engine
                    .account_manual_login_at(id, epoch, false, Some(captured))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        if matches!(reason, "lock" | "offline" | "disconnect") {
            device(&engine, true, false, true);
        }
        assert_eq!(
            engine.authenticate_guarded(
                id,
                epoch,
                captured,
                b"fixture-user",
                b"fixture-pass",
                true
            ),
            -2,
            "{reason}"
        );
        assert_eq!(
            engine.restore_guarded(id, epoch, captured, b"nfs_fixture", true),
            -2,
            "{reason}"
        );
        assert_eq!(
            engine.webview_session_guarded(
                id,
                epoch,
                captured,
                server.profile.as_bytes(),
                url.as_bytes(),
                b"nfs_fixture",
                true
            ),
            -2,
            "{reason}"
        );
        assert!(!engine.services.is_verified(id, epoch));
        assert!(engine.server(id).unwrap().user_id.is_none());
        // The listener has observed zero connections, hence zero probe/login/me HTTP requests.
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            ErrorKind::WouldBlock,
            "{reason}"
        );
    }
}

#[test]
fn guarded_admission_is_single_use_and_startup_disable_before_entry_is_terminal() {
    let (_dir, engine, server) = saved_engine();
    let attempt = grant(&engine, &server);
    let captured = engine.auth_fence(&server.id, server.auth_epoch);
    let admitted = engine
        .account_manual_login_at(&server.id, server.auth_epoch, false, Some(captured))
        .unwrap();
    assert_ne!(captured, admitted);
    assert!(engine
        .account_manual_login_at(&server.id, server.auth_epoch, false, Some(captured))
        .is_err());
    assert_eq!(
        engine.startup_restore(&server.id, server.auth_epoch, attempt, b""),
        -2
    );

    let (_other_dir, other, record) = saved_engine();
    let attempt = grant(&other, &record);
    configure(&other, &record, false);
    assert_eq!(
        other.startup_restore(&record.id, record.auth_epoch, attempt, b"nfs_fixture"),
        -2
    );
    assert_eq!(
        other.startup_authenticate(&record.id, record.auth_epoch, attempt, b"u", b"p"),
        -2
    );
    assert_eq!(
        other.authenticate_guarded(&record.id, record.auth_epoch, 0, b"u", b"p", true),
        -1
    );
}

#[test]
fn precise_session_retirement_is_native_only_and_nonmatches_do_not_burn_other_grants() {
    let (_dir, engine, server) = saved_engine();
    let attempt = grant(&engine, &server);
    let before = engine.auth_fence(&server.id, server.auth_epoch);
    for digest in [vec![], vec![0; 31], vec![0; 33], vec![b'0'; 64]] {
        assert_eq!(
            engine.retire_web_session(&server.id, server.auth_epoch, &digest),
            -1
        );
    }
    assert_eq!(
        engine.retire_web_session(&server.id, server.auth_epoch + 1, &[0; 32]),
        0
    );
    assert_eq!(
        engine.retire_web_session(
            "ffffffffffffffffffffffffffffffff",
            server.auth_epoch,
            &[0; 32]
        ),
        0
    );
    assert_eq!(
        engine.retire_web_session(&server.id, server.auth_epoch, &[0; 32]),
        0
    );
    assert_eq!(engine.auth_fence(&server.id, server.auth_epoch), before);
    assert!(engine.server(&server.id).unwrap().credentials_saved);
    // A failed exact retirement is not a broad cancel or an automatic-login preference edit.
    assert_eq!(
        engine.startup_restore(&server.id, server.auth_epoch, attempt, b""),
        3
    );
    for native in [false, true] {
        assert_eq!(
            json_call(
                &engine,
                json!({"op":"retire_web_session","serverId":server.id,
            "authEpoch":server.auth_epoch,"digest":"not-a-native-byte-parameter"}),
                native
            )["error"],
            "unknownOperation"
        );
    }
    engine.shutdown();
    assert_eq!(
        engine.retire_web_session(&server.id, server.auth_epoch, &[0; 32]),
        -2
    );
}
