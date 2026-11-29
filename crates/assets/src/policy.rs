use crate::{invalid, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use url::Url;

pub type Headers = Vec<(String, String)>;

/// Native transport observations, never facts supplied by page JavaScript. Pass
/// the actual request headers, wire status and final URL before reading any body.
#[derive(Clone, Debug, Default)]
pub struct Exchange {
    pub requested_url: String,
    pub final_url: String,
    pub method: String,
    pub status: u16,
    pub tls_verified: bool,
    pub credentials_omitted: bool,
    pub redirected: bool,
    pub private_or_share: bool,
    pub development: bool,
    pub force_reload: bool,
    pub request_headers: Headers,
    pub response_headers: Headers,
}

pub(crate) fn id(s: &str) -> Result<()> {
    if s.is_empty()
        || s.len() > 128
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(invalid("invalid local identifier"));
    }
    Ok(())
}

fn raw_url(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 2048
        && s.is_ascii()
        && !s
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        && !s.contains(['%', '\\', '#', '?', '@'])
}
fn safe_path(path: &str) -> bool {
    !path.contains("//")
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._~-".contains(&b))
}
fn absolute(s: &str) -> Result<Url> {
    if !raw_url(s) {
        return Err(invalid("ambiguous, credentialed or decorated URL"));
    }
    let (_, rest) = s.split_once("://").ok_or(invalid("not an absolute URL"))?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty()
        || authority.ends_with(':')
        || path.split('/').any(|s| s == "." || s == "..")
    {
        return Err(invalid("ambiguous absolute URL"));
    }
    let u = Url::parse(s).map_err(|_| invalid("invalid absolute URL"))?;
    if u.scheme() != "https"
        || !u.has_host()
        || u.password().is_some()
        || !u.username().is_empty()
        || !safe_path(u.path())
    {
        return Err(invalid("untrusted origin or path"));
    }
    Ok(u)
}
pub(crate) fn mount(s: &str) -> Result<Url> {
    let mut u = absolute(s)?;
    if !u.path().ends_with('/') {
        u.set_path(&format!("{}/", u.path()));
    }
    Ok(u)
}
fn allowed(mount: &Url, u: &Url) -> bool {
    u.origin() == mount.origin()
        && u.path().strip_prefix(mount.path()).is_some_and(|rest| {
            rest.split('/').all(|seg| {
                let lower = seg.to_ascii_lowercase();
                !matches!(
                    lower.as_str(),
                    "api"
                        | "auth"
                        | "callback"
                        | "login"
                        | "logout"
                        | "share"
                        | "shared"
                        | "s"
                        | "private"
                        | "attachment"
                        | "attachments"
                        | "upload"
                        | "uploads"
                        | "download"
                        | "downloads"
                        | "ticket"
                        | "tickets"
                        | "node_modules"
                        | "sw.js"
                        | "service-worker.js"
                        | "serviceworker.js"
                ) && !lower.starts_with("__")
                    && !lower.starts_with('.')
            })
        })
}
pub(crate) fn target(m: &Url, s: &str) -> Result<Url> {
    let u = absolute(s)?;
    if !allowed(m, &u) {
        return Err(invalid("outside public mount"));
    }
    Ok(u)
}
pub(crate) fn resolve(m: &Url, base: &Url, raw: &str) -> Result<Url> {
    if !raw_url(raw) || raw.starts_with("//") || raw.contains("//") && !raw.starts_with("https://")
    {
        return Err(invalid("unsafe or nonliteral reference"));
    }
    let u = if raw.contains(':') {
        absolute(raw)?
    } else {
        base.join(raw).map_err(|_| invalid("invalid reference"))?
    };
    target(m, u.as_str())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum Kind {
    Entry,
    Script,
    Style,
    Image,
    Font,
    Wasm,
}
impl Kind {
    pub(crate) fn for_url(m: &Url, url: &Url) -> Result<Self> {
        if m == url {
            return Ok(Self::Entry);
        }
        Ok(
            match url
                .path()
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "js" | "mjs" => Self::Script,
                "css" => Self::Style,
                "png" | "jpg" | "jpeg" | "webp" | "avif" | "svg" | "gif" | "ico" => Self::Image,
                "woff" | "woff2" | "ttf" | "otf" => Self::Font,
                "wasm" => Self::Wasm,
                _ => return Err(invalid("not a public frontend asset type")),
            },
        )
    }
    fn matches(self, u: &Url, mime: &str) -> bool {
        let ext = u
            .path()
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match self {
            Self::Entry => mime == "text/html",
            Self::Script => matches!(
                mime,
                "application/javascript"
                    | "text/javascript"
                    | "application/ecmascript"
                    | "text/ecmascript"
            ),
            Self::Style => mime == "text/css",
            Self::Image => matches!(
                (ext.as_str(), mime),
                ("png", "image/png")
                    | ("jpg" | "jpeg", "image/jpeg")
                    | ("webp", "image/webp")
                    | ("avif", "image/avif")
                    | ("svg", "image/svg+xml")
                    | ("gif", "image/gif")
                    | ("ico", "image/x-icon" | "image/vnd.microsoft.icon")
            ),
            Self::Font => matches!(
                (ext.as_str(), mime),
                ("woff", "font/woff" | "application/font-woff")
                    | ("woff2", "font/woff2")
                    | ("ttf", "font/ttf")
                    | ("otf", "font/otf")
            ),
            Self::Wasm => mime == "application/wasm",
        }
    }
    pub(crate) fn text(self) -> bool {
        matches!(self, Self::Entry | Self::Script | Self::Style)
    }
}

pub(crate) type Fields = BTreeMap<String, Vec<String>>;
fn fields(pairs: &Headers) -> Result<Fields> {
    if pairs.len() > 128 {
        return Err(invalid("too many headers"));
    }
    let mut out = Fields::new();
    let mut bytes = 0;
    for (k, v) in pairs {
        bytes += k.len() + v.len();
        if bytes > 32768
            || k.is_empty()
            || k.len() > 128
            || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !v.is_ascii()
            || v.bytes().any(|b| b.is_ascii_control() && b != b'\t')
        {
            return Err(invalid("invalid response or request header"));
        }
        out.entry(k.to_ascii_lowercase())
            .or_default()
            .push(v.trim().to_string());
    }
    Ok(out)
}
pub(crate) fn single<'a>(headers: &'a Fields, k: &str) -> Result<Option<&'a str>> {
    match headers.get(k).map(Vec::as_slice) {
        None => Ok(None),
        Some([v]) => Ok(Some(v)),
        _ => Err(invalid("ambiguous repeated header")),
    }
}
pub(crate) fn encoding(s: &str) -> Result<String> {
    // Preserve order and q-values. Do not store arbitrary values in the public index.
    if s.is_empty() {
        return Ok(String::new());
    }
    if s.len() > 128
        || !s.split(',').all(|part| {
            let mut bits = part.trim().split(';');
            matches!(
                bits.next(),
                Some("identity" | "gzip" | "br" | "deflate" | "zstd" | "*")
            ) && bits.next().is_none_or(|q| {
                q.trim().strip_prefix("q=").is_some_and(|v| {
                    v.len() <= 5
                        && !v.is_empty()
                        && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                        && v.parse::<f32>().is_ok_and(|v| (0. ..=1.).contains(&v))
                })
            }) && bits.next().is_none()
        })
    {
        return Err(invalid("unsupported request encoding variant"));
    }
    Ok(s.to_string())
}
fn directives(h: &Fields, k: &str) -> Vec<String> {
    h.get(k)
        .into_iter()
        .flatten()
        .flat_map(|v| v.split(','))
        .map(|p| p.trim().to_ascii_lowercase())
        .collect()
}
fn private_directive(s: &str) -> bool {
    matches!(
        s.split('=').next().unwrap_or("").trim(),
        "private" | "no-store"
    )
}
fn security(k: &str) -> bool {
    matches!(
        k,
        "content-security-policy"
            | "content-security-policy-report-only"
            | "strict-transport-security"
            | "permissions-policy"
            | "feature-policy"
            | "referrer-policy"
            | "x-frame-options"
            | "x-content-type-options"
            | "origin-agent-cluster"
            | "document-policy"
            | "integrity-policy"
            | "integrity-policy-report-only"
            | "content-language"
            | "content-encoding"
            | "content-type"
            | "sandbox"
    ) || k.starts_with("cross-origin-")
        || k.starts_with("access-control-")
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Metadata {
    pub kind: Kind,
    pub mime: String,
    pub variant: Option<String>,
    pub immutable: bool,
    pub etag: Option<String>,
    pub modified: Option<String>,
    pub fresh_until: u64,
    // Keep no raw policy nonces/report URLs or user-provided header text on disk.
    pub semantics: BTreeMap<String, String>,
}
fn hashed(values: &[String]) -> String {
    let mut h = Sha256::new();
    for v in values {
        h.update((v.len() as u64).to_be_bytes());
        h.update(v.as_bytes());
    }
    crate::hex(&h.finalize())
}
pub(crate) fn exchange(
    m: &Url,
    variant: &str,
    x: &Exchange,
    status: u16,
) -> Result<(Url, Fields, Fields)> {
    if x.method != "GET"
        || !x.credentials_omitted
        || !x.tls_verified
        || x.force_reload
        || x.private_or_share
        || x.development
        || x.redirected
        || x.status != status
    {
        return Err(invalid("response not eligible for public storage"));
    }
    let url = target(m, &x.requested_url)?;
    if target(m, &x.final_url)? != url {
        return Err(invalid("final URL differs"));
    }
    let req = fields(&x.request_headers)?;
    let resp = fields(&x.response_headers)?;
    // Fail closed on custom request headers: they may be credentials even when
    // neither Authorization nor Cookie was used. Conditional fetches are native.
    for k in req.keys() {
        if !matches!(
            k.as_str(),
            "accept"
                | "accept-encoding"
                | "accept-language"
                | "user-agent"
                | "if-none-match"
                | "if-modified-since"
                | "host"
                | "connection"
                | "sec-fetch-mode"
                | "sec-fetch-site"
                | "sec-fetch-dest"
                | "sec-fetch-user"
                | "upgrade-insecure-requests"
        ) {
            return Err(invalid("private or unsupported request context"));
        }
    }
    if encoding(single(&req, "accept-encoding")?.unwrap_or(""))? != variant {
        return Err(invalid("request variant changed"));
    }
    if [
        "set-cookie",
        "set-cookie2",
        "content-range",
        "www-authenticate",
        "proxy-authenticate",
        "location",
        "refresh",
        "content-disposition",
        "service-worker-allowed",
        "clear-site-data",
    ]
    .iter()
    .any(|k| resp.contains_key(*k))
    {
        return Err(invalid("private, attachment, alternate or range response"));
    }
    // Do not tokenize quoted extension values as directives or let an
    // ambiguous public/private declaration enter the positive index.
    if resp
        .get("cache-control")
        .is_some_and(|v| v.iter().any(|s| s.contains('"')))
        || resp.contains_key("pragma")
    {
        return Err(invalid("ambiguous cache semantics"));
    }
    if directives(&resp, "cache-control")
        .iter()
        .any(|s| private_directive(s))
        || directives(&resp, "vary")
            .iter()
            .any(|s| s != "accept-encoding")
        || single(&resp, "content-encoding")?.is_some_and(|s| !s.eq_ignore_ascii_case("identity"))
    {
        return Err(invalid("private or unobservable response variant"));
    }
    Ok((url, req, resp))
}
pub(crate) fn metadata(
    m: &Url,
    u: &Url,
    h: &Fields,
    variant: &str,
) -> Result<(Metadata, Option<u64>)> {
    let cache = directives(h, "cache-control");
    if !cache.iter().any(|d| d == "public") {
        return Err(invalid("explicit public cache semantics required"));
    }
    let content_type = single(h, "content-type")?.ok_or(invalid("missing content type"))?;
    let mut parts = content_type.split(';');
    let mime = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let kind = Kind::for_url(m, u)?;
    if !kind.matches(u, &mime)
        || parts.any(|p| {
            !matches!(
                p.trim().to_ascii_lowercase().as_str(),
                "charset=utf-8" | "charset=\"utf-8\"" | "charset=us-ascii"
            )
        })
    {
        return Err(invalid("unexpected MIME or character encoding"));
    }
    let len = single(h, "content-length")?
        .map(|s| {
            s.parse::<u64>()
                .map_err(|_| invalid("invalid content length"))
        })
        .transpose()?;
    let sem = h
        .iter()
        .filter(|(k, _)| security(k) || matches!(k.as_str(), "vary" | "cache-control"))
        .map(|(k, v)| (k.clone(), hashed(v)))
        .collect();
    let val = |k| -> Result<Option<String>> {
        Ok(single(h, k)?
            .filter(|s| !s.is_empty() && s.len() <= 512)
            .map(str::to_owned))
    };
    let etag = val("etag")?.filter(|s| {
        s.len() >= 2
            && s.starts_with('"')
            && s.ends_with('"')
            && s.as_bytes()[1..s.len() - 1]
                .iter()
                .all(|b| matches!(*b, 0x21 | 0x23..=0x7e))
    });
    let modified = val("last-modified")?.filter(|s| httpdate::parse_http_date(s).is_ok());
    Ok((
        Metadata {
            kind,
            mime,
            variant: h.contains_key("vary").then(|| variant.to_owned()),
            immutable: kind != Kind::Entry
                && cache.iter().any(|d| d == "immutable")
                && !cache
                    .iter()
                    .any(|d| d.split('=').next().is_some_and(|p| p.trim() == "no-cache")),
            etag,
            modified,
            fresh_until: fresh_until(h, &cache),
            semantics: sem,
        },
        len,
    ))
}
pub(crate) fn same_304(meta: &Metadata, h: &Fields) -> bool {
    h.iter()
        .filter(|(k, _)| security(k) || matches!(k.as_str(), "cache-control" | "vary"))
        .all(|(k, v)| meta.semantics.get(k) == Some(&hashed(v)))
}
pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
fn fresh_until(h: &Fields, cache: &[String]) -> u64 {
    // Missing/ambiguous freshness evidence forces validation (never extend an old CDN response).
    let mut ages = cache.iter().filter_map(|d| d.strip_prefix("max-age="));
    let Some(max) = ages.next().and_then(|s| s.parse::<u64>().ok()) else {
        return 0;
    };
    if ages.next().is_some() {
        return 0;
    }
    let Some(date) = single(h, "date")
        .ok()
        .flatten()
        .and_then(|s| httpdate::parse_http_date(s).ok())
        .and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok())
    else {
        return 0;
    };
    let Ok(age) = single(h, "age").and_then(|a| {
        a.unwrap_or("0")
            .parse::<u64>()
            .map_err(|_| invalid("bad age"))
    }) else {
        return 0;
    };
    let now = now();
    if date.as_secs() > now {
        return 0;
    }
    now.saturating_add(max.min(86400).saturating_sub(age.max(now - date.as_secs())))
}
