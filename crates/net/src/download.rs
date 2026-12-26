//! One typed download, one fresh wire and one request. No cookies, redirects, retries or Range.
//! Public shares and files are save-only bytes; neither MIME types nor filenames authorize execution.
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

/// Closed URL classes, not authority to download. The host must still check the active mount,
/// document and user gesture; public files are only for an explicit native save action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadKind {
    FsTicket,
    ExportTicket,
    Share,
    PublicFile,
}
impl DownloadKind {
    /// Pure classification using exactly the same parser as the single-request transport.
    pub fn parse(mount: &str, raw: &str) -> Option<Self> {
        Ticket::parse_download(mount, raw).map(|download| download.kind())
    }
}

// Store the response rule with the parsed source, so a failed response cannot change modes.
enum Source {
    FsTicket,
    ExportTicket,
    Share,
    PublicFile(&'static str),
}

pub struct Ticket {
    endpoint: Endpoint,
    path: Zeroizing<String>,
    source: Source,
}

impl Ticket {
    /// Compatibility entry point for the two one-use ticket routes and exact public shares.
    /// This does not opt arbitrary named files into automatic navigation interception.
    pub fn parse(mount: &str, raw: &str) -> Option<Self> {
        let endpoint = Endpoint::parse(mount).ok()?;
        let relative = raw.strip_prefix(endpoint.canonical())?;
        let source = if let Some(id) = relative.strip_prefix("api/shares/") {
            if !(1..=128).contains(&id.len())
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            {
                return None;
            }
            Source::Share
        } else {
            let (route, token) = relative.split_once("?ticket=")?;
            if !(16..=512).contains(&token.len())
                || !token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                return None;
            }
            match route {
                "api/fs/download" => Source::FsTicket,
                "api/storage/export/download" => Source::ExportTicket,
                _ => return None,
            }
        };
        let path = Zeroizing::new(relative.to_owned());
        Some(Self {
            endpoint,
            path,
            source,
        })
    }

    /// All supported URL classes, for a host-confirmed native save action. This is pure parsing,
    /// never a network fallback, and it does not authorize retries or generic URL fetching.
    pub fn parse_download(mount: &str, raw: &str) -> Option<Self> {
        Self::parse(mount, raw).or_else(|| Self::public_file(mount, raw))
    }

    pub fn kind(&self) -> DownloadKind {
        match self.source {
            Source::FsTicket => DownloadKind::FsTicket,
            Source::ExportTicket => DownloadKind::ExportTicket,
            Source::Share => DownloadKind::Share,
            Source::PublicFile(_) => DownloadKind::PublicFile,
        }
    }

    /// Host-confirmed public files use the same single-request transport on every platform.
    /// No escaping, query, fragment, API routes or implicit fallback from a failed attachment.
    pub fn public_file(mount: &str, raw: &str) -> Option<Self> {
        let endpoint = Endpoint::parse(mount).ok()?;
        let path = raw.strip_prefix(endpoint.canonical())?;
        if raw.len() > 2048
            || path
                .split('/')
                .next()
                .is_some_and(|segment| segment.eq_ignore_ascii_case("api"))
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
        let path = Zeroizing::new(path.to_owned());
        Some(Self {
            endpoint,
            path,
            source: Source::PublicFile(mime),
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
        let mut meta = metadata(parts.status.as_u16(), &parts.headers, &self.source)?;
        if matches!(self.source, Source::PublicFile(_)) {
            // Only the approved static path supplies this hint, never a response header.
            meta.filename = self
                .path
                .rsplit('/')
                .next()
                .filter(|name| safe_filename(name))
                .map(str::to_owned);
        }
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
    /// A checked single filename; never falls back to a share/ticket URL or its identifier.
    /// Arbitrary extensions remain save-only; this hint grants no permission to open or execute.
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

/// A portable, bounded filename hint, not a path and not permission to open or execute it.
/// The extension is deliberately unrestricted: downloaded shares are inert bytes, even HTML.
pub fn safe_filename(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 180
        || name.starts_with('.')
        || name.ends_with('.')
        || name.trim() != name || name.chars().any(|c| {
        c.is_control()
            || "<>:\"/\\|?*".contains(c)
            || matches!(u32::from(c), 0x061c | 0x200e..=0x200f | 0x2028..=0x202e | 0x2066..=0x2069)
    }) {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    !matches!(
        stem.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !port.is_some_and(|n| {
        n.len() == 1 && n.as_bytes()[0].is_ascii_digit()
            || matches!(n, "\u{b9}" | "\u{b2}" | "\u{b3}")
    })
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

fn metadata(status: u16, h: &HeaderMap, source: &Source) -> Result<TicketMetadata, NetError> {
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
    let filename = match source {
        Source::PublicFile(expected) => {
            let markdown = *expected == "text/markdown"
                && ["text/plain", "application/octet-stream"]
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case(mime));
            if !mime.eq_ignore_ascii_case(expected) && !markdown {
                return Err(NetError::WrongContentType);
            }
            None // Only the approved static path may supply a name, never the response header.
        }
        Source::FsTicket | Source::ExportTicket | Source::Share => {
            let valid_mime = if matches!(source, Source::Share) {
                // A real HTML (or any other MIME) attachment is still just bytes for the sink.
                // Do not sniff its body or confuse it with an inline share preview/login page.
                media_type(mime)
            } else {
                [
                    "application/octet-stream",
                    "application/zip",
                    "application/x-zip-compressed",
                ]
                .iter()
                .any(|v| v.eq_ignore_ascii_case(mime))
            };
            if !valid_mime {
                return Err(NetError::WrongContentType);
            }
            attachment_name(one(h, "content-disposition")?.ok_or(NetError::WrongContentType)?)?
        }
    };
    let total = response_length(h)?;
    Ok(TicketMetadata { filename, total })
}

fn token(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn media_type(raw: &str) -> bool {
    raw.len() <= 255
        && raw.split_once('/').is_some_and(|(kind, subtype)| {
            kind != "*" && subtype != "*" && token(kind) && token(subtype)
        })
}

fn attachment_name(disposition: &str) -> Result<Option<String>, NetError> {
    let mut parts = disposition.splitn(2, ';');
    if disposition.len() > 2048
        || !parts
            .next()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("attachment"))
    {
        return Err(NetError::WrongContentType);
    }
    if disposition.chars().any(|c| c.is_control() && c != '\t') {
        return Err(NetError::Protocol);
    }
    let mut rest = parts.next();
    let mut names: Vec<&str> = Vec::new();
    let mut ascii = None;
    let mut utf8 = None;
    while let Some(parameters) = rest {
        let (key, raw) = parameters.split_once('=').ok_or(NetError::Protocol)?;
        let key = key.trim();
        if !token(key) || names.iter().any(|seen| seen.eq_ignore_ascii_case(key)) {
            return Err(NetError::Protocol);
        }
        names.push(key);
        if key.eq_ignore_ascii_case("filename*") && raw.trim_start().starts_with('"') {
            return Err(NetError::Protocol);
        }
        let (value, next) = disposition_value(raw)?;
        rest = next;
        if key.eq_ignore_ascii_case("filename*") {
            utf8 = Some(decode_name(&value).ok_or(NetError::Protocol)?);
        } else if key.eq_ignore_ascii_case("filename") {
            ascii = Some(value);
        }
    }
    // Invalid hints must never become filesystem paths. Do not fall back to a second name when
    // filename* exists but is unsafe; the host may instead choose a constant generic filename.
    Ok(utf8.or(ascii).filter(|name| safe_filename(name)))
}

fn disposition_value(raw: &str) -> Result<(String, Option<&str>), NetError> {
    let raw = raw.trim_start_matches([' ', '\t']);
    if let Some(quoted) = raw.strip_prefix('"') {
        let mut value = String::new();
        let mut chars = quoted.char_indices();
        while let Some((index, c)) = chars.next() {
            match c {
                '"' => {
                    let after = quoted[index + 1..].trim_start_matches([' ', '\t']);
                    let next = if after.is_empty() {
                        None
                    } else {
                        Some(after.strip_prefix(';').ok_or(NetError::Protocol)?)
                    };
                    return Ok((value, next));
                }
                '\\' => {
                    let (_, escaped) = chars.next().ok_or(NetError::Protocol)?;
                    if escaped.is_control() {
                        return Err(NetError::Protocol);
                    }
                    value.push(escaped);
                }
                _ if c.is_control() => return Err(NetError::Protocol),
                _ => value.push(c),
            }
        }
        Err(NetError::Protocol)
    } else {
        let (value, next) = raw
            .split_once(';')
            .map_or((raw, None), |(value, next)| (value, Some(next)));
        let value = value.trim_end_matches([' ', '\t']);
        if !token(value) {
            return Err(NetError::Protocol);
        }
        Ok((value.to_owned(), next))
    }
}

fn response_length(h: &HeaderMap) -> Result<Option<u64>, NetError> {
    let total = one(h, "content-length")?
        .map(|s| {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(NetError::Protocol);
            }
            s.parse::<u64>().map_err(|_| NetError::Protocol)
        })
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
    let (charset, value) = raw.split_once('\'')?;
    let (language, value) = value.split_once('\'')?;
    if !charset.eq_ignore_ascii_case("UTF-8")
        || language.len() > 35
        || !language
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let mut chars = value.bytes();
    let mut bytes = Vec::new();
    while let Some(b) = chars.next() {
        bytes.push(if b == b'%' {
            ((chars.next()? as char).to_digit(16)? * 16 + (chars.next()? as char).to_digit(16)?)
                as u8
        } else if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            b
        } else {
            return None;
        });
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
#[path = "download/tests.rs"]
mod tests;
