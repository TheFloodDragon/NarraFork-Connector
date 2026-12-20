//! One verified ticket, one fresh wire and one request. No cookies, redirects, retries or Range.
pub use crate::NetError as TicketError;
use crate::{http::Dialer, proxy::Platform, Endpoint, ProxyConfig, ProxyCredentials};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::{client::conn::http1, header, HeaderMap, Request};
use hyper_util::rt::TokioIo;
use std::{
    io::Write,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
use tokio::sync::{oneshot, watch};
use url::{Position, Url};
use zeroize::Zeroizing;
use TicketError as NetError;

const LIMIT: u64 = 1 << 30;
pub struct Ticket {
    endpoint: Endpoint,
    path: Zeroizing<String>,
    // None is the original ticket-only wire contract. Static GETs have a separately checked
    // relative path and expected media type; never infer one mode from a failed response.
    static_mime: Option<&'static str>,
}

impl Ticket {
    pub fn parse(mount: &str, raw: &str) -> Option<Self> {
        let endpoint = Endpoint::parse(mount).ok()?;
        let relative = raw.strip_prefix(endpoint.canonical())?;
        let (route, token) = relative.split_once("?ticket=")?;
        let route = match route {
            "api/fs/download" => "api/fs/download",
            "api/storage/export/download" => "api/storage/export/download",
            _ => return None,
        };
        if !(16..=512).contains(&token.len())
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return None;
        }
        Some(Self {
            endpoint,
            path: Zeroizing::new(format!("{route}?ticket={token}")),
            static_mime: None,
        })
    }

    /// Host-confirmed public files use the same single-request transport on older Android too.
    /// This is not a fallback for failed tickets: no escaping, query, fragment or arbitrary URL.
    #[cfg(any(target_os = "android", test))]
    pub fn public_file(mount: &str, raw: &str) -> Option<Self> {
        let endpoint = Endpoint::parse(mount).ok()?;
        let path = raw.strip_prefix(endpoint.canonical())?;
        if raw.len() > 2048
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._~/-".contains(&b))
            || path.split('/').any(|s| matches!(s, "" | "." | ".."))
        {
            return None;
        }
        let leaf = path.rsplit('/').next()?;
        if leaf.len() > 96 || !leaf.as_bytes().first()?.is_ascii_alphanumeric() {
            return None;
        }
        let mime = match leaf.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "txt" => "text/plain",
            "md" => "text/markdown",
            "pdf" => "application/pdf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "zip" => "application/zip",
            "json" => "application/json",
            "csv" => "text/csv",
            "bin" => "application/octet-stream",
            _ => return None,
        };
        Some(Self {
            endpoint,
            path: Zeroizing::new(path.to_owned()),
            static_mime: Some(mime),
        })
    }

    pub fn start(self, proxy: ProxyConfig) -> Result<TicketReader, NetError> {
        self.start_with_credentials(proxy, None)
    }

    pub fn start_with_credentials(
        self,
        proxy: ProxyConfig,
        credentials: Option<ProxyCredentials>,
    ) -> Result<TicketReader, NetError> {
        let (events, receiver) = mpsc::channel();
        let (cancel, mut stopped) = watch::channel(false);
        let received = Arc::new(AtomicU64::new(0));
        let counter = received.clone();
        std::thread::Builder::new().name("nf-file-transfer".into()).spawn(move || {
            let run = || -> Result<(), NetError> {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| NetError::Offline)?;
                rt.block_on(async {
                    tokio::select! { biased;
                        _ = stopped.changed() => Err(NetError::Cancelled),
                        r = tokio::time::timeout(Duration::from_secs(30*60), self.transfer(proxy, credentials, &events, &counter)) => r.map_err(|_| NetError::Timeout)?,
                    }
                })
            };
            let result = run();
            let _ = events.send(TicketEvent::End(result));
        }).map_err(|_| NetError::Busy)?;
        Ok(TicketReader {
            receiver,
            cancel,
            received,
        })
    }

    async fn transfer(
        self,
        proxy: ProxyConfig,
        credentials: Option<ProxyCredentials>,
        events: &mpsc::Sender<TicketEvent>,
        counter: &AtomicU64,
    ) -> Result<(), NetError> {
        let dialer = Platform::with_credentials(proxy, credentials)?;
        let ep = &self.endpoint;
        let base = Url::parse(ep.canonical()).map_err(|_| NetError::InvalidInput)?;
        let absolute = dialer.absolute_form(ep);
        let prefix = if absolute {
            base.as_str()
        } else {
            &base[Position::BeforePath..]
        };
        let target = Zeroizing::new(format!("{prefix}{}", self.path.as_str()));
        let mut request = Request::get(target.as_str())
            .header(
                header::HOST,
                &base[Position::BeforeHost..Position::AfterPort],
            )
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::CONNECTION, "close");
        // CONNECT authentication is handled by the dialer; never forward its header through the tunnel.
        if absolute {
            if let Some(value) = dialer.proxy_authorization() {
                request = request.header(header::PROXY_AUTHORIZATION, value.clone());
            }
        }
        let request = request
            .body(Empty::<Bytes>::new())
            .map_err(|_| NetError::InvalidInput)?;
        let wire = dialer.dial(ep).await?;
        let (mut tx, connection) = http1::Builder::new()
            .max_headers(64)
            .max_buf_size(32 * 1024)
            .max_header_size(32 * 1024)
            .handshake(TokioIo::new(wire))
            .await
            .map_err(|_| NetError::Protocol)?;
        let _driver = tokio::spawn(connection);
        let (parts, mut body) = tx
            .send_request(request)
            .await
            .map_err(|_| NetError::Offline)?
            .into_parts();
        let meta = metadata(parts.status.as_u16(), &parts.headers, self.static_mime)?;
        let total = meta.total;
        let (start, gate) = oneshot::channel();
        events
            .send(TicketEvent::Headers(meta, TicketReady(Some(start))))
            .map_err(|_| NetError::Cancelled)?;
        let mut writer: Box<dyn Write + Send> = gate.await.map_err(|_| NetError::Cancelled)?;
        let mut count = 0u64;
        while let Some(frame) = body.frame().await {
            let b = frame
                .map_err(|_| NetError::Protocol)?
                .into_data()
                .map_err(|_| NetError::Protocol)?;
            count = count
                .checked_add(b.len() as u64)
                .filter(|n| *n <= LIMIT && total.is_none_or(|t| *n <= t))
                .ok_or(NetError::Limit)?;
            if !b.is_empty() {
                writer
                    .write_all(&b)
                    .map_err(|_| NetError::ServiceUnavailable)?;
                counter.store(count, Ordering::Release);
            }
        }
        if total.is_some_and(|t| t != count) {
            Err(NetError::Protocol)
        } else {
            writer.flush().map_err(|_| NetError::ServiceUnavailable)
        }
    }
}

pub struct TicketMetadata {
    pub filename: Option<String>,
    pub total: Option<u64>,
}
pub struct TicketReady(Option<oneshot::Sender<Box<dyn Write + Send>>>);
impl TicketReady {
    pub fn accept(mut self, writer: impl Write + Send + 'static) -> Result<(), NetError> {
        self.0
            .take()
            .ok_or(NetError::Cancelled)?
            .send(Box::new(writer))
            .map_err(|_| NetError::Cancelled)
    }
}
pub enum TicketEvent {
    Headers(TicketMetadata, TicketReady),
    End(Result<(), NetError>),
}
pub struct TicketReader {
    receiver: mpsc::Receiver<TicketEvent>,
    cancel: watch::Sender<bool>,
    received: Arc<AtomicU64>,
}
impl TicketReader {
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Acquire)
    }
    pub fn poll(&self) -> Result<Option<TicketEvent>, NetError> {
        match self.receiver.try_recv() {
            Ok(e) => Ok(Some(e)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(_) => Err(NetError::Offline),
        }
    }
    /// Off-UI host adapters can wait in bounded slices to recheck their revocation token.
    #[cfg(target_os = "android")]
    pub fn wait(&self, timeout: Duration) -> Result<Option<TicketEvent>, NetError> {
        match self.receiver.recv_timeout(timeout) {
            Ok(event) => Ok(Some(event)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(NetError::Offline),
        }
    }
    pub fn cancel(&self) {
        let _ = self.cancel.send(true);
    }
}
impl Drop for TicketReader {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn one<'a>(h: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, NetError> {
    let mut all = h.get_all(name).iter();
    let result = all
        .next()
        .map(|v| v.to_str().map_err(|_| NetError::Protocol))
        .transpose()?;
    if all.next().is_some() {
        Err(NetError::Protocol)
    } else {
        Ok(result)
    }
}

fn metadata(
    status: u16,
    h: &HeaderMap,
    static_mime: Option<&str>,
) -> Result<TicketMetadata, NetError> {
    if (300..400).contains(&status) {
        return Err(NetError::Redirect);
    }
    if status != 200 {
        return Err(NetError::HttpStatus(status));
    }
    if h.contains_key(header::CONTENT_RANGE)
        || h.contains_key("x-narrafork-starting")
        || one(h, "content-encoding")?.is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
    {
        return Err(NetError::Protocol);
    }
    let mime = one(h, "content-type")?
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    let filename = if let Some(expected) = static_mime {
        let markdown = expected == "text/markdown"
            && ["text/plain", "application/octet-stream"]
                .iter()
                .any(|v| v.eq_ignore_ascii_case(mime));
        if !mime.eq_ignore_ascii_case(expected) && !markdown {
            return Err(NetError::WrongContentType);
        }
        None // Only the approved static path may supply a name, never the response header.
    } else {
        if ![
            "application/octet-stream",
            "application/zip",
            "application/x-zip-compressed",
        ]
        .iter()
        .any(|v| v.eq_ignore_ascii_case(mime))
        {
            return Err(NetError::WrongContentType);
        }
        attachment_name(one(h, "content-disposition")?.ok_or(NetError::WrongContentType)?)?
    };
    let total = response_length(h)?;
    Ok(TicketMetadata { filename, total })
}

fn attachment_name(disposition: &str) -> Result<Option<String>, NetError> {
    let mut parts = disposition.split(';');
    if disposition.len() > 2048
        || !parts
            .next()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("attachment"))
    {
        return Err(NetError::WrongContentType);
    }
    let mut ascii = None;
    let mut utf8 = None;
    for part in parts {
        let (k, v) = part.trim().split_once('=').ok_or(NetError::Protocol)?;
        if k.trim().eq_ignore_ascii_case("filename*") {
            if utf8.is_some() {
                return Err(NetError::Protocol);
            }
            utf8 = Some(decode_name(v.trim()).ok_or(NetError::Protocol)?);
        } else if k.trim().eq_ignore_ascii_case("filename") {
            if ascii.is_some() {
                return Err(NetError::Protocol);
            }
            let v = v.trim();
            ascii = Some(
                v.strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(v)
                    .to_owned(),
            );
        }
    }
    Ok(utf8.or(ascii))
}

fn response_length(h: &HeaderMap) -> Result<Option<u64>, NetError> {
    let total = one(h, "content-length")?
        .map(|s| s.parse::<u64>().map_err(|_| NetError::Protocol))
        .transpose()?;
    // Without a length or a chunk terminator a reset/early orderly close can look like
    // end-of-file. Our HTTP/1.1 transport accepts unknown length only with explicit framing.
    let transfer = one(h, "transfer-encoding")?;
    if !matches!((total, transfer), (Some(_), None))
        && !(total.is_none() && transfer.is_some_and(|v| v.eq_ignore_ascii_case("chunked")))
    {
        return Err(NetError::Protocol);
    }
    if total.is_some_and(|t| t > LIMIT) {
        return Err(NetError::Limit);
    }
    Ok(total)
}

fn decode_name(raw: &str) -> Option<String> {
    let mut chars = raw
        .strip_prefix("UTF-8''")
        .or_else(|| raw.strip_prefix("utf-8''"))?
        .bytes();
    let mut bytes = Vec::new();
    while let Some(b) = chars.next() {
        bytes.push(if b == b'%' {
            ((chars.next()? as char).to_digit(16)? * 16 + (chars.next()? as char).to_digit(16)?)
                as u8
        } else {
            b
        });
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::Mutex,
        thread,
    };
    const TOKEN: &str = "synthetic_12345678";
    const HEAD: &str = "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=report.bin; filename*=UTF-8''%E6%96%87.bin\r\n";

    #[derive(Clone, Default)]
    struct Output(Arc<Mutex<Vec<u8>>>);
    impl Write for Output {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn run(response: String, cancel: bool) -> (Option<Option<u64>>, Vec<u8>, Result<(), NetError>) {
        run_route(response, cancel, false)
    }

    fn run_route(
        response: String,
        cancel: bool,
        via_proxy: bool,
    ) -> (Option<Option<u64>>, Vec<u8>, Result<(), NetError>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mount = if via_proxy {
            "http://127.0.0.1:1/nf/".to_owned()
        } else {
            format!("http://{addr}/nf/")
        };
        let target = if via_proxy {
            mount.clone()
        } else {
            "/nf/".to_owned()
        };
        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut rd = BufReader::new(&stream);
            let mut line = String::new();
            rd.read_line(&mut line).unwrap();
            assert_eq!(
                line,
                format!("GET {target}api/fs/download?ticket={TOKEN} HTTP/1.1\r\n")
            );
            let mut authenticated = false;
            loop {
                line.clear();
                assert!(rd.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                let h = line.to_ascii_lowercase();
                assert!(!["cookie:", "authorization:", "referer:", "range:"]
                    .iter()
                    .any(|v| h.starts_with(v)));
                if h.starts_with("proxy-authorization:") {
                    assert!(via_proxy && !authenticated);
                    assert_eq!(
                        line.trim_end().split_once(": ").unwrap().1,
                        "Basic Zml4dHVyZTpmaXh0dXJl"
                    );
                    authenticated = true;
                }
            }
            assert_eq!(authenticated, via_proxy);
            drop(rd);
            stream.write_all(response.as_bytes()).unwrap();
            drop(stream);
            listener
        });
        let ticket =
            Ticket::parse(&mount, &format!("{mount}api/fs/download?ticket={TOKEN}")).unwrap();
        let reader = if via_proxy {
            let route = ProxyConfig::Http {
                host: addr.ip().to_string(),
                port: addr.port(),
            };
            let credentials = ProxyCredentials::new("fixture".into(), "fixture".into()).unwrap();
            ticket.start_with_credentials(route, Some(credentials))
        } else {
            ticket.start(ProxyConfig::default())
        }
        .unwrap();
        let mut seen = None;
        let sink = Output::default();
        let result = loop {
            match reader
                .receiver
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
            {
                TicketEvent::Headers(meta, ready) => {
                    assert!(seen.is_none());
                    seen = Some(meta.total);
                    if cancel {
                        reader.cancel();
                        drop(ready);
                    } else {
                        ready.accept(sink.clone()).unwrap();
                    }
                }
                TicketEvent::End(r) => break r,
            }
        };
        let listener = peer.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "ticket request was repeated"
        );
        let bytes = sink.0.lock().unwrap().clone();
        (seen, bytes, result)
    }

    #[test]
    fn one_ticket_request_uses_the_active_http_proxy_credentials() {
        let (total, bytes, result) = run_route(
            format!("HTTP/1.1 200 OK\r\n{HEAD}Content-Length: 3\r\n\r\nabc"),
            false,
            true,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(total, Some(Some(3)));
        assert_eq!(bytes, b"abc");
    }
    #[test]
    fn one_request_streams_chunked_known_and_empty_bodies() {
        for (framing, body, expected) in [
            ("Transfer-Encoding: chunked", "3\r\nabc\r\n0\r\n\r\n", None),
            ("Content-Length: 3", "abc", Some(3)),
            ("Content-Length: 0", "", Some(0)),
        ] {
            let (total, bytes, result) = run(
                format!("HTTP/1.1 200 OK\r\n{HEAD}{framing}\r\n\r\n{body}"),
                false,
            );
            assert_eq!(result, Ok(()));
            assert_eq!(total, Some(expected));
            assert_eq!(
                bytes,
                if body.is_empty() {
                    &b""[..]
                } else {
                    &b"abc"[..]
                }
            );
        }
    }

    #[test]
    fn interruption_cancellation_and_redirect_never_retry() {
        let r = run(format!("HTTP/1.1 200 OK\r\n{HEAD}\r\nearly close"), false);
        assert!(r.0.is_none() && r.1.is_empty() && r.2.is_err());
        let r = run(
            format!("HTTP/1.1 200 OK\r\n{HEAD}Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n"),
            false,
        );
        assert!(r.2.is_err());
        let r = run(
            format!("HTTP/1.1 200 OK\r\n{HEAD}Content-Length: 4\r\n\r\nabc"),
            false,
        );
        assert!(r.2.is_err());
        let r = run(
            format!("HTTP/1.1 200 OK\r\n{HEAD}Content-Length: 3\r\n\r\nabc"),
            true,
        );
        assert_eq!(r.2, Err(NetError::Cancelled));
        assert!(r.1.is_empty());
        let r = run(
            "HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n".into(),
            false,
        );
        assert_eq!(r.2, Err(NetError::Redirect));
        assert!(r.0.is_none());
    }

    #[test]
    fn errors_inline_content_and_partial_files_never_offer_a_sink() {
        for (status,headers) in [("403 Forbidden",HEAD),("206 Partial Content",HEAD),("200 OK","Content-Type: text/html\r\nContent-Disposition: attachment\r\n"),("200 OK","Content-Type: application/zip\r\nContent-Disposition: inline\r\n"),("200 OK","Content-Type: application/zip\r\nContent-Disposition: attachment\r\nContent-Range: bytes 1-3/9\r\n")] {
            let (meta,bytes,r)=run(format!("HTTP/1.1 {status}\r\n{headers}Content-Length: 3\r\n\r\nbad"),false);
            assert!(meta.is_none() && bytes.is_empty() && r.is_err());
        }
    }

    #[test]
    fn public_files_are_a_separate_closed_contract() {
        let mount = "https://nf.invalid/base/";
        let file = Ticket::public_file(mount, &format!("{mount}public/test.MD")).unwrap();
        assert_eq!(file.path.as_str(), "public/test.MD");
        assert_eq!(file.static_mime, Some("text/markdown"));
        for route in [
            "../test.md",
            "a//test.md",
            "x%2ftest.md",
            "test.md?ticket=123",
            "test.md#f",
            "index.html",
            "api/auth/me",
            ".hidden.pdf",
        ] {
            assert!(Ticket::public_file(mount, &format!("{mount}{route}")).is_none());
        }
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
        headers.insert(header::CONTENT_LENGTH, "3".parse().unwrap());
        assert_eq!(
            metadata(200, &headers, file.static_mime).unwrap().total,
            Some(3)
        );
        assert!(metadata(200, &headers, None).is_err());
        assert!(metadata(302, &headers, file.static_mime).is_err());
        headers.insert(header::CONTENT_TYPE, "text/html".parse().unwrap());
        assert!(metadata(200, &headers, file.static_mime).is_err());
        headers.insert(
            header::CONTENT_TYPE,
            "application/octet-stream".parse().unwrap(),
        );
        assert!(metadata(200, &headers, None).is_err());
        assert!(metadata(200, &headers, file.static_mime).is_ok());
        headers.insert(header::CONTENT_RANGE, "bytes 1-3/4".parse().unwrap());
        assert!(metadata(200, &headers, file.static_mime).is_err());
    }

    #[test]
    fn only_literal_approved_mount_and_ticket_routes_are_eligible() {
        let m = "https://nf.invalid/base/";
        for r in ["api/fs/download", "api/storage/export/download"] {
            assert!(Ticket::parse(m, &format!("{m}{r}?ticket={TOKEN}")).is_some());
        }
        for r in [
            "/base/api/fs/download",
            "../base/api/fs/download",
            "api/fs/../fs/download",
            "api/fs/%64ownload",
            "api/auth/me",
            "api/fs/download?path=/tmp&x=",
        ] {
            assert!(Ticket::parse(m, &format!("{m}{r}?ticket={TOKEN}")).is_none());
        }
        assert!(Ticket::parse(
            m,
            &format!("https://elsewhere.invalid/base/api/fs/download?ticket={TOKEN}")
        )
        .is_none());
        assert!(Ticket::parse(m, &format!("{m}api/fs/download?ticket={TOKEN}#private")).is_none());
        assert_eq!(
            decode_name("UTF-8''%E6%96%87.bin").as_deref(),
            Some("\u{6587}.bin")
        );
    }
}
