use super::*;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

type Abort = Box<dyn FnOnce() + Send + 'static>;
#[derive(Default)]
struct Cancellation {
    dead: AtomicBool,
    hooks: Mutex<Vec<Abort>>,
}
/// A transport can attach its actual abort handle. Cancellation is synchronous, including
/// callbacks attached just after a background-to-foreground or policy transition.
#[derive(Clone, Default)]
pub struct WorkLease(Arc<Cancellation>);
impl WorkLease {
    pub fn is_cancelled(&self) -> bool {
        self.0.dead.load(Ordering::Acquire)
    }
    pub fn on_cancel(&self, f: impl FnOnce() + Send + 'static) {
        let mut hooks = self.0.hooks.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() || hooks.len() >= 16 {
            drop(hooks);
            f()
        } else {
            hooks.push(Box::new(f));
        }
    }
    fn cancel(&self) {
        let hooks = {
            let mut hs = self.0.hooks.lock().unwrap_or_else(|e| e.into_inner());
            self.0.dead.store(true, Ordering::Release);
            std::mem::take(&mut *hs)
        };
        for hook in hooks {
            hook();
        }
    }
    fn finish(&self) {
        let mut hs = self.0.hooks.lock().unwrap_or_else(|e| e.into_inner());
        self.0.dead.store(true, Ordering::Release);
        hs.clear();
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Task {
    server: String,
    domain: &'static str,
    kind: &'static str,
    target: String,
    device: String,
    cursor: Option<u64>,
}
impl Task {
    fn new(s: &str, d: &'static str, k: &'static str, t: &str) -> Self {
        Self {
            server: s.into(),
            domain: d,
            kind: k,
            target: t.into(),
            device: String::new(),
            cursor: None,
        }
    }
}
struct Running {
    task: Task,
    epoch: u64,
    lease: WorkLease,
}
#[derive(Default)]
struct Room {
    seen: BTreeSet<(u64, String)>,
    order: VecDeque<(u64, String)>,
    anchor: Option<(u64, String)>,
    next_anchor: Option<(u64, String)>,
    pages: u8,
    gap: bool,
}
#[derive(Default)]
struct Observed {
    caps: BTreeSet<String>,
    repos: Vec<(String, String)>,
    rooms: BTreeMap<String, Room>,
    summaries: BTreeMap<String, Value>,
}
#[derive(Default)]
pub(crate) struct Work {
    queue: VecDeque<Task>,
    running: BTreeMap<String, Running>,
    by_server: BTreeMap<String, Observed>,
    cancelled: VecDeque<String>,
}
impl Work {
    pub(super) fn clear_volatile(&mut self, s: Option<&str>) {
        self.queue
            .retain(|t| Some(t.server.as_str()) != s && s.is_some());
        self.by_server
            .retain(|id, _| Some(id.as_str()) != s && s.is_some());
        let remove: Vec<_> = self
            .running
            .iter()
            .filter(|(_, j)| s.is_none_or(|s| s == j.task.server))
            .map(|(k, _)| k.clone())
            .collect();
        for key in remove {
            self.cancel(&key);
        }
    }
    fn cancel(&mut self, key: &str) {
        if let Some(j) = self.running.remove(key) {
            j.lease.cancel();
            if self.cancelled.len() == 256 {
                self.cancelled.pop_front();
            }
            self.cancelled.push_back(key.into());
        }
    }
    pub(super) fn cancel_all(&mut self) {
        for (_, j) in std::mem::take(&mut self.running) {
            j.lease.cancel();
        }
    }
    fn queue(&mut self, t: Task) -> PResult<()> {
        if self.queue.contains(&t) || self.running.values().any(|j| j.task == t) {
            return Ok(());
        }
        if self.queue.len() >= 256 {
            return Err(bad("workQueueFull"));
        }
        self.queue.push_back(t);
        Ok(())
    }
}
fn now() -> PResult<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| bad("clockUnavailable"))
}
fn pair(d: &str, w: &str) -> String {
    format!("{}:{d}{w}", d.len())
}
fn repos_key(device: &str, w: &str) -> String {
    format!("git:{}", pair(device, w))
}
fn repo_key(t: &Task) -> String {
    repos_key(&t.device, &t.target)
}
impl PolicyStore {
    pub fn lease(&self, job_id: &str) -> Option<WorkLease> {
        let j = self.work.running.get(job_id)?;
        self.task_allowed(&j.task).then(|| j.lease.clone())
    }
    pub(crate) fn git_interest(&self, s: &str, u: &str, device: &str, key: &str) -> bool {
        self.has_interest(s, u, "pinGit", &pair(device, key))
    }
    pub(crate) fn git_target(device: &str, key: &str) -> String {
        pair(device, key)
    }
    fn task_allowed(&self, t: &Task) -> bool {
        let Ok((u, _)) = self.identity(&t.server) else {
            return false;
        };
        let Some(ob) = self.work.by_server.get(&t.server) else {
            return false;
        };
        if !ob.caps.contains(t.domain) {
            return false;
        }
        if t.domain == "outline" {
            return self.foreground(&t.server);
        }
        if !self.feed_allowed(&t.server, t.domain) {
            return false;
        }
        if t.domain == "git" {
            let limit = self.cfg.n(&t.server, "gitLimit") as usize;
            return ob
                .repos
                .iter()
                .filter(|(d, w)| self.git_interest(&t.server, u, d, w))
                .take(limit)
                .any(|(d, w)| d == &t.device && w == &t.target);
        }
        true
    }
    pub(super) fn reconcile(&mut self) -> Vec<String> {
        self.cancel_ineligible();
        self.work.cancelled.drain(..).collect()
    }
    pub(super) fn cancel_ineligible(&mut self) {
        let ids: Vec<_> = self
            .work
            .running
            .iter()
            .filter(|(_, r)| {
                !self.task_allowed(&r.task)
                    || self.live.get(&r.task.server).and_then(|l| l.epoch) != Some(r.epoch)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in ids {
            self.work.cancel(&k);
        }
        let queued = std::mem::take(&mut self.work.queue);
        self.work.queue = queued
            .into_iter()
            .filter(|t| self.task_allowed(t))
            .collect();
    }
    pub(super) fn work_op(&mut self, r: &Value) -> PResult<Value> {
        let s = self.check_actor(r)?;
        match text(r, "op")? {
            "work.event" => self.work_event(&s, r),
            "work.poll" => {
                keys(r, &["op", "serverId", "userId", "authEpoch"])?;
                self.poll(&s)
            }
            "work.chatPage" => self.chat_page(&s, r),
            "work.summary" => self.summary(&s, r),
            "work.inspect" => {
                keys(r, &["op", "serverId", "userId", "authEpoch"])?;
                Ok(json!({"summaries":self.work.by_server.get(&s).map(|o|&o.summaries)}))
            }
            "work.finish" => {
                keys(r, &["op", "serverId", "userId", "authEpoch", "jobId"])?;
                let key = text(r, "jobId")?;
                let t = self.running(&s, key)?;
                if t.kind == "chatPage" {
                    if let Some(room) = self
                        .work
                        .by_server
                        .get_mut(&s)
                        .and_then(|o| o.rooms.get_mut(&t.target))
                    {
                        room.gap = true;
                        room.pages = 0;
                        room.next_anchor = None;
                    }
                }
                self.finish_job(key);
                Ok(json!({"finished":true}))
            }
            _ => Err(bad("unsupportedNativeOperation")),
        }
    }
    fn work_event(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "userId",
                "authEpoch",
                "event",
                "domains",
                "targetId",
                "deviceId",
            ],
        )?;
        let e = text(r, "event")?;
        let target = r
            .get("targetId")
            .map(|_| id(text(r, "targetId")?))
            .transpose()?;
        let mut queue = vec![];
        let ob = self.work.by_server.entry(s.into()).or_default();
        if e == "capabilities" {
            let list = r
                .get("domains")
                .and_then(Value::as_array)
                .filter(|a| a.len() <= 8)
                .ok_or_else(|| bad("invalidCapabilities"))?;
            let mut next = BTreeSet::new();
            for v in list {
                let k = v
                    .as_str()
                    .filter(|k| DOMAINS.contains(k) || *k == "outline")
                    .ok_or_else(|| bad("invalidCapabilities"))?;
                next.insert(k.into());
            }
            ob.caps = next;
            return Ok(self.snapshot());
        }
        if r.get("domains").is_some() {
            return Err(bad("invalidRequestFields"));
        }
        match e {
            "connected" | "reconnected" => {
                queue.push(Task::new(s, "status", "inboxCounts", ""));
                queue.push(Task::new(s, "chat", "chatUnread", ""));
            }
            "attentionChanged" | "notificationChanged" => {
                queue.push(Task::new(s, "status", "inboxCounts", ""))
            }
            "chatUnreadChanged" | "leftRoom" => queue.push(Task::new(s, "chat", "chatUnread", "")),
            "reviewChanged" => queue.push(Task::new(s, "review", "ownReviewQueue", "")),
            "chatRoom" => {
                let room = target.ok_or_else(|| bad("invalidIdentifier"))?;
                if !ob.rooms.contains_key(room) && ob.rooms.len() >= 64 {
                    return Err(bad("roomBudget"));
                }
                if !self.work.running.values().any(|j| {
                    j.task.server == s && j.task.kind == "chatPage" && j.task.target == room
                }) && !self
                    .work
                    .queue
                    .iter()
                    .any(|t| t.server == s && t.kind == "chatPage" && t.target == room)
                {
                    let state = ob.rooms.entry(room.into()).or_default();
                    state.pages = 0;
                    state.next_anchor = None;
                    queue.push(Task::new(s, "chat", "chatPage", room));
                }
            }
            "gitWorkspace" => {
                let w = target.ok_or_else(|| bad("invalidIdentifier"))?;
                let d = id(text(r, "deviceId")?)?;
                let item = (d.to_owned(), w.to_owned());
                if !ob.repos.contains(&item) {
                    if ob.repos.len() >= 128 {
                        return Err(bad("workspaceBudget"));
                    }
                    ob.repos.push(item);
                }
            }
            "prefetchWanted" => queue.push(Task::new(
                s,
                "prefetch",
                "publicPrefetch",
                target.ok_or_else(|| bad("invalidIdentifier"))?,
            )),
            "messagesWanted" => queue.push(Task::new(
                s,
                "messages",
                "messageInterest",
                target.ok_or_else(|| bad("invalidIdentifier"))?,
            )),
            "outlineVisible" => queue.push(Task::new(
                s,
                "outline",
                "visibleOutline",
                target.ok_or_else(|| bad("invalidIdentifier"))?,
            )),
            "outlineClosed" => {
                let p = target.ok_or_else(|| bad("invalidIdentifier"))?;
                self.work
                    .queue
                    .retain(|t| !(t.server == s && t.domain == "outline" && t.target == p));
                let remove: Vec<_> = self
                    .work
                    .running
                    .iter()
                    .filter(|(_, j)| {
                        j.task.server == s && j.task.domain == "outline" && j.task.target == p
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in remove {
                    self.work.cancel(&k);
                }
            }
            _ => return Err(bad("unknownWorkEvent")),
        }
        let mut accepted = 0;
        for t in queue {
            if self.task_allowed(&t) {
                self.work.queue(t)?;
                accepted += 1;
            }
        }
        Ok(json!({"eligibleHints":accepted,"cancelled":self.reconcile()}))
    }
    fn poll(&mut self, s: &str) -> PResult<Value> {
        let (u, epoch) = self.identity(s)?;
        let subject = self.digest(&["subject", s, u]);
        let seconds = now()?;
        // New jobs are returned once, only to a host actively polling an explicitly selected scope.
        let mut periodic = vec![Task::new(s, "tasks", "taskSummary", "")];
        if let Some(o) = self.work.by_server.get(s) {
            for (d, w) in &o.repos {
                let mut t = Task::new(s, "git", "gitStatus", w);
                t.device = d.clone();
                periodic.push(t);
            }
        }
        for t in periodic {
            if self.task_allowed(&t) {
                self.work.queue(t)?;
            }
        }
        let mut room = 4usize
            .saturating_sub(
                self.work
                    .running
                    .values()
                    .filter(|j| j.task.server == s)
                    .count(),
            )
            .min(32usize.saturating_sub(self.work.running.len()));
        let mut jobs = vec![];
        let mut remaining = std::mem::take(&mut self.work.queue);
        while let Some(t) = remaining.pop_front() {
            if !self.task_allowed(&t) {
                continue;
            }
            if t.server != s || room == 0 {
                self.work.queue.push_back(t);
                continue;
            }
            if matches!(t.kind, "gitStatus" | "taskSummary") {
                let h = self.digest(&["pace", s, &t.device, &t.target, t.kind]);
                let interval = self.cfg.n(
                    s,
                    if t.kind == "gitStatus" {
                        "gitIntervalSeconds"
                    } else {
                        "taskIntervalSeconds"
                    },
                );
                let jitter = if t.kind == "gitStatus" {
                    u64::from(h[0]) % 30
                } else {
                    0
                };
                // Reserve before emitting the GET; crashes, repeated polls and restarts cannot burst.
                let tx = self
                    .db
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(db_err)?;
                if t.kind == "gitStatus" {
                    let prior:Option<u64>=tx.query_row("SELECT last FROM pacing WHERE server=?1 AND subject=?2 AND domain='git' ORDER BY last DESC LIMIT 1",params![s,subject],|r|r.get(0)).optional().map_err(db_err)?;
                    if prior.is_some_and(|p| seconds < p.saturating_add(5)) {
                        continue;
                    }
                }
                let changed=tx.execute("INSERT INTO pacing(server,subject,domain,target,last,due) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(server,subject,domain,target) DO UPDATE SET last=excluded.last,due=excluded.due WHERE pacing.due<=excluded.last AND pacing.last+?7<=excluded.last",params![s,subject,t.domain,h,seconds,seconds+interval+jitter,interval]).map_err(db_err)?;
                tx.commit().map_err(db_err)?;
                if changed == 0 {
                    continue;
                }
            }
            let key = random_id(&self.db)?;
            room -= 1;
            jobs.push(json!({"jobId":key,"serverId":s,"authEpoch":epoch,"domain":t.domain,"kind":t.kind,"targetId":if t.target.is_empty(){None}else{Some(&t.target)},"deviceId":if t.device.is_empty(){None}else{Some(&t.device)},"beforeSeq":t.cursor}));
            self.work.running.insert(
                key,
                Running {
                    task: t,
                    epoch,
                    lease: WorkLease::default(),
                },
            );
        }
        Ok(json!({"jobs":jobs,"queued":self.work.queue.iter().filter(|t|t.server==s).count()}))
    }
    fn running(&self, s: &str, key: &str) -> PResult<Task> {
        let j = self
            .work
            .running
            .get(opaque(key)?)
            .filter(|r| {
                r.task.server == s
                    && self.task_allowed(&r.task)
                    && Some(r.epoch) == self.live.get(s).and_then(|l| l.epoch)
            })
            .ok_or_else(|| bad("staleJob"))?;
        Ok(j.task.clone())
    }
    fn finish_job(&mut self, key: &str) {
        if let Some(j) = self.work.running.remove(key) {
            j.lease.finish();
        }
    }
    fn chat_page(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "userId",
                "authEpoch",
                "jobId",
                "rows",
                "nextBeforeSeq",
                "invalidated",
            ],
        )?;
        let key = text(r, "jobId")?;
        let t = self.running(s, key)?;
        if t.kind != "chatPage" {
            return Err(bad("wrongJob"));
        }
        let rows = r
            .get("rows")
            .and_then(Value::as_array)
            .filter(|a| a.len() <= 200)
            .ok_or_else(|| bad("invalidPage"))?;
        let mut parsed = Vec::new();
        for row in rows {
            keys(row, &["id", "seq"])?;
            let q = num(row, "seq")?;
            if t.cursor.is_some_and(|b| q >= b) {
                return Err(bad("invalidPageCursor"));
            }
            parsed.push((q, id(text(row, "id")?)?.to_owned()));
        }
        let next = r
            .get("nextBeforeSeq")
            .filter(|v| !v.is_null())
            .map(|_| num(r, "nextBeforeSeq"))
            .transpose()?;
        if next.is_some_and(|n| n == 0 || t.cursor.is_some_and(|b| n >= b)) {
            return Err(bad("invalidPageCursor"));
        }
        let invalidated = r
            .get("invalidated")
            .map(|_| flag(r, "invalidated"))
            .transpose()?
            .unwrap_or(false);
        let state = self
            .work
            .by_server
            .get_mut(s)
            .and_then(|o| o.rooms.get_mut(&t.target))
            .ok_or_else(|| bad("staleJob"))?;
        state.pages += 1;
        if state.pages == 1 {
            state.next_anchor = parsed.iter().max().cloned();
        }
        let overlap = state
            .anchor
            .as_ref()
            .is_some_and(|anchor| parsed.contains(anchor));
        let mut added = vec![];
        for pair in parsed {
            if state.seen.insert(pair.clone()) {
                added.push(json!({"seq":pair.0,"id":pair.1}));
                state.order.push_back(pair);
                if state.order.len() > 768 {
                    if let Some(k) = state.order.pop_front() {
                        state.seen.remove(&k);
                    }
                }
            }
        }
        let missing = state.anchor.is_some() && !overlap;
        let pages = state.pages;
        let follow = missing && !invalidated && pages < 3 && next.is_some();
        if !follow {
            state.gap = invalidated || missing;
            if !state.gap || state.anchor.is_none() {
                state.anchor = state.next_anchor.take();
            }
            state.pages = 0;
        }
        let gap = state.gap || (!follow && missing);
        self.finish_job(key);
        if follow {
            let mut t = t;
            t.cursor = next;
            self.work.queue(t)?;
        }
        Ok(
            json!({"added":added,"pages":pages,"needsRebuild":gap,"moreScheduled":follow,"scope":"authorizedWindow"}),
        )
    }
    fn summary(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "userId",
                "authEpoch",
                "jobId",
                "state",
                "branch",
                "dirtyCount",
                "lastResult",
                "reviewCount",
                "pendingCount",
                "activityUnread",
                "roomUnread",
            ],
        )?;
        let key = text(r, "jobId")?;
        let t = self.running(s, key)?;
        let state = text(r, "state")?;
        if !matches!(
            state,
            "available" | "truncated" | "denied" | "unknown" | "unavailable"
        ) {
            return Err(bad("invalidSummary"));
        }
        let mut summary = json!({"state":state,"sampledAt":now()?,"lowerBound":state=="truncated"});
        let fields: &[&str] = match t.kind {
            "gitStatus" => &["branch", "dirtyCount"],
            "taskSummary" => &["lastResult"],
            "ownReviewQueue" => &["reviewCount"],
            "inboxCounts" => &["pendingCount", "activityUnread"],
            "chatUnread" => &["roomUnread"],
            _ => return Err(bad("wrongJob")),
        };
        for k in [
            "branch",
            "dirtyCount",
            "lastResult",
            "reviewCount",
            "pendingCount",
            "activityUnread",
            "roomUnread",
        ] {
            if r.get(k).is_none() {
                continue;
            }
            if !fields.contains(&k) || !matches!(state, "available" | "truncated") {
                return Err(bad("invalidSummary"));
            }
            summary[k] = match k {
                "branch" => {
                    let b = text(r, k)?;
                    if b.is_empty() || b.len() > 128 || b.chars().any(char::is_control) {
                        return Err(bad("invalidSummary"));
                    }
                    json!(b)
                }
                "lastResult" => {
                    let x = text(r, k)?;
                    if !matches!(
                        x,
                        "succeeded" | "failed" | "running" | "skipped" | "unknown"
                    ) {
                        return Err(bad("invalidSummary"));
                    }
                    json!(x)
                }
                _ => json!(num(r, k)?),
            };
        }
        let sk = if t.kind == "gitStatus" {
            repo_key(&t)
        } else {
            t.kind.to_owned()
        };
        self.work
            .by_server
            .get_mut(s)
            .ok_or_else(|| bad("staleJob"))?
            .summaries
            .insert(sk, summary.clone());
        self.finish_job(key);
        Ok(summary)
    }
}
