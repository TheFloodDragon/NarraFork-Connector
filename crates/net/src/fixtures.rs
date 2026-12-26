//! Opt-in debug-only, in-memory HTTP replay for native integration tests. No listener, DNS, TLS
//! overrides, raw HTTP sender or fallback to the real network (including WebSockets).
use crate::{http::Dialer, lifecycle::lock, tls::Stream, Endpoint, NetError, Network};
use hyper::header::{HeaderName, HeaderValue};
use std::{
    collections::VecDeque,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use zeroize::Zeroizing;

pub struct SyntheticReply {
    method: String,
    path: String,
    status: u16,
    body: String,
    headers: Vec<(HeaderName, HeaderValue)>,
    started: Option<Arc<tokio::sync::Notify>>,
    release: Option<Arc<tokio::sync::Notify>>,
}
impl SyntheticReply {
    pub fn json(
        method: &str,
        path_and_query: &str,
        status: u16,
        json: &str,
    ) -> Result<Self, NetError> {
        if !matches!(method, "GET" | "POST")
            || !path_and_query.starts_with('/')
            || path_and_query.starts_with("//")
            || path_and_query.len() > 4096
            || path_and_query
                .bytes()
                .any(|b| b.is_ascii_control() || b == b' ')
            || !(200..=599).contains(&status)
            || json.len() > 8 * 1024 * 1024
        {
            return Err(NetError::InvalidInput);
        }
        Ok(Self {
            method: method.into(),
            path: path_and_query.into(),
            status,
            body: json.into(),
            headers: Vec::new(),
            started: None,
            release: None,
        })
    }
    /// One-shot test notification, after the complete request has arrived and matched.
    pub fn notify_started(mut self, started: Arc<tokio::sync::Notify>) -> Self {
        self.started = Some(started);
        self
    }
    /// Suspend this synthetic response until notified, or until the real client drops its wire.
    pub fn wait_for(mut self, release: Arc<tokio::sync::Notify>) -> Self {
        self.release = Some(release);
        self
    }
    pub fn header(mut self, name: &str, value: &str) -> Result<Self, NetError> {
        if self.headers.len() >= 24 || value.len() > 4096 {
            return Err(NetError::Limit);
        }
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| NetError::InvalidInput)?;
        let value = HeaderValue::from_str(value).map_err(|_| NetError::InvalidInput)?;
        self.headers.push((name, value));
        Ok(self)
    }
}
struct Playback(Mutex<VecDeque<SyntheticReply>>);
impl Dialer for Playback {
    fn dial<'a>(
        &'a self,
        ep: &'a Endpoint,
    ) -> Pin<Box<dyn Future<Output = Result<Stream, NetError>> + Send + 'a>> {
        Box::pin(async move {
            // Both schemes replay strictly in memory at this one synthetic host.
            // There is still no socket/DNS fallback or caller-controlled origin.
            if ![
                "https://connector-fixture.invalid/",
                "http://connector-fixture.invalid/",
            ]
            .iter()
            .any(|mount| ep.canonical().starts_with(mount))
            {
                return Err(NetError::PolicyDenied);
            }
            let f = lock(&self.0).pop_front().ok_or(NetError::Protocol)?;
            let (client, server) = tokio::io::duplex(16 * 1024);
            tokio::spawn(async move {
                let mut io = BufReader::new(server);
                let mut line = Zeroizing::new(String::new());
                if io.read_line(&mut line).await.is_err()
                    || *line != format!("{} {} HTTP/1.1\r\n", f.method, f.path)
                {
                    return;
                }
                let mut size = 0usize;
                let mut header_bytes = 0;
                let mut authorized = false;
                let route = f.path.split('?').next().unwrap_or("");
                let needs_token = !matches!(
                    route.rsplit_once("/api/").map(|(_, v)| v),
                    Some("health" | "auth/status" | "auth/login" | "auth/mfa/verify")
                );
                loop {
                    line.clear();
                    match io.read_line(&mut line).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => header_bytes += n,
                    };
                    if header_bytes > 16 * 1024 {
                        return;
                    }
                    if line.as_str() == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("authorization") {
                            if authorized || !v.trim().starts_with("Bearer ") {
                                return;
                            }
                            authorized = true;
                        }
                        if k.eq_ignore_ascii_case("cookie")
                            || k.eq_ignore_ascii_case("proxy-authorization")
                        {
                            return;
                        }
                        if k.eq_ignore_ascii_case("content-length") {
                            match v.trim().parse::<usize>() {
                                Ok(n) if n <= 16 * 1024 => size = n,
                                _ => return,
                            }
                        }
                    }
                }
                if authorized != needs_token {
                    return;
                }
                let mut request = Zeroizing::new(vec![0; size]);
                if io.read_exact(&mut request).await.is_err() {
                    return;
                }
                if f.method == "POST"
                    && route.contains("/api/narrators/permissions/")
                    && request.as_slice() != b"{}"
                {
                    return;
                }
                drop(request);
                if let Some(n) = f.started {
                    n.notify_one();
                }
                if let Some(n) = f.release {
                    let mut eof = [0u8; 1];
                    tokio::select! { _=n.notified()=>{}, _=io.read(&mut eof)=>return }
                }
                let mut h = format!("HTTP/1.1 {} fixture\r\n", f.status);
                if !f.headers.iter().any(|(k, _)| k == "content-type") {
                    h.push_str("Content-Type: application/json\r\n");
                }
                if !f
                    .headers
                    .iter()
                    .any(|(k, _)| k == "transfer-encoding" || k == "content-length")
                {
                    h.push_str(&format!("Content-Length: {}\r\n", f.body.len()));
                }
                for (k, v) in f.headers {
                    h.push_str(k.as_str());
                    h.push_str(": ");
                    h.push_str(v.to_str().unwrap_or(""));
                    h.push_str("\r\n");
                }
                h.push_str("\r\n");
                let stream = io.into_inner();
                let mut stream = stream;
                if stream.write_all(h.as_bytes()).await.is_ok() {
                    let _ = stream.write_all(f.body.as_bytes()).await;
                }
            });
            Ok(Box::new(client) as Stream)
        })
    }
}
impl Network {
    pub fn scripted_fixture(script: Vec<SyntheticReply>) -> Result<Self, NetError> {
        if script.len() > 256
            || script.iter().map(|r| r.body.len()).sum::<usize>() > 32 * 1024 * 1024
        {
            return Err(NetError::Limit);
        }
        Ok(Self::synthetic(Arc::new(Playback(Mutex::new(
            script.into(),
        )))))
    }
}
