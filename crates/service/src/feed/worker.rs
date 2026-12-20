use super::*;
use connector_net::{NotificationFilter, ResourceId};
use connector_policy::WorkLease;
use std::collections::BTreeSet;
use tokio::sync::oneshot;

const TICK: Duration = Duration::from_secs(2);
const DEBOUNCE: Duration = Duration::from_secs(15);
const FALLBACK: Duration = Duration::from_secs(300);
const LIMIT: u16 = projection::PAGE as u16;

#[derive(Default)]
pub(super) struct Schedule {
    caps: bool,
    enabled: u8,
    pending: u8,
    quiet: u8,
    baseline: u8,
    last: [Option<Instant>; 3],
    queued_loud: u8,
    loud_rooms: BTreeSet<String>,
    checkpoint_rooms: Option<BTreeSet<String>>,
    reconciled: u8,
}
enum Evidence {
    Status(
        projection::Attention,
        projection::Activities,
        Vec<(projection::Notice, bool)>,
        u64,
        bool,
    ),
    Unread(projection::Unread),
    Room(projection::ChatPage),
    Review(u64, bool),
}
struct Job {
    b: Arc<Binding>,
    key: String,
    domain: &'static str,
    kind: &'static str,
    target: Option<String>,
    before: Option<u64>,
    lease: WorkLease,
    cancel: Option<oneshot::Receiver<()>>,
    done: bool,
}
impl Drop for Job {
    fn drop(&mut self) {
        if !self.done {
            if let Ok(mut p) = self.b.policy() {
                let _ = self
                    .b
                    .native(&mut p, json!({"op":"work.finish","jobId":self.key}));
            }
        }
    }
}
impl Job {
    fn check(&self) -> Result<()> {
        if self.lease.is_cancelled() {
            return Err(NetError::Cancelled);
        }
        self.b.live()
    }
    async fn read(&self, route: ReadRoute) -> Result<Value> {
        self.check()?;
        let v = self.b.net.read(route).await?;
        self.check()?;
        Ok(v)
    }
    async fn fetch(&self) -> Result<Evidence> {
        match self.kind {
            "inboxCounts" => {
                let a = projection::attention(&projection::pages(|r| self.read(r), None).await?)?;
                let n = projection::activities(
                    &projection::pages(|r| self.read(r), Some(NotificationFilter::Unread)).await?,
                )?;
                let (count, cap) =
                    projection::counts(&self.read(ReadRoute::NotificationCounts).await?)?;
                let notices = a
                    .targeted(&n, |target| self.b.owns(target))
                    .into_iter()
                    .map(|notice| {
                        let visible = self.b.viewing(notice.detail, &notice.target);
                        (notice, visible)
                    })
                    .collect();
                Ok(Evidence::Status(a, n, notices, count, cap))
            }
            "chatUnread" => Ok(Evidence::Unread(projection::unread(
                &self.read(ReadRoute::ChatUnread).await?,
            )?)),
            "chatPage" => {
                let room = self.target.as_deref().ok_or(NetError::InvalidInput)?;
                let v = self
                    .read(ReadRoute::ChatMessages {
                        room: ResourceId::parse(room)?,
                        before_seq: self.before,
                        limit: LIMIT,
                    })
                    .await?;
                Ok(Evidence::Room(projection::chat_page(
                    &v,
                    room,
                    self.before,
                    &self.b.subject,
                )?))
            }
            "ownReviewQueue" => {
                let (n, cap) =
                    projection::reviews(&self.read(ReadRoute::KnowledgeReviewCount).await?)?;
                Ok(Evidence::Review(n, cap))
            }
            _ => Err(NetError::PolicyDenied),
        }
    }
}

fn classification(e: NetError) -> (&'static str, &'static str) {
    match e {
        NetError::Forbidden => ("denied", "denied"),
        NetError::NotFound | NetError::HttpStatus(405 | 501) => {
            ("unsupportedOrGone", "unavailable")
        }
        NetError::Protocol | NetError::InvalidInput | NetError::WrongContentType => {
            ("unsupportedShape", "unknown")
        }
        NetError::Limit => ("responseLimit", "unavailable"),
        NetError::RateLimited { .. } => ("rateLimited", "unavailable"),
        NetError::Busy => ("deferred", "unavailable"),
        NetError::Conflict => ("invalidated", "unknown"),
        _ => ("unavailable", "unavailable"),
    }
}
fn summary(b: &Binding, p: &mut PolicyStore, key: &str, mut v: Value) -> Result<Value> {
    v["op"] = json!("work.summary");
    v["jobId"] = json!(key);
    b.native(p, v)
}
fn state(partial: bool) -> &'static str {
    if partial {
        "truncated"
    } else {
        "available"
    }
}
fn event(b: &Binding, p: &mut PolicyStore, name: &str) -> Result<Value> {
    b.native(p, json!({"op":"work.event","event":name}))
}

fn checkpoint(b: &Binding, p: &mut PolicyStore, domain: &str, record: bool) -> Result<bool> {
    let v = b.native(
        p,
        json!({"op":"inbox.baseline", "domain":domain, "record":record}),
    )?;
    Ok(v["ready"] == true)
}
fn prepare(b: &Arc<Binding>, s: &mut Schedule, now: Instant) -> Result<Vec<Job>> {
    b.live()?;
    let mut p = b.policy()?;
    if !s.caps {
        b.native(
            &mut p,
            json!({"op":"work.event","event":"capabilities","domains":["status","chat","review"]}),
        )?;
        s.caps = true;
    }
    let enabled = DOMAINS
        .iter()
        .filter(|(_, d)| p.feed_allowed(&b.server, d))
        .fold(0, |n, (bit, _)| n | bit);
    let signals = b.hints.swap(0, Ordering::AcqRel);
    let recovered = signals & RECOVER != 0;
    let fresh = (enabled & !s.enabled) | if recovered { enabled } else { 0 };
    let changed = s.enabled ^ enabled;
    s.baseline &= enabled & !fresh;
    s.pending = (s.pending | signals | (fresh & (STATUS | CHAT))) & enabled;
    s.quiet = (s.quiet | fresh) & enabled;
    // A fresh process must not eat every first batch (e.g. OS scheduled jobs).
    // Restore only the *completed* initial scan, never an in-flight hint, and
    // never reuse another account, settings revision, or authentication epoch.
    for (i, (bit, domain)) in DOMAINS.into_iter().enumerate() {
        if bit != REVIEW
            && fresh & bit != 0
            && s.last[i].is_none()
            && checkpoint(b, &mut p, domain, false)?
        {
            s.baseline |= bit;
            s.quiet &= !bit;
        }
    }
    if changed != 0 || recovered {
        let mut l = b.local();
        l.claims.retain(|(_, d)| {
            !recovered
                && DOMAINS
                    .iter()
                    .any(|(bit, name)| *name == *d && enabled & bit != 0)
        });
        l.chat_proof = None;
        for (bit, d) in DOMAINS {
            if (changed | fresh) & bit != 0 {
                l.classes.remove(d);
            }
        }
        if changed & CHAT != 0 || recovered {
            s.loud_rooms.clear();
        }
    }
    s.enabled = enabled;
    if enabled == 0 {
        return Ok(vec![]);
    }
    for (i, (bit, _)) in DOMAINS.into_iter().enumerate() {
        if enabled & bit == 0 {
            continue;
        }
        let since = s.last[i].map(|t| now.saturating_duration_since(t));
        if bit != REVIEW && since.is_some_and(|d| d >= FALLBACK) {
            s.pending |= bit;
        }
        if s.pending & bit != 0 && since.is_none_or(|d| d >= DEBOUNCE) {
            let name = match bit {
                STATUS => "attentionChanged",
                CHAT => "chatUnreadChanged",
                _ => "reviewChanged",
            };
            if event(b, &mut p, name)?["eligibleHints"]
                .as_u64()
                .unwrap_or(0)
                > 0
            {
                s.queued_loud &= !bit;
                if s.baseline & bit != 0 && s.quiet & bit == 0 {
                    s.queued_loud |= bit;
                }
                s.pending &= !bit;
                s.quiet &= !bit;
                s.last[i] = Some(now);
            }
        }
    }
    let raw = b.native(&mut p, json!({"op":"work.poll"}))?;
    let mut jobs = vec![];
    for row in raw["jobs"].as_array().into_iter().flatten().take(4) {
        let Some(key) = row["jobId"].as_str().filter(|s| opaque(s)) else {
            continue;
        };
        let pair = match (row["kind"].as_str(), row["domain"].as_str()) {
            (Some("inboxCounts"), Some("status")) => Some(("inboxCounts", "status")),
            (Some("chatUnread"), Some("chat")) => Some(("chatUnread", "chat")),
            (Some("chatPage"), Some("chat")) => Some(("chatPage", "chat")),
            (Some("ownReviewQueue"), Some("review")) => Some(("ownReviewQueue", "review")),
            _ => None,
        };
        let Some((kind, domain)) = pair else {
            let _ = b.native(&mut p, json!({"op":"work.finish","jobId":key}));
            continue;
        };
        if row["authEpoch"] != b.epoch || row["serverId"] != b.server {
            continue;
        }
        if let Some(lease) = p.lease(key) {
            let (tx, rx) = oneshot::channel();
            lease.on_cancel(move || {
                let _ = tx.send(());
            });
            jobs.push(Job {
                b: b.clone(),
                key: key.into(),
                target: row["targetId"].as_str().map(str::to_owned),
                before: row["beforeSeq"].as_u64(),
                kind,
                domain,
                lease,
                cancel: Some(rx),
                done: false,
            });
        }
    }
    Ok(jobs)
}

pub(super) async fn cycle(b: &Arc<Binding>, s: &mut Schedule, now: Instant) -> Result<()> {
    let mut jobs = prepare(b, s, now)?;
    // A room is not a DM notification source on its own. When both are due in
    // the same batch, consume the fresh recipient-scoped activity read first.
    jobs.sort_by_key(|j| match j.kind {
        "inboxCounts" => 0,
        "chatUnread" => 1,
        "chatPage" => 2,
        _ => 3,
    });
    for mut j in jobs {
        let Some(cancel) = j.cancel.take() else {
            continue;
        };
        if j.kind == "inboxCounts" {
            b.local().chat_proof = None;
        }
        let evidence = tokio::select! {biased; _=cancel=>continue,r=j.fetch()=>r};
        if let Err(e) = &evidence {
            if auth_lost(*e) {
                return Err(*e);
            }
        }
        j.check()?;
        let mut p = b.policy()?;
        // Serialize receipt validation, ingest and scheduler completion with policy changes.
        if p.lease(&j.key).is_none() || b.stopped() {
            continue;
        }
        match evidence {
            Ok(ev) => commit(b, &mut p, &j, s, ev)?,
            Err(e) => {
                let (label, st) = classification(e);
                b.local().classes.insert(j.domain, label);
                if matches!(e, NetError::Forbidden | NetError::NotFound) {
                    b.invalidate(&mut p, j.domain, j.target.as_deref());
                    if j.domain == "status" {
                        b.invalidate(&mut p, "chat", None);
                    }
                }
                if j.kind == "chatPage" {
                    b.native(&mut p, json!({"op":"work.finish","jobId":j.key}))?;
                } else {
                    summary(b, &mut p, &j.key, json!({"state":st}))?;
                }
            }
        }
        j.done = true;
    }
    Ok(())
}

pub(super) async fn run(b: Arc<Binding>) {
    let mut schedule = Schedule::default();
    let mut timer = tokio::time::interval(TICK);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        if b.stopped() {
            return;
        }
        if let Err(e) = cycle(&b, &mut schedule, Instant::now()).await {
            if auth_lost(e) {
                b.freeze();
                return;
            }
            if b.stopped() {
                return;
            }
        }
    }
}

fn commit(b: &Binding, p: &mut PolicyStore, j: &Job, s: &mut Schedule, ev: Evidence) -> Result<()> {
    match ev {
        Evidence::Status(att, recipients, notices, activity, cap) => {
            let partial = att.partial || recipients.partial || cap;
            if !att.partial && s.reconciled & STATUS == 0 {
                b.reconcile_notices(p, "waiting", att.keys())?;
                s.reconciled |= STATUS;
            }
            if !recipients.partial
                && !cap
                && s.reconciled & CHAT == 0
                && p.allowed(&b.server, "chat")
            {
                b.reconcile_notices(p, "chat", recipients.chat_keys())?;
                s.reconciled |= CHAT;
            }
            let obsolete = b
                .local()
                .known
                .iter()
                .filter(|(_, n)| match n.domain {
                    // Reading an activity in the Web UI is not a decision. Only a
                    // complete actionable source can prove that a wait is gone.
                    "status" => !att.partial && n.detail != "done" && !att.still_actionable(n),
                    // Room activity is the current unread representative; a read,
                    // deletion or a replacement message can supersede it.
                    "chat" => {
                        !recipients.partial && !cap && !recipients.has_chat(&n.target, &n.business)
                    }
                    _ => false,
                })
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            b.withdraw(p, &obsolete);
            for (n, viewing) in &notices {
                b.stage(p, "status", n, s.queued_loud & STATUS != 0, *viewing);
            }
            if !partial {
                checkpoint(b, p, "status", true)?;
            }
            let st = state(partial);
            summary(
                b,
                p,
                &j.key,
                json!({"state":st,"pendingCount":att.count,"activityUnread":activity}),
            )?;
            let mut l = b.local();
            l.classes.insert("status", st);
            l.chat_proof = if p.feed_allowed(&b.server, "chat") {
                Some((Instant::now(), recipients))
            } else {
                None
            };
            s.baseline |= STATUS;
        }
        Evidence::Unread(u) => {
            // Do not infer a read from a truncated room list or capped counts.
            if !u.partial {
                let obsolete = b
                    .local()
                    .known
                    .iter()
                    .filter(|(_, n)| n.domain == "chat" && !u.rooms.contains(&n.target))
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                b.withdraw(p, &obsolete);
            }
            s.loud_rooms.clear();
            let mut partial = u.partial;
            for room in &u.rooms {
                if ResourceId::parse(room).is_err() {
                    partial = true;
                    continue;
                }
                if b.native(
                    p,
                    json!({"op":"work.event","event":"chatRoom","targetId":room}),
                )
                .is_err()
                {
                    partial = true;
                    continue;
                }
                if s.queued_loud & CHAT != 0 {
                    s.loud_rooms.insert(room.clone());
                }
            }
            s.checkpoint_rooms = (!partial).then(|| u.rooms.iter().cloned().collect());
            if !partial && u.rooms.is_empty() {
                checkpoint(b, p, "chat", true)?;
            }
            let st = state(partial);
            summary(b, p, &j.key, json!({"state":st,"roomUnread":u.total}))?;
            b.local().classes.insert("chat", st);
            s.baseline |= CHAT;
        }
        Evidence::Room(page) => {
            let room = j.target.as_deref().ok_or(NetError::Protocol)?;
            // A room page can already show a deleted message before the activity
            // projection catches up. Absence from this page alone proves nothing.
            let deleted = b
                .local()
                .known
                .iter()
                .filter(|(_, n)| {
                    n.domain == "chat" && n.target == room && page.deleted(&n.business)
                })
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            b.withdraw(p, &deleted);
            let notices = if p.feed_allowed(&b.server, "status") && page.has_incoming() {
                let l = b.local();
                l.chat_proof
                    .as_ref()
                    .filter(|(t, _)| t.elapsed() <= PROOF_TTL)
                    .map(|(_, recipients)| page.targeted(room, recipients))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            for n in &notices {
                b.stage(
                    p,
                    "chat",
                    n,
                    j.before.is_none() && s.loud_rooms.contains(room),
                    false,
                );
            }
            if j.before.is_none()
                && b.local()
                    .chat_proof
                    .as_ref()
                    .is_some_and(|(t, _)| t.elapsed() <= PROOF_TTL)
            {
                if let Some(rooms) = s.checkpoint_rooms.as_mut() {
                    if rooms.remove(room) && rooms.is_empty() {
                        checkpoint(b, p, "chat", true)?;
                    }
                }
            }
            let result=b.native(p,json!({"op":"work.chatPage","jobId":j.key,"rows":page.rows,"nextBeforeSeq":page.next,"invalidated":page.invalidated}))?;
            if result["needsRebuild"] == true {
                b.local().classes.insert("chat", "needsRebuild");
            }
            if result["moreScheduled"] != true {
                s.loud_rooms.remove(room);
            }
        }
        Evidence::Review(n, partial) => {
            let st = state(partial);
            summary(b, p, &j.key, json!({"state":st,"reviewCount":n}))?;
            b.local().classes.insert("review", st);
            s.baseline |= REVIEW;
        }
    }
    Ok(())
}
