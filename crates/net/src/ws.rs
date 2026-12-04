//! Read-only first-party narrator WebSocket. The trusted host has already verified the
//! selected account and opted into the legacy WS/WSS query credential. TLS on HTTPS does not
//! hide that query from the selected origin's access logs or its terminating reverse proxy.
//! Never log a handshake URI, request, response, peer error, close reason, or message.

use crate::{lifecycle::lock, AuthFailure, Endpoint, Lifetime, NetError, SocketSlot};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    fmt, io,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{mpsc, oneshot, Notify},
    task::JoinHandle,
    time::Instant,
};
use tokio_websockets::{ClientBuilder, Error as WireError, Limits, Message, WebSocketStream};
use url::{Position, Url};
use zeroize::Zeroizing;

const HANDSHAKE_LIMIT: usize = 16 * 1024;
const FRAME_LIMIT: usize = 2 * 1024 * 1024;
const QUEUE_BYTES: usize = 4 * 1024 * 1024;
const QUEUE_FRAMES: usize = 48;
const BATCH_LIMIT: usize = 100;
const CATCH_UP_LIMIT: usize = 2;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const ACK_TIMEOUT: Duration = Duration::from_secs(30);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(90);
const CONTROL_WINDOW: Duration = Duration::from_secs(10);
const MOBILE: bool = cfg!(any(
    target_os = "android",
    target_os = "ios",
    target_env = "ohos"
));
const HOT_LIMIT: usize = if MOBILE { 6 } else { 12 };
const ACTIVITY_LIMIT: usize = if MOBILE { 16 } else { 48 };

/// Opaque request coordinate for matching server ACKs; not a credential or proof of access.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WsRequestId(String);
impl WsRequestId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    fn fresh() -> Result<Self, NetError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| NetError::Limit)?;
        Ok(Self(format!("r{n}")))
    }
}

/// Both coordinates must come from the same authorized REST snapshot, never a sibling pane.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct WsCoordinates {
    pub version: Option<u64>,
    pub parent_last_message_id: Option<String>,
    pub child_anchors: Vec<WsChildAnchor>,
}
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WsChildAnchor {
    pub parent_tool_use_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub narrator_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message_id: Option<String>,
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
impl WsCoordinates {
    fn validate(&self) -> Result<(), NetError> {
        if self.child_anchors.len() > 32 {
            return Err(NetError::Limit);
        }
        if self.version.is_some_and(|n| n > 9_007_199_254_740_991)
            || !self.parent_last_message_id.as_deref().is_none_or(valid_id)
            || (self.version.is_none()
                && self.parent_last_message_id.is_none()
                && self.child_anchors.is_empty())
            || self.child_anchors.iter().enumerate().any(|(i, a)| {
                !valid_id(&a.parent_tool_use_id)
                    || !a.narrator_id.as_deref().is_none_or(valid_id)
                    || !a.last_message_id.as_deref().is_none_or(valid_id)
                    || self.child_anchors[..i]
                        .iter()
                        .any(|b| b.parent_tool_use_id == a.parent_tool_use_id)
            })
        {
            return Err(NetError::InvalidInput);
        }
        Ok(())
    }
}

/// Private data for the epoch-checked native sync decoder, not for IPC, logging or disk replay.
pub struct WsFrame(Zeroizing<Vec<u8>>);
impl WsFrame {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}
impl fmt::Debug for WsFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsFrame")
            .field("bytes", &self.0.len())
            .finish_non_exhaustive()
    }
}

type WsResult<T> = Result<T, NetError>;
type OwnerReply = oneshot::Sender<WsResult<Option<WsRequestId>>>;
enum Command {
    Hot(String, Option<WsCoordinates>),
    Activity(Vec<String>),
    Remove(Vec<String>),
}

/// Unique application handle. It owns no transport or credential. Dropping this handle wakes
/// the IO owner even when it is blocked writing a pong or nobody has ever polled `next`.
pub struct NarratorSocket {
    life: Lifetime,
    stop: Lifetime,
    commands: mpsc::Sender<(Command, OwnerReply)>,
    inbox: Arc<Inbox>,
    owner: Option<JoinHandle<()>>,
    activity_verified: bool,
    probe_notice: Box<dyn Fn() -> bool + Send + Sync>,
}
impl fmt::Debug for NarratorSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NarratorSocket").finish_non_exhaustive()
    }
}
impl Drop for NarratorSocket {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
impl NarratorSocket {
    /// Native-host capability evidence for *this connection*. Never infer this from a successful
    /// history read, v2 block traffic alone, a version string or an untrusted page. A has no activity.
    pub fn enable_verified_activity(&mut self) {
        self.activity_verified = true;
    }
    pub async fn subscribe_messages(
        &mut self,
        id: &str,
        coordinates: Option<WsCoordinates>,
    ) -> WsResult<WsRequestId> {
        self.life.check()?;
        if !valid_id(id) {
            return Err(NetError::InvalidInput);
        }
        if let Some(c) = &coordinates {
            c.validate()?;
        }
        self.command(Command::Hot(id.into(), coordinates))
            .await?
            .ok_or(NetError::Protocol)
    }
    /// Sets these IDs to activity-only, including a real downgrade if a prior messages interest ended.
    pub async fn subscribe_activity(&mut self, ids: &[&str]) -> WsResult<WsRequestId> {
        self.life.check()?;
        if !self.activity_verified {
            return Err(NetError::PolicyDenied);
        }
        self.command(Command::Activity(ids_for_wire(ids)?))
            .await?
            .ok_or(NetError::Protocol)
    }
    pub async fn unsubscribe(&mut self, ids: &[&str]) -> WsResult<()> {
        self.life.check()?;
        self.command(Command::Remove(ids_for_wire(ids)?))
            .await
            .map(|_| ())
    }
    async fn command(&self, cmd: Command) -> WsResult<Option<WsRequestId>> {
        self.life
            .run(async {
                let (tx, rx) = oneshot::channel();
                self.commands.try_send((cmd, tx)).map_err(|e| match e {
                    mpsc::error::TrySendError::Full(_) => NetError::Busy,
                    mpsc::error::TrySendError::Closed(_) => self.inbox.terminal(),
                })?;
                rx.await.unwrap_or_else(|_| Err(self.inbox.terminal()))
            })
            .await
    }
    pub async fn next(&mut self) -> WsResult<WsFrame> {
        let result = self
            .life
            .run(async {
                loop {
                    let changed = self.inbox.changed.notified();
                    if let Some(r) = self.inbox.pop() {
                        return r;
                    }
                    changed.await;
                }
            })
            .await;
        // A 4001 freezes its authorization. Independent disconnects or later epochs win.
        if matches!(result, Err(NetError::Cancelled))
            && self.inbox.terminal() == NetError::RequiresProbe
            && (self.probe_notice)()
        {
            return Err(NetError::RequiresProbe);
        }
        result
    }
    /// Local teardown, not a logout. Returns after the stream and the singleton lease are gone.
    pub async fn close(mut self) {
        self.stop.cancel();
        if let Some(owner) = self.owner.take() {
            let _ = owner.await;
        }
    }
}
fn ids_for_wire(ids: &[&str]) -> WsResult<Vec<String>> {
    if ids.len() > BATCH_LIMIT {
        return Err(NetError::Limit);
    }
    if ids.is_empty() || ids.iter().any(|id| !valid_id(id)) {
        return Err(NetError::InvalidInput);
    }
    let mut result: Vec<String> = ids.iter().map(|s| (*s).into()).collect();
    result.sort_unstable();
    result.dedup();
    Ok(result)
}

// Bounded, purgeable mailbox. Revocation and terminal failures invalidate already-queued data;
// a reader that couldn't keep up must recover a gap, never consume an apparently complete stream.
#[derive(Default)]
struct Queue {
    frames: VecDeque<(Option<String>, WsFrame)>,
    bytes: usize,
    end: Option<NetError>,
}
#[derive(Default)]
struct Inbox {
    q: Mutex<Queue>,
    changed: Notify,
}
impl Inbox {
    fn push(&self, id: Option<&str>, data: &[u8]) -> WsResult<()> {
        let mut q = lock(&self.q);
        if q.frames.len() >= QUEUE_FRAMES || data.len() > QUEUE_BYTES.saturating_sub(q.bytes) {
            return Err(NetError::Limit);
        }
        q.bytes += data.len();
        q.frames.push_back((
            id.map(str::to_owned),
            WsFrame(Zeroizing::new(data.to_vec())),
        ));
        drop(q);
        self.changed.notify_one();
        Ok(())
    }
    fn purge(&self, ids: &[String]) {
        let mut q = lock(&self.q);
        q.frames
            .retain(|(id, _)| !id.as_ref().is_some_and(|id| ids.contains(id)));
        q.bytes = q.frames.iter().map(|(_, f)| f.0.len()).sum();
    }
    fn purge_data(&self) {
        let mut q = lock(&self.q);
        q.frames.retain(|(id, _)| id.is_none());
        q.bytes = q.frames.iter().map(|(_, f)| f.0.len()).sum();
    }
    fn finish(&self, e: NetError) {
        let mut q = lock(&self.q);
        q.end = Some(e);
        q.frames.clear();
        q.bytes = 0;
        drop(q);
        self.changed.notify_one();
    }
    fn terminal(&self) -> NetError {
        lock(&self.q).end.unwrap_or(NetError::Offline)
    }
    fn pop(&self) -> Option<WsResult<WsFrame>> {
        let mut q = lock(&self.q);
        if let Some(e) = q.end {
            return Some(Err(e));
        }
        let (_, frame) = q.frames.pop_front()?;
        q.bytes -= frame.0.len();
        Some(Ok(frame))
    }
}

// connect_on writes exactly one request on the configured transport, with platform verification
// for HTTPS. No URL/header/HTTP response is retained in the actor or public API.
pub(crate) async fn connect(
    endpoint: &Endpoint,
    dialer: &dyn crate::http::Dialer,
    token: &str,
    lifecycle: Lifetime,
    slot: SocketSlot,
) -> WsResult<NarratorSocket> {
    let result = lifecycle
        .run(async {
            tokio::time::timeout(OPEN_TIMEOUT, async {
                let wire = dialer.dial_socket(endpoint).await?;
                upgrade(endpoint, token, wire).await
            })
            .await
            .map_err(|_| NetError::Timeout)?
        })
        .await;
    let wire = result?;
    let notice = slot.probe_notice();
    Ok(spawn(wire, lifecycle, notice, move |reason| {
        if let Some(e) = reason {
            slot.failed(e);
        }
        drop(slot);
    }))
}
async fn upgrade<S: AsyncRead + AsyncWrite + Unpin>(
    ep: &Endpoint,
    token: &str,
    io: S,
) -> WsResult<WebSocketStream<CheckedHead<S>>> {
    if token.is_empty() || token.len() > 16 * 1024 || token.bytes().any(|b| b.is_ascii_control()) {
        return Err(NetError::InvalidInput);
    }
    let base = Url::parse(ep.canonical()).map_err(|_| NetError::InvalidInput)?;
    if !base.path().ends_with('/') {
        return Err(NetError::InvalidInput);
    }
    let scheme = match base.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return Err(NetError::InvalidInput),
    };
    let mut target = Zeroizing::new(format!(
        "{scheme}://{}{}ws/narrator?token=",
        &base[Position::BeforeHost..Position::AfterPort],
        base.path()
    ));
    target.extend(url::form_urlencoded::byte_serialize(token.as_bytes()));
    let builder = ClientBuilder::new()
        .uri(&target)
        .map_err(|_| NetError::InvalidInput)?
        .limits(Limits::default().max_payload_len(Some(FRAME_LIMIT)));
    let (wire, _) = builder
        .connect_on(CheckedHead::new(io))
        .await
        .map_err(wire_error)?;
    Ok(wire)
}
fn wire_error(e: WireError) -> NetError {
    match e {
        WireError::Io(io) => io
            .get_ref()
            .and_then(|e| e.downcast_ref::<NetError>())
            .copied()
            .unwrap_or(NetError::Offline),
        WireError::PayloadTooLong { .. } => NetError::Limit,
        WireError::AlreadyClosed => NetError::Offline,
        _ => NetError::Protocol,
    }
}

// The library's upgrade codec checks the challenge, but does not cap a partial response head
// or validate every negotiated field. Gate its input until the complete, bounded head is valid.
// Preserve bytes coalesced after the 101 for the codec: they may be the first narrator frame.
struct CheckedHead<S> {
    inner: S,
    head: Vec<u8>,
    delivered: usize,
    checked: bool,
}
impl<S> CheckedHead<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            head: Vec::new(),
            delivered: 0,
            checked: false,
        }
    }
}
impl<S: AsyncRead + Unpin> AsyncRead for CheckedHead<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let s = self.get_mut();
        if out.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        while !s.checked {
            let mut tmp = [0u8; 2048];
            let mut chunk = ReadBuf::new(&mut tmp);
            std::task::ready!(Pin::new(&mut s.inner).poll_read(cx, &mut chunk))?;
            if chunk.filled().is_empty() {
                return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
            }
            let start = s.head.len().saturating_sub(3);
            s.head.extend_from_slice(chunk.filled());
            if let Some(n) = s.head[start..].windows(4).position(|b| b == b"\r\n\r\n") {
                let end = start + n + 4;
                validate_head(&s.head[..end]).map_err(io::Error::other)?;
                s.checked = true;
            } else if s.head.len() >= HANDSHAKE_LIMIT {
                return Poll::Ready(Err(io::Error::other(NetError::Limit)));
            }
        }
        if s.delivered < s.head.len() {
            let n = out.remaining().min(s.head.len() - s.delivered);
            out.put_slice(&s.head[s.delivered..s.delivered + n]);
            s.delivered += n;
            if s.delivered == s.head.len() {
                s.head = Vec::new();
                s.delivered = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut s.inner).poll_read(cx, out)
    }
}
impl<S: AsyncWrite + Unpin> AsyncWrite for CheckedHead<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
fn validate_head(head: &[u8]) -> WsResult<()> {
    if head.len() > HANDSHAKE_LIMIT {
        return Err(NetError::Limit);
    }
    let mut fields = [httparse::EMPTY_HEADER; 25];
    let mut r = httparse::Response::new(&mut fields);
    if !r.parse(head).map_err(|_| NetError::Protocol)?.is_complete() {
        return Err(NetError::Protocol);
    }
    let single = |name: &str| -> WsResult<Option<&str>> {
        let mut values = r
            .headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case(name));
        let v = values
            .next()
            .map(|h| std::str::from_utf8(h.value).map_err(|_| NetError::Protocol))
            .transpose()?;
        if values.next().is_some() {
            return Err(NetError::Protocol);
        }
        Ok(v)
    };
    match r.code.ok_or(NetError::Protocol)? {
        101 => {}
        300..=399 => return Err(NetError::Redirect),
        401 => return Err(NetError::Unauthorized(AuthFailure::Unknown)),
        403 => return Err(NetError::Forbidden),
        404 => return Err(NetError::NotFound),
        407 => return Err(NetError::ProxyAuth),
        409 => return Err(NetError::Conflict),
        413 => return Err(NetError::Limit),
        429 => {
            return Err(NetError::RateLimited {
                retry_after_secs: super::http::retry_after(
                    single("retry-after")?,
                    SystemTime::now(),
                )
                .unwrap_or(5)
                .max(1),
            })
        }
        502..=504 => return Err(NetError::ServiceUnavailable),
        n => return Err(NetError::HttpStatus(n)),
    }
    let accept = single("sec-websocket-accept")?.ok_or(NetError::Protocol)?;
    if r.version != Some(1)
        || !single("upgrade")?.is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        || !single("connection")?.is_some_and(|v| {
            v.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
        })
        || accept.len() != 28
        || !accept.ends_with('=')
        || !accept[..27]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
        || single("sec-websocket-extensions")?.is_some()
        || single("sec-websocket-protocol")?.is_some()
        || single("transfer-encoding")?.is_some()
        || single("content-length")?.is_some_and(|v| v != "0")
    {
        return Err(NetError::Protocol);
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Tier {
    Hot(Option<WsCoordinates>),
    Activity,
}
struct Interest {
    tier: Tier,
    request: WsRequestId,
    quarantined: bool,
}
#[derive(Default)]
struct Book {
    active: HashMap<String, Interest>,
    pending: HashMap<String, (String, Instant)>,
    controls: VecDeque<Instant>,
}
fn spend(window: &mut VecDeque<Instant>, max: usize) -> bool {
    let now = Instant::now();
    while window
        .front()
        .is_some_and(|t| now.duration_since(*t) >= CONTROL_WINDOW)
    {
        window.pop_front();
    }
    if window.len() == max {
        return false;
    }
    window.push_back(now);
    true
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cursor<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_last_message_id: Option<&'a str>,
    #[serde(skip_serializing_if = "<[WsChildAnchor]>::is_empty")]
    child_anchors: &'a [WsChildAnchor],
}
#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
enum Out<'a> {
    Subscribe {
        narrator_ids: &'a [String],
        kind: &'static str,
        request_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        catch_up_cursor: Option<Cursor<'a>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        downgrade: Option<bool>,
    },
    Unsubscribe {
        narrator_ids: &'a [String],
    },
}
type Prepared = (Option<String>, Option<WsRequestId>);
impl Book {
    fn plan(&mut self, cmd: Command, inbox: &Inbox) -> WsResult<Prepared> {
        match cmd {
            Command::Hot(id, coords) => {
                if let Some(old) = self.active.get(&id) {
                    if !old.quarantined && matches!(&old.tier, Tier::Hot(c) if c == &coords) {
                        return Ok((None, Some(old.request.clone())));
                    }
                }
                let count = self
                    .active
                    .iter()
                    .filter(|(other, sub)| *other != &id && matches!(sub.tier, Tier::Hot(_)))
                    .count();
                if count >= HOT_LIMIT {
                    return Err(NetError::Limit);
                }
                if coords.is_some()
                    && (self.pending.len() >= CATCH_UP_LIMIT
                        || self.pending.values().any(|(n, _)| n == &id))
                {
                    return Err(NetError::Busy);
                }
                if !spend(&mut self.controls, 64) {
                    return Err(NetError::Busy);
                }
                let request = WsRequestId::fresh()?;
                let cursor = coords
                    .as_ref()
                    .filter(|c| c.parent_last_message_id.is_some() || !c.child_anchors.is_empty())
                    .map(|c| Cursor {
                        parent_last_message_id: c.parent_last_message_id.as_deref(),
                        child_anchors: &c.child_anchors,
                    });
                let out = Out::Subscribe {
                    narrator_ids: std::slice::from_ref(&id),
                    kind: "messages",
                    request_id: request.as_str(),
                    version: coords.as_ref().and_then(|c| c.version),
                    catch_up_cursor: cursor,
                    downgrade: None,
                };
                let wire = serde_json::to_string(&out).map_err(|_| NetError::Protocol)?;
                if coords.is_some() {
                    self.pending.insert(
                        request.0.clone(),
                        (id.clone(), Instant::now() + ACK_TIMEOUT),
                    );
                }
                inbox.purge(std::slice::from_ref(&id));
                self.active.insert(
                    id,
                    Interest {
                        tier: Tier::Hot(coords),
                        request: request.clone(),
                        quarantined: false,
                    },
                );
                Ok((Some(wire), Some(request)))
            }
            Command::Activity(ids) => {
                let current = ids.first().and_then(|id| self.active.get(id));
                if let Some(sub) = current {
                    if ids.iter().all(|id| {
                        self.active.get(id).is_some_and(|s| {
                            !s.quarantined && s.tier == Tier::Activity && s.request == sub.request
                        })
                    }) {
                        return Ok((None, Some(sub.request.clone())));
                    }
                }
                let other = self
                    .active
                    .iter()
                    .filter(|(id, sub)| sub.tier == Tier::Activity && !ids.contains(id))
                    .count();
                if other + ids.len() > ACTIVITY_LIMIT {
                    return Err(NetError::Limit);
                }
                if !spend(&mut self.controls, 64) {
                    return Err(NetError::Busy);
                }
                let request = WsRequestId::fresh()?;
                let downgrade = ids.iter().any(|id| {
                    self.active
                        .get(id)
                        .is_some_and(|s| matches!(s.tier, Tier::Hot(_)))
                });
                let out = Out::Subscribe {
                    narrator_ids: &ids,
                    kind: "activity",
                    request_id: request.as_str(),
                    version: None,
                    catch_up_cursor: None,
                    downgrade: downgrade.then_some(true),
                };
                let wire = serde_json::to_string(&out).map_err(|_| NetError::Protocol)?;
                inbox.purge(&ids);
                for id in ids {
                    self.active.insert(
                        id,
                        Interest {
                            tier: Tier::Activity,
                            request: request.clone(),
                            quarantined: false,
                        },
                    );
                }
                Ok((Some(wire), Some(request)))
            }
            Command::Remove(mut ids) => {
                ids.retain(|id| self.active.contains_key(id));
                if ids.is_empty() {
                    return Ok((None, None));
                }
                if !spend(&mut self.controls, 64) {
                    return Err(NetError::Busy);
                }
                let wire = serde_json::to_string(&Out::Unsubscribe { narrator_ids: &ids })
                    .map_err(|_| NetError::Protocol)?;
                inbox.purge(&ids);
                for id in ids {
                    self.active.remove(&id);
                }
                // An already dispatched DB catch-up is not cancelled by an unsubscribe on A/B.
                // Keep its slot until its original ACK, or close this transport at its deadline.
                Ok((Some(wire), None))
            }
        }
    }
}

// Transport knows only enough of the two envelopes to route ACKs and enforce subscriptions.
// The sync adapter owns authoritative projection, stream resets, revisions and gap recovery.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    narrator_id: Option<&'a str>,
    project_id: Option<&'a str>,
    request_id: Option<&'a str>,
    subscription_request_id: Option<&'a str>,
    code: Option<&'a str>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ListItem<'a> {
    narrator_id: &'a str,
    status: &'a str,
    #[serde(borrow, skip_serializing_if = "Option::is_none")]
    substatus: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_started_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_background_task_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_background_work_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_background_service_count: Option<u64>,
}
#[derive(Deserialize)]
struct ListSnapshot<'a> {
    #[serde(borrow)]
    items: Vec<ListItem<'a>>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolStatus<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    narrator_id: &'a str,
    tool_use_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(skip_serializing)]
    parent_tool_use_id: Option<&'a str>,
}
impl Book {
    fn incoming(&mut self, msg: &str, inbox: &Inbox) -> WsResult<bool> {
        super::http::json_budget(msg.as_bytes())?;
        let e: Envelope<'_> = serde_json::from_str(msg).map_err(|_| NetError::Protocol)?;
        match e.kind {
            "ping" => return Ok(true),
            "error" => {
                return Err(if e.code == Some("NARRATOR_SUBSCRIPTION_LIMIT_EXCEEDED") {
                    NetError::Limit
                } else {
                    NetError::Protocol
                })
            }
            "human_attention_changed"
            | "chat:unread_changed"
            | "notification_center_changed"
            | "knowledge:review_inbox_changed" => {
                // These are invalidations only. Never forward arbitrary global event bodies.
                let hint = serde_json::json!({"type": e.kind}).to_string();
                inbox.push(None, hint.as_bytes())?;
                return Ok(false);
            }
            "project_access_changed" => {
                let id = e
                    .project_id
                    .filter(|v| valid_id(v))
                    .ok_or(NetError::Protocol)?;
                // We do not know which subscriptions the project contains. Fail closed for all;
                // no further private frames are accepted before authorization is re-established.
                for sub in self.active.values_mut() {
                    sub.quarantined = true;
                }
                inbox.purge_data();
                let hint = serde_json::json!({"type":e.kind,"projectId":id}).to_string();
                inbox.push(None, hint.as_bytes())?;
                return Ok(false);
            }
            "narrator_access_changed" => {
                let id = e
                    .narrator_id
                    .filter(|v| valid_id(v))
                    .ok_or(NetError::Protocol)?;
                if let Some(sub) = self.active.get_mut(id) {
                    sub.quarantined = true;
                }
                inbox.purge(&[id.into()]);
                let hint = serde_json::json!({"type":e.kind,"narratorId":id}).to_string();
                inbox.push(None, hint.as_bytes())?;
                return Ok(false);
            }
            "list_state_snapshot" => {
                let list: ListSnapshot<'_> =
                    serde_json::from_str(msg).map_err(|_| NetError::Protocol)?;
                if list.items.len() > BATCH_LIMIT {
                    return Err(NetError::Limit);
                }
                // Split the snapshot: a later unsubscribe or denial can purge just that ID.
                for item in list.items.iter().filter(|i| {
                    self.active
                        .get(i.narrator_id)
                        .is_some_and(|s| !s.quarantined)
                }) {
                    let one = serde_json::json!({"type":"list_state_snapshot", "items":[item]})
                        .to_string();
                    inbox.push(Some(item.narrator_id), one.as_bytes())?;
                }
                return Ok(false);
            }
            _ => {}
        }
        let Some(id) = e.narrator_id else {
            return Ok(false);
        };
        let completion = matches!(
            e.kind,
            "sync_ok" | "full_reload" | "catch_up" | "subscribe_denied"
        );
        // A/B use a different field for positive responses and per-request denials.
        // A missing ID is only an unsolicited invalidation, never a catch-up ACK.
        let tag = if e.kind == "subscribe_denied" {
            e.request_id
        } else {
            e.subscription_request_id
        };
        if completion {
            if let Some(r) = tag.filter(|r| self.pending.get(*r).is_some_and(|(n, _)| n == id)) {
                self.pending.remove(r);
            }
        }
        let Some(sub) = self.active.get(id) else {
            return Ok(false);
        };
        let scoped_reply =
            completion || matches!(e.kind, "streaming_snapshot" | "activity_snapshot");
        if scoped_reply && tag.is_some_and(|r| r != sub.request.as_str()) {
            return Ok(false);
        }
        if matches!(
            e.kind,
            "sync_ok" | "catch_up" | "activity_snapshot" | "streaming_snapshot"
        ) && tag.is_none()
        {
            return Ok(false);
        }
        if e.kind == "subscribe_denied" {
            self.active.remove(id);
            inbox.purge(&[id.into()]);
            let mut hint = serde_json::json!({"type":"subscribe_denied", "narratorId":id});
            if let Some(r) = e.request_id {
                hint["requestId"] = r.into();
            }
            inbox.push(None, hint.to_string().as_bytes())?;
            return Ok(false);
        }
        if sub.quarantined {
            return Ok(false);
        }
        let status = matches!(
            e.kind,
            "status_change"
                | "substatus_change"
                | "activity_snapshot"
                | "title_updated"
                | "background_task_count_changed"
        );
        if matches!(e.kind, "tool_started" | "tool_executing" | "tool_completed") {
            // A delayed full-tier frame can race the B downgrade. It has the same type but
            // may contain raw inputs, output or metadata; only deliver bounded scalar status.
            let t: ToolStatus<'_> = serde_json::from_str(msg).map_err(|_| NetError::Protocol)?;
            if t.tool_use_id.len() > 128
                || t.tool_name.is_some_and(|s| s.len() > 128)
                || t.status.is_some_and(|s| s.len() > 64)
            {
                return Err(NetError::Limit);
            }
            if t.parent_tool_use_id.is_none() {
                inbox.push(
                    Some(id),
                    &serde_json::to_vec(&t).map_err(|_| NetError::Protocol)?,
                )?;
            }
            return Ok(false);
        }
        let body = matches!(
            e.kind,
            "message"
                | "user_message"
                | "message_updated"
                | "messages_deleted"
                | "message_upserted"
                | "stream_event"
                | "streaming_snapshot"
                | "streaming_reset"
                | "streaming_identity"
                | "block_opened"
                | "block_delta"
                | "catch_up"
                | "sync_ok"
                | "full_reload"
                | "tool_use_discarded"
                | "subagent_conclusion_updated"
        );
        if status || (matches!(sub.tier, Tier::Hot(_)) && body) {
            inbox.push(Some(id), msg.as_bytes())?;
        } else if matches!(sub.tier, Tier::Hot(_)) {
            // Unknown updates can change the cached window (COW, compact, etc.). Discard
            // their payload but let sync mark a gap; a silent drop could claim false freshness.
            let hint = serde_json::json!({"type":"full_reload","narratorId":id}).to_string();
            inbox.push(Some(id), hint.as_bytes())?;
        }
        Ok(false)
    }
}

struct End {
    error: NetError,
    backoff: Option<NetError>,
}
impl End {
    fn quiet(error: NetError) -> Self {
        Self {
            error,
            backoff: None,
        }
    }
}
impl From<NetError> for End {
    fn from(error: NetError) -> Self {
        let backoff = matches!(
            error,
            NetError::Timeout | NetError::Offline | NetError::ServiceUnavailable
        )
        .then_some(error);
        Self { error, backoff }
    }
}
fn peer_end(code: u16, reason: &str) -> End {
    match code {
        4001 => End {
            error: NetError::RequiresProbe,
            backoff: Some(NetError::RequiresProbe),
        },
        1013 => End {
            error: NetError::Busy,
            backoff: Some(NetError::ServiceUnavailable),
        },
        1009 => End::quiet(NetError::Limit),
        1000 if reason == "heartbeat timeout" => NetError::Timeout.into(),
        1000 | 1005 => End::quiet(NetError::Offline),
        1001 | 1012 | 1014 => NetError::ServiceUnavailable.into(),
        _ => End::quiet(NetError::Protocol),
    }
}
fn spawn<S, F>(
    mut wire: WebSocketStream<S>,
    life: Lifetime,
    notice: impl Fn() -> bool + Send + Sync + 'static,
    finished: F,
) -> NarratorSocket
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: FnOnce(Option<NetError>) + Send + 'static,
{
    let inbox = Arc::<Inbox>::default();
    let stop = Lifetime::new();
    let (tx, mut rx) = mpsc::channel(4);
    let (mail, scope, cancel) = (inbox.clone(), life.clone(), stop.clone());
    let owner = tokio::spawn(async move {
        let end = tokio::select! { biased;
            _ = scope.cancelled() => End::quiet(NetError::Cancelled),
            _ = cancel.cancelled() => End::quiet(NetError::Cancelled),
            e = drive(&mut wire, &mut rx, &mail) => e,
        };
        drop(wire);
        mail.finish(end.error);
        finished(end.backoff);
    });
    NarratorSocket {
        life,
        stop,
        commands: tx,
        inbox,
        owner: Some(owner),
        activity_verified: false,
        probe_notice: Box::new(notice),
    }
}
async fn drive<S: AsyncRead + AsyncWrite + Unpin>(
    wire: &mut WebSocketStream<S>,
    rx: &mut mpsc::Receiver<(Command, OwnerReply)>,
    inbox: &Inbox,
) -> End {
    let mut book = Book::default();
    let mut heartbeat = Instant::now() + HEARTBEAT_TIMEOUT;
    let mut peer_controls = VecDeque::new();
    loop {
        let deadline = book
            .pending
            .values()
            .map(|(_, d)| *d)
            .fold(heartbeat, Instant::min);
        if Instant::now() >= deadline {
            return NetError::Timeout.into();
        }
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return NetError::Timeout.into(),
            cmd = rx.recv() => {
                let Some((cmd, reply)) = cmd else { return End::quiet(NetError::Cancelled) };
                if reply.is_closed() { continue; }
                let (out, request) = match book.plan(cmd, inbox) { Ok(p) => p, Err(e) => { let _ = reply.send(Err(e)); continue; } };
                if let Some(out) = out {
                    if let Err(e) = send(wire, Message::text(out)).await { let _ = reply.send(Err(e)); return e.into(); }
                }
                let _ = reply.send(Ok(request));
            }
            msg = wire.next() => {
                let msg = match msg { Some(Ok(m)) => m, Some(Err(e)) => return wire_error(e).into(), None => return NetError::Offline.into() };
                if let Some((code, reason)) = msg.as_close() { return peer_end(code.into(), reason); }
                if msg.is_ping() || msg.is_pong() {
                    if !spend(&mut peer_controls, 8) { return End::quiet(NetError::Limit); }
                    if msg.is_ping() { // The codec enqueues exactly one matching RFC pong.
                        if let Err(e) = write_result(wire.flush()).await { return e.into(); }
                    }
                    continue;
                }
                let Some(text) = msg.as_text() else { return End::quiet(NetError::Protocol) };
                match book.incoming(text, inbox) {
                    Ok(true) => {
                        if !spend(&mut peer_controls, 8) { return End::quiet(NetError::Limit); }
                        heartbeat = Instant::now() + HEARTBEAT_TIMEOUT;
                        if let Err(e) = send(wire, Message::text(r#"{"type":"pong"}"#)).await { return e.into(); }
                    }, Ok(false) => {}, Err(e) => return e.into(),
                }
            }
        }
    }
}
async fn write_result(f: impl std::future::Future<Output = Result<(), WireError>>) -> WsResult<()> {
    tokio::time::timeout(WRITE_TIMEOUT, f)
        .await
        .map_err(|_| NetError::Timeout)?
        .map_err(wire_error)
}
async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    wire: &mut WebSocketStream<S>,
    msg: Message,
) -> WsResult<()> {
    write_result(wire.send(msg)).await
}

#[cfg(test)]
#[path = "ws_tests.rs"]
mod tests;
