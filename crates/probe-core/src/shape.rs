//! Deliberately narrow projection of the two audited wire formats, not a renderer.
use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::{input::alias, Family};

fn list<'a>(v: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    v.get(key)?.as_array()
}
fn id<'a>(v: &'a Value, key: &str, prefix: u8) -> Option<&'a str> {
    v.get(key)?.as_str().filter(|s| alias(s, prefix))
}
fn nullable_id(v: &Value, key: &str, prefix: u8) -> bool {
    v.get(key)
        .is_some_and(|n| n.is_null() || n.as_str().is_some_and(|s| alias(s, prefix)))
}

pub fn cursor(v: &Value) -> bool {
    let Some(map) = v.as_object() else {
        return false;
    };
    if map
        .keys()
        .any(|k| !matches!(k.as_str(), "parentLastMessageId" | "childAnchors"))
    {
        return false;
    }
    if map.contains_key("parentLastMessageId") && id(v, "parentLastMessageId", b'm').is_none() {
        return false;
    }
    let children = match map.get("childAnchors") {
        None => &[][..],
        Some(c) => match c.as_array() {
            Some(a) if a.len() <= 32 => a.as_slice(),
            _ => return false,
        },
    };
    (map.contains_key("parentLastMessageId") || !children.is_empty())
        && children.iter().all(|c| {
            id(c, "parentToolUseId", b't').is_some()
                && c.as_object().is_some_and(|m| {
                    m.keys().all(|k| match k.as_str() {
                        "parentToolUseId" => true,
                        "narratorId" => id(c, k, b'n').is_some(),
                        "lastMessageId" => id(c, k, b'm').is_some(),
                        _ => false,
                    })
                })
        })
}

fn row_meta(row: &Value, narrator: &str) -> bool {
    // Cross-author COW and nested subagent data need a separate scope proof; out of M0.
    id(row, "id", b'm').is_some()
        && row["narratorId"].as_str() == Some(narrator)
        && matches!(row["role"].as_str(), Some("user" | "assistant" | "system"))
}

fn tree<'a>(rows: &'a [Value], narrator: &str, seen: &mut HashSet<&'a str>, depth: usize) -> bool {
    depth < 16
        && rows.iter().all(|row| {
            row_meta(row, narrator)
                && seen.insert(row["id"].as_str().unwrap_or(""))
                && row.get("blockIds").is_none()
                && row.get("parentMessageId").is_none()
                && list(row, "contentJson").is_some_and(|a| a.iter().all(Value::is_object))
                && row.get("children").is_none_or(|c| {
                    c.as_array()
                        .is_some_and(|a| tree(a, narrator, seen, depth + 1))
                })
        })
}

// A B envelope lists *all* its current blocks in order, not just appended blocks.
// Reject cross-ownership, missing, duplicate and extra blocks before recognizing it.
fn envelopes(rows: &[Value], blocks: &[Value], narrator: &str) -> bool {
    let mut seen_messages = HashSet::new();
    let mut wanted = HashMap::new();
    for row in rows {
        if !row_meta(row, narrator)
            || row.get("contentJson").is_some()
            || row.get("children").is_some()
            || !nullable_id(row, "parentMessageId", b'm')
        {
            return false;
        }
        if let Some(parent) = row["parentMessageId"].as_str() {
            if !seen_messages.contains(parent) {
                return false;
            }
        }
        let owner = row["id"].as_str().unwrap_or("");
        if !seen_messages.insert(owner) {
            return false;
        }
        let Some(ids) = list(row, "blockIds") else {
            return false;
        };
        for (ordinal, block) in ids.iter().enumerate() {
            let Some(block) = block.as_str().filter(|b| alias(b, b'b')) else {
                return false;
            };
            if wanted.insert(block, (owner, ordinal)).is_some() {
                return false;
            }
        }
    }
    for block in blocks {
        let Some(block_id) = id(block, "id", b'b') else {
            return false;
        };
        let Some((owner, ordinal)) = wanted.remove(block_id) else {
            return false;
        };
        if block["messageId"].as_str() != Some(owner)
            || block["ordinal"].as_u64() != Some(ordinal as u64)
            || !matches!(
                block["kind"].as_str(),
                Some("input" | "output" | "reasoning" | "tool" | "context")
            )
            || !matches!(
                block["phase"].as_str(),
                Some("open" | "done" | "failed" | "aborted")
            )
            || block["revision"].as_u64().is_none()
            || block["hasOriginal"].as_bool().is_none()
            || !list(block, "elements").is_some_and(|a| a.iter().all(Value::is_object))
        {
            return false;
        }
    }
    wanted.is_empty()
}

pub fn page(v: &Value, narrator: &str) -> Option<(Family, u64)> {
    let rows = list(v, "messages")?;
    let version = v["messageVersion"].as_u64()?;
    v["hasPrev"].as_bool()?;
    v["hasNext"].as_bool()?;
    if [
        "type",
        "topLevel",
        "orphanChildren",
        "orphanMessageIds",
        "subagentActivities",
        "subscriptionRequestId",
        "cursor",
    ]
    .iter()
    .any(|k| v.get(*k).is_some())
    {
        return None;
    }
    let family = match v.get("protocol") {
        None if v.get("blocks").is_none() && tree(rows, narrator, &mut HashSet::new(), 0) => {
            Family::ATree
        }
        Some(p) if p.as_u64() == Some(2) && envelopes(rows, list(v, "blocks")?, narrator) => {
            Family::BBlocks
        }
        _ => return None,
    };
    let mut roots = rows
        .iter()
        .filter(|r| r["parentMessageId"].is_null())
        .peekable();
    let min = v.get("minSeq")?;
    let max = v.get("maxSeq")?;
    if roots.peek().is_none() {
        return (min.is_null() && max.is_null()).then_some((family, version));
    }
    let mut range = None;
    for (index, root) in roots.enumerate() {
        let seq = root["seq"].as_u64()?;
        if index >= 100 || range.is_some_and(|(_, last)| seq <= last) {
            return None;
        }
        range = Some((range.map_or(seq, |(first, _)| first), seq));
    }
    (range == Some((min.as_u64()?, max.as_u64()?))).then_some((family, version))
}

pub fn catch_up(v: &Value, narrator: &str) -> Option<(Family, u64)> {
    let version = v["messageVersion"].as_u64()?;
    let activities = list(v, "subagentActivities")?;
    // M0 only recognizes projected, same-narrator rows. Opaque nested activity is
    // not a positive witness. Shapes outside this slice always need revalidation.
    if !activities.is_empty() || !cursor(v.get("cursor")?) {
        return None;
    }
    match v.get("protocol") {
        None if v.get("messages").is_none()
            && v.get("blocks").is_none()
            && v.get("orphanMessageIds").is_none() =>
        {
            let top = list(v, "topLevel")?;
            let orphans = list(v, "orphanChildren")?;
            let mut seen = HashSet::new();
            ((!top.is_empty() || !orphans.is_empty())
                && tree(top, narrator, &mut seen, 0)
                && tree(orphans, narrator, &mut seen, 0))
            .then_some((Family::ATree, version))
        }
        Some(p)
            if p.as_u64() == Some(2)
                && v.get("topLevel").is_none()
                && v.get("orphanChildren").is_none() =>
        {
            let rows = list(v, "messages")?;
            let root_ids: HashSet<_> = rows
                .iter()
                .filter(|r| r["parentMessageId"].is_null())
                .filter_map(|r| r["id"].as_str())
                .collect();
            let mut seen = HashSet::new();
            let orphans = list(v, "orphanMessageIds")?;
            (!rows.is_empty()
                && envelopes(rows, list(v, "blocks")?, narrator)
                && orphans.iter().all(|id| {
                    id.as_str()
                        .is_some_and(|s| root_ids.contains(s) && seen.insert(s))
                }))
            .then_some((Family::BBlocks, version))
        }
        _ => None,
    }
}
