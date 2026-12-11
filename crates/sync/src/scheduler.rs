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
    discovered: BTreeSet<String>,
    undiscovered: usize,
    round: [usize; 4],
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
        self.discovered = completed.ids;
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
            .map(|s| (s.as_str(), Priority::RunningOrWaiting))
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
}
impl ActivityState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Waiting => "waiting",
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
#[derive(Deserialize)]
struct DiscoveredId {
    id: String,
    status: String,
}
/// Scope a pass to one verified connection. Drop it on authorization or deployment change.
pub struct Discovery {
    ids: BTreeSet<String>,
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
            ids: BTreeSet::new(),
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
        self.ids.extend(page.items.into_iter().map(|x| x.id));
        self.pages += 1;
        if !page.has_more || self.pages == self.max_pages {
            self.truncated |= page.has_more;
            self.state = match requested {
                ActivityState::Working => Some(ActivityState::Waiting),
                ActivityState::Waiting => None,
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
        self.ids.iter().map(String::as_str)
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
    fn ordered_messages_keep_visible_slots_and_rotate_overflow() {
        let mut scheduler = Scheduler::default();
        let mut demand = BTreeMap::from([
            ("visible".to_owned(), Priority::Visible),
            ("pin".to_owned(), Priority::Pinned),
            ("a".to_owned(), Priority::RunningOrWaiting),
            ("b".to_owned(), Priority::RunningOrWaiting),
            ("c".to_owned(), Priority::RunningOrWaiting),
            ("recent".to_owned(), Priority::Recent),
        ]);
        for expected in ["a", "b", "c", "a"] {
            assert_eq!(scheduler.messages(&demand, 3), ["visible", "pin", expected]);
        }
        demand.retain(|_, p| *p != Priority::RunningOrWaiting);
        assert_eq!(scheduler.messages(&demand, 3), ["visible", "pin", "recent"]);
        assert!(scheduler.messages(&demand, 0).is_empty());
    }
}
