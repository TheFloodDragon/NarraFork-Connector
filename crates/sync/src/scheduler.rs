//! Read-only demand and bounded discovery for one selected, verified NF. This layer cannot
//! emit arbitrary frames, presence, or read receipts. The network owner opens one socket.
use crate::{model::valid_id, Protocol, SyncError};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Device {
    Desktop,
    Mobile,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Priority {
    Visible,
    Pinned,
    RunningOrWaiting,
    CompletedUnread,
    Recent,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterestKind {
    Messages,
    Activity,
}
#[derive(Default)]
pub struct Schedule {
    pub messages: Vec<String>,
    pub activity: Vec<String>,
    pub untracked: usize,
    pub undiscovered: usize,
}

/// References are keyed locally (multiple panes can independently retain the same narrator).
#[derive(Default)]
pub struct Scheduler {
    refs: BTreeMap<u64, (String, Priority)>,
    discovered: BTreeMap<String, Priority>,
    undiscovered: usize,
    round: [usize; 5],
}
impl Scheduler {
    pub fn retain(
        &mut self,
        local_ref: u64,
        narrator: &str,
        priority: Priority,
    ) -> Result<(), SyncError> {
        if !valid_id(narrator) || local_ref == 0 {
            return Err(SyncError::Invalid);
        }
        if self.refs.len() >= 4096 && !self.refs.contains_key(&local_ref) {
            return Err(SyncError::BackPressure);
        }
        self.refs.insert(local_ref, (narrator.to_owned(), priority));
        Ok(())
    }
    pub fn release(&mut self, local_ref: u64) {
        self.refs.remove(&local_ref);
    }
    pub fn replace_discovery(&mut self, completed: Discovery) {
        self.undiscovered = completed.remaining();
        let priority = completed.priority;
        self.discovered = completed.ids.into_keys().map(|id| (id, priority)).collect();
    }
    /// Plan from a source-aware ledger at the service boundary. Its keys are already
    /// deduplicated and denied objects are filtered before they can consume a slot.
    /// Visible subscriptions keep stable precedence; only overflowing non-visible
    /// groups rotate. The service calls this on demand changes and scheduling quanta.
    pub fn messages(&mut self, demand: &BTreeMap<String, Priority>, limit: usize) -> Vec<String> {
        let mut out = Vec::new();
        for class in [
            Priority::Visible,
            Priority::Pinned,
            Priority::RunningOrWaiting,
            Priority::CompletedUnread,
            Priority::Recent,
        ] {
            let space = limit.saturating_sub(out.len());
            if space == 0 {
                break;
            }
            let group: Vec<_> = demand
                .iter()
                .filter_map(|(id, &p)| (p == class).then_some(id))
                .collect();
            if group.len() <= space {
                out.extend(group.into_iter().cloned());
            } else {
                let ix = class as usize;
                let start = if class == Priority::Visible {
                    0
                } else {
                    self.round[ix] % group.len()
                };
                out.extend(
                    group
                        .iter()
                        .cycle()
                        .skip(start)
                        .take(space)
                        .map(|id| (*id).clone()),
                );
                if class != Priority::Visible {
                    self.round[ix] = (start + space) % group.len();
                }
            }
        }
        out
    }
    /// Call once per scheduling quantum, not on every incoming frame: one noisy narrator
    /// must not keep a slot by producing messages. Rotation is inside each priority class.
    pub fn plan(
        &mut self,
        device: Device,
        protocol: Option<Protocol>,
        activity_proven: bool,
        selected_online: bool,
    ) -> Schedule {
        let mut unique: BTreeMap<&str, Priority> = self
            .discovered
            .iter()
            .map(|(id, &priority)| (id.as_str(), priority))
            .collect();
        for (id, p) in self.refs.values() {
            unique
                .entry(id)
                .and_modify(|v| *v = (*v).min(*p))
                .or_insert(*p);
        }
        let mut out = Schedule {
            undiscovered: self.undiscovered,
            ..Default::default()
        };
        if protocol.is_none() || !selected_online {
            out.untracked = unique.len();
            return out;
        }
        let (hot, total) = match (protocol, device) {
            (Some(Protocol::Tree), _) => (5, 5),
            (_, Device::Desktop) => (12, 48),
            (_, Device::Mobile) => (6, 16),
        };
        let classes = [
            Priority::Visible,
            Priority::Pinned,
            Priority::RunningOrWaiting,
            Priority::CompletedUnread,
            Priority::Recent,
        ];
        for (index, class) in classes.iter().enumerate() {
            let group: Vec<_> = unique
                .iter()
                .filter(|(_, p)| p == &class)
                .map(|(id, _)| *id)
                .collect();
            if group.is_empty() {
                continue;
            }
            let start = self.round[index] % group.len();
            for id in group.iter().cycle().skip(start).take(group.len()) {
                if out.messages.len() < hot {
                    out.messages.push((*id).to_owned())
                } else if protocol == Some(Protocol::Blocks)
                    && activity_proven
                    && out.messages.len() + out.activity.len() < total
                {
                    out.activity.push((*id).to_owned())
                } else {
                    out.untracked += 1;
                }
            }
            self.round[index] = (start + 1) % group.len();
        }
        out
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum ActivityState {
    Working,
    Waiting,
    Idle,
}
impl ActivityState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
        }
    }
}
/// The caller can only perform GET `api/narrators?standalone=all&status=...&limit=...`
/// plus the server-supplied opaque cursor. One pass per state; never a `list` subscription.
pub struct DiscoveryRequest<'a> {
    pub state: ActivityState,
    pub limit: u8,
    pub cursor: Option<&'a str>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveryWire {
    items: Vec<DiscoveredId>,
    has_more: bool,
    next_cursor: Option<String>,
    total_count: usize,
}
// Optional fields must not make working/waiting discovery depend on a newer NF schema.
// Untrusted auxiliary data is discarded as soon as the solicited page has been classified.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveredId {
    id: String,
    status: String,
    #[serde(default)]
    substatus: serde_json::Value,
    #[serde(default)]
    error_message: serde_json::Value,
    #[serde(default)]
    last_stop_reason: serde_json::Value,
    #[serde(default)]
    owner_user_id: serde_json::Value,
    #[serde(default)]
    is_background: serde_json::Value,
    #[serde(default)]
    parked: serde_json::Value,
    #[serde(default)]
    background_work_active: serde_json::Value,
    #[serde(default)]
    active_background_work_count: serde_json::Value,
    #[serde(default)]
    active_background_task_count: serde_json::Value,
    #[serde(default)]
    message_version: serde_json::Value,
    #[serde(default)]
    last_message_at: serde_json::Value,
    #[serde(default)]
    updated_at: serde_json::Value,
}
#[derive(Default)]
pub struct Candidate {
    /// Only a bounded server version/time, never a title, path, draft or error string.
    pub revision: Option<String>,
    /// Without explicit occupancy evidence a legacy unread row may warm, not alert.
    pub work_finished: bool,
    /// Only used while publishing this pass. Never establishes a persistent cache grant.
    owner: Option<String>,
}
impl Candidate {
    pub fn owned_by(&self, subject: &str) -> bool {
        self.owner.as_deref() == Some(subject)
    }
}
enum IdleStatus {
    Unread(Candidate),
    Excluded,
}
impl DiscoveredId {
    fn owner(&self) -> Option<String> {
        self.owner_user_id
            .as_str()
            .filter(|id| valid_id(id))
            .map(str::to_owned)
    }
    fn revision(&self) -> Option<String> {
        if let Some(version) = self.message_version.as_u64().filter(|&v| v > 0) {
            return Some(version.to_string());
        }
        [&self.last_message_at, &self.updated_at]
            .into_iter()
            .filter_map(serde_json::Value::as_str)
            .find(|s| {
                (19..=40).contains(&s.len())
                    && s.as_bytes()[4] == b'-'
                    && s.as_bytes()[7] == b'-'
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || b"-+T:Z. ".contains(&b))
            })
            // Keep a legacy timestamp usable as an opaque local inbox identifier.
            .map(|s| s.replace(' ', "T").replace('+', "_"))
    }
    fn idle_status(&self) -> Option<IdleStatus> {
        // Current lists use an array. Older projections can contain its JSON encoding;
        // never match substrings, truthy values or malformed tags as unread evidence.
        let decoded;
        let tags = if let Some(raw) = self.substatus.as_str() {
            if raw.len() > 4096 {
                return None;
            }
            decoded = serde_json::from_str::<serde_json::Value>(raw).ok()?;
            decoded.as_array()?
        } else {
            self.substatus.as_array()?
        };
        let mut unread = false;
        for tag in tags {
            match tag.as_str()? {
                "unread" => unread = true,
                "error" | "interrupted" | "payment_required" | "quota_exhausted"
                | "model_unavailable" | "queued" | "taken_over" | "parked" => {
                    return Some(IdleStatus::Excluded)
                }
                _ => {}
            }
        }
        if !unread
            || (!self.is_background.is_null() && self.is_background.as_bool()?)
            || (!self.parked.is_null() && self.parked.as_bool()?)
            || (!self.background_work_active.is_null() && self.background_work_active.as_bool()?)
            || (!self.error_message.is_null() && !self.error_message.as_str()?.is_empty())
            || matches!(
                self.last_stop_reason.as_str(),
                Some("error" | "user_interrupt")
            )
        {
            return Some(IdleStatus::Excluded);
        }
        // Service processes alone do not keep a foreground turn running.
        let work = if self.active_background_work_count.is_null() {
            &self.active_background_task_count
        } else {
            &self.active_background_work_count
        };
        if !work.is_null() && work.as_u64()? != 0 {
            return Some(IdleStatus::Excluded);
        }
        Some(IdleStatus::Unread(Candidate {
            owner: self.owner(),
            revision: self.revision(),
            work_finished: (work.as_u64() == Some(0) || self.background_work_active == false)
                && !tags.iter().any(|tag| tag == "suspended"),
        }))
    }
}
/// Scope a pass to one verified connection. Drop it on authorization or deployment change.
pub struct Discovery {
    priority: Priority,
    ids: BTreeMap<String, Candidate>,
    excluded: BTreeSet<String>,
    seen_cursors: HashSet<String>,
    state: Option<ActivityState>,
    cursor: Option<String>,
    pages: usize,
    seen: [usize; 2],
    totals: [usize; 2],
    max_pages: usize,
    truncated: bool,
}
impl Discovery {
    pub fn new(max_pages_per_state: usize) -> Result<Self, SyncError> {
        if !(1..=64).contains(&max_pages_per_state) {
            return Err(SyncError::Invalid);
        }
        Ok(Self {
            priority: Priority::RunningOrWaiting,
            ids: BTreeMap::new(),
            excluded: BTreeSet::new(),
            seen_cursors: HashSet::new(),
            state: Some(ActivityState::Working),
            cursor: None,
            pages: 0,
            seen: [0; 2],
            totals: [0; 2],
            max_pages: max_pages_per_state,
            truncated: false,
        })
    }
    /// Keep this optional pass separate: older deployments may ignore `idle` or omit
    /// substatus. A bad page cannot roll back a successful working/waiting pass.
    pub fn unread(max_pages: usize) -> Result<Self, SyncError> {
        Ok(Self {
            state: Some(ActivityState::Idle),
            priority: Priority::CompletedUnread,
            ..Self::new(max_pages)?
        })
    }
    pub fn next_request(&self) -> Option<DiscoveryRequest<'_>> {
        self.state.map(|state| DiscoveryRequest {
            state,
            limit: 40,
            cursor: self.cursor.as_deref(),
        })
    }
    /// Only a solicited successful authorized response, never raw discovery objects in storage.
    pub fn accept(
        &mut self,
        requested: ActivityState,
        requested_cursor: Option<&str>,
        body: &[u8],
    ) -> Result<(), SyncError> {
        if self.state != Some(requested) || self.cursor.as_deref() != requested_cursor {
            return Err(SyncError::Stale);
        }
        if body.len() > 2 * 1024 * 1024 {
            return Err(SyncError::BackPressure);
        }
        let page: DiscoveryWire =
            serde_json::from_slice(body).map_err(|_| SyncError::Unsupported)?;
        if page.items.len() > 40
            || page.total_count < page.items.len()
            || page.has_more != page.next_cursor.is_some()
            || page.has_more && page.items.is_empty()
        {
            return Err(SyncError::Unsupported);
        }
        if page
            .items
            .iter()
            .any(|i| !valid_id(&i.id) || i.status != requested.as_str())
        {
            return Err(SyncError::Unsupported);
        }
        if let Some(c) = page.next_cursor.as_deref() {
            if c.is_empty()
                || c.len() > 2048
                || !c
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || self.seen_cursors.contains(c)
            {
                return Err(SyncError::NeedsRefresh);
            }
        }
        let ix = usize::from(requested == ActivityState::Waiting);
        self.totals[ix] = page.total_count;
        self.seen[ix] = self.seen[ix].saturating_add(page.items.len());
        for row in page.items {
            if requested != ActivityState::Idle {
                let revision = row.revision();
                let owner = row.owner();
                self.ids.insert(
                    row.id,
                    Candidate {
                        owner,
                        revision,
                        work_finished: false,
                    },
                );
                continue;
            }
            match row.idle_status() {
                Some(IdleStatus::Unread(candidate)) if !self.excluded.contains(&row.id) => {
                    self.ids.entry(row.id).or_insert(candidate);
                }
                Some(IdleStatus::Excluded) => {
                    // Conflicting pages cannot resurrect an explicitly read or failed turn.
                    self.ids.remove(&row.id);
                    self.excluded.insert(row.id);
                }
                None => self.truncated = true,
                _ => {}
            }
        }
        self.pages += 1;
        if !page.has_more || self.pages == self.max_pages {
            self.truncated |= page.has_more;
            self.state = match requested {
                ActivityState::Working => Some(ActivityState::Waiting),
                ActivityState::Waiting | ActivityState::Idle => None,
            };
            self.cursor = None;
            self.seen_cursors.clear();
            self.pages = 0;
        } else {
            self.cursor = page.next_cursor;
            if let Some(c) = self.cursor.as_ref() {
                self.seen_cursors.insert(c.clone());
            }
        }
        Ok(())
    }
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.ids.keys().map(String::as_str)
    }
    pub fn contains(&self, id: &str) -> bool {
        self.ids.contains_key(id)
    }
    pub fn candidates(&self) -> impl Iterator<Item = (&str, &Candidate)> {
        self.ids.iter().map(|(id, c)| (id.as_str(), c))
    }
    /// Explicitly read, failed, interrupted or still busy. Missing fields/pages do not count.
    pub fn excluded(&self) -> impl Iterator<Item = &str> {
        self.excluded.iter().map(String::as_str)
    }
    pub fn remaining(&self) -> usize {
        self.totals[0]
            .saturating_sub(self.seen[0])
            .saturating_add(self.totals[1].saturating_sub(self.seen[1]))
    }
    pub fn truncated(&self) -> bool {
        self.truncated || self.state.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unread_filters_exact_status_tags_and_background_work_without_losing_pages() {
        let mut d = Discovery::unread(2).unwrap();
        assert_eq!(d.next_request().unwrap().state, ActivityState::Idle);
        let body = serde_json::json!({"items":[
            {"id":"ok","status":"idle","substatus":["unread","compacting"],"errorMessage":null,
             "activeBackgroundWorkCount":0,"activeBackgroundTaskCount":2,"messageVersion":7},
            {"id":"legacy","status":"idle","substatus":"[\"unread\",\"suspended\"]"},
            {"id":"busy","status":"idle","substatus":["unread"],"activeBackgroundTaskCount":1},
            {"id":"error","status":"idle","substatus":["unread","error"]},
            {"id":"failed","status":"idle","substatus":["unread"],"errorMessage":"redacted"},
            {"id":"interrupted","status":"idle","substatus":["unread"],"lastStopReason":"user_interrupt"},
            {"id":"read","status":"idle","substatus":[]},
            {"id":"parked","status":"idle","substatus":["unread","parked"]},
            {"id":"partial","status":"idle","substatus":["almost_unread"]},
            {"id":"missing","status":"idle"},
            {"id":"bad","status":"idle","substatus":"unread"},
            {"id":"invalid","status":"idle","substatus":["unread",1]},
            {"id":"conflict","status":"idle","substatus":["unread"]}
        ],"totalCount":16,"hasMore":true,"nextCursor":"next"});
        d.accept(
            ActivityState::Idle,
            None,
            &serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        assert_eq!(d.next_request().unwrap().cursor, Some("next"));
        let more = serde_json::json!({"items":[
            {"id":"conflict","status":"idle","substatus":[]},
            {"id":"ok","status":"idle","substatus":["unread"]}
        ],"totalCount":16,"hasMore":true,"nextCursor":"unseen"});
        d.accept(
            ActivityState::Idle,
            Some("next"),
            &serde_json::to_vec(&more).unwrap(),
        )
        .unwrap();
        assert!(d.next_request().is_none() && d.truncated());
        assert_eq!(d.ids().collect::<Vec<_>>(), ["legacy", "ok"]);
        assert_eq!(d.remaining(), 1); // raw idle rows count, not inferred unread
        assert_eq!(d.ids["ok"].revision.as_deref(), Some("7"));
        assert!(d.ids["ok"].work_finished && !d.ids["legacy"].work_finished);
        assert!(!d.excluded.contains("missing") && !d.excluded.contains("invalid"));
        assert!(d.excluded.contains("conflict") && d.excluded.contains("failed"));
    }
    #[test]
    fn background_and_parked_rows_cannot_supply_completion_or_ownership_hints() {
        let mut d = Discovery::unread(1).unwrap();
        let rows = serde_json::json!({"items":[
            {"id":"own","status":"idle","ownerUserId":"me","substatus":["unread"],"updatedAt":"2026-01-01T12:33:02.000Z", "activeBackgroundTaskCount":0},
            {"id":"b","status":"idle","isBackground":true,"substatus":["unread"]},
            {"id":"c","status":"idle","parked":true,"substatus":["unread"]},
            {"id":"d","status":"idle","backgroundWorkActive":true,"substatus":["unread"]},
            {"id":"e","status":"idle","activeBackgroundWorkCount":-1,"substatus":["unread"]}
        ],"hasMore":false,"totalCount":5});
        d.accept(
            ActivityState::Idle,
            None,
            &serde_json::to_vec(&rows).unwrap(),
        )
        .unwrap();
        assert_eq!(d.ids().collect::<Vec<_>>(), ["own"]);
        let own = &d.ids["own"];
        assert!(own.work_finished && own.owned_by("me") && !own.owned_by("other"));
        assert_eq!(own.revision.as_deref(), Some("2026-01-01T12:33:02.000Z"));
    }
    #[test]
    fn unread_rejects_unfiltered_servers_and_unsolicited_pages() {
        let mut d = Discovery::unread(1).unwrap();
        let working = br#"{"items":[{"id":"n","status":"working","substatus":["unread"]}],"totalCount":1,"hasMore":false}"#;
        assert_eq!(
            d.accept(ActivityState::Working, None, working),
            Err(SyncError::Stale)
        );
        assert_eq!(
            d.accept(ActivityState::Idle, None, working),
            Err(SyncError::Unsupported)
        );
        assert!(d.ids().next().is_none());
    }
    #[test]
    fn ordered_messages_keep_visible_slots_and_rotate_overflow() {
        let mut scheduler = Scheduler::default();
        let mut demand = BTreeMap::from([
            ("visible".to_owned(), Priority::Visible),
            ("pin".to_owned(), Priority::Pinned),
            ("a".to_owned(), Priority::RunningOrWaiting),
            ("b".to_owned(), Priority::RunningOrWaiting),
            ("c".to_owned(), Priority::RunningOrWaiting),
            ("unread".to_owned(), Priority::CompletedUnread),
            ("recent".to_owned(), Priority::Recent),
        ]);
        for expected in ["a", "b", "c", "a"] {
            assert_eq!(scheduler.messages(&demand, 3), ["visible", "pin", expected]);
        }
        demand.retain(|_, p| *p != Priority::RunningOrWaiting);
        assert_eq!(scheduler.messages(&demand, 3), ["visible", "pin", "unread"]);
        assert_eq!(
            scheduler.messages(&demand, 4),
            ["visible", "pin", "unread", "recent"]
        );
        assert!(scheduler.messages(&demand, 0).is_empty());
    }
}
