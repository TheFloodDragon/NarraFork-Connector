//! Controlled loopback peers exercise production routing and ownership, without external traffic.
use crate::{
    http::{Call, Dialer, Purpose},
    pool::Pool,
    proxy::Platform,
    Endpoint, LegacyWsPolicy, Lifetime, NetError, Network, ProxyConfig, ProxyCredentials,
    ReadRoute, SessionToken,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{mpsc, Mutex},
    task::{JoinHandle, JoinSet},
};
use url::Url;

#[derive(Debug)]
struct Request {
    connection: usize,
    first_line: String,
    headers: Vec<String>,
    body: Vec<u8>,
}
async fn request(io: &mut BufReader<TcpStream>, connection: usize) -> Option<Request> {
    let mut first_line = String::new();
    if io.read_line(&mut first_line).await.ok()? == 0 {
        return None;
    }
    let mut headers = Vec::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert!(io.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().unwrap();
                assert!(length < 64 * 1024);
            }
        }
        headers.push(line);
        assert!(headers.len() < 64);
    }
    let mut body = vec![0; length];
    io.read_exact(&mut body).await.unwrap();
    Some(Request {
        connection,
        first_line,
        headers,
        body,
    })
}
async fn response(io: &mut TcpStream, body: &str) {
    io.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
}

struct Origin {
    endpoint: Endpoint,
    received: mpsc::UnboundedReceiver<Request>,
    closed: mpsc::UnboundedReceiver<usize>,
    task: JoinHandle<()>,
}
impl Drop for Origin {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Origin {
    async fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint =
            Endpoint::parse(&format!("http://{}/site/", listener.local_addr().unwrap())).unwrap();
        let (seen, received) = mpsc::unbounded_channel();
        let (ended, closed) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut peers = JoinSet::new();
            let mut id = 0;
            loop {
                tokio::select! {
                    result = listener.accept() => {
                        let (io, _) = result.unwrap();
                        id += 1;
                        let connection = id;
                        let seen = seen.clone();
                        let ended = ended.clone();
                        peers.spawn(async move {
                            let mut io = BufReader::new(io);
                            let mut reads = 0;
                            while let Some(r) = request(&mut io, connection).await {
                                let path = r.first_line.split_whitespace().nth(1).unwrap().to_owned();
                                if path.ends_with("/chat/unread") { reads += 1; }
                                if path.ends_with("/partial") || (path == "/partial/api/chat/unread" && reads > 1) {
                                    io.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 32\r\n\r\n{").await.unwrap();
                                    seen.send(r).unwrap();
                                    let mut byte = [0];
                                    let result = io.read(&mut byte).await;
                                    assert!(matches!(result, Ok(0) | Err(_)), "cancelled wire was reused");
                                    break;
                                }
                                seen.send(r).unwrap();
                                if path.ends_with("/drop") { break; }
                                let body = if path.ends_with("/health") {
                                    r#"{"status":"ok","version":"0.1.0","commit":"abc"}"#
                                } else if path.ends_with("/auth/status") {
                                    r#"{"hasUsers":true,"registrationOpen":false}"#
                                } else if path.ends_with("/auth/me") {
                                    r#"{"id":"user","role":"user"}"#
                                } else { "{}" };
                                response(io.get_mut(), body).await;
                            }
                            let _ = ended.send(connection);
                        });
                    },
                    Some(result) = peers.join_next(), if !peers.is_empty() => { result.unwrap(); }
                }
            }
        });
        Self {
            endpoint,
            received,
            closed,
            task,
        }
    }
    async fn next(&mut self) -> Request {
        tokio::time::timeout(Duration::from_secs(2), self.received.recv())
            .await
            .unwrap()
            .unwrap()
    }
    async fn closed(&mut self) -> usize {
        tokio::time::timeout(Duration::from_secs(2), self.closed.recv())
            .await
            .unwrap()
            .unwrap()
    }
}
fn call(endpoint: &Endpoint, path: &str) -> Call<'static> {
    Call {
        url: Url::parse(endpoint.canonical())
            .unwrap()
            .join(path)
            .unwrap(),
        purpose: Purpose::Public,
        token: None,
        body: None,
        limit: 4096,
        admission: None,
    }
}
fn token() -> SessionToken {
    SessionToken::new("nfs_loopback".into()).unwrap()
}

#[tokio::test]
async fn direct_http_reuses_one_connection_but_never_between_auth_lifetimes_or_mounts() {
    let mut origin = Origin::new().await;
    let network = Network::default();
    let server = network.select(origin.endpoint.clone(), None).unwrap();
    server.probe().await.unwrap();
    let health = origin.next().await;
    let status = origin.next().await;
    assert_eq!(health.connection, status.connection);
    assert_eq!(health.first_line, "GET /site/api/health HTTP/1.1\r\n");
    assert!(health.body.is_empty());
    assert!(!health
        .headers
        .iter()
        .any(|h| h.to_ascii_lowercase().starts_with("authorization:")));

    server.restore(token()).await.unwrap();
    let me = origin.next().await;
    assert_ne!(me.connection, health.connection);
    let closed = [origin.closed().await, origin.closed().await];
    assert!(closed.contains(&health.connection) && closed.contains(&me.connection));
    server.read(ReadRoute::ChatUnread).await.unwrap();
    server.read(ReadRoute::ChatUnread).await.unwrap();
    let first = origin.next().await;
    let second = origin.next().await;
    assert_eq!(first.connection, second.connection);
    assert_ne!(first.connection, me.connection);

    server.require_revalidation();
    assert_eq!(origin.closed().await, first.connection);
    server.restore(token()).await.unwrap();
    let revalidated = origin.next().await;
    assert_eq!(origin.closed().await, revalidated.connection);
    server.read(ReadRoute::ChatUnread).await.unwrap();
    let after = origin.next().await;
    assert_ne!(after.connection, first.connection);

    let other_ep =
        Endpoint::parse(&origin.endpoint.canonical().replace("/site/", "/other/")).unwrap();
    let other = network.select(other_ep, None).unwrap();
    other.probe().await.unwrap();
    let other_health = origin.next().await;
    let other_status = origin.next().await;
    assert_eq!(other_health.connection, other_status.connection);
    assert_ne!(other_health.connection, after.connection);
    server.disconnect();
    assert_eq!(origin.closed().await, after.connection);
    assert!(!other.is_disconnected());
    other.disconnect();
    assert_eq!(origin.closed().await, other_health.connection);
}

#[tokio::test]
async fn dropping_partial_response_discards_checked_out_connection_and_never_replays_post() {
    let mut origin = Origin::new().await;
    let pool = Pool::default();
    let dialer = Platform::default();
    let life = Lifetime::new();
    crate::http::send(
        &origin.endpoint,
        &dialer,
        &pool,
        call(&origin.endpoint, "ok"),
        life.clone(),
        &life,
    )
    .await
    .unwrap();
    let initial = origin.next().await;
    let operation = crate::http::send(
        &origin.endpoint,
        &dialer,
        &pool,
        call(&origin.endpoint, "partial"),
        life.clone(),
        &life,
    );
    let mut operation = Box::pin(operation);
    let partial = tokio::select! {
        r = origin.received.recv() => r.unwrap(),
        _ = &mut operation => panic!("partial body completed"),
    };
    assert_eq!(initial.connection, partial.connection);
    drop(operation);
    assert_eq!(origin.closed().await, initial.connection);
    crate::http::send(
        &origin.endpoint,
        &dialer,
        &pool,
        call(&origin.endpoint, "ok"),
        life.clone(),
        &life,
    )
    .await
    .unwrap();
    assert_ne!(origin.next().await.connection, initial.connection);

    let login = Call {
        url: Url::parse(origin.endpoint.canonical())
            .unwrap()
            .join("drop")
            .unwrap(),
        purpose: Purpose::Login,
        token: None,
        body: Some(zeroize::Zeroizing::new(
            br#"{"username":"test","password":"test"}"#.to_vec(),
        )),
        limit: 4096,
        admission: None,
    };
    let result =
        crate::http::send(&origin.endpoint, &dialer, &pool, login, life.clone(), &life).await;
    assert!(result.is_err());
    let attempted = origin.next().await;
    assert!(attempted.first_line.starts_with("POST "));
    assert!(!attempted.body.is_empty());
    assert!(origin.received.try_recv().is_err());
}

#[tokio::test]
async fn inactive_consumer_does_not_prevent_disconnect_from_closing_partial_response() {
    let mut origin = Origin::new().await;
    let network = Network::default();
    let server = network.select(origin.endpoint.clone(), None).unwrap();
    let mut operation = Box::pin(server.call(call(&origin.endpoint, "partial")));
    let received = tokio::select! {
        r = origin.received.recv() => r.unwrap(),
        _ = &mut operation => panic!("partial body completed"),
    };
    server.disconnect();
    // Deliberately stop polling the request while observing server-side EOF.
    assert_eq!(origin.closed().await, received.connection);
    assert!(matches!(operation.await, Err(NetError::Cancelled)));
}

#[tokio::test]
async fn revocation_closes_a_reused_inflight_authenticated_read_without_polling_consumer() {
    let mut origin = Origin::new().await;
    let endpoint =
        Endpoint::parse(&origin.endpoint.canonical().replace("/site/", "/partial/")).unwrap();
    let network = Network::default();
    let server = network.select(endpoint, None).unwrap();
    server.publish("user".into(), Arc::new(token())).unwrap();
    server.read(ReadRoute::ChatUnread).await.unwrap();
    let first = origin.next().await;
    let mut operation = Box::pin(server.read(ReadRoute::ChatUnread));
    let inflight = tokio::select! {
        r = origin.received.recv() => r.unwrap(),
        _ = &mut operation => panic!("partial authenticated body completed"),
    };
    assert_eq!(first.connection, inflight.connection);
    server.require_revalidation();
    assert_eq!(origin.closed().await, inflight.connection);
    assert!(matches!(operation.await, Err(NetError::Cancelled)));
    assert!(!server.is_verified_subject("user"));
    assert_eq!(
        server.read(ReadRoute::ChatUnread).await.unwrap_err(),
        NetError::NotVerified
    );
}

#[tokio::test]
async fn absolute_form_http_proxy_receives_origin_host_and_reuses_connection() {
    let mut proxy = Origin::new().await;
    let parsed = Url::parse(proxy.endpoint.canonical()).unwrap();
    let network = Network::with_proxy(ProxyConfig::Http {
        host: "127.0.0.1".into(),
        port: parsed.port().unwrap(),
    })
    .unwrap();
    let server = network
        .select(
            Endpoint::parse("http://unresolvable.invalid:8080/site").unwrap(),
            None,
        )
        .unwrap();
    server.probe().await.unwrap();
    let health = proxy.next().await;
    let status = proxy.next().await;
    assert_eq!(health.connection, status.connection);
    assert_eq!(
        health.first_line,
        "GET http://unresolvable.invalid:8080/site/api/health HTTP/1.1\r\n"
    );
    assert!(health
        .headers
        .iter()
        .any(|h| h.eq_ignore_ascii_case("host: unresolvable.invalid:8080\r\n")));
    assert!(!health
        .headers
        .iter()
        .any(|h| h.to_ascii_lowercase().starts_with("proxy-authorization:")));
    server.disconnect();
    assert_eq!(proxy.closed().await, health.connection);
}

#[tokio::test]
async fn absolute_form_http_proxy_receives_basic_credentials_on_each_request() {
    let mut proxy = Origin::new().await;
    let parsed = Url::parse(proxy.endpoint.canonical()).unwrap();
    let network = Network::with_proxy_credentials(
        ProxyConfig::Http {
            host: "127.0.0.1".into(),
            port: parsed.port().unwrap(),
        },
        Some(ProxyCredentials::new("user".into(), "pass".into()).unwrap()),
    )
    .unwrap();
    let server = network
        .select(
            Endpoint::parse("http://unresolvable.invalid:8080/site").unwrap(),
            None,
        )
        .unwrap();
    server.probe().await.unwrap();
    let health = proxy.next().await;
    let status = proxy.next().await;
    assert_eq!(health.connection, status.connection);
    for req in [health, status] {
        assert!(req
            .first_line
            .starts_with("GET http://unresolvable.invalid:8080/site/api/"));
        assert!(req.headers.iter().any(|line| {
            line.split_once(": ").is_some_and(|(key, value)| {
                key.eq_ignore_ascii_case("proxy-authorization") && value == "Basic dXNlcjpwYXNz\r\n"
            })
        }));
        assert!(!req
            .headers
            .iter()
            .any(|line| line.to_ascii_lowercase().starts_with("authorization:")));
    }
}

#[tokio::test]
async fn websocket_uses_proxy_credentials_in_connect_but_not_inside_tunnel() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let network = Network::with_proxy_credentials(
        ProxyConfig::Http {
            host: "127.0.0.1".into(),
            port: proxy_port,
        },
        Some(ProxyCredentials::new("user".into(), "pass".into()).unwrap()),
    )
    .unwrap();
    let server = network
        .select(
            Endpoint::parse("http://unresolvable.invalid:8080/site").unwrap(),
            None,
        )
        .unwrap();
    server.publish("user".into(), Arc::new(token())).unwrap();
    let peer = async {
        let (io, _) = listener.accept().await.unwrap();
        let mut io = BufReader::new(io);
        let tunnel = request(&mut io, 1).await.unwrap();
        assert_eq!(
            tunnel.first_line,
            "CONNECT unresolvable.invalid:8080 HTTP/1.1\r\n"
        );
        assert!(!tunnel
            .headers
            .iter()
            .any(|h| h.to_ascii_lowercase().contains("nfs_")));
        assert!(tunnel
            .headers
            .iter()
            .any(|h| h == "Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        io.get_mut()
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .unwrap();
        let (req, wire) = tokio_websockets::ServerBuilder::new()
            .accept(io)
            .await
            .unwrap();
        assert_eq!(req.uri().path(), "/site/ws/narrator");
        assert_eq!(req.headers()["host"], "unresolvable.invalid:8080");
        assert!(!req.headers().contains_key("proxy-authorization"));
        assert_eq!(req.uri().query(), Some("token=nfs_loopback"));
        wire
    };
    let (socket, wire) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(server.open_socket(LegacyWsPolicy::AllowQueryToken), peer)
    })
    .await
    .unwrap();
    assert!(socket.is_ok());
    server.disconnect();
    drop(socket);
    drop(wire);
}

#[tokio::test]
async fn idle_ttl_closes_wire_without_waiting_for_another_request() {
    let mut origin = Origin::new().await;
    let network = Network::default();
    let server = network.select(origin.endpoint.clone(), None).unwrap();
    server.probe().await.unwrap();
    let initial = origin.next().await;
    assert_eq!(initial.connection, origin.next().await.connection);
    tokio::time::pause();
    tokio::time::advance(crate::pool::IDLE_TTL + Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    assert_eq!(origin.closed().await, initial.connection);
}

#[tokio::test]
async fn distinct_lifetimes_never_share_idle_connections() {
    let mut origin = Origin::new().await;
    let pool = Pool::default();
    let dialer = Platform::default();
    let server = Lifetime::new();
    let first = Lifetime::new();
    let second = Lifetime::new();
    for scope in [&first, &second, &first, &second] {
        crate::http::send(
            &origin.endpoint,
            &dialer,
            &pool,
            call(&origin.endpoint, "ok"),
            scope.clone(),
            &server,
        )
        .await
        .unwrap();
    }
    let a = origin.next().await;
    let b = origin.next().await;
    assert_ne!(a.connection, b.connection);
    assert_eq!(a.connection, origin.next().await.connection);
    assert_eq!(b.connection, origin.next().await.connection);
    first.cancel();
    assert_eq!(origin.closed().await, a.connection);
    crate::http::send(
        &origin.endpoint,
        &dialer,
        &pool,
        call(&origin.endpoint, "ok"),
        second.clone(),
        &server,
    )
    .await
    .unwrap();
    assert_eq!(origin.next().await.connection, b.connection);
    server.cancel();
    assert_eq!(origin.closed().await, b.connection);
}

#[tokio::test]
async fn direct_http_websocket_uses_plaintext_loopback_connection() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let network = Network::default();
    let endpoint =
        Endpoint::parse(&format!("http://{}/site", listener.local_addr().unwrap())).unwrap();
    let server = network.select(endpoint, None).unwrap();
    server.publish("user".into(), Arc::new(token())).unwrap();
    let accepted = async {
        let (io, _) = listener.accept().await.unwrap();
        tokio_websockets::ServerBuilder::new()
            .accept(io)
            .await
            .unwrap()
    };
    let (opened, (request, _peer)) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(
            server.open_socket(LegacyWsPolicy::AllowQueryToken),
            accepted
        )
    })
    .await
    .unwrap();
    assert!(opened.is_ok());
    assert_eq!(request.uri().path(), "/site/ws/narrator");
    server.disconnect();
}

#[tokio::test]
async fn websocket_custom_dialer_never_bypasses_route() {
    struct Routed(Mutex<Option<crate::tls::Stream>>);
    impl Dialer for Routed {
        fn permits_socket(&self) -> bool {
            true
        }
        fn dial<'a>(
            &'a self,
            _ep: &'a Endpoint,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<crate::tls::Stream, NetError>> + Send + 'a>,
        > {
            Box::pin(async { self.0.lock().await.take().ok_or(NetError::Offline) })
        }
    }
    let (local, peer) = tokio::io::duplex(16 * 1024);
    let network = Network::synthetic(Arc::new(Routed(Mutex::new(Some(Box::new(local))))));
    let server = network
        .select(
            Endpoint::parse("http://unresolvable.invalid/site").unwrap(),
            None,
        )
        .unwrap();
    server.publish("user".into(), Arc::new(token())).unwrap();
    let builder = tokio_websockets::ServerBuilder::new();
    let (opened, accepted) = tokio::join!(
        server.open_socket(LegacyWsPolicy::AllowQueryToken),
        builder.accept(peer)
    );
    assert!(opened.is_ok());
    let (request, _) = accepted.unwrap();
    assert_eq!(request.uri().path(), "/site/ws/narrator");
    server.disconnect();
}
