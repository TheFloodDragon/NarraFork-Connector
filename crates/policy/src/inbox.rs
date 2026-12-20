use super::*;
use std::time::Instant;

const AUTH_TTL: Duration = Duration::from_secs(60);
struct Ticket {
    server: String,
    aid: String,
    issued: Instant,
}
struct Confirm {
    ticket: Ticket,
    verb: String,
    business: String,
    target: String,
    watermark: Option<u64>,
}
#[derive(Default)]
pub(super) struct Actions {
    candidates: BTreeMap<String, (String, String, Instant)>,
    challenges: BTreeMap<String, Ticket>,
    confirmations: BTreeMap<String, Confirm>,
    receipts: BTreeMap<String, Confirm>,
}
impl Actions {
    pub(super) fn clear_all(&mut self) {
        *self = Self::default();
    }
    pub(super) fn clear_scope(&mut self, s: &str) {
        self.candidates.retain(|_, v| v.0 != s);
        self.challenges.retain(|_, t| t.server != s);
        self.confirmations.retain(|_, c| c.ticket.server != s);
        self.receipts.retain(|_, c| c.ticket.server != s);
    }
    fn expire(&mut self) {
        self.candidates.retain(|_, v| v.2.elapsed() <= AUTH_TTL);
        self.challenges
            .retain(|_, t| t.issued.elapsed() <= AUTH_TTL);
        self.confirmations
            .retain(|_, c| c.ticket.issued.elapsed() <= AUTH_TTL);
        self.receipts
            .retain(|_, c| c.ticket.issued.elapsed() <= Duration::from_secs(300));
    }
    fn drop_aid(&mut self, aid: &str) {
        self.candidates.remove(aid);
        self.challenges.retain(|_, t| t.aid != aid);
        self.confirmations.retain(|_, c| c.ticket.aid != aid);
        self.receipts.retain(|_, c| c.ticket.aid != aid);
    }
}
struct Notice {
    server: String,
    subject: Vec<u8>,
    epoch: u64,
    kind: String,
    business: Vec<u8>,
    target: Vec<u8>,
    detail: String,
    watermark: Option<u64>,
    read: bool,
    resolved: bool,
    presented: bool,
    write: String,
}
fn notice(db: &Connection, aid: &str) -> PResult<Option<Notice>> {
    db.query_row("SELECT server,subject,epoch,kind,business,target,detail,watermark,seen,resolved,presented,write_state FROM notices WHERE aid=?",[aid],|r|Ok(Notice{server:r.get(0)?,subject:r.get(1)?,epoch:r.get(2)?,kind:r.get(3)?,business:r.get(4)?,target:r.get(5)?,detail:r.get(6)?,watermark:r.get(7)?,read:r.get(8)?,resolved:r.get(9)?,presented:r.get(10)?,write:r.get(11)?})).optional().map_err(db_err)
}
fn valid_type(k: &str, d: &str) -> bool {
    matches!(
        (k, d),
        ("done", "done")
            | (
                "waiting",
                "waiting" | "permission" | "question" | "plan" | "outline" | "reflection"
            )
            | ("chat", "chat")
            | ("review", "review")
    )
}
fn water(r: &Value) -> PResult<Option<u64>> {
    r.get("watermark")
        .filter(|v| !v.is_null())
        .map(|_| num(r, "watermark"))
        .transpose()
}
fn disabled() -> Value {
    json!({"status":"disabled","refresh":true})
}
impl PolicyStore {
    /// Last synchronous admission before a claimed decision writes to the network.
    /// A receipt records uncertainty, not authority: recheck consent, identity and mute.
    pub fn quick_is_current(
        &mut self,
        server: &str,
        user: &str,
        epoch: u64,
        receipt: &str,
        revision: u64,
    ) -> bool {
        if self.refresh().is_err()
            || self.cfg.revision != revision
            || !self.verified_scope(server, epoch, user)
        {
            return false;
        }
        let Some(c) = self
            .actions
            .receipts
            .get(receipt)
            .filter(|c| c.ticket.server == server)
        else {
            return false;
        };
        let Ok(Some(n)) = notice(&self.db, &c.ticket.aid) else {
            return false;
        };
        let (category, consent) = match (n.detail.as_str(), c.verb.as_str()) {
            ("outline", "confirmOutline") => ("notifyOutline", "quickOutline"),
            ("plan", "approvePlan" | "executeDraft") => ("notifyPlan", "quickPlan"),
            _ => return false,
        };
        n.kind == "waiting"
            && n.server == server
            && n.epoch == epoch
            && self.belongs(&n)
            && self.matched(&n, user, &c.business, &c.target)
            && n.presented
            && !n.resolved
            && n.write == "uncertain"
            && self.device.notification_permission
            && self.cfg.b("", "systemNotifications")
            && self.cfg.b(server, "notifyServer")
            && self.cfg.b(server, category)
            && self.cfg.b(server, consent)
            && self
                .notice_muted(server, user, &c.target)
                .is_ok_and(|muted| !muted)
    }
    /// Callers refresh trusted lifecycle/config facts before using this read-only projection.
    pub fn policy_revision(&self) -> u64 {
        self.cfg.revision
    }
    pub fn notification_allowed(&self, s: &str, kind: &str, detail: &str, target: &str) -> bool {
        if id(s).is_err() || id(target).is_err() || !valid_type(kind, detail) {
            return false;
        }
        self.identity(s).is_ok_and(|(user, _)| {
            self.notice_muted(s, user, target)
                .is_ok_and(|muted| !muted && self.can_present(s, user, kind, detail, target))
        })
    }
    fn notice_muted(&self, s: &str, user: &str, target: &str) -> PResult<bool> {
        self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM interests WHERE server=?1 AND subject=?2 AND kind='mute' AND target=?3)",
            params![s, self.digest(&["subject", s, user]), self.digest(&["interest", s, user, "mute", target])],
            |r| r.get(0),
        ).map_err(db_err)
    }
    pub(super) fn quick_notice_op(&mut self, r: &Value, claim: bool, refreshed: bool) -> Value {
        let revision = self.cfg.revision;
        let no = || {
            if claim {
                disabled()
            } else {
                json!({"allowed":false,"revision":revision})
            }
        };
        if !refreshed {
            return no();
        }
        self.actions.expire();
        self.quick_notice(r, claim).unwrap_or_else(|_| no())
    }
    fn quick_allowed(
        &self,
        s: &str,
        user: &str,
        n: &Notice,
        business: &str,
        target: &str,
        verb: &str,
        claim: bool,
    ) -> PResult<bool> {
        let (category, quick) = match (n.kind.as_str(), n.detail.as_str(), verb) {
            ("waiting", "outline", "confirmOutline") => ("notifyOutline", "quickOutline"),
            ("waiting", "plan", "approvePlan" | "executeDraft") => ("notifyPlan", "quickPlan"),
            _ => return Ok(false),
        };
        if n.server != s
            || !self.belongs(n)
            || !self.matched(n, user, business, target)
            || n.resolved
            || !n.write.is_empty()
            || (claim && !n.presented)
            || !self.device.notification_permission
            || !self.cfg.b("", "systemNotifications")
            || !self.cfg.b(s, "notifyServer")
            || !self.cfg.b(s, category)
            || !self.cfg.b(s, quick)
        {
            return Ok(false);
        }
        // A single native user gesture is not background work and must not manufacture foreground.
        // The caller separately rechecks the business target online before the claim.
        Ok(!self.notice_muted(s, user, target)?)
    }
    fn quick_notice(&mut self, r: &Value, claim: bool) -> PResult<Value> {
        let mut fields = vec![
            "op",
            "serverId",
            "userId",
            "authEpoch",
            "actionId",
            "businessId",
            "targetId",
            "verb",
        ];
        if claim {
            fields.push("expectedRevision");
        }
        keys(r, &fields)?;
        let s = self.check_actor(r)?;
        let user = text(r, "userId")?;
        let epoch = num(r, "authEpoch")?;
        let aid = opaque(text(r, "actionId")?)?;
        let business = id(text(r, "businessId")?)?;
        let target = id(text(r, "targetId")?)?;
        let verb = text(r, "verb")?;
        let no = || {
            if claim {
                disabled()
            } else {
                json!({"allowed":false,"revision":self.cfg.revision})
            }
        };
        let Some(n) = notice(&self.db, aid)? else {
            return Ok(no());
        };
        let allowed = self.quick_allowed(&s, user, &n, business, target, verb, claim)?;
        if !claim {
            return Ok(json!({"allowed":allowed,"revision":self.cfg.revision}));
        }
        let expected = num(r, "expectedRevision")?;
        if !allowed || self.cfg.revision != expected {
            return Ok(disabled());
        }
        let reusable = self
            .actions
            .receipts
            .iter()
            .find(|(_, c)| {
                c.ticket.server == s
                    && c.ticket.aid == aid
                    && c.verb == verb
                    && c.business == business
                    && c.target == target
            })
            .map(|(key, _)| key.clone());
        if reusable.is_none() && self.actions.receipts.len() >= 32 {
            return Ok(disabled());
        }
        let subject = self.digest(&["subject", &s, user]);
        let mute = self.digest(&["interest", &s, user, "mute", target]);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let revision: u64 = tx
            .query_row(
                "SELECT revision FROM config_meta WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if revision != expected {
            return Ok(disabled());
        }
        let receipt = if let Some(key) = reusable {
            key
        } else {
            random_id(&tx)?
        };
        // This durable CAS is only a prohibition on replay, never a queued write or restored consent.
        // Recheck binding and mute inside the same transaction as revision and presentation state.
        let changed = tx.execute(
            "UPDATE notices SET write_state='uncertain' WHERE aid=?1 AND server=?2 AND subject=?3 AND epoch=?4
             AND kind='waiting' AND business=?5 AND target=?6 AND detail=?7 AND presented=1 AND resolved=0 AND write_state=''
             AND EXISTS(SELECT 1 FROM bindings WHERE server=?2 AND subject=?3 AND epoch=?4 AND revoked=0)
             AND NOT EXISTS(SELECT 1 FROM interests WHERE server=?2 AND subject=?3 AND kind='mute' AND target=?8)",
            params![aid, s, subject, epoch, n.business, n.target, n.detail, mute],
        ).map_err(db_err)?;
        if changed != 1 {
            return Ok(disabled());
        }
        tx.commit().map_err(db_err)?;
        self.actions.receipts.insert(
            receipt.clone(),
            Confirm {
                ticket: Ticket {
                    server: s,
                    aid: aid.into(),
                    issued: Instant::now(),
                },
                verb: verb.into(),
                business: business.into(),
                target: target.into(),
                watermark: None,
            },
        );
        Ok(json!({"status":"sendOnce","receiptId":receipt}))
    }
    fn belongs(&self, n: &Notice) -> bool {
        self.identity(&n.server).is_ok_and(|(u, e)| {
            e == n.epoch && self.digest(&["subject", &n.server, u]) == n.subject
        })
    }
    fn matched(&self, n: &Notice, user: &str, b: &str, target: &str) -> bool {
        n.business == self.business_key(&n.server, user, &n.kind, target, b)
            && n.target == self.digest(&["target", &n.server, user, target])
    }
    fn business_key(&self, s: &str, user: &str, kind: &str, target: &str, b: &str) -> Vec<u8> {
        // A completion revision is only unique *within* its narrator.
        if kind == "done" {
            self.digest(&["done", s, user, target, b])
        } else {
            self.digest(&["business", s, user, b])
        }
    }
    fn can_present(&self, s: &str, u: &str, kind: &str, detail: &str, target: &str) -> bool {
        let key = match kind {
            "done" => "notifyDone",
            "waiting" if detail == "plan" => "notifyPlan",
            "waiting" if detail == "outline" => "notifyOutline",
            "waiting" => "notifyWaiting",
            "chat" => "notifyChat",
            "review" => "notifyReview",
            _ => return false,
        };
        self.device.notification_permission
            && self.cfg.b("", "systemNotifications")
            && self.cfg.b(s, "notifyServer")
            && !self.device.locked
            && detail != "reflection"
            && self.cfg.b(s, key)
            && !self.has_interest(s, u, "mute", target)
            && (self.foreground(s)
                || self.feed_allowed(s, "status")
                || (kind == "chat" && self.allowed(s, "chat"))
                || (kind == "review" && self.allowed(s, "review")))
    }
    pub(super) fn list_notices(&self, s: &str) -> PResult<Value> {
        let Ok((u, e)) = self.identity(s) else {
            return Ok(json!({"items":[],"locked":true,"truncated":false}));
        };
        let h = self.digest(&["subject", s, u]);
        let mut stmt=self.db.prepare("SELECT aid,kind,seen,resolved,presented,write_state,detail FROM notices WHERE server=?1 AND subject=?2 AND epoch=?3 AND write_state!='withdrawn' ORDER BY row_id DESC LIMIT 129").map_err(db_err)?;
        let mut q = stmt.query(params![s, h, e]).map_err(db_err)?;
        let mut items = vec![];
        while let Some(r) = q.next().map_err(db_err)? {
            items.push(json!({"actionId":r.get::<_,String>(0).map_err(db_err)?,"kind":r.get::<_,String>(1).map_err(db_err)?,"read":r.get::<_,bool>(2).map_err(db_err)?,"resolved":r.get::<_,bool>(3).map_err(db_err)?,"presentationClaimed":r.get::<_,bool>(4).map_err(db_err)?,"writeState":r.get::<_,String>(5).map_err(db_err)?,"detail":r.get::<_,String>(6).map_err(db_err)?}));
        }
        let truncated = items.len() > 128;
        items.truncate(128);
        Ok(json!({"locked":false,"items":items,"truncated":truncated}))
    }
    pub(super) fn view_notice(&mut self, aid: &str) -> PResult<Value> {
        self.actions.expire();
        let Some(n) = notice(&self.db, aid)? else {
            return Ok(disabled());
        };
        if !self.belongs(&n) || n.write == "withdrawn" {
            return Ok(disabled());
        }
        if self.actions.challenges.len() >= 64 {
            return Err(bad("actionBudget"));
        }
        let challenge = random_id(&self.db)?;
        self.actions.challenges.retain(|_, t| t.aid != aid);
        self.actions.challenges.insert(
            challenge.clone(),
            Ticket {
                server: n.server.clone(),
                aid: aid.into(),
                issued: Instant::now(),
            },
        );
        Ok(
            json!({"status":"revalidate","actionId":aid,"serverId":n.server,"authEpoch":n.epoch,"kind":n.kind,"detail":n.detail,"challengeId":challenge}),
        )
    }
    pub(super) fn inbox_op(&mut self, r: &Value) -> PResult<Value> {
        self.actions.expire();
        let s = self.check_actor(r)?;
        let op = text(r, "op")?;
        match op {
            // Cold activation: match the opaque row against candidates from a new, bounded
            // authorized inbox read. No route, raw target, or write is restored from disk.
            "inbox.match" => {
                keys(
                    r,
                    &[
                        "op",
                        "serverId",
                        "userId",
                        "authEpoch",
                        "actionId",
                        "kind",
                        "businessId",
                        "targetId",
                    ],
                )?;
                let aid = opaque(text(r, "actionId")?)?;
                let b = id(text(r, "businessId")?)?;
                let target = id(text(r, "targetId")?)?;
                let kind = text(r, "kind")?;
                let user = text(r, "userId")?;
                let matched = notice(&self.db, aid)?.is_some_and(|n| {
                    n.server == s
                        && n.kind == kind
                        && n.write != "withdrawn"
                        && self.belongs(&n)
                        && self.matched(&n, user, b, target)
                });
                Ok(json!({"matched":matched}))
            }
            "inbox.baseline" => {
                keys(
                    r,
                    &["op", "serverId", "userId", "authEpoch", "domain", "record"],
                )?;
                let domain = text(r, "domain")?;
                if !matches!(domain, "status" | "chat") || !self.allowed(&s, domain) {
                    return Err(bad("invalidNotificationDomain"));
                }
                let subject = self.digest(&["subject", &s, text(r, "userId")?]);
                let args = params![s, subject, num(r, "authEpoch")?, domain, self.cfg.revision];
                if flag(r, "record")? {
                    self.db.execute("INSERT INTO notice_baselines(server,subject,epoch,domain,revision)
                        VALUES(?1,?2,?3,?4,?5) ON CONFLICT(server,subject,domain) DO UPDATE SET
                        epoch=excluded.epoch,revision=excluded.revision WHERE epoch!=excluded.epoch OR revision!=excluded.revision", args).map_err(db_err)?;
                }
                let ready: bool = self
                    .db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM notice_baselines
                    WHERE server=?1 AND subject=?2 AND epoch=?3 AND domain=?4 AND revision=?5)",
                        args,
                        |row| row.get(0),
                    )
                    .map_err(db_err)?;
                Ok(json!({"ready":ready}))
            }
            "inbox.reconcile" => self.reconcile_notices(&s, r),
            "inbox.ingest" => self.ingest(&s, r),
            "inbox.presentable" => self.present(&s, r),
            "inbox.revalidate" => self.revalidate(&s, r),
            "inbox.confirm" => self.confirm(&s, r),
            "inbox.receipt" => self.receipt(&s, r),
            // A system gesture is foreground interaction, not a Web pane. Re-check
            // the exact claimed, unread row and current settings even after dialing.
            "inbox.decisionState" => {
                keys(
                    r,
                    &[
                        "op",
                        "serverId",
                        "userId",
                        "authEpoch",
                        "actionId",
                        "receiptId",
                        "businessId",
                        "targetId",
                    ],
                )?;
                let aid = opaque(text(r, "actionId")?)?;
                let user = text(r, "userId")?;
                let b = id(text(r, "businessId")?)?;
                let target = id(text(r, "targetId")?)?;
                let receipt = r.get("receiptId").filter(|v| !v.is_null());
                let allowed = self.device.foreground
                    && self.device.notification_permission
                    && self.cfg.b(&s, "allowApprove")
                    && self.cfg.b(&s, "notifyWaiting")
                    && self.cfg.b(&s, "status")
                    && self.cfg.b(&s, "background")
                    && !self.cfg.b("", "pauseAll")
                    && !self.has_interest(&s, user, "mute", target)
                    && notice(&self.db, aid)?.is_some_and(|n| {
                        n.server == s
                            && n.kind == "waiting"
                            && n.detail == "permission"
                            && self.belongs(&n)
                            && self.matched(&n, user, b, target)
                            && n.presented
                            && !n.read
                            && !n.resolved
                            && match receipt {
                                None => n.write.is_empty(),
                                Some(v) => {
                                    n.write == "uncertain"
                                        && v.as_str()
                                            .and_then(|k| self.actions.receipts.get(k))
                                            .is_some_and(|c| {
                                                c.ticket.server == s
                                                    && c.ticket.aid == aid
                                                    && c.business == b
                                                    && c.target == target
                                            })
                                }
                            }
                    });
                Ok(json!({"allowed":allowed,"revision":self.cfg.revision}))
            }
            "inbox.invalidate" => {
                keys(r, &["op", "serverId", "userId", "authEpoch", "actionId"])?;
                let aid = opaque(text(r, "actionId")?)?;
                let Some(n) = notice(&self.db, aid)? else {
                    return Ok(disabled());
                };
                if n.server != s || !self.belongs(&n) {
                    return Ok(disabled());
                }
                self.withdraw(aid)?;
                Ok(json!({"withdraw":aid,"refresh":true}))
            }
            _ => Err(bad("unsupportedNativeOperation")),
        }
    }
    // Reconcile hashed indexes after a process restart. No target or business
    // identifier is restored from disk and the service only calls this with a
    // complete, freshly authorized authoritative page set.
    fn reconcile_notices(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &["op", "serverId", "userId", "authEpoch", "kind", "present"],
        )?;
        let kind = text(r, "kind")?;
        let user = text(r, "userId")?;
        if !matches!(kind, "waiting" | "chat")
            || !self.allowed(s, "status")
            || (kind == "chat" && !self.allowed(s, "chat"))
        {
            return Err(bad("invalidNotificationDomain"));
        }
        let rows = r["present"]
            .as_array()
            .filter(|a| a.len() <= 256)
            .ok_or_else(|| bad("invalidNotification"))?;
        let mut keep = std::collections::BTreeSet::new();
        for row in rows {
            keys(row, &["targetId", "businessId"])?;
            let target = id(text(row, "targetId")?)?;
            let business = id(text(row, "businessId")?)?;
            keep.insert((
                self.digest(&["target", s, user, target]),
                self.business_key(s, user, kind, target, business),
            ));
        }
        let subject = self.digest(&["subject", s, user]);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let mut ids = Vec::new();
        {
            let mut q = tx.prepare("SELECT aid,target,business FROM notices WHERE server=?1 AND subject=?2 AND epoch=?3 AND kind=?4 AND resolved=0 LIMIT 2048").map_err(db_err)?;
            let mut old = q
                .query(params![s, subject, num(r, "authEpoch")?, kind])
                .map_err(db_err)?;
            while let Some(row) = old.next().map_err(db_err)? {
                if !keep.contains(&(row.get(1).map_err(db_err)?, row.get(2).map_err(db_err)?)) {
                    ids.push(row.get::<_, String>(0).map_err(db_err)?);
                }
            }
        }
        for aid in &ids {
            tx.execute(
                "UPDATE notices SET resolved=1,write_state='withdrawn' WHERE aid=?",
                [aid],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        for aid in &ids {
            self.actions.drop_aid(aid);
        }
        Ok(json!({"withdrawnActionIds":ids}))
    }
    fn ingest(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "userId",
                "authEpoch",
                "kind",
                "businessId",
                "targetId",
                "detail",
                "source",
                "belongsToMe",
                "resolved",
                "visible",
                "backgroundTask",
                "baseline",
                "parked",
                "watermark",
            ],
        )?;
        let user = text(r, "userId")?;
        let epoch = num(r, "authEpoch")?;
        let kind = text(r, "kind")?;
        let detail = text(r, "detail")?;
        let b = id(text(r, "businessId")?)?;
        let target = id(text(r, "targetId")?)?;
        let source = text(r, "source")?;
        if !valid_type(kind, detail)
            || !matches!(source, "inbox" | "attention" | "chat" | "activity")
        {
            return Err(bad("invalidNotification"));
        }
        let mine = flag(r, "belongsToMe")?;
        let resolved = flag(r, "resolved")?;
        let visible = flag(r, "visible")?;
        let baseline = r
            .get("baseline")
            .map(|_| flag(r, "baseline"))
            .transpose()?
            .unwrap_or(false);
        let unrelated = r
            .get("backgroundTask")
            .map(|_| flag(r, "backgroundTask"))
            .transpose()?
            .unwrap_or(false)
            || r.get("parked")
                .map(|_| flag(r, "parked"))
                .transpose()?
                .unwrap_or(false);
        let watermark = water(r)?;
        if kind != "chat" && watermark.is_some() {
            return Err(bad("unexpectedWatermark"));
        }
        let h = self.digest(&["subject", s, user]);
        let business = self.business_key(s, user, kind, target, b);
        let th = self.digest(&["target", s, user, target]);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let old=tx.query_row("SELECT aid,epoch,target,detail,watermark,resolved FROM notices WHERE server=?1 AND subject=?2 AND kind=?3 AND business=?4",params![s,h,kind,business],|row|Ok((row.get::<_,String>(0)?,row.get::<_,u64>(1)?,row.get::<_,Vec<u8>>(2)?,row.get::<_,String>(3)?,row.get::<_,Option<u64>>(4)?,row.get::<_,bool>(5)?))).optional().map_err(db_err)?;
        if !mine {
            let withdrawn = old.as_ref().map(|v| v.0.clone());
            if let Some(a) = &withdrawn {
                tx.execute(
                    "UPDATE notices SET resolved=1,write_state='withdrawn' WHERE aid=?",
                    [a],
                )
                .map_err(db_err)?;
            }
            tx.commit().map_err(db_err)?;
            if let Some(a) = &withdrawn {
                self.actions.drop_aid(a);
            }
            return Ok(json!({"status":"outOfScope","notify":false,"withdraw":withdrawn}));
        }
        let prior = old.is_some();
        let mut withdrawn = None;
        let mut done = resolved;
        let aid;
        if let Some((old_id, old_epoch, old_target, old_detail, old_water, old_done)) = old {
            if th != old_target || old_detail != detail || watermark != old_water {
                return Err(bad("notificationTargetChanged"));
            }
            aid = if old_epoch == epoch {
                old_id.clone()
            } else {
                withdrawn = Some(old_id.clone());
                random_id(&tx)?
            };
            done |= old_done;
            tx.execute(
                "UPDATE notices SET aid=?1,epoch=?2,resolved=?3 WHERE aid=?4",
                params![aid, epoch, done, old_id],
            )
            .map_err(db_err)?;
        } else {
            // At capacity reject new entries instead of forgetting deduplication and ringing old requests again.
            let count: u64 = tx
                .query_row(
                    "SELECT count(*) FROM notices WHERE server=?1 AND subject=?2",
                    params![s, h],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            if count >= 2048 {
                return Err(bad("inboxLimit"));
            }
            aid = random_id(&tx)?;
            tx.execute("INSERT INTO notices(aid,server,subject,epoch,kind,business,target,detail,watermark,resolved) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![aid,s,h,epoch,kind,business,th,detail,watermark,done]).map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        if let Some(a) = &withdrawn {
            self.actions.drop_aid(a);
        }
        let silent = baseline
            || visible
            || done
            || unrelated
            || !self.can_present(s, user, kind, detail, target);
        if silent {
            self.actions.candidates.remove(&aid);
        }
        let notify = !prior && !silent && self.actions.candidates.len() < 128;
        if notify {
            self.actions
                .candidates
                .insert(aid.clone(), (s.into(), target.into(), Instant::now()));
        }
        if done {
            self.actions.drop_aid(&aid);
            withdrawn = Some(aid.clone());
        }
        Ok(
            json!({"status":if prior{"updated"}else{"added"},"actionId":aid,"notify":notify,"withdraw":withdrawn}),
        )
    }
    fn present(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "userId",
                "authEpoch",
                "actionId",
                "visible",
            ],
        )?;
        let aid = opaque(text(r, "actionId")?)?;
        let no = || json!({"presentable":false,"sound":false,"notification":null});
        if !self.actions.candidates.get(aid).is_some_and(|v| v.0 == s) {
            return Ok(no());
        }
        if r.get("visible")
            .map(|_| flag(r, "visible"))
            .transpose()?
            .unwrap_or(false)
        {
            self.actions.candidates.remove(aid);
            return Ok(no());
        }
        let Some((scope, target, _)) = self.actions.candidates.remove(aid) else {
            return Ok(no());
        };
        if scope != s {
            return Ok(no());
        }
        let Some(n) = notice(&self.db, aid)? else {
            return Ok(no());
        };
        if n.server != s
            || !self.belongs(&n)
            || n.read
            || n.resolved
            || n.presented
            || !self.can_present(s, text(r, "userId")?, &n.kind, &n.detail, &target)
        {
            return Ok(no());
        }
        let claimed=self.db.execute("UPDATE notices SET presented=1 WHERE aid=? AND presented=0 AND resolved=0 AND seen=0",[aid]).map_err(db_err)?==1;
        if !claimed {
            return Ok(no());
        }
        // kind is local delivery metadata, not part of the OS activation payload.
        Ok(
            json!({"presentable":true,"sound":self.cfg.b(s,"sound"),"kind":n.kind,"detail":n.detail,
            "canDecide":self.permits_verb(s,&n,"approve"),"revision":self.cfg.revision,
            "notification":{"actionId":aid}}),
        )
    }
    fn withdraw(&mut self, aid: &str) -> PResult<()> {
        // Keep only the keyed tombstone: deleting it would re-arm an already
        // claimed or uncertain write when another client replays an old page.
        self.db
            .execute(
                "UPDATE notices SET resolved=1,write_state='withdrawn' WHERE aid=?",
                [aid],
            )
            .map_err(db_err)?;
        self.actions.drop_aid(aid);
        Ok(())
    }
    fn gesture_foreground(&self, s: &str, verb: &str) -> bool {
        // A foreground native notification gesture need not open a Web pane.
        // check_actor already enforced the verified, online, unlocked binding.
        self.foreground(s) || (self.device.foreground && matches!(verb, "approve" | "deny"))
    }
    fn permits_verb(&self, s: &str, n: &Notice, verb: &str) -> bool {
        n.write.is_empty()
            && !n.resolved
            && match verb {
                "approve" | "deny" => {
                    n.kind == "waiting" && n.detail == "permission" && self.cfg.b(s, "allowApprove")
                }
                "reply" | "markRead" => n.kind == "chat" && n.watermark.is_some(),
                _ => false,
            }
    }
    fn revalidate(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "userId",
                "authEpoch",
                "actionId",
                "challengeId",
                "kind",
                "businessId",
                "targetId",
                "detail",
                "belongsToMe",
                "accessible",
                "pending",
                "canAct",
                "verb",
                "watermark",
            ],
        )?;
        let aid = opaque(text(r, "actionId")?)?;
        let ck = opaque(text(r, "challengeId")?)?;
        let b = id(text(r, "businessId")?)?;
        let target = id(text(r, "targetId")?)?;
        let verb = text(r, "verb")?;
        let user = text(r, "userId")?;
        let accessible = flag(r, "accessible")? && flag(r, "belongsToMe")?;
        let pending = flag(r, "pending")?;
        let can_act = flag(r, "canAct")?;
        if !self
            .actions
            .challenges
            .get(ck)
            .is_some_and(|t| t.server == s && t.aid == aid)
        {
            return Ok(disabled());
        }
        let Some(t) = self.actions.challenges.remove(ck) else {
            return Ok(disabled());
        };
        if t.server != s || t.aid != aid {
            return Ok(disabled());
        }
        let Some(n) = notice(&self.db, aid)? else {
            return Ok(disabled());
        };
        if n.server != s || !self.belongs(&n) {
            return Ok(disabled());
        }
        if !accessible {
            self.withdraw(aid)?;
            return Ok(json!({"status":"disabled","withdraw":aid,"refresh":true}));
        }
        if !self.matched(&n, user, b, target)
            || n.kind != text(r, "kind")?
            || n.detail != text(r, "detail")?
            || n.watermark != water(r)?
        {
            return Ok(disabled());
        }
        if verb == "view" {
            self.db
                .execute(
                    "UPDATE notices SET seen=1,resolved=max(resolved,?1) WHERE aid=?2",
                    params![!pending, aid],
                )
                .map_err(db_err)?;
            self.actions.candidates.remove(aid);
            return Ok(
                json!({"status":"open","serverId":s,"authEpoch":n.epoch,"kind":n.kind,"targetId":target,"businessId":b}),
            );
        }
        if !pending
            || !can_act
            || !self.gesture_foreground(s, verb)
            || !self.permits_verb(s, &n, verb)
        {
            return Ok(disabled());
        }
        if self.actions.confirmations.len() >= 32 {
            return Err(bad("actionBudget"));
        }
        let token = random_id(&self.db)?;
        self.actions.confirmations.insert(
            token.clone(),
            Confirm {
                ticket: t,
                verb: verb.into(),
                business: b.into(),
                target: target.into(),
                watermark: n.watermark,
            },
        );
        Ok(
            json!({"status":"confirm","confirmationId":token,"verb":verb,"targetId":target,"businessId":b,"watermark":n.watermark}),
        )
    }
    fn confirm(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "userId",
                "authEpoch",
                "confirmationId",
                "confirmed",
                "businessId",
                "targetId",
                "accessible",
                "canAct",
                "pending",
                "watermark",
            ],
        )?;
        let ck = opaque(text(r, "confirmationId")?)?;
        if !self
            .actions
            .confirmations
            .get(ck)
            .is_some_and(|c| c.ticket.server == s)
        {
            return Ok(disabled());
        }
        let Some(c) = self.actions.confirmations.remove(ck) else {
            return Ok(disabled());
        };
        let user = text(r, "userId")?;
        if c.ticket.server != s
            || !self.gesture_foreground(s, &c.verb)
            || !flag(r, "confirmed")?
            || !flag(r, "accessible")?
            || !flag(r, "canAct")?
            || !flag(r, "pending")?
            || c.business != id(text(r, "businessId")?)?
            || c.target != id(text(r, "targetId")?)?
            || c.watermark != water(r)?
        {
            return Ok(disabled());
        }
        let aid = &c.ticket.aid;
        let Some(n) = notice(&self.db, aid)? else {
            return Ok(disabled());
        };
        if n.server != s
            || !self.belongs(&n)
            || !self.matched(&n, user, &c.business, &c.target)
            || !self.permits_verb(s, &n, &c.verb)
        {
            return Ok(disabled());
        }
        if self.actions.receipts.len() >= 32 {
            return Err(bad("actionBudget"));
        }
        let receipt = random_id(&self.db)?;
        // The durable state is a prohibition, not a write outbox. A lost response or process
        // crash after this CAS will never send again, even after a stale notification is clicked.
        let claimed=self.db.execute("UPDATE notices SET write_state='uncertain' WHERE aid=? AND write_state='' AND resolved=0",[aid]).map_err(db_err)?;
        if claimed != 1 {
            return Ok(disabled());
        }
        let result = json!({"status":"sendOnce","receiptId":receipt,"serverId":s,"authEpoch":n.epoch,"verb":c.verb,"businessId":c.business,"targetId":c.target,"watermark":c.watermark});
        self.actions.receipts.insert(receipt, c);
        Ok(result)
    }
    fn receipt(&mut self, s: &str, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "userId",
                "authEpoch",
                "receiptId",
                "outcome",
            ],
        )?;
        let key = opaque(text(r, "receiptId")?)?;
        let outcome = text(r, "outcome")?;
        if !matches!(
            outcome,
            "success" | "denied" | "gone" | "handled" | "unknown" | "changed"
        ) {
            return Err(bad("invalidReceipt"));
        }
        if !self
            .actions
            .receipts
            .get(key)
            .is_some_and(|c| c.ticket.server == s)
        {
            return Ok(disabled());
        }
        let Some(c) = self.actions.receipts.remove(key) else {
            return Ok(disabled());
        };
        let aid = &c.ticket.aid;
        if c.ticket.server != s {
            return Ok(disabled());
        }
        let Some(n) = notice(&self.db, aid)? else {
            return Ok(disabled());
        };
        if n.server != s || !self.belongs(&n) || n.write != "uncertain" {
            return Ok(disabled());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        if outcome == "success" && c.verb == "markRead" {
            tx.execute("INSERT INTO read_watermarks VALUES(?1,?2,?3,?4) ON CONFLICT(server,subject,target) DO UPDATE SET watermark=max(watermark,excluded.watermark)",params![s,n.subject,n.target,c.watermark]).map_err(db_err)?;
        }
        if matches!(outcome, "gone" | "denied") {
            tx.execute(
                "UPDATE notices SET resolved=1,write_state='withdrawn' WHERE aid=?",
                [aid],
            )
            .map_err(db_err)?;
        } else {
            tx.execute(
                "UPDATE notices SET write_state=?1,resolved=max(resolved,?2) WHERE aid=?3",
                params![
                    if outcome == "unknown" {
                        "uncertain"
                    } else {
                        outcome
                    },
                    matches!(outcome, "success" | "handled"),
                    aid
                ],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        self.actions.drop_aid(aid);
        Ok(
            json!({"status":outcome,"refresh":true,"retry":false,"withdraw":if outcome!="unknown"{Some(aid)}else{None}}),
        )
    }
}
