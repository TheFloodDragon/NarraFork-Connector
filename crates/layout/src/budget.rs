use crate::store::{verified_stamp, Stamp};
use crate::{LayoutError, Result, VerifiedServer};
use std::collections::BTreeMap;

pub const HIDDEN_GRACE_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceClass {
    Desktop,
    Mobile,
}
impl DeviceClass {
    pub fn default_live_limit(self) -> usize {
        match self {
            Self::Desktop => 6,
            Self::Mobile => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostActivity {
    Foreground,
    Suspended,
    Locked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LiveHandle(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Reserved(LiveHandle),
    Existing(LiveHandle),
    ReleaseFirst(LiveHandle),
    Unavailable,
}

enum Resident {
    Blank,
    /// `None` covers visible and opening; neither is an automatic eviction candidate.
    Pane {
        pane: u32,
        server_id: String,
        stamp: Stamp,
        hidden_since: Option<u64>,
        discardable: bool,
    },
}

/// One owner for the entire application, including detached windows and empty prewarms.
/// A reservation already consumes a slot. No operation implicitly closes a WebView,
/// disposes its profile, reports page visibility, or sends a navigation.
pub struct LiveBudget {
    limit: usize,
    next: u64,
    activity: HostActivity,
    residents: BTreeMap<LiveHandle, Resident>,
}

impl LiveBudget {
    pub fn new(device: DeviceClass) -> Self {
        Self {
            limit: device.default_live_limit(),
            next: 1,
            activity: HostActivity::Foreground,
            residents: BTreeMap::new(),
        }
    }
    pub fn limit(&self) -> usize {
        self.limit
    }
    pub fn occupied(&self) -> usize {
        self.residents.len()
    }
    pub fn set_activity(&mut self, activity: HostActivity) {
        self.activity = activity;
    }
    /// Lowering the limit never kills a visible page or a user's draft. Until enough
    /// confirmed releases arrive the planner refuses all further allocations.
    pub fn set_limit(&mut self, limit: usize) -> Result<()> {
        if !(1..=64).contains(&limit) {
            return Err(LayoutError::Invalid("invalid global live limit"));
        }
        self.limit = limit;
        Ok(())
    }
    fn allocate(&mut self, resident: Resident) -> Admission {
        let handle = LiveHandle(self.next);
        let Some(next) = self.next.checked_add(1) else {
            return Admission::Unavailable;
        };
        self.next = next;
        self.residents.insert(handle, resident);
        Admission::Reserved(handle)
    }
    /// Call only for a real visible user demand after checking its native identity. An
    /// existing hidden page remains hidden until a real native visibility event arrives.
    pub fn request_visible(&mut self, pane: u32, server: &VerifiedServer) -> Admission {
        if pane == 0 || self.activity != HostActivity::Foreground {
            return Admission::Unavailable;
        }
        let Ok(scope) = verified_stamp(server) else {
            return Admission::Unavailable;
        };
        for (&h, r) in &self.residents {
            if let Resident::Pane {
                pane: id,
                server_id,
                stamp,
                ..
            } = r
            {
                if *id == pane {
                    return if stamp == &scope && server_id == &server.server_id {
                        Admission::Existing(h)
                    } else {
                        Admission::Unavailable
                    };
                }
            }
        }
        if self.occupied() >= self.limit {
            return self
                .candidates(0, true)
                .first()
                .copied()
                .map(Admission::ReleaseFirst)
                .unwrap_or(Admission::Unavailable);
        }
        self.allocate(Resident::Pane {
            pane,
            server_id: server.server_id.clone(),
            stamp: scope,
            hidden_since: None,
            discardable: false,
        })
    }
    /// At most one empty, unbound kernel and no hidden session. Deliberately no route,
    /// server, account or URL parameter; never instantiates a real page in the background.
    pub fn request_blank(&mut self) -> Admission {
        if self.activity != HostActivity::Foreground
            || self.occupied() >= self.limit
            || self.residents.values().any(|r| {
                matches!(
                    r,
                    Resident::Blank
                        | Resident::Pane {
                            hidden_since: Some(_),
                            ..
                        }
                )
            })
        {
            return Admission::Unavailable;
        }
        self.allocate(Resident::Blank)
    }
    /// `discardable` means host-confirmed safe to close. Unknown or dirty is false.
    /// Repeated hide observations must not restart the grace timer. No fake page events.
    pub fn hidden(&mut self, h: LiveHandle, now_ms: u64, discardable: bool) -> Result<()> {
        let Some(Resident::Pane {
            hidden_since,
            discardable: safe,
            ..
        }) = self.residents.get_mut(&h)
        else {
            return Err(LayoutError::NotFound);
        };
        hidden_since.get_or_insert(now_ms);
        *safe = discardable;
        Ok(())
    }
    pub fn shown(&mut self, h: LiveHandle) -> Result<()> {
        let Some(Resident::Pane {
            hidden_since,
            discardable,
            ..
        }) = self.residents.get_mut(&h)
        else {
            return Err(LayoutError::NotFound);
        };
        *hidden_since = None;
        *discardable = false;
        Ok(())
    }
    fn candidates(&self, now_ms: u64, urgent: bool) -> Vec<LiveHandle> {
        let mut items: Vec<_> = self
            .residents
            .iter()
            .filter_map(|(&h, r)| match *r {
                Resident::Blank if urgent => Some((0, 0, h)),
                Resident::Pane {
                    hidden_since: Some(stamp),
                    discardable: true,
                    ..
                } if urgent || now_ms.saturating_sub(stamp) >= HIDDEN_GRACE_MS => {
                    Some((1, stamp, h))
                }
                _ => None,
            })
            .collect();
        items.sort_unstable();
        items.into_iter().map(|(_, _, h)| h).collect()
    }
    /// Suggestions only: confirm current visibility and close vetoes immediately before
    /// destroying a native view. Send `released` only after destruction (or failed open).
    pub fn reclaim(&self, monotonic_ms: u64, memory_pressure: bool) -> Vec<LiveHandle> {
        self.candidates(
            monotonic_ms,
            memory_pressure
                || self.activity != HostActivity::Foreground
                || self.occupied() > self.limit,
        )
    }
    pub fn released(&mut self, h: LiveHandle) -> bool {
        self.residents.remove(&h).is_some()
    }

    /// Enumerate the old identity's handles for host-side hide/destroy on logout. They
    /// still occupy quota until released; a new account can never reuse such a handle.
    pub fn handles_for_server(&self, server: &str) -> Vec<LiveHandle> {
        self.residents
            .iter()
            .filter_map(|(&h, r)| {
                matches!(r, Resident::Pane { server_id, .. } if server_id == server).then_some(h)
            })
            .collect()
    }
}
