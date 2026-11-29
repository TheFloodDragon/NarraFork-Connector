use super::*;
use crate::wire::{Event, LiveItem};
use serde::{Deserialize, Serialize};

const QUEUE_BYTES: usize = 2 * 1024 * 1024;
const MAX_LIVE: usize = 256;
const MAX_OVERLAY_ROWS: usize = 512;

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct SocketScope(u64);
/// Only flows from an already-authorized REST window. The transport constructs its own
/// audited subscribe frame; there is deliberately no arbitrary message sender.
pub struct Subscription {
    pub narrator_id: String,
    pub request_id: String,
    pub kind: InterestKind,
    pub version: Option<u64>,
    cursor: Option<Cursor>,
}
impl Subscription {
    pub fn parent_last_message_id(&self) -> Option<&str> {
        self.cursor.as_ref()?.parent_last_message_id.as_deref()
    }
    pub fn child_anchors(&self) -> impl Iterator<Item = (&str, Option<&str>, Option<&str>)> {
        self.cursor
            .iter()
            .flat_map(|c| c.child_anchors.iter())
            .map(|a| {
                (
                    a.parent_tool_use_id.as_str(),
                    a.narrator_id.as_deref(),
                    a.last_message_id.as_deref(),
                )
            })
    }
}
pub(super) struct Sub {
    pub(super) request: String,
    pub(super) kind: InterestKind,
    pub(super) issued: i64,
    pub(super) acked: bool,
}
#[derive(Default)]
pub(super) struct Live {
    items: Vec<LiveCell>,
}
struct LiveCell {
    stream: String,
    block: Option<String>,
    value: Atom,
    revision: Option<u64>,
    offset: u64,
    last: Option<[u8; 32]>,
}
impl Live {
    pub(super) fn clear(&mut self) {
        self.items.clear()
    }
}
#[derive(Clone, Serialize)]
pub struct StreamView {
    pub stream: String,
    pub block: ReaderBlock,
}
#[derive(Deserialize)]
struct Route {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "requestId", default)]
    request: Option<String>,
}

impl Session {
    pub fn open_socket(&mut self) -> Result<SocketScope, SyncError> {
        if self.frozen || !self.online {
            return Err(SyncError::Offline);
        }
        if self.socket.is_some() {
            return Err(SyncError::Busy);
        }
        let id = serial()?;
        self.socket = Some(id);
        Ok(SocketScope(id))
    }
    fn check_socket(&self, socket: &SocketScope) -> Result<(), SyncError> {
        if self.frozen || !self.online || self.socket != Some(socket.0) {
            Err(SyncError::Stale)
        } else {
            Ok(())
        }
    }
    pub fn socket_lost(&mut self, socket: &SocketScope) -> Result<(), SyncError> {
        self.check_socket(socket)?;
        self.socket = None;
        self.ws_queue.clear();
        self.ws_bytes = 0;
        for o in self.objects.values_mut() {
            o.sub = None;
            o.live.clear();
            for p in o.pages.values_mut() {
                p.overlay = None;
            }
        }
        self.mark_all_gaps();
        Ok(())
    }
    pub fn subscribe(
        &mut self,
        socket: &SocketScope,
        p: &Pane,
        kind: InterestKind,
        now: i64,
    ) -> Result<Subscription, SyncError> {
        self.check_socket(socket)?;
        self.check_pane(p)?;
        self.tick(now)?;
        if self
            .view(p, PageKey::Tail, now, true)?
            .confirmed_at
            .is_none()
        {
            return Err(SyncError::NeedsRefresh);
        }
        if self.unsupported {
            return Err(SyncError::Unsupported);
        }
        let o = &self.objects[&p.narrator];
        if o.denied {
            return Err(SyncError::Denied);
        }
        if o.unsupported
            || o.protocol.is_none()
            || kind == InterestKind::Activity && o.protocol != Some(Protocol::Blocks)
        {
            return Err(SyncError::Unsupported);
        }
        let Some(tail) = o.pages.get(&PageKey::Tail) else {
            return Err(SyncError::NeedsRefresh);
        };
        if tail.confirmed > now || now - tail.confirmed >= self.lease {
            return Err(SyncError::Expired);
        }
        if o.sub.as_ref().is_some_and(|s| s.kind == kind) {
            return Err(SyncError::Busy);
        }
        if kind == InterestKind::Messages
            && self
                .objects
                .values()
                .filter(|o| {
                    o.sub
                        .as_ref()
                        .is_some_and(|s| s.kind == InterestKind::Messages && !s.acked)
                })
                .count()
                >= 2
        {
            return Err(SyncError::Busy);
        }
        let id = format!("sync-{}", serial()?);
        let res = Subscription {
            narrator_id: p.narrator.clone(),
            request_id: id.clone(),
            kind,
            version: (kind == InterestKind::Messages).then_some(tail.page.version),
            cursor: if kind == InterestKind::Messages {
                tail.page.cursor.clone()
            } else {
                None
            },
        };
        let o = self.objects.get_mut(&p.narrator).ok_or(SyncError::Stale)?;
        o.sub = Some(Sub {
            request: id,
            kind,
            issued: now,
            acked: false,
        });
        o.live.clear();
        Ok(res)
    }
    pub fn associate_request_id(
        &mut self,
        socket: &SocketScope,
        sub: &mut Subscription,
        net_id: &str,
    ) -> Result<(), SyncError> {
        self.check_socket(socket)?;
        if !valid_id(net_id) {
            return Err(SyncError::Invalid);
        }
        if self.objects.iter().any(|(id, o)| {
            id != &sub.narrator_id && o.sub.as_ref().is_some_and(|s| s.request == net_id)
        }) {
            return Err(SyncError::Invalid);
        }
        let pending = self
            .objects
            .get_mut(&sub.narrator_id)
            .and_then(|o| o.sub.as_mut())
            .filter(|s| s.request == sub.request_id && !s.acked)
            .ok_or(SyncError::Stale)?;
        pending.request = net_id.to_owned();
        sub.request_id = net_id.to_owned();
        Ok(())
    }
    pub fn unsubscribe(&mut self, socket: &SocketScope, p: &Pane) -> Result<(), SyncError> {
        self.check_socket(socket)?;
        self.check_pane(p)?;
        if let Some(o) = self.objects.get_mut(&p.narrator) {
            o.sub = None;
            o.live.clear();
            if let Some(t) = o.pages.get_mut(&PageKey::Tail) {
                t.overlay = None;
            }
        }
        Ok(())
    }
    /// Optional batch input; privacy events bypass normal work and are never delayed by a full queue.
    pub fn enqueue(&mut self, s: &SocketScope, body: &[u8], now: i64) -> Result<(), SyncError> {
        self.check_socket(s)?;
        if body.len() > QUEUE_BYTES {
            self.socket_lost(s)?;
            return Err(SyncError::BackPressure);
        }
        let route = match serde_json::from_slice::<Route>(body) {
            Ok(r) => r,
            Err(_) => {
                self.lock(now)?;
                return Err(SyncError::Locked);
            }
        };
        if matches!(
            route.kind.as_str(),
            "subscribe_denied" | "narrator_access_changed" | "project_access_changed"
        ) {
            return self.ingest(s, body, now);
        }
        if self.ws_queue.len() >= 256 || self.ws_bytes.saturating_add(body.len()) > QUEUE_BYTES {
            self.socket_lost(s)?;
            return Err(SyncError::BackPressure);
        }
        self.ws_bytes += body.len();
        self.ws_queue.push_back(body.to_vec());
        Ok(())
    }
    pub fn drain_one(&mut self, s: &SocketScope, now: i64) -> Result<bool, SyncError> {
        self.check_socket(s)?;
        let Some(buf) = self.ws_queue.pop_front() else {
            return Ok(false);
        };
        self.ws_bytes -= buf.len();
        self.ingest(s, &buf, now)?;
        Ok(true)
    }
    /// Conservative single-connection recovery. Only REST can replace a durable window or clear a gap.
    pub fn ingest(&mut self, s: &SocketScope, body: &[u8], now: i64) -> Result<(), SyncError> {
        self.check_socket(s)?;
        self.tick(now)?;
        if body.len() > QUEUE_BYTES {
            self.socket_lost(s)?;
            return Err(SyncError::BackPressure);
        }
        let r = match serde_json::from_slice::<Route>(body) {
            Ok(r) => r,
            Err(_) => {
                self.lock(now)?;
                return Err(SyncError::Locked);
            }
        };
        let n = match wire::target(body) {
            Ok(v) => v,
            Err(_) => {
                self.lock(now)?;
                return Err(SyncError::Locked);
            }
        };
        if r.kind == "project_access_changed"
            || matches!(
                r.kind.as_str(),
                "narrator_access_changed" | "subscribe_denied"
            ) && n.is_none()
        {
            self.lock(now)?;
            return Err(SyncError::Locked);
        }
        if let Some(n) = n.as_deref() {
            if r.kind == "narrator_access_changed" || r.kind == "subscribe_denied" {
                if r.kind == "subscribe_denied"
                    && r.request.is_some()
                    && self
                        .objects
                        .get(n)
                        .and_then(|o| o.sub.as_ref())
                        .map(|s| s.request.as_str())
                        != r.request.as_deref()
                {
                    return Err(SyncError::Stale);
                }
                self.deny(n, now)?;
                return Err(SyncError::Denied);
            }
        }
        let Some(n) = n else {
            if matches!(r.kind.as_str(), "ping" | "pong" | "human_attention_changed") {
                return Ok(());
            }
            let limited = matches!(
                wire::decode_frame(Protocol::Blocks, "connection", &[], body),
                Ok(Event::Limit { .. })
            );
            if limited {
                for o in self.objects.values_mut() {
                    o.sub = None;
                    o.live.clear();
                }
                self.mark_all_gaps();
                return Err(SyncError::RateLimited);
            }
            self.mark_all_gaps();
            return Err(SyncError::NeedsRefresh);
        };
        let (proto, children, sub) = match self.objects.get(&n) {
            Some(o) if !o.denied && !o.unsupported => (
                o.protocol.ok_or(SyncError::Unsupported)?,
                &o.children,
                o.sub.as_ref().ok_or(SyncError::Stale)?,
            ),
            _ => return Err(SyncError::Stale),
        };
        let event = match wire::decode_frame(proto, &n, children, body) {
            Ok(ev) => ev,
            Err(_) => {
                self.gap(&n, PageKey::Tail);
                return Err(SyncError::NeedsRefresh);
            }
        };
        let expected = sub.request.clone();
        let kind = sub.kind;
        let acked = sub.acked;
        let mismatch = match &event {
            Event::CatchUp { request, .. }
            | Event::SyncOk { request, .. }
            | Event::Activity { request } => request != &expected,
            Event::Snapshot {
                request: Some(q), ..
            }
            | Event::FullReload { request: Some(q) }
            | Event::Denied { request: Some(q) } => q != &expected,
            _ => false,
        };
        if mismatch {
            self.gap(&n, PageKey::Tail);
            return Err(SyncError::Stale);
        }
        match event {
            Event::Denied { .. } | Event::AccessChanged => {
                self.deny(&n, now)?;
                Err(SyncError::Denied)
            }
            Event::Limit { max } => {
                let _server_limit = max;
                self.objects.get_mut(&n).unwrap().sub = None;
                self.gap(&n, PageKey::Tail);
                Err(SyncError::RateLimited)
            }
            Event::Activity { .. } if kind == InterestKind::Activity => {
                self.objects
                    .get_mut(&n)
                    .unwrap()
                    .sub
                    .as_mut()
                    .unwrap()
                    .acked = true;
                Ok(())
            }
            Event::SyncOk { version, .. } if kind == InterestKind::Messages => {
                let o = self.objects.get_mut(&n).unwrap();
                o.sub.as_mut().unwrap().acked = true;
                if o.pages
                    .get(&PageKey::Tail)
                    .is_none_or(|p| p.page.version != version || p.gap)
                {
                    self.gap(&n, PageKey::Tail);
                }
                Ok(())
            }
            Event::CatchUp {
                rows,
                cursor,
                version,
                ..
            } if kind == InterestKind::Messages => {
                if acked {
                    self.gap(&n, PageKey::Tail);
                    return Err(SyncError::NeedsRefresh);
                }
                let o = self.objects.get_mut(&n).unwrap();
                o.sub.as_mut().unwrap().acked = true;
                if o.pages
                    .get(&PageKey::Tail)
                    .is_none_or(|p| version < p.page.version)
                {
                    self.gap(&n, PageKey::Tail);
                    return Err(SyncError::NeedsRefresh);
                }
                self.apply_rows(&n, rows, false, Some((cursor, version)))
            }
            Event::Upsert { rows, edited } if kind == InterestKind::Messages && acked => {
                self.apply_rows(&n, rows, edited, None)
            }
            Event::Snapshot { items, .. } if kind == InterestKind::Messages && acked => {
                let o = self.objects.get_mut(&n).unwrap();
                if items.len() > MAX_LIVE {
                    o.live.clear();
                    self.gap(&n, PageKey::Tail);
                    return Err(SyncError::BackPressure);
                }
                o.live.items = items
                    .into_iter()
                    .map(
                        |LiveItem {
                             stream,
                             block,
                             content,
                         }| {
                            let offset = match &content {
                                Atom::Text(text) => text.encode_utf16().count() as u64,
                                _ => 0,
                            };
                            LiveCell {
                                stream,
                                block,
                                value: content,
                                offset,
                                revision: None,
                                last: None,
                            }
                        },
                    )
                    .collect();
                self.touch();
                Ok(())
            }
            Event::Open { stream, block } if kind == InterestKind::Messages && acked => {
                let o = self.objects.get_mut(&n).unwrap();
                if o.live.items.len() >= MAX_LIVE
                    || o.live
                        .items
                        .iter()
                        .any(|i| i.stream == stream && i.block.as_deref() == Some(&block))
                {
                    o.live.clear();
                    self.gap(&n, PageKey::Tail);
                    return Err(SyncError::NeedsRefresh);
                }
                o.live.items.push(LiveCell {
                    stream,
                    block: Some(block),
                    value: Atom::Text(String::new()),
                    offset: 0,
                    revision: None,
                    last: None,
                });
                self.touch();
                Ok(())
            }
            Event::Delta {
                stream,
                block,
                text,
                revision,
                offset,
            } if kind == InterestKind::Messages && acked => {
                use sha2::{Digest, Sha256};
                let o = self.objects.get_mut(&n).unwrap();
                let total: usize = o
                    .live
                    .items
                    .iter()
                    .filter_map(|x| {
                        if let Atom::Text(t) = &x.value {
                            Some(t.len())
                        } else {
                            None
                        }
                    })
                    .sum();
                let result = o
                    .live
                    .items
                    .iter_mut()
                    .find(|x| x.stream == stream && x.block.as_deref() == Some(&block))
                    .is_some_and(|cell| {
                        let digest: [u8; 32] = Sha256::digest(text.as_bytes()).into();
                        if total.saturating_add(text.len()) > QUEUE_BYTES
                            || offset.is_some_and(|v| v != cell.offset)
                            || revision
                                .zip(cell.revision)
                                .is_some_and(|(a, b)| a != b.saturating_add(1))
                            || offset.is_none() && revision.is_none() && cell.last == Some(digest)
                        {
                            return false;
                        }
                        if let Atom::Text(s) = &mut cell.value {
                            s.push_str(&text);
                            let Ok(filtered) = wire::live_text(s) else {
                                return false;
                            };
                            cell.value = filtered;
                            cell.offset = cell
                                .offset
                                .saturating_add(text.encode_utf16().count() as u64);
                            cell.revision = revision;
                            cell.last = Some(digest);
                            true
                        } else {
                            false
                        }
                    });
                if !result {
                    o.live.clear();
                    self.gap(&n, PageKey::Tail);
                    return Err(SyncError::NeedsRefresh);
                }
                self.touch();
                Ok(())
            }
            Event::Reset { stream } if acked => {
                self.objects
                    .get_mut(&n)
                    .unwrap()
                    .live
                    .items
                    .retain(|c| c.stream != stream);
                self.touch();
                Ok(())
            }
            Event::Discard { stream, tools } if acked => {
                self.objects.get_mut(&n).unwrap().live.items.retain(|c| {
                    c.stream != stream || !c.block.as_ref().is_some_and(|b| tools.contains(b))
                });
                self.touch();
                Ok(())
            }
            _ => {
                if let Some(o) = self.objects.get_mut(&n) {
                    o.live.clear();
                }
                self.gap(&n, PageKey::Tail);
                Err(SyncError::NeedsRefresh)
            }
        }
    }
    fn apply_rows(
        &mut self,
        n: &str,
        rows: Vec<Row>,
        edited: bool,
        coordinate: Option<(Cursor, u64)>,
    ) -> Result<(), SyncError> {
        let mut affected = BTreeSet::new();
        affected.insert(PageKey::Tail);
        let o = self.objects.get_mut(n).ok_or(SyncError::Stale)?;
        if !o.pages.contains_key(&PageKey::Tail) {
            self.gap(n, PageKey::Tail);
            return Err(SyncError::NeedsRefresh);
        }
        for (k, p) in &o.pages {
            if *k != PageKey::Tail
                && rows.iter().any(|r| {
                    p.page
                        .rows
                        .iter()
                        .any(|old| old.stream == r.stream && old.id == r.id)
                })
            {
                affected.insert(*k);
            }
        }
        let tail = o.pages.get_mut(&PageKey::Tail).unwrap();
        let mut overlay = tail.overlay.clone().unwrap_or_else(|| tail.page.clone());
        let mut questionable = edited;
        for row in rows {
            if let Some(index) = overlay
                .rows
                .iter()
                .position(|r| r.stream == row.stream && r.id == row.id)
            {
                let prev = &overlay.rows[index];
                if row.seq != prev.seq
                    || row.blocks.iter().any(|b| {
                        b.id.is_some()
                            && prev
                                .blocks
                                .iter()
                                .any(|old| old.id == b.id && old.revision > b.revision)
                    })
                {
                    questionable = true;
                    continue;
                }
                // Replace the entire ordered block list: absent old blocks are deletions.
                overlay.rows[index] = row;
                questionable = true;
            } else {
                if row.stream == n
                    && row.parent.is_none()
                    && overlay.max_seq.is_some_and(|last| row.seq <= last)
                {
                    questionable = true;
                    continue;
                }
                if row.stream == n && row.parent.is_none() {
                    overlay.min_seq.get_or_insert(row.seq);
                    overlay.max_seq = Some(row.seq);
                }
                if overlay.rows.len() >= MAX_OVERLAY_ROWS {
                    self.gap(n, PageKey::Tail);
                    return Err(SyncError::BackPressure);
                }
                overlay.rows.push(row);
            }
        }
        if let Some((cursor, version)) = coordinate {
            overlay.cursor = Some(cursor);
            overlay.version = version;
        }
        let bytes = overlay
            .rows
            .iter()
            .flat_map(|r| &r.blocks)
            .flat_map(|b| &b.content)
            .fold(0usize, |sum, a| {
                sum.saturating_add(if let Atom::Text(s) = a { s.len() } else { 0 })
            });
        if bytes > MAX_HISTORY_BYTES {
            self.gap(n, PageKey::Tail);
            return Err(SyncError::BackPressure);
        }
        tail.overlay = Some(overlay);
        // No WS event proves the whole REST range (including edits/COW) or its current ACL.
        for key in affected {
            self.gap(n, key);
        }
        if questionable {
            Err(SyncError::NeedsRefresh)
        } else {
            Ok(())
        }
    }
    pub fn stream_view(&mut self, p: &Pane, now: i64) -> Result<Vec<StreamView>, SyncError> {
        self.check_pane(p)?;
        self.time(now)?;
        if self.frozen || !self.online {
            return Ok(vec![]);
        }
        let authorized = self.view(p, PageKey::Tail, now, true)?;
        if !matches!(
            authorized.status,
            ReaderStatus::Syncing | ReaderStatus::Online
        ) {
            return Ok(vec![]);
        }
        let o = &self.objects[&p.narrator];
        if o.sub
            .as_ref()
            .is_none_or(|s| !s.acked || s.kind != InterestKind::Messages)
        {
            return Ok(vec![]);
        }
        Ok(o.live
            .items
            .iter()
            .map(|c| StreamView {
                stream: c.stream.clone(),
                block: match &c.value {
                    Atom::Text(s) => ReaderBlock::Text { text: s.clone() },
                    Atom::Tool => ReaderBlock::Tool,
                    Atom::Unknown => ReaderBlock::Unknown,
                },
            })
            .collect())
    }
}
