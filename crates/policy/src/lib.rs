//! Local settings and a fail-closed scheduler. Keep exactly one owner of host lifecycle
//! observations per process. `open` never selects, connects, polls or restores a write.
mod inbox;
mod scheduler;
mod settings;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
pub use scheduler::WorkLease;
use serde_json::{json, Map, Value};
use settings::{Config, DOMAINS};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, time::Duration};

pub(crate) type PResult<T> = Result<T, String>;
pub(crate) fn bad(s: &str) -> String {
    s.to_owned()
}
pub(crate) fn db_err(_: rusqlite::Error) -> String {
    bad("policyStorageUnavailable")
}
pub(crate) fn text<'a>(v: &'a Value, k: &str) -> PResult<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| bad("invalidRequest"))
}
pub(crate) fn flag(v: &Value, k: &str) -> PResult<bool> {
    v.get(k)
        .and_then(Value::as_bool)
        .ok_or_else(|| bad("invalidRequest"))
}
pub(crate) fn num(v: &Value, k: &str) -> PResult<u64> {
    v.get(k)
        .and_then(Value::as_u64)
        .filter(|n| *n <= 9_007_199_254_740_991)
        .ok_or_else(|| bad("invalidRequest"))
}
pub(crate) fn id(s: &str) -> PResult<&str> {
    if !s.is_empty()
        && s.len() <= 160
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:@".contains(&b))
        && s != "."
        && s != ".."
    {
        Ok(s)
    } else {
        Err(bad("invalidIdentifier"))
    }
}
pub(crate) fn opaque(s: &str) -> PResult<&str> {
    if s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        Ok(s)
    } else {
        Err(bad("invalidActionId"))
    }
}
pub(crate) fn keys(v: &Value, allowed: &[&str]) -> PResult<()> {
    if v.as_object()
        .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
    {
        Ok(())
    } else {
        Err(bad("invalidRequestFields"))
    }
}
pub(crate) fn random_id(db: &Connection) -> PResult<String> {
    db.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))
        .map_err(db_err)
}

#[derive(Clone)]
struct Device {
    foreground: bool,
    locked: bool,
    eligible: bool,
    online: bool,
    metered: bool,
    charging: bool,
    power_saving: bool,
    power_saving_known: bool,
    notification_permission: bool,
    minute: Option<u16>,
}
impl Default for Device {
    fn default() -> Self {
        Self {
            foreground: false,
            locked: true,
            eligible: false,
            online: false,
            metered: true,
            charging: false,
            power_saving: true,
            power_saving_known: false,
            notification_permission: false,
            minute: None,
        }
    }
}
#[derive(Default, Clone)]
struct Live {
    selected: bool,
    visible: u32,
    user: Option<String>,
    epoch: Option<u64>,
    verified: bool,
}

/// A dedicated, app-private directory; never pass a WebView profile, a URL or a page path.
/// A separate native entry point is intentional: a local preferences UI is not an authority
/// on authentication, lock state, network responses, delivery or user confirmation.
pub struct PolicyStore {
    db: Connection,
    cfg: Config,
    device: Device,
    live: BTreeMap<String, Live>,
    salt: [u8; 32],
    work: scheduler::Work,
    actions: inbox::Actions,
}
const SCHEMA:&str="CREATE TABLE config_meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1),revision INTEGER NOT NULL,salt BLOB NOT NULL);
 INSERT INTO config_meta VALUES(1,0,randomblob(32));
 CREATE TABLE settings(scope TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(scope,key)) WITHOUT ROWID;
 CREATE TABLE bindings(server TEXT PRIMARY KEY,epoch INTEGER NOT NULL,subject BLOB NOT NULL,revoked INTEGER NOT NULL) WITHOUT ROWID;
 CREATE TABLE interests(server TEXT NOT NULL,subject BLOB NOT NULL,kind TEXT NOT NULL,target BLOB NOT NULL,PRIMARY KEY(server,subject,kind,target)) WITHOUT ROWID;
 CREATE TABLE notices(row_id INTEGER PRIMARY KEY,aid TEXT NOT NULL UNIQUE,server TEXT NOT NULL,subject BLOB NOT NULL,epoch INTEGER NOT NULL,kind TEXT NOT NULL,business BLOB NOT NULL,target BLOB NOT NULL,detail TEXT NOT NULL,watermark INTEGER,seen INTEGER NOT NULL DEFAULT 0,resolved INTEGER NOT NULL DEFAULT 0,presented INTEGER NOT NULL DEFAULT 0,write_state TEXT NOT NULL DEFAULT '',UNIQUE(server,subject,kind,business));
 CREATE INDEX notice_scope ON notices(server,subject,epoch,row_id);
 CREATE TABLE pacing(server TEXT NOT NULL,subject BLOB NOT NULL,domain TEXT NOT NULL,target BLOB NOT NULL,last INTEGER NOT NULL,due INTEGER NOT NULL,PRIMARY KEY(server,subject,domain,target)) WITHOUT ROWID;
 CREATE TABLE read_watermarks(server TEXT NOT NULL,subject BLOB NOT NULL,target BLOB NOT NULL,watermark INTEGER NOT NULL,PRIMARY KEY(server,subject,target)) WITHOUT ROWID;
 PRAGMA user_version=1;";
// A checkpoint says only that an initial authorized scan completed. Persist no
// active IDs, notification previews, payloads, decision proof, or send queue.
const NOTICE_CHECKPOINTS: &str = "CREATE TABLE notice_baselines(
 server TEXT NOT NULL,subject BLOB NOT NULL,epoch INTEGER NOT NULL,domain TEXT NOT NULL,
 revision INTEGER NOT NULL,PRIMARY KEY(server,subject,domain)) WITHOUT ROWID;
 PRAGMA user_version=2;";
impl PolicyStore {
    pub fn open(dir: &Path) -> PResult<Self> {
        std::fs::create_dir_all(dir).map_err(|_| bad("policyStorageUnavailable"))?;
        let mut db = Connection::open(dir.join("connector-policy.sqlite3")).map_err(db_err)?;
        db.busy_timeout(Duration::from_secs(3)).map_err(db_err)?;
        {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let version: i64 = tx
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .map_err(db_err)?;
            match version {
                0 => {
                    let tables: i64 = tx
                        .query_row(
                            "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(db_err)?;
                    if tables != 0 {
                        return Err(bad("unsupportedPolicySchema"));
                    }
                    tx.execute_batch(SCHEMA).map_err(db_err)?;
                }
                1 | 2 | 3 => {}
                _ => return Err(bad("unsupportedPolicySchema")),
            }
            if version < 2 {
                tx.execute_batch(NOTICE_CHECKPOINTS).map_err(db_err)?;
            }
            if version < 3 {
                if version > 0 && (cfg!(windows) || (version == 2 && cfg!(target_os = "android"))) {
                    tx.execute("INSERT OR IGNORE INTO settings(scope,key,value) VALUES('','systemNotifications','true')", []).map_err(db_err)?;
                }
                tx.pragma_update(None, "user_version", 3).map_err(db_err)?;
            }
            tx.commit().map_err(db_err)?;
        }
        db.execute_batch(
            "PRAGMA secure_delete=ON; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;",
        )
        .map_err(db_err)?;
        let salt: Vec<u8> = db
            .query_row("SELECT salt FROM config_meta WHERE singleton=1", [], |r| {
                r.get(0)
            })
            .map_err(db_err)?;
        let cfg = Config::load(&db)?;
        Ok(Self {
            db,
            cfg,
            device: Device::default(),
            live: BTreeMap::new(),
            salt: salt.try_into().map_err(|_| bad("invalidPolicyDatabase"))?,
            work: Default::default(),
            actions: Default::default(),
        })
    }
    fn digest(&self, components: &[&str]) -> Vec<u8> {
        // Only lookup indexes, never plaintext message bodies, routes, names, or business IDs on disk.
        let mut h = Sha256::new();
        h.update(self.salt);
        for s in components {
            h.update((s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        }
        h.finalize().to_vec()
    }
    fn identity(&self, s: &str) -> PResult<(&str, u64)> {
        let l = self
            .live
            .get(s)
            .filter(|l| l.selected && l.verified && !self.device.locked && self.device.online)
            .ok_or_else(|| bad("identityUnverified"))?;
        let user = l.user.as_deref().ok_or_else(|| bad("identityUnverified"))?;
        let epoch = l.epoch.ok_or_else(|| bad("identityUnverified"))?;
        let valid = self.registered_binding(s, epoch, user)?;
        if valid {
            Ok((user, epoch))
        } else {
            Err(bad("staleIdentity"))
        }
    }
    fn registered_binding(&self, id: &str, epoch: u64, subject: &str) -> PResult<bool> {
        self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM bindings WHERE server=?1 AND epoch=?2 AND subject=?3 AND revoked=0)",
            params![id, epoch, self.digest(&["subject", id, subject])], |r| r.get(0),
        ).map_err(db_err)
    }
    /// Retention only, never an online authorization. Device facts may have cleared
    /// `verified` before a foreground `/me`; no revoked/different binding can be kept.
    pub fn retained_scope_binding(&self, id: &str, epoch: u64, subject: &str) -> bool {
        !self.device.locked
            && self.live.get(id).is_some_and(|l| {
                l.selected && l.epoch == Some(epoch) && l.user.as_deref() == Some(subject)
            })
            && self.registered_binding(id, epoch, subject).unwrap_or(false)
    }
    /// Recheck a callback against both the live selection and the durable revocation fence.
    pub fn verified_scope(&self, id: &str, epoch: u64, subject: &str) -> bool {
        self.identity(id)
            .is_ok_and(|(u, e)| u == subject && e == epoch)
    }
    fn check_actor(&self, r: &Value) -> PResult<String> {
        let s = id(text(r, "serverId")?)?;
        let (u, e) = self.identity(s)?;
        if e != num(r, "authEpoch")? || u != id(text(r, "userId")?)? {
            return Err(bad("staleIdentity"));
        }
        Ok(s.to_owned())
    }
    fn foreground(&self, s: &str) -> bool {
        self.device.foreground
            && !self.device.locked
            && self
                .live
                .get(s)
                .is_some_and(|l| l.selected && l.visible > 0)
    }
    fn blockers(&self, s: &str) -> Vec<String> {
        let mut v = vec![];
        let l = self.live.get(s);
        if !l.is_some_and(|l| l.selected) {
            v.push("notSelected");
        }
        if !self.cfg.b(s, "background") {
            v.push("backgroundOff");
        }
        if self.cfg.b("", "pauseAll") {
            v.push("pausedAll");
        }
        if self.device.locked {
            v.push("locked");
        }
        if !self.device.online {
            v.push("offline");
        }
        if !self.device.eligible {
            v.push("ineligible");
        }
        if self.cfg.b("", "unmeteredOnly") && self.device.metered {
            v.push("metered");
        }
        if self.cfg.b("", "chargingOnly") && !self.device.charging {
            v.push("notCharging");
        }
        if self.cfg.b("", "respectPowerSaving") && self.device.power_saving {
            v.push("powerSaving");
        }
        if self.identity(s).is_err() {
            v.push("identityUnverified");
        }
        v.into_iter().map(str::to_owned).collect()
    }
    /// Foreground automatic work does not require a Web pane or consent to background
    /// execution. Manual reads remain separate from these automatic work restrictions.
    pub fn foreground_narrator_work(&self, s: &str) -> bool {
        let d = &self.device;
        d.foreground
            && !d.locked
            && d.online
            && self.identity(s).is_ok()
            && !self.cfg.b("", "pauseAll")
            && (!self.cfg.b("", "unmeteredOnly") || !d.metered)
            && (!self.cfg.b("", "chargingOnly") || d.charging)
            && (!self.cfg.b("", "respectPowerSaving") || !d.power_saving_known || !d.power_saving)
    }
    /// Permission to *revalidate* a previously bound OS session, never to read
    /// content without a fresh identity check. No initial sign-in in background.
    pub fn may_restore_background(&self, id: &str, epoch: u64, subject: &str) -> bool {
        !self.device.foreground
            && self.retained_scope_binding(id, epoch, subject)
            && self
                .blockers(id)
                .iter()
                .all(|reason| reason == "identityUnverified")
            && ["status", "messages", "chat", "review"]
                .iter()
                .any(|domain| self.cfg.b(id, domain) && self.domain_limits(id, domain).is_empty())
    }
    /// Background eligibility only. Foreground user-opened original Web is separately owned by the host.
    pub fn allowed(&self, s: &str, domain: &str) -> bool {
        DOMAINS.contains(&domain)
            && self.cfg.b(s, domain)
            && self.blockers(s).is_empty()
            && self.domain_limits(s, domain).is_empty()
    }
    /// Native foreground reminders do not require (or grant) background execution.
    /// Keep the background-only `allowed` contract for lifecycle and reader scheduling.
    pub fn feed_allowed(&self, s: &str, domain: &str) -> bool {
        self.allowed(s, domain)
            || (matches!(domain, "status" | "chat")
                && self.cfg.b("", "systemNotifications")
                && self.cfg.b(s, "notifyServer")
                && self.cfg.b(s, "status")
                && self.cfg.b(s, domain)
                && self.foreground_narrator_work(s))
    }
    fn domain_limits(&self, s: &str, d: &str) -> Vec<&'static str> {
        let mut reasons = vec![];
        if d == "git" && self.cfg.n(s, "gitLimit") == 0 {
            reasons.push("gitLimitZero");
        }
        if d == "prefetch" {
            if !self.cfg.b(s, "accelerate") {
                reasons.push("accelerationOff");
            }
            if self.cfg.n("", "publicBudgetMiB") == 0 {
                reasons.push("publicBudgetZero");
            }
        }
        reasons
    }
    fn policy_view(&self, s: &str) -> Value {
        // Global rows describe a default (no invented selection/identity); device restrictions
        // and configured domain ceilings are still reported independently of inheritance.
        let mut blocked = self.blockers(s);
        if s.is_empty() {
            blocked.retain(|b| !matches!(b.as_str(), "notSelected" | "identityUnverified"));
        }
        let mut result = self.cfg.view(s, &blocked);
        let edit_rows = result["settings"].as_object_mut().expect("settings schema");
        for (key, row) in edit_rows.iter_mut() {
            let mut limits = vec![];
            if key == "background" || DOMAINS.contains(&key.as_str()) {
                if s.is_empty() {
                    limits.extend(blocked.iter().map(String::as_str));
                }
                limits.extend(self.domain_limits(s, key));
            }
            if matches!(
                key.as_str(),
                "systemNotifications"
                    | "notifyServer"
                    | "notifyOutline"
                    | "notifyPlan"
                    | "quickOutline"
                    | "quickPlan"
                    | "notifyDone"
                    | "notifyWaiting"
                    | "notifyChat"
                    | "notifyReview"
                    | "sound"
            ) {
                if key != "systemNotifications" && !self.cfg.b("", "systemNotifications") {
                    limits.push("systemNotificationsOff");
                }
                if !matches!(key.as_str(), "systemNotifications" | "notifyServer")
                    && !self.cfg.b(s, "notifyServer")
                {
                    limits.push("notifyServerOff");
                }
                if settings::quick_setting(key) && self.identity(s).is_err() {
                    limits.push("identityUnverified");
                }
                if !self.device.notification_permission {
                    limits.push("notificationPermissionDenied");
                }
                if self.device.locked {
                    limits.push("locked");
                }
            }
            if !limits.is_empty() {
                row["active"] = json!(false);
                let why = row["blockedReasons"]
                    .as_array_mut()
                    .expect("settings schema");
                for reason in limits {
                    if !why.iter().any(|v| v.as_str() == Some(reason)) {
                        why.push(json!(reason));
                    }
                }
            }
        }
        result
    }
    fn server_state(&self, s: &str) -> Value {
        let reasons = self.blockers(s);
        let domains: Vec<_> = DOMAINS
            .iter()
            .copied()
            .filter(|d| {
                reasons.is_empty() && self.cfg.b(s, d) && self.domain_limits(s, d).is_empty()
            })
            .collect();
        let fg = self.foreground(s);
        let l = self.live.get(s);
        let selected = l.is_some_and(|r| r.selected);
        let needs_revalidation = selected && reasons.iter().any(|r| r == "identityUnverified");
        json!({"selected":selected,"visiblePanes":self.visible_panes(s),"foregroundAllowed":fg,"backgroundAllowed":!domains.is_empty(),"blockedReasons":reasons,"allowedDomains":domains,"needsRevalidation":needs_revalidation,"suspendHiddenWebViews":true,"stopConnection":!fg&&domains.is_empty(),"authEpoch":l.and_then(|r|r.epoch)})
    }
    pub fn device_state(&self) -> (bool, bool, bool) {
        (
            self.device.foreground,
            self.device.locked,
            self.device.online,
        )
    }
    pub fn visible_panes(&self, s: &str) -> u32 {
        self.live.get(s).map_or(0, |l| l.visible)
    }
    fn snapshot(&mut self) -> Value {
        let cancelled = self.reconcile();
        let servers: Map<_, _> = self
            .live
            .keys()
            .map(|s| (s.clone(), self.server_state(s)))
            .collect();
        let d = &self.device;
        json!({"servers":servers,"device":{"locked":d.locked,"foreground":d.foreground,"online":d.online,"eligible":d.eligible,"notificationPermission":d.notification_permission,"metered":d.metered,"charging":d.charging,"powerSaving":d.power_saving},"cancelled":cancelled,"revision":self.cfg.revision})
    }
    /// Allowlist for a *local, user-controlled settings UI*. Never route remote pages here.
    pub fn dispatch(&mut self, r: &Value) -> PResult<Value> {
        match text(r, "op")? {
            "policy.get" => {
                keys(r, &["op", "scope", "serverId"])?;
                self.refresh()?;
                Ok(self.policy_view(&Config::scope(r)?))
            }
            "policy.set" | "policy.reset" => {
                if ["quickPlan", "quickOutline"]
                    .iter()
                    .any(|k| r["patch"][*k] == true)
                {
                    let scope = Config::scope(r)?;
                    if scope.is_empty() || !self.device.foreground || self.identity(&scope).is_err()
                    {
                        return Err(bad("identityUnverified"));
                    }
                }
                let (s, c) = Config::modify(&mut self.db, r, text(r, "op")? == "policy.reset")?;
                self.cfg = c;
                let schedule = self.snapshot();
                let mut result = self.policy_view(&s);
                result["cancelled"] = schedule["cancelled"].clone();
                result["servers"] = schedule["servers"].clone();
                Ok(result)
            }
            "inbox.list" => {
                keys(r, &["op", "serverId"])?;
                self.list_notices(id(text(r, "serverId")?)?)
            }
            "inbox.view" => {
                keys(r, &["op", "actionId"])?;
                self.view_notice(opaque(text(r, "actionId")?)?)
            }
            "policy.interest" => self.interest(r),
            _ => Err(bad("unsupportedPolicyOperation")),
        }
    }
    /// For OS observations, authenticated runtime reads/receipts, and native user gestures ONLY.
    pub fn dispatch_native(&mut self, r: &Value) -> PResult<Value> {
        let op = text(r, "op")?;
        if matches!(op, "inbox.quickEligible" | "inbox.quickClaim") {
            let refreshed = self.refresh().is_ok();
            return Ok(self.quick_notice_op(r, op == "inbox.quickClaim", refreshed));
        }
        self.refresh()?;
        match op {
            "device.update" => self.update(r),
            "device.scope" => self.scope(r),
            "device.revoke" => self.revoke(r),
            "device.state" => {
                keys(r, &["op"])?;
                Ok(self.snapshot())
            }
            "work.poll" | "work.event" | "work.finish" | "work.chatPage" | "work.summary"
            | "work.inspect" => self.work_op(r),
            "inbox.baseline"
            | "inbox.reconcile"
            | "inbox.ingest"
            | "inbox.match"
            | "inbox.presentable"
            | "inbox.revalidate"
            | "inbox.confirm"
            | "inbox.receipt"
            | "inbox.decisionState"
            | "inbox.invalidate" => self.inbox_op(r),
            _ => Err(bad("unsupportedNativeOperation")),
        }
    }
    fn refresh(&mut self) -> PResult<()> {
        let revision: u64 = self
            .db
            .query_row(
                "SELECT revision FROM config_meta WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        if revision != self.cfg.revision {
            self.cfg = Config::load(&self.db)?;
            self.cancel_ineligible();
        }
        Ok(())
    }
    fn update(&mut self, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "foreground",
                "locked",
                "eligible",
                "online",
                "metered",
                "charging",
                "powerSaving",
                "notificationPermission",
                "minuteOfDay",
            ],
        )?;
        let mut d = self.device.clone();
        for (k, p) in [
            ("foreground", &mut d.foreground),
            ("locked", &mut d.locked),
            ("eligible", &mut d.eligible),
            ("online", &mut d.online),
            ("metered", &mut d.metered),
            ("charging", &mut d.charging),
            ("powerSaving", &mut d.power_saving),
            ("notificationPermission", &mut d.notification_permission),
        ] {
            if r.get(k).is_some() {
                *p = flag(r, k)?;
            }
        }
        // Some hosts cannot observe power state. Unknown still blocks background work,
        // but does not masquerade as active power saving in the foreground.
        d.power_saving_known |= r.get("powerSaving").is_some();
        if r.get("minuteOfDay").is_some() {
            let n = num(r, "minuteOfDay")?;
            if n >= 1440 {
                return Err(bad("invalidMinute"));
            }
            d.minute = Some(n as u16);
        }
        if self.device.notification_permission && !d.notification_permission {
            self.actions.clear_all();
        }
        if d.locked || !d.online || (!self.device.foreground && d.foreground) {
            for l in self.live.values_mut() {
                l.verified = false;
            }
            self.clear_ephemeral_all();
        }
        self.device = d;
        Ok(self.snapshot())
    }
    fn scope(&mut self, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "selected",
                "visiblePanes",
                "userId",
                "authEpoch",
                "verified",
            ],
        )?;
        let s = id(text(r, "serverId")?)?;
        let selected = flag(r, "selected")?;
        let visible = num(r, "visiblePanes")?;
        if visible > 64 || (!selected && visible > 0) {
            return Err(bad("invalidPaneCount"));
        }
        let verified = if r.get("verified").is_some() {
            flag(r, "verified")?
        } else {
            false
        };
        let u = r
            .get("userId")
            .filter(|v| !v.is_null())
            .map(|_| id(text(r, "userId")?))
            .transpose()?;
        let e = r
            .get("authEpoch")
            .filter(|v| !v.is_null())
            .map(|_| num(r, "authEpoch"))
            .transpose()?;
        if verified
            && (!selected
                || u.is_none()
                || e.is_none()
                || self.device.locked
                || !self.device.online)
        {
            return Err(bad("identityUnverified"));
        }
        if u.is_some() != e.is_some() {
            return Err(bad("incompleteIdentity"));
        }
        if selected && !self.live.contains_key(s) && self.live.len() >= 256 {
            return Err(bad("scopeLimit"));
        }
        if let (Some(u), Some(e)) = (u, e) {
            let h = self.digest(&["subject", s, u]);
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let previous = tx
                .query_row(
                    "SELECT epoch,subject,revoked FROM bindings WHERE server=?",
                    [s],
                    |r| {
                        Ok((
                            r.get::<_, u64>(0)?,
                            r.get::<_, Vec<u8>>(1)?,
                            r.get::<_, bool>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(db_err)?;
            if let Some((old, h0, revoked)) = &previous {
                if e < *old || (e == *old && (*revoked || &h != h0)) {
                    return Err(bad("staleIdentity"));
                }
            }
            if verified {
                if previous.as_ref().is_some_and(|(old, _, _)| *old != e) {
                    forget_quick(&tx, s)?;
                }
                if previous.as_ref().is_some_and(|(_, h0, _)| h0 != &h) {
                    purge_private(&tx, s)?;
                }
                tx.execute("INSERT INTO bindings VALUES(?1,?2,?3,0) ON CONFLICT(server) DO UPDATE SET epoch=excluded.epoch,subject=excluded.subject,revoked=0",params![s,e,h]).map_err(db_err)?;
            }
            tx.commit().map_err(db_err)?;
        }
        let prior = self.live.get(s).cloned().unwrap_or_default();
        let next = Live {
            selected,
            visible: visible as u32,
            user: u.map(str::to_owned),
            epoch: e,
            verified,
        };
        if !selected || !verified || next.epoch != prior.epoch || next.user != prior.user {
            self.clear_ephemeral(s);
        }
        if selected {
            self.live.insert(s.into(), next);
        } else {
            self.live.remove(s);
        }
        let mut result = self.snapshot();
        if !selected {
            result["servers"][s] = self.server_state(s);
        }
        Ok(result)
    }
    fn revoke(&mut self, r: &Value) -> PResult<Value> {
        keys(r, &["op", "serverId", "authEpoch"])?;
        let s = id(text(r, "serverId")?)?;
        let e = num(r, "authEpoch")?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let previous = tx
            .query_row("SELECT epoch FROM bindings WHERE server=?", [s], |r| {
                r.get::<_, u64>(0)
            })
            .optional()
            .map_err(db_err)?;
        if previous.is_some_and(|old| old > e) {
            return Err(bad("staleIdentity"));
        }
        tx.execute("INSERT INTO bindings VALUES(?1,?2,x'',1) ON CONFLICT(server) DO UPDATE SET epoch=excluded.epoch,subject=x'',revoked=1",params![s,e]).map_err(db_err)?;
        purge_private(&tx, s)?;
        tx.commit().map_err(db_err)?;
        self.live.remove(s);
        self.clear_ephemeral(s);
        let mut result = self.snapshot();
        result["servers"][s] = self.server_state(s);
        Ok(result)
    }
    /// Native-only final phase of explicit server removal. Logging out must not call this.
    /// Keep the revocation fence so a callback from the deleted profile cannot revive it.
    pub fn forget_server(&mut self, s: &str) -> PResult<()> {
        id(s)?;
        if self.live.contains_key(s) {
            return Err(bad("revokeBeforeRemove"));
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let active: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM bindings WHERE server=? AND revoked=0)",
                [s],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if active {
            return Err(bad("revokeBeforeRemove"));
        }
        purge_private(&tx, s)?;
        let changed = tx
            .execute("DELETE FROM settings WHERE scope=?", [s])
            .map_err(db_err)?;
        if changed!=0 && tx.execute("UPDATE config_meta SET revision=revision+1 WHERE singleton=1 AND revision<9007199254740991",[]).map_err(db_err)? !=1{return Err(bad("revisionExhausted"));}
        tx.commit().map_err(db_err)?;
        self.clear_ephemeral(s);
        self.refresh()?;
        Ok(())
    }
    fn clear_ephemeral_all(&mut self) {
        self.actions.clear_all();
        self.work.clear_volatile(None);
    }
    fn clear_ephemeral(&mut self, s: &str) {
        self.actions.clear_scope(s);
        self.work.clear_volatile(Some(s));
    }
    fn interest(&mut self, r: &Value) -> PResult<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "authEpoch",
                "kind",
                "targetId",
                "deviceId",
                "enabled",
            ],
        )?;
        let s = id(text(r, "serverId")?)?;
        let (u, e) = self.identity(s)?;
        if e != num(r, "authEpoch")? {
            return Err(bad("staleIdentity"));
        }
        let kind = text(r, "kind")?;
        if !matches!(kind, "pinNarrator" | "pinGit" | "mute") {
            return Err(bad("invalidInterest"));
        }
        let target = id(text(r, "targetId")?)?;
        let enabled = flag(r, "enabled")?;
        let bound = if kind == "pinGit" {
            Self::git_target(id(text(r, "deviceId")?)?, target)
        } else {
            if r.get("deviceId").is_some() {
                return Err(bad("invalidRequestFields"));
            }
            target.to_owned()
        };
        let subject = self.digest(&["subject", s, u]);
        let h = self.digest(&["interest", s, u, kind, &bound]);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        if enabled {
            let count:u32=tx.query_row("SELECT count(*) FROM interests WHERE server=?1 AND subject=?2 AND kind=?3 AND target<>?4",params![s,subject,kind,h],|r|r.get(0)).map_err(db_err)?;
            let limit = match kind {
                "pinGit" => self.cfg.n(s, "gitLimit"),
                "pinNarrator" => 50,
                _ => 512,
            };
            if u64::from(count) >= limit {
                return Err(bad("interestLimit"));
            }
            tx.execute(
                "INSERT OR IGNORE INTO interests VALUES(?1,?2,?3,?4)",
                params![s, subject, kind, h],
            )
            .map_err(db_err)?;
        } else {
            tx.execute(
                "DELETE FROM interests WHERE server=?1 AND subject=?2 AND kind=?3 AND target=?4",
                params![s, subject, kind, h],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        let state = self.snapshot();
        Ok(json!({"enabled":enabled,"cancelled":state["cancelled"]}))
    }
    fn has_interest(&self, s: &str, u: &str, kind: &str, target: &str) -> bool {
        self.db.query_row("SELECT EXISTS(SELECT 1 FROM interests WHERE server=?1 AND subject=?2 AND kind=?3 AND target=?4)",params![s,self.digest(&["subject",s,u]),kind,self.digest(&["interest",s,u,kind,target])],|r|r.get(0)).unwrap_or(false)
    }
}
fn forget_quick(tx: &Connection, s: &str) -> PResult<()> {
    let changed = tx
        .execute(
            "DELETE FROM settings WHERE scope=? AND key IN ('quickOutline','quickPlan')",
            [s],
        )
        .map_err(db_err)?;
    if changed != 0 && tx.execute("UPDATE config_meta SET revision=revision+1 WHERE singleton=1 AND revision<9007199254740991", []).map_err(db_err)? != 1 {
        return Err(bad("revisionExhausted"));
    }
    Ok(())
}
fn purge_private(tx: &Connection, s: &str) -> PResult<()> {
    forget_quick(tx, s)?;
    for sql in [
        "DELETE FROM notices WHERE server=?",
        "DELETE FROM notice_baselines WHERE server=?",
        "DELETE FROM interests WHERE server=?",
        "DELETE FROM pacing WHERE server=?",
        "DELETE FROM read_watermarks WHERE server=?",
    ] {
        tx.execute(sql, [s]).map_err(db_err)?;
    }
    Ok(())
}
impl Drop for PolicyStore {
    fn drop(&mut self) {
        self.work.cancel_all();
    }
}

impl PolicyStore {
    /// Native-only single-service initialization. Does not create a new settings implementation.
    pub fn collapse_to_global(&mut self, server: Option<&str>) -> PResult<()> {
        self.cfg = Config::collapse_single(&mut self.db, server)?;
        self.work.cancel_all();
        Ok(())
    }
}
