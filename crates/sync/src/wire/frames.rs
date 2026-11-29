use super::{
    array, checked_size, has_any, id, ident, nullable_id, optional_id, projection, rows, uint,
    Event, LiveItem, Result, Scope, WireError, MAX_CHILDREN,
};
use crate::model::{Atom, ChildAnchor, Cursor, Protocol, Row};
use serde_json::Value;
use std::collections::HashSet;

const MAX_LIVE: usize = 256;
const CHILD_KEYS: &[&str] = &[
    "subagentToolUseId",
    "parentToolUseId",
    "subagentNarratorId",
    "isSubagent",
];
const ALIASES: &[&str] = &[
    "oldMessageId",
    "replacedMessageId",
    "replacementMessageId",
    "newMessageId",
    "messageId",
];

fn opt_number(v: &Value, key: &str) -> Result<Option<u64>> {
    v.get(key).map(uint).transpose()
}
fn positive(v: &Value) -> Result<Option<String>> {
    if v.get("requestId").is_some() {
        return Err(WireError::NeedsRefresh);
    }
    Ok(optional_id(v, "subscriptionRequestId")?.map(str::to_owned))
}

fn cursor(scope: &Scope<'_>, v: &Value, rows: &[Row]) -> Result<Cursor> {
    let m = v.as_object().ok_or(WireError::Malformed)?;
    if m.keys()
        .any(|k| !matches!(k.as_str(), "parentLastMessageId" | "childAnchors"))
    {
        return Err(WireError::Unsupported);
    }
    let parent = optional_id(v, "parentLastMessageId")?;
    if let Some(last) = rows.iter().rev().find(|r| r.parent.is_none()) {
        if parent != Some(last.id.as_str()) {
            return Err(WireError::NeedsRefresh);
        }
    }
    let mut child_anchors = Vec::new();
    let mut tools = HashSet::new();
    if v.get("childAnchors").is_some() {
        let anchors = array(v, "childAnchors")?;
        checked_size(anchors.len(), MAX_CHILDREN)?;
        for a in anchors {
            if !a.as_object().is_some_and(|o| {
                o.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "parentToolUseId" | "narratorId" | "lastMessageId"
                    )
                })
            }) {
                return Err(WireError::Unsupported);
            }
            let tool = id(a, "parentToolUseId")?;
            if !tools.insert(tool) {
                return Err(WireError::NeedsRefresh);
            }
            let child = optional_id(a, "narratorId")?;
            let last = optional_id(a, "lastMessageId")?;
            // An open tool anchor (no child identity or position) is only a hint;
            // it never authorizes reading child data or names a foreign position.
            if child.is_some() || last.is_some() {
                scope.child(scope.root, tool, Some(child.ok_or(WireError::Scope)?))?;
            }
            if let Some(seen) = rows
                .iter()
                .rev()
                .find(|r| r.parent.as_deref() == Some(tool))
            {
                if child != Some(&seen.stream) || last != Some(&seen.id) {
                    return Err(WireError::NeedsRefresh);
                }
            }
            child_anchors.push(ChildAnchor {
                parent_tool_use_id: tool.to_owned(),
                narrator_id: child.map(str::to_owned),
                last_message_id: last.map(str::to_owned),
            });
        }
    }
    if parent.is_none() && child_anchors.is_empty() {
        return Err(WireError::NeedsRefresh);
    }
    Ok(Cursor {
        parent_last_message_id: parent.map(str::to_owned),
        child_anchors,
    })
}

fn activities(scope: &Scope<'_>, frame: &Value) -> Result<()> {
    let list = array(frame, "subagentActivities")?;
    checked_size(list.len(), MAX_CHILDREN)?;
    let mut seen = HashSet::new();
    for entry in list {
        let tool = id(entry, "parentToolUseId")?;
        let act = &entry["activity"];
        if !seen.insert(tool) {
            return Err(WireError::NeedsRefresh);
        }
        scope.child(scope.root, tool, Some(id(act, "subagentNarratorId")?))?;
        checked_size(array(act, "latestToolCalls")?.len(), MAX_LIVE)?;
    }
    Ok(())
}

fn catch_up(protocol: Protocol, scope: &Scope<'_>, v: &Value) -> Result<Event> {
    let Some(request) = positive(v)? else {
        return Ok(Event::NeedsRefresh);
    };
    if has_any(v, CHILD_KEYS) {
        return Err(WireError::Scope);
    }
    let rows = match protocol {
        Protocol::Tree
            if v.get("protocol").is_none()
                && !has_any(v, &["messages", "blocks", "orphanMessageIds"]) =>
        {
            rows::tree(
                scope,
                array(v, "topLevel")?,
                array(v, "orphanChildren")?,
                false,
            )?
        }
        Protocol::Blocks
            if v["protocol"].as_u64() == Some(2)
                && !has_any(v, &["topLevel", "orphanChildren"]) =>
        {
            rows::blocks(scope, v, array(v, "orphanMessageIds")?, false)?
        }
        _ => return Err(WireError::Unsupported),
    };
    activities(scope, v)?;
    // A catch-up may contain advisory subagent activity only. It does not show
    // missing history was recovered or a message position should advance.
    if rows.is_empty() {
        return Ok(Event::NeedsRefresh);
    }
    let mut prev = None;
    for r in rows.iter().filter(|r| r.parent.is_none()) {
        if prev.is_some_and(|s| r.seq <= s) {
            return Err(WireError::NeedsRefresh);
        }
        prev = Some(r.seq);
    }
    let cursor = cursor(scope, &v["cursor"], &rows)?;
    Ok(Event::CatchUp {
        request,
        rows,
        cursor,
        version: uint(&v["messageVersion"])?,
    })
}

fn upsert(protocol: Protocol, scope: &Scope<'_>, v: &Value, kind: &str) -> Result<Event> {
    if has_any(v, ALIASES) || has_any(v, &["requestId", "subscriptionRequestId"]) {
        return Ok(Event::NeedsRefresh);
    }
    let (rows, cause) = match (protocol, kind) {
        (Protocol::Tree, "message" | "user_message" | "message_updated")
            if !has_any(v, &["messages", "blocks", "cause"]) =>
        {
            (
                rows::tree(
                    scope,
                    std::slice::from_ref(v.get("message").ok_or(WireError::Malformed)?),
                    &[],
                    true,
                )?,
                kind,
            )
        }
        (Protocol::Blocks, "message_upserted")
            if !has_any(
                v,
                &["message", "topLevel", "orphanChildren", "orphanMessageIds"],
            ) =>
        {
            let cause = v["cause"].as_str().ok_or(WireError::Malformed)?;
            if !matches!(cause, "message" | "user_message" | "message_updated")
                || array(v, "messages")?
                    .iter()
                    .filter(|m| m["parentMessageId"].is_null())
                    .count()
                    != 1
            {
                return Ok(Event::NeedsRefresh);
            }
            (rows::blocks(scope, v, &[], true)?, cause)
        }
        _ => return Err(WireError::Unsupported),
    };
    let first = rows.first().ok_or(WireError::NeedsRefresh)?;
    if has_any(v, CHILD_KEYS) && scope.live(v)? != first.stream {
        return Err(WireError::Scope);
    }
    Ok(Event::Upsert {
        rows,
        edited: cause == "message_updated",
    })
}

fn snapshot(protocol: Protocol, scope: &Scope<'_>, v: &Value) -> Result<Event> {
    if !matches!((protocol, v.get("protocol")), (Protocol::Tree, None))
        && !(protocol == Protocol::Blocks && v["protocol"].as_u64() == Some(2))
    {
        return Err(WireError::Unsupported);
    }
    if has_any(v, CHILD_KEYS) {
        return Err(WireError::Scope);
    }
    let request = positive(v)?;
    let blocks = array(v, "streamingBlocks")?;
    let tools = array(v, "toolChunks")?;
    checked_size(blocks.len() + tools.len(), MAX_LIVE)?;
    let mut budget = projection::Budget::default();
    let mut keys = HashSet::new();
    let mut items = Vec::new();
    for b in blocks {
        let kind = b["type"].as_str().ok_or(WireError::Malformed)?;
        // Only toolChunks carry nested scope in these snapshots. B's encoder
        // derives a text/reasoning block id using the outer narrator id.
        if has_any(b, CHILD_KEYS) {
            return Err(WireError::Scope);
        }
        let stream = scope.live(b)?;
        let elem = optional_id(b, "id")?;
        let bid = optional_id(b, "blockId")?;
        if protocol == Protocol::Tree && bid.is_some() {
            return Err(WireError::Unsupported);
        }
        // A snapshot can contain an anonymous text element. Keep that element
        // snapshot-only; inventing an id or using its index would mix later deltas.
        let block = if protocol == Protocol::Blocks {
            bid
        } else {
            elem
        };
        if block.is_some_and(|s| !keys.insert((stream, s))) {
            return Err(WireError::NeedsRefresh);
        }
        let only_text = b.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "type"
                        | "text"
                        | "id"
                        | "blockId"
                        | "outputIndex"
                        | "revision"
                        | "textOffset"
                        | "fileReferenceContext"
                        | "completed"
                        | "subagentNarratorId"
                        | "subagentToolUseId"
                        | "parentToolUseId"
                )
            })
        });
        let atom = match kind {
            "text" if only_text => {
                projection::literal(b["text"].as_str().ok_or(WireError::Malformed)?, false)?
            }
            "web_search" | "image_generation" => Atom::Tool,
            _ => Atom::Unknown,
        };
        items.push(LiveItem {
            stream: stream.to_owned(),
            block: block.map(str::to_owned),
            content: budget.atom(atom)?,
        });
    }
    for t in tools {
        let stream = scope.live(t)?;
        let tool = id(t, "toolUseId")?;
        if !keys.insert((stream, tool)) {
            return Err(WireError::NeedsRefresh);
        }
        // Discards name toolUseIds on both protocols, not the v2 ledger block id.
        items.push(LiveItem {
            stream: stream.to_owned(),
            block: Some(tool.to_owned()),
            content: budget.atom(Atom::Tool)?,
        });
    }
    if v.get("subagentOutputCounts").is_some() {
        let counts = array(v, "subagentOutputCounts")?;
        checked_size(counts.len(), MAX_LIVE)?;
        for c in counts {
            scope.child(
                scope.root,
                id(c, "toolUseId")?,
                Some(id(c, "childNarratorId")?),
            )?;
        }
    }
    Ok(Event::Snapshot { request, items })
}

fn text_delta(stream: &str, block: &str, v: &Value) -> Result<Event> {
    let Atom::Text(text) =
        projection::literal(v["text"].as_str().ok_or(WireError::Malformed)?, false)?
    else {
        return Ok(Event::NeedsRefresh);
    };
    if text.is_empty() {
        return Ok(Event::NeedsRefresh);
    }
    Ok(Event::Delta {
        stream: stream.to_owned(),
        block: block.to_owned(),
        text,
        revision: opt_number(v, "revision")?,
        offset: opt_number(v, "textOffset")?,
    })
}

pub(super) fn decode(protocol: Protocol, scope: &Scope<'_>, v: &Value) -> Result<Event> {
    let ty = v["type"].as_str().ok_or(WireError::Malformed)?;
    // Invalidation with no verifiable target must first hide the whole connection.
    if ty == "project_access_changed" {
        return Ok(Event::AccessChanged);
    }
    if matches!(ty, "narrator_access_changed" | "subscribe_denied")
        && ident(&v["narratorId"]).is_err()
    {
        return Ok(Event::AccessChanged);
    }
    let target = optional_id(v, "narratorId")?;
    if target.is_some_and(|n| n != scope.root) {
        return Err(WireError::Scope);
    }
    if ty == "error" {
        if v["code"].as_str() == Some("NARRATOR_SUBSCRIPTION_LIMIT_EXCEEDED") {
            if target.is_some()
                || has_any(v, &["requestId", "subscriptionRequestId"])
                || !v["message"].is_string()
            {
                return Err(WireError::Malformed);
            }
            let max = uint(&v["maxSubscriptions"])?;
            if max == 0 {
                return Err(WireError::Malformed);
            }
            return Ok(Event::Limit { max });
        }
        return Ok(Event::NeedsRefresh);
    }
    if target.is_none() {
        return Ok(Event::NeedsRefresh);
    }
    if ty == "narrator_access_changed" {
        return Ok(Event::AccessChanged);
    }
    if ty == "subscribe_denied" {
        // Unsolicited revocation is not a positive request ACK. An invalid
        // negative correlation must still hide data until its ACL is reread.
        if has_any(v, &["subscriptionRequestId"]) {
            return Ok(Event::AccessChanged);
        }
        return match optional_id(v, "requestId") {
            Ok(req) => Ok(Event::Denied {
                request: req.map(str::to_owned),
            }),
            Err(_) => Ok(Event::AccessChanged),
        };
    }
    if let Some(p) = v.get("protocol") {
        if protocol != Protocol::Blocks || p.as_u64() != Some(2) {
            return Err(WireError::Unsupported);
        }
    }
    // Only the audited response types carry a request id. Do not let an old
    // subscription's tagged delta/reset slip through as an unsolicited broadcast.
    if has_any(v, &["requestId", "subscriptionRequestId"])
        && !matches!(
            ty,
            "catch_up" | "sync_ok" | "full_reload" | "streaming_snapshot" | "activity_snapshot"
        )
    {
        return Ok(Event::NeedsRefresh);
    }
    match ty {
        "catch_up" => catch_up(protocol, scope, v),
        "sync_ok" => match positive(v)? {
            Some(request) if !has_any(v, CHILD_KEYS) => Ok(Event::SyncOk {
                request,
                version: uint(&v["version"])?,
            }),
            _ => Ok(Event::NeedsRefresh),
        },
        "full_reload" => Ok(Event::FullReload {
            request: positive(v)?,
        }),
        "activity_snapshot" if protocol == Protocol::Blocks => {
            let Some(request) = positive(v)? else {
                return Ok(Event::NeedsRefresh);
            };
            if has_any(v, CHILD_KEYS) {
                return Err(WireError::Scope);
            }
            let calls = array(v, "toolCalls")?;
            checked_size(calls.len(), MAX_LIVE)?;
            for c in calls {
                id(c, "toolUseId")?;
                if !c["toolName"].is_string()
                    || !c["status"].is_string()
                    || !c
                        .get("createdAt")
                        .is_some_and(|t| t.is_null() || t.is_string())
                {
                    return Err(WireError::Malformed);
                }
            }
            Ok(Event::Activity { request })
        }
        "activity_snapshot" => Err(WireError::Unsupported),
        "message_upserted" | "message" | "message_updated" | "user_message" => {
            upsert(protocol, scope, v, ty)
        }
        "streaming_snapshot" => snapshot(protocol, scope, v),
        "streaming_reset" => Ok(Event::Reset {
            stream: scope.live(v)?.to_owned(),
        }),
        "tool_use_discarded" => {
            let stream = scope.live(v)?.to_owned();
            let ids = array(v, "toolUseIds")?;
            checked_size(ids.len(), MAX_LIVE)?;
            let mut seen = HashSet::new();
            let mut tools = Vec::new();
            for t in ids {
                let s = ident(t)?;
                if !seen.insert(s) {
                    return Err(WireError::NeedsRefresh);
                }
                tools.push(s.to_owned());
            }
            Ok(Event::Discard { stream, tools })
        }
        "block_opened" | "block_delta" if protocol == Protocol::Blocks => {
            let stream = scope.live(v)?;
            let block = id(v, "blockId")?;
            id(v, "elementId")?;
            if v["kind"].as_str() != Some("output") {
                return Ok(Event::NeedsRefresh);
            }
            if ty == "block_opened" {
                v.get("messageId").ok_or(WireError::Malformed)?;
                nullable_id(v, "messageId")?;
                Ok(Event::Open {
                    stream: stream.to_owned(),
                    block: block.to_owned(),
                })
            } else {
                text_delta(stream, block, v)
            }
        }
        "stream_event" if protocol == Protocol::Tree => {
            let e = &v["event"];
            let d = &e["delta"];
            if e["type"].as_str() != Some("content_block_delta")
                || d["type"].as_str() != Some("text_delta")
            {
                return Ok(Event::NeedsRefresh);
            }
            // A defines the child route on the event, not the change. A conflicting
            // outer scope or an unrecognized nested route cannot inherit the root.
            if has_any(d, CHILD_KEYS) {
                return Err(WireError::Scope);
            }
            let stream = scope.live(e)?;
            if has_any(v, CHILD_KEYS) && scope.live(v)? != stream {
                return Err(WireError::Scope);
            }
            let Some(block) = optional_id(d, "id")? else {
                return Ok(Event::NeedsRefresh);
            };
            text_delta(stream, block, d)
        }
        // Structural changes, compact/COW, old deletions, field patches, unknown
        // control or protocol drift: a real authorized window must decide them.
        _ => Ok(Event::NeedsRefresh),
    }
}
