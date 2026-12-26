use super::*;
use connector_net::fixtures::SyntheticReply;
use sha2::{Digest, Sha256};
use tempfile::{tempdir, TempDir};
use tokio::sync::Notify;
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
fn retirement_digest(token: &[u8]) -> [u8; 32] {
    Sha256::digest(token).into()
}
fn assert_session(s: &Services, id: &str, epoch: u64, token: &[u8]) {
    let mut exported = [77; 16384];
    assert_eq!(
        s.session_copy(id, epoch, &mut exported, true),
        token.len() as i32
    );
    assert_eq!(&exported[..token.len()], token);
    assert!(exported[token.len()..].iter().all(|b| *b == 0));
}
fn assert_requested(s: &Services, started: &Notify) {
    s.driver.handle.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), started.notified())
            .await
            .expect("the fixture request must actually reach the selected mount")
    });
}
fn set_follow(p: &mut PolicyStore, enabled: bool) {
    let revision = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    p.dispatch(
        &json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"autoFollowActive":enabled,"autoFollowUnread":false}}),
    )
    .unwrap();
}
fn fixture(script: Vec<SyntheticReply>) -> (TempDir, Services) {
    let dir = tempdir().unwrap();
    let mut policy = PolicyStore::open(dir.path()).unwrap();
    // Existing command-sequence fixtures script only the explicitly requested reads.
    set_follow(&mut policy, false);
    let policy = Arc::new(Mutex::new(policy));
    let n = Network::scripted_fixture(script).unwrap();
    let services = Services::new(dir.path(), policy, n).unwrap();
    (dir, services)
}
fn device(s: &Services, locked: bool, online: bool, foreground: bool) {
    let r = json!({"op":"device.update","locked":locked,"online":online,"foreground":foreground,"powerSaving":false});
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
fn login_snapshot_never_promotes_historical_subject_or_timestamp_to_proof() {
    let (_dir, s) = fixture(vec![]);
    device(&s, false, true, false);
    s.select(ID, URL, 7, Some("historical-account")).unwrap();
    let scope = s.core.scope(ID).unwrap();
    {
        let mut st = lock(&scope.state);
        st.verified = true;
        st.verified_at = Some(1700000000000);
        st.auth_until = Some(Instant::now() + TOKEN_TTL);
        st.login_state = LoginState::Verified;
    }
    let snapshot = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(snapshot.login_state, LoginState::Unverified);
    assert_eq!(snapshot.verified_at, Some(1700000000000));
    assert!(s.login_snapshot(ID, 8).is_err());
    let status = s
        .request(&json!({"op":"service.status","serverId":ID}))
        .unwrap();
    assert_eq!(status["verified"], false);
    assert_eq!(status["loginState"], "unverified");
    assert_eq!(status["probe"], "deferred");
    device(&s, false, false, false);
    let offline = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(offline.login_state, LoginState::Offline);
    assert_eq!(offline.verified_at, snapshot.verified_at);
    device(&s, true, false, false);
    let locked = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(locked.login_state, LoginState::Locked);
    assert_eq!(locked.verified_at, None);
}

#[test]
fn local_verification_expiry_is_not_server_sign_out() {
    let mut script = probe();
    script.push(me("account"));
    let (_dir, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, None).unwrap();
    assert_eq!(s.restore(ID, 7, b"nfs_fixture", true, |_| Ok(())), 0);
    let before = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(before.login_state, LoginState::Verified);
    let scope = s.core.scope(ID).unwrap();
    lock(&scope.state).auth_until = Some(Instant::now() - Duration::from_millis(1));
    let after = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(after.login_state, LoginState::Expired);
    assert_eq!(after.verified_at, before.verified_at);
    assert!(!s.is_verified(ID, 7));
    let status = s
        .request(&json!({"op":"service.status","serverId":ID}))
        .unwrap();
    assert_eq!(status["verified"], false);
    assert_eq!(status["loginState"], "expired");
    assert_eq!(status["tracking"], Value::Null);
    assert_eq!(status["feed"], Value::Null);
}

#[test]
fn expired_mfa_challenge_cannot_grant_identity_or_be_replayed() {
    let mut script = probe();
    script.push(reply(
        "POST",
        "api/auth/login",
        json!({"mfaRequired":true,"mfaToken":"fixture-challenge","methods":["totp"]}),
    ));
    let (_dir, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, None).unwrap();
    assert_eq!(
        s.authenticate(ID, 7, b"fixture", b"fixture-password", true, |_| panic!()),
        1
    );
    let scope = s.core.scope(ID).unwrap();
    lock(&scope.state).challenge.as_mut().unwrap().1 = Instant::now() - Duration::from_millis(1);
    assert_eq!(
        s.login_snapshot(ID, 7).unwrap().login_state,
        LoginState::Expired
    );
    assert_eq!(s.mfa(ID, 7, 1, b"123456", true, |_| panic!()), -2);
    assert_eq!(
        s.login_snapshot(ID, 7).unwrap().login_state,
        LoginState::Expired
    );
    assert_eq!(s.login_snapshot(ID, 7).unwrap().verified_at, None);
    assert!(!s.is_verified(ID, 7));
}

#[test]
fn authentication_denial_and_service_failure_have_distinct_login_states() {
    for (code, state) in [
        (401, LoginState::SignedOut),
        (403, LoginState::Unavailable),
        (503, LoginState::Unavailable),
    ] {
        let mut script = probe();
        script.push(
            SyntheticReply::json("GET", "/mount/api/auth/me", code, "{\"error\":\"fixture\"}")
                .unwrap(),
        );
        let (_dir, s) = fixture(script);
        device(&s, false, true, true);
        s.select(ID, URL, 7, Some("account")).unwrap();
        assert!(s.restore(ID, 7, b"nfs_fixture", true, |_| panic!()) < 0);
        assert_eq!(s.login_snapshot(ID, 7).unwrap().login_state, state);
        assert_eq!(s.login_snapshot(ID, 7).unwrap().verified_at, None);
        assert!(!s.is_verified(ID, 7));
    }
}

#[test]
fn every_webview_candidate_rechecks_me_even_with_an_existing_verified_session() {
    let checks: Vec<_> = (0..3).map(|_| Arc::new(Notify::new())).collect();
    let mut script = Vec::new();
    for check in &checks {
        script.extend(probe());
        script.push(me("account").notify_started(check.clone()));
    }
    let (_dir, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, Some("account")).unwrap();
    let tokens = [
        b"nfs_fixture".to_vec(),
        b"nfs_fixture".to_vec(),
        format!("nfs_{}", "Az0-_".repeat(818) + "Az").into_bytes(),
    ];
    assert_eq!(tokens[2].len(), 4096);
    let mut binds = 0;
    for (index, token) in tokens.iter().enumerate() {
        let bind = |subject: &str| {
            assert_eq!(subject, "account");
            binds += 1;
            Ok(())
        };
        let rc = if index == 0 {
            s.restore(ID, 7, token, true, bind)
        } else {
            s.webview_session(ID, 7, token, true, bind)
        };
        assert_eq!(rc, 0);
        assert_requested(&s, &checks[index]);
        assert!(s.is_verified(ID, 7));
        let mut exported = [0; 16384];
        assert_eq!(
            s.session_copy(ID, 7, &mut exported, true),
            token.len() as i32
        );
        assert_eq!(&exported[..token.len()], token.as_slice());
    }
    assert_eq!(binds, 3);
}

#[test]
fn a_webview_account_change_discards_old_proof_instead_of_reusing_success() {
    let changed = Arc::new(Notify::new());
    let mut script = probe();
    script.push(me("account"));
    script.extend(probe());
    script.push(me("other-account").notify_started(changed.clone()));
    let (_dir, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, Some("account")).unwrap();
    assert_eq!(s.webview_session(ID, 7, b"nfs_first", true, |_| Ok(())), 0);
    assert!(s.is_verified(ID, 7));
    assert_eq!(
        s.webview_session(ID, 7, b"nfs_other", true, |_| {
            panic!("mismatch must not bind")
        }),
        -7
    );
    assert_requested(&s, &changed);
    assert!(!s.is_verified(ID, 7));
    let snapshot = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(snapshot.login_state, LoginState::Mismatch);
    assert_eq!(snapshot.verified_at, None);
    let scope = s.core.scope(ID).unwrap();
    let st = lock(&scope.state);
    assert_eq!(st.bound.as_deref(), Some("account"));
    assert!(st.net.is_none() && st.private.is_none() && st.auth_until.is_none());
    drop(st);
    let mut exported = [77; 16384];
    assert_eq!(s.session_copy(ID, 7, &mut exported, true), -2);
    assert!(exported.iter().all(|b| *b == 0));
}

#[test]
fn foreground_session_inputs_reject_jwt_restricted_oauth_and_malformed_tokens_without_me() {
    let mut invalid: Vec<Vec<u8>> = [
        "",
        "nfs_",
        "NFS_fixture",
        "nfs_a+b",
        "nfs_a/b",
        "nfs_a=b",
        "nfs_a.b",
        " nfs_a",
        "nfs_a ",
        "nfs_a\n",
        "nfs_中文",
        "nfr_restricted",
        "nfo_oauth",
        "nfm_challenge",
        "oauth_fixture",
        "share_fixture",
        "mfa_fixture",
        "a.b.c",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhY2NvdW50In0.fixture",
        "Bearer nfs_fixture",
        "{\"token\":\"nfs_fixture\"}",
    ]
    .into_iter()
    .map(|token| token.as_bytes().to_vec())
    .collect();
    invalid.push(b"nfs_a\0".to_vec());
    invalid.push(b"nfs_\xff".to_vec());
    let mut oversized = b"nfs_".to_vec();
    oversized.resize(4097, b'a');
    invalid.push(oversized);
    for startup in [false, true] {
        let checked = Arc::new(Notify::new());
        let mut script = probe();
        script.push(me("account").notify_started(checked.clone()));
        let (_dir, s) = fixture(script);
        device(&s, false, true, true);
        s.select(ID, URL, 7, Some("account")).unwrap();
        for (index, token) in invalid.iter().enumerate() {
            let rc = if startup {
                s.startup_restore(ID, 7, token, true, |_| {
                    panic!("invalid input must not bind")
                })
            } else {
                s.webview_session(ID, 7, token, true, |_| {
                    panic!("invalid input must not bind")
                })
            };
            assert_eq!(rc, -1, "startup: {startup}, case: {index}");
        }
        let declined = if startup {
            s.startup_restore(ID, 7, b"nfs_a", false, |_| panic!())
        } else {
            s.webview_session(ID, 7, b"nfs_a", false, |_| panic!())
        };
        assert_eq!(declined, -1);
        assert!(!s.is_verified(ID, 7));
        // The only scripted /me is still available: none of the rejected inputs sent it.
        let accepted = if startup {
            s.startup_restore(ID, 7, b"nfs_a", true, |_| Ok(()))
        } else {
            s.webview_session(ID, 7, b"nfs_a", true, |_| Ok(()))
        };
        assert_eq!(accepted, 0);
        assert_requested(&s, &checked);
    }
}

#[test]
fn foreground_sessions_require_unlocked_online_foreground_and_the_selected_epoch() {
    for startup in [false, true] {
        let blocked_facts = [
            (true, true, true),
            (false, false, true),
            (false, true, false),
        ];
        for (locked, online, foreground) in blocked_facts {
            let mut script = probe();
            script.push(me("account"));
            let (_dir, s) = fixture(script);
            device(&s, locked, online, foreground);
            s.select(ID, URL, 7, Some("account")).unwrap();
            let attempt = |id: &str, epoch: u64| {
                if startup {
                    s.startup_restore(id, epoch, b"nfs_fixture", true, |_| {
                        panic!("blocked auth must not bind")
                    })
                } else {
                    s.webview_session(id, epoch, b"nfs_fixture", true, |_| {
                        panic!("blocked auth must not bind")
                    })
                }
            };
            assert_eq!(attempt(ID, 7), -2);
            let scope = s.core.scope(ID).unwrap();
            assert!(lock(&scope.state).net.is_none());
            assert!(!lock(&scope.state).auth_busy);
            device(&s, false, true, true);
            assert_eq!(attempt(ID, 8), -2);
            assert_eq!(attempt(ID, 0), -1);
            assert_eq!(attempt(ID, MAX_EPOCH + 1), -1);
            assert_eq!(attempt(OTHER, 7), -2);
            assert_eq!(attempt("invalid", 7), -1);
            let accepted = if startup {
                s.startup_restore(ID, 7, b"nfs_fixture", true, |_| Ok(()))
            } else {
                s.webview_session(ID, 7, b"nfs_fixture", true, |_| Ok(()))
            };
            assert_eq!(accepted, 0);
            assert!(s.is_verified(ID, 7));
        }
    }
}

#[test]
fn only_startup_invalid_session_allows_a_controlled_fallback() {
    for code in ["SESSION_REQUIRED", "UNAUTHORIZED"] {
        for mode in 0..3 {
            let mut script = probe();
            script.push(
                SyntheticReply::json(
                    "GET",
                    "/mount/api/auth/me",
                    401,
                    &json!({"code":code}).to_string(),
                )
                .unwrap(),
            );
            let (_dir, s) = fixture(script);
            device(&s, false, true, true);
            s.select(ID, URL, 7, Some("account")).unwrap();
            let rc = match mode {
                0 => s.restore(ID, 7, b"nfs_fixture", true, |_| panic!()),
                1 => s.webview_session(ID, 7, b"nfs_fixture", true, |_| panic!()),
                _ => s.startup_restore(ID, 7, b"nfs_fixture", true, |_| panic!()),
            };
            assert_eq!(rc, if mode == 2 { 3 } else { -4 });
            assert_eq!(
                s.login_snapshot(ID, 7).unwrap().login_state,
                LoginState::SignedOut
            );
            assert!(!s.is_verified(ID, 7));
            assert!(lock(&s.core.scope(ID).unwrap().state).net.is_none());
        }
    }
}

#[test]
fn opaque_session_expiry_or_revocation_only_allows_startup_fallback() {
    for error in ["Token expired", "Session revoked"] {
        for mode in 0..3 {
            let checked = Arc::new(Notify::new());
            let mut script = probe();
            script.push(
                SyntheticReply::json(
                    "GET",
                    "/mount/api/auth/me",
                    401,
                    &json!({"code":"TOKEN_EXPIRED","error":error}).to_string(),
                )
                .unwrap()
                .notify_started(checked.clone()),
            );
            let (_dir, s) = fixture(script);
            device(&s, false, true, true);
            s.select(ID, URL, 7, Some("account")).unwrap();
            let rc = match mode {
                0 => s.restore(ID, 7, b"nfs_fixture", true, |_| panic!()),
                1 => s.webview_session(ID, 7, b"nfs_fixture", true, |_| panic!()),
                _ => s.startup_restore(ID, 7, b"nfs_fixture", true, |_| panic!()),
            };
            // Both descriptions share the same wire code. Only the strictly opaque
            // startup entry may report a dead credential to its one-use fallback controller.
            assert_eq!(rc, if mode == 2 { 3 } else { -4 });
            assert_requested(&s, &checked);
            assert_eq!(
                s.login_snapshot(ID, 7).unwrap().login_state,
                LoginState::SignedOut
            );
            assert!(!s.is_verified(ID, 7));
            let scope = s.core.scope(ID).unwrap();
            let st = lock(&scope.state);
            assert!(st.net.is_none() && st.private.is_none() && st.auth_until.is_none());
            assert!(!st.auth_busy);
        }
    }
}

#[test]
fn expired_legacy_jwt_is_rejected_before_startup_me_and_normal_restore_remains_denied() {
    const JWT: &[u8] = b"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhY2NvdW50In0.fixture";
    let checked = Arc::new(Notify::new());
    let mut script = probe();
    script.push(
        SyntheticReply::json(
            "GET",
            "/mount/api/auth/me",
            401,
            "{\"code\":\"TOKEN_EXPIRED\",\"error\":\"Token expired\"}",
        )
        .unwrap()
        .notify_started(checked.clone()),
    );
    let (_dir, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, Some("account")).unwrap();
    assert_eq!(s.startup_restore(ID, 7, JWT, true, |_| panic!()), -1);
    assert!(!s.is_verified(ID, 7));
    // The sole /me reply remains available to the legacy restore path: startup did not consume it.
    assert_eq!(s.restore(ID, 7, JWT, true, |_| panic!()), -4);
    assert_requested(&s, &checked);
    assert_eq!(
        s.login_snapshot(ID, 7).unwrap().login_state,
        LoginState::SignedOut
    );
    assert!(!s.is_verified(ID, 7));
}

#[test]
fn startup_unknown_forbidden_proxy_mfa_and_other_failures_never_allow_fallback() {
    for (status, body, expected) in [
        (401, json!({"error":"fixture"}), -4),
        // Descriptions and internal catalog keys do not substitute for recognized wire codes.
        (401, json!({"error":"Token expired"}), -4),
        (401, json!({"error":"Session revoked"}), -4),
        (401, json!({"code":"SESSION_REVOKED"}), -4),
        (401, json!({"code":"TOKEN_INVALID"}), -4),
        (401, json!({"code":"USER_GONE"}), -4),
        (401, json!({"code":"STEP_UP_REQUIRED"}), -4),
        (401, json!({"code":"MFA_REQUIRED"}), -4),
        (401, json!({"code":"MFA_TOKEN_INVALID"}), -4),
        (403, json!({"code":"SESSION_REQUIRED"}), -4),
        (407, json!({"code":"SESSION_REQUIRED"}), -3),
        (408, json!({"code":"SESSION_REQUIRED"}), -3),
        (429, json!({"code":"SESSION_REQUIRED"}), -5),
        (503, json!({"code":"SESSION_REQUIRED"}), -3),
        (
            200,
            json!({"mfaRequired":true,"mfaToken":"fixture","methods":["totp"]}),
            -3,
        ),
        (200, json!({"id":"other-account"}), -7),
    ] {
        let mut script = probe();
        script.push(
            SyntheticReply::json("GET", "/mount/api/auth/me", status, &body.to_string()).unwrap(),
        );
        let (_dir, s) = fixture(script);
        device(&s, false, true, true);
        s.select(ID, URL, 7, Some("account")).unwrap();
        assert_eq!(
            s.startup_restore(ID, 7, b"nfs_fixture", true, |_| panic!()),
            expected
        );
        assert!(!s.is_verified(ID, 7));
        let scope = s.core.scope(ID).unwrap();
        let st = lock(&scope.state);
        assert!(st.net.is_none() && st.private.is_none() && st.auth_until.is_none());
        assert!(!st.auth_busy);
    }
}

#[test]
fn cancel_auth_fences_late_foreground_results_without_cancelling_a_new_generation() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    for (startup, invalid_session) in [(false, false), (true, false), (true, true)] {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let mut script = probe();
        let delayed = if invalid_session {
            SyntheticReply::json(
                "GET",
                "/mount/api/auth/me",
                401,
                "{\"code\":\"SESSION_REQUIRED\"}",
            )
            .unwrap()
        } else {
            me("late-account")
        };
        script.push(
            delayed
                .notify_started(started.clone())
                .wait_for(release.clone()),
        );
        script.extend(probe());
        script.push(me("current-account"));
        let (_dir, s) = fixture(script);
        let s = Arc::new(s);
        device(&s, false, true, true);
        s.select(ID, URL, 7, None).unwrap();
        let binds = Arc::new(AtomicUsize::new(0));
        let (done, result) = mpsc::channel();
        let worker = s.clone();
        let writes = binds.clone();
        let thread = std::thread::spawn(move || {
            let bind = |_: &str| {
                writes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            };
            let rc = if startup {
                worker.startup_restore(ID, 7, b"nfs_late", true, bind)
            } else {
                worker.webview_session(ID, 7, b"nfs_late", true, bind)
            };
            done.send(rc).unwrap();
        });
        assert_requested(&s, &started);
        let scope = s.core.scope(ID).unwrap();
        let generation = lock(&scope.state).generation;
        assert!(lock(&scope.state).auth_busy);
        let overlap = if startup {
            s.startup_restore(ID, 7, b"nfs_other", true, |_| panic!())
        } else {
            s.webview_session(ID, 7, b"nfs_other", true, |_| panic!())
        };
        assert_eq!(
            overlap, -6,
            "different candidates must not join a server-wide success"
        );
        assert_eq!(s.cancel_auth(OTHER, 7), Err("staleIdentity".into()));
        assert_eq!(s.cancel_auth(ID, 8), Err("staleIdentity".into()));
        assert_eq!(lock(&scope.state).generation, generation);
        assert!(lock(&scope.state).auth_busy);
        s.cancel_auth(ID, 7).unwrap();
        assert!(lock(&scope.state).generation > generation);
        assert!(!lock(&scope.state).auth_busy);
        assert!(!s.is_verified(ID, 7));
        // Cancellation must return without waiting for the server to release its response.
        assert_eq!(result.recv_timeout(Duration::from_secs(2)).unwrap(), -2);
        assert_eq!(binds.load(Ordering::SeqCst), 0);
        assert_eq!(
            s.webview_session(ID, 7, b"nfs_current", true, |subject| {
                assert_eq!(subject, "current-account");
                Ok(())
            }),
            0
        );
        release.notify_one();
        thread.join().unwrap();
        assert_eq!(binds.load(Ordering::SeqCst), 0);
        assert!(s.is_verified(ID, 7));
        assert_eq!(lock(&scope.state).bound.as_deref(), Some("current-account"));
    }
}

#[test]
fn retire_web_session_preserves_password_and_mfa_proofs_even_when_the_token_is_reused() {
    use std::sync::mpsc;
    for mfa in [false, true] {
        for reuse_token in [false, true] {
            let native_token = if reuse_token { "nfs_A" } else { "nfs_B" };
            let started = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let mut script = probe();
            script.push(me("account"));
            script.extend(probe());
            if mfa {
                script.push(reply(
                    "POST",
                    "api/auth/login",
                    json!({
                        "mfaRequired":true,"mfaToken":"fixture-challenge","methods":["totp"]
                    }),
                ));
                script.push(reply(
                    "POST",
                    "api/auth/mfa/verify",
                    json!({"token":native_token}),
                ));
            } else {
                script.push(reply(
                    "POST",
                    "api/auth/login",
                    json!({"token":native_token}),
                ));
            }
            script.push(
                me("account")
                    .notify_started(started.clone())
                    .wait_for(release.clone()),
            );
            let (_dir, s) = fixture(script);
            let s = Arc::new(s);
            device(&s, false, true, true);
            s.select(ID, URL, 7, Some("account")).unwrap();
            assert_eq!(s.webview_session(ID, 7, b"nfs_A", true, |_| Ok(())), 0);
            assert_session(&s, ID, 7, b"nfs_A");
            // Native authentication starts after explicitly retiring the old login, not by
            // faking a State flag or transplanting a token into a verified transport.
            s.cancel_auth(ID, 7).unwrap();
            let (done, result) = mpsc::channel();
            let worker = s.clone();
            let thread = std::thread::spawn(move || {
                let bind = |subject: &str| {
                    assert_eq!(subject, "account");
                    Ok(())
                };
                let rc = if mfa {
                    assert_eq!(
                        worker.authenticate(
                            ID,
                            7,
                            b"fixture",
                            b"fixture-password",
                            true,
                            |_| panic!()
                        ),
                        1
                    );
                    worker.mfa(ID, 7, 1, b"123456", true, bind)
                } else {
                    worker.authenticate(ID, 7, b"fixture", b"fixture-password", true, bind)
                };
                done.send(rc).unwrap();
            });
            assert_requested(&s, &started);
            let scope = s.core.scope(ID).unwrap();
            let generation = lock(&scope.state).generation;
            assert!(lock(&scope.state).auth_busy);
            assert_eq!(
                lock(&scope.state).session_retirement.pending_restore_digest,
                None
            );
            let digest = retirement_digest(b"nfs_A");
            assert_eq!(
                s.retire_web_session(ID, 7, &digest, || panic!(
                    "native auth is not a restore candidate"
                )),
                0
            );
            assert_eq!(lock(&scope.state).generation, generation);
            assert!(lock(&scope.state).auth_busy);
            release.notify_one();
            assert_eq!(result.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
            thread.join().unwrap();
            assert!(s.is_verified(ID, 7));
            assert_session(&s, ID, 7, native_token.as_bytes());
            assert!(!lock(&scope.state).session_retirement.published_from_restore);
            assert_eq!(
                s.retire_web_session(ID, 7, &digest, || panic!(
                    "native proof must not be retired"
                )),
                0
            );
            assert!(s.is_verified(ID, 7));
            assert_session(&s, ID, 7, native_token.as_bytes());
        }
    }
}

#[test]
fn retire_web_session_revokes_only_the_exact_published_restore_credential_once() {
    for mode in 0..3 {
        let mut script = probe();
        script.push(me("account"));
        let (_dir, s) = fixture(script);
        device(&s, false, true, true);
        s.select(ID, URL, 7, Some("account")).unwrap();
        let rc = match mode {
            0 => s.restore(ID, 7, b"nfs_A", true, |_| Ok(())),
            1 => s.webview_session(ID, 7, b"nfs_A", true, |_| Ok(())),
            _ => s.startup_restore(ID, 7, b"nfs_A", true, |_| Ok(())),
        };
        assert_eq!(rc, 0);
        assert_session(&s, ID, 7, b"nfs_A");
        let scope = s.core.scope(ID).unwrap();
        assert!(lock(&scope.state).session_retirement.published_from_restore);
        assert_eq!(
            lock(&scope.state).session_retirement.pending_restore_digest,
            None
        );
        let digest = retirement_digest(b"nfs_A");
        let mut retired = 0;
        assert_eq!(
            s.retire_web_session(ID, 7, &digest, || {
                retired += 1;
                Ok(true)
            }),
            1
        );
        assert_eq!(retired, 1);
        assert!(!s.is_verified(ID, 7));
        let mut exported = [77; 16384];
        assert_eq!(s.session_copy(ID, 7, &mut exported, true), -2);
        assert!(exported.iter().all(|b| *b == 0));
        assert_eq!(
            lock(&scope.state).session_retirement.pending_restore_digest,
            None
        );
        assert!(!lock(&scope.state).session_retirement.published_from_restore);
        assert_eq!(
            s.retire_web_session(ID, 7, &digest, || panic!("retirement cannot be replayed")),
            0
        );
    }
}

#[test]
fn retire_web_session_accepts_the_input_digest_after_a_renewed_token_is_reverified() {
    for mode in 0..3 {
        let input_me = Arc::new(Notify::new());
        let renewed_me = Arc::new(Notify::new());
        let mut script = probe();
        script.push(
            me("account")
                .header("x-narrafork-session-token", "nfs_B")
                .unwrap()
                .notify_started(input_me.clone()),
        );
        script.push(me("account").notify_started(renewed_me.clone()));
        let (_dir, s) = fixture(script);
        device(&s, false, true, true);
        s.select(ID, URL, 7, Some("account")).unwrap();
        let bind = |subject: &str| {
            assert_eq!(subject, "account");
            Ok(())
        };
        let rc = match mode {
            0 => s.restore(ID, 7, b"nfs_A", true, bind),
            1 => s.webview_session(ID, 7, b"nfs_A", true, bind),
            _ => s.startup_restore(ID, 7, b"nfs_A", true, bind),
        };
        assert_eq!(rc, 0);
        assert_requested(&s, &input_me);
        assert_requested(&s, &renewed_me);
        assert!(s.is_verified(ID, 7));
        assert_session(&s, ID, 7, b"nfs_B");
        let scope = s.core.scope(ID).unwrap();
        let input_digest = retirement_digest(b"nfs_A");
        assert_eq!(
            lock(&scope.state)
                .session_retirement
                .published_restore_input_digest,
            Some(input_digest)
        );
        assert_eq!(s.retire_web_session(ID, 7, &input_digest, || Ok(true)), 1);
        assert!(!s.is_verified(ID, 7));
        assert_eq!(
            lock(&scope.state)
                .session_retirement
                .published_restore_input_digest,
            None
        );
        assert!(!lock(&scope.state).session_retirement.published_from_restore);
        let mut exported = [77; 16384];
        assert_eq!(s.session_copy(ID, 7, &mut exported, true), -2);
        assert!(exported.iter().all(|b| *b == 0));
        for token in [b"nfs_A", b"nfs_B"] {
            assert_eq!(
                s.retire_web_session(ID, 7, &retirement_digest(token), || panic!(
                    "a retired renewal cannot be replayed"
                )),
                0
            );
        }
    }
}

#[test]
fn retire_web_session_does_not_carry_a_renewed_input_into_a_later_restore() {
    use std::sync::mpsc;
    let input_me = Arc::new(Notify::new());
    let renewed_me = Arc::new(Notify::new());
    let next_me = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut script = probe();
    script.push(
        me("account")
            .header("x-narrafork-session-token", "nfs_B")
            .unwrap()
            .notify_started(input_me.clone()),
    );
    script.push(me("account").notify_started(renewed_me.clone()));
    script.extend(probe());
    script.push(
        me("account")
            .notify_started(next_me.clone())
            .wait_for(release.clone()),
    );
    let (_dir, s) = fixture(script);
    let s = Arc::new(s);
    device(&s, false, true, true);
    s.select(ID, URL, 7, Some("account")).unwrap();
    assert_eq!(
        s.webview_session(ID, 7, b"nfs_A", true, |subject| {
            assert_eq!(subject, "account");
            Ok(())
        }),
        0
    );
    assert_requested(&s, &input_me);
    assert_requested(&s, &renewed_me);
    assert_session(&s, ID, 7, b"nfs_B");
    let scope = s.core.scope(ID).unwrap();
    assert_eq!(
        lock(&scope.state)
            .session_retirement
            .published_restore_input_digest,
        Some(retirement_digest(b"nfs_A"))
    );
    let worker = s.clone();
    let (done, result) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let rc = worker.restore(ID, 7, b"nfs_C", true, |subject| {
            assert_eq!(subject, "account");
            Ok(())
        });
        done.send(rc).unwrap();
    });
    assert_requested(&s, &next_me);
    let generation = lock(&scope.state).generation;
    assert!(lock(&scope.state).auth_busy);
    assert_eq!(
        lock(&scope.state).session_retirement.pending_restore_digest,
        Some(retirement_digest(b"nfs_C"))
    );
    assert_eq!(
        lock(&scope.state)
            .session_retirement
            .published_restore_input_digest,
        None
    );
    for token in [b"nfs_A", b"nfs_B"] {
        assert_eq!(
            s.retire_web_session(ID, 7, &retirement_digest(token), || panic!(
                "the old renewal does not own the new candidate"
            )),
            0
        );
    }
    assert_eq!(lock(&scope.state).generation, generation);
    assert!(lock(&scope.state).auth_busy);
    release.notify_one();
    assert_eq!(result.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
    thread.join().unwrap();
    assert!(s.is_verified(ID, 7));
    assert_session(&s, ID, 7, b"nfs_C");
    assert_eq!(
        lock(&scope.state)
            .session_retirement
            .published_restore_input_digest,
        Some(retirement_digest(b"nfs_C"))
    );
    assert_eq!(
        lock(&scope.state).session_retirement.pending_restore_digest,
        None
    );
    for token in [b"nfs_A", b"nfs_B"] {
        assert_eq!(
            s.retire_web_session(ID, 7, &retirement_digest(token), || panic!(
                "a renewal link is not a permanent token alias"
            )),
            0
        );
        assert_session(&s, ID, 7, b"nfs_C");
    }
}

#[test]
fn retire_web_session_clears_a_renewal_link_before_password_or_mfa_reuses_its_token() {
    for mfa in [false, true] {
        let input_me = Arc::new(Notify::new());
        let renewed_me = Arc::new(Notify::new());
        let native_me = Arc::new(Notify::new());
        let mut script = probe();
        script.push(
            me("account")
                .header("x-narrafork-session-token", "nfs_B")
                .unwrap()
                .notify_started(input_me.clone()),
        );
        script.push(me("account").notify_started(renewed_me.clone()));
        script.extend(probe());
        if mfa {
            script.push(reply(
                "POST",
                "api/auth/login",
                json!({
                    "mfaRequired":true,"mfaToken":"fixture-challenge","methods":["totp"]
                }),
            ));
            script.push(reply(
                "POST",
                "api/auth/mfa/verify",
                json!({"token":"nfs_B"}),
            ));
        } else {
            script.push(reply("POST", "api/auth/login", json!({"token":"nfs_B"})));
        }
        script.push(me("account").notify_started(native_me.clone()));
        let (_dir, s) = fixture(script);
        device(&s, false, true, true);
        s.select(ID, URL, 7, Some("account")).unwrap();
        assert_eq!(
            s.webview_session(ID, 7, b"nfs_A", true, |subject| {
                assert_eq!(subject, "account");
                Ok(())
            }),
            0
        );
        assert_requested(&s, &input_me);
        assert_requested(&s, &renewed_me);
        assert_session(&s, ID, 7, b"nfs_B");
        let scope = s.core.scope(ID).unwrap();
        assert_eq!(
            lock(&scope.state)
                .session_retirement
                .published_restore_input_digest,
            Some(retirement_digest(b"nfs_A"))
        );
        s.cancel_auth(ID, 7).unwrap();
        assert_eq!(
            lock(&scope.state)
                .session_retirement
                .published_restore_input_digest,
            None
        );
        let bind = |subject: &str| {
            assert_eq!(subject, "account");
            Ok(())
        };
        let rc = if mfa {
            assert_eq!(
                s.authenticate(ID, 7, b"fixture", b"fixture-password", true, |_| panic!()),
                1
            );
            s.mfa(ID, 7, 1, b"123456", true, bind)
        } else {
            s.authenticate(ID, 7, b"fixture", b"fixture-password", true, bind)
        };
        assert_eq!(rc, 0);
        assert_requested(&s, &native_me);
        assert!(s.is_verified(ID, 7));
        assert_session(&s, ID, 7, b"nfs_B");
        assert_eq!(
            lock(&scope.state)
                .session_retirement
                .published_restore_input_digest,
            None
        );
        assert!(!lock(&scope.state).session_retirement.published_from_restore);
        for token in [b"nfs_A", b"nfs_B"] {
            assert_eq!(
                s.retire_web_session(ID, 7, &retirement_digest(token), || panic!(
                    "native proof is not owned by a previous restore input"
                )),
                0
            );
            assert!(s.is_verified(ID, 7));
            assert_session(&s, ID, 7, b"nfs_B");
        }
    }
}

#[test]
fn retire_web_session_cancels_matching_inflight_restores_and_fences_their_late_binders() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    for mode in 0..3 {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let mut script = probe();
        script.push(
            me("account")
                .notify_started(started.clone())
                .wait_for(release.clone()),
        );
        script.extend(probe());
        script.push(me("account"));
        let (_dir, s) = fixture(script);
        let s = Arc::new(s);
        device(&s, false, true, true);
        s.select(ID, URL, 7, Some("account")).unwrap();
        let binds = Arc::new(AtomicUsize::new(0));
        let writes = binds.clone();
        let worker = s.clone();
        let (done, result) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let bind = |_: &str| {
                writes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            };
            let rc = match mode {
                0 => worker.restore(ID, 7, b"nfs_A", true, bind),
                1 => worker.webview_session(ID, 7, b"nfs_A", true, bind),
                _ => worker.startup_restore(ID, 7, b"nfs_A", true, bind),
            };
            done.send(rc).unwrap();
        });
        assert_requested(&s, &started);
        let scope = s.core.scope(ID).unwrap();
        let generation = lock(&scope.state).generation;
        let digest = retirement_digest(b"nfs_A");
        assert!(lock(&scope.state).auth_busy);
        assert_eq!(
            lock(&scope.state).session_retirement.pending_restore_digest,
            Some(digest)
        );
        assert_eq!(
            s.retire_web_session(ID, 7, &retirement_digest(b"nfs_B"), || panic!(
                "wrong candidate digest"
            )),
            0
        );
        assert_eq!(lock(&scope.state).generation, generation);
        assert!(lock(&scope.state).auth_busy);
        assert_eq!(s.retire_web_session(ID, 7, &digest, || Ok(true)), 1);
        assert!(lock(&scope.state).generation > generation);
        assert!(!lock(&scope.state).auth_busy);
        assert_eq!(
            lock(&scope.state).session_retirement.pending_restore_digest,
            None
        );
        assert!(!lock(&scope.state).session_retirement.published_from_restore);
        // The response remains blocked: cancellation must not wait for or bind its result.
        assert_eq!(result.recv_timeout(Duration::from_secs(3)).unwrap(), -2);
        assert_eq!(binds.load(Ordering::SeqCst), 0);
        assert_eq!(
            s.retire_web_session(ID, 7, &digest, || panic!(
                "pending retirement must be cleared"
            )),
            0
        );
        assert_eq!(s.webview_session(ID, 7, b"nfs_B", true, |_| Ok(())), 0);
        release.notify_one();
        thread.join().unwrap();
        assert_eq!(binds.load(Ordering::SeqCst), 0);
        assert!(s.is_verified(ID, 7));
        assert_session(&s, ID, 7, b"nfs_B");
        assert_eq!(
            s.retire_web_session(ID, 7, &digest, || panic!(
                "old digest must not cancel a new generation"
            )),
            0
        );
        assert_session(&s, ID, 7, b"nfs_B");
    }
}

#[test]
fn retire_web_session_is_not_blocked_by_another_selected_mounts_inflight_authentication() {
    use std::sync::mpsc;
    let other_url = "https://connector-fixture.invalid/other/";
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut script = probe();
    script.push(me("account"));
    script.push(
        SyntheticReply::json(
            "GET",
            "/other/api/health",
            200,
            "{\"status\":\"ok\",\"version\":\"fixture\"}",
        )
        .unwrap(),
    );
    script.push(
        SyntheticReply::json(
            "GET",
            "/other/api/auth/status",
            200,
            "{\"hasUsers\":true,\"registrationOpen\":false}",
        )
        .unwrap(),
    );
    script.push(
        SyntheticReply::json(
            "GET",
            "/other/api/auth/me",
            200,
            "{\"id\":\"other-account\"}",
        )
        .unwrap()
        .notify_started(started.clone())
        .wait_for(release.clone()),
    );
    let (_dir, s) = fixture(script);
    let s = Arc::new(s);
    device(&s, false, true, true);
    s.select(ID, URL, 7, Some("account")).unwrap();
    assert_eq!(s.webview_session(ID, 7, b"nfs_A", true, |_| Ok(())), 0);
    s.select(OTHER, other_url, 7, Some("other-account"))
        .unwrap();
    let worker = s.clone();
    let (done, result) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        done.send(worker.restore(OTHER, 7, b"nfs_other", true, |subject| {
            assert_eq!(subject, "other-account");
            Ok(())
        }))
        .unwrap();
    });
    assert_requested(&s, &started);
    let other = s.core.scope(OTHER).unwrap();
    let generation = lock(&other.state).generation;
    assert!(lock(&other.state).auth_busy);
    let digest = retirement_digest(b"nfs_A");
    assert_eq!(
        s.retire_web_session(OTHER, 7, &digest, || panic!(
            "other mount owns a different candidate"
        )),
        0
    );
    assert_eq!(s.retire_web_session(ID, 7, &digest, || Ok(true)), 1);
    assert!(!s.is_verified(ID, 7));
    assert_eq!(lock(&other.state).generation, generation);
    assert!(lock(&other.state).auth_busy);
    assert_eq!(
        lock(&other.state).session_retirement.pending_restore_digest,
        Some(retirement_digest(b"nfs_other"))
    );
    release.notify_one();
    assert_eq!(result.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
    thread.join().unwrap();
    assert!(s.is_verified(OTHER, 7));
    assert_session(&s, OTHER, 7, b"nfs_other");
    assert_eq!(s.retire_web_session(ID, 7, &digest, || panic!()), 0);
    assert_session(&s, OTHER, 7, b"nfs_other");
}

#[test]
fn retire_web_session_rejects_invalid_digests_and_keeps_nonmatching_scopes_unchanged() {
    let mut script = probe();
    script.push(me("account"));
    let (_dir, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 7, Some("account")).unwrap();
    assert_eq!(s.webview_session(ID, 7, b"nfs_A", true, |_| Ok(())), 0);
    let scope = s.core.scope(ID).unwrap();
    let generation = lock(&scope.state).generation;
    let digest = retirement_digest(b"nfs_A");
    for invalid in [vec![], vec![0; 31], vec![0; 33]] {
        assert!(
            s.retire_web_session(ID, 7, &invalid, || panic!(
                "invalid digest must not enter callback"
            )) < 0
        );
    }
    assert!(s.retire_web_session("invalid", 7, &digest, || panic!()) < 0);
    assert_eq!(
        s.retire_web_session(ID, 8, &digest, || panic!("stale epoch must be a no-op")),
        0
    );
    assert_eq!(
        s.retire_web_session(OTHER, 7, &digest, || panic!(
            "unknown scope must be a no-op"
        )),
        0
    );
    assert_eq!(
        s.retire_web_session(ID, 7, &retirement_digest(b"nfs_B"), || panic!(
            "wrong digest must be a no-op"
        )),
        0
    );
    let mut checked = 0;
    assert_eq!(
        s.retire_web_session(ID, 7, &digest, || {
            checked += 1;
            Ok(false)
        }),
        0
    );
    assert_eq!(checked, 1);
    assert_eq!(lock(&scope.state).generation, generation);
    assert!(s.is_verified(ID, 7));
    assert_session(&s, ID, 7, b"nfs_A");
    s.disconnect(ID, URL, false).unwrap();
    assert_eq!(
        s.retire_web_session(ID, 7, &digest, || panic!(
            "disconnected scope must be a no-op"
        )),
        0
    );
}

#[test]
fn retire_web_session_holds_the_scope_gate_until_stop_before_a_new_proof_can_publish() {
    use std::sync::{mpsc, TryLockError};
    let next_me = Arc::new(Notify::new());
    let mut script = probe();
    script.push(me("account"));
    script.extend(probe());
    script.push(me("account").notify_started(next_me.clone()));
    let (_dir, s) = fixture(script);
    let s = Arc::new(s);
    device(&s, false, true, true);
    s.select(ID, URL, 7, Some("account")).unwrap();
    assert_eq!(s.webview_session(ID, 7, b"nfs_A", true, |_| Ok(())), 0);
    let scope = s.core.scope(ID).unwrap();
    let generation = lock(&scope.state).generation;
    let (entered, inside) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (retired, retirement) = mpsc::channel();
    let worker = s.clone();
    let retiring = std::thread::spawn(move || {
        let rc = worker.retire_web_session(ID, 7, &retirement_digest(b"nfs_A"), || {
            entered.send(()).unwrap();
            released
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "fixtureTimeout".to_owned())?;
            Ok(true)
        });
        retired.send(rc).unwrap();
    });
    inside.recv_timeout(Duration::from_secs(3)).unwrap();
    // This observes the real critical section after a real /me, rather than forging a proof.
    let held_scope_gate = matches!(scope.state.try_lock(), Err(TryLockError::WouldBlock));
    let (attempting, attempted) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let worker = s.clone();
    let restoring = std::thread::spawn(move || {
        attempting.send(()).unwrap();
        let rc = worker.webview_session(ID, 7, b"nfs_B", true, |subject| {
            assert_eq!(subject, "account");
            Ok(())
        });
        done.send(rc).unwrap();
    });
    attempted.recv_timeout(Duration::from_secs(3)).unwrap();
    let early = result.recv_timeout(Duration::from_millis(100));
    let could_not_publish = matches!(&early, Err(mpsc::RecvTimeoutError::Timeout));
    // Always release before asserting, so a regression cannot strand the retirement callback.
    release.send(()).unwrap();
    let retired = retirement.recv_timeout(Duration::from_secs(3)).unwrap();
    let restored = match early {
        Ok(rc) => rc,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            result.recv_timeout(Duration::from_secs(3)).unwrap()
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("restore worker disconnected"),
    };
    retiring.join().unwrap();
    restoring.join().unwrap();
    assert!(
        held_scope_gate,
        "compare, callback and stop must share the Scope lock"
    );
    assert!(
        could_not_publish,
        "a new credential must not publish between comparison and stop"
    );
    assert_eq!(retired, 1);
    assert_eq!(restored, 0);
    assert_requested(&s, &next_me);
    assert!(lock(&scope.state).generation > generation);
    assert!(s.is_verified(ID, 7));
    assert_session(&s, ID, 7, b"nfs_B");
    assert_eq!(
        s.retire_web_session(ID, 7, &retirement_digest(b"nfs_A"), || panic!(
            "old credential must remain retired"
        )),
        0
    );
    assert_session(&s, ID, 7, b"nfs_B");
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
    let pending = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(pending.login_state, LoginState::Mfa);
    assert_eq!(pending.verified_at, None);
    let mut got = String::new();
    assert_eq!(
        s.mfa(ID, 7, 1, b"123456", true, |u| {
            got = u.to_owned();
            Ok(())
        }),
        0
    );
    assert_eq!(got, "me-subject");
    let verified = s.login_snapshot(ID, 7).unwrap();
    assert_eq!(verified.login_state, LoginState::Verified);
    assert!(verified.verified_at.is_some_and(|t| t > 0));
    let status = s
        .request(&json!({"op":"service.status","serverId":ID}))
        .unwrap();
    assert_eq!(status["loginState"], "verified");
    assert_eq!(status["verifiedAt"], json!(verified.verified_at));
    let mut copy = vec![0x42; 16384];
    let size = s.session_copy(ID, 7, &mut copy, true);
    assert_eq!(&copy[..size as usize], b"nfs_not_a_credential");
    let r = s.request(&reader(ID)).unwrap();
    assert_eq!(r["status"], "syncing");
    assert_eq!(r["rows"][0]["blocks"][0]["text"], "synthetic reading");
    device(&s, true, true, true);
    assert_eq!(
        s.login_snapshot(ID, 7).unwrap().login_state,
        LoginState::Locked
    );
    assert_eq!(s.login_snapshot(ID, 7).unwrap().verified_at, None);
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
    let mismatch = s.login_snapshot(ID, 4).unwrap();
    assert_eq!(mismatch.login_state, LoginState::Mismatch);
    assert_eq!(mismatch.verified_at, None);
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
    let verified = s.login_snapshot(ID, 4).unwrap();
    device(&s, false, false, true);
    let offline = s.login_snapshot(ID, 4).unwrap();
    assert_eq!(offline.login_state, LoginState::Offline);
    assert_eq!(offline.verified_at, verified.verified_at);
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
    assert_eq!(
        s.login_snapshot(ID, 1).unwrap().login_state,
        LoginState::Checking
    );
    assert_eq!(s.login_snapshot(ID, 1).unwrap().verified_at, None);
    device(&s, true, true, true);
    assert_eq!(result.recv_timeout(Duration::from_secs(2)).unwrap(), -2);
    never.notify_one();
    thread.join().unwrap();
    assert_eq!(binds.load(Ordering::SeqCst), 0);
    assert!(!s.is_verified(ID, 1));
    assert_eq!(s.request(&reader(ID)).unwrap()["rows"], json!([]));
}

#[test]
fn scoped_reader_does_not_need_an_original_web_pane_and_only_manual_open_records_recent() {
    let mut script = probe();
    script.push(me("reader-account"));
    script.push(reply(
        "GET",
        "api/narrators/story/pretext-document?limit=40",
        json!({
            "narratorId":"story","messages":[],"minSeq":null,"maxSeq":null,
            "hasPrev":false,"hasNext":false,"messageVersion":1
        }),
    ));
    let (_d, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(())), 0);
    let begin = |manual| {
        s.request(&json!({"op":"reader.open","serverId":ID,"narratorId":"story","manual":manual}))
            .unwrap()["paneHandle"]
            .as_u64()
            .unwrap()
    };
    let rows = || {
        s.request(&json!({"op":"reader.recent","serverId":ID}))
            .unwrap()["items"]
            .clone()
    };
    let read = |h| {
        s.request(&json!({"op":"reader.view","serverId":ID,"narratorId":"story","paneHandle":h}))
            .unwrap()
    };
    let preview = |h| {
        s.request(&json!({"op":"reader.preview","serverId":ID,"narratorId":"story","paneHandle":h}))
            .unwrap()
    };
    let release = |h| {
        s.request(&json!({"op":"reader.release","serverId":ID,"narratorId":"story","paneHandle":h}))
            .unwrap()
    };
    let restored = begin(false);
    assert_eq!(read(restored)["source"], "online");
    assert_eq!(rows(), json!([]));
    let manual = begin(true);
    assert_ne!(manual, restored);
    assert_eq!(preview(manual)["source"], "online");
    // The manual open can now render its verified online preview immediately.
    let recent = rows();
    assert_eq!(read(manual)["source"], "online");
    assert_eq!(rows(), recent);
    assert_eq!(recent[0]["narratorId"], "story");
    assert_eq!(
        recent[0]["trackingUntil"].as_i64().unwrap() - recent[0]["lastViewedAt"].as_i64().unwrap(),
        900
    );
    release(restored);
    assert_eq!(preview(restored)["status"], "locked");
    assert_eq!(preview(manual)["source"], "online");
    release(manual);
    assert_eq!(rows(), recent);
    device(&s, true, true, true);
    assert_eq!(rows(), json!([]));
    assert_eq!(preview(manual)["status"], "locked");
}

#[test]
fn verified_selection_can_discover_without_web_pane_or_legacy_consent() {
    let mut script = probe();
    script.push(me("reader-account"));
    for state in ["working", "waiting"] {
        script.push(reply("GET", &format!("api/narrators?standalone=all&status={state}&limit=40"), json!({"items":[{"id":state,"status":state}],"totalCount":1,"hasMore":false,"nextCursor":null})));
    }
    for state in ["waiting", "working"] {
        script.push(reply(
            "GET",
            &format!("api/narrators/{state}/pretext-document?limit=40"),
            json!({"narratorId":state,"messages":[],"minSeq":null,"maxSeq":null,
                "hasPrev":false,"hasNext":false,"messageVersion":1}),
        ));
    }
    let (_d, s) = fixture(script);
    set_follow(&mut lock(&s.core.policy), true);
    device(&s, false, true, true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(())), 0);
    let scope = s.core.scope(ID).unwrap();
    let reader = lock(&scope.state).private.as_ref().unwrap().reader.clone();
    s.driver.handle.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let status = reader.tracking_status();
                if status["discovery"]["state"] == "checked" {
                    assert_eq!(status["discovery"]["candidates"], 2);
                    assert_eq!(status["streamingAllowed"], false);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    });
    set_follow(&mut lock(&s.core.policy), false);
    s.reconcile(&json!({"op":"policy.set"})).unwrap();
    assert_eq!(reader.tracking_status()["discovery"]["state"], "disabled");
    assert!(s.is_verified(ID, 2));
}

#[test]
fn status_background_can_request_completion_metadata_but_not_documents() {
    let (_d, s) = fixture(vec![]);
    let mut p = lock(&s.core.policy);
    let revision = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    let patch = json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"background":true,"status":true,"notifyDone":true,"messages":false,
            "autoFollowActive":true,"autoFollowUnread":true}});
    p.dispatch(&patch).unwrap();
    p.dispatch_native(
        &json!({"op":"device.update","foreground":false,"locked":false,
        "eligible":true,"online":true,"powerSaving":false}),
    )
    .unwrap();
    p.dispatch_native(&json!({"op":"device.scope","serverId":ID,"selected":true,
        "verified":true,"userId":"subject","authEpoch":7,"visiblePanes":0}))
        .unwrap();
    drop(p);
    s.select(ID, URL, 7, Some("subject")).unwrap();
    let scope = s.core.scope(ID).unwrap();
    let reader = Arc::new(Reader::new(
        connector_sync::Identity::new(ID, "subject", 7).unwrap(),
    ));
    let configure = || {
        let facts = s.core.facts(ID).unwrap();
        assert!(!facts.messages && !facts.reader_foreground);
        s.core
            .configure_reader(&scope, &reader, true, facts)
            .unwrap();
        reader.tracking_status()
    };
    let on = configure();
    assert_eq!(on["completionMetadata"], true);
    assert_eq!(on["warmingUnread"], false);
    assert_eq!(on["warmingActive"], false);
    assert_eq!(on["streamingAllowed"], false);
    assert_eq!(on["unreadDiscovery"]["state"], "notChecked");
    let mut p = lock(&s.core.policy);
    let revision = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    p.dispatch(
        &json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"notifyDone":false}}),
    )
    .unwrap();
    drop(p);
    let off = configure();
    assert_eq!(off["completionMetadata"], false);
    assert_eq!(off["discovery"]["state"], "disabled");
    assert_eq!(off["unreadDiscovery"]["state"], "disabled");
}

#[test]
fn unread_only_policy_warms_reader_open_and_preview_before_any_web_view() {
    let mut script = probe();
    script.push(me("reader-account"));
    script.push(reply(
        "GET",
        "api/narrators?standalone=all&status=idle&limit=40",
        json!({"items":[{"id":"story","status":"idle","substatus":["unread"],"errorMessage":null}],
            "hasMore":false,"totalCount":1,"nextCursor":null}),
    ));
    script.push(reply("GET", "api/narrators/story/pretext-document?limit=40", json!({
        "narratorId":"story","messages":[{"id":"m1","narratorId":"story","role":"assistant","seq":1,
        "contentJson":[{"type":"text","text":"completed turn"}],"parentToolUseId":null}],
        "minSeq":1,"maxSeq":1,"hasPrev":false,"hasNext":false,"messageVersion":2
    })).header("Cache-Control", "no-store").unwrap());
    let (_d, s) = fixture(script);
    let mut p = lock(&s.core.policy);
    let revision = p
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    p.dispatch(
        &json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"autoFollowUnread":true}}),
    )
    .unwrap();
    drop(p);
    device(&s, false, true, true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(())), 0);
    let recent = || {
        s.request(&json!({"op":"reader.recent","serverId":ID}))
            .unwrap()
    };
    s.driver.handle.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), async {
            while recent()["preparedUnread"] != json!(["story"]) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap()
    });
    assert_eq!(recent(), json!({"items":[],"preparedUnread":["story"]}));
    let opened = s
        .request(&json!({"op":"reader.open","serverId":ID,"narratorId":"story","manual":false}))
        .unwrap();
    let v = &opened["preview"];
    assert_eq!(v["discovery"]["state"], "disabled");
    assert_eq!(v["unreadDiscovery"]["candidates"], 1);
    assert_eq!(v["rows"][0]["blocks"][0]["text"], "completed turn");
    assert_eq!(v["source"], "online");
    let preview = || {
        s.request(&json!({"op":"reader.preview","serverId":ID,"narratorId":"story","paneHandle":opened["paneHandle"]})).unwrap()
    };
    assert_eq!(preview()["rows"], v["rows"]);
    device(&s, true, true, true);
    assert_eq!(preview()["rows"], json!([]));
    assert_eq!(recent(), json!({"items":[],"preparedUnread":[]}));
}

#[test]
fn ordinary_network_suspend_rechecks_identity_and_does_not_reuse_plaintext() {
    let mut script = probe();
    let tail = |word: &str| {
        reply(
            "GET",
            "api/narrators/story/pretext-document?limit=40",
            json!({
                "narratorId":"story","messages":[{"id":"m1","narratorId":"story","role":"assistant","seq":1,"contentJson":[{"type":"text","text":word}],"parentToolUseId":null}],
                "minSeq":1,"maxSeq":1,"hasPrev":false,"hasNext":false,"messageVersion":2
            }),
        )
    };
    script.extend([me("same-account"), tail("before")]);
    script.extend(probe());
    script.extend([me("same-account"), tail("after")]);
    let (_d, s) = fixture(script);
    device(&s, false, true, true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    let restore = || s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(()));
    assert_eq!(restore(), 0);
    assert_eq!(s.cache_key(ID, 2, &[13; 32], true), 0);
    let handle = s
        .request(&json!({"op":"reader.open","serverId":ID,"narratorId":"story","manual":true}))
        .unwrap()["paneHandle"]
        .clone();
    let query = |op| {
        s.request(&json!({"op":op,"serverId":ID,"narratorId":"story","paneHandle":handle}))
            .unwrap()
    };
    let recents = || {
        s.request(&json!({"op":"reader.recent","serverId":ID}))
            .unwrap()["items"]
            .clone()
    };
    assert_eq!(
        query("reader.view")["rows"][0]["blocks"][0]["text"],
        "before"
    );
    let recent = recents();
    device(&s, false, false, true);
    assert_eq!(
        s.request(&json!({"op":"service.status","serverId":ID}))
            .unwrap()["cacheKeyMounted"],
        false
    );
    assert!(key_store::has_store(&s.core.root, ID, 2).unwrap());
    assert_eq!(query("reader.preview")["rows"], json!([]));
    assert_eq!(recents(), recent);
    device(&s, false, true, true);
    assert_eq!(query("reader.preview")["rows"], json!([]));
    assert_eq!(restore(), 0);
    assert_eq!(query("reader.preview")["rows"], json!([]));
    assert_eq!(
        query("reader.view")["rows"][0]["blocks"][0]["text"],
        "after"
    );
    assert_eq!(recents(), recent);
}

#[test]
fn foreground_reverification_after_permitted_background_keeps_same_bound_reader() {
    let mut script = probe();
    script.push(me("same-account"));
    let (_d, s) = fixture(script);
    let settings = {
        let mut policy = lock(&s.core.policy);
        let revision = policy
            .dispatch(&json!({"op":"policy.get","scope":"global"}))
            .unwrap()["revision"]
            .clone();
        let change = json!({"op":"policy.set","scope":"global","expectedRevision":revision,"patch":{"background":true,"status":false,"messages":true}});
        policy.dispatch(&change).unwrap();
        change
    };
    s.reconcile(&settings).unwrap();
    let applied = |fg| {
        let facts = json!({"op":"device.update","foreground":fg,"online":true,"locked":false,"powerSaving":false,"eligible":true});
        lock(&s.core.policy).dispatch_native(&facts).unwrap();
        s.reconcile(&facts).unwrap();
    };
    applied(true);
    s.select(ID, URL, 2, None).unwrap();
    s.apply_scope(&json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0}))
        .unwrap();
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", true, |_| Ok(())), 0);
    let scope = s.core.scope(ID).unwrap();
    let reader = lock(&scope.state).private.as_ref().unwrap().reader.clone();
    applied(false);
    assert!(s.is_verified(ID, 2));
    applied(true);
    assert!(!s.is_verified(ID, 2));
    assert!(reader.is_paused());
    assert!(Arc::ptr_eq(
        &reader,
        &lock(&scope.state).private.as_ref().unwrap().reader
    ));
}

#[test]
fn compatibility_only_domains_do_not_keep_background_connections_alive() {
    let (_d, s) = fixture(vec![]);
    let set = |patch: Value| {
        let mut p = lock(&s.core.policy);
        let revision = p
            .dispatch(&json!({"op":"policy.get","scope":"global"}))
            .unwrap()["revision"]
            .clone();
        p.dispatch(
            &json!({"op":"policy.set","scope":"global","expectedRevision":revision,"patch":patch}),
        )
        .unwrap();
    };
    set(
        json!({"background":true,"status":false,"messages":false,"chat":false,"review":false,
        "git":true,"tasks":true,"prefetch":true}),
    );
    {
        let mut p = lock(&s.core.policy);
        p.dispatch_native(
            &json!({"op":"device.update","foreground":false,"online":true,
            "locked":false,"eligible":true,"powerSaving":false}),
        )
        .unwrap();
        p.dispatch_native(&json!({"op":"device.scope","serverId":ID,"selected":true,
            "verified":true,"userId":"subject","authEpoch":7,"visiblePanes":0}))
            .unwrap();
        for domain in ["git", "tasks", "prefetch"] {
            // Existing values remain readable by the shared policy API, but have no service executor.
            assert!(p.allowed(ID, domain));
        }
    }
    let facts = s.core.facts(ID).unwrap();
    assert!(!facts.background);
    assert!(!facts.messages);
    for domain in ["status", "messages", "chat", "review"] {
        let mut patch = json!({"status":false,"messages":false,"chat":false,"review":false});
        patch[domain] = json!(true);
        set(patch);
        let facts = s.core.facts(ID).unwrap();
        assert!(
            facts.background,
            "supported domain {domain} must still retain its connection"
        );
        assert_eq!(facts.messages, domain == "messages");
    }
    set(json!({"status":false,"messages":false,"chat":false,"review":false}));
    {
        let mut p = lock(&s.core.policy);
        p.dispatch_native(&json!({"op":"device.update","foreground":true}))
            .unwrap();
        assert!(
            !p.foreground_narrator_work(ID),
            "returning to the foreground still requires revalidation"
        );
        p.dispatch_native(&json!({"op":"device.scope","serverId":ID,"selected":true,
            "verified":true,"userId":"subject","authEpoch":7,"visiblePanes":0}))
            .unwrap();
    }
    let facts = s.core.facts(ID).unwrap();
    assert!(!facts.background);
    assert!(
        facts.reader_foreground,
        "foreground automatic tracking remains independently eligible after revalidation"
    );
}

#[test]
fn scheduled_restore_needs_an_existing_binding_and_an_eligible_window() {
    let mut script = probe();
    script.push(me("same-account"));
    let (_dir, s) = fixture(script);
    let job = json!({"op":"device.update","foreground":false,"eligible":true,
        "online":true,"locked":false,"powerSaving":false});
    let scope = json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":0});
    s.select(ID, URL, 2, Some("same-account")).unwrap();
    let policy = |patch: Value| {
        let mut p = lock(&s.core.policy);
        let revision = p
            .dispatch(&json!({"op":"policy.get","scope":"global"}))
            .unwrap()["revision"]
            .clone();
        p.dispatch(
            &json!({"op":"policy.set","scope":"global","expectedRevision":revision,"patch":patch}),
        )
        .unwrap();
    };
    let facts = |value: &Value| {
        lock(&s.core.policy).dispatch_native(value).unwrap();
        s.reconcile(value).unwrap();
    };
    facts(&job);
    policy(json!({"background":true,"messages":true,"status":false}));
    s.apply_scope(&scope).unwrap();
    let restore = || {
        s.restore(ID, 2, b"nfs_fixture", true, |u| {
            assert_eq!(u, "same-account");
            Ok(())
        })
    };
    // The remembered public user ID alone is not an authenticated binding.
    assert_eq!(restore(), -2);
    let mut prior = scope.clone();
    prior["userId"] = json!("same-account");
    prior["authEpoch"] = json!(2);
    prior["verified"] = json!(true);
    lock(&s.core.policy).dispatch_native(&prior).unwrap();
    s.apply_scope(&scope).unwrap();
    assert!(!s.is_verified(ID, 2));
    assert_eq!(
        s.authenticate(ID, 2, b"tester", b"fixture-pass", true, |_| panic!()),
        -2
    );
    assert_eq!(s.restore(ID, 2, b"nfs_fixture", false, |_| panic!()), -1);
    // Even this eligible, previously bound background window is not a startup/WebView gesture.
    assert_eq!(
        s.webview_session(ID, 2, b"nfs_fixture", true, |_| panic!()),
        -2
    );
    assert_eq!(
        s.startup_restore(ID, 2, b"nfs_fixture", true, |_| panic!()),
        -2
    );
    for setting in ["pauseAll", "chargingOnly"] {
        policy(json!({(setting): true}));
        assert_eq!(restore(), -2);
        policy(json!({(setting): false}));
    }
    for (key, value) in [("eligible", false), ("locked", true), ("online", false)] {
        let mut blocked = job.clone();
        blocked[key] = json!(value);
        facts(&blocked);
        assert_eq!(restore(), -2);
        facts(&job);
    }
    policy(json!({"background":false}));
    assert_eq!(restore(), -2);
    policy(json!({"background":true}));
    assert_eq!(restore(), 0);
    assert!(s.is_verified(ID, 2));
    assert_eq!(s.request(&reader(ID)).unwrap()["status"], "locked");
    let mut output = [0; 16384];
    assert!(s.session_copy(ID, 2, &mut output, true) < 0);
    assert!(output.iter().all(|b| *b == 0));
    facts(&json!({"op":"device.update", "eligible":false}));
    assert!(!s.is_verified(ID, 2));
}
