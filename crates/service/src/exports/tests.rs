use super::*;
use connector_net::fixtures::SyntheticReply;
use tempfile::{tempdir, TempDir};
use tokio::sync::Notify;

const ID: &str = "0123456789abcdef0123456789abcdef";
const URL: &str = "https://connector-fixture.invalid/mount/";
const TICKET: &str = "synthetic_export_ticket_only";
fn reply(method: &str, path: &str, status: u16, body: Value) -> SyntheticReply {
    SyntheticReply::json(method, &format!("/mount/{path}"), status, &body.to_string()).unwrap()
}
fn device(services: &Services, locked: bool, online: bool, foreground: bool) {
    let update = json!({"op":"device.update","locked":locked,"online":online,
        "foreground":foreground,"powerSaving":false});
    services
        .core
        .policy
        .lock()
        .unwrap()
        .dispatch_native(&update)
        .unwrap();
    services.reconcile(&update).unwrap();
}
fn fixture(tail: Vec<SyntheticReply>) -> (TempDir, Services) {
    let root = tempdir().unwrap();
    let mut policy = PolicyStore::open(root.path()).unwrap();
    let revision = policy
        .dispatch(&json!({"op":"policy.get","scope":"global"}))
        .unwrap()["revision"]
        .clone();
    policy
        .dispatch(
            &json!({"op":"policy.set","scope":"global","expectedRevision":revision,
        "patch":{"autoFollowActive":false,"autoFollowUnread":false}}),
        )
        .unwrap();
    let mut script = vec![
        reply(
            "GET",
            "api/health",
            200,
            json!({"status":"ok","version":"fixture"}),
        ),
        reply(
            "GET",
            "api/auth/status",
            200,
            json!({"hasUsers":true,"registrationOpen":false}),
        ),
        reply("GET", "api/auth/me", 200, json!({"id":"fixture-subject"})),
    ];
    script.extend(tail);
    let net = Network::scripted_fixture(script).unwrap();
    let services = Services::new(root.path(), Arc::new(Mutex::new(policy)), net).unwrap();
    device(&services, false, true, true);
    services.select(ID, URL, 7, None).unwrap();
    assert_eq!(services.restore(ID, 7, b"nfs_fixture", true, |_| Ok(())), 0);
    (root, services)
}
fn selection(providers: bool) -> ExportSelection {
    ExportSelection {
        requests: true,
        sessions: true,
        providers,
    }
}
fn input() -> StepUpInput {
    StepUpInput::new(
        StepUpMethod::Totp,
        "synthetic-password".into(),
        "123456".into(),
    )
    .unwrap()
}
fn passphrase() -> ExportPassphrase {
    ExportPassphrase::new("synthetic-passphrase".into()).unwrap()
}
fn issued() -> SyntheticReply {
    reply(
        "POST",
        "api/storage/export/ticket",
        200,
        json!({"ticket":TICKET}),
    )
}
fn provider_script() -> Vec<SyntheticReply> {
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 60_000;
    vec![
        reply(
            "GET",
            "api/auth/step-up/methods",
            200,
            json!({"methods":["totp","backup_code"]}),
        ),
        reply(
            "POST",
            "api/auth/step-up",
            200,
            json!({"token":"nfsu_synthetic_export_only", "expiresAt":expires}),
        ),
        issued(),
    ]
}
#[test]
fn ticket_is_scoped_short_lived_and_once_only_never_in_service_json() {
    let (_root, s) = fixture(vec![issued()]);
    s.prepare_export(ID, 7, selection(false), None, None)
        .unwrap();
    let status = s
        .request(&json!({"op":"service.status","serverId":ID}))
        .unwrap()
        .to_string();
    assert!(!status.contains(TICKET));
    assert!(!status.contains("api/storage/export"));
    assert_eq!(
        s.prepare_export(ID, 7, selection(false), None, None)
            .unwrap_err(),
        "exportPending"
    );
    assert!(s.take_export_target(ID, 8).is_err());
    let target = s.take_export_target(ID, 7).unwrap();
    assert_eq!(
        target.target_for_download(),
        format!("{URL}api/storage/export/download?ticket={TICKET}")
    );
    assert!(!format!("{target:?}").contains(TICKET));
    assert_eq!(
        s.take_export_target(ID, 7).unwrap_err(),
        "exportNotPrepared"
    );
}
#[test]
fn providers_use_purpose_bound_flow_and_reject_json_secret_submission() {
    let (_root, s) = fixture(provider_script());
    s.prepare_export(ID, 7, selection(true), Some(input()), Some(passphrase()))
        .unwrap();
    let target = s.take_export_target(ID, 7).unwrap();
    assert!(!target.target_for_download().contains("nfsu_"));
    for key in ["password", "passphrase", "stepUpToken", "ticket", "url"] {
        let mut request = json!({"op":"service.export","serverId":ID,"authEpoch":7});
        request[key] = json!("must-not-be-accepted");
        assert!(s.native(&request).is_err());
        assert!(s.request(&request).is_err());
    }
    assert_eq!(
        s.prepare_export(ID, 7, selection(true), None, Some(passphrase()))
            .unwrap_err(),
        "exportStepUpRequired"
    );
    assert_eq!(
        s.prepare_export(
            ID,
            7,
            ExportSelection {
                requests: false,
                sessions: false,
                providers: false
            },
            None,
            None
        )
        .unwrap_err(),
        "exportInvalidSelection"
    );
}
#[test]
fn administrator_denial_and_unavailable_second_factor_are_not_success() {
    let (_root, s) = fixture(vec![reply(
        "POST",
        "api/storage/export/ticket",
        403,
        json!({"code":"FORBIDDEN"}),
    )]);
    assert_eq!(
        s.prepare_export(ID, 7, selection(false), None, None)
            .unwrap_err(),
        "exportForbidden"
    );
    assert_eq!(
        s.take_export_target(ID, 7).unwrap_err(),
        "exportNotPrepared"
    );
    for (methods, code) in [
        (json!([]), "exportSecondFactorRequired"),
        (json!(["passkey"]), "exportNativeMethodUnavailable"),
    ] {
        let (_root, s) = fixture(vec![reply(
            "GET",
            "api/auth/step-up/methods",
            200,
            json!({"methods":methods}),
        )]);
        assert_eq!(
            s.prepare_export(ID, 7, selection(true), Some(input()), Some(passphrase()))
                .unwrap_err(),
            code
        );
        assert!(s.is_verified(ID, 7));
    }
}
#[test]
fn rejected_step_up_does_not_install_a_ticket_or_sign_out_the_session() {
    let (_root, s) = fixture(vec![
        reply(
            "GET",
            "api/auth/step-up/methods",
            200,
            json!({"methods":["totp"]}),
        ),
        reply(
            "POST",
            "api/auth/step-up",
            401,
            json!({"code":"STEP_UP_FAILED"}),
        ),
    ]);
    assert_eq!(
        s.prepare_export(ID, 7, selection(true), Some(input()), Some(passphrase()))
            .unwrap_err(),
        "exportStepUpRejected"
    );
    assert!(s.is_verified(ID, 7));
    assert_eq!(
        s.take_export_target(ID, 7).unwrap_err(),
        "exportNotPrepared"
    );
}
#[test]
fn generation_expiry_and_device_lock_drop_pending_authority() {
    let (_root, s) = fixture(vec![issued()]);
    s.prepare_export(ID, 7, selection(false), None, None)
        .unwrap();
    let scope = s.core.scope(ID).unwrap();
    lock(&scope.state).generation += 1;
    assert_eq!(
        s.take_export_target(ID, 7).unwrap_err(),
        "exportScopeExpired"
    );
    let (_root, s) = fixture(vec![issued()]);
    s.prepare_export(ID, 7, selection(false), None, None)
        .unwrap();
    let scope = s.core.scope(ID).unwrap();
    lock(&scope.state).exports.prepared.as_mut().unwrap().at = Instant::now() - PREPARED_TTL;
    assert_eq!(
        s.take_export_target(ID, 7).unwrap_err(),
        "exportTicketExpired"
    );
    let (_root, s) = fixture(vec![issued()]);
    s.prepare_export(ID, 7, selection(false), None, None)
        .unwrap();
    device(&s, true, true, true);
    assert!(s.take_export_target(ID, 7).is_err());
    assert!(lock(&s.core.scope(ID).unwrap().state)
        .exports
        .prepared
        .is_none());
}
#[test]
fn in_flight_export_cannot_publish_after_lock_or_overlap() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (_root, services) = fixture(vec![issued()
        .notify_started(started.clone())
        .wait_for(release.clone())]);
    let s = Arc::new(services);
    let worker = s.clone();
    let thread =
        std::thread::spawn(move || worker.prepare_export(ID, 7, selection(false), None, None));
    s.driver
        .run(async move {
            tokio::time::timeout(Duration::from_secs(5), started.notified())
                .await
                .unwrap();
        })
        .unwrap();
    assert_eq!(
        s.prepare_export(ID, 7, selection(false), None, None)
            .unwrap_err(),
        "exportBusy"
    );
    device(&s, true, true, true);
    release.notify_one();
    assert!(thread.join().unwrap().is_err());
    assert!(lock(&s.core.scope(ID).unwrap().state)
        .exports
        .prepared
        .is_none());
}
#[test]
fn safe_methods_and_real_session_rejection_are_distinct() {
    let (_root, s) = fixture(vec![reply(
        "GET",
        "api/auth/step-up/methods",
        200,
        json!({"methods":["totp","backup_code","passkey"]}),
    )]);
    assert_eq!(
        serde_json::to_value(s.export_methods(ID, 7).unwrap()).unwrap(),
        json!({"totp":true,"backupCode":true,"passkey":true})
    );
    let (_root, s) = fixture(vec![reply(
        "POST",
        "api/storage/export/ticket",
        401,
        json!({"code":"SESSION_REQUIRED"}),
    )]);
    assert_eq!(
        s.prepare_export(ID, 7, selection(false), None, None)
            .unwrap_err(),
        "exportAuthenticationRequired"
    );
    assert!(!s.is_verified(ID, 7));
}
#[test]
fn service_share_activation_yields_only_a_native_target_after_acl_recheck() {
    let doc = json!({"narratorId":"story","messages":[{"narratorId":"story","id":"share-row","seq":1,
        "role":"assistant","parentToolUseId":null,"contentJson":[{"type":"text",
        "text":"[file](https://connector-fixture.invalid/mount/api/shares/fixture-share)"}]}],
        "minSeq":1,"maxSeq":1,"hasNext":false,"hasPrev":false,"messageVersion":1});
    let (_root, s) = fixture(vec![
        reply(
            "GET",
            "api/narrators/story/pretext-document?limit=40",
            200,
            doc.clone(),
        ),
        reply(
            "GET",
            "api/narrators/story/pretext-document?limit=40",
            200,
            doc,
        ),
    ]);
    let visible = json!({"op":"device.scope","serverId":ID,"selected":true,"visiblePanes":1});
    s.apply_scope(&visible).unwrap();
    s.reconcile(&visible).unwrap();
    let view = s
        .request(&json!({"op":"reader.view","serverId":ID,"narratorId":"story"}))
        .unwrap();
    let handle = view["onlineShares"][0]["handle"].as_u64().unwrap();
    assert!(!view.to_string().contains("fixture-share"));
    assert!(s.take_reader_share(ID, 8, "story", handle).is_err());
    let target = s.take_reader_share(ID, 7, "story", handle).unwrap();
    assert_eq!(
        target.target_for_download(),
        format!("{URL}api/shares/fixture-share")
    );
    assert!(s.take_reader_share(ID, 7, "story", handle).is_err());
}
