use crate::{tls, AuthFailure, Endpoint, NetError};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{
    body::Incoming,
    header::{self, HeaderMap, HeaderName, HeaderValue},
    Method, Request,
};
use serde::Deserialize;
use std::{fmt, future::Future, pin::Pin, time::SystemTime};
use url::{Position, Url};
use zeroize::Zeroizing;

const ERROR_LIMIT: usize = 16 * 1024;
const SESSION_HEADER: &str = "x-narrafork-session-token";

/// Not exported. Synthetic IO can only be installed inside crate tests; release callers cannot
/// inject an insecure transport or redirect a request after the mount check.
pub(super) trait Dialer: Send + Sync {
    fn permits_socket(&self) -> bool {
        false
    }
    fn dial<'a>(
        &'a self,
        ep: &'a Endpoint,
    ) -> Pin<Box<dyn Future<Output = Result<tls::Stream, NetError>> + Send + 'a>>;
    fn absolute_form(&self, _ep: &Endpoint) -> bool {
        false
    }
    fn proxy_authorization(&self) -> Option<&HeaderValue> {
        None
    }
    fn dial_socket<'a>(
        &'a self,
        ep: &'a Endpoint,
    ) -> Pin<Box<dyn Future<Output = Result<tls::Stream, NetError>> + Send + 'a>> {
        self.dial(ep)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Purpose<'a> {
    Public,
    Login,
    Mfa,
    Me,
    Read,
    // Fixed, native-only export endpoints; never a generic authenticated POST dispatcher.
    ExportMethods,
    ExportStepUp,
    ExportTicket,
    AttentionDecision,
    PermissionDecision(&'a (dyn Fn() -> bool + Sync)),
}
pub(super) struct Call<'a> {
    pub url: Url,
    pub purpose: Purpose<'a>,
    pub token: Option<&'a str>,
    pub body: Option<Zeroizing<Vec<u8>>>,
    pub limit: usize,
    pub admission: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
}

pub struct ReadReply {
    body: Zeroizing<Vec<u8>>,
    mime: String,
    cache: Option<String>,
    // Only a successful first-party /me may supply a token for the vault.
    renewal_suggested: bool,
}
impl ReadReply {
    pub fn body(&self) -> &[u8] {
        &self.body
    }
    pub fn content_type(&self) -> &str {
        &self.mime
    }
    pub fn cache_control(&self) -> Option<&str> {
        self.cache.as_deref()
    }
    /// The A server issued a rotation header. Verify the current token during authorized activity;
    /// the same /me call can collect the renewed token. Never poll or wake just to extend a session.
    pub fn renewal_suggested(&self) -> bool {
        self.renewal_suggested
    }
}
impl fmt::Debug for ReadReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadReply")
            .field("bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}
pub(super) struct Reply {
    pub data: ReadReply,
    pub renewal: Option<crate::SessionToken>,
}

/// HTTP header labels are case-insensitive; reject duplicate singleton security headers rather
/// than accidentally accepting a gateway's first of two contradictory values.
fn one(h: &HeaderMap, name: HeaderName) -> Result<Option<&str>, NetError> {
    let mut all = h.get_all(name).iter();
    let value = all
        .next()
        .map(|v| v.to_str().map_err(|_| NetError::Protocol))
        .transpose()?;
    if all.next().is_some() {
        return Err(NetError::Protocol);
    }
    Ok(value)
}
fn json_mime(h: &HeaderMap) -> Result<&str, NetError> {
    let mime = one(h, header::CONTENT_TYPE)?.ok_or(NetError::WrongContentType)?;
    if mime.len() > 128 {
        return Err(NetError::WrongContentType);
    }
    let mut parts = mime.split(';').map(str::trim);
    if !parts
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("application/json"))
    {
        return Err(NetError::WrongContentType);
    }
    for param in parts {
        let (key, val) = param.split_once('=').ok_or(NetError::WrongContentType)?;
        if !key.trim().eq_ignore_ascii_case("charset")
            || !(val.trim().eq_ignore_ascii_case("utf-8")
                || val.trim().eq_ignore_ascii_case("\"utf-8\""))
        {
            return Err(NetError::WrongContentType);
        }
    }
    Ok(mime)
}
pub(super) fn retry_after(value: Option<&str>, now: SystemTime) -> Option<u64> {
    let value = value?.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return Some(value.parse().unwrap_or(u64::MAX)); // An enormous server delay must not become a short retry.
    }
    httpdate::parse_http_date(value).ok().map(|t| {
        t.duration_since(now)
            .map_or(0, |d| d.as_secs() + u64::from(d.subsec_nanos() != 0))
    })
}
async fn bounded(mut incoming: Incoming, limit: usize) -> Result<Zeroizing<Vec<u8>>, NetError> {
    let mut out = Zeroizing::new(Vec::new());
    while let Some(frame) = incoming.frame().await {
        let frame = frame.map_err(|_| NetError::Protocol)?;
        if let Ok(bytes) = frame.into_data() {
            if bytes.len() > limit.saturating_sub(out.len()) {
                return Err(NetError::Limit);
            }
            out.extend_from_slice(&bytes);
        }
        // HTTP trailers are never used to install a token or change cache semantics.
    }
    Ok(out)
}
fn declared(h: &HeaderMap, limit: usize) -> Result<(), NetError> {
    if let Some(n) = one(h, header::CONTENT_LENGTH)? {
        if n.parse::<u64>().map_err(|_| NetError::Protocol)? > limit as u64 {
            return Err(NetError::Limit);
        }
    }
    if one(h, header::CONTENT_ENCODING)?.is_some_and(|s| !s.trim().eq_ignore_ascii_case("identity"))
    {
        return Err(NetError::WrongContentType);
    }
    Ok(())
}
/// Bound parser work as well as wire bytes: commas/braces in quoted content are not tokens.
pub(crate) fn json_budget(bytes: &[u8]) -> Result<(), NetError> {
    let mut depth = 0usize;
    let mut tokens = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for &byte in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > 64 {
                    return Err(NetError::Limit);
                }
                tokens += 1;
            }
            b'}' | b']' => depth = depth.checked_sub(1).ok_or(NetError::Protocol)?,
            b',' | b':' => tokens += 1,
            _ => {}
        }
        if tokens > 262_144 {
            return Err(NetError::Limit);
        }
    }
    Ok(())
}
fn cache_control(h: &HeaderMap) -> Result<Option<String>, NetError> {
    let mut cc = String::new();
    for value in h.get_all(header::CACHE_CONTROL) {
        let val = value.to_str().map_err(|_| NetError::Protocol)?;
        if cc.len() + val.len() + 1 > 2048 {
            return Err(NetError::Limit);
        }
        if !cc.is_empty() {
            cc.push(',');
        }
        cc.push_str(val);
    }
    Ok((!cc.is_empty()).then_some(cc))
}
#[derive(Deserialize)]
struct Code<'a> {
    code: &'a str,
}
fn unauthorized(purpose: Purpose<'_>, body: &[u8]) -> AuthFailure {
    let code = serde_json::from_slice::<Code>(body).ok().map(|v| v.code);
    match (purpose, code) {
        (Purpose::Me, Some("TOKEN_EXPIRED")) => AuthFailure::AmbiguousSessionExpiry,
        (Purpose::Me, Some("SESSION_REQUIRED" | "UNAUTHORIZED")) => AuthFailure::InvalidSession,
        (Purpose::Mfa, Some("MFA_CODE_INVALID" | "MFA_TOKEN_INVALID"))
        | (Purpose::ExportStepUp, Some("STEP_UP_FAILED"))
        | (Purpose::ExportTicket, Some("STEP_UP_REQUIRED")) => AuthFailure::ChallengeRejected,
        (Purpose::Login, Some("INVALID_CREDENTIALS" | "LOGIN_FAILED" | "UNAUTHORIZED")) => {
            AuthFailure::CredentialsRejected
        }
        _ => AuthFailure::Unknown,
    }
}

pub(super) async fn send(
    ep: &Endpoint,
    dialer: &dyn Dialer,
    pool: &crate::pool::Pool,
    spec: Call<'_>,
    scope: crate::Lifetime,
    server: &crate::Lifetime,
) -> Result<Reply, NetError> {
    let base = Url::parse(ep.canonical()).map_err(|_| NetError::InvalidInput)?;
    if spec.url.origin() != base.origin()
        || !spec.url.path().starts_with(base.path())
        || spec.url.fragment().is_some()
        || !spec.url.username().is_empty()
        || spec.url.password().is_some()
    {
        return Err(NetError::InvalidInput);
    }
    let post = matches!(
        spec.purpose,
        Purpose::Login
            | Purpose::Mfa
            | Purpose::ExportStepUp
            | Purpose::ExportTicket
            | Purpose::AttentionDecision
            | Purpose::PermissionDecision(_)
    );
    if spec.body.is_some() != post
        || spec.token.is_some()
            != matches!(
                spec.purpose,
                Purpose::Read
                    | Purpose::Me
                    | Purpose::ExportMethods
                    | Purpose::ExportStepUp
                    | Purpose::ExportTicket
                    | Purpose::AttentionDecision
                    | Purpose::PermissionDecision(_)
            )
    {
        return Err(NetError::InvalidInput);
    }
    let absolute_form = dialer.absolute_form(ep);
    let target = if absolute_form {
        spec.url.as_str()
    } else {
        &spec.url[Position::BeforePath..]
    };
    let mut builder = Request::builder()
        .method(if post { Method::POST } else { Method::GET })
        .uri(target)
        .header(
            header::HOST,
            &base[Position::BeforeHost..Position::AfterPort],
        )
        .header(header::ACCEPT, "application/json")
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::CACHE_CONTROL, "no-store");
    if absolute_form {
        if let Some(value) = dialer.proxy_authorization() {
            builder = builder.header(header::PROXY_AUTHORIZATION, value.clone());
        }
    }
    // Credential decisions use a fresh wire and never enter the read pool.
    let reusable = matches!(spec.purpose, Purpose::Public | Purpose::Read);
    if !reusable {
        builder = builder.header(header::CONNECTION, "close");
    }
    if let Some(token) = spec.token {
        let mut value = HeaderValue::from_str(&Zeroizing::new(format!("Bearer {token}")))
            .map_err(|_| NetError::InvalidInput)?;
        value.set_sensitive(true);
        builder = builder.header(header::AUTHORIZATION, value);
    }
    if post {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let body = spec.body.map(Bytes::from_owner).unwrap_or_default();
    let request = builder
        .body(Full::new(body))
        .map_err(|_| NetError::InvalidInput)?;
    if spec.admission.as_ref().is_some_and(|allow| !allow()) {
        return Err(NetError::PolicyDenied);
    }
    let mut connection = pool.acquire(ep, dialer, &scope, server, reusable).await?;
    // Recheck both independent native paths after a potentially slow handshake.
    scope.check()?;
    server.check()?;
    if spec.admission.as_ref().is_some_and(|allow| !allow()) {
        return Err(NetError::PolicyDenied);
    }
    if let Purpose::PermissionDecision(allowed) = spec.purpose {
        if !allowed() {
            return Err(NetError::PolicyDenied);
        }
    }
    let response = connection.tx.send_request(request).await.map_err(|e| {
        if e.is_parse() {
            NetError::Protocol
        } else {
            NetError::Offline
        }
    })?;
    let (parts, body) = response.into_parts();
    let h = &parts.headers;
    let keep_alive = parts.version == hyper::Version::HTTP_11
        && !h.get_all(header::CONNECTION).iter().any(|v| {
            v.to_str().map_or(true, |s| {
                s.split(',')
                    .any(|word| word.trim().eq_ignore_ascii_case("close"))
            })
        });
    match parts.status.as_u16() {
        200 => {}
        300..=399 => return Err(NetError::Redirect),
        401 => {
            let reason = if json_mime(h).is_ok() && declared(h, ERROR_LIMIT).is_ok() {
                match bounded(body, ERROR_LIMIT).await {
                    Ok(b) => unauthorized(spec.purpose, &b),
                    Err(_) => AuthFailure::Unknown,
                }
            } else {
                AuthFailure::Unknown
            };
            return Err(NetError::Unauthorized(reason));
        }
        403 => return Err(NetError::Forbidden),
        404 => return Err(NetError::NotFound),
        407 => return Err(NetError::ProxyAuth),
        409 => return Err(NetError::Conflict),
        413 => return Err(NetError::Limit),
        429 => {
            return Err(NetError::RateLimited {
                retry_after_secs: retry_after(one(h, header::RETRY_AFTER)?, SystemTime::now())
                    .unwrap_or(5)
                    .max(1),
            })
        }
        503 if matches!(spec.purpose, Purpose::Read)
            && json_mime(h).is_ok()
            && declared(h, ERROR_LIMIT).is_ok() =>
        {
            let postgres = bounded(body, ERROR_LIMIT).await.ok().is_some_and(|b| {
                serde_json::from_slice::<Code>(&b).is_ok_and(|c| c.code == "POSTGRES_UNSUPPORTED")
            });
            return Err(if postgres {
                NetError::PostgresUnsupported
            } else {
                NetError::ServiceUnavailable
            });
        }
        502..=504 => return Err(NetError::ServiceUnavailable),
        n => return Err(NetError::HttpStatus(n)),
    }
    if h.contains_key("x-narrafork-starting") {
        return Err(NetError::ServiceUnavailable);
    }
    let mime = json_mime(h)?.to_owned();
    declared(h, spec.limit)?;
    let cache = cache_control(h)?;
    let candidate = one(h, HeaderName::from_static(SESSION_HEADER))?;
    let renewal = if matches!(spec.purpose, Purpose::Me) {
        candidate
            .map(|c| crate::SessionToken::new(c.to_owned()))
            .transpose()?
    } else {
        None
    };
    let renewal_suggested = matches!(spec.purpose, Purpose::Read) && candidate.is_some();
    let body = bounded(body, spec.limit).await?;
    // Validate the bounded wire object without constructing a serde_json::Value containing secrets.
    if !matches!(
        body.iter().copied().find(|b| !b.is_ascii_whitespace()),
        Some(b'{' | b'[')
    ) {
        return Err(NetError::Protocol);
    }
    json_budget(&body)?;
    let mut de = serde_json::Deserializer::from_slice(&body);
    serde::de::IgnoredAny::deserialize(&mut de)
        .and_then(|_| de.end())
        .map_err(|_| NetError::Protocol)?;
    scope.check()?;
    server.check()?;
    if reusable && keep_alive {
        pool.recycle(connection);
    }
    Ok(Reply {
        data: ReadReply {
            body,
            mime,
            cache,
            renewal_suggested,
        },
        renewal,
    })
}
