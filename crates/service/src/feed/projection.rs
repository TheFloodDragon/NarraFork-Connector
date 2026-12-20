//! Small, discardable projections of first-party GETs. Never forward notification previews,
//! model text, paths, usernames, raw activity payloads or arbitrary links to the host.
use connector_net::{AttentionId, Cursor, NetError, NotificationFilter, ReadRoute, ResourceId};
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
        .filter(|r| r.len() <= PAGE * MAX_PAGES)
        .ok_or(NetError::Protocol)?;
    let more = match v.get("nextCursor") {
        Some(Value::Null) => false,
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 4096 => true,
        _ => return Err(NetError::Protocol),
    };
    Ok((rows, more))
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Quick {
    pub attention_id: String,
    pub revision: String,
    pub verb: &'static str,
    pub summary: String,
}
pub(super) fn quick(row: &Value) -> Option<Quick> {
    let q = row.get("quickDecision")?.as_object()?;
    let revision = q.get("revision")?.as_str()?;
    let summary = q.get("summary")?.as_str()?;
    let verb = match q.get("verb")?.as_str()? {
        "confirmOutline" => "confirmOutline",
        "approvePlan" => "approvePlan",
        "executeDraft" => "executeDraft",
        _ => return None,
    };
    let attention_id = field(row, "id")?;
    AttentionId::parse(attention_id).ok()?;
    if row["canAct"] != true
        || !match verb {
            "confirmOutline" => {
                row["source"] == "outline"
                    && row["kind"] == "outline_decision"
                    && row["outline"]["what"] == "pending"
                    && attention_id.starts_with("outline:p:")
            }
            "approvePlan" | "executeDraft" => {
                row["source"] == "permission"
                    && row["kind"] == "plan_approval"
                    && row["toolName"] == "ExitPlanMode"
                    && attention_id.starts_with("permission:")
            }
            _ => false,
        }
    {
        return None;
    }
    if revision.len() != 64
        || !revision.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || !(1..=120).contains(&summary.chars().count())
        || summary.trim().is_empty()
        || summary.chars().any(|c| c.is_control() || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
    {
        return None;
    }
    Some(Quick {
        attention_id: field(row, "id")?.to_owned(),
        revision: revision.to_owned(),
        verb,
        summary: summary.to_owned(),
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct OutlineTarget {
    pub space: String,
    pub pending: String,
    pub block: String,
}
/// Combine a bounded number of ACL-scoped pages. An incomplete scan never proves
/// absence. A short or even empty human-attention page can still have a cursor.
const MAX_PAGES: usize = 3;
pub(super) async fn pages<F, Fut>(mut read: F, filter: Option<NotificationFilter>) -> Result<Value>
where
    F: FnMut(ReadRoute) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let mut cursor = None;
    let mut seen = BTreeSet::new();
    let mut all = Vec::new();
    for _ in 0..MAX_PAGES {
        let route = match filter {
            Some(filter) => ReadRoute::Notifications {
                filter,
                cursor,
                limit: PAGE as u16,
            },
            None => ReadRoute::HumanAttention {
                cursor,
                limit: PAGE as u16,
            },
        };
        let mut v = read(route).await?;
        let (rows, more) = items(&v)?;
        if rows.len() > PAGE {
            return Err(NetError::Protocol);
        }
        all.append(v["items"].as_array_mut().ok_or(NetError::Protocol)?);
        let Some(next) = v["nextCursor"].as_str().filter(|_| more) else {
            return Ok(json!({"items":all,"nextCursor":null}));
        };
        if !seen.insert(next.to_owned()) || (filter.is_some() && next.len() > 512) {
            break;
        }
        cursor = Cursor::parse(next).ok();
        if cursor.is_none() {
            break;
        }
    }
    Ok(json!({"items":all,"nextCursor":"truncated"}))
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Offer {
    pub tool: &'static str,
    pub created: String,
}
impl Offer {
    /// The ordinary pending tool call is itself the one-shot request (not a plan
    /// revision, reflection, ask, permission rule or extension-defined operation).
    pub fn parse(row: &Value) -> Option<Self> {
        const TOOLS: &[&str] = &[
            "Read",
            "Glob",
            "Grep",
            "Edit",
            "Write",
            "Bash",
            "WebFetch",
            "StructView",
            "StructSed",
        ];
        let tool = *TOOLS.iter().find(|&&name| row["toolName"] == name)?;
        let req = field(row, "requestId")?;
        let created = field(row, "createdAt")?;
        if row["source"] != "permission"
            || row["kind"] != "permission"
            || row["id"] != format!("permission:{req}")
            || row["toolCallId"] != req
            || row["canAct"] != true
            || row["blocking"] != true
            || ResourceId::parse(req).is_err()
            || ResourceId::parse(field(row, "narratorId")?).is_err()
            || !creation_stamp(created)
            || !plain(row)
        {
            return None;
        }
        Some(Self {
            tool,
            created: created.into(),
        })
    }
}
// The server's permissionStartedAt is an ISO UTC instant. Do not infer a
// creation/version fence from arbitrary text containing a 'T' and 'Z'.
fn creation_stamp(created: &str) -> bool {
    let template: &[u8] = match created.len() {
        20 => b"0000-00-00T00:00:00Z",
        24 => b"0000-00-00T00:00:00.000Z",
        _ => return false,
    };
    created.bytes().zip(template).all(|(actual, &pattern)| {
        if pattern == b'0' {
            actual.is_ascii_digit()
        } else {
            actual == pattern
        }
    })
}
// A new input, rule, changed plan or reflection needs its full interactive UI.
fn plain(v: &Value) -> bool {
    [
        "tooLarge",
        "requiresInput",
        "requiresAnswer",
        "requiresReview",
        "mutable",
        "backgroundTask",
        "parked",
    ]
    .into_iter()
    .all(|k| v.get(k).is_none_or(|v| v == false))
        && [
            "outline",
            "plan",
            "question",
            "questions",
            "answers",
            "reflection",
            "reflectionDeadline",
            "updatedPlan",
            "_planRoot",
            "_planSeq",
            "_planBaseSeq",
            "revision",
            "version",
        ]
        .into_iter()
        .all(|k| v[k].is_null())
        && v["mode"] != "outline"
        && v.get("pending").is_none_or(|value| value == true)
        && v.get("canAct").is_none_or(|value| value == true)
        && v.get("status").is_none_or(|value| value == "pending")
        && v.get("resolved").is_none_or(|value| value == false)
}
pub(super) fn exact_permission(v: &Value, n: &Notice) -> bool {
    let i = &v["item"];
    let p = &v["permission"];
    let Some(offer) = n.offer.as_ref() else {
        return false;
    };
    plain(v)
        && plain(p)
        && plain(&p["inputJson"])
        && Offer::parse(i).as_ref() == Some(offer)
        && i["narratorId"] == n.target
        && i["requestId"] == n.business
        && p["ownerNarratorId"] == n.target
        && p["id"] == n.business
        && p["toolName"] == offer.tool
        && field(p, "toolUseId").is_some()
        && p["inputJson"].is_object()
        && p.get("subagentNarratorId")
            .is_none_or(|id| id.is_null() || id == &n.target)
        && p.get("toolCallId").is_none_or(|id| id == &n.business)
        && p.get("suggestions")
            .is_none_or(|list| list.as_array().is_some_and(Vec::is_empty))
}

#[derive(Clone)]
pub(super) struct Notice {
    pub kind: &'static str,
    pub detail: &'static str,
    pub source: &'static str,
    pub business: String,
    pub target: String,
    pub seq: Option<u64>,
    pub attention_id: Option<String>,
    pub outline: Option<OutlineTarget>,
    pub quick: Option<Quick>,
    pub offer: Option<Offer>,
}
impl Notice {
    pub fn done(target: &str, revision: &str) -> Self {
        Self {
            kind: "done",
            detail: "done",
            source: "activity",
            business: revision.into(),
            target: target.into(),
            seq: None,
            offer: None,
            attention_id: None,
            outline: None,
            quick: None,
        }
    }
}
pub(super) struct Attention {
    rows: Vec<(Notice, Option<String>)>,
    pub count: u64,
    pub partial: bool,
}
fn attention_row(row: &Value) -> Option<(Notice, Option<String>)> {
    let req = field(row, "requestId")?;
    let row_id = field(row, "id")?;
    let source = row["source"].as_str()?;
    if AttentionId::parse(row_id).is_err() || row_id != format!("{source}:{req}") {
        return None;
    }
    let detail = match (source, row["kind"].as_str()?) {
        ("permission", "permission") => "permission",
        ("permission", "blocking_question") | ("question", "async_question") => "question",
        ("permission", "plan_approval") => "plan",
        ("permission", "reflection") => "reflection",
        ("outline", "outline_decision") if req.starts_with("q:") || req.starts_with("p:") => {
            "outline"
        }
        ("outline", "outline_digest") if req == "d:digest" => "outline",
        _ => return None,
    };
    let (target, tool) = if source == "outline" {
        // The session can be absent, hidden, or just the proposer. Never direct a
        // person to the proposer as if it were the pending change or question.
        let what = &row["outline"]["what"];
        let expected = match &req[..2] {
            "q:" => "questions",
            "p:" => "pending",
            _ => "digest",
        };
        if !what.is_null() && what != expected {
            return None;
        }
        (row_id, None)
    } else {
        (
            field(row, "narratorId")?,
            Some(field(row, "toolCallId")?.to_owned()),
        )
    };
    let business = match source {
        "permission" => req.to_owned(),
        // Question groups and digest IDs can recur. Use the server's bounded
        // creation stamp as part of a notification identity, never as authority.
        "outline" if !req.starts_with("p:") => match field(row, "createdAt") {
            Some(created) => format!("{row_id}@{created}"),
            None => row_id.to_owned(),
        },
        _ => row_id.to_owned(),
    };
    if !id(&business) {
        return None;
    }
    let outline = if source == "outline" && req.starts_with("p:") {
        let o = &row["outline"];
        match (
            field(o, "spaceId"),
            field(o, "pendingId"),
            field(o, "blockId").or_else(|| field(o, "pageId")),
        ) {
            (Some(space), Some(pending), Some(block)) => {
                if pending != &req[2..]
                    || [space, pending, block]
                        .iter()
                        .any(|v| ResourceId::parse(v).is_err())
                {
                    return None;
                }
                Some(OutlineTarget {
                    space: space.into(),
                    pending: pending.into(),
                    block: block.into(),
                })
            }
            _ => None,
        }
    } else {
        None
    };
    let quick = if detail == "plan" || outline.is_some() {
        quick(row)
    } else {
        None
    };
    Some((
        Notice {
            kind: "waiting",
            detail,
            source: "attention",
            business,
            target: target.into(),
            seq: None,
            attention_id: Some(row_id.to_owned()),
            outline,
            quick,
            offer: Offer::parse(row),
        },
        tool,
    ))
}
pub(super) fn attention(v: &Value) -> Result<Attention> {
    let (rows, mut partial) = items(v)?;
    let mut pending = BTreeMap::new();
    let mut duplicate = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for row in rows {
        let (Some(row_id), Some(can_act)) = (field(row, "id"), row["canAct"].as_bool()) else {
            partial = true;
            continue;
        };
        if !seen.insert(row_id) {
            partial = true;
            duplicate.insert(row_id);
            continue;
        }
        let Some(item) = attention_row(row) else {
            partial = true;
            continue;
        };
        if can_act && row["parked"] != true && row["backgroundTask"] != true {
            pending.insert(row_id, item);
        }
    }
    pending.retain(|id, _| !duplicate.contains(id));
    Ok(Attention {
        count: pending.len() as u64,
        rows: pending
            .into_values()
            .filter(|(n, _)| n.detail != "reflection")
            .collect(),
        partial,
    })
}

#[derive(Default)]
pub(super) struct Activities {
    permissions: BTreeSet<(String, String)>, // (decision-owner narrator, exact tool call)
    deferred: BTreeSet<(String, String)>,    // original recipient when a blocking ask becomes async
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
        if unread_only && read {
            continue;
        }
        let resolved = match row["sourceState"].as_str() {
            Some("active") => false,
            Some("resolved") if row["kind"] == "permission_request" => true,
            Some("resolved" | "gone") => continue,
            _ => {
                out.partial = true;
                continue;
            }
        };
        let Some(source) = field(row, "sourceKey") else {
            out.partial = true;
            continue;
        };
        let link = &row["link"];
        match (row["kind"].as_str(), link["type"].as_str()) {
            (Some("permission_request"), Some("narrator")) => {
                if let Some(n) =
                    field(link, "narratorId").filter(|n| field(row, "narratorId") == Some(*n))
                {
                    if resolved {
                        out.deferred.insert((n.into(), source.into()));
                    } else {
                        out.permissions.insert((n.into(), source.into()));
                    }
                } else {
                    out.partial = true;
                }
            }
            (Some("chat_message"), Some("chat_room")) => {
                if let Some(room) = field(link, "roomId") {
                    out.chats.insert((room.into(), source.into()));
                } else {
                    out.partial = true;
                }
            }
            (Some("subagent_message"), Some("narrator")) => {}
            _ => out.partial = true,
        }
    }
    Ok(out)
}
impl Activities {
    pub fn permits(&self, target: &str, request: &str) -> bool {
        let key = (target.to_owned(), request.to_owned());
        self.permissions.contains(&key) && !self.deferred.contains(&key)
    }
    pub fn has_chat(&self, target: &str, msg: &str) -> bool {
        self.chats.contains(&(target.to_owned(), msg.to_owned()))
    }
    pub fn chat_keys(&self) -> Vec<Value> {
        self.chats
            .iter()
            .map(|(r, m)| json!({"targetId":r,"businessId":m}))
            .collect()
    }
    pub fn room_candidates(&self) -> impl Iterator<Item = (&str, &str)> {
        self.chats.iter().map(|(r, m)| (r.as_str(), m.as_str()))
    }
}
impl Attention {
    pub fn keys(&self) -> Vec<Value> {
        self.rows
            .iter()
            .map(|(n, _)| json!({"targetId":n.target,"businessId":n.business}))
            .collect()
    }
    pub fn still_actionable(&self, known: &super::Known) -> bool {
        self.rows.iter().any(|(n, _)| {
            n.target == known.target
                && n.business == known.business
                && n.detail == known.detail
                && n.offer == known.offer
        })
    }
    pub fn targeted(&self, recipient: &Activities, owns: impl Fn(&str) -> bool) -> Vec<Notice> {
        self.rows
            .iter()
            .filter(|(n, tool)| match tool {
                Some(t) => {
                    let key = (n.target.clone(), t.clone());
                    recipient.permits(&n.target, t)
                        || (n.business.starts_with("question:")
                            && (recipient.deferred.contains(&key) || owns(&n.target)))
                }
                None => n.detail == "outline",
            })
            .map(|(n, _)| n.clone())
            .collect()
    }
}
pub(super) fn single_attention(item: &Value) -> Result<Notice> {
    let parsed = attention(&json!({"items":[item],"nextCursor":null}))?;
    if parsed.partial {
        return Err(NetError::Protocol);
    }
    parsed
        .rows
        .into_iter()
        .next()
        .map(|(n, _)| n)
        .ok_or(NetError::NotFound)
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
    deleted: BTreeSet<String>,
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
    let mut deleted = BTreeSet::new();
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
            if m["deletedAt"].as_str().is_some_and(creation_stamp) || m["deletedAt"].is_u64() {
                deleted.insert(msg.into());
            }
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
        deleted,
        incoming,
    })
}
impl ChatPage {
    pub fn deleted(&self, id: &str) -> bool {
        self.deleted.contains(id)
    }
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
                attention_id: None,
                outline: None,
                seq: Some(*seq),
                quick: None,
                offer: None,
            })
            .into_iter()
            .collect()
    }
}
