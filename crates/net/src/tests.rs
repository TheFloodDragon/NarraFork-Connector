use super::*;
use fixtures::SyntheticReply as R;
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::io::{AsyncReadExt, DuplexStream};

const BASE: &str = "https://connector-fixture.invalid/site/";
fn ep() -> Endpoint {
    Endpoint::parse(BASE).unwrap()
}
fn t() -> SessionToken {
    SessionToken::new("nfs_example".into()).unwrap()
}
fn pw() -> Password {
    Password::new("example-fixture".into()).unwrap()
}
fn code() -> VerificationCode {
    VerificationCode::new("123456".into()).unwrap()
}
fn data(path: &str, json: &str) -> R {
    R::json("GET", &format!("/site/api/{path}"), 200, json).unwrap()
}
fn status(path: &str, status: u16, body: &str) -> R {
    R::json("GET", &format!("/site/api/{path}"), status, body).unwrap()
}
fn post(path: &str, status: u16, body: &str) -> R {
    R::json("POST", &format!("/site/api/{path}"), status, body).unwrap()
}
fn probes() -> Vec<R> {
    vec![
        data(
            "health",
            r#"{"status":"ok","version":"0.1.0+abc","commit":"abc"}"#,
        ),
        data(
            "auth/status",
            r#"{"hasUsers":true,"registrationOpen":false}"#,
        ),
    ]
}
fn me(id: &str) -> R {
    data("auth/me", &format!(r#"{{"id":"{id}","role":"user"}}"#))
}
fn client(script: Vec<R>, expected: Option<&str>) -> (Network, Server) {
    let n = Network::scripted_fixture(script).unwrap();
    let s = n.select(ep(), expected).unwrap();
    (n, s)
}
async fn online(extra: Vec<R>) -> (Network, Server) {
    let mut p = probes();
    p.push(me("u"));
    p.extend(extra);
    let (n, s) = client(p, Some("u"));
    s.probe().await.unwrap();
    s.restore(t()).await.unwrap();
    (n, s)
}

#[tokio::test]
async fn permission_decisions_use_exact_tls_mount_empty_payload_and_verified_lease_once() {
    use PermissionDecision::{Approve, Deny};
    let id = ResourceId::parse("req_1").unwrap();
    let (_net, server) = online(vec![
        post("narrators/permissions/req_1/approve", 200, r#"{"ok":true}"#),
        post("narrators/permissions/req_1/deny", 200, r#"{"ok":false}"#),
        post("narrators/permissions/req_1/deny", 409, "{}"),
        post("narrators/permissions/req_1/approve", 401, "{}"),
    ])
    .await;
    assert_eq!(
        server.decide_permission(&id, Deny, &|| false).await,
        Err(NetError::PolicyDenied)
    );
    assert_eq!(
        server.decide_permission(&id, Approve, &|| true).await,
        Ok(())
    );
    assert_eq!(
        server.decide_permission(&id, Deny, &|| true).await,
        Err(NetError::Protocol)
    );
    assert_eq!(
        server.decide_permission(&id, Deny, &|| true).await,
        Err(NetError::Conflict)
    );
    assert!(matches!(
        server.decide_permission(&id, Approve, &|| true).await,
        Err(NetError::Unauthorized(_))
    ));
    assert_eq!(
        server.decide_permission(&id, Deny, &|| true).await,
        Err(NetError::NotVerified)
    );
    let net = Network::scripted_fixture(vec![]).unwrap();
    let plain = net
        .select(Endpoint::parse("http://127.0.0.1/team/").unwrap(), None)
        .unwrap();
    assert!(!plain.permits_permission_decisions());
    assert_eq!(
        plain.decide_permission(&id, Approve, &|| true).await,
        Err(NetError::PolicyDenied)
    );
}
#[tokio::test]
async fn permission_decision_fails_closed_when_authority_is_lost_during_dial() {
    let sent = Arc::new(tokio::sync::Notify::new());
    let (_net, server) = online(vec![post(
        "narrators/permissions/req/deny",
        200,
        r#"{"ok":true}"#,
    )
    .notify_started(sent.clone())])
    .await;
    let first = std::sync::atomic::AtomicBool::new(true);
    let allowed = || first.swap(false, std::sync::atomic::Ordering::SeqCst);
    let id = ResourceId::parse("req").unwrap();
    assert_eq!(
        server
            .decide_permission(&id, PermissionDecision::Deny, &allowed)
            .await,
        Err(NetError::PolicyDenied)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), sent.notified())
            .await
            .is_err()
    );
}
#[tokio::test]
async fn selection_reuses_mount_without_traffic_but_cannot_change_bound_account() {
    let n = Network::scripted_fixture(vec![]).unwrap();
    let a = n.select(ep(), Some("a")).unwrap();
    let a2 = n.select(ep(), None).unwrap();
    let b = n
        .select(
            Endpoint::parse("https://connector-fixture.invalid/other").unwrap(),
            Some("b"),
        )
        .unwrap();
    assert!(a.same_connection(&a2));
    assert!(!a.same_connection(&b));
    assert!(matches!(
        n.select(ep(), Some("b")),
        Err(NetError::AccountMismatch)
    ));
    assert_eq!(a.restore(t()).await, Err(NetError::RequiresProbe));
    assert_eq!(
        a.read(ReadRoute::ChatUnread).await.unwrap_err(),
        NetError::NotVerified
    );
    assert_eq!(
        a.open_socket(LegacyWsPolicy::default()).await.unwrap_err(),
        NetError::PolicyDenied
    );
    a.disconnect();
    assert!(a2.is_disconnected());
    assert!(!b.is_disconnected());
    assert_eq!(a2.probe().await, Err(NetError::Cancelled));
    let again = n.select(ep(), None).unwrap();
    assert!(!a.same_connection(&again));
    assert!(matches!(
        n.select(ep(), Some("b")),
        Err(NetError::AccountMismatch)
    ));
    n.forget_binding(&ep());
    assert!(again.is_disconnected());
    assert!(n.select(ep(), Some("b")).is_ok());
}
#[tokio::test]
async fn health_status_and_me_are_singleflight_and_debug_is_redacted() {
    let mut p = probes();
    p.push(me("u"));
    let (_n, s) = client(p, None);
    let (a, b) = tokio::join!(s.probe(), s.probe());
    assert_eq!(a, b);
    assert!(a.unwrap().has_users);
    let (a, b) = tokio::join!(s.restore(t()), s.restore(t()));
    assert_eq!(a.unwrap().subject(), "u");
    assert_eq!(b.unwrap().subject(), "u");
    assert!(s.is_verified_subject("u"));
    assert_eq!(
        s.with_verified_token("u", |bytes| bytes == b"nfs_example"),
        Ok(true)
    );
    assert_eq!(
        s.with_verified_token("other", |_| ()),
        Err(NetError::AccountMismatch)
    );
    assert!(!format!("{:?}", pw()).contains("example-fixture"));
    assert!(!format!("{:?}", t()).contains("nfs_example"));
    assert!(!format!("{:?}", code()).contains("123456"));
    assert_eq!(
        s.open_socket(LegacyWsPolicy::AllowQueryToken)
            .await
            .unwrap_err(),
        NetError::PolicyDenied
    );
}
#[tokio::test]
async fn login_is_not_identity_and_explicit_password_submission_is_singleflight() {
    let mut p = probes();
    p.push(post(
        "auth/login",
        200,
        r#"{"token":"nfs_login","user":{"id":"untrusted-login-body"}}"#,
    ));
    p.push(me("real"));
    let (_n, s) = client(p, Some("real"));
    s.probe().await.unwrap();
    let (a, b) = tokio::join!(s.login("person", pw()), s.login("person", pw()));
    for v in [a, b] {
        assert!(matches!(v,Ok(AuthOutcome::Verified(x)) if x.subject()=="real"));
    }
    assert!(matches!(s.login("other", pw()).await, Err(NetError::Busy)));
}
#[tokio::test]
async fn renewal_is_reverified_and_never_taken_from_public_or_business_headers() {
    let mut p = probes();
    p[0] = data("health", r#"{"status":"ok","version":"1.0.0"}"#)
        .header("x-narrafork-session-token", "nfs_wrong_public")
        .unwrap();
    p.push(
        me("u")
            .header("x-narrafork-session-token", "nfs_rotated")
            .unwrap(),
    );
    p.push(me("u"));
    p.push(
        data("chat/unread", "{}")
            .header("x-narrafork-session-token", "nfs_wrong_read")
            .unwrap()
            .header("cache-control", "private")
            .unwrap()
            .header("cache-control", "no-store")
            .unwrap(),
    );
    let (_n, s) = client(p, None);
    s.probe().await.unwrap();
    s.restore(t()).await.unwrap();
    let read = s.read(ReadRoute::ChatUnread).await.unwrap();
    assert!(read.renewal_suggested());
    assert_eq!(read.cache_control(), Some("private,no-store"));
    assert_eq!(
        s.with_verified_token("u", |v| v == b"nfs_rotated"),
        Ok(true)
    );
}
#[tokio::test]
async fn rotated_or_restored_account_mismatch_closes_and_cannot_rebind() {
    let mut p = probes();
    p.push(
        me("u")
            .header("x-narrafork-session-token", "nfs_rotated")
            .unwrap(),
    );
    p.push(me("other"));
    let (n, s) = client(p, Some("u"));
    s.probe().await.unwrap();
    assert_eq!(s.restore(t()).await, Err(NetError::AccountMismatch));
    assert!(s.is_disconnected());
    assert_eq!(s.with_verified_token("u", |_| ()), Err(NetError::Cancelled));
    assert!(matches!(
        n.select(ep(), Some("other")),
        Err(NetError::AccountMismatch)
    ));
}
#[tokio::test]
async fn mfa_is_one_use_and_bound_to_the_originating_generation() {
    let mut p = probes();
    p.push(post(
        "auth/login",
        200,
        r#"{"mfaRequired":true,"mfaToken":"fixture.challenge","methods":["totp","passkey"]}"#,
    ));
    p.push(post("auth/mfa/verify", 200, r#"{"token":"nfs_mfa"}"#));
    p.push(me("u"));
    let (_n, s) = client(p, None);
    s.probe().await.unwrap();
    let h = match s.login("u", pw()).await.unwrap() {
        AuthOutcome::Mfa(h) => h,
        _ => panic!("expected challenge"),
    };
    assert!(h.supports(MfaMethod::Totp) && h.offers_passkey());
    assert!(!format!("{h:?}").contains("fixture.challenge"));
    assert!(!s.is_verified_subject("u"));
    let (_other, b) = client(probes(), None);
    b.probe().await.unwrap();
    assert_eq!(
        b.verify_mfa(h.clone(), MfaMethod::Totp, code()).await,
        Err(NetError::Cancelled)
    );
    assert_eq!(
        s.verify_mfa(h.clone(), MfaMethod::Totp, code())
            .await
            .unwrap()
            .subject(),
        "u"
    );
    assert_eq!(
        s.verify_mfa(h, MfaMethod::Totp, code()).await,
        Err(NetError::Cancelled)
    );
}
#[tokio::test]
async fn passkey_only_goes_to_site_and_ambiguous_expiry_never_submits_a_password() {
    let mut p = probes();
    p.push(post(
        "auth/login",
        200,
        r#"{"mfaRequired":true,"mfaToken":"synthetic","methods":["passkey"]}"#,
    ));
    p.push(status("auth/me", 401, r#"{"code":"TOKEN_EXPIRED"}"#));
    let (_n, s) = client(p, None);
    s.probe().await.unwrap();
    assert!(matches!(
        s.login("u", pw()).await,
        Ok(AuthOutcome::OpenSite)
    ));
    assert_eq!(
        s.restore(t()).await,
        Err(NetError::Unauthorized(AuthFailure::AmbiguousSessionExpiry))
    );
    assert!(!s.is_verified_subject("u"));
    assert_eq!(s.verify_current().await, Err(NetError::NotVerified));
}
#[tokio::test]
async fn ordinary_401_requires_existing_identity_check_not_login_or_token_deletion() {
    let (_n, s) = online(vec![
        status("chat/unread", 401, r#"{"code":"TOKEN_EXPIRED"}"#),
        me("u"),
    ])
    .await;
    assert_eq!(
        s.read(ReadRoute::ChatUnread).await.unwrap_err(),
        NetError::Unauthorized(AuthFailure::Unknown)
    );
    assert!(!s.is_verified_subject("u"));
    assert_eq!(
        s.read(ReadRoute::ChatUnread).await.unwrap_err(),
        NetError::NotVerified
    );
    assert_eq!(s.verify_current().await.unwrap().subject(), "u");
}
#[tokio::test(start_paused = true)]
async fn retry_after_is_obeyed_even_across_disconnect_reselect() {
    let mut p = vec![status("health", 429, "{}")
        .header("retry-after", "120")
        .unwrap()];
    p.extend(probes());
    let (n, s) = client(p, None);
    assert_eq!(
        s.probe().await,
        Err(NetError::RateLimited {
            retry_after_secs: 120
        })
    );
    s.disconnect();
    let b = n.select(ep(), None).unwrap();
    tokio::time::advance(Duration::from_secs(119)).await;
    assert_eq!(
        b.probe().await,
        Err(NetError::RateLimited {
            retry_after_secs: 1
        })
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(b.probe().await.is_ok());
    let now = SystemTime::UNIX_EPOCH;
    assert_eq!(
        http::retry_after(Some("Thu, 01 Jan 1970 00:02:00 GMT"), now),
        Some(120)
    );
    assert_eq!(
        http::retry_after(Some("99999999999999999999999999999999"), now),
        Some(u64::MAX)
    );
}
#[tokio::test]
async fn only_valid_json_success_passes_and_never_follows_redirects() {
    let inputs = vec![
        (
            status("health", 302, "{}")
                .header("location", "https://other.invalid/")
                .unwrap(),
            NetError::Redirect,
        ),
        (
            status("health", 302, "{}")
                .header("location", "/site/api/auth/status")
                .unwrap(),
            NetError::Redirect,
        ),
        (
            R::json("GET", "/site/api/health", 200, "{\"x\": 1}")
                .unwrap()
                .header("content-type", "text/html")
                .unwrap(),
            NetError::WrongContentType,
        ),
        (data("health", "<html>proxy</html>"), NetError::Protocol),
        (
            data("health", "{}")
                .header("x-narrafork-starting", "1")
                .unwrap(),
            NetError::ServiceUnavailable,
        ),
        (
            data("health", "{}")
                .header("content-length", "9999999")
                .unwrap(),
            NetError::Limit,
        ),
        (status("health", 407, "<html>"), NetError::ProxyAuth),
        (
            status("health", 401, "not JSON"),
            NetError::Unauthorized(AuthFailure::Unknown),
        ),
        (
            data("health", &format!("{}0{}", "[".repeat(66), "]".repeat(66))),
            NetError::Limit,
        ),
        (
            data("health", "{}")
                .header("content-encoding", "gzip")
                .unwrap(),
            NetError::WrongContentType,
        ),
    ];
    for (reply, error) in inputs {
        let (_n, s) = client(vec![reply], None);
        assert_eq!(s.probe().await, Err(error));
        assert_eq!(s.is_disconnected(), error == NetError::Redirect);
    }
    let body = "x".repeat(32 * 1024 + 1);
    let raw = format!("{:X}\r\n{}\r\n0\r\n\r\n", body.len(), body);
    let (_n, s) = client(
        vec![data("health", &raw)
            .header("transfer-encoding", "chunked")
            .unwrap()],
        None,
    );
    assert_eq!(s.probe().await, Err(NetError::Limit));
}
#[tokio::test]
async fn unavailable_database_only_on_precise_first_party_status_code() {
    let (_n, s) = online(vec![
        status("chat/unread", 503, r#"{"code":"POSTGRES_UNSUPPORTED"}"#),
        status("chat/unread", 503, r#"{"error":"proxy"}"#),
    ])
    .await;
    assert_eq!(
        s.read(ReadRoute::ChatUnread).await.unwrap_err(),
        NetError::PostgresUnsupported
    );
    assert_eq!(
        s.read(ReadRoute::ChatUnread).await.unwrap_err(),
        NetError::ServiceUnavailable
    );
}

struct Held(tokio::sync::mpsc::UnboundedSender<DuplexStream>);
impl http::Dialer for Held {
    fn dial<'a>(
        &'a self,
        _: &'a Endpoint,
    ) -> Pin<Box<dyn Future<Output = Result<tls::Stream, NetError>> + Send + 'a>> {
        Box::pin(async move {
            let (c, p) = tokio::io::duplex(16 * 1024);
            self.0.send(p).map_err(|_| NetError::Protocol)?;
            Ok(Box::new(c) as tls::Stream)
        })
    }
}
fn held() -> (
    Network,
    Server,
    tokio::sync::mpsc::UnboundedReceiver<DuplexStream>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let n = Network::synthetic(Arc::new(Held(tx)));
    let s = n.select(ep(), None).unwrap();
    s.0.proof
        .set(Probe {
            version: "fixture".into(),
            commit: None,
            has_users: true,
            registration_open: false,
        })
        .unwrap();
    (n, s, rx)
}
#[tokio::test]
async fn disconnect_drops_idle_http_and_aborts_pending_identity_and_waiters() {
    let (_n, s, mut peer) = held();
    let a = s.clone();
    let first = tokio::spawn(async move { a.restore(t()).await });
    let mut stream = peer.recv().await.unwrap();
    let b = s.clone();
    let wait = tokio::spawn(async move { b.restore(t()).await });
    tokio::task::yield_now().await;
    assert!(matches!(s.login("other", pw()).await, Err(NetError::Busy)));
    s.disconnect();
    assert_eq!(first.await.unwrap(), Err(NetError::Cancelled));
    assert_eq!(wait.await.unwrap(), Err(NetError::Cancelled));
    let mut drain = Vec::new();
    tokio::time::timeout(Duration::from_secs(1), stream.read_to_end(&mut drain))
        .await
        .unwrap()
        .unwrap();
    assert!(!s.is_verified_subject("u"));
}
#[tokio::test(start_paused = true)]
async fn me_timeout_is_bounded_and_does_not_start_another_request() {
    let (_n, s, mut peer) = held();
    let a = s.clone();
    let check = tokio::spawn(async move { a.restore(t()).await });
    let _stream = peer.recv().await.unwrap();
    tokio::time::advance(Duration::from_secs(16)).await;
    assert_eq!(check.await.unwrap(), Err(NetError::Timeout));
    assert!(!s.is_verified_subject("u"));
    assert!(peer.try_recv().is_err());
    assert!(matches!(
        s.restore(t()).await,
        Err(NetError::RateLimited { .. })
    ));
}
#[tokio::test]
async fn suspended_http_consumer_does_not_keep_a_socket_after_disconnect() {
    let (_registry, server, mut peers) = held();
    let mut op = Box::pin(server.restore(t()));
    let mut peer = tokio::select! { biased; _=&mut op=>panic!("unexpected early verification"), io=peers.recv()=>io.unwrap() };
    let mut head = Vec::new();
    loop {
        let b = peer.read_u8().await.unwrap();
        head.push(b);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    server.disconnect();
    // Do not poll `op`: cancellation must reach the transport independently of its UI consumer.
    let mut scratch = [0; 1];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), peer.read(&mut scratch))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(op.await, Err(NetError::Cancelled));
}
#[test]
fn bearer_lexical_limits_and_json_work_are_bounded() {
    for invalid in [
        "",
        "nfs_",
        "oauth2-token",
        "nfs_a/b",
        "nfs_a\r\nb",
        "a..c",
        "a.b.c.d",
    ] {
        assert!(SessionToken::new(invalid.into()).is_err());
    }
    assert!(SessionToken::new("a.b.c".into()).is_ok());
    assert!(Password::new("x".repeat(129)).is_err());
    assert_eq!(http::json_budget(br#"{"text":"[[[,{{{\\\""}"#), Ok(()));
    assert_eq!(http::json_budget(&vec![b','; 262145]), Err(NetError::Limit));
}

#[tokio::test]
async fn conditional_attention_uses_the_exact_mount_and_a_single_authenticated_post() {
    let rev = "a".repeat(64);
    let operation = "b".repeat(32);
    let response = serde_json::json!({"ok":true,"attentionId":"permission:req","verb":"approvePlan",
        "revision":rev,"operationId":operation});
    let (_network, server) = online(vec![
        me("u"),
        post(
            "narrators/human-attention/permission:req/decide",
            200,
            &response.to_string(),
        ),
    ])
    .await;
    server.check_decision_identity("u").await.unwrap();
    assert_eq!(
        server
            .decide_attention(
                "permission:req",
                "approvePlan",
                &rev,
                &operation,
                Arc::new(|| true)
            )
            .await
            .unwrap(),
        response
    );
    // Neither the read pool nor the session layer may retry a consumed write.
    assert!(server
        .decide_attention(
            "permission:req",
            "approvePlan",
            &rev,
            &operation,
            Arc::new(|| true)
        )
        .await
        .is_err());
}

#[tokio::test]
async fn conditional_attention_rechecks_admission_after_connect_and_refuses_bad_targets() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let rev = "a".repeat(64);
    let operation = "b".repeat(32);
    let (_network, server) = online(vec![post(
        "narrators/human-attention/permission:req/decide",
        200,
        "{\"ok\":true}",
    )])
    .await;
    for (attention, verb) in [
        ("question:req", "approvePlan"),
        ("permission:req", "confirmOutline"),
        ("outline:p:req", "approvePlan"),
        ("permission:../req", "approvePlan"),
    ] {
        assert_eq!(
            server
                .decide_attention(attention, verb, &rev, &operation, Arc::new(|| true))
                .await,
            Err(NetError::InvalidInput)
        );
    }
    let checks = Arc::new(AtomicUsize::new(0));
    let gate = checks.clone();
    assert_eq!(
        server
            .decide_attention(
                "permission:req",
                "approvePlan",
                &rev,
                &operation,
                Arc::new(move || gate.fetch_add(1, Ordering::SeqCst) == 0)
            )
            .await,
        Err(NetError::PolicyDenied)
    );
    assert_eq!(checks.load(Ordering::SeqCst), 2);
    assert!(server.is_verified_subject("u"));
    let insecure = Network::scripted_fixture(vec![])
        .unwrap()
        .select(
            Endpoint::parse("http://connector-fixture.invalid/site/").unwrap(),
            None,
        )
        .unwrap();
    assert_eq!(
        insecure
            .decide_attention(
                "permission:req",
                "approvePlan",
                &rev,
                &operation,
                Arc::new(|| true)
            )
            .await,
        Err(NetError::PolicyDenied)
    );
}

#[tokio::test]
async fn decision_revalidation_never_rebinds_to_another_user_or_exports_rotation() {
    let (_network, server) = online(vec![me("somebody-else")]).await;
    assert_eq!(
        server.check_decision_identity("u").await,
        Err(NetError::AccountMismatch)
    );
    assert!(!server.is_verified_subject("u"));
}
