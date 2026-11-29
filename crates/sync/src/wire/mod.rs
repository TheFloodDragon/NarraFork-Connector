//! Inbound data only. Nothing here grants access, advances the confirmed window,
//! logs network bytes, or preserves the original JSON. The caller supplies the
//! verified identity/generation, request/response correlation and transport policy.
mod frames;
mod json;
mod projection;
mod rows;
#[cfg(test)]
mod tests;

use crate::model::{valid_id, Atom, Cursor, PageKey, Protocol, Row, WindowPage};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WireError {
    Malformed,
    TooLarge,
    Scope,
    Unsupported,
    NeedsRefresh,
}
type Result<T> = std::result::Result<T, WireError>;

/// Independent proof for *this* verified identity and connection generation. A
/// cursor, activity, nested row, or subagent event is not a source of these grants.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct ChildGrant {
    pub parent: String,
    pub tool: String,
    pub child: String,
}

pub(crate) struct LiveItem {
    pub stream: String,
    pub block: Option<String>,
    pub content: Atom,
}
pub(crate) enum Event {
    CatchUp {
        request: String,
        rows: Vec<Row>,
        cursor: Cursor,
        version: u64,
    },
    Upsert {
        rows: Vec<Row>,
        edited: bool,
    },
    SyncOk {
        request: String,
        version: u64,
    },
    FullReload {
        request: Option<String>,
    },
    Activity {
        request: String,
    },
    Snapshot {
        request: Option<String>,
        items: Vec<LiveItem>,
    },
    Open {
        stream: String,
        block: String,
    },
    Delta {
        stream: String,
        block: String,
        text: String,
        revision: Option<u64>,
        offset: Option<u64>,
    },
    Reset {
        stream: String,
    },
    Discard {
        stream: String,
        tools: Vec<String>,
    },
    Denied {
        request: Option<String>,
    },
    Limit {
        max: u64,
    },
    AccessChanged,
    NeedsRefresh,
}

const MAX_SAFE: u64 = 9_007_199_254_740_991;
const MAX_CHILDREN: usize = 32;
fn uint(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|n| *n <= MAX_SAFE)
        .ok_or(WireError::Malformed)
}
fn array<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
    v.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or(WireError::Malformed)
}
fn ident(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| valid_id(s))
        .ok_or(WireError::Malformed)
}
fn id<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    ident(&v[k])
}
fn optional_id<'a>(v: &'a Value, k: &str) -> Result<Option<&'a str>> {
    v.get(k).map(ident).transpose()
}
fn nullable_id<'a>(v: &'a Value, k: &str) -> Result<Option<&'a str>> {
    v.get(k).filter(|x| !x.is_null()).map(ident).transpose()
}
fn has_any(v: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|k| v.get(*k).is_some())
}
fn checked_size(actual: usize, max: usize) -> Result<()> {
    if actual > max {
        Err(WireError::TooLarge)
    } else {
        Ok(())
    }
}

struct Scope<'a> {
    root: &'a str,
    grants: &'a [ChildGrant],
}
impl<'a> Scope<'a> {
    fn new(root: &'a str, grants: &'a [ChildGrant]) -> Result<Self> {
        if !valid_id(root) {
            return Err(WireError::Scope);
        }
        checked_size(grants.len(), MAX_CHILDREN)?;
        let mut keys = HashSet::new();
        for g in grants {
            if !valid_id(&g.parent)
                || !valid_id(&g.tool)
                || !valid_id(&g.child)
                || !keys.insert((&g.parent, &g.tool))
            {
                return Err(WireError::Scope);
            }
        }
        Ok(Self { root, grants })
    }
    fn child(&self, parent: &str, tool: &str, declared: Option<&str>) -> Result<&'a str> {
        self.grants
            .iter()
            .find(|g| g.parent == parent && g.tool == tool && declared.is_none_or(|d| g.child == d))
            .map(|g| g.child.as_str())
            .ok_or(WireError::Scope)
    }
    fn live(&self, v: &Value) -> Result<&'a str> {
        if optional_id(v, "narratorId")?.is_some_and(|n| n != self.root)
            || has_any(v, &["childNarratorId", "parentNarratorId"])
        {
            return Err(WireError::Scope);
        }
        let child = optional_id(v, "subagentNarratorId")?;
        let a = optional_id(v, "subagentToolUseId")?;
        let b = optional_id(v, "parentToolUseId")?;
        if a.is_some() && b.is_some() && a != b {
            return Err(WireError::Scope);
        }
        match a.or(b) {
            Some(tool) => self.child(self.root, tool, child),
            None if child.is_none()
                && !matches!(v.get("isSubagent"), Some(x) if x.as_bool() != Some(false)) =>
            {
                Ok(self.root)
            }
            None => Err(WireError::Scope),
        }
    }
}

pub(crate) fn decode_page(
    narrator: &str,
    key: PageKey,
    limit: u8,
    body: &[u8],
) -> Result<WindowPage> {
    decode_page_with_children(narrator, key, limit, &[], body)
}

pub(crate) fn decode_page_with_children(
    narrator: &str,
    key: PageKey,
    limit: u8,
    children: &[ChildGrant],
    body: &[u8],
) -> Result<WindowPage> {
    let scope = Scope::new(narrator, children)?;
    if !(1..=100).contains(&limit)
        || key
            .before_seq()
            .is_some_and(|s| s < 0 || s as u64 > MAX_SAFE)
    {
        return Err(WireError::Malformed);
    }
    let v = json::parse(body, json::PAGE_BYTES)?;
    if has_any(
        &v,
        &[
            "type",
            "topLevel",
            "orphanChildren",
            "orphanMessageIds",
            "subagentActivities",
            "cursor",
        ],
    ) {
        return Err(WireError::Unsupported);
    }
    if optional_id(&v, "narratorId")?.is_some_and(|n| n != narrator) {
        return Err(WireError::Scope);
    }
    let family = match v.get("protocol") {
        None if v.get("blocks").is_none() => Protocol::Tree,
        Some(p) if p.as_u64() == Some(2) => Protocol::Blocks,
        _ => return Err(WireError::Unsupported),
    };
    let rows = match family {
        Protocol::Tree => rows::tree(&scope, array(&v, "messages")?, &[], false)?,
        Protocol::Blocks => rows::blocks(&scope, &v, &[], false)?,
    };
    let version = uint(&v["messageVersion"])?;
    let page_bound = |k: &str| -> Result<Option<i64>> {
        match v.get(k) {
            Some(Value::Null) => Ok(None),
            Some(n) => Ok(Some(uint(n)? as i64)),
            None => Err(WireError::Malformed),
        }
    };
    let (min_seq, max_seq) = (page_bound("minSeq")?, page_bound("maxSeq")?);
    let has_prev = v["hasPrev"].as_bool().ok_or(WireError::Malformed)?;
    let has_next = v["hasNext"].as_bool().ok_or(WireError::Malformed)?;
    let roots: Vec<_> = rows.iter().filter(|r| r.parent.is_none()).collect();
    checked_size(roots.len(), limit as usize)?;
    if has_next != key.before_seq().is_some()
        || min_seq != roots.first().map(|r| r.seq)
        || max_seq != roots.last().map(|r| r.seq)
        || roots.windows(2).any(|w| w[0].seq >= w[1].seq)
        || key
            .before_seq()
            .is_some_and(|seq| max_seq.is_some_and(|n| n >= seq))
        || (key == PageKey::Tail && roots.is_empty() && has_prev)
    {
        return Err(WireError::NeedsRefresh);
    }
    // REST supplies no WS cursor. A validated last root can be used as a *parent
    // anchor only*; a history page must not move the tail or invent child progress.
    let cursor = if key == PageKey::Tail {
        roots.last().map(|r| Cursor {
            parent_last_message_id: Some(r.id.clone()),
            child_anchors: Vec::new(),
        })
    } else {
        None
    };
    Ok(WindowPage {
        narrator: narrator.to_owned(),
        key,
        protocol: family,
        rows,
        min_seq,
        max_seq,
        has_prev,
        has_next,
        version,
        cursor,
    })
}

/// A routing hint, never a grant. Unscoped access changes must first hide every
/// affected view on this identity's socket; they cannot be assigned to one pane.
pub(crate) fn target(body: &[u8]) -> Result<Option<String>> {
    let v = json::parse(body, json::FRAME_BYTES)?;
    let kind = v["type"].as_str().ok_or(WireError::Malformed)?;
    if kind == "project_access_changed" {
        return Ok(None);
    }
    if matches!(kind, "narrator_access_changed" | "subscribe_denied")
        && v.get("narratorId").is_some_and(|n| ident(n).is_err())
    {
        return Ok(None);
    }
    Ok(optional_id(&v, "narratorId")?.map(str::to_owned))
}

pub(crate) fn location(body: &[u8], requested: &str) -> Result<(String, i64)> {
    let v = json::parse(body, 4096)?;
    if id(&v, "messageId")? != requested
        || v.as_object().is_none_or(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "messageId" | "topLevelMessageId" | "seq"))
        })
    {
        return Err(WireError::Scope);
    }
    let seq = uint(&v["seq"])?;
    if seq >= MAX_SAFE {
        return Err(WireError::NeedsRefresh);
    }
    Ok((id(&v, "topLevelMessageId")?.to_owned(), seq as i64))
}

pub(crate) fn postgres_unsupported(body: &[u8]) -> bool {
    json::parse(body, 16 * 1024).is_ok_and(|v| v["code"].as_str() == Some("POSTGRES_UNSUPPORTED"))
}

/// Recheck the assembled string, not just each independently decoded delta.
pub(crate) fn live_text(s: &str) -> Result<Atom> {
    projection::literal(s, false)
}

pub(crate) fn decode_frame(
    protocol: Protocol,
    narrator: &str,
    children: &[ChildGrant],
    body: &[u8],
) -> Result<Event> {
    let scope = Scope::new(narrator, children)?;
    let frame = json::parse(body, json::FRAME_BYTES)?;
    frames::decode(protocol, &scope, &frame)
}
