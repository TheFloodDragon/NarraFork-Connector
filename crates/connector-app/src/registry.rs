//! A server's site partition is durable; selecting it and verifying a session are not.
use crate::proxy_settings::ProxySetting;
use connector_profile_scope::Endpoint;
use connector_service::ProxyConfig;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::Serialize;
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// Schema migration and the following journal-mode transition form one initialization unit.
// Serialize local opens so one caller cannot change journal mode under another's migration.
// Ordinary operations retain their own connections and SQLite transactions.
static INITIALIZING: Mutex<()> = Mutex::new(());

pub type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub id: String,
    pub name: String,
    pub url: String,
    pub warn_http: bool,
    pub profile: String,
    pub selected: bool,
    pub auth_epoch: u64,
    pub user_id: Option<String>,
    pub cleanup: Option<String>,
    pub login_mode: Option<String>,
    /// Historical same-mount /me success, never an access grant.
    pub verified_at: Option<u64>,
}

pub(crate) fn valid_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn label(input: &str) -> Result<&str> {
    let name = input.trim();
    if name.is_empty()
        || name.chars().count() > 96
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        Err("invalidName".into())
    } else {
        Ok(name)
    }
}

fn db(_: rusqlite::Error) -> String {
    "registryUnavailable".into()
}

const FIELDS: &str = "SELECT id,name,url,profile,auth_epoch,user_id,cleanup,EXISTS(SELECT 1 FROM selected s WHERE s.server_id=servers.id),login_mode,verified_at FROM servers";

fn record(row: &Row<'_>) -> rusqlite::Result<Server> {
    let url: String = row.get(2)?;
    let endpoint = Endpoint::parse(&url).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let item = Server {
        id: row.get(0)?,
        name: row.get(1)?,
        url,
        warn_http: endpoint.warn_http(),
        profile: row.get(3)?,
        auth_epoch: row
            .get::<_, i64>(4)?
            .try_into()
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        user_id: row.get(5)?,
        cleanup: row.get(6)?,
        selected: row.get(7)?,
        login_mode: row.get(8)?,
        verified_at: row.get(9)?,
    };
    // The profile is used by OS hosts as a path component. Check even disk reads.
    if !valid_id(&item.id)
        || !valid_id(&item.profile)
        || item.auth_epoch == 0
        || item
            .login_mode
            .as_deref()
            .is_some_and(|v| !matches!(v, "web" | "native"))
        || item
            .verified_at
            .is_some_and(|v| v == 0 || v > 9_007_199_254_740_991)
        || item
            .cleanup
            .as_deref()
            .is_some_and(|v| !matches!(v, "logout" | "remove"))
        || endpoint.canonical() != item.url
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(item)
}

fn get(conn: &Connection, id: &str) -> Result<Server> {
    if !valid_id(id) {
        return Err("invalidServerId".into());
    }
    conn.query_row(&format!("{FIELDS} WHERE id=?1"), [id], record)
        .optional()
        .map_err(db)?
        .ok_or_else(|| "unknownServer".into())
}

fn check_open_binding(s: &Server, epoch: u64) -> Result<()> {
    if s.cleanup.is_some() {
        Err("cleanupPending".into())
    } else if !s.selected {
        Err("notSelected".into())
    } else if s.auth_epoch != epoch {
        Err("staleIdentity".into())
    } else {
        Ok(())
    }
}

fn read_proxy(conn: &Connection) -> Result<ProxySetting> {
    let (raw, sealed): (String, Option<Vec<u8>>) = conn
        .query_row(
            "SELECT proxy,proxy_secret FROM network_settings WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| "networkSettingsUnavailable".to_owned())?;
    if raw.len() > 1024 {
        return Err("invalidProxy".into());
    }
    let route: ProxyConfig = serde_json::from_str(&raw).map_err(|_| "invalidProxy".to_owned())?;
    let route = route
        .canonicalized()
        .map_err(|_| "invalidProxy".to_owned())?;
    if matches!(route, ProxyConfig::Direct {}) && sealed.is_some() {
        return Err("invalidProxy".into());
    }
    Ok(ProxySetting { route, sealed })
}

pub(crate) struct Registry {
    conn: Connection,
}

impl Registry {
    pub fn open(dir: &Path) -> Result<Self> {
        let _initialization = INITIALIZING
            .lock()
            .map_err(|_| "registryUnavailable".to_owned())?;
        let mut conn = Connection::open(dir.join("servers.sqlite3")).map_err(db)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(db)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let version: u32 = tx
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(db)?;
        match version {
            0 => {
                let count: i64 = tx
                    .query_row(
                        "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(db)?;
                if count != 0 {
                    return Err("unsupportedRegistry".into());
                }
                tx.execute_batch("CREATE TABLE servers (
                    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
                    url TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
                    profile TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
                    auth_epoch INTEGER NOT NULL DEFAULT 1 CHECK(auth_epoch BETWEEN 1 AND 9007199254740991),
                    user_id TEXT, cleanup TEXT CHECK(cleanup IN ('logout','remove')),
                    wanted INTEGER NOT NULL DEFAULT 0 CHECK(wanted IN (0,1))
                ) STRICT; PRAGMA user_version=1;").map_err(db)?;
            }
            1..=5 => (),
            _ => return Err("unsupportedRegistry".into()),
        }
        if version < 2 {
            tx.execute_batch("ALTER TABLE servers ADD COLUMN login_mode TEXT CHECK(login_mode IN ('web','native'));
                PRAGMA user_version=2;").map_err(db)?;
            if version == 1 {
                // Previously opened partitions may already contain a web login.
                tx.execute("UPDATE servers SET login_mode='web'", [])
                    .map_err(db)?;
            }
        }
        if version < 3 {
            tx.execute_batch(
                "CREATE TABLE network_settings (
                id INTEGER PRIMARY KEY CHECK(id=1),
                proxy TEXT NOT NULL CHECK(length(proxy) <= 1024)
            ) STRICT;
            INSERT INTO network_settings(id,proxy) VALUES(1,'{\"mode\":\"direct\"}');
            PRAGMA user_version=3;",
            )
            .map_err(db)?;
        }
        if version < 4 {
            tx.execute_batch(
                "ALTER TABLE network_settings ADD COLUMN proxy_secret BLOB
                 CHECK(proxy_secret IS NULL OR length(proxy_secret) BETWEEN 43 AND 551);
                 PRAGMA user_version=4;",
            )
            .map_err(db)?;
        }
        if version < 5 {
            tx.execute_batch(
                "ALTER TABLE servers ADD COLUMN verified_at INTEGER
                CHECK(verified_at IS NULL OR verified_at BETWEEN 1 AND 9007199254740991);
                PRAGMA user_version=5;",
            )
            .map_err(db)?;
        }
        tx.commit().map_err(db)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF; CREATE TEMP TABLE selected(server_id TEXT PRIMARY KEY NOT NULL);").map_err(db)?;
        Ok(Self { conn })
    }

    pub fn proxy(&self) -> Result<ProxySetting> {
        read_proxy(&self.conn)
    }

    pub fn update_proxy(
        &mut self,
        update: impl FnOnce(&ProxySetting) -> Result<ProxySetting>,
    ) -> Result<ProxySetting> {
        let unavailable = |_| "networkSettingsUnavailable".to_owned();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let old = read_proxy(&tx)?;
        let new = update(&old)?;
        if new != old {
            let raw = serde_json::to_string(&new.route).map_err(|_| "invalidProxy".to_owned())?;
            if tx
                .execute(
                    "UPDATE network_settings SET proxy=?1,proxy_secret=?2 WHERE id=1",
                    params![raw, new.sealed],
                )
                .map_err(unavailable)?
                != 1
            {
                return Err("networkSettingsUnavailable".into());
            }
        }
        tx.commit().map_err(unavailable)?;
        Ok(new)
    }
    pub fn list(&self) -> Result<Vec<Server>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{FIELDS} ORDER BY name COLLATE NOCASE,id"))
            .map_err(db)?;
        let rows = stmt.query_map([], record).map_err(db)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)
    }
    pub fn get(&self, id: &str) -> Result<Server> {
        get(&self.conn, id)
    }

    /// Automatic preloading must never select a login mode. Read the binding and mode
    /// from the same SQLite snapshot, even if another connection is clearing this server.
    pub fn existing_web(&mut self, id: &str, epoch: u64) -> Result<Server> {
        let tx = self.conn.transaction().map_err(db)?;
        let s = get(&tx, id)?;
        check_open_binding(&s, epoch)?;
        if s.login_mode.as_deref() != Some("web") {
            return Err("webModeNotSelected".into());
        }
        tx.commit().map_err(db)?;
        Ok(s)
    }

    pub fn reserve(&mut self, id: &str, epoch: u64, mode: &str) -> Result<Server> {
        if !matches!(mode, "web" | "native") {
            return Err("invalidLoginMode".into());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let s = get(&tx, id)?;
        check_open_binding(&s, epoch)?;
        let changed=tx.execute("UPDATE servers SET login_mode=?2 WHERE id=?1 AND (login_mode IS NULL OR login_mode=?2)",params![id,mode]).map_err(db)?;
        if changed != 1 {
            return Err("identityModeConflict".into());
        }
        let result = get(&tx, id)?;
        tx.commit().map_err(db)?;
        Ok(result)
    }

    pub fn add(&mut self, url: &str, name: Option<&str>) -> Result<Server> {
        let endpoint = Endpoint::parse(url.trim()).map_err(|_| "invalidEndpoint".to_owned())?;
        let url = endpoint.canonical();
        let host = url
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(url)
            .split('/')
            .next()
            .unwrap_or(url);
        let name = label(name.filter(|s| !s.trim().is_empty()).unwrap_or(host))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let existing: Option<String> = tx
            .query_row("SELECT id FROM servers WHERE url=?", [url], |r| r.get(0))
            .optional()
            .map_err(db)?;
        let id = match existing {
            Some(id) => id,
            None => {
                let n: u32 = tx
                    .query_row("SELECT count(*) FROM servers", [], |r| r.get(0))
                    .map_err(db)?;
                if n >= 256 {
                    return Err("serverLimit".into());
                }
                tx.query_row(
                    "INSERT INTO servers(url,name) VALUES(?,?) RETURNING id",
                    params![url, name],
                    |r| r.get(0),
                )
                .map_err(db)?
            }
        };
        let result = get(&tx, &id)?;
        tx.commit().map_err(db)?;
        Ok(result)
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<Server> {
        let name = label(name)?;
        self.get(id)?;
        self.conn
            .execute("UPDATE servers SET name=?2 WHERE id=?1", params![id, name])
            .map_err(db)?;
        self.get(id)
    }

    pub fn select(&mut self, id: &str, selected: bool) -> Result<Server> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let entry = get(&tx, id)?;
        if selected && entry.cleanup.is_some() {
            return Err("cleanupPending".into());
        }
        tx.execute(
            "UPDATE servers SET wanted=? WHERE id=?",
            params![selected, id],
        )
        .map_err(db)?;
        if selected {
            tx.execute("INSERT OR IGNORE INTO selected VALUES(?)", [id])
                .map_err(db)?;
        } else {
            tx.execute("DELETE FROM selected WHERE server_id=?", [id])
                .map_err(db)?;
        }
        let result = get(&tx, id)?;
        tx.commit().map_err(db)?;
        Ok(result)
    }

    pub fn restore_candidates(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM servers WHERE wanted=1 AND cleanup IS NULL ORDER BY id")
            .map_err(db)?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(db)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)
    }

    pub fn bind(&mut self, id: &str, epoch: u64, subject: &str) -> Result<Server> {
        if subject.trim().is_empty() || subject.len() > 256 || subject.chars().any(char::is_control)
        {
            return Err("invalidIdentity".into());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let entry = get(&tx, id)?;
        if !entry.selected || entry.cleanup.is_some() || entry.auth_epoch != epoch {
            return Err("staleIdentity".into());
        }
        if entry.user_id.as_deref().is_some_and(|old| old != subject) {
            return Err("identityChanged".into());
        }
        let verified_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|t| u64::try_from(t.as_millis()).ok())
            .filter(|t| *t > 0 && *t <= 9_007_199_254_740_991);
        tx.execute(
            "UPDATE servers SET user_id=?1,verified_at=?2 WHERE id=?3",
            params![subject, verified_at, id],
        )
        .map_err(db)?;
        let result = get(&tx, id)?;
        tx.commit().map_err(db)?;
        Ok(result)
    }

    pub fn begin_cleanup(&mut self, id: &str, remove: bool) -> Result<Server> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let entry = get(&tx, id)?;
        match entry.cleanup.as_deref() {
            None => {
                tx.execute("UPDATE servers SET auth_epoch=auth_epoch+1,cleanup=?,wanted=0,user_id=NULL,verified_at=NULL WHERE id=?", params![if remove {"remove"} else {"logout"},id]).map_err(db)?;
            }
            Some("logout") if remove => {
                tx.execute("UPDATE servers SET cleanup='remove' WHERE id=?", [id])
                    .map_err(db)?;
            }
            _ => (),
        }
        tx.execute("DELETE FROM selected WHERE server_id=?", [id])
            .map_err(db)?;
        let result = get(&tx, id)?;
        tx.commit().map_err(db)?;
        Ok(result)
    }

    pub fn finish_cleanup(
        &mut self,
        id: &str,
        epoch: u64,
        profile: &str,
    ) -> Result<Option<Server>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let entry = get(&tx, id)?;
        if entry.auth_epoch != epoch || entry.profile != profile || entry.cleanup.is_none() {
            return Err("staleCleanup".into());
        }
        let result = if entry.cleanup.as_deref() == Some("remove") {
            tx.execute("DELETE FROM servers WHERE id=?", [id])
                .map_err(db)?;
            None
        } else {
            tx.execute(
                "UPDATE servers SET cleanup=NULL,login_mode=NULL,verified_at=NULL,profile=lower(hex(randomblob(16))) WHERE id=?",
                [id],
            )
            .map_err(db)?;
            Some(get(&tx, id)?)
        };
        tx.commit().map_err(db)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_verification_is_historical_and_only_current_binding_can_update_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = Registry::open(dir.path()).unwrap();
        let s = registry
            .add("https://fixture.invalid/mount/", None)
            .unwrap();
        registry.select(&s.id, true).unwrap();
        registry.reserve(&s.id, s.auth_epoch, "native").unwrap();
        let bound = registry
            .bind(&s.id, s.auth_epoch, "fixture-subject")
            .unwrap();
        assert_eq!(bound.login_mode.as_deref(), Some("native"));
        assert!(bound.verified_at.is_some_and(|t| t > 0));
        assert_eq!(
            registry
                .bind(&s.id, s.auth_epoch, "different-subject")
                .unwrap_err(),
            "identityChanged"
        );
        assert_eq!(registry.get(&s.id).unwrap().verified_at, bound.verified_at);
        registry.select(&s.id, false).unwrap();
        assert_eq!(registry.get(&s.id).unwrap().verified_at, bound.verified_at);
        assert_eq!(
            registry
                .bind(&s.id, s.auth_epoch, "fixture-subject")
                .unwrap_err(),
            "staleIdentity"
        );
        let pending = registry.begin_cleanup(&s.id, false).unwrap();
        assert_eq!(pending.user_id, None);
        assert_eq!(pending.verified_at, None);
        assert_eq!(
            registry
                .bind(&s.id, s.auth_epoch, "fixture-subject")
                .unwrap_err(),
            "staleIdentity"
        );
        let clean = registry
            .finish_cleanup(&s.id, pending.auth_epoch, &pending.profile)
            .unwrap()
            .unwrap();
        assert_eq!(clean.login_mode, None);
        assert_eq!(clean.verified_at, None);
        assert_ne!(clean.profile, s.profile);
    }
}
#[test]
fn http_inspection_is_read_only_and_matches_server_records() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::Engine::open(dir.path()).unwrap();
    let call = |q: Value| serde_json::from_str::<Value>(&engine.call(&q.to_string())).unwrap();
    for (url, warn) in [
        ("HTTP://LOCALHOST:8080/nf", false),
        ("http://[fd00::1]/", false),
        ("http://localhost.example/", true),
        ("https://example.org/", false),
    ] {
        let before = call(json!({"op":"list"}));
        let inspection = call(json!({"op":"network.inspect","url":url}));
        assert_eq!(inspection, json!({"ok":true,"data":{"warnHttp":warn}}));
        assert_eq!(call(json!({"op":"list"})), before);
        let saved = call(json!({"op":"add","url":url}));
        assert_eq!(saved["data"]["warnHttp"], warn);
        assert_eq!(saved["data"]["selected"], false);
    }
    for request in [
        json!({"op":"network.inspect"}),
        json!({"op":"network.inspect","url":false}),
        json!({"op":"network.inspect","url":"a".repeat(2049)}),
        json!({"op":"network.inspect","url":"http://example.org","warnHttp":false}),
    ] {
        assert_eq!(call(request)["error"], "invalidRequest");
    }
}

/// Only a native managed host may change a loopback endpoint while preserving its site identity.
pub(crate) fn managed_endpoint(raw: &str) -> Result<String> {
    let endpoint = Endpoint::parse(raw).map_err(|_| "invalidEndpoint".to_owned())?;
    let canonical = endpoint.canonical();
    let port = canonical
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| canonical.strip_prefix("http://[::1]:"))
        .and_then(|tail| tail.strip_suffix('/'))
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port >= 1024);
    if port.is_none() {
        return Err("invalidEndpoint".into());
    }
    Ok(canonical.to_owned())
}
impl Registry {
    pub(crate) fn managed_at(&mut self, url: &str) -> Result<Server> {
        let url = managed_endpoint(url)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let count: u32 = tx
            .query_row("SELECT count(*) FROM servers", [], |r| r.get(0))
            .map_err(db)?;
        if count > 1 {
            return Err("managedServerConflict".into());
        }
        let existing = tx
            .query_row(&format!("{FIELDS} LIMIT 1"), [], record)
            .optional()
            .map_err(db)?;
        let id = if let Some(existing) = existing {
            if existing.cleanup.is_some() {
                return Err("cleanupPending".into());
            }
            if existing.url != url {
                if existing.auth_epoch >= 9_007_199_254_740_991 {
                    return Err("revisionExhausted".into());
                }
                tx.execute("DELETE FROM selected WHERE server_id=?", [&existing.id])
                    .map_err(db)?;
                tx.execute(
                    "UPDATE servers SET url=?2,auth_epoch=auth_epoch+1,wanted=0 WHERE id=?1",
                    params![existing.id, url],
                )
                .map_err(db)?;
            }
            existing.id
        } else {
            tx.query_row(
                "INSERT INTO servers(url,name) VALUES(?1,'NarraFork') RETURNING id",
                [&url],
                |r| r.get::<_, String>(0),
            )
            .map_err(db)?
        };
        let result = get(&tx, &id)?;
        tx.commit().map_err(db)?;
        Ok(result)
    }
}
