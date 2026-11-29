//! Synthetic in-memory peers only. No listener, DNS, platform store or production instance.
use super::*;
use serde_json::{json, Value};
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio_websockets::{CloseCode, ServerBuilder};

type Peer = WebSocketStream<DuplexStream>;
fn endpoint() -> Endpoint {
    Endpoint::parse("https://[::1]:8443/one/mount").unwrap()
}
fn socket() -> (
    NarratorSocket,
    Peer,
    Lifetime,
    oneshot::Receiver<Option<NetError>>,
) {
    let (local, remote) = duplex(32 * 1024);
    let wire = ClientBuilder::new()
        .limits(Limits::default().max_payload_len(Some(FRAME_LIMIT)))
        .take_over(local);
    let life = Lifetime::new();
    let (tx, rx) = oneshot::channel();
    let socket = spawn(
        wire,
        life.clone(),
        || false,
        move |reason| {
            let _ = tx.send(reason);
        },
    );
    (socket, ServerBuilder::new().serve(remote), life, rx)
}
async fn next_from(peer: &mut Peer) -> Value {
    let f = peer.next().await.unwrap().unwrap();
    serde_json::from_slice(f.as_payload()).unwrap()
}
async fn json_to(peer: &mut Peer, v: Value) {
    peer.send(Message::text(v.to_string())).await.unwrap();
}
async fn read_from(s: &mut NarratorSocket) -> Value {
    serde_json::from_slice(s.next().await.unwrap().as_bytes()).unwrap()
}
async fn request_head(peer: &mut DuplexStream) {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        bytes.push(peer.read_u8().await.unwrap());
        assert!(bytes.len() <= 2048);
    }
}

#[tokio::test]
async fn only_the_selected_mount_and_one_encoded_query_parameter_reach_the_tls_peer() {
    let (client, peer) = duplex(16 * 1024);
    let ep = endpoint();
    let token = "test-fixture/a+b?x&share=not-authority%";
    let (opened, ()) = tokio::join!(upgrade(&ep, token, client), async {
        let builder = ServerBuilder::new();
        let (req, _ws) = builder.accept(peer).await.unwrap();
        assert_eq!(req.method(), "GET");
        assert_eq!(req.uri().path(), "/one/mount/ws/narrator");
        assert_eq!(req.headers()["host"], "[::1]:8443");
        assert!(
            req.headers().get("authorization").is_none() && req.headers().get("cookie").is_none()
        );
        let mut params = url::form_urlencoded::parse(req.uri().query().unwrap().as_bytes());
        let (key, value) = params.next().unwrap();
        assert_eq!(key, "token");
        assert_eq!(value, token);
        assert!(params.next().is_none());
    });
    assert!(opened.is_ok());
}

#[tokio::test]
async fn redirects_auth_and_retry_headers_do_not_leave_the_first_peer_or_leak_details() {
    for (status, extra, want) in [
        (
            "302 Found",
            "Location: https://wrong.invalid/?token=private-fixture\r\n",
            NetError::Redirect,
        ),
        (
            "401 Unauthorized",
            "",
            NetError::Unauthorized(AuthFailure::Unknown),
        ),
        ("407 Proxy Authentication Required", "", NetError::ProxyAuth),
        (
            "429 Slow",
            "Retry-After: 327\r\n",
            NetError::RateLimited {
                retry_after_secs: 327,
            },
        ),
        ("503 Busy", "", NetError::ServiceUnavailable),
    ] {
        let ep = endpoint();
        let (local, mut peer) = duplex(4096);
        let (result, ()) = tokio::join!(upgrade(&ep, "fake", local), async {
            request_head(&mut peer).await;
            peer.write_all(format!("HTTP/1.1 {status}\r\n{extra}\r\n").as_bytes())
                .await
                .unwrap();
            let mut one = [0u8; 1];
            assert_eq!(peer.read(&mut one).await.unwrap(), 0);
        });
        let err = result.err().unwrap();
        assert_eq!(err, want);
        assert!(!err.to_string().contains("private-fixture"));
    }
}

#[tokio::test]
async fn protects_partial_handshake_buffers_and_preserves_coalesced_data() {
    let ep = endpoint();
    let (local, mut peer) = duplex(32 * 1024);
    let (result, ()) = tokio::join!(upgrade(&ep, "fake", local), async {
        request_head(&mut peer).await;
        peer.write_all(&vec![b'z'; HANDSHAKE_LIMIT]).await.unwrap(); // no terminating CRLF
    });
    assert_eq!(result.err(), Some(NetError::Limit));
    let head = b"HTTP/1.1 101 OK\r\nUpgrade: WebSocket\r\nConnection: keep-alive, upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
    assert!(validate_head(head).is_ok());
    let mut bytes = head.to_vec();
    bytes.extend_from_slice(b"first frame");
    let (local, mut peer) = duplex(1024);
    peer.write_all(&bytes).await.unwrap();
    drop(peer);
    let mut checked = CheckedHead::new(local);
    let mut seen = Vec::new();
    checked.read_to_end(&mut seen).await.unwrap();
    assert_eq!(seen, bytes);
    for h in [
        "Upgrade: HTTP/2",
        "Connection: keep-alive",
        "Sec-WebSocket-Protocol: unsolicited",
        "Sec-WebSocket-Extensions: permessage-deflate",
        "Content-Length: 42",
        "Sec-WebSocket-Accept: two",
    ] {
        let mut bad = head[..head.len() - 2].to_vec();
        bad.extend_from_slice(h.as_bytes());
        bad.extend_from_slice(b"\r\n\r\n");
        assert_eq!(validate_head(&bad), Err(NetError::Protocol));
    }
}

#[tokio::test(start_paused = true)]
async fn five_narrators_share_an_idle_safe_socket_and_never_generate_presence_or_chat() {
    let (mut s, mut peer, _, released) = socket();
    assert_eq!(
        s.subscribe_activity(&["n0"]).await,
        Err(NetError::PolicyDenied)
    );
    for n in 0..5 {
        let id = format!("n{n}");
        let req = s.subscribe_messages(&id, None).await.unwrap();
        assert_eq!(
            next_from(&mut peer).await,
            json!({"type":"subscribe", "narratorIds":[id], "kind":"messages", "requestId":req.as_str()})
        );
        assert_eq!(s.subscribe_messages(&id, None).await.unwrap(), req); // no second wire frame
    }
    json_to(
        &mut peer,
        json!({"type":"chat:message","roomId":"unwatched","text":"private-fixture"}),
    )
    .await;
    for n in 0..5 {
        json_to(
            &mut peer,
            json!({"type":"message", "narratorId":format!("n{n}"), "message":"private-fixture"}),
        )
        .await;
    }
    for n in 0..5 {
        let frame = s.next().await.unwrap();
        assert!(!format!("{frame:?}").contains("private-fixture"));
        assert_eq!(
            serde_json::from_slice::<Value>(frame.as_bytes()).unwrap()["narratorId"],
            format!("n{n}")
        );
    }
    json_to(&mut peer, json!({"type":"ping"})).await;
    assert_eq!(next_from(&mut peer).await, json!({"type":"pong"}));
    peer.send(Message::ping("rfc")).await.unwrap();
    let pong = peer.next().await.unwrap().unwrap();
    assert!(pong.is_pong());
    assert_eq!(&pong.as_payload()[..], b"rfc");
    assert!(tokio::time::timeout(Duration::from_secs(1), peer.next())
        .await
        .is_err());
    s.close().await;
    assert_eq!(released.await.unwrap(), None);
    assert!(peer.next().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn b_downgrades_unsubscribes_and_drops_delayed_or_unscoped_payloads() {
    let (mut s, mut peer, _, _) = socket();
    s.enable_verified_activity();
    let hot = s.subscribe_messages("n", None).await.unwrap();
    let _ = next_from(&mut peer).await;
    json_to(
        &mut peer,
        json!({"type":"message_upserted","narratorId":"n","message":null}),
    )
    .await;
    json_to(&mut peer, json!({"type":"ping"})).await;
    let _ = next_from(&mut peer).await; // old frame is buffered
    let a = s.subscribe_activity(&["n", "m", "n"]).await.unwrap();
    assert_eq!(
        next_from(&mut peer).await,
        json!({"type":"subscribe","kind":"activity","narratorIds":["m","n"],"requestId":a.as_str(),"downgrade":true})
    );
    json_to(
        &mut peer,
        json!({"type":"streaming_snapshot","subscriptionRequestId":hot.as_str(),"narratorId":"n"}),
    )
    .await;
    json_to(
        &mut peer,
        json!({"type":"message_upserted","narratorId":"n","message":"discard"}),
    )
    .await;
    json_to(&mut peer, json!({"type":"activity_snapshot","narratorId":"n","subscriptionRequestId":a.as_str(),"toolCalls":[]})).await;
    assert_eq!(read_from(&mut s).await["type"], "activity_snapshot");
    s.unsubscribe(&["n", "n"]).await.unwrap();
    assert_eq!(
        next_from(&mut peer).await,
        json!({"type":"unsubscribe","narratorIds":["n"]})
    );
    json_to(&mut peer, json!({"type":"list_state_snapshot","items":[{"narratorId":"n","status":"stale"},{"narratorId":"m","status":"running"}]})).await;
    assert_eq!(
        read_from(&mut s).await,
        json!({"type":"list_state_snapshot","items":[{"narratorId":"m","status":"running"}]})
    );
    s.close().await;
}

fn coordinate(version: u64) -> Option<WsCoordinates> {
    Some(WsCoordinates {
        version: Some(version),
        parent_last_message_id: Some("m1".into()),
        child_anchors: vec![WsChildAnchor {
            parent_tool_use_id: "tool1".into(),
            narrator_id: Some("child1".into()),
            last_message_id: Some("c1".into()),
        }],
    })
}
#[tokio::test(start_paused = true)]
async fn only_a_matching_ack_releases_one_of_two_catchups() {
    let (mut s, mut peer, _, _) = socket();
    let m = s.subscribe_messages("a", coordinate(7)).await.unwrap();
    assert_eq!(
        next_from(&mut peer).await,
        json!({"type":"subscribe","kind":"messages","narratorIds":["a"],"version":7,"requestId":m.as_str(),
        "catchUpCursor":{"parentLastMessageId":"m1","childAnchors":[{"parentToolUseId":"tool1","narratorId":"child1","lastMessageId":"c1"}]}})
    );
    let _ = s.subscribe_messages("b", coordinate(8)).await.unwrap();
    let _ = next_from(&mut peer).await;
    assert_eq!(
        s.subscribe_messages("c", coordinate(9)).await,
        Err(NetError::Busy)
    );
    for (id, req) in [("b", m.as_str()), ("a", "old")] {
        json_to(
            &mut peer,
            json!({"type":"sync_ok","version":7,"narratorId":id,"subscriptionRequestId":req}),
        )
        .await;
    }
    json_to(
        &mut peer,
        json!({"type":"sync_ok","narratorId":"a","requestId":m.as_str()}),
    )
    .await;
    json_to(
        &mut peer,
        json!({"type":"streaming_snapshot","narratorId":"a","subscriptionRequestId":m.as_str()}),
    )
    .await;
    assert_eq!(read_from(&mut s).await["type"], "streaming_snapshot");
    assert_eq!(
        s.subscribe_messages("c", coordinate(9)).await,
        Err(NetError::Busy)
    );
    s.unsubscribe(&["a"]).await.unwrap();
    let _ = next_from(&mut peer).await;
    assert_eq!(
        s.subscribe_messages("c", coordinate(9)).await,
        Err(NetError::Busy)
    );
    json_to(
        &mut peer,
        json!({"type":"full_reload","narratorId":"a","subscriptionRequestId":m.as_str()}),
    )
    .await;
    json_to(&mut peer, json!({"type":"ping"})).await;
    let _ = next_from(&mut peer).await;
    assert!(s.subscribe_messages("c", coordinate(9)).await.is_ok());
    s.close().await;
}

#[tokio::test(start_paused = true)]
async fn validates_control_and_distinct_ids_and_never_confuses_missing_ack_with_sync() {
    let (mut s, mut peer, _, released) = socket();
    for invalid in [
        "",
        "/n",
        "n\n",
        "../n",
        "n?access",
        "{\"type\":\"presence_join\"}",
    ] {
        assert_eq!(
            s.subscribe_messages(invalid, None).await,
            Err(NetError::InvalidInput)
        );
    }
    assert_eq!(
        s.subscribe_messages("n", Some(WsCoordinates::default()))
            .await,
        Err(NetError::InvalidInput)
    );
    s.enable_verified_activity();
    assert_eq!(
        s.subscribe_activity(&["n"; 101]).await,
        Err(NetError::Limit)
    );
    for n in 0..HOT_LIMIT {
        s.subscribe_messages(&format!("n{n}"), None).await.unwrap();
        let _ = next_from(&mut peer).await;
    }
    assert_eq!(
        s.subscribe_messages("another", None).await,
        Err(NetError::Limit)
    );
    let ids: Vec<_> = (0..ACTIVITY_LIMIT).map(|n| format!("a{n}")).collect();
    let refs: Vec<_> = ids.iter().map(String::as_str).collect();
    s.subscribe_activity(&refs).await.unwrap();
    let _ = next_from(&mut peer).await;
    assert_eq!(s.subscribe_activity(&["more"]).await, Err(NetError::Limit));
    s.subscribe_messages("n0", coordinate(2)).await.unwrap();
    let _ = next_from(&mut peer).await;
    tokio::time::advance(ACK_TIMEOUT).await;
    assert!(matches!(s.next().await, Err(NetError::Timeout)));
    assert_eq!(released.await.unwrap(), Some(NetError::Timeout));
}

#[tokio::test(start_paused = true)]
async fn disconnect_releases_unpolled_or_blocked_io_and_wipes_queued_private_frames() {
    let (mut s, mut peer, life, released) = socket();
    s.subscribe_messages("n", None).await.unwrap();
    let _ = next_from(&mut peer).await;
    json_to(
        &mut peer,
        json!({"type":"message","narratorId":"n","message":"do-not-deliver"}),
    )
    .await;
    json_to(&mut peer, json!({"type":"ping"})).await;
    let _ = next_from(&mut peer).await;
    life.cancel();
    assert_eq!(released.await.unwrap(), None);
    assert!(peer.next().await.is_none());
    assert!(matches!(s.next().await, Err(NetError::Cancelled)));
    assert_eq!(
        s.subscribe_messages("n", None).await,
        Err(NetError::Cancelled)
    );
    let (local, mut peer) = duplex(1);
    let life = Lifetime::new();
    let (tx, rx) = oneshot::channel();
    let mut s = spawn(
        ClientBuilder::new().take_over(local),
        life.clone(),
        || false,
        move |e| {
            let _ = tx.send(e);
        },
    );
    let task = tokio::spawn(async move { s.subscribe_messages("blocked", None).await });
    let _first_byte = peer.read_u8().await.unwrap();
    life.cancel();
    assert_eq!(rx.await.unwrap(), None);
    assert_eq!(task.await.unwrap(), Err(NetError::Cancelled));
}

#[tokio::test(start_paused = true)]
async fn revocation_purges_body_and_reauthorization_really_resubscribes() {
    let (mut s, mut peer, _, _) = socket();
    let old = s.subscribe_messages("a", None).await.unwrap();
    let _ = next_from(&mut peer).await;
    json_to(
        &mut peer,
        json!({"type":"message","narratorId":"a","message":"stale"}),
    )
    .await;
    json_to(
        &mut peer,
        json!({"type":"project_access_changed","projectId":"p","reason":"members_changed"}),
    )
    .await;
    json_to(
        &mut peer,
        json!({"type":"message","narratorId":"a","message":"late"}),
    )
    .await;
    json_to(&mut peer, json!({"type":"ping"})).await;
    let _ = next_from(&mut peer).await;
    assert_eq!(read_from(&mut s).await["type"], "project_access_changed");
    assert!(tokio::time::timeout(Duration::from_millis(10), s.next())
        .await
        .is_err());
    let new = s.subscribe_messages("a", None).await.unwrap();
    assert_ne!(new, old);
    let _ = next_from(&mut peer).await;
    json_to(
        &mut peer,
        json!({"type":"subscribe_denied","narratorId":"a","requestId":new.as_str()}),
    )
    .await;
    json_to(
        &mut peer,
        json!({"type":"block_delta","narratorId":"a","delta":"late"}),
    )
    .await;
    json_to(&mut peer, json!({"type":"ping"})).await;
    let _ = next_from(&mut peer).await;
    assert_eq!(read_from(&mut s).await["type"], "subscribe_denied");
    assert!(tokio::time::timeout(Duration::from_millis(10), s.next())
        .await
        .is_err());
}

#[tokio::test(start_paused = true)]
async fn heartbeat_close_classification_and_backpressure_are_terminal_without_peer_text() {
    for (code, want, backoff) in [
        (4001, NetError::RequiresProbe, Some(NetError::RequiresProbe)),
        (1013, NetError::Busy, Some(NetError::ServiceUnavailable)),
        (1000, NetError::Offline, None),
    ] {
        let (mut s, mut peer, _, released) = socket();
        peer.send(Message::close(
            Some(CloseCode::try_from(code).unwrap()),
            "arbitrary private peer text",
        ))
        .await
        .unwrap();
        assert!(matches!(s.next().await,Err(e) if e==want));
        assert_eq!(released.await.unwrap(), backoff);
    }
    let (mut s, _peer, _, released) = socket();
    tokio::task::yield_now().await;
    tokio::time::advance(HEARTBEAT_TIMEOUT).await;
    assert!(matches!(s.next().await, Err(NetError::Timeout)));
    assert_eq!(released.await.unwrap(), Some(NetError::Timeout));
    let (mut s, mut peer, _, released) = socket();
    s.subscribe_messages("a", None).await.unwrap();
    let _ = next_from(&mut peer).await;
    for _ in 0..=QUEUE_FRAMES {
        json_to(&mut peer, json!({"type":"message","narratorId":"a"})).await;
    }
    assert_eq!(released.await.unwrap(), None);
    assert!(matches!(s.next().await, Err(NetError::Limit)));
}

#[tokio::test(start_paused = true)]
async fn rejects_control_floods_oversized_frames_and_server_subscription_limits() {
    let (mut s, mut peer, _, _) = socket();
    for _ in 0..8 {
        json_to(&mut peer, json!({"type":"ping"})).await;
        assert_eq!(next_from(&mut peer).await, json!({"type":"pong"}));
    }
    json_to(&mut peer, json!({"type":"ping"})).await;
    assert!(matches!(s.next().await, Err(NetError::Limit)));
    let (mut s, mut peer, _, _) = socket();
    json_to(&mut peer,json!({"type":"error","code":"NARRATOR_SUBSCRIPTION_LIMIT_EXCEEDED","message":"secret fixture"})).await;
    assert!(matches!(s.next().await, Err(NetError::Limit)));
    let (mut s, peer, _, _) = socket();
    let mut transport = peer.into_inner();
    // Advertise an oversized frame without allocating or sending its payload.
    let mut header = vec![0x81, 127];
    header.extend_from_slice(&((FRAME_LIMIT + 1) as u64).to_be_bytes());
    transport.write_all(&header).await.unwrap();
    assert!(matches!(s.next().await, Err(NetError::Limit)));
}

#[tokio::test(start_paused = true)]
async fn auth_freeze_reports_its_own_4001_and_separate_disconnect_wins() {
    use std::sync::atomic::AtomicBool;
    let (local, remote) = duplex(1024);
    let life = Lifetime::new();
    let freeze = life.clone();
    let marker = Arc::new(AtomicBool::new(false));
    let read = marker.clone();
    let set = marker.clone();
    let (tx, rx) = oneshot::channel();
    let mut s = spawn(
        ClientBuilder::new().take_over(local),
        life,
        move || read.load(Ordering::Acquire),
        move |reason| {
            if reason == Some(NetError::RequiresProbe) {
                set.store(true, Ordering::Release);
                freeze.cancel();
            }
            let _ = tx.send(reason);
        },
    );
    let mut peer = ServerBuilder::new().serve(remote);
    peer.send(Message::close(
        Some(CloseCode::try_from(4001).unwrap()),
        "ignored",
    ))
    .await
    .unwrap();
    assert_eq!(rx.await.unwrap(), Some(NetError::RequiresProbe));
    assert!(matches!(s.next().await, Err(NetError::RequiresProbe)));
    marker.store(false, Ordering::Release); // host disconnected, reprobed, or selected a new epoch
    assert!(matches!(s.next().await, Err(NetError::Cancelled)));
}

#[tokio::test(start_paused = true)]
async fn hints_and_activity_never_forward_unrelated_bodies_and_unknown_json_is_bounded() {
    let (mut s, mut peer, _, _) = socket();
    json_to(
        &mut peer,
        json!({"type":"knowledge:review_inbox_changed","preview":"private-fixture"}),
    )
    .await;
    assert_eq!(
        read_from(&mut s).await,
        json!({"type":"knowledge:review_inbox_changed"})
    );
    s.enable_verified_activity();
    s.subscribe_activity(&["n"]).await.unwrap();
    let _ = next_from(&mut peer).await;
    json_to(&mut peer,json!({"type":"tool_completed","narratorId":"n","toolUseId":"t","toolName":"test","status":"done","output":"private-fixture"})).await;
    assert_eq!(
        read_from(&mut s).await,
        json!({"type":"tool_completed","narratorId":"n","toolUseId":"t","toolName":"test","status":"done"})
    );
    let deep = format!(
        r#"{{"type":"unknown","extra":{}0{}}}"#,
        "[".repeat(80),
        "]".repeat(80)
    );
    peer.send(Message::text(deep)).await.unwrap();
    assert!(matches!(s.next().await, Err(NetError::Limit)));
}

#[tokio::test(start_paused = true)]
async fn outbound_budget_and_buffer_byte_limit_do_not_silently_lose_data() {
    let (mut s, mut peer, _, _) = socket();
    for _ in 0..32 {
        s.subscribe_messages("a", None).await.unwrap();
        let _ = next_from(&mut peer).await;
        s.unsubscribe(&["a"]).await.unwrap();
        let _ = next_from(&mut peer).await;
    }
    assert_eq!(s.subscribe_messages("a", None).await, Err(NetError::Busy));
    tokio::time::advance(CONTROL_WINDOW).await;
    s.subscribe_messages("a", None).await.unwrap();
    let _ = next_from(&mut peer).await;
    let inbox = Inbox::default();
    let chunk = vec![0; FRAME_LIMIT];
    inbox.push(Some("a"), &chunk).unwrap();
    inbox.push(Some("a"), &chunk).unwrap();
    assert_eq!(inbox.push(Some("a"), b"x"), Err(NetError::Limit));
    s.close().await;
}
