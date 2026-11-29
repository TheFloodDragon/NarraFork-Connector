//! Small, discardable projections of first-party GETs. Never forward notification previews,
//! model text, paths, usernames, raw activity payloads or arbitrary links to the host.
use connector_net::NetError;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Result<T> = std::result::Result<T, NetError>;
pub(super) const PAGE: usize = 40;
pub(super) const ROOMS: usize = 4;
const MAX_SAFE: u64 = 9_007_199_254_740_991;

pub(super) fn id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:@".contains(&b))
}
fn field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k)?.as_str().filter(|s| id(s))
}
fn integer(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|n| *n <= MAX_SAFE)
        .ok_or(NetError::Protocol)
}
fn flag(v: &Value, k: &str) -> Result<bool> {
    v.get(k).and_then(Value::as_bool).ok_or(NetError::Protocol)
}
fn items(v: &Value) -> Result<(&[Value], bool)> {
    let rows = v
        .get("items")
        .and_then(Value::as_array)
        .filter(|r| r.len() <= PAGE)
        .ok_or(NetError::Protocol)?;
    let more = match v.get("nextCursor") {
        Some(Value::Null) => false,
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 4096 => true,
        _ => return Err(NetError::Protocol),
    };
    Ok((rows, more))
}

pub(super) struct Notice {
    pub kind: &'static str,
    pub detail: &'static str,
    pub source: &'static str,
    pub business: String,
    pub target: String,
    pub seq: Option<u64>,
}
pub(super) struct Attention {
    // Being able to act on a team narrator does not establish that the user was the recipient.
    rows: Vec<(String, String, String, &'static str)>,
    pub count: u64,
    pub partial: bool,
}
pub(super) fn attention(v: &Value) -> Result<Attention> {
    let (rows, mut partial) = items(v)?;
    let mut pending = BTreeSet::new();
    let mut candidates = Vec::new();
    for row in rows {
        let (Some(narrator), Some(req), Some(tool), Some(row_id), Some(can_act)) = (
            field(row, "narratorId"),
            field(row, "requestId"),
            field(row, "toolCallId"),
            field(row, "id"),
            row.get("canAct").and_then(Value::as_bool),
        ) else {
            partial = true;
            continue;
        };
        let (prefix, detail) = match (row["source"].as_str(), row["kind"].as_str()) {
            (Some("permission"), Some("permission")) => ("permission", "permission"),
            (Some("permission"), Some("blocking_question")) => ("permission", "question"),
            (Some("question"), Some("async_question")) => ("question", "question"),
            (Some("permission"), Some("plan_approval")) => ("permission", "plan"),
            // A reflection is never reinterpreted as a pending approval or a normal wait.
            (Some("permission"), Some("reflection")) => ("permission", "reflection"),
            _ => {
                partial = true;
                continue;
            }
        };
        if row_id
            .strip_prefix(prefix)
            .and_then(|s| s.strip_prefix(':'))
            != Some(req)
        {
            partial = true;
            continue;
        }
        if !can_act {
            continue;
        }
        if !pending.insert(row_id) {
            partial = true;
            continue;
        }
        if detail != "reflection" {
            candidates.push((narrator.to_owned(), req.to_owned(), tool.to_owned(), detail));
        }
    }
    Ok(Attention {
        rows: candidates,
        count: pending.len() as u64,
        partial,
    })
}

#[derive(Default)]
pub(super) struct Activities {
    permissions: BTreeSet<(String, String)>, // (decision-owner narrator, exact tool call)
    chats: BTreeSet<(String, String)>,       // (DM room, exact source message)
    pub partial: bool,
}
pub(super) fn activities(v: &Value) -> Result<Activities> {
    activity_page(v, true)
}
pub(super) fn activity_page(v: &Value, unread_only: bool) -> Result<Activities> {
    let (rows, more) = items(v)?;
    let mut out = Activities {
        partial: more,
        ..Default::default()
    };
    for row in rows {
        if field(row, "id").is_none() {
            out.partial = true;
            continue;
        }
        let read = match row.get("readAt") {
            Some(Value::Null) => false,
            Some(v) if integer(v).is_ok() => true,
            _ => {
                out.partial = true;
                continue;
            }
        };
        if (unread_only && read) || row["sourceState"] != "active" {
            continue;
        }
        let Some(source) = field(row, "sourceKey") else {
            continue;
        };
        let link = &row["link"];
        match (row["kind"].as_str(), link["type"].as_str()) {
            (Some("permission_request"), Some("narrator")) => {
                if let Some(n) =
                    field(link, "narratorId").filter(|n| field(row, "narratorId") == Some(*n))
                {
                    out.permissions.insert((n.into(), source.into()));
                }
            }
            (Some("chat_message"), Some("chat_room")) => {
                if let Some(room) = field(link, "roomId") {
                    out.chats.insert((room.into(), source.into()));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}
impl Activities {
    pub fn room_candidates(&self) -> impl Iterator<Item = (&str, &str)> {
        self.chats.iter().map(|(r, m)| (r.as_str(), m.as_str()))
    }
}
impl Attention {
    pub fn still_actionable(&self, request: &str, target: &str) -> bool {
        self.rows
            .iter()
            .any(|(n, r, _, _)| r == request && n == target)
    }
    pub fn targeted(&self, recipient: &Activities) -> Vec<Notice> {
        self.rows
            .iter()
            .filter(|(n, _, t, _)| recipient.permissions.contains(&(n.clone(), t.clone())))
            .map(|(n, req, _, detail)| Notice {
                kind: "waiting",
                detail,
                source: "attention",
                business: req.clone(),
                target: n.clone(),
                seq: None,
            })
            .collect()
    }
}
pub(super) fn counts(v: &Value) -> Result<(u64, bool)> {
    Ok((
        integer(&v["unreadActivities"])?,
        flag(v, "activitiesLowerBound")?,
    ))
}
pub(super) fn reviews(v: &Value) -> Result<(u64, bool)> {
    Ok((integer(&v["count"])?, flag(v, "capped")?))
}

pub(super) struct Unread {
    pub total: u64,
    pub partial: bool,
    pub rooms: Vec<String>,
}
pub(super) fn unread(v: &Value) -> Result<Unread> {
    let total = integer(&v["dmTotal"])?;
    let capped = flag(v, "dmTotalCapped")?;
    let by_room = v["byRoom"]
        .as_object()
        .filter(|o| o.len() <= 256)
        .ok_or(NetError::Protocol)?;
    let mut ranked = Vec::new();
    for (room, count) in by_room {
        let count = integer(count)?;
        if !id(room) {
            return Err(NetError::Protocol);
        }
        if count != 0 {
            ranked.push((std::cmp::Reverse(count), room));
        }
    }
    ranked.sort_unstable();
    let partial = capped || ranked.len() > ROOMS;
    Ok(Unread {
        total,
        partial,
        rooms: ranked
            .into_iter()
            .take(ROOMS)
            .map(|(_, r)| r.clone())
            .collect(),
    })
}

pub(super) struct ChatPage {
    pub rows: Vec<Value>,
    pub next: Option<u64>,
    pub invalidated: bool,
    incoming: BTreeMap<String, u64>,
}
pub(super) fn chat_page(
    v: &Value,
    room: &str,
    before: Option<u64>,
    subject: &str,
) -> Result<ChatPage> {
    let messages = v["messages"]
        .as_array()
        .filter(|a| a.len() <= PAGE)
        .ok_or(NetError::Protocol)?;
    let more = flag(v, "hasMore")?;
    let next = match v.get("nextBeforeSeq") {
        Some(Value::Null) => None,
        Some(x) => Some(integer(x)?),
        None => return Err(NetError::Protocol),
    };
    let mut incoming = BTreeMap::new();
    let mut rows = Vec::with_capacity(messages.len());
    let mut last = 0;
    let mut ids = BTreeSet::new();
    let mut invalidated = false;
    for m in messages {
        let seq = integer(&m["seq"])?;
        let msg = field(m, "id").ok_or(NetError::Protocol)?;
        if field(m, "roomId") != Some(room)
            || seq <= last
            || before.is_some_and(|b| seq >= b)
            || !ids.insert(msg)
        {
            return Err(NetError::Protocol);
        }
        last = seq;
        rows.push(json!({"id":msg,"seq":seq}));
        if m.get("deletedAt") != Some(&Value::Null) {
            invalidated = true;
            continue;
        }
        if m["kind"] == "text" && field(&m["sender"], "id").is_some_and(|sender| sender != subject)
        {
            incoming.insert(msg.into(), seq);
        }
    }
    if more != next.is_some()
        || next.is_some_and(|n| n == 0 || rows.first().and_then(|r| r["seq"].as_u64()) != Some(n))
    {
        return Err(NetError::Protocol);
    }
    Ok(ChatPage {
        rows,
        next,
        invalidated,
        incoming,
    })
}
impl ChatPage {
    pub fn has_incoming(&self) -> bool {
        !self.incoming.is_empty()
    }
    pub fn targeted(&self, room: &str, recipient: &Activities) -> Vec<Notice> {
        // One representative per DM room. A message id is not a read watermark.
        self.incoming
            .iter()
            .filter(|(msg, _)| recipient.chats.contains(&(room.to_owned(), (*msg).clone())))
            .max_by_key(|(_, seq)| **seq)
            .map(|(msg, seq)| Notice {
                kind: "chat",
                detail: "chat",
                source: "chat",
                business: msg.clone(),
                target: room.into(),
                seq: Some(*seq),
            })
            .into_iter()
            .collect()
    }
}
