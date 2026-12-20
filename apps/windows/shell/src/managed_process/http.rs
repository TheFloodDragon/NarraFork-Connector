//! Bounded, proxy-free native loopback requests. Secrets are written only after proving ownership
//! of the already-connected socket, not merely checking the listener before a racy connect.
use super::{
    Activity,
    platform::{self, Job, Process, TcpRow},
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const REQUEST_BUDGET: Duration = Duration::from_millis(1600);
const HEADER_LIMIT: usize = 8192;
const BODY_LIMIT: usize = 32768;
const WIRE_LIMIT: usize = HEADER_LIMIT + BODY_LIMIT * 2;

pub(super) struct ProbeSocket {
    server: SocketAddr,
    client: SocketAddr,
    at: Instant,
}
pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) json: Value,
}

fn check(cancel: &AtomicBool, deadline: Instant) -> Result<Duration, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("managedRequestCancelled".into());
    }
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| "managedRequestTimedOut".into())
}
pub(super) fn connection_owned(
    rows: &[TcpRow],
    pid: u32,
    server: SocketAddr,
    client: SocketAddr,
) -> bool {
    // A dual-stack connection may be reported in both TCP tables. Every matching row
    // must agree on the same owner before a request, including the authenticated POST.
    let mut owners = rows.iter().filter(|r| r.is_connection(server, client));
    owners.next().is_some_and(|r| r.pid == pid) && owners.all(|r| r.pid == pid)
}
fn owns_connection(
    job: &Job,
    process: &Process,
    server: SocketAddr,
    client: SocketAddr,
) -> Result<(), String> {
    if !process.running()? || !job.contains(process) {
        return Err("managedRequestProcessNotOwned".into());
    }
    let rows = platform::tcp_rows()?;
    if !connection_owned(&rows, process.pid, server, client) {
        return Err("managedRequestSocketNotOwned".into());
    }
    Ok(())
}

pub(super) fn request(
    job: &Job,
    process: &Process,
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    probes: &mut VecDeque<ProbeSocket>,
    cancel: &AtomicBool,
) -> Result<Reply, String> {
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("managedRequestNotLoopback".into());
    }
    let deadline = Instant::now() + REQUEST_BUDGET;
    check(cancel, deadline)?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(500))
        .map_err(|_| "managedRequestConnectFailed".to_owned())?;
    let server = stream
        .peer_addr()
        .map_err(|_| "managedRequestPeerUnavailable".to_owned())?;
    let client = stream
        .local_addr()
        .map_err(|_| "managedRequestLocalUnavailable".to_owned())?;
    if server != address || !client.ip().is_loopback() {
        return Err("managedRequestNotLoopback".into());
    }
    owns_connection(job, process, server, client)?;
    probes.retain(|p| p.at.elapsed() < Duration::from_secs(30));
    while probes.len() >= 64 {
        probes.pop_front();
    }
    probes.push_back(ProbeSocket {
        server,
        client,
        at: Instant::now(),
    });
    // Headers are a private zeroized buffer. No proxy, cookies, browser credentials, redirects,
    // environment-based HTTP client, DNS, or TLS-verification bypass participates in this path.
    let mut headers = Zeroizing::new(format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\nAccept: application/json\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Length: 0\r\n").into_bytes());
    if let Some(token) = token {
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("managedTokenInvalid".into());
        }
        // Reserve before inserting the secret so no later growth frees an unzeroized copy.
        headers.reserve(token.len() + 26);
        headers.extend_from_slice(b"Authorization: Bearer ");
        headers.extend_from_slice(token.as_bytes());
        headers.extend_from_slice(b"\r\n");
    }
    headers.extend_from_slice(b"\r\n");
    stream
        .set_write_timeout(Some(check(cancel, deadline)?))
        .map_err(|_| "managedRequestTimeoutUnavailable".to_owned())?;
    check(cancel, deadline)?;
    stream
        .write_all(&headers)
        .map_err(|_| "managedRequestWriteFailed".to_owned())?;
    drop(headers);
    let mut wire = Vec::new();
    let mut buffer = [0u8; 4096];
    let reply = loop {
        if let Some(reply) = parse(&wire, false)? {
            break reply;
        }
        stream
            .set_read_timeout(Some(check(cancel, deadline)?))
            .map_err(|_| "managedRequestTimeoutUnavailable".to_owned())?;
        let count = stream
            .read(&mut buffer)
            .map_err(|_| "managedRequestReadFailed".to_owned())?;
        if count == 0 {
            break parse(&wire, true)?.ok_or_else(|| "managedResponseIncomplete".to_owned())?;
        }
        wire.extend_from_slice(&buffer[..count]);
        if wire.len() > WIRE_LIMIT {
            return Err("managedResponseTooLarge".into());
        }
    };
    // A reply from the old socket may be complete while an update has already retired its owner.
    // Never publish that reply as readiness for a reused PID or a new listener.
    if !process.running()? || !job.contains(process) {
        return Err("managedResponseOwnerExited".into());
    }
    Ok(reply)
}

fn parse(wire: &[u8], eof: bool) -> Result<Option<Reply>, String> {
    let Some(split) = wire.windows(4).position(|w| w == b"\r\n\r\n") else {
        if wire.len() > HEADER_LIMIT || eof {
            return Err("managedResponseHeadersInvalid".into());
        }
        return Ok(None);
    };
    if split > HEADER_LIMIT {
        return Err("managedResponseHeadersTooLarge".into());
    }
    let text = std::str::from_utf8(&wire[..split])
        .map_err(|_| "managedResponseHeadersInvalid".to_owned())?;
    let mut lines = text.split("\r\n");
    let mut status_line = lines.next().unwrap_or("").split_ascii_whitespace();
    if !matches!(status_line.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err("managedResponseProtocolInvalid".into());
    }
    let status = status_line
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|n| (100..600).contains(n))
        .ok_or_else(|| "managedResponseStatusInvalid".to_owned())?;
    let mut length = None;
    let mut chunked = false;
    let mut json = false;
    for line in lines {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| "managedResponseHeadersInvalid".to_owned())?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err("managedResponseLengthAmbiguous".into());
            }
            length = Some(
                value
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n <= BODY_LIMIT)
                    .ok_or_else(|| "managedResponseLengthInvalid".to_owned())?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case("chunked") {
                return Err("managedResponseEncodingInvalid".into());
            }
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-type") {
            json = value
                .split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"));
        } else if name.eq_ignore_ascii_case("content-encoding")
            && !value.eq_ignore_ascii_case("identity")
        {
            return Err("managedResponseCompressionUnsupported".into());
        }
    }
    if chunked && length.is_some() {
        return Err("managedResponseLengthAmbiguous".into());
    }
    if !json {
        return Err("managedResponseNotJson".into());
    }
    let body = &wire[split + 4..];
    let body = if chunked {
        match decode_chunks(body)? {
            Some(body) => body,
            None if eof => return Err("managedResponseIncomplete".into()),
            None => return Ok(None),
        }
    } else if let Some(length) = length {
        if body.len() < length {
            if eof {
                return Err("managedResponseIncomplete".into());
            }
            return Ok(None);
        }
        body[..length].to_vec()
    } else {
        if body.len() > BODY_LIMIT {
            return Err("managedResponseTooLarge".into());
        }
        if !eof {
            return Ok(None);
        }
        body.to_vec()
    };
    let value =
        serde_json::from_slice(&body).map_err(|_| "managedResponseJsonInvalid".to_owned())?;
    Ok(Some(Reply {
        status,
        json: value,
    }))
}
fn decode_chunks(mut body: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut decoded = Vec::new();
    loop {
        let Some(end) = body.windows(2).position(|w| w == b"\r\n") else {
            if body.len() > 128 {
                return Err("managedChunkHeaderInvalid".into());
            }
            return Ok(None);
        };
        if end > 128 {
            return Err("managedChunkHeaderInvalid".into());
        }
        let header = std::str::from_utf8(&body[..end])
            .map_err(|_| "managedChunkHeaderInvalid".to_owned())?;
        let length = usize::from_str_radix(header.split(';').next().unwrap_or(""), 16)
            .map_err(|_| "managedChunkLengthInvalid".to_owned())?;
        body = &body[end + 2..];
        if length == 0 {
            // Empty trailer or bounded trailers; never use trailer fields as headers.
            if body.starts_with(b"\r\n") || body.windows(4).any(|w| w == b"\r\n\r\n") {
                return Ok(Some(decoded));
            }
            if body.len() > HEADER_LIMIT {
                return Err("managedChunkTrailerTooLarge".into());
            }
            return Ok(None);
        }
        if length > BODY_LIMIT - decoded.len() {
            return Err("managedResponseTooLarge".into());
        }
        if body.len() < length + 2 {
            return Ok(None);
        }
        if &body[length..length + 2] != b"\r\n" {
            return Err("managedChunkDelimiterInvalid".into());
        }
        decoded.extend_from_slice(&body[..length]);
        body = &body[length + 2..];
    }
}

/// Count real server-side TCP clients, including WebSocket/SSE connections. Only exact tuples
/// created by our probes AND presently owned by this Connector are excluded, never all loopback.
pub(super) fn activity(
    rows: &[TcpRow],
    process: &Process,
    endpoint: SocketAddr,
    probes: &VecDeque<ProbeSocket>,
) -> Activity {
    if !rows
        .iter()
        .any(|r| r.pid == process.pid && r.probe_address() == Some(endpoint))
    {
        return Activity::Unknown;
    }
    let mut active = 0u32;
    for row in rows.iter().filter(|r| {
        r.pid == process.pid
            && r.local.port() == endpoint.port()
            && matches!(r.state, 3 | 4 | 5 | 8)
    }) {
        let own = probes.iter().any(|p| {
            p.at.elapsed() < Duration::from_secs(30)
                && row.matches_pair(p.server, p.client)
                && rows.iter().any(|client| {
                    client.pid == std::process::id() && client.matches_pair(p.client, p.server)
                })
        });
        if !own {
            active = active.saturating_add(1);
        }
    }
    if active == 0 {
        Activity::Idle
    } else {
        Activity::Active(active)
    }
}
