use super::*;
use std::time::Duration;
use tokio::{
    io::{duplex, AsyncRead},
    net::TcpListener,
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(3);

async fn listener() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").await.unwrap()
}

fn config(listener: &TcpListener, socks: bool) -> ProxyConfig {
    let host = "127.0.0.1".into();
    let port = listener.local_addr().unwrap().port();
    if socks {
        ProxyConfig::Socks5 { host, port }
    } else {
        ProxyConfig::Http { host, port }
    }
}

async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> Vec<u8> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        assert!(head.len() < CONNECT_LIMIT);
        head.push(stream.read_u8().await.unwrap());
    }
    head
}

#[test]
fn proxy_settings_are_tagged_closed_and_default_to_direct() {
    assert_eq!(
        serde_json::to_value(ProxyConfig::default()).unwrap(),
        serde_json::json!({"mode": "direct"})
    );
    for value in [
        serde_json::json!({"mode": "direct"}),
        serde_json::json!({"mode": "http", "host": "proxy.example", "port": 8080}),
        serde_json::json!({"mode": "socks5", "host": "::1", "port": 1080}),
    ] {
        let config: ProxyConfig = serde_json::from_value(value.clone()).unwrap();
        config.validate().unwrap();
        assert_eq!(serde_json::to_value(config).unwrap(), value);
    }
    for value in [
        serde_json::json!({}),
        serde_json::json!({"mode": "direct", "host": "proxy.example"}),
        serde_json::json!({"mode": "direct", "port": 8080}),
        serde_json::json!({"mode": "http", "host": "proxy.example", "port": 8080, "password": "x"}),
        serde_json::json!({"mode": "socks5", "host": "proxy.example", "port": 1080, "username": "x"}),
        serde_json::json!({"mode": "system"}),
        serde_json::json!({"mode": "http", "host": "proxy.example"}),
        serde_json::json!({"mode": "http", "host": "proxy.example", "port": 65536}),
    ] {
        assert!(serde_json::from_value::<ProxyConfig>(value).is_err());
    }
}

#[test]
fn proxy_credentials_use_wire_byte_limits_and_remain_private_in_debug_output() {
    let max = "界".repeat(85);
    let credentials = ProxyCredentials::new(max.clone(), "fixture-secret".into()).unwrap();
    assert_eq!(credentials.username().len(), 255);
    assert!(!format!("{credentials:?}").contains("fixture-secret"));
    for invalid in ["".into(), max + "界", "user\r".into(), "user\u{85}".into()] {
        assert_eq!(
            ProxyCredentials::new(invalid.clone(), "valid".into()).unwrap_err(),
            NetError::InvalidInput
        );
        assert_eq!(
            ProxyCredentials::new("valid".into(), invalid).unwrap_err(),
            NetError::InvalidInput
        );
    }
    let credentials = ProxyCredentials::new("user:name".into(), "password".into()).unwrap();
    assert_eq!(
        credentials.validate_for(&ProxyConfig::Http {
            host: "proxy.example".into(),
            port: 8080
        }),
        Err(NetError::InvalidInput)
    );
    assert!(credentials
        .validate_for(&ProxyConfig::Socks5 {
            host: "proxy.example".into(),
            port: 1080
        })
        .is_ok());
    assert_eq!(
        credentials.validate_for(&ProxyConfig::default()),
        Err(NetError::InvalidInput)
    );
}

#[test]
fn proxy_host_validation_rejects_urls_credentials_and_ambiguous_addresses() {
    for host in [
        "",
        "http://proxy.example",
        "https://proxy.example",
        "user@proxy.example",
        "user:password@proxy.example",
        "proxy.example/path",
        "proxy.example\\path",
        "proxy.example?query",
        "proxy.example#fragment",
        "proxy.example:8080",
        " proxy.example",
        "proxy.example ",
        "proxy\texample",
        "proxy\r\nexample",
        "proxy\0example",
        "proxy\u{a0}example",
        "%70roxy.example",
        "127.1",
        "0177.0.0.1",
        "0x7f000001",
        "2130706433",
        "127.0.0.256",
        "127.0.0.01",
        "1.2.3.4.5",
        "1.2.3.-1",
        "[127.0.0.1]",
        "[::1",
        "::1]",
        "[::1]:1080",
        "::ffff:999.1.1.1",
        "fe80::1%eth0",
        "2001:db8::g",
        "_proxy.example",
        "-proxy.example",
        "proxy-.example",
        "proxy..example",
        ".proxy.example",
        ".",
    ] {
        for config in [
            ProxyConfig::Http {
                host: host.into(),
                port: 8080,
            },
            ProxyConfig::Socks5 {
                host: host.into(),
                port: 1080,
            },
        ] {
            assert_eq!(config.validate(), Err(NetError::InvalidInput), "{host:?}");
            assert!(Platform::new(config).is_err());
        }
    }
    for host in [format!("{}.example", "a".repeat(64)), "a.".repeat(128)] {
        assert!(ProxyConfig::Http { host, port: 80 }.validate().is_err());
    }
    assert_eq!(
        ProxyConfig::Http {
            host: "localhost".into(),
            port: 0
        }
        .validate(),
        Err(NetError::InvalidInput)
    );
}

#[test]
fn proxy_hosts_are_canonical_without_ipv6_brackets() {
    for (input, expected) in [
        ("Proxy.Example", "proxy.example"),
        ("localhost", "localhost"),
        ("proxy.example.", "proxy.example."),
        ("127.0.0.1", "127.0.0.1"),
        ("::1", "::1"),
        ("[2001:0DB8::0001]", "2001:db8::1"),
        ("例子.测试", "xn--fsqu00a.xn--0zwm56d"),
    ] {
        let config = ProxyConfig::Socks5 {
            host: input.into(),
            port: 1080,
        };
        assert_eq!(
            config.canonicalized().unwrap(),
            ProxyConfig::Socks5 {
                host: expected.into(),
                port: 1080
            }
        );
    }
}

async fn socks_case(endpoint: &str, request: Vec<u8>, reply: Vec<u8>) {
    let proxy = listener().await;
    let platform = Platform::new(config(&proxy, true)).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut greeting = [0; 3];
        stream.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [5, 1, 0]);
        stream.write_all(&[5, 0]).await.unwrap();
        let mut received = vec![0; request.len()];
        stream.read_exact(&mut received).await.unwrap();
        assert_eq!(received, request);
        stream.write_all(&reply).await.unwrap();
        stream.write_all(b"connected").await.unwrap();
    });
    let endpoint = Endpoint::parse(endpoint).unwrap();
    let mut stream = timeout(WAIT, platform.dial(&endpoint))
        .await
        .unwrap()
        .unwrap();
    let mut payload = [0; 9];
    timeout(WAIT, stream.read_exact(&mut payload))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&payload, b"connected");
    server.await.unwrap();
}

#[tokio::test]
async fn socks5_sends_domain_to_proxy_without_local_resolution() {
    let domain = b"not-in-dns.invalid";
    let mut request = vec![5, 1, 0, 3, domain.len() as u8];
    request.extend_from_slice(domain);
    request.extend_from_slice(&8123_u16.to_be_bytes());
    socks_case(
        "http://not-in-dns.invalid:8123/mount/",
        request,
        vec![5, 0, 0, 1, 127, 0, 0, 1, 0, 0],
    )
    .await;
}

#[tokio::test]
async fn authenticated_socks5_sends_rfc1929_credentials_before_connecting() {
    let proxy = listener().await;
    let username = "界".repeat(85);
    let password = "密码 :+";
    let creds = ProxyCredentials::new(username.clone(), password.into()).unwrap();
    let platform = Platform::with_credentials(config(&proxy, true), Some(creds)).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut greeting = [0; 3];
        stream.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [5, 1, 2]);
        stream.write_all(&[5, 2]).await.unwrap();

        let mut auth = vec![0; 3 + username.len() + password.len()];
        stream.read_exact(&mut auth).await.unwrap();
        assert_eq!(auth[..2], [1, 255]);
        assert_eq!(&auth[2..257], username.as_bytes());
        assert_eq!(usize::from(auth[257]), password.len());
        assert_eq!(&auth[258..], password.as_bytes());
        stream.write_all(&[1, 0]).await.unwrap();

        let mut request = [0; 21];
        stream.read_exact(&mut request).await.unwrap();
        assert_eq!(&request[..5], &[5, 1, 0, 3, 14]);
        assert_eq!(&request[5..19], b"origin.invalid");
        assert_eq!(&request[19..], &8080_u16.to_be_bytes());
        stream
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
            .await
            .unwrap();
        stream.write_all(b"connected").await.unwrap();
    });
    let endpoint = Endpoint::parse("http://origin.invalid:8080/").unwrap();
    let mut stream = timeout(WAIT, platform.dial(&endpoint))
        .await
        .unwrap()
        .unwrap();
    let mut payload = [0; 9];
    timeout(WAIT, stream.read_exact(&mut payload))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&payload, b"connected");
    server.await.unwrap();
}

#[tokio::test]
async fn socks5_sends_ipv4_and_ipv6_as_ip_address_types() {
    socks_case(
        "http://203.0.113.7:8080/",
        vec![5, 1, 0, 1, 203, 0, 113, 7, 0x1f, 0x90],
        vec![5, 0, 0, 3, 5, b'b', b'o', b'u', b'n', b'd', 0, 0],
    )
    .await;
    let mut request = vec![5, 1, 0, 4];
    request.extend_from_slice(&"2001:db8::9".parse::<Ipv6Addr>().unwrap().octets());
    request.extend_from_slice(&8443_u16.to_be_bytes());
    let mut reply = vec![5, 0, 0, 4];
    reply.extend_from_slice(&[0; 18]);
    socks_case("http://[2001:db8::9]:8443/", request, reply).await;
}

#[tokio::test]
async fn http_proxy_plain_requests_are_forwarded_without_connect() {
    let proxy = listener().await;
    let platform = Platform::new(config(&proxy, false)).unwrap();
    let endpoint = Endpoint::parse("http://origin.invalid/mount/").unwrap();
    assert!(platform.absolute_form(&endpoint));
    assert!(!platform.absolute_form(&Endpoint::parse("https://origin.invalid/").unwrap()));
    assert!(!Platform::default().absolute_form(&endpoint));
    assert!(!Platform::new(config(&proxy, true))
        .unwrap()
        .absolute_form(&endpoint));
    let request = b"GET http://origin.invalid/mount/ HTTP/1.1\r\nHost: origin.invalid\r\n\r\n";
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        assert_eq!(read_head(&mut stream).await, request);
        stream.write_all(b"ok").await.unwrap();
    });
    let mut stream = timeout(WAIT, platform.dial(&endpoint))
        .await
        .unwrap()
        .unwrap();
    stream.write_all(request).await.unwrap();
    let mut payload = [0; 2];
    timeout(WAIT, stream.read_exact(&mut payload))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&payload, b"ok");
    server.await.unwrap();
}

#[tokio::test]
async fn websocket_dial_uses_connect_and_preserves_buffered_tunnel_bytes() {
    for (endpoint, authority) in [
        ("http://origin.invalid:8080/mount/", "origin.invalid:8080"),
        ("http://[2001:db8::1]:8443/", "[2001:db8::1]:8443"),
    ] {
        let proxy = listener().await;
        let platform = Platform::new(config(&proxy, false)).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            assert_eq!(
                read_head(&mut stream).await,
                format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes()
            );
            stream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nready")
                .await
                .unwrap();
            let mut request = [0; 4];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, b"ping");
        });
        let endpoint = Endpoint::parse(endpoint).unwrap();
        let mut stream = timeout(WAIT, platform.dial_socket(&endpoint))
            .await
            .unwrap()
            .unwrap();
        let mut payload = [0; 5];
        timeout(WAIT, stream.read_exact(&mut payload))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&payload, b"ready");
        stream.write_all(b"ping").await.unwrap();
        server.await.unwrap();
    }
}

async fn connect_response(response: Vec<u8>) -> Result<Stream, NetError> {
    let endpoint = Endpoint::parse("http://origin.invalid:8080/").unwrap();
    let target = Target::new(&endpoint).unwrap();
    let (client, mut peer) = duplex(CONNECT_LIMIT * 2);
    let server = tokio::spawn(async move {
        assert_eq!(
            read_head(&mut peer).await,
            b"CONNECT origin.invalid:8080 HTTP/1.1\r\nHost: origin.invalid:8080\r\n\r\n"
        );
        peer.write_all(&response).await.unwrap();
    });
    let result = timeout(WAIT, http_connect(Box::new(client), &target, None))
        .await
        .unwrap();
    server.await.unwrap();
    result
}

#[tokio::test]
async fn connect_status_authentication_and_malformed_responses_are_closed_errors() {
    for response in [
        b"HTTP/1.1 200 OK\r\n\r\n".as_slice(),
        b"HTTP/1.0 200 Connection established\r\n\r\n",
        b"HTTP/1.1 204 Established\r\n\r\n",
    ] {
        assert!(connect_response(response.to_vec()).await.is_ok());
    }
    for (response, error) in [
        (
            b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic\r\n\r\n"
                .as_slice(),
            NetError::ProxyAuth,
        ),
        (b"HTTP/1.1 403 Forbidden\r\n\r\n", NetError::Protocol),
        (b"HTTP/1.1 502 Bad Gateway\r\n\r\n", NetError::Protocol),
        (
            b"HTTP/1.1 302 Found\r\nLocation: http://origin.invalid/\r\n\r\n",
            NetError::Protocol,
        ),
        (b"HTTP/1.1 200 OK\n\n", NetError::Protocol),
        (b"HTTP/1.1 200 OK\rX: y\r\n\r\n", NetError::Protocol),
        (b"\r\nHTTP/1.1 200 OK\r\n\r\n", NetError::Protocol),
        (b"HTTP/2.0 200 OK\r\n\r\n", NetError::Protocol),
        (b"HTTP/1.1 2x0 OK\r\n\r\n", NetError::Protocol),
        (b"HTTP/1.1  200 OK\r\n\r\n", NetError::Protocol),
        (
            b"HTTP/1.1 200 OK\r\nBad Header: value\r\n\r\n",
            NetError::Protocol,
        ),
        (b"HTTP/1.1 200 OK\r\n", NetError::Offline),
        (b"", NetError::Offline),
    ] {
        assert_eq!(connect_response(response.to_vec()).await.err(), Some(error));
    }
}

#[tokio::test]
async fn connect_limits_header_bytes_and_header_count() {
    let mut oversized = b"HTTP/1.1 200 OK\r\nX-Large: ".to_vec();
    oversized.extend_from_slice(&vec![b'a'; CONNECT_LIMIT]);
    oversized.extend_from_slice(b"\r\n\r\n");
    assert_eq!(
        connect_response(oversized).await.err(),
        Some(NetError::Limit)
    );
    let mut many = b"HTTP/1.1 200 OK\r\n".to_vec();
    for _ in 0..=CONNECT_HEADERS {
        many.extend_from_slice(b"X-Header: value\r\n");
    }
    many.extend_from_slice(b"\r\n");
    assert_eq!(connect_response(many).await.err(), Some(NetError::Limit));
}

async fn socks_response(selection: Vec<u8>, response: Option<Vec<u8>>) -> NetError {
    let endpoint = Endpoint::parse("http://origin.invalid:8080/").unwrap();
    let target = Target::new(&endpoint).unwrap();
    let (client, mut peer) = duplex(1024);
    let server = tokio::spawn(async move {
        let mut greeting = [0; 3];
        peer.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [5, 1, 0]);
        peer.write_all(&selection).await.unwrap();
        if let Some(response) = response {
            let mut request = [0; 21];
            peer.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..5], &[5, 1, 0, 3, 14]);
            assert_eq!(&request[5..19], b"origin.invalid");
            assert_eq!(&request[19..], &8080_u16.to_be_bytes());
            peer.write_all(&response).await.unwrap();
        }
    });
    let error = timeout(WAIT, socks5_connect(Box::new(client), &target, None))
        .await
        .unwrap()
        .err()
        .expect("invalid proxy reply was accepted");
    server.await.unwrap();
    error
}

#[tokio::test]
async fn unauthenticated_socks5_rejects_authentication_and_invalid_handshakes() {
    for (selection, error) in [
        (vec![5, 2], NetError::ProxyAuth),
        (vec![5, 255], NetError::ProxyAuth),
        (vec![4, 0], NetError::Protocol),
        (vec![5, 1], NetError::Protocol),
        (vec![5], NetError::Offline),
        (vec![], NetError::Offline),
    ] {
        assert_eq!(socks_response(selection, None).await, error);
    }
    for (response, error) in [
        (vec![4, 0, 0, 1], NetError::Protocol),
        (vec![5, 0, 1, 1], NetError::Protocol),
        (vec![5, 0, 0, 7], NetError::Protocol),
        (vec![5, 0, 0, 3, 0], NetError::Protocol),
        (vec![5, 9, 0, 1], NetError::Protocol),
        (vec![5, 5, 0, 1], NetError::Offline),
        (vec![5, 0, 0, 1, 127], NetError::Offline),
        (vec![5, 0], NetError::Offline),
    ] {
        assert_eq!(socks_response(vec![5, 0], Some(response)).await, error);
    }
}

#[tokio::test]
async fn authenticated_socks5_stops_after_downgrade_or_rejected_credentials() {
    let origin = listener().await;
    let endpoint = Endpoint::parse(&format!("http://{}/", origin.local_addr().unwrap())).unwrap();
    for (selection, auth_reply, expected) in [
        ([5, 0], None, NetError::ProxyAuth),
        ([5, 255], None, NetError::ProxyAuth),
        ([5, 2], Some([1, 1]), NetError::ProxyAuth),
        ([5, 2], Some([2, 0]), NetError::Protocol),
    ] {
        let proxy = listener().await;
        let creds = ProxyCredentials::new("user".into(), "pass".into()).unwrap();
        let platform = Platform::with_credentials(config(&proxy, true), Some(creds)).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut greeting = [0; 3];
            stream.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 2]);
            stream.write_all(&selection).await.unwrap();
            if let Some(reply) = auth_reply {
                let mut auth = [0; 11];
                stream.read_exact(&mut auth).await.unwrap();
                assert_eq!(&auth, b"\x01\x04user\x04pass");
                stream.write_all(&reply).await.unwrap();
            }
            let mut unexpected = [0; 1];
            assert_eq!(
                timeout(WAIT, stream.read(&mut unexpected))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
        });
        assert_eq!(
            timeout(WAIT, platform.dial_socket(&endpoint))
                .await
                .unwrap()
                .err(),
            Some(expected)
        );
        server.await.unwrap();
    }
    assert!(timeout(Duration::from_millis(50), origin.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn unavailable_proxy_credentials_block_http_and_socket_dials() {
    let origin = listener().await;
    let endpoint = Endpoint::parse(&format!("http://{}/", origin.local_addr().unwrap())).unwrap();
    let network = crate::Network::with_unavailable_proxy_credentials();
    let server = network.select(endpoint, None).unwrap();
    assert_eq!(server.probe().await.err(), Some(NetError::ProxyAuth));
    let token = crate::SessionToken::new("nfs_fixture".into()).unwrap();
    server
        .publish("user".into(), std::sync::Arc::new(token))
        .unwrap();
    assert_eq!(
        server
            .open_socket(crate::LegacyWsPolicy::AllowQueryToken)
            .await
            .err(),
        Some(NetError::ProxyAuth)
    );
    assert!(timeout(Duration::from_millis(50), origin.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn unavailable_proxy_never_falls_back_to_a_reachable_origin() {
    let origin = listener().await;
    let endpoint = Endpoint::parse(&format!("http://{}/", origin.local_addr().unwrap())).unwrap();
    let proxy = listener().await;
    let configs = [config(&proxy, false), config(&proxy, true)];
    drop(proxy);
    for config in configs {
        let platform = Platform::new(config).unwrap();
        assert_eq!(
            timeout(WAIT, platform.dial(&endpoint)).await.unwrap().err(),
            Some(NetError::Offline)
        );
        assert_eq!(
            timeout(WAIT, platform.dial_socket(&endpoint))
                .await
                .unwrap()
                .err(),
            Some(NetError::Offline)
        );
    }
    assert!(timeout(Duration::from_millis(50), origin.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn proxy_auth_failure_never_falls_back_to_a_reachable_origin() {
    let origin = listener().await;
    let endpoint = Endpoint::parse(&format!("http://{}/", origin.local_addr().unwrap())).unwrap();
    for socks in [false, true] {
        let proxy = listener().await;
        let platform = Platform::new(config(&proxy, socks)).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            if socks {
                let mut greeting = [0; 3];
                stream.read_exact(&mut greeting).await.unwrap();
                assert_eq!(greeting, [5, 1, 0]);
                stream.write_all(&[5, 2]).await.unwrap();
            } else {
                read_head(&mut stream).await;
                stream
                    .write_all(b"HTTP/1.1 407 Authentication Required\r\n\r\n")
                    .await
                    .unwrap();
            }
        });
        assert_eq!(
            timeout(WAIT, platform.dial_socket(&endpoint))
                .await
                .unwrap()
                .err(),
            Some(NetError::ProxyAuth)
        );
        server.await.unwrap();
    }
    assert!(timeout(Duration::from_millis(50), origin.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn direct_default_still_connects_to_origin() {
    let origin = listener().await;
    let endpoint = Endpoint::parse(&format!("http://{}/", origin.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = origin.accept().await.unwrap();
        stream.write_all(b"direct").await.unwrap();
    });
    let platform = Platform::default();
    let mut stream = timeout(WAIT, platform.dial(&endpoint))
        .await
        .unwrap()
        .unwrap();
    let mut payload = [0; 6];
    timeout(WAIT, stream.read_exact(&mut payload))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&payload, b"direct");
    server.await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn tls_through_both_proxies_still_rejects_untrusted_certificates_for_http_and_ws() {
    use std::sync::Arc;
    use tokio_rustls::{
        rustls::{self, pki_types::PrivatePkcs8KeyDer, ServerConfig},
        TlsAcceptor,
    };
    let name = "connector-fixture.invalid";
    let pair = rcgen::generate_simple_self_signed(vec![name.into()]).unwrap();
    let server =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![pair.cert.der().clone()],
                PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der()).into(),
            )
            .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server));
    for (socks, socket) in [(false, false), (false, true), (true, false), (true, true)] {
        let proxy = listener().await;
        let platform = Platform::new(config(&proxy, socks)).unwrap();
        let acceptor = acceptor.clone();
        let server = tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            if socks {
                let mut greeting = [0; 3];
                stream.read_exact(&mut greeting).await.unwrap();
                assert_eq!(greeting, [5, 1, 0]);
                stream.write_all(&[5, 0]).await.unwrap();
                let mut request = vec![0; 7 + name.len()];
                stream.read_exact(&mut request).await.unwrap();
                assert_eq!(&request[..5], &[5, 1, 0, 3, name.len() as u8]);
                assert_eq!(&request[5..5 + name.len()], name.as_bytes());
                assert_eq!(&request[5 + name.len()..], &443_u16.to_be_bytes());
                stream
                    .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                    .await
                    .unwrap();
            } else {
                assert_eq!(
                    read_head(&mut stream).await,
                    format!("CONNECT {name}:443 HTTP/1.1\r\nHost: {name}:443\r\n\r\n").as_bytes()
                );
                stream
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .unwrap();
            }
            assert!(acceptor.accept(stream).await.is_err());
        });
        let endpoint = Endpoint::parse(&format!("https://{name}/")).unwrap();
        let result = if socket {
            timeout(WAIT, platform.dial_socket(&endpoint))
                .await
                .unwrap()
        } else {
            timeout(WAIT, platform.dial(&endpoint)).await.unwrap()
        };
        assert_eq!(result.err(), Some(NetError::Tls));
        timeout(WAIT, server).await.unwrap().unwrap();
    }
}
