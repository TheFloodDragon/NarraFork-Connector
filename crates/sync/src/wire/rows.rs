//! `narrator-messages.ts` at A builds a tree; `narrator-block-page.ts` at B
//! flattens that tree in preorder. Never infer a child grant from either layout.
use super::{
    array, checked_size, has_any, id, ident, nullable_id, projection, uint, Result, Scope,
    WireError,
};
use crate::model::{Atom, Block, Role, Row};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const MAX_ROWS: usize = 512;
const MAX_DEPTH: usize = 16;
const MAX_BLOCKS: usize = 4096;
const ROW_BLOCKS: usize = 256;

#[derive(Default)]
struct Output {
    rows: Vec<Row>,
    keys: HashSet<(String, String)>,
    budget: projection::Budget,
    blocks: usize,
}
impl Output {
    fn add(&mut self, row: Row) -> Result<()> {
        checked_size(self.rows.len() + 1, MAX_ROWS)?;
        checked_size(row.blocks.len(), ROW_BLOCKS)?;
        self.blocks += row.blocks.len();
        checked_size(self.blocks, MAX_BLOCKS)?;
        if !self.keys.insert((row.stream.clone(), row.id.clone())) {
            return Err(WireError::NeedsRefresh);
        }
        self.rows.push(row);
        Ok(())
    }
}

fn base(scope: &Scope<'_>, v: &Value, parent_stream: Option<&str>) -> Result<Row> {
    let stream = id(v, "narratorId")?;
    if has_any(
        v,
        &[
            "subagentNarratorId",
            "childNarratorId",
            "parentNarratorId",
            "subagentToolUseId",
        ],
    ) {
        return Err(WireError::Scope);
    }
    let parent_tool = nullable_id(v, "parentToolUseId")?;
    match (parent_stream, parent_tool) {
        (None, None) if stream == scope.root => (),
        (Some(parent), Some(tool)) => {
            scope.child(parent, tool, Some(stream))?;
        }
        _ => return Err(WireError::Scope),
    }
    // Aggregate payloads do not invariably include an authorized ref's `seq`.
    // Neither array order nor the parent's seq is a position in the child's stream.
    let seq = v.get("seq").ok_or(WireError::NeedsRefresh).and_then(uint)? as i64;
    Ok(Row {
        id: id(v, "id")?.to_owned(),
        stream: stream.to_owned(),
        seq,
        parent: parent_tool.map(str::to_owned),
        role: projection::role(v)?,
        time: projection::time(v),
        blocks: Vec::new(),
    })
}

fn tree_row(
    scope: &Scope<'_>,
    v: &Value,
    parent_stream: Option<&str>,
    depth: usize,
    out: &mut Output,
) -> Result<()> {
    checked_size(depth, MAX_DEPTH)?;
    if has_any(v, &["blockIds", "parentMessageId"]) {
        return Err(WireError::Unsupported);
    }
    let mut row = base(scope, v, parent_stream)?;
    let parts = array(v, "contentJson")?;
    checked_size(parts.len(), ROW_BLOCKS)?;
    let user = row.role == Role::User;
    let allow = projection::ordinary(v, row.role) && (!user || projection::user_parts_ok(parts));
    for (i, part) in parts.iter().enumerate() {
        row.blocks.push(Block {
            id: None,
            ordinal: i as u32,
            revision: 0,
            content: vec![projection::element(part, allow, user, &mut out.budget)?],
        });
    }
    // A flat/model-facing fallback is not evidence of ordinary text.
    if parts.is_empty() && v["contentText"].as_str().is_some_and(|s| !s.is_empty()) {
        row.blocks.push(Block {
            id: None,
            ordinal: 0,
            revision: 0,
            content: vec![out.budget.atom(Atom::Unknown)?],
        });
    }
    out.add(row)?;
    if v.get("children").is_some() {
        let kids = array(v, "children")?;
        checked_size(kids.len(), MAX_ROWS)?;
        for child in kids {
            tree_row(scope, child, Some(id(v, "narratorId")?), depth + 1, out)?;
        }
    }
    Ok(())
}

pub(super) fn tree(
    scope: &Scope<'_>,
    roots: &[Value],
    orphans: &[Value],
    live_row: bool,
) -> Result<Vec<Row>> {
    checked_size(roots.len() + orphans.len(), MAX_ROWS)?;
    let mut out = Output::default();
    for v in roots {
        let loose = live_row && nullable_id(v, "parentToolUseId")?.is_some();
        tree_row(scope, v, loose.then_some(scope.root), 1, &mut out)?;
    }
    for v in orphans {
        tree_row(scope, v, Some(scope.root), 1, &mut out)?;
    }
    Ok(out.rows)
}

fn block(
    v: &Value,
    owner: &Row,
    ordinal: usize,
    allow: bool,
    budget: &mut projection::Budget,
) -> Result<Block> {
    if id(v, "messageId")? != owner.id || uint(&v["ordinal"])? != ordinal as u64 {
        return Err(WireError::NeedsRefresh);
    }
    // If an extended DTO declares an owner, it cannot contradict its envelope.
    if super::optional_id(v, "narratorId")?.is_some_and(|s| s != owner.stream) {
        return Err(WireError::Scope);
    }
    let kind = v["kind"].as_str().ok_or(WireError::Malformed)?;
    let subtype = v.get("subtype").ok_or(WireError::Malformed)?;
    if !subtype.is_null() && !subtype.is_string() {
        return Err(WireError::Malformed);
    }
    if !matches!(
        v["phase"].as_str(),
        Some("done" | "open" | "aborted" | "failed")
    ) {
        return Err(WireError::NeedsRefresh);
    }
    v["hasOriginal"].as_bool().ok_or(WireError::Malformed)?;
    for k in ["wireId", "attemptId"] {
        let x = v.get(k).ok_or(WireError::Malformed)?;
        if !x.is_null() && !x.is_string() {
            return Err(WireError::Malformed);
        }
    }
    let elements = array(v, "elements")?;
    checked_size(elements.len(), ROW_BLOCKS)?;
    let user = owner.role == Role::User;
    let mut content = Vec::new();
    match (kind, owner.role) {
        ("tool", _) => content.push(budget.atom(Atom::Tool)?),
        ("output", Role::Assistant) | ("input", Role::User)
            if allow && subtype.is_null() && (!user || projection::user_parts_ok(elements)) =>
        {
            for elem in elements {
                content.push(projection::element(elem, true, user, budget)?);
            }
            if content.is_empty() {
                content.push(budget.atom(Atom::Unknown)?);
            }
        }
        _ => content.push(budget.atom(Atom::Unknown)?),
    }
    Ok(Block {
        id: Some(id(v, "id")?.to_owned()),
        ordinal: ordinal as u32,
        revision: uint(&v["revision"])?,
        content,
    })
}

/// Bind blocks using the complete envelope id list, not the delivery order of
/// the block array. `messageId` alone cannot name the author when ids collide.
pub(super) fn blocks(
    scope: &Scope<'_>,
    v: &Value,
    orphan_ids: &[Value],
    live_row: bool,
) -> Result<Vec<Row>> {
    let envelopes = array(v, "messages")?;
    let slots = array(v, "blocks")?;
    checked_size(envelopes.len(), MAX_ROWS)?;
    checked_size(slots.len(), MAX_BLOCKS)?;
    checked_size(orphan_ids.len(), MAX_ROWS)?;
    let mut orphans = HashSet::new();
    for key in orphan_ids {
        if !orphans.insert(ident(key)?) {
            return Err(WireError::NeedsRefresh);
        }
    }
    let mut slots_by_id = HashMap::new();
    for slot in slots {
        if slots_by_id.insert(id(slot, "id")?, slot).is_some() {
            return Err(WireError::NeedsRefresh);
        }
    }
    let mut out = Output::default();
    let mut ancestors: Vec<(&str, &str)> = Vec::new(); // (stream, message id) on the open preorder path
    for env in envelopes {
        if has_any(env, &["children", "contentJson"]) {
            return Err(WireError::Unsupported);
        }
        let parent_id = env.get("parentMessageId").ok_or(WireError::Malformed)?;
        let parent_id = if parent_id.is_null() {
            None
        } else {
            Some(ident(parent_id)?)
        };
        let key = id(env, "id")?;
        let tool = nullable_id(env, "parentToolUseId")?;
        let stream = id(env, "narratorId")?;
        let parent_stream = match parent_id {
            Some(parent_id) => {
                let tool = tool.ok_or(WireError::Scope)?;
                let mut matches = ancestors.iter().enumerate().filter(|(_, (author, msg))| {
                    *msg == parent_id && scope.child(author, tool, Some(stream)).is_ok()
                });
                let (index, &(author, _)) = matches.next().ok_or(WireError::Scope)?;
                if matches.next().is_some() {
                    return Err(WireError::Scope);
                }
                ancestors.truncate(index + 1);
                Some(author)
            }
            None => {
                ancestors.clear();
                if tool.is_some() {
                    if !live_row && !orphans.remove(key) {
                        return Err(WireError::Scope);
                    }
                    Some(scope.root)
                } else {
                    None
                }
            }
        };
        checked_size(ancestors.len() + 1, MAX_DEPTH)?;
        ancestors.push((stream, key));
        let mut row = base(scope, env, parent_stream)?;
        let ids = array(env, "blockIds")?;
        checked_size(ids.len(), ROW_BLOCKS)?;
        let allow = projection::ordinary(env, row.role);
        for (ordinal, bid) in ids.iter().enumerate() {
            // A missing, duplicate, foreign, misordered, or extra block invalidates
            // the transaction. It is not a deletion or a partial message upsert.
            let slot = slots_by_id
                .remove(ident(bid)?)
                .ok_or(WireError::NeedsRefresh)?;
            let own = block(slot, &row, ordinal, allow, &mut out.budget)?;
            row.blocks.push(own);
        }
        out.add(row)?;
    }
    if !slots_by_id.is_empty() || !orphans.is_empty() {
        return Err(WireError::NeedsRefresh);
    }
    Ok(out.rows)
}
