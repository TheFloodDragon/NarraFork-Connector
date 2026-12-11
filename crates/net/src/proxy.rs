//! Explicit, immutable routing. Proxy failures never retry against the destination directly.
use crate::{
    http::Dialer,
    tls::{self, Stream},
    Endpoint, NetError,
};
use base64::prelude::{Engine as _, BASE64_STANDARD};
use bytes::Bytes;
use hyper::header::HeaderValue;
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    future::Future,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    pin::Pin,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};
use url::{Host, Url};
use zeroize::Zeroizing;

const CONNECT_LIMIT: usize = 16 * 1024;
const CONNECT_HEADERS: usize = 64;

/// Route settings contain a host and port. Proxy credentials are held separately.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum ProxyConfig {
    Direct {},
    Http { host: String, port: u16 },
    Socks5 { host: String, port: u16 },
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self::Direct {}
    }
}

impl ProxyConfig {
    pub fn validate(&self) -> Result<(), NetError> {
        match self {
            Self::Direct {} => Ok(()),
            Self::Http { host, port } | Self::Socks5 { host, port } => {
                if *port == 0 {
                    return Err(NetError::InvalidInput);
                }
                canonical_host(host).map(|_| ())
            }
        }
    }

    /// Normalize DNS names and IP literals after checking the original, untrimmed input.
    pub fn canonicalized(&self) -> Result<Self, NetError> {
        self.validate()?;
        match self {
            Self::Direct {} => Ok(Self::Direct {}),
            Self::Http { host, port } => Ok(Self::Http {
                host: canonical_host(host)?,
                port: *port,
            }),
            Self::Socks5 { host, port } => Ok(Self::Socks5 {
                host: canonical_host(host)?,
                port: *port,
            }),
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct ProxyCredentials {
    username: Zeroizing<String>,
    password: Zeroizing<String>,
}

impl fmt::Debug for ProxyCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProxyCredentials")
            .finish_non_exhaustive()
    }
}

impl ProxyCredentials {
    pub fn new(username: String, password: String) -> Result<Self, NetError> {
        let username = Zeroizing::new(username);
        let password = Zeroizing::new(password);
        if [username.as_str(), password.as_str()]
            .iter()
            .any(|value| !(1..=255).contains(&value.len()) || value.chars().any(char::is_control))
        {
            return Err(NetError::InvalidInput);
        }
        Ok(Self { username, password })
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn password(&self) -> &str {
        &self.password
    }

    pub fn validate_for(&self, proxy: &ProxyConfig) -> Result<(), NetError> {
        match proxy {
            ProxyConfig::Http { .. } if !self.username.contains(':') => Ok(()),
            ProxyConfig::Socks5 { .. } => Ok(()),
            _ => Err(NetError::InvalidInput),
        }
    }

    fn basic_header(&self) -> Result<HeaderValue, NetError> {
        let mut pair = Zeroizing::new(String::with_capacity(
            self.username().len() + 1 + self.password().len(),
        ));
        pair.push_str(self.username());
        pair.push(':');
        pair.push_str(self.password());
        let mut encoded = Zeroizing::new(String::with_capacity(6 + 4 * pair.len().div_ceil(3)));
        encoded.push_str("Basic ");
        BASE64_STANDARD.encode_string(&*pair, &mut encoded);
        let mut value = HeaderValue::from_maybe_shared(Bytes::from_owner(encoded))
            .map_err(|_| NetError::InvalidInput)?;
        value.set_sensitive(true);
        Ok(value)
    }
}

fn canonical_host(host: &str) -> Result<String, NetError> {
    if host.is_empty()
        || host.len() > 1024
        || host.chars().any(|c| c.is_control() || c.is_whitespace())
        || host.contains(['/', '\\', '@', '?', '#', '%'])
    {
        return Err(NetError::InvalidInput);
    }
    if host.starts_with('[') || host.ends_with(']') {
        return host
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .and_then(|value| value.parse::<Ipv6Addr>().ok())
            .map(|value| value.to_string())
            .ok_or(NetError::InvalidInput);
    }
    if host.contains(':') {
        return host
            .parse::<Ipv6Addr>()
            .map(|value| value.to_string())
            .map_err(|_| NetError::InvalidInput);
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(ip.to_string());
    }
    // WHATWG accepts legacy numeric IPv4 spellings (127.1, octal and hex). A setting
    // must use an ordinary IP literal instead of silently changing its meaning here.
    let Host::Domain(domain) = Host::parse(host).map_err(|_| NetError::InvalidInput)? else {
        return Err(NetError::InvalidInput);
    };
    let unrooted = domain.strip_suffix('.').unwrap_or(&domain);
    if unrooted.is_empty()
        || unrooted.len() > 253
        || unrooted.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || !label.as_bytes()[0].is_ascii_alphanumeric()
                || !label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(NetError::InvalidInput);
    }
    Ok(domain)
}

#[derive(Default)]
pub(super) struct Platform {
    config: ProxyConfig,
    auth: Option<Authentication>,
}

enum Authentication {
    Http(HeaderValue),
    Socks5(ProxyCredentials),
}

impl Platform {
    #[cfg(test)]
    pub(super) fn new(config: ProxyConfig) -> Result<Self, NetError> {
        Self::with_credentials(config, None)
    }

    pub(super) fn with_credentials(
        config: ProxyConfig,
        credentials: Option<ProxyCredentials>,
    ) -> Result<Self, NetError> {
        let config = config.canonicalized()?;
        let auth = credentials
            .map(|credentials| {
                credentials.validate_for(&config)?;
                match config {
                    ProxyConfig::Http { .. } => {
                        Ok(Authentication::Http(credentials.basic_header()?))
                    }
                    ProxyConfig::Socks5 { .. } => Ok(Authentication::Socks5(credentials)),
                    ProxyConfig::Direct {} => Err(NetError::InvalidInput),
                }
            })
            .transpose()?;
        Ok(Self { config, auth })
    }

    async fn connect(&self, endpoint: &Endpoint, socket: bool) -> Result<Stream, NetError> {
        let target = Target::new(endpoint)?;
        let stream = match &self.config {
            ProxyConfig::Direct {} => tcp(&target.host, target.port).await?,
            ProxyConfig::Http { host, port } => {
                let stream = tcp(host, *port).await?;
                if target.secure || socket {
                    http_connect(stream, &target, self.proxy_authorization()).await?
                } else {
                    stream
                }
            }
            ProxyConfig::Socks5 { host, port } => {
                let stream = tcp(host, *port).await?;
                let credentials = match &self.auth {
                    Some(Authentication::Socks5(credentials)) => Some(credentials),
                    _ => None,
                };
                socks5_connect(stream, &target, credentials).await?
            }
        };
        if target.secure {
            tls::wrap(endpoint, stream).await
        } else {
            Ok(stream)
        }
    }
}

impl Dialer for Platform {
    fn permits_socket(&self) -> bool {
        true
    }

    fn absolute_form(&self, endpoint: &Endpoint) -> bool {
        matches!(&self.config, ProxyConfig::Http { .. })
            && endpoint.canonical().starts_with("http://")
    }

    fn proxy_authorization(&self) -> Option<&HeaderValue> {
        match &self.auth {
            Some(Authentication::Http(value)) => Some(value),
            _ => None,
        }
    }

    fn dial<'a>(
        &'a self,
        endpoint: &'a Endpoint,
    ) -> Pin<Box<dyn Future<Output = Result<Stream, NetError>> + Send + 'a>> {
        Box::pin(self.connect(endpoint, false))
    }

    fn dial_socket<'a>(
        &'a self,
        endpoint: &'a Endpoint,
    ) -> Pin<Box<dyn Future<Output = Result<Stream, NetError>> + Send + 'a>> {
        Box::pin(self.connect(endpoint, true))
    }
}

pub(super) struct UnavailableCredentials;

impl Dialer for UnavailableCredentials {
    fn permits_socket(&self) -> bool {
        true
    }

    fn dial<'a>(
        &'a self,
        _endpoint: &'a Endpoint,
    ) -> Pin<Box<dyn Future<Output = Result<Stream, NetError>> + Send + 'a>> {
        Box::pin(async { Err(NetError::ProxyAuth) })
    }
}

struct Target {
    host: String,
    port: u16,
    secure: bool,
}

impl Target {
    fn new(endpoint: &Endpoint) -> Result<Self, NetError> {
        let url = Url::parse(endpoint.canonical()).map_err(|_| NetError::InvalidInput)?;
        let secure = match url.scheme() {
            "http" => false,
            "https" => true,
            _ => return Err(NetError::InvalidInput),
        };
        let host = match url.host().ok_or(NetError::InvalidInput)? {
            Host::Domain(domain) => domain.to_owned(),
            Host::Ipv4(ip) => ip.to_string(),
            Host::Ipv6(ip) => ip.to_string(),
        };
        let port = url.port_or_known_default().ok_or(NetError::InvalidInput)?;
        if port == 0 {
            return Err(NetError::InvalidInput);
        }
        Ok(Self { host, port, secure })
    }

    fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

async fn tcp(host: &str, port: u16) -> Result<Stream, NetError> {
    let tcp = TcpStream::connect((host, port))
        .await
        .map_err(|_| NetError::Offline)?;
    tcp.set_nodelay(true).map_err(|_| NetError::Offline)?;
    Ok(Box::new(tcp))
}

async fn http_connect(
    mut stream: Stream,
    target: &Target,
    authorization: Option<&HeaderValue>,
) -> Result<Stream, NetError> {
    let authority = target.authority();
    let mut request = Zeroizing::new(
        format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n").into_bytes(),
    );
    if let Some(value) = authorization {
        const LABEL: &[u8] = b"Proxy-Authorization: ";
        request.reserve(LABEL.len() + value.len() + 4);
        request.extend_from_slice(LABEL);
        request.extend_from_slice(value.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"\r\n");
    stream
        .write_all(&request)
        .await
        .map_err(|_| NetError::Offline)?;
    drop(request);
    stream.flush().await.map_err(|_| NetError::Offline)?;
    let mut stream = BufReader::with_capacity(4096, stream);
    let mut head = Vec::with_capacity(1024);
    loop {
        if head.len() == CONNECT_LIMIT {
            return Err(NetError::Limit);
        }
        let available = stream.fill_buf().await.map_err(|_| NetError::Offline)?;
        if available.is_empty() {
            return Err(NetError::Offline);
        }
        let count = available.len().min(CONNECT_LIMIT - head.len());
        let mut consumed = count;
        let mut complete = false;
        for (index, &byte) in available[..count].iter().enumerate() {
            // httparse also accepts bare LF. A tunnel handshake requires CRLF and
            // does not permit a second interpretation of the header boundary.
            if (byte == b'\n' && head.last() != Some(&b'\r'))
                || (head.last() == Some(&b'\r') && byte != b'\n')
            {
                return Err(NetError::Protocol);
            }
            head.push(byte);
            if head.ends_with(b"\r\n\r\n") {
                consumed = index + 1;
                complete = true;
                break;
            }
        }
        stream.consume(consumed);
        if complete {
            break;
        }
    }
    let line_end = head
        .windows(2)
        .position(|bytes| bytes == b"\r\n")
        .ok_or(NetError::Protocol)?;
    if !(head.starts_with(b"HTTP/1.0 ") || head.starts_with(b"HTTP/1.1 "))
        || line_end < 13
        || head[12] != b' '
    {
        return Err(NetError::Protocol);
    }
    let mut headers = [httparse::EMPTY_HEADER; CONNECT_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    match response.parse(&head) {
        Ok(httparse::Status::Complete(count)) if count == head.len() => {}
        Err(httparse::Error::TooManyHeaders) => return Err(NetError::Limit),
        _ => return Err(NetError::Protocol),
    }
    match response.code {
        Some(200..=299) => {
            // Successful CONNECT has no HTTP message body. Preserve any already
            // buffered tunnel bytes, regardless of HTTP framing headers.
            Ok(Box::new(stream))
        }
        Some(407) => Err(NetError::ProxyAuth),
        _ => Err(NetError::Protocol),
    }
}

async fn socks5_connect(
    mut stream: Stream,
    target: &Target,
    credentials: Option<&ProxyCredentials>,
) -> Result<Stream, NetError> {
    // Advertise exactly one method so the proxy cannot downgrade configured authentication.
    let method = if credentials.is_some() { 2 } else { 0 };
    stream
        .write_all(&[5, 1, method])
        .await
        .map_err(|_| NetError::Offline)?;
    stream.flush().await.map_err(|_| NetError::Offline)?;
    let mut selected = [0; 2];
    stream
        .read_exact(&mut selected)
        .await
        .map_err(|_| NetError::Offline)?;
    if selected[0] != 5 {
        return Err(NetError::Protocol);
    }
    if selected[1] != method {
        return Err(match selected[1] {
            0 | 2 | 255 => NetError::ProxyAuth,
            _ => NetError::Protocol,
        });
    }
    if let Some(credentials) = credentials {
        socks5_authenticate(&mut stream, credentials).await?;
    }
    let mut request = Vec::with_capacity(262);
    request.extend_from_slice(&[5, 1, 0]);
    match target.host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            request.push(1);
            request.extend_from_slice(&ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            request.push(4);
            request.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            let length = u8::try_from(target.host.len()).map_err(|_| NetError::InvalidInput)?;
            if length == 0 || !target.host.is_ascii() {
                return Err(NetError::InvalidInput);
            }
            request.extend_from_slice(&[3, length]);
            request.extend_from_slice(target.host.as_bytes());
        }
    }
    request.extend_from_slice(&target.port.to_be_bytes());
    stream
        .write_all(&request)
        .await
        .map_err(|_| NetError::Offline)?;
    stream.flush().await.map_err(|_| NetError::Offline)?;
    let mut response = [0; 4];
    stream
        .read_exact(&mut response)
        .await
        .map_err(|_| NetError::Offline)?;
    if response[0] != 5 || response[2] != 0 || !matches!(response[3], 1 | 3 | 4) {
        return Err(NetError::Protocol);
    }
    match response[1] {
        0 => {}
        1..=8 => return Err(NetError::Offline),
        _ => return Err(NetError::Protocol),
    }
    let length = match response[3] {
        1 => 4,
        4 => 16,
        3 => {
            let length = stream.read_u8().await.map_err(|_| NetError::Offline)?;
            if length == 0 {
                return Err(NetError::Protocol);
            }
            usize::from(length)
        }
        _ => unreachable!(),
    };
    let mut bound = [0; 255];
    stream
        .read_exact(&mut bound[..length])
        .await
        .map_err(|_| NetError::Offline)?;
    stream.read_u16().await.map_err(|_| NetError::Offline)?;
    Ok(stream)
}

async fn socks5_authenticate(
    stream: &mut Stream,
    credentials: &ProxyCredentials,
) -> Result<(), NetError> {
    let username = credentials.username().as_bytes();
    let password = credentials.password().as_bytes();
    let mut message = Zeroizing::new(Vec::with_capacity(3 + username.len() + password.len()));
    message.extend_from_slice(&[1, username.len() as u8]);
    message.extend_from_slice(username);
    message.push(password.len() as u8);
    message.extend_from_slice(password);
    stream
        .write_all(&message)
        .await
        .map_err(|_| NetError::Offline)?;
    drop(message);
    stream.flush().await.map_err(|_| NetError::Offline)?;
    let mut response = [0; 2];
    stream
        .read_exact(&mut response)
        .await
        .map_err(|_| NetError::Offline)?;
    match response {
        [1, 0] => Ok(()),
        [1, _] => Err(NetError::ProxyAuth),
        _ => Err(NetError::Protocol),
    }
}

#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;
