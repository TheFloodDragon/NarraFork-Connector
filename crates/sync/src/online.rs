//! Ephemeral native-only references from a successfully authorized HTTP window.
//! Call `capture` only *after* `Session::finish_read` succeeds, using that request's
//! narrator, page key, limit and canonical verified mount. This is not an ACL or a
//! download grant: the service must recheck access before consuming/downloading.
//! Never feed offline/cache/WS/preview bodies here. Clear on lock, logout, account
//! or document-generation changes, and forget an object when its access is lost.
//! Nothing in this module changes the reader projection or enters its cache.

use crate::{model::WindowPage, wire, Identity, PageKey, Protocol, Role, SyncError};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const TTL: Duration = Duration::from_secs(120);
const MAX_REFERENCES: usize = 256;
const MAX_PER_PAGE: usize = 64;
// Empty, consumed and expired windows retain a bounded replay marker, not a body.
const MAX_WINDOWS: usize = 256;
const MAX_HANDLE: u64 = (1 << 53) - 1;
const MAX_TEXT: usize = 64 * 1024;

/// The only share-related data that may cross into a reader view. No URL or label.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareReferenceView {
    pub handle: u64,
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
}

/// One consumed literal path segment. Never serialize, log or cache this value.
pub struct ShareId(Zeroizing<String>);
impl ShareId {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}
impl fmt::Debug for ShareId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShareId([REDACTED])")
    }
}

struct Reference {
    view: ShareReferenceView,
    id: ShareId,
}
struct Window {
    key: PageKey,
    fingerprint: [u8; 32],
    expires: Instant,
    references: Vec<Reference>,
}

/// Belongs to exactly one native identity/generation; never clone or persist it.
/// Handles are CSPRNG-generated JS-safe integers, scoped to this instance's map.
/// They are lookup hints, not transferable download capabilities.
pub struct ShareReferences {
    identity: Identity,
    windows: BTreeMap<String, Window>,
    last_now: Option<Instant>,
}
impl ShareReferences {
    pub fn new(identity: Identity) -> Self {
        Self {
            identity,
            windows: BTreeMap::new(),
            last_now: None,
        }
    }

    /// Replace this narrator's current window, atomically and only after the
    /// entire wire document validates. Replaying the same window neither renews
    /// its deadline nor recreates consumed references. An invalid replacement
    /// revokes that narrator's previous references instead of leaving stale ones.
    pub fn capture(
        &mut self,
        narrator: &str,
        key: PageKey,
        limit: u8,
        mount: &str,
        body: &[u8],
        now: Instant,
    ) -> Result<(), SyncError> {
        self.advance(now)?;
        let checked = (|| {
            let page = wire::decode_page(narrator, key, limit, body).map_err(wire_error)?;
            let mount = Mount::parse(mount).ok_or(SyncError::Invalid)?;
            Ok::<_, SyncError>((page, mount))
        })();
        let (page, mount) = match checked {
            Ok(value) => value,
            Err(error) => {
                self.forget(narrator);
                return Err(error);
            }
        };
        let mut hash = Sha256::new();
        hash.update(mount.absolute.as_bytes());
        hash.update([0]);
        hash.update(body);
        let fingerprint: [u8; 32] = hash.finalize().into();
        if let Some(old) = self.windows.get(narrator) {
            if old.key == key && old.fingerprint == fingerprint {
                return if now >= old.expires {
                    Err(SyncError::Expired)
                } else {
                    Ok(())
                };
            }
        }
        self.forget(narrator);
        if self.windows.len() >= MAX_WINDOWS {
            return Err(SyncError::BackPressure);
        }
        // decode_page has already bounded bytes/nodes/depth, rejected duplicate
        // members (even in ignored data), and verified all row/block ownership.
        // This temporary tree is never retained, formatted or serialized by us.
        let document: Value = serde_json::from_slice(body).map_err(|_| SyncError::Invalid)?;
        let candidates = extract(&page, &document, &mount);
        let live: usize = self.windows.values().map(|w| w.references.len()).sum();
        if live + candidates.len() > MAX_REFERENCES {
            return Err(SyncError::BackPressure);
        }
        let expires = now.checked_add(TTL).ok_or(SyncError::Exhausted)?;
        let mut references = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let handle = self.handle(&references)?;
            references.push(Reference {
                view: ShareReferenceView {
                    handle,
                    message_id: candidate.message.to_owned(),
                    block_id: candidate.block.map(str::to_owned),
                },
                id: ShareId(Zeroizing::new(candidate.id.to_owned())),
            });
        }
        self.windows.insert(
            narrator.to_owned(),
            Window {
                key,
                fingerprint,
                expires,
                references,
            },
        );
        Ok(())
    }

    /// Only the current page and supplied visible message rows may expose hints.
    /// Duplicate rows/calls do not duplicate references or extend their lifetime.
    pub fn project(
        &mut self,
        narrator: &str,
        key: PageKey,
        visible_message_ids: &[&str],
        now: Instant,
    ) -> Vec<ShareReferenceView> {
        if self.advance(now).is_err() {
            return Vec::new();
        }
        self.windows
            .get(narrator)
            .filter(|w| w.key == key)
            .map_or_else(Vec::new, |w| {
                w.references
                    .iter()
                    .filter(|r| visible_message_ids.contains(&r.view.message_id.as_str()))
                    .map(|r| r.view.clone())
                    .collect()
            })
    }

    /// Consume once. Denied means wrong identity/epoch; Stale means an unknown,
    /// consumed, replaced or foreign-object/instance handle; Expired means the
    /// window deadline elapsed (or the supplied monotonic clock regressed).
    pub fn take(
        &mut self,
        identity: &Identity,
        narrator: &str,
        handle: u64,
        now: Instant,
    ) -> Result<ShareId, SyncError> {
        self.advance(now)?;
        if identity != &self.identity {
            return Err(SyncError::Denied);
        }
        if !crate::model::valid_id(narrator) || !(1..=MAX_HANDLE).contains(&handle) {
            return Err(SyncError::Invalid);
        }
        let window = self.windows.get_mut(narrator).ok_or(SyncError::Stale)?;
        if now >= window.expires {
            return Err(SyncError::Expired);
        }
        let index = window
            .references
            .iter()
            .position(|r| r.view.handle == handle)
            .ok_or(SyncError::Stale)?;
        Ok(window.references.remove(index).id)
    }

    pub fn clear(&mut self) {
        self.windows.clear();
    }

    pub fn forget(&mut self, narrator: &str) {
        self.windows.remove(narrator);
    }

    fn advance(&mut self, now: Instant) -> Result<(), SyncError> {
        if self.last_now.is_some_and(|last| now < last) {
            self.clear();
            return Err(SyncError::Expired);
        }
        self.last_now = Some(now);
        for window in self.windows.values_mut() {
            if now >= window.expires {
                window.references.clear();
            }
        }
        Ok(())
    }

    fn handle(&self, pending: &[Reference]) -> Result<u64, SyncError> {
        for _ in 0..16 {
            let mut bytes = [0; 8];
            getrandom::getrandom(&mut bytes).map_err(|_| SyncError::Exhausted)?;
            let handle = u64::from_le_bytes(bytes) & MAX_HANDLE;
            if handle != 0
                && !pending.iter().any(|r| r.view.handle == handle)
                && !self
                    .windows
                    .values()
                    .any(|w| w.references.iter().any(|r| r.view.handle == handle))
            {
                return Ok(handle);
            }
        }
        Err(SyncError::Exhausted)
    }
}

fn wire_error(error: wire::WireError) -> SyncError {
    match error {
        wire::WireError::Malformed => SyncError::Invalid,
        wire::WireError::TooLarge => SyncError::BackPressure,
        wire::WireError::Scope => SyncError::Denied,
        wire::WireError::Unsupported => SyncError::Unsupported,
        wire::WireError::NeedsRefresh => SyncError::NeedsRefresh,
    }
}

// The service supplies Endpoint::canonical(); do not normalize an untrusted URL
// or resolve it against a document, origin, child mount or relative URL base.
struct Mount<'a> {
    absolute: &'a str,
    root: &'a str,
}
impl<'a> Mount<'a> {
    fn parse(absolute: &'a str) -> Option<Self> {
        if absolute.len() > 2048
            || !absolute.is_ascii()
            || !absolute.ends_with('/')
            || absolute
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            || absolute.contains(['?', '#', '%', '\\', '@'])
        {
            return None;
        }
        let rest = absolute
            .strip_prefix("https://")
            .or_else(|| absolute.strip_prefix("http://"))?;
        let slash = rest.find('/')?;
        let (authority, root) = rest.split_at(slash);
        let port = if let Some(ip) = authority.strip_prefix('[') {
            let (ip, suffix) = ip.split_once(']')?;
            ip.parse::<std::net::Ipv6Addr>().ok()?;
            if suffix.is_empty() {
                None
            } else {
                Some(suffix.strip_prefix(':')?)
            }
        } else {
            let (host, port) = authority
                .split_once(':')
                .map_or((authority, None), |(h, p)| (h, Some(p)));
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
            {
                return None;
            }
            port
        };
        if port.is_some_and(|p| {
            p.is_empty()
                || p.starts_with('0')
                || !p.bytes().all(|b| b.is_ascii_digit())
                || p.parse::<u16>().ok().is_none_or(|n| n == 0)
        }) {
            return None;
        }
        let path = root.strip_prefix('/')?.strip_suffix('/').unwrap_or("");
        if !path.is_empty()
            && path.split('/').any(|s| {
                s.is_empty()
                    || matches!(s, "." | "..")
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
            })
        {
            return None;
        }
        // In particular, a double slash is not the mount root.
        if root.contains("//") {
            return None;
        }
        Some(Self { absolute, root })
    }

    fn share<'s>(&self, token: &'s str) -> Option<&'s str> {
        let relative = if let Some(relative) = token.strip_prefix(self.absolute) {
            relative
        } else if token.starts_with("/api/shares/") {
            // ShareFile emits this API-relative resource even on a mounted
            // server. Keep only its ID; the native caller joins it to the
            // selected mount, never to the URL origin's root.
            &token[1..]
        } else if token.starts_with('/') {
            token.strip_prefix(self.root)?
        } else {
            token
        };
        let id = relative.strip_prefix("api/shares/")?;
        ((1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)))
        .then_some(id)
    }
}

struct Candidate<'a> {
    message: &'a str,
    block: Option<&'a str>,
    id: &'a str,
}
struct Scan<'a, 'm> {
    mount: &'m Mount<'m>,
    candidates: Vec<Candidate<'a>>,
}
impl<'a> Scan<'a, '_> {
    fn text(&mut self, text: &'a str, message: &'a str, block: Option<&'a str>) {
        if text.len() > MAX_TEXT
            || text.chars().any(|c| {
                (c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
                    || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        {
            return;
        }
        let mut rest = text;
        while self.candidates.len() < MAX_PER_PAGE {
            rest = rest.trim_start_matches(char::is_whitespace);
            if rest.is_empty() {
                break;
            }
            let (token, end) = wrapped(rest).unwrap_or_else(|| {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                (&rest[..end], end)
            });
            self.url(token, message, block);
            rest = &rest[end..];
        }
    }

    fn url(&mut self, token: &'a str, message: &'a str, block: Option<&'a str>) {
        if self.candidates.len() >= MAX_PER_PAGE {
            return;
        }
        if let Some(id) = self.mount.share(token) {
            if !self
                .candidates
                .iter()
                .any(|c| c.message == message && c.block == block && c.id == id)
            {
                self.candidates.push(Candidate { message, block, id });
            }
        }
    }

    fn tool_output(&mut self, output: &'a Value, message: &'a str, block: Option<&'a str>) {
        // narrator-messages enrichToolUseBlocks copies the tool call's outputJson
        // here. ShareFile returns output text plus metadata.downloadUrl. These
        // are the only object fields inspected; never recurse into tool inputs,
        // prompts, previewUrl, other metadata, or a guessed toolOutputs schema.
        match output {
            Value::String(s) => self.text(s, message, block),
            Value::Object(_) => {
                if let Some(s) = output["output"].as_str() {
                    self.text(s, message, block);
                }
                if let Some(url) = output["metadata"]["downloadUrl"].as_str() {
                    // A URL field must be a single complete literal resource,
                    // not prose containing a recoverable valid substring.
                    self.url(url, message, block);
                }
            }
            _ => (),
        }
    }

    fn parts(
        &mut self,
        parts: &'a [Value],
        message: &'a str,
        block: Option<&'a str>,
        text: bool,
        tool_output: bool,
    ) {
        for part in parts {
            match part["type"].as_str() {
                Some("text") if text && plain_text(part) => {
                    if let Some(s) = part["text"].as_str() {
                        self.text(s, message, block);
                    }
                }
                Some("tool_use") if tool_output => {
                    self.tool_output(&part["outputJson"], message, block);
                }
                Some("tool_result") => match &part["content"] {
                    Value::String(s) => self.text(s, message, block),
                    Value::Array(items) if items.len() <= 256 => {
                        for item in items {
                            if item["type"] == "text" && plain_text(item) {
                                if let Some(s) = item["text"].as_str() {
                                    self.text(s, message, block);
                                }
                            }
                        }
                    }
                    _ => (),
                },
                _ => (), // Never descend into inputs, prompts or unknown shapes.
            }
        }
    }
}

fn extract<'a>(page: &'a WindowPage, document: &'a Value, mount: &Mount<'_>) -> Vec<Candidate<'a>> {
    let Some(messages) = document["messages"].as_array() else {
        return Vec::new();
    };
    let mut scan = Scan {
        mount,
        candidates: Vec::new(),
    };
    for row in &page.rows {
        if row.stream != page.narrator || row.parent.is_some() {
            continue;
        }
        let Some(message) = messages
            .iter()
            .find(|v| v["id"].as_str() == Some(row.id.as_str()))
        else {
            continue;
        };
        if !ordinary(message, row.role) {
            continue;
        }
        match page.protocol {
            Protocol::Tree => {
                if let Some(parts) = message["contentJson"].as_array() {
                    scan.parts(parts, &row.id, None, user_text(parts, row.role), true);
                }
            }
            Protocol::Blocks => {
                let Some(blocks) = document["blocks"].as_array() else {
                    continue;
                };
                // Follow only the decoded envelope's complete, verified binding.
                for own in &row.blocks {
                    let Some(id) = own.id.as_deref() else {
                        continue;
                    };
                    let Some(block) = blocks.iter().find(|b| b["id"].as_str() == Some(id)) else {
                        continue;
                    };
                    let Some(parts) = block["elements"].as_array() else {
                        continue;
                    };
                    match (block["kind"].as_str(), row.role) {
                        (Some("tool"), _) => scan.parts(parts, &row.id, Some(id), false, true),
                        (Some("output"), Role::Assistant) | (Some("input"), Role::User)
                            if block["subtype"].is_null() =>
                        {
                            scan.parts(parts, &row.id, Some(id), user_text(parts, row.role), false);
                        }
                        _ => (),
                    }
                }
            }
        }
    }
    scan.candidates
}

// Match ordinary message/text provenance without opening the offline projection.
fn ordinary(message: &Value, role: Role) -> bool {
    matches!(role, Role::User | Role::Assistant)
        && match message.get("origin") {
            None | Some(Value::Null) => true,
            Some(origin) => matches!(
                (role, origin.as_str()),
                (Role::User, Some("user")) | (Role::Assistant, Some("assistant"))
            ),
        }
        && [
            "commandText",
            "command",
            "inputDocument",
            "approval",
            "form",
            "reasoning",
            "thinking",
        ]
        .iter()
        .all(|k| message[*k].is_null())
}
fn user_text(parts: &[Value], role: Role) -> bool {
    role != Role::User
        || parts.iter().all(|p| {
            matches!(
                p["type"].as_str(),
                Some(
                    "text"
                        | "image"
                        | "text_file"
                        | "file_reference"
                        | "audio"
                        | "video"
                        | "file"
                        | "tool_result"
                )
            )
        })
}
fn plain_text(part: &Value) -> bool {
    part.as_object().is_some_and(|m| {
        m.keys().all(|k| {
            matches!(
                k.as_str(),
                "type"
                    | "text"
                    | "id"
                    | "outputIndex"
                    | "completed"
                    | "revision"
                    | "textOffset"
                    | "citations"
                    | "fileReferenceContext"
            )
        })
    })
}

// Only whole whitespace-delimited tokens or unambiguous complete wrappers are
// eligible. Do not search for a matching substring inside some other URL. Bare
// trailing punctuation is deliberately not stripped: it may be part of a path.
fn wrapped(text: &str) -> Option<(&str, usize)> {
    let (start, close) = match text.as_bytes().first()? {
        b'[' => {
            let label = text.find("](")?;
            if label > 1024 || text[1..label].contains(['[', ']', '\\', '\r', '\n']) {
                return None;
            }
            (label + 2, ')')
        }
        b'<' => (1, '>'),
        b'(' => (1, ')'),
        b'\'' => (1, '\''),
        b'"' => (1, '"'),
        b'`' => (1, '`'),
        _ => return None,
    };
    let end = start + text[start..].find(close)?;
    let after = &text[end + 1..];
    let after = after.trim_start_matches(['.', ',', ';', '!']);
    if !after.is_empty() && !after.starts_with(char::is_whitespace) {
        return None;
    }
    let token = &text[start..end];
    let token = if text.starts_with('[') && token.starts_with('<') {
        token.strip_prefix('<')?.strip_suffix('>')?
    } else {
        token
    };
    Some((token, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Atom, ReaderRow};
    use serde_json::json;

    const MOUNT: &str = "https://fixture.invalid/base/";
    const SHARE: &str = "synthetic_share-1";
    fn identity() -> Identity {
        Identity::new("server", "user", 1).unwrap()
    }
    fn text(s: &str) -> Value {
        json!({"type":"text", "text":s})
    }
    fn row(id: &str, seq: i64, content: Value) -> Value {
        json!({"id":id,"narratorId":"n1","seq":seq,"role":"assistant","contentJson":content})
    }
    fn tree(messages: Vec<Value>) -> Value {
        json!({"messages":messages,"messageVersion":1,"minSeq":messages.first().map(|m| &m["seq"]),
            "maxSeq":messages.last().map(|m| &m["seq"]),"hasPrev":false,"hasNext":false})
    }
    fn single(s: &str) -> Value {
        tree(vec![row("m1", 1, json!([text(s)]))])
    }
    fn raw(v: &Value) -> Vec<u8> {
        serde_json::to_vec(v).expect("synthetic fixture")
    }
    fn capture(refs: &mut ShareReferences, v: &Value, now: Instant) -> Result<(), SyncError> {
        refs.capture("n1", PageKey::Tail, 40, MOUNT, &raw(v), now)
    }
    fn views(refs: &mut ShareReferences, now: Instant) -> Vec<ShareReferenceView> {
        refs.project("n1", PageKey::Tail, &["m1", "m2"], now)
    }
    fn block(id: &str, message: &str, ordinal: usize, kind: &str, elements: Value) -> Value {
        json!({"id":id,"messageId":message,"ordinal":ordinal,"kind":kind,"subtype":null,
            "phase":"done","revision":0,"wireId":null,"attemptId":null,"hasOriginal":false,"elements":elements})
    }
    fn blocks() -> Value {
        json!({"protocol":2,"messageVersion":1,"minSeq":1,"maxSeq":1,"hasPrev":false,"hasNext":false,
            "messages":[{"id":"m1","narratorId":"n1","seq":1,"role":"assistant","parentMessageId":null,"blockIds":["b1","b2"]}],
            "blocks":[block("b2", "m1", 1, "tool", json!([
                {"type":"tool_use","input":{"url":format!("{MOUNT}api/shares/input-only")}},
                {"type":"tool_result","content":[text("api/shares/result-only")]}])),
                block("b1", "m1", 0, "output", json!([text(&format!("[file name]({MOUNT}api/shares/{SHARE})"))]))]})
    }

    fn share_file_output() -> Value {
        json!({
            "output": format!("File shared: synthetic.txt\nDownload link: /api/shares/{SHARE}\nPreview link: /api/shares/{SHARE}/preview\n"),
            "metadata": {
                "downloadUrl": format!("/api/shares/{SHARE}"),
                "previewUrl": format!("/api/shares/{SHARE}/preview"),
                "otherUrl": "/api/shares/metadata-only"
            }
        })
    }

    fn enriched_page(protocol: Protocol, output: Value) -> Value {
        let part = json!({
            "type": "tool_use", "id": "share-tool", "name": "ShareFile",
            "input": {"url": format!("{MOUNT}api/shares/input-only")},
            "inputJson": {"outputJson": {"output": "/api/shares/input-json-only"}},
            "prompt": "/api/shares/prompt-only",
            "toolOutputs": {"output": "/api/shares/tool-outputs-only"},
            "outputJson": output
        });
        match protocol {
            Protocol::Tree => tree(vec![row("m1", 1, json!([part]))]),
            Protocol::Blocks => json!({
                "protocol": 2, "messageVersion": 1, "minSeq": 1, "maxSeq": 1,
                "hasPrev": false, "hasNext": false,
                "messages": [{"id":"m1", "narratorId":"n1", "seq":1, "role":"assistant",
                    "parentMessageId":null, "blockIds":["share-block"]}],
                "blocks": [block("share-block", "m1", 0, "tool", json!([part]))]
            }),
        }
    }

    #[test]
    fn enriched_share_file_outputs_use_only_fixed_output_fields_and_selected_mount() {
        let now = Instant::now();
        for protocol in [Protocol::Tree, Protocol::Blocks] {
            for output in [
                share_file_output(),
                json!(format!(
                    "File shared.\nDownload link: /api/shares/{SHARE}\n"
                )),
                json!({"output": format!("Download link: /api/shares/{SHARE}")}),
                json!({"metadata": {"downloadUrl": format!("/api/shares/{SHARE}")}}),
            ] {
                let doc = enriched_page(protocol, output);
                let mut refs = ShareReferences::new(identity());
                capture(&mut refs, &doc, now).unwrap();
                let projected = views(&mut refs, now);
                // output and metadata.downloadUrl name the same resource once;
                // input, inputJson, prompts and other metadata are not sources.
                assert_eq!(projected.len(), 1);
                assert!(projected[0].message_id == "m1");
                assert!(
                    projected[0].block_id.as_deref()
                        == (protocol == Protocol::Blocks).then_some("share-block")
                );
                let view = serde_json::to_string(&projected).unwrap();
                assert!(!view.contains(SHARE) && !view.contains("api/shares/"));
                let id = refs
                    .take(&identity(), "n1", projected[0].handle, now)
                    .unwrap();
                assert!(id.as_str() == SHARE);
                // The result has no origin-root URL to accidentally navigate to.
                let download = format!("{MOUNT}api/shares/{}", id.as_str());
                assert!(download == format!("https://fixture.invalid/base/api/shares/{SHARE}"));
                let decoded = wire::decode_page("n1", PageKey::Tail, 40, &raw(&doc)).unwrap();
                assert!(decoded
                    .rows
                    .iter()
                    .flat_map(|r| &r.blocks)
                    .flat_map(|b| &b.content)
                    .all(|a| matches!(a, Atom::Tool)));
                let cache = serde_json::to_string(&decoded).unwrap();
                assert!(!cache.contains(SHARE) && !cache.contains("api/shares/"));
            }
        }
    }

    #[test]
    fn enriched_outputs_never_recurse_or_recover_preview_or_foreign_urls() {
        let now = Instant::now();
        let mut rejected = vec![
            Value::Null,
            json!([{"output":"/api/shares/array-only"}]),
            json!({"output": {"text":"/api/shares/nested-output"},
                "input": {"url":"/api/shares/nested-input"},
                "inputJson": {"output":"/api/shares/nested-input-json"},
                "prompt":"/api/shares/nested-prompt",
                "downloadUrl":"/api/shares/wrong-level",
                "toolOutputs": {"output":"/api/shares/guessed-output"},
                "metadata": {"previewUrl":"/api/shares/preview-field-only",
                    "otherUrl":"/api/shares/other-metadata", "nested": {"downloadUrl":"/api/shares/nested-metadata"}}}),
            json!({"metadata": {"downloadUrl":"see /api/shares/not-a-url-field"}}),
            json!({"metadata": {"downloadUrl":"https://other.invalid/\n/api/shares/not-a-url-field"}}),
        ];
        for url in [
            "/api/shares/id/preview",
            "/api/shares/id/preview.pdf",
            "/api/shares/id?download=1",
            "/api/shares/id#fragment",
            "/api/shares/id?",
            "/api/shares/id#",
            "/other/api/shares/id",
            "https://fixture.invalid/other/api/shares/id",
            "https://fixture.invalid/api/shares/id",
            "https://other.invalid/base/api/shares/id",
        ] {
            rejected.push(json!({"output": format!("Download link: {url}\n"),
                "metadata": {"downloadUrl":url, "previewUrl":"/api/shares/id/preview"}}));
        }
        for protocol in [Protocol::Tree, Protocol::Blocks] {
            for output in &rejected {
                let mut refs = ShareReferences::new(identity());
                capture(&mut refs, &enriched_page(protocol, output.clone()), now).unwrap();
                assert!(views(&mut refs, now).is_empty());
            }
        }
        // Blocks must actually be the verified tool kind, not an input/prompt
        // block or a guessed output-shaped object in an unrelated block family.
        for kind in ["input", "output", "context", "reasoning"] {
            let mut doc = enriched_page(Protocol::Blocks, share_file_output());
            doc["blocks"][0]["kind"] = kind.into();
            let mut refs = ShareReferences::new(identity());
            capture(&mut refs, &doc, now).unwrap();
            assert!(views(&mut refs, now).is_empty());
        }
    }

    #[test]
    fn tree_tool_results_and_safe_projection_do_not_expose_payloads() {
        let now = Instant::now();
        let mut refs = ShareReferences::new(identity());
        let doc = tree(vec![
            row(
                "m1",
                1,
                json!([text(&format!("[untrusted label]({MOUNT}api/shares/{SHARE})")),
                {"type":"tool_result","content":"<api/shares/result-only>"},
                {"type":"tool_use","input":{"url":"api/shares/input-only"}}]),
            ),
            row("m2", 2, json!([text("/base/api/shares/second")])),
        ]);
        capture(&mut refs, &doc, now).unwrap();
        let projected = refs.project("n1", PageKey::Tail, &["m1", "m1"], now);
        assert_eq!(projected.len(), 2);
        let serialized = serde_json::to_value(&projected).unwrap();
        assert!(serialized
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.as_object().unwrap().len() == 2
                && v["messageId"] == "m1"
                && v["handle"]
                    .as_u64()
                    .is_some_and(|h| (1..=MAX_HANDLE).contains(&h))));
        let serialized = serialized.to_string();
        assert!(![MOUNT, SHARE, "untrusted", "input-only", "result-only"]
            .iter()
            .any(|s| serialized.contains(s)));
        assert!(refs
            .project("n1", PageKey::Before(2), &["m1"], now)
            .is_empty());
        assert!(refs.project("n2", PageKey::Tail, &["m1"], now).is_empty());
        assert!(refs.project("n1", PageKey::Tail, &[], now).is_empty());
        let id = refs
            .take(&identity(), "n1", projected[0].handle, now)
            .unwrap();
        assert!(id.as_str() == SHARE);
        assert_eq!(format!("{id:?}"), "ShareId([REDACTED])");
    }

    #[test]
    fn blocks_follow_verified_bindings_not_delivery_order() {
        let now = Instant::now();
        let mut refs = ShareReferences::new(identity());
        capture(&mut refs, &blocks(), now).unwrap();
        let projected = views(&mut refs, now);
        assert_eq!(projected.len(), 2);
        assert!(projected[0].block_id.as_deref() == Some("b1"));
        assert!(projected[1].block_id.as_deref() == Some("b2"));
        let serialized = serde_json::to_value(&projected).unwrap();
        assert_eq!(serialized[1]["blockId"], "b2");
        assert!(
            refs.take(&identity(), "n1", projected[1].handle, now)
                .unwrap()
                .as_str()
                == "result-only"
        );
        for mutation in 0..5 {
            let mut bad = blocks();
            match mutation {
                0 => bad["blocks"][0]["messageId"] = "foreign".into(),
                1 => bad["blocks"][0]["narratorId"] = "n2".into(),
                2 => bad["blocks"][0]["ordinal"] = 0.into(),
                3 => bad["messages"][0]["blockIds"] = json!(["b1", "b1"]),
                _ => bad["blocks"].as_array_mut().unwrap().push(block(
                    "extra",
                    "m1",
                    2,
                    "tool",
                    json!([]),
                )),
            }
            assert!(capture(&mut refs, &bad, now).is_err());
            assert!(views(&mut refs, now).is_empty());
        }
    }

    #[test]
    fn only_literal_closed_share_urls_and_unambiguous_tokens_are_accepted() {
        let mount = Mount::parse(MOUNT).unwrap();
        for valid in [
            format!("{MOUNT}api/shares/{SHARE}"),
            format!("/base/api/shares/{SHARE}"),
            format!("api/shares/{SHARE}"),
            format!("/api/shares/{SHARE}"),
        ] {
            assert!(mount.share(&valid) == Some(SHARE));
            for wrapped in [
                valid.clone(),
                format!("[file name]({valid})."),
                format!("<{valid}>"),
                format!("`{valid}`"),
                format!("({valid})"),
            ] {
                let now = Instant::now();
                let mut refs = ShareReferences::new(identity());
                capture(&mut refs, &single(&wrapped), now).unwrap();
                assert_eq!(views(&mut refs, now).len(), 1);
            }
        }
        for invalid in [
            format!("{MOUNT}api/shares/{SHARE}/preview"),
            format!("{MOUNT}api/shares/{SHARE}/preview.pdf"),
            format!("{MOUNT}api/shares/{SHARE}?download=1"),
            format!("{MOUNT}api/shares/{SHARE}#preview"),
            format!("{MOUNT}api/shares/{SHARE}?"),
            format!("{MOUNT}api/shares/{SHARE}#"),
            format!("{MOUNT}api/shares/id.pdf"),
            format!("{MOUNT}api/shares/%69d"),
            format!("{MOUNT}api/shares/id%2fpreview"),
            format!("{MOUNT}api/shares/.."),
            format!("{MOUNT}api/shares/{}", "a".repeat(129)),
            "https://other.invalid/base/api/shares/id".into(),
            "http://fixture.invalid/base/api/shares/id".into(),
            "https://fixture.invalid:444/base/api/shares/id".into(),
            "https://fixture.invalid/base-other/api/shares/id".into(),
            "https://fixture.invalid/base/../base/api/shares/id".into(),
            "https://fixture.invalid/base//api/shares/id".into(),
            "https://fixture.invalid@other.invalid/base/api/shares/id".into(),
            "https://fixture.invalid.evil/base/api/shares/id".into(),
            "https://fixture.invalid/api/shares/id".into(),
            "/api/shares/id/preview".into(),
            "/api/shares/id?download=1".into(),
            "/api/shares/id#preview".into(),
            "/api/shares/id?".into(),
            "/api/shares/id#".into(),
            "/api/shares/%69d".into(),
            "/api/shares/..".into(),
            "//api/shares/id".into(),
            "/other/api/shares/id".into(),
            "//fixture.invalid/base/api/shares/id".into(),
            "./api/shares/id".into(),
            "api/shares/id/".into(),
            "api/shares/id\\preview".into(),
            "api/shares/".into(),
            format!("https://other.invalid/?next={MOUNT}api/shares/{SHARE}"),
            format!("https://other.invalid/({MOUNT}api/shares/{SHARE})"),
            format!("prefix{MOUNT}api/shares/{SHARE}"),
            format!("prefix(api/shares/{SHARE})"),
            format!("[label]({MOUNT}api/shares/{SHARE})/preview"),
            format!("<{MOUNT}api/shares/{SHARE}>?q=1"),
            format!("[label]({MOUNT}api/shares/{SHARE}?q=x)"),
        ] {
            let now = Instant::now();
            let mut refs = ShareReferences::new(identity());
            capture(&mut refs, &single(&invalid), now).unwrap();
            assert!(views(&mut refs, now).is_empty());
        }
        for mount in ["https://fixture.invalid/", "http://[::1]:1234/nf/"] {
            assert!(
                Mount::parse(mount)
                    .unwrap()
                    .share(&format!("{mount}api/shares/id"))
                    == Some("id")
            );
        }
    }

    #[test]
    fn identity_epoch_instance_object_and_window_must_match() {
        let now = Instant::now();
        let mut refs = ShareReferences::new(identity());
        let doc = single("api/shares/id");
        capture(&mut refs, &doc, now).unwrap();
        let handle = views(&mut refs, now)[0].handle;
        for other in [
            Identity::new("server", "other", 1).unwrap(),
            Identity::new("server", "user", 2).unwrap(),
            Identity::new("other", "user", 1).unwrap(),
        ] {
            assert!(matches!(
                refs.take(&other, "n1", handle, now),
                Err(SyncError::Denied)
            ));
        }
        assert!(matches!(
            refs.take(&identity(), "n2", handle, now),
            Err(SyncError::Stale)
        ));
        let mut other = ShareReferences::new(identity());
        capture(&mut other, &doc, now).unwrap();
        assert!(matches!(
            other.take(&identity(), "n1", handle, now),
            Err(SyncError::Stale)
        ));
        let mut previous = doc.clone();
        previous["hasNext"] = true.into();
        refs.capture("n1", PageKey::Before(2), 40, MOUNT, &raw(&previous), now)
            .unwrap();
        assert!(views(&mut refs, now).is_empty());
        assert!(matches!(
            refs.take(&identity(), "n1", handle, now),
            Err(SyncError::Stale)
        ));
        let replacement = refs.project("n1", PageKey::Before(2), &["m1"], now);
        assert_eq!(replacement.len(), 1);
        refs.forget("n1");
        assert!(matches!(
            refs.take(&identity(), "n1", replacement[0].handle, now),
            Err(SyncError::Stale)
        ));
        capture(&mut refs, &doc, now).unwrap();
        refs.clear();
        assert!(views(&mut refs, now).is_empty());
    }

    #[test]
    fn consume_expiry_and_repeated_capture_do_not_renew_or_resurrect() {
        let now = Instant::now();
        let mut refs = ShareReferences::new(identity());
        let doc = single("api/shares/one api/shares/two api/shares/one");
        capture(&mut refs, &doc, now).unwrap();
        let initial = views(&mut refs, now);
        assert_eq!(initial.len(), 2);
        capture(&mut refs, &doc, now + Duration::from_secs(100)).unwrap();
        assert_eq!(views(&mut refs, now + Duration::from_secs(100)), initial);
        refs.take(
            &identity(),
            "n1",
            initial[0].handle,
            now + Duration::from_secs(100),
        )
        .unwrap();
        assert!(matches!(
            refs.take(
                &identity(),
                "n1",
                initial[0].handle,
                now + Duration::from_secs(100)
            ),
            Err(SyncError::Stale)
        ));
        capture(&mut refs, &doc, now + Duration::from_secs(110)).unwrap();
        assert_eq!(views(&mut refs, now + Duration::from_secs(119)).len(), 1);
        assert!(matches!(
            refs.take(&identity(), "n1", initial[1].handle, now + TTL),
            Err(SyncError::Expired)
        ));
        assert!(refs.windows["n1"].references.is_empty());
        assert!(matches!(
            capture(&mut refs, &doc, now + TTL),
            Err(SyncError::Expired)
        ));
        assert!(views(&mut refs, now + TTL).is_empty());
        assert!(matches!(
            capture(&mut refs, &doc, now),
            Err(SyncError::Expired)
        ));
        assert!(refs.windows.is_empty());
    }

    #[test]
    fn malformed_mixed_preview_and_foreign_pages_are_all_or_nothing() {
        let now = Instant::now();
        let mut refs = ShareReferences::new(identity());
        for case in 0..9 {
            capture(&mut refs, &single("api/shares/old"), now).unwrap();
            let mut bad = single("api/shares/new");
            match case {
                0 => {
                    bad.as_object_mut().unwrap().remove("minSeq");
                }
                1 => bad["hasNext"] = true.into(),
                2 => bad["messages"][0]["narratorId"] = "foreign".into(),
                3 => {
                    bad["messages"][0]["children"] =
                        json!([row("child", 2, json!([text("api/shares/child")]))])
                }
                4 => bad["protocol"] = 2.into(),
                5 => bad["blocks"] = json!([]),
                6 => bad["topLevel"] = json!([]),
                7 => bad["messages"]
                    .as_array_mut()
                    .unwrap()
                    .push(row("m1", 1, json!([]))),
                _ => bad["maxSeq"] = 999.into(),
            }
            assert!(capture(&mut refs, &bad, now).is_err());
            assert!(views(&mut refs, now).is_empty());
        }
        let duplicate = raw(&single("api/shares/id"));
        let duplicate = String::from_utf8(duplicate).unwrap().replacen(
            "\"hasPrev\":false",
            "\"hasPrev\":false,\"hasPrev\":false",
            1,
        );
        assert!(refs
            .capture("n1", PageKey::Tail, 40, MOUNT, duplicate.as_bytes(), now)
            .is_err());
    }

    #[test]
    fn prompts_inputs_unknown_shapes_and_flat_fallback_are_not_scanned() {
        let now = Instant::now();
        for content in [
            json!([{"type":"tool_use","input":{"text":"api/shares/secret"}}]),
            json!([{"type":"thinking","text":"api/shares/secret"}]),
            json!([{"type":"text","text":"api/shares/secret","input":{"value":1}}]),
            json!([{"type":"tool_result","content":{"nested":{"text":"api/shares/secret"}}}]),
            json!([{"type":"tool_result","content":[{"type":"tool_use","input":{"text":"api/shares/secret"}}]}]),
            json!([]),
        ] {
            let mut doc = tree(vec![row("m1", 1, content)]);
            doc["messages"][0]["contentText"] = "api/shares/secret".into();
            doc["systemPrompt"] = "api/shares/secret".into();
            let mut refs = ShareReferences::new(identity());
            capture(&mut refs, &doc, now).unwrap();
            assert!(views(&mut refs, now).is_empty());
        }
        for key in ["role", "origin", "commandText", "thinking"] {
            let mut doc = single("api/shares/secret");
            doc["messages"][0][key] = "system".into();
            let mut refs = ShareReferences::new(identity());
            capture(&mut refs, &doc, now).unwrap();
            assert!(views(&mut refs, now).is_empty());
        }
    }

    #[test]
    fn reference_and_empty_window_metadata_budgets_are_bounded() {
        let now = Instant::now();
        let mut refs = ShareReferences::new(identity());
        let many = (0..80)
            .map(|i| format!("api/shares/id-{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        for n in 0..4 {
            let narrator = format!("n{n}");
            let mut doc = single(&many);
            doc["messages"][0]["narratorId"] = narrator.clone().into();
            refs.capture(&narrator, PageKey::Tail, 40, MOUNT, &raw(&doc), now)
                .unwrap();
            assert_eq!(
                refs.project(&narrator, PageKey::Tail, &["m1"], now).len(),
                MAX_PER_PAGE
            );
        }
        let mut extra = single("api/shares/extra");
        extra["messages"][0]["narratorId"] = "extra".into();
        assert!(matches!(
            refs.capture("extra", PageKey::Tail, 40, MOUNT, &raw(&extra), now),
            Err(SyncError::BackPressure)
        ));
        assert_eq!(
            refs.windows
                .values()
                .map(|w| w.references.len())
                .sum::<usize>(),
            MAX_REFERENCES
        );
        refs.clear();
        for n in 0..MAX_WINDOWS {
            refs.capture(
                &format!("n{n}"),
                PageKey::Tail,
                40,
                MOUNT,
                &raw(&tree(vec![])),
                now,
            )
            .unwrap();
        }
        assert!(matches!(
            refs.capture("extra", PageKey::Tail, 40, MOUNT, &raw(&tree(vec![])), now),
            Err(SyncError::BackPressure)
        ));
        assert_eq!(refs.windows.len(), MAX_WINDOWS);
    }

    #[test]
    fn online_extraction_does_not_change_the_reader_or_serialize_share_ids() {
        let now = Instant::now();
        for doc in [
            single(&format!("[download]({MOUNT}api/shares/{SHARE})")),
            single(&format!("{MOUNT}api/shares/{SHARE}")),
            single(&format!("/base/api/shares/{SHARE}")),
            single(&format!("api/shares/{SHARE}")),
            single(&format!("/api/shares/{SHARE}")),
            blocks(),
            enriched_page(Protocol::Tree, share_file_output()),
            enriched_page(Protocol::Blocks, share_file_output()),
        ] {
            let bytes = raw(&doc);
            let before = wire::decode_page("n1", PageKey::Tail, 40, &bytes).unwrap();
            let mut refs = ShareReferences::new(identity());
            capture(&mut refs, &doc, now).unwrap();
            assert!(!views(&mut refs, now).is_empty());
            let after = wire::decode_page("n1", PageKey::Tail, 40, &bytes).unwrap();
            assert!(before == after);
            assert!(after
                .rows
                .iter()
                .flat_map(|r| &r.blocks)
                .flat_map(|b| &b.content)
                .all(|a| !matches!(a, Atom::Text(_))));
            let view =
                serde_json::to_string(&after.rows.iter().map(ReaderRow::from).collect::<Vec<_>>())
                    .unwrap();
            let cache = serde_json::to_string(&after).unwrap();
            assert!(!view.contains(SHARE) && !cache.contains(SHARE));
        }
    }
}
