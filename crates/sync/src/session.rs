use crate::{
    model::*,
    scheduler::InterestKind,
    store::{Access, CachePolicy, CachedPage, DeviceState, Limits, ObjectPermit, Store},
    wire, SyncError,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[path = "location.rs"]
mod location;
#[path = "stream.rs"]
mod stream;
pub use location::LocationTicket;
pub use stream::{SocketScope, StreamView, Subscription};

const MAX_PANES: usize = 256;
const MAX_OPEN_PAGES: usize = 16;
const MAX_HISTORY_BYTES: usize = 8 * 1024 * 1024;
const READ_SECS: i64 = 15;
const ONLINE_PROOF_SECS: i64 = 15 * 60;

#[derive(Clone)]
pub struct Pane {
    id: u64,
    narrator: String,
}
impl Pane {
    pub fn epoch(&self) -> u64 {
        self.id
    }
    pub fn narrator_id(&self) -> &str {
        &self.narrator
    }
}
struct PaneState {
    key: PageKey,
    document: u64,
    ready: bool,
    fresh_read: bool,
    location: Option<(u64, i64)>,
    anchor: Option<(String, String)>,
    anchor_lost: bool,
    reading_earlier: bool,
    draft: bool,
}
#[derive(Clone)]
pub struct WindowRequest {
    pub narrator_id: String,
    pub before_seq: Option<i64>,
    pub limit: u8,
    pub message_version: Option<u64>,
}
#[derive(Clone)]
pub struct ReadTicket {
    id: u64,
    pane: Pane,
    key: PageKey,
    request: WindowRequest,
}
impl ReadTicket {
    pub fn request(&self) -> WindowRequest {
        self.request.clone()
    }
    pub fn request_id(&self) -> u64 {
        self.id
    }
}
struct Pending {
    pane: u64,
    narrator: String,
    key: PageKey,
    issued: i64,
    stamp: u64,
    documents: Vec<(u64, u64)>,
    permit: Option<ObjectPermit>,
}
/// A solicited response from the verified, non-redirecting first-party transport. Never serialize this.
pub struct HttpWindow<'a> {
    pub status: u16,
    pub content_type: &'a str,
    pub cache_control: Option<&'a str>,
    pub body: &'a [u8],
    pub retry_after_secs: Option<u64>,
}
impl<'a> HttpWindow<'a> {
    pub fn ok(body: &'a [u8], cache_control: Option<&'a str>) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            cache_control,
            body,
            retry_after_secs: None,
        }
    }
    pub fn status(status: u16) -> Self {
        Self {
            status,
            content_type: "",
            cache_control: None,
            body: &[],
            retry_after_secs: None,
        }
    }
}
// Only a current-session REST response may populate an online projection.
struct Loaded {
    page: WindowPage,
    overlay: Option<WindowPage>,
    confirmed: i64,
    gap: bool,
    seen: u64,
}
impl Loaded {
    fn expires_at(&self) -> i64 {
        self.confirmed.saturating_add(ONLINE_PROOF_SECS)
    }
    fn fresh_at(&self, now: i64) -> bool {
        self.confirmed <= now && now < self.expires_at()
    }
}
struct Object {
    class: AccessClass,
    volatile: bool,
    denied: bool,
    unsupported: bool,
    stamp: u64,
    protocol: Option<Protocol>,
    pages: BTreeMap<PageKey, Loaded>,
    known_edges: BTreeSet<i64>,
    children: Vec<wire::ChildGrant>,
    sub: Option<stream::Sub>,
    live: stream::Live,
}
impl Object {
    fn new(class: AccessClass) -> Self {
        Self {
            class,
            volatile: class != AccessClass::OwnedOrdinary,
            denied: false,
            unsupported: false,
            stamp: 0,
            protocol: None,
            pages: BTreeMap::new(),
            known_edges: BTreeSet::new(),
            children: vec![],
            sub: None,
            live: Default::default(),
        }
    }
    fn clear(&mut self) {
        self.pages.clear();
        self.known_edges.clear();
        self.sub = None;
        self.live = Default::default();
        self.children = Vec::new();
        self.protocol = None;
        self.stamp = self.stamp.saturating_add(1);
    }
    fn cache_allowed(&self) -> bool {
        self.class == AccessClass::OwnedOrdinary && !self.volatile
    }
}
/// One verified NF/identity; not `Sync`. A worker serializes reads, socket events and privacy transitions.
pub struct Session {
    identity: Identity,
    store: Option<Store>,
    frozen: bool,
    cache_needs_purge: bool,
    online: bool,
    unsupported: bool,
    last_now: i64,
    // Configured offline lease, used only to interpret Cache-Control. Store enforces expiry.
    lease: i64,
    backoff: i64,
    revision: u64,
    panes: BTreeMap<u64, (String, PaneState)>,
    objects: BTreeMap<String, Object>,
    // Tail receipts issued in this Session; mounting a volume alone must never
    // make a previously revoked (but still physically present) snapshot visible.
    cache_writes: BTreeMap<String, i64>,
    pending: BTreeMap<u64, Pending>,
    refresh: VecDeque<(String, PageKey)>,
    socket: Option<u64>,
    ws_queue: VecDeque<stream::QueuedFrame>,
    ws_bytes: usize,
}
impl Session {
    /// Only for current verified identity. Without an OS-backed store there is no offline preview.
    pub fn memory(identity: Identity) -> Self {
        Self {
            identity,
            store: None,
            frozen: false,
            cache_needs_purge: false,
            online: true,
            unsupported: false,
            last_now: 0,
            lease: 0,
            backoff: 0,
            revision: 0,
            panes: BTreeMap::new(),
            objects: BTreeMap::new(),
            cache_writes: BTreeMap::new(),
            pending: BTreeMap::new(),
            refresh: VecDeque::new(),
            socket: None,
            ws_queue: VecDeque::new(),
            ws_bytes: 0,
        }
    }
    pub fn with_store(identity: Identity, store: Store, now: i64) -> Result<Self, SyncError> {
        if now < 0 {
            return Err(SyncError::Invalid);
        }
        let a = Access::new(&identity, now, DeviceState::Unlocked);
        match store.bind(a) {
            Ok(()) => {}
            Err(crate::store::StoreError::Frozen) => store
                .resume_after_revalidation(a)
                .map_err(|_| SyncError::Storage)?,
            Err(_) => return Err(SyncError::Storage),
        }
        let configured = store.effective_limits(a).map_err(|_| SyncError::Storage)?;
        let mut s = Self::memory(identity);
        s.store = Some(store);
        s.lease = configured.lease_secs as i64;
        s.last_now = now;
        Ok(s)
    }
    /// Cancel existing write permits. Store applies the new offline policy, but it
    /// does not change the lifetime of a current REST projection or its WS proof.
    pub fn set_cache_limits(&mut self, limits: Limits, now: i64) -> Result<(), SyncError> {
        self.time(now)?;
        if let Some(store) = &self.store {
            if store
                .set_identity_limits(
                    Access::new(&self.identity, now, DeviceState::Unlocked),
                    Some(limits),
                )
                .is_err()
            {
                self.freeze_memory();
                return Err(SyncError::Storage);
            }
        }
        self.lease = limits.lease_secs.min(Limits::default().lease_secs) as i64;
        for (_, pending) in std::mem::take(&mut self.pending) {
            self.queue(&pending.narrator, pending.key);
        }
        for (_, state) in self.panes.values_mut() {
            state.location = None;
        }
        self.touch();
        Ok(())
    }
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    fn time(&mut self, now: i64) -> Result<(), SyncError> {
        if now < 0 || now < self.last_now {
            self.freeze_memory();
            return Err(SyncError::Locked);
        }
        if now != self.last_now {
            self.last_now = now;
            self.expire_online(now);
        }
        Ok(())
    }
    fn expire_online(&mut self, now: i64) {
        let mut expired = Vec::new();
        for (n, o) in &mut self.objects {
            let mut lost_tail = false;
            o.pages.retain(|key, page| {
                if page.fresh_at(now) {
                    return true;
                }
                expired.push((n.clone(), *key));
                lost_tail |= *key == PageKey::Tail;
                false
            });
            if lost_tail {
                o.live.clear();
                if let Some(sub) = &mut o.sub {
                    sub.expired = true;
                }
            }
        }
        if expired.is_empty() {
            return;
        }
        let tails = expired
            .iter()
            .filter_map(|(n, key)| (*key == PageKey::Tail).then_some(n.as_str()))
            .collect();
        self.discard_expired_frames(&tails);
        for (n, key) in expired {
            for (_, state) in self.panes.values_mut().filter(|(name, _)| name == &n) {
                if state.key == key {
                    state.fresh_read = false;
                    state.ready = false;
                }
                if key == PageKey::Tail {
                    state.location = None;
                }
            }
            // An already-in-flight revalidation can still replace the expired proof.
            if !self
                .pending
                .values()
                .any(|p| p.narrator == n && p.key == key)
            {
                self.queue(&n, key);
            }
        }
        self.touch();
    }
    fn touch(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }
    fn in_flight(&self, now: i64) -> usize {
        self.pending.len()
            + self
                .panes
                .values()
                .filter(|(_, s)| {
                    s.location
                        .is_some_and(|(_, at)| now.saturating_sub(at) < READ_SECS)
                })
                .count()
    }
    fn check_pane(&self, p: &Pane) -> Result<(), SyncError> {
        if self.panes.get(&p.id).is_some_and(|(n, _)| n == &p.narrator) {
            Ok(())
        } else {
            Err(SyncError::Stale)
        }
    }
    fn queue(&mut self, n: &str, k: PageKey) {
        if self.panes.values().any(|(name, _)| name == n)
            && !self
                .refresh
                .iter()
                .any(|(name, key)| name == n && *key == k)
        {
            self.refresh.push_back((n.to_owned(), k));
        }
    }
    fn clear_ready(&mut self, n: &str) {
        for (name, state) in self.panes.values_mut() {
            if name == n {
                state.fresh_read = false;
                state.ready = false;
            }
        }
    }
    fn invalidate_disk(&mut self, n: &str, now: i64) -> Result<(), SyncError> {
        self.cache_writes.remove(n);
        if let Some(db) = &mut self.store {
            let a = Access::new(&self.identity, now, DeviceState::Unlocked);
            if db.invalidate_object(a, n).is_err() {
                // Do not restore a possibly revoked snapshot after a transient failure,
                // even if the last pane (and its in-memory denial marker) is gone.
                self.cache_needs_purge = true;
                self.freeze_memory();
                return Err(SyncError::Storage);
            }
        }
        Ok(())
    }
    fn freeze_memory(&mut self) {
        self.frozen = true;
        self.cache_writes.clear();
        self.disconnect();
    }
    fn clear_runtime(&mut self) {
        self.socket = None;
        self.pending.clear();
        self.refresh = VecDeque::new();
        self.ws_queue = VecDeque::new();
        self.ws_bytes = 0;
        for obj in self.objects.values_mut() {
            obj.clear();
        }
        for (_, s) in self.panes.values_mut() {
            s.document = 0;
            s.fresh_read = false;
            s.ready = false;
            s.location = None;
        }
    }
    /// Both 401 and device lock close the read gate before a potentially failing disk operation.
    pub fn lock(&mut self, now: i64) -> Result<(), SyncError> {
        self.freeze_memory();
        if let Some(db) = &mut self.store {
            db.freeze(Access::new(&self.identity, now, DeviceState::Unlocked))
                .map_err(|_| SyncError::Storage)?;
        }
        Ok(())
    }
    pub fn logout(&mut self, now: i64) -> Result<(), SyncError> {
        self.freeze_memory();
        if let Some(db) = &mut self.store {
            db.logout(Access::new(&self.identity, now, DeviceState::Unlocked))
                .map_err(|_| SyncError::Storage)?;
        }
        self.panes.clear();
        self.objects.clear();
        Ok(())
    }
    /// Reconnect only after an independent current `/me`. A new auth epoch needs a new Session.
    pub fn reconnect(&mut self, verified: &Identity, now: i64) -> Result<(), SyncError> {
        self.time(now)?;
        if verified != &self.identity {
            self.freeze_memory();
            return Err(SyncError::Denied);
        }
        if self.frozen {
            if let Some(db) = &self.store {
                let access = Access::new(&self.identity, now, DeviceState::Unlocked);
                if self.cache_needs_purge {
                    db.clear_identity_cache(access)
                        .map_err(|_| SyncError::Storage)?;
                }
                db.resume_after_revalidation(access)
                    .map_err(|_| SyncError::Storage)?;
            }
            self.cache_needs_purge = false;
        }
        if self.online {
            self.clear_runtime();
        }
        self.frozen = false;
        self.online = true;
        self.mark_all_gaps();
        Ok(())
    }
    /// Upper bound for keeping the sealed-store handle during a non-revoking suspend.
    pub fn suspended_cache_secs(&self, now: i64) -> u64 {
        if self.online
            || self.frozen
            || self.store.is_none()
            || now < self.last_now
            || self.lease == 0
        {
            return 0;
        }
        self.cache_writes.values().max().map_or(0, |at| {
            at.saturating_add(self.lease).saturating_sub(now).max(0) as u64
        })
    }
    pub fn detach_suspended_store(&mut self) {
        if !self.online {
            self.store = None;
            self.cache_writes.clear();
            self.lease = 0;
        }
    }
    /// Pause this identity without freezing its Store. Existing panes keep their access
    /// class, but preview lazily reloads only eligible Store data; all online proofs,
    /// pending requests, document readiness and socket scopes are discarded.
    pub fn disconnect(&mut self) {
        self.online = false;
        self.clear_runtime();
        self.touch();
    }
    fn mark_all_gaps(&mut self) {
        for o in self.objects.values_mut() {
            o.stamp = o.stamp.saturating_add(1);
            for p in o.pages.values_mut() {
                p.gap = true;
            }
        }
        for (_, s) in self.panes.values_mut() {
            s.fresh_read = false;
            s.ready = false;
            s.location = None;
        }
        let keys: Vec<_> = self
            .panes
            .values()
            .map(|(n, s)| {
                let o = &self.objects[n];
                let key = match s.key {
                    PageKey::Before(edge)
                        if !o.known_edges.contains(&edge) && !o.pages.contains_key(&s.key) =>
                    {
                        PageKey::Tail
                    }
                    key => key,
                };
                (n.clone(), key)
            })
            .collect();
        for (n, k) in keys {
            self.queue(&n, k);
        }
        self.touch();
    }
    pub fn open(
        &mut self,
        narrator: &str,
        class: AccessClass,
        now: i64,
    ) -> Result<Pane, SyncError> {
        self.time(now)?;
        if self.frozen {
            return Err(SyncError::Locked);
        }
        if !valid_id(narrator) {
            return Err(SyncError::Invalid);
        }
        if self.panes.len() >= MAX_PANES {
            return Err(SyncError::BackPressure);
        }
        let id = serial()?;
        if class != AccessClass::OwnedOrdinary {
            // A less permissive ACL always wins, even over another open pane's cached grant.
            self.invalidate_disk(narrator, now)?;
            if let Some(o) = self.objects.get_mut(narrator) {
                if o.class != class || !o.volatile {
                    o.clear();
                    o.class = class;
                    o.volatile = true;
                    self.clear_ready(narrator);
                    self.pending.retain(|_, p| p.narrator != narrator);
                }
            }
        }
        self.objects
            .entry(narrator.to_owned())
            .or_insert_with(|| Object::new(class));
        self.panes.insert(
            id,
            (
                narrator.to_owned(),
                PaneState {
                    key: PageKey::Tail,
                    document: 0,
                    ready: false,
                    fresh_read: false,
                    location: None,
                    anchor: None,
                    anchor_lost: false,
                    reading_earlier: false,
                    draft: false,
                },
            ),
        );
        Ok(Pane {
            id,
            narrator: narrator.to_owned(),
        })
    }
    pub fn close(&mut self, p: &Pane) {
        if self.check_pane(p).is_err() {
            return;
        }
        self.panes.remove(&p.id);
        self.pending.retain(|_, r| r.pane != p.id);
        if !self.panes.values().any(|(n, _)| n == &p.narrator) {
            self.objects.remove(&p.narrator);
            self.refresh.retain(|(n, _)| n != &p.narrator);
        } else {
            self.queue(&p.narrator, PageKey::Tail);
        }
        self.touch();
    }
    /// Host ACL invalidation, subscription denial and read 403/404 purge every page of the object.
    pub fn deny(&mut self, n: &str, now: i64) -> Result<(), SyncError> {
        if !valid_id(n) {
            return Err(SyncError::Invalid);
        }
        let mut affected: BTreeSet<String> = BTreeSet::from([n.to_owned()]);
        for (parent, obj) in &self.objects {
            if obj.children.iter().any(|g| g.child == n) {
                affected.insert(parent.clone());
            }
        }
        for target in &affected {
            if let Some(o) = self.objects.get_mut(target) {
                o.denied = true;
                o.clear();
            }
            self.clear_ready(target);
        }
        self.pending.retain(|_, r| !affected.contains(&r.narrator));
        self.refresh.retain(|(id, _)| !affected.contains(id));
        self.touch();
        for target in affected {
            self.invalidate_disk(&target, now)?;
        }
        Ok(())
    }
    /// A denial is not undone by a WS event or an old response. Explicitly recheck ACL then GET.
    pub fn reauthorize(&mut self, p: &Pane, class: AccessClass, now: i64) -> Result<(), SyncError> {
        self.check_pane(p)?;
        self.time(now)?;
        if self.frozen || !self.online {
            return Err(SyncError::Locked);
        }
        self.deny(&p.narrator, now)?;
        self.objects.insert(p.narrator.clone(), Object::new(class));
        self.queue(&p.narrator, PageKey::Tail);
        Ok(())
    }
    /// Independent current ACL for this parent-tool/child link; never infer it from incoming frames.
    pub fn allow_child(
        &mut self,
        p: &Pane,
        tool: &str,
        child: &str,
        now: i64,
    ) -> Result<(), SyncError> {
        self.check_pane(p)?;
        self.time(now)?;
        if self.frozen || !self.online {
            return Err(SyncError::Locked);
        }
        if !valid_id(tool) || !valid_id(child) || child == p.narrator {
            return Err(SyncError::Invalid);
        }
        let o = self.objects.get_mut(&p.narrator).ok_or(SyncError::Stale)?;
        if o.denied {
            return Err(SyncError::Denied);
        }
        if o.children.len() >= 32 {
            return Err(SyncError::BackPressure);
        }
        if o.children
            .iter()
            .any(|g| g.tool == tool && g.child != child)
        {
            return Err(SyncError::Denied);
        }
        if !o
            .children
            .iter()
            .any(|g| g.tool == tool && g.child == child)
        {
            o.children.push(wire::ChildGrant {
                parent: p.narrator.clone(),
                tool: tool.to_owned(),
                child: child.to_owned(),
            });
        }
        Ok(())
    }
    pub fn next_refresh(&mut self) -> Option<(Pane, PageKey)> {
        if !self.online
            || self.frozen
            || self.unsupported
            || self.in_flight(self.last_now) >= 2
            || self.last_now < self.backoff
        {
            return None;
        }
        let len = self.refresh.len();
        for _ in 0..len {
            let (n, k) = self.refresh.pop_front()?;
            if self.pending.values().any(|r| r.narrator == n && r.key == k) {
                self.refresh.push_back((n, k));
                continue;
            }
            if self
                .objects
                .get(&n)
                .is_none_or(|o| o.denied || o.unsupported)
            {
                continue;
            }
            if let Some((&id, _)) = self.panes.iter().find(|(_, (key, _))| key == &n) {
                return Some((Pane { id, narrator: n }, k));
            }
        }
        None
    }
    /// Tick from the worker's trusted clock, including when no network traffic is arriving.
    pub fn tick(&mut self, now: i64) -> Result<(), SyncError> {
        self.time(now)?;
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| now.saturating_sub(p.issued) >= READ_SECS)
            .map(|(id, _)| *id)
            .collect();
        for i in expired {
            if let Some(p) = self.pending.remove(&i) {
                self.gap(&p.narrator, p.key);
            }
        }
        let timeout: Vec<_> = self
            .objects
            .iter()
            .filter(|(_, o)| {
                o.sub.as_ref().is_some_and(|s| {
                    !s.expired && !s.acked && now.saturating_sub(s.issued) >= READ_SECS
                })
            })
            .map(|(n, _)| n.clone())
            .collect();
        for n in timeout {
            if let Some(o) = self.objects.get_mut(&n) {
                o.sub = None;
                o.live.clear();
            }
            self.gap(&n, PageKey::Tail);
        }
        Ok(())
    }
    fn gap(&mut self, n: &str, k: PageKey) {
        if let Some(o) = self.objects.get_mut(n) {
            o.stamp = o.stamp.saturating_add(1);
            if let Some(p) = o.pages.get_mut(&k) {
                p.gap = true;
            }
        }
        self.clear_ready(n);
        self.queue(n, k);
        self.touch();
    }
    pub fn begin_read(
        &mut self,
        p: &Pane,
        key: PageKey,
        now: i64,
    ) -> Result<ReadTicket, SyncError> {
        self.begin_read_limit(p, key, 40, now)
    }
    pub fn begin_read_limit(
        &mut self,
        p: &Pane,
        key: PageKey,
        limit: u8,
        now: i64,
    ) -> Result<ReadTicket, SyncError> {
        self.check_pane(p)?;
        self.tick(now)?;
        if self.frozen {
            return Err(SyncError::Locked);
        }
        if !self.online {
            return Err(SyncError::Offline);
        }
        if self.unsupported {
            return Err(SyncError::Unsupported);
        }
        if now < self.backoff {
            return Err(SyncError::RateLimited);
        }
        if !(1..=100).contains(&limit) {
            return Err(SyncError::Invalid);
        }
        let o = self.objects.get(&p.narrator).ok_or(SyncError::Stale)?;
        if o.denied {
            return Err(SyncError::Denied);
        }
        if o.unsupported {
            return Err(SyncError::Unsupported);
        }
        if let PageKey::Before(n) = key {
            if n <= 0 || !o.known_edges.contains(&n) && !o.pages.contains_key(&key) {
                return Err(SyncError::NoEarlierPage);
            }
        }
        if self.in_flight(now) >= 2
            || self
                .pending
                .values()
                .any(|r| r.narrator == p.narrator && r.key == key)
        {
            return Err(SyncError::Busy);
        }
        let ticket = ReadTicket {
            id: serial()?,
            pane: p.clone(),
            key,
            request: WindowRequest {
                narrator_id: p.narrator.clone(),
                before_seq: key.before_seq(),
                limit,
                message_version: None,
            },
        };
        let stamp = o.stamp;
        let permit = if !o.cache_allowed() {
            self.invalidate_disk(&p.narrator, now)?;
            None
        } else if let Some(db) = &self.store {
            db.authorize_object(
                Access::new(&self.identity, now, DeviceState::Unlocked),
                &p.narrator,
                CachePolicy::Owned,
            )
            .map_err(|_| SyncError::Storage)?
        } else {
            None
        };
        let documents = self
            .panes
            .iter()
            .filter(|(_, (n, v))| n == &p.narrator && v.key == key)
            .map(|(id, (_, v))| (*id, v.document))
            .collect();
        self.pending.insert(
            ticket.id,
            Pending {
                pane: p.id,
                narrator: p.narrator.clone(),
                key,
                issued: now,
                stamp,
                documents,
                permit,
            },
        );
        self.refresh.retain(|(n, k)| n != &p.narrator || *k != key);
        Ok(ticket)
    }
    pub fn cancel_read(&mut self, t: &ReadTicket) {
        self.pending.remove(&t.id);
    }
    fn make_volatile(&mut self, n: &str, now: i64) -> Result<(), SyncError> {
        if let Some(o) = self.objects.get_mut(n) {
            o.pages.clear();
            o.known_edges.clear();
            o.live.clear();
            o.volatile = true;
            o.stamp = o.stamp.saturating_add(1);
        }
        self.clear_ready(n);
        self.pending.retain(|_, p| p.narrator != n);
        self.touch();
        self.invalidate_disk(n, now)
    }
    pub fn finish_read(
        &mut self,
        t: &ReadTicket,
        reply: HttpWindow<'_>,
        now: i64,
    ) -> Result<(), SyncError> {
        self.check_pane(&t.pane)?;
        self.time(now)?;
        let pending = self.pending.remove(&t.id).ok_or(SyncError::Stale)?;
        let n = t.pane.narrator.as_str();
        let k = t.key;
        if self.frozen
            || !self.online
            || pending.pane != t.pane.id
            || pending.narrator != n
            || pending.key != k
        {
            return Err(SyncError::Stale);
        }
        match reply.status {
            401 => {
                self.lock(now)?;
                return Err(SyncError::Locked);
            }
            403 | 404 => {
                self.deny(n, now)?;
                return Err(SyncError::Denied);
            }
            409 => {
                self.gap(n, k);
                return Err(SyncError::NeedsRefresh);
            }
            429 => {
                let d = reply.retry_after_secs.unwrap_or(60).max(1);
                self.backoff = now.saturating_add(i64::try_from(d).unwrap_or(i64::MAX));
                self.gap(n, k);
                return Err(SyncError::RateLimited);
            }
            503 if wire::postgres_unsupported(reply.body) => {
                self.unsupported = true;
                self.pending.clear();
                self.refresh.clear();
                self.mark_all_gaps();
                return Err(SyncError::Unsupported);
            }
            200 => {}
            _ => {
                self.gap(n, k);
                return Err(SyncError::NeedsRefresh);
            }
        }
        let stale = self.objects.get(n).is_none_or(|o| o.stamp != pending.stamp);
        let volatile = restricts_storage(reply.cache_control, self.lease);
        if volatile {
            self.make_volatile(n, now)?;
        }
        if stale {
            self.gap(n, k);
            return Err(SyncError::NeedsRefresh);
        }
        if now.saturating_sub(pending.issued) >= READ_SECS {
            self.gap(n, k);
            return Err(SyncError::Expired);
        }
        if reply.body.len() > MAX_HISTORY_BYTES
            || !reply
                .content_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        {
            self.unsupported_object(n, now)?;
            return Err(SyncError::Unsupported);
        }
        let o = self.objects.get(n).ok_or(SyncError::Stale)?;
        let page = if o.children.is_empty() {
            wire::decode_page(n, k, t.request.limit, reply.body)
        } else {
            wire::decode_page_with_children(n, k, t.request.limit, &o.children, reply.body)
        };
        let page = match page {
            Ok(p) => p,
            Err(wire::WireError::NeedsRefresh) => {
                self.gap(n, k);
                return Err(SyncError::NeedsRefresh);
            }
            Err(_) => {
                self.unsupported_object(n, now)?;
                return Err(SyncError::Unsupported);
            }
        };
        if o.protocol.is_some_and(|family| family != page.protocol) {
            self.unsupported_object(n, now)?;
            return Err(SyncError::Unsupported);
        }
        if (!volatile && o.stamp != pending.stamp)
            || o.pages
                .get(&k)
                .is_some_and(|old| page.version < old.page.version)
        {
            self.gap(n, k);
            return Err(SyncError::NeedsRefresh);
        }
        // A successful REST read authorizes exactly this window. WS cannot renew its proof.
        // Child ACLs may change independently. Do not persist a mixed-ownership window at all.
        let has_child = page.rows.iter().any(|r| r.stream != n);
        if has_child && !volatile {
            self.make_volatile(n, now)?;
        }
        if !volatile && !has_child {
            if let (Some(db), Some(permit)) = (&mut self.store, pending.permit.as_ref()) {
                if db
                    .write(
                        Access::new(&self.identity, now, DeviceState::Unlocked),
                        permit,
                        &k,
                        &page,
                    )
                    .is_err()
                {
                    self.freeze_memory();
                    return Err(SyncError::Storage);
                }
                if k == PageKey::Tail {
                    self.cache_writes.insert(n.to_owned(), now);
                    if self.cache_writes.len() > MAX_PANES {
                        if let Some(old) = self
                            .cache_writes
                            .iter()
                            .min_by_key(|(_, at)| *at)
                            .map(|(id, _)| id.clone())
                        {
                            self.cache_writes.remove(&old);
                        }
                    }
                }
            }
        }
        self.touch();
        let o = self.objects.get_mut(n).ok_or(SyncError::Stale)?;
        o.protocol = Some(page.protocol);
        let edges = page.has_prev.then_some(page.min_seq).flatten();
        if let Some(edge) = edges {
            o.known_edges.insert(edge);
        }
        if o.pages.len() >= MAX_OPEN_PAGES && !o.pages.contains_key(&k) {
            if let Some(old) = o
                .pages
                .iter()
                .filter(|(k, _)| **k != PageKey::Tail)
                .min_by_key(|(_, v)| v.seen)
                .map(|(k, _)| *k)
            {
                o.pages.remove(&old);
            }
        }
        o.pages.insert(
            k,
            Loaded {
                page,
                overlay: None,
                confirmed: now,
                gap: false,
                seen: self.revision,
            },
        );
        for (id, (name, s)) in &mut self.panes {
            if name == n && s.key == k {
                s.fresh_read = pending.documents.contains(&(*id, s.document));
                let rows = &o.pages[&k].page.rows;
                s.anchor_lost = (k != PageKey::Tail && rows.is_empty())
                    || s.anchor.as_ref().is_some_and(|(stream, id)| {
                        !rows.iter().any(|r| &r.stream == stream && &r.id == id)
                    });
            }
        }
        Ok(())
    }
    fn unsupported_object(&mut self, n: &str, now: i64) -> Result<(), SyncError> {
        self.deny(n, now)?;
        if let Some(o) = self.objects.get_mut(n) {
            o.denied = false;
            o.unsupported = true;
        }
        Ok(())
    }
    /// Navigate the native reader, preserving an optional anchor in its proper child stream.
    pub fn set_anchor(
        &mut self,
        p: &Pane,
        key: PageKey,
        anchor: Option<(&str, &str)>,
        reading_earlier: bool,
        draft: bool,
    ) -> Result<(), SyncError> {
        self.check_pane(p)?;
        let o = &self.objects[&p.narrator];
        if let PageKey::Before(edge) = key {
            if !o.known_edges.contains(&edge) && !o.pages.contains_key(&key) {
                return Err(SyncError::NoEarlierPage);
            }
        }
        if let Some((stream, id)) = anchor {
            if !valid_id(stream) || !valid_id(id) {
                return Err(SyncError::Invalid);
            }
        }
        let s = &mut self.panes.get_mut(&p.id).ok_or(SyncError::Stale)?.1;
        if s.key != key {
            s.fresh_read = false;
        }
        s.key = key;
        s.anchor = anchor.map(|(s, i)| (s.into(), i.into()));
        s.anchor_lost = false;
        s.reading_earlier = reading_earlier;
        s.draft = draft;
        Ok(())
    }
    /// New host-observed top-level navigation. Even the same URL invalidates old readiness.
    pub fn new_document(&mut self, p: &Pane) -> Result<u64, SyncError> {
        self.check_pane(p)?;
        let doc = serial()?;
        let s = &mut self.panes.get_mut(&p.id).ok_or(SyncError::Stale)?.1;
        s.document = doc;
        s.ready = false;
        s.fresh_read = false;
        s.location = None;
        Ok(doc)
    }
    pub fn document_ready(&mut self, p: &Pane, doc: u64) -> Result<(), SyncError> {
        self.check_pane(p)?;
        let s = &mut self.panes.get_mut(&p.id).ok_or(SyncError::Stale)?.1;
        if doc == 0 || s.document != doc {
            return Err(SyncError::Stale);
        }
        s.ready = true;
        Ok(())
    }
    // An online REST page need not still be in Store. Preserve the Store's identity,
    // device and clock gate for cache-eligible objects without tying it to page expiry.
    fn check_online_store(&mut self, n: &str, now: i64) -> Result<(), SyncError> {
        if self.objects[n].cache_allowed()
            && self.store.as_ref().is_some_and(|store| {
                store
                    .effective_limits(Access::new(&self.identity, now, DeviceState::Unlocked))
                    .is_err()
            })
        {
            self.freeze_memory();
            return Err(SyncError::Locked);
        }
        Ok(())
    }
    fn load_cached(&mut self, n: &str, key: PageKey, now: i64) -> Option<CachedPage> {
        let store = self.store.as_ref()?;
        match store.load(
            Access::new(&self.identity, now, DeviceState::Unlocked),
            n,
            &key,
        ) {
            Ok(page) => page,
            Err(_) => {
                self.freeze_memory();
                None
            }
        }
    }
    /// Query the online REST proof without projecting, copying or persisting the document.
    /// Neither list membership nor a WS overlay alone can make a tail ready.
    pub fn online_tail_ready(&mut self, p: &Pane, now: i64, min_version: Option<u64>) -> bool {
        if self.check_pane(p).is_err()
            || self.time(now).is_err()
            || self.frozen
            || !self.online
            || self.unsupported
            || self.check_online_store(&p.narrator, now).is_err()
        {
            return false;
        }
        let o = &self.objects[&p.narrator];
        !o.denied
            && !o.unsupported
            && o.pages.get(&PageKey::Tail).is_some_and(|loaded| {
                loaded.fresh_at(now)
                    && !loaded.gap
                    && min_version.is_none_or(|version| loaded.page.version >= version)
                    && loaded.page.rows.iter().any(|row| {
                        row.blocks.iter().any(|block| {
                            block.content.iter().any(
                                |atom| matches!(atom, Atom::Text(text) if !text.trim().is_empty()),
                            )
                        })
                    })
            })
    }
    /// An offline Tail from this verified identity's Store, including after the last
    /// pane closed. Only a previously authorized encrypted entry can supply rows.
    /// This does not open a pane, populate online proof, or renew the Store lease.
    pub fn cached_tail(&mut self, narrator: &str, now: i64) -> Result<ReaderView, SyncError> {
        if !valid_id(narrator) {
            return Err(SyncError::Invalid);
        }
        if self.time(now).is_err() || self.frozen {
            return Ok(ReaderView::hidden(ReaderStatus::Locked, self.revision));
        }
        if let Some(o) = self.objects.get(narrator) {
            if o.denied {
                return Ok(ReaderView::hidden(ReaderStatus::LostAccess, self.revision));
            }
            if o.unsupported {
                return Ok(ReaderView::hidden(ReaderStatus::Unavailable, self.revision));
            }
            if !o.cache_allowed() {
                return Ok(ReaderView::hidden(ReaderStatus::Locked, self.revision));
            }
        } else if !self.cache_writes.contains_key(narrator) {
            return Ok(ReaderView::hidden(ReaderStatus::Locked, self.revision));
        }
        if self.unsupported {
            return Ok(ReaderView::hidden(ReaderStatus::Unavailable, self.revision));
        }
        let Some(cache) = self.load_cached(narrator, PageKey::Tail, now) else {
            return Ok(ReaderView::hidden(ReaderStatus::Locked, self.revision));
        };
        Ok(cached_view(cache, false, self.revision))
    }
    pub fn view(
        &mut self,
        p: &Pane,
        key: PageKey,
        now: i64,
        network_online: bool,
    ) -> Result<ReaderView, SyncError> {
        self.check_pane(p)?;
        if self.time(now).is_err() || self.frozen {
            return Ok(ReaderView::hidden(ReaderStatus::Locked, self.revision));
        }
        let n = p.narrator.as_str();
        let o = &self.objects[n];
        if o.denied {
            return Ok(ReaderView::hidden(ReaderStatus::LostAccess, self.revision));
        }
        if o.unsupported || self.unsupported {
            return Ok(ReaderView::hidden(ReaderStatus::Unavailable, self.revision));
        }
        let online = network_online && self.online;
        if let PageKey::Before(edge) = key {
            if !o.known_edges.contains(&edge) && !o.pages.contains_key(&key) {
                return Err(SyncError::NoEarlierPage);
            }
        }
        if !online {
            if !o.cache_allowed() {
                return Ok(ReaderView::hidden(ReaderStatus::Locked, self.revision));
            }
            let Some(cache) = self.load_cached(n, key, now) else {
                return Ok(ReaderView::hidden(ReaderStatus::Locked, self.revision));
            };
            if let Some(edge) = cache.page.has_prev.then_some(cache.page.min_seq).flatten() {
                self.objects.get_mut(n).unwrap().known_edges.insert(edge);
            }
            let state = &self.panes[&p.id].1;
            let anchor_lost = state.key == key
                && (state.anchor.as_ref().is_some_and(|(stream, id)| {
                    !cache
                        .page
                        .rows
                        .iter()
                        .any(|r| &r.stream == stream && &r.id == id)
                }) || (key != PageKey::Tail && cache.page.rows.is_empty()));
            return Ok(cached_view(cache, anchor_lost, self.revision));
        }
        if !o.pages.get(&key).is_some_and(|p| p.fresh_at(now)) {
            return Ok(ReaderView::hidden(ReaderStatus::FirstSync, self.revision));
        }
        if self.check_online_store(n, now).is_err() {
            return Ok(ReaderView::hidden(ReaderStatus::Locked, self.revision));
        }
        let loaded = &self.objects[n].pages[&key];
        let s = &self.panes[&p.id].1;
        let handoff = s.key == key
            && s.fresh_read
            && s.ready
            && !s.reading_earlier
            && !s.draft
            && !s.anchor_lost
            && !loaded.gap;
        if handoff {
            return Ok(ReaderView {
                status: ReaderStatus::Online,
                confirmed_at: Some(loaded.confirmed),
                expires_at: Some(loaded.expires_at()),
                rows: vec![],
                before_seq: None,
                anchor_lost: false,
                gap: false,
                revision: self.revision,
            });
        }
        let display = loaded.overlay.as_ref().unwrap_or(&loaded.page);
        Ok(ReaderView {
            status: ReaderStatus::Syncing,
            confirmed_at: Some(loaded.confirmed),
            expires_at: Some(loaded.expires_at()),
            rows: display.rows.iter().map(ReaderRow::from).collect(),
            before_seq: loaded
                .page
                .has_prev
                .then_some(loaded.page.min_seq)
                .flatten(),
            anchor_lost: s.anchor_lost,
            gap: loaded.gap,
            revision: self.revision,
        })
    }
}
fn cached_view(cache: CachedPage, anchor_lost: bool, revision: u64) -> ReaderView {
    ReaderView {
        status: ReaderStatus::Offline,
        confirmed_at: Some(cache.confirmed_at),
        expires_at: Some(cache.expires_at),
        rows: cache.page.rows.iter().map(ReaderRow::from).collect(),
        before_seq: cache.page.has_prev.then_some(cache.page.min_seq).flatten(),
        anchor_lost,
        gap: true,
        revision,
    }
}
fn restricts_storage(value: Option<&str>, lease: i64) -> bool {
    // Keep restrictive directives sticky even while persistence is disabled.
    let required = if lease == 0 {
        Limits::default().lease_secs
    } else {
        lease as u64
    };
    value.is_some_and(|raw| {
        raw.split(',').any(|part| {
            let (name, v) = part.trim().split_once('=').unwrap_or((part.trim(), ""));
            let name = name.trim();
            name.eq_ignore_ascii_case("no-store")
                || name.eq_ignore_ascii_case("no-cache")
                || name.eq_ignore_ascii_case("must-revalidate")
                || name.eq_ignore_ascii_case("max-age")
                    && v.trim()
                        .trim_matches('"')
                        .parse::<u64>()
                        .ok()
                        .is_none_or(|s| s < required)
        })
    })
}
