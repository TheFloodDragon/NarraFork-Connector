use crate::{bad, db_err, id, keys, num, text, PResult};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

#[path = "shortcut.rs"]
mod shortcut;
const KEY_BINDINGS: [&str; 6] = [
    "keySave",
    "keySearch",
    "keyNextTab",
    "keyPrevTab",
    "keyCloseTab",
    "keyDownloads",
];
const TONES: &[&str] = &["chime", "bell", "pulse"];

const MOBILE: bool = cfg!(any(target_os = "android", target_env = "ohos"));
#[derive(Clone, Copy)]
enum ValueType {
    Bool(bool),
    Int(u64, u64, u64),
    Choice(&'static str, &'static [&'static str]),
    Shortcut(&'static str),
}
#[derive(Clone, Copy)]
struct Def {
    key: &'static str,
    typ: ValueType,
    global_only: bool,
    local_ceiling: bool,
}
const fn both(key: &'static str, typ: ValueType) -> Def {
    Def {
        key,
        typ,
        global_only: false,
        local_ceiling: false,
    }
}
const fn global(key: &'static str, typ: ValueType) -> Def {
    Def {
        global_only: true,
        ..both(key, typ)
    }
}
const fn cap(key: &'static str, typ: ValueType) -> Def {
    Def {
        local_ceiling: true,
        ..both(key, typ)
    }
}
use ValueType::{Bool, Choice, Int, Shortcut};
const DEFS: &[Def] = &[
    global("keepRunningOnClose", Bool(false)),
    global("askOnClose", Bool(true)),
    both("openMode", Choice("tab", &["tab", "window"])),
    both("keySave", Shortcut("Ctrl+S")),
    both("keySearch", Shortcut("Ctrl+F")),
    global("keyNextTab", Shortcut("Ctrl+Tab")),
    global("keyPrevTab", Shortcut("Ctrl+Shift+Tab")),
    global("keyCloseTab", Shortcut("Ctrl+W")),
    global("keyDownloads", Shortcut("Ctrl+J")),
    global("soundMasterMuted", Bool(false)),
    global("soundMasterVolume", Int(80, 0, 100)),
    both("soundVolumeDone", Int(100, 0, 100)),
    both("soundVolumeWaiting", Int(100, 0, 100)),
    both("soundVolumeChat", Int(100, 0, 100)),
    both("soundVolumeReview", Int(100, 0, 100)),
    both("soundVolumeError", Int(100, 0, 100)),
    both("soundVolumeDownload", Int(100, 0, 100)),
    both("soundToneDone", Choice("chime", TONES)),
    both("soundToneWaiting", Choice("bell", TONES)),
    both("soundToneChat", Choice("pulse", TONES)),
    both("soundToneReview", Choice("bell", TONES)),
    both("soundToneError", Choice("pulse", TONES)),
    both("soundToneDownload", Choice("chime", TONES)),
    global("restoreSelected", Bool(false)),
    global("pauseAll", Bool(false)),
    global("unmeteredOnly", Bool(false)),
    global("chargingOnly", Bool(false)),
    global("respectPowerSaving", Bool(true)),
    global("quietEnabled", Bool(false)),
    global("quietStart", Int(1320, 0, 1439)),
    global("quietEnd", Int(420, 0, 1439)),
    global("theme", Choice("system", &["system", "light", "dark"])),
    global("language", Choice("system", &["system", "zh-CN", "en"])),
    global("reduceMotion", Bool(false)),
    global("restoreLayout", Bool(true)),
    global("preloadWebPage", Bool(false)),
    global(
        "backgroundWebRendering",
        Choice("off", &["off", "current", "all"]),
    ),
    global(
        "maxPanes",
        Int(if MOBILE { 2 } else { 6 }, 1, if MOBILE { 2 } else { 6 }),
    ),
    global(
        "shortcutMode",
        Choice("standard", &["standard", "disabled"]),
    ),
    global("publicBudgetMiB", Int(1024, 0, 1024)),
    global("privateBudgetMiB", Int(500, 0, 500)),
    both("autoFollowActive", Bool(true)),
    both("autoFollowUnread", Bool(true)),
    both("background", Bool(false)),
    both("status", Bool(true)),
    both("messages", Bool(false)),
    both("chat", Bool(false)),
    both("git", Bool(false)),
    both("tasks", Bool(false)),
    both("review", Bool(false)),
    both("prefetch", Bool(false)),
    global("systemNotifications", Bool(false)),
    both("notifyServer", Bool(true)),
    both("notifyOutline", Bool(true)),
    both("notifyPlan", Bool(true)),
    // Consent is server-local and retired with its account, never inherited.
    both("quickOutline", Bool(false)),
    both("quickPlan", Bool(false)),
    both("notifyDone", Bool(true)),
    both("notifyWaiting", Bool(true)),
    both("notifyChat", Bool(true)),
    both("notifyReview", Bool(true)),
    both("sound", Bool(true)),
    both("allowApprove", Bool(false)),
    both("accelerate", Bool(true)),
    both("cacheMessages", Bool(true)),
    cap("messageBudgetMiB", Int(128, 0, 128)),
    cap("retentionDays", Int(30, 0, 30)),
    cap("offlineLeaseMinutes", Int(15, 0, 15)),
    both("hotLimit", Int(if MOBILE { 6 } else { 12 }, 1, 50)),
    both("activityLimit", Int(if MOBILE { 16 } else { 48 }, 0, 99)),
    both("gitLimit", Int(3, 0, 3)),
    both("gitIntervalSeconds", Int(300, 300, 86400)),
    both("taskIntervalSeconds", Int(600, 600, 86400)),
];
pub(crate) const DOMAINS: &[&str] = &[
    "status", "messages", "chat", "git", "tasks", "review", "prefetch",
];
pub(crate) fn quick_setting(k: &str) -> bool {
    matches!(k, "quickOutline" | "quickPlan")
}
fn def(k: &str) -> PResult<&'static Def> {
    DEFS.iter()
        .find(|d| d.key == k)
        .ok_or_else(|| bad("unknownSetting"))
}
// Presentation is independent of the stored preference, system permissions and
// current runtime eligibility. A missing adapter must not erase a saved override.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Host {
    Desktop,
    Android,
    Harmony,
}
const HOST: Host = if cfg!(target_os = "android") {
    Host::Android
} else if cfg!(target_env = "ohos") {
    Host::Harmony
} else {
    Host::Desktop
};

fn presentation(key: &str, host: Host) -> (&'static str, bool, bool) {
    let desktop = host == Host::Desktop;
    let android = host == Host::Android;
    let web = desktop || android;
    // Category, advanced, supported. Unknown keys are never silently enabled.
    match key {
        "theme" | "language" => ("appearance", false, true),
        "reduceMotion" => ("appearance", false, web),
        "restoreSelected" => ("network", false, true),
        "keepRunningOnClose" | "askOnClose" | "openMode" | "shortcutMode" => {
            ("workspace", false, desktop)
        }
        "keySave" | "keySearch" | "keyNextTab" | "keyPrevTab" | "keyCloseTab" | "keyDownloads" => {
            ("workspace", true, desktop)
        }
        "preloadWebPage" | "backgroundWebRendering" => ("workspace", false, web),
        "restoreLayout" => ("workspace", false, android),
        "maxPanes" => ("workspace", true, web),
        "autoFollowActive" | "autoFollowUnread" => ("sync", false, true),
        "background" | "status" | "messages" | "chat" | "review" => ("sync", false, web),
        "pauseAll" | "unmeteredOnly" | "hotLimit" | "activityLimit" => ("sync", true, true),
        "chargingOnly" | "respectPowerSaving" => ("sync", true, web),
        "systemNotifications"
        | "notifyServer"
        | "notifyOutline"
        | "notifyPlan"
        | "notifyWaiting"
        | "notifyChat"
        | "sound" => ("notifications", false, true),
        "notifyDone" | "allowApprove" | "quickOutline" | "quickPlan" => {
            ("notifications", false, web)
        }
        "soundMasterMuted" | "soundMasterVolume" => ("notifications", false, desktop),
        "soundVolumeDone"
        | "soundVolumeWaiting"
        | "soundVolumeChat"
        | "soundVolumeError"
        | "soundVolumeDownload"
        | "soundToneDone"
        | "soundToneWaiting"
        | "soundToneChat"
        | "soundToneError"
        | "soundToneDownload" => ("notifications", true, desktop),
        "cacheMessages" | "offlineLeaseMinutes" => ("storage", false, true),
        "privateBudgetMiB" | "messageBudgetMiB" | "retentionDays" => ("storage", true, true),
        "quietEnabled"
        | "quietStart"
        | "quietEnd"
        | "git"
        | "tasks"
        | "prefetch"
        | "gitLimit"
        | "gitIntervalSeconds"
        | "taskIntervalSeconds"
        | "accelerate"
        | "publicBudgetMiB"
        | "notifyReview"
        | "soundToneReview"
        | "soundVolumeReview" => ("legacy", false, false),
        _ => ("unknown", false, false),
    }
}

#[test]
fn every_policy_has_an_explicit_adapter_contract() {
    for def in DEFS {
        let (category, advanced, _) = presentation(def.key, HOST);
        assert_ne!(category, "unknown", "unclassified policy: {}", def.key);
        let mut any = false;
        for host in [Host::Desktop, Host::Android, Host::Harmony] {
            let (c, a, supported) = presentation(def.key, host);
            assert_eq!((c, a), (category, advanced));
            any |= supported;
        }
        assert_eq!(any, category != "legacy", "{}", def.key);
    }
}
impl Def {
    fn default_value(&self) -> Value {
        match self.typ {
            Bool(v) => json!(v),
            Int(v, ..) => json!(v),
            Choice(v, _) => json!(v),
            Shortcut(v) => json!(v),
        }
    }
    fn validate(&self, v: &Value) -> PResult<()> {
        let valid = match self.typ {
            Bool(_) => v.is_boolean(),
            Int(_, lo, hi) => v.as_u64().is_some_and(|n| (lo..=hi).contains(&n)),
            Choice(_, opts) => v.as_str().is_some_and(|s| opts.contains(&s)),
            Shortcut(_) => v
                .as_str()
                .is_some_and(|s| s.is_empty() || shortcut::valid(s)),
        };
        if valid {
            Ok(())
        } else {
            Err(bad("invalidSettingValue"))
        }
    }
}

#[derive(Default)]
pub(crate) struct Config {
    pub revision: u64,
    rows: BTreeMap<String, BTreeMap<String, Value>>,
}
impl Config {
    fn from_conn(db: &Connection) -> PResult<Self> {
        let revision = db
            .query_row(
                "SELECT revision FROM config_meta WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        let mut config = Self {
            revision,
            ..Self::default()
        };
        let mut q = db
            .prepare("SELECT scope,key,value FROM settings ORDER BY scope,key")
            .map_err(db_err)?;
        let mut rows = q.query([]).map_err(db_err)?;
        while let Some(row) = rows.next().map_err(db_err)? {
            let scope: String = row.get(0).map_err(db_err)?;
            let key: String = row.get(1).map_err(db_err)?;
            let raw: String = row.get(2).map_err(db_err)?;
            let value: Value =
                serde_json::from_str(&raw).map_err(|_| bad("invalidPolicyDatabase"))?;
            let d = def(&key)?;
            d.validate(&value)?;
            if scope.is_empty() && quick_setting(&key) {
                return Err(bad("invalidPolicyDatabase"));
            }
            if !scope.is_empty() && (id(&scope).is_err() || d.global_only) {
                return Err(bad("invalidPolicyDatabase"));
            }
            config.rows.entry(scope).or_default().insert(key, value);
        }
        Ok(config)
    }
    pub fn load(db: &Connection) -> PResult<Self> {
        let tx = db.unchecked_transaction().map_err(db_err)?;
        let result = Self::from_conn(&tx)?;
        tx.commit().map_err(db_err)?;
        Ok(result)
    }
    fn stored(&self, s: &str, k: &str) -> Option<&Value> {
        self.rows.get(s)?.get(k)
    }
    pub fn val(&self, s: &str, k: &str) -> Value {
        let Ok(d) = def(k) else { return Value::Null };
        let global = self
            .stored("", k)
            .cloned()
            .unwrap_or_else(|| d.default_value());
        // Until the category gets its own preference, respect a pre-upgrade waiting mute.
        if matches!(k, "notifyPlan" | "notifyOutline")
            && self.stored(s, k).is_none()
            && self.stored("", k).is_none()
        {
            return self.val(s, "notifyWaiting");
        }
        let mut value = if s.is_empty() || d.global_only {
            global.clone()
        } else {
            self.stored(s, k).cloned().unwrap_or_else(|| global.clone())
        };
        if d.local_ceiling {
            value = json!(value
                .as_u64()
                .unwrap_or(0)
                .min(global.as_u64().unwrap_or(0)));
        }
        if k == "messageBudgetMiB" {
            value = json!(value
                .as_u64()
                .unwrap_or(0)
                .min(self.n("", "privateBudgetMiB")));
        }
        value
    }
    pub fn b(&self, s: &str, k: &str) -> bool {
        self.val(s, k).as_bool().unwrap_or(false)
    }
    pub fn n(&self, s: &str, k: &str) -> u64 {
        self.val(s, k).as_u64().unwrap_or(0)
    }
    pub fn view(&self, s: &str, blocked: &[String]) -> Value {
        let mut entries = Map::new();
        for d in DEFS {
            let k = d.key;
            if s.is_empty() && quick_setting(k) {
                continue;
            }
            let local = self.stored(s, k);
            let parent = if s.is_empty() {
                d.default_value()
            } else {
                self.val("", k)
            };
            let source = if !s.is_empty() && local.is_some() {
                "server"
            } else if self.stored("", k).is_some() {
                "global"
            } else {
                "builtin"
            };
            let effective = self.val(s, k);
            let configured = local.unwrap_or(&parent);
            let mut reasons = Vec::new();
            if !s.is_empty() && (k == "background" || DOMAINS.contains(&k)) {
                reasons.extend_from_slice(blocked);
            }
            if d.local_ceiling && &effective != configured {
                reasons.push("globalCeiling".to_owned());
            }
            let active = if k == "background" || DOMAINS.contains(&k) {
                effective.as_bool() == Some(true)
                    && if s.is_empty() {
                        k == "background" || self.b("", "background")
                    } else {
                        blocked.is_empty()
                    }
            } else {
                effective.as_bool().unwrap_or(true)
            };
            let (category, advanced, supported) = presentation(k, HOST);
            let mut row = json!({
                "value":effective, "source":source, "override":local, "parentValue":parent,
                "scope":if d.global_only {"globalOnly"} else {"both"},
                "active":active, "blockedReasons":reasons,
                "category":category, "advanced":advanced, "supported":supported
            });
            match d.typ {
                Bool(_) => row["type"] = json!("boolean"),
                Shortcut(_) => row["type"] = json!("shortcut"),
                Int(_, min, max) => {
                    row["type"] = json!("integer");
                    row["min"] = json!(min);
                    row["max"] = json!(if !s.is_empty() && d.local_ceiling {
                        parent.as_u64().unwrap_or(max).min(max)
                    } else {
                        max
                    });
                }
                Choice(_, values) => {
                    row["type"] = json!("choice");
                    row["choices"] = json!(values);
                }
            }
            entries.insert(k.into(), row);
        }
        let reset_keys: Vec<_> = self
            .rows
            .get(s)
            .into_iter()
            .flat_map(|m| m.keys())
            .collect();
        json!({"scope":if s.is_empty(){"global"}else{"server"},"serverId":if s.is_empty(){None}else{Some(s)},"revision":self.revision,"settings":entries,"resetKeys":reset_keys,"blockedReasons":blocked})
    }
    pub fn scope(req: &Value) -> PResult<String> {
        match text(req, "scope")? {
            "global" if req.get("serverId").is_none() => Ok(String::new()),
            "server" => Ok(id(text(req, "serverId")?)?.into()),
            _ => Err(bad("invalidScope")),
        }
    }
    pub fn modify(db: &mut Connection, req: &Value, reset: bool) -> PResult<(String, Self)> {
        keys(
            req,
            if reset {
                &["op", "scope", "serverId", "expectedRevision"]
            } else {
                &["op", "scope", "serverId", "expectedRevision", "patch"]
            },
        )?;
        let scope = Self::scope(req)?;
        let expected = num(req, "expectedRevision")?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let current = Self::from_conn(&tx)?;
        if current.revision != expected {
            return Err(bad("revisionConflict"));
        }
        if reset {
            tx.execute("DELETE FROM settings WHERE scope=?", [&scope])
                .map_err(db_err)?;
        } else {
            let patch = req
                .get("patch")
                .and_then(Value::as_object)
                .filter(|p| !p.is_empty() && p.len() <= DEFS.len())
                .ok_or_else(|| bad("invalidPatch"))?;
            if !scope.is_empty() && !current.rows.contains_key(&scope) && current.rows.len() >= 257
            {
                return Err(bad("scopeLimit"));
            }
            for (key, value) in patch {
                let d = def(key)?;
                if scope.is_empty() && quick_setting(key) {
                    return Err(bad("serverOnly"));
                }
                if d.global_only && !scope.is_empty() {
                    return Err(bad("globalOnly"));
                }
                if value.is_null() {
                    tx.execute(
                        "DELETE FROM settings WHERE scope=?1 AND key=?2",
                        params![scope, key],
                    )
                    .map_err(db_err)?;
                    continue;
                }
                d.validate(value)?;
                if !scope.is_empty()
                    && d.local_ceiling
                    && value.as_u64() > current.val("", key).as_u64()
                {
                    return Err(bad("globalCeiling"));
                }
                tx.execute("INSERT INTO settings(scope,key,value) VALUES(?1,?2,?3) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value",params![scope,key,value.to_string()]).map_err(db_err)?;
            }
        }
        if expected >= 9_007_199_254_740_991 {
            return Err(bad("revisionExhausted"));
        }
        tx.execute(
            "UPDATE config_meta SET revision=revision+1 WHERE singleton=1",
            [],
        )
        .map_err(db_err)?;
        let updated = Self::from_conn(&tx)?;
        // A device edit may collide with a binding pinned by another server. Check
        // effective combinations before committing so a rejected edit changes nothing.
        if reset
            || req["patch"]
                .as_object()
                .is_some_and(|p| KEY_BINDINGS.iter().any(|k| p.contains_key(*k)))
        {
            let valid = |scope: &str| {
                let mut seen = std::collections::BTreeSet::new();
                KEY_BINDINGS.iter().all(|k| {
                    let binding = updated.val(scope, k);
                    binding
                        .as_str()
                        .is_some_and(|s| s.is_empty() || seen.insert(s.to_owned()))
                })
            };
            if !valid(&scope) || (scope.is_empty() && !updated.rows.keys().all(|s| valid(s))) {
                return Err(bad("shortcutConflict"));
            }
        }
        tx.commit().map_err(db_err)?;
        Ok((scope, updated))
    }
}

impl Config {
    /// Single-service hosts reuse the normal resolver, then collapse its one exception scope.
    pub(crate) fn collapse_single(db: &mut Connection, server: Option<&str>) -> PResult<Self> {
        if let Some(server) = server {
            id(server)?;
        }
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let current = Self::from_conn(&tx)?;
        if current
            .rows
            .keys()
            .any(|scope| !scope.is_empty() && Some(scope.as_str()) != server)
        {
            return Err(bad("managedPolicyConflict"));
        }
        if let Some(local) = server.and_then(|s| current.rows.get(s)) {
            // Account-bound approval consent must never become a device-wide default.
            let keys: Vec<_> = local.keys().filter(|key| !quick_setting(key)).collect();
            if !keys.is_empty() {
                for key in keys {
                    let value = current.val(server.unwrap_or_default(), key);
                    tx.execute("INSERT INTO settings(scope,key,value) VALUES('',?1,?2) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value",params![key,value.to_string()]).map_err(db_err)?;
                }
                tx.execute("DELETE FROM settings WHERE scope=? AND key NOT IN ('quickOutline','quickPlan')",[server.unwrap_or_default()]).map_err(db_err)?;
                if current.revision >= 9_007_199_254_740_991 {
                    return Err(bad("revisionExhausted"));
                }
                tx.execute(
                    "UPDATE config_meta SET revision=revision+1 WHERE singleton=1",
                    [],
                )
                .map_err(db_err)?;
            }
        }
        let updated = Self::from_conn(&tx)?;
        let mut bindings = std::collections::BTreeSet::new();
        if !KEY_BINDINGS.iter().all(|key| {
            updated
                .val("", key)
                .as_str()
                .is_some_and(|s| s.is_empty() || bindings.insert(s.to_owned()))
        }) {
            return Err(bad("shortcutConflict"));
        }
        tx.commit().map_err(db_err)?;
        Ok(updated)
    }
}
