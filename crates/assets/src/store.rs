use crate::{invalid, policy, prefetch::Prefetch, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

const MIB: u64 = 1024 * 1024;
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub global_bytes: u64,
    pub generation_bytes: u64,
    pub item_bytes: u64,
    pub generation_items: u32,
    pub gc_steps: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            global_bytes: 1024 * MIB,
            generation_bytes: 400 * MIB,
            item_bytes: 16 * MIB,
            generation_items: 3000,
            gc_steps: 64,
        }
    }
}
impl Limits {
    fn validate(self) -> Result<Self> {
        let cap = Self::default();
        if self.global_bytes == 0
            || self.global_bytes > cap.global_bytes
            || self.generation_bytes == 0
            || self.generation_bytes > cap.generation_bytes
            || self.item_bytes == 0
            || self.item_bytes > cap.item_bytes
            || self.generation_items == 0
            || self.generation_items > cap.generation_items
            || self.gc_steps == 0
            || self.gc_steps > 1024
        {
            return Err(invalid("invalid or increased resource budgets"));
        }
        Ok(self)
    }
}
#[derive(Clone, Debug)]
pub struct Build {
    pub(crate) server: String,
    pub(crate) version: i64,
    pub(crate) mount: Url,
    pub(crate) encoding: String,
    pub(crate) nonce: String,
}
impl Build {
    pub fn entry_url(&self) -> &str {
        self.mount.as_str()
    }
    pub fn server_id(&self) -> &str {
        &self.server
    }
}
#[derive(Clone, Debug)]
pub struct Lease {
    pub(crate) server: String,
    pub(crate) pane: String,
    pub(crate) version: i64,
    pub(crate) token: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Published {
    pub fingerprint: String,
    pub items: u32,
    pub bytes: u64,
}
#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub deleted_entries: u32,
    pub deleted_blobs: u32,
    pub reclaimed_bytes: u64,
    pub more: bool,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Validation {
    Get,
    Conditional { header: &'static str, value: String },
    VerifiedImmutable,
}
#[derive(Debug)]
pub struct VerifiedAsset {
    pub mime: String,
    pub digest: String,
    pub bytes: Vec<u8>,
}
/// One native owner per asset directory. The OS closes the advisory lock even
/// on abrupt process death; a second live owner cannot discard active staging.
pub struct AssetStore {
    pub(crate) db: Connection,
    pub(crate) limits: Limits,
    pub(crate) root: PathBuf,
    pub(crate) scheduler: Prefetch,
    _owner: File,
}
const SCHEMA: &str = include_str!("schema.sql");
impl AssetStore {
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_with_limits(root, Limits::default())
    }
    pub fn open_with_limits(root: &Path, limits: Limits) -> Result<Self> {
        let limits = limits.validate()?;
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        let guard_path = root.join("asset-owner.lock");
        let db_path = root.join("public-assets.sqlite3");
        for path in [&guard_path, &db_path] {
            if fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_file()) {
                return Err(invalid("unexpected link or non-file in asset store"));
            }
        }
        let owner = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(guard_path)?;
        owner
            .try_lock()
            .map_err(|_| invalid("asset directory already open or cannot be locked"))?;
        let mut db = Connection::open(db_path)?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL; PRAGMA temp_store=MEMORY; PRAGMA auto_vacuum=INCREMENTAL;")?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if !(0..=2).contains(&version) {
            return Err(invalid("unsupported public asset schema"));
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if version == 0 {
            tx.execute_batch(SCHEMA)?;
        }
        if version < 2 {
            tx.execute_batch(include_str!("gc.sql"))?;
        }
        // Bound the on-disk index and BLOB container in addition to payload quotas.
        let page_size: u32 = tx.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        tx.pragma_update(
            None,
            "max_page_count",
            (1024 * MIB / u64::from(page_size)) as u32,
        )?;
        tx.execute("UPDATE versions SET state=2 WHERE state=0", [])?;
        tx.commit()?;
        let mut s = Self {
            db,
            limits,
            root,
            scheduler: Prefetch::default(),
            _owner: owner,
        };
        s.gc()?;
        Ok(s)
    }
    pub fn scheduler(&self) -> Prefetch {
        self.scheduler.clone()
    }
    /// The mount comes from the native instance registry, not the page. Refuse
    /// remapping an existing server identity; delete and register a fresh ID.
    pub fn begin(&mut self, server: &str, mount: &str, accept_encoding: &str) -> Result<Build> {
        policy::id(server)?;
        let mount = policy::mount(mount)?;
        let encoding = policy::encoding(accept_encoding)?;
        let tx = immediate(&mut self.db)?;
        tx.execute("INSERT INTO servers(id,mount) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET mount=excluded.mount WHERE servers.mount='' AND servers.enabled",params![server,mount.as_str()])?;
        let (configured, enabled): (String, bool) = tx.query_row(
            "SELECT mount,enabled FROM servers WHERE id=?",
            [server],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if configured != mount.as_str() || !enabled {
            return Err(invalid("mount mismatch or resource indexing disabled"));
        }
        tx.execute(
            "UPDATE versions SET state=2 WHERE server=? AND state=0",
            [server],
        )?;
        tx.execute(
            "INSERT INTO versions(server,encoding,nonce) VALUES(?1,?2,lower(hex(randomblob(16))))",
            params![server, encoding],
        )?;
        let version = tx.last_insert_rowid();
        let nonce = tx.query_row("SELECT nonce FROM versions WHERE id=?", [version], |r| {
            r.get(0)
        })?;
        tx.commit()?;
        let b = Build {
            server: server.to_owned(),
            version,
            mount,
            encoding,
            nonce,
        };
        self.scheduler.register(&b);
        Ok(b)
    }
    pub fn abort(&mut self, b: &Build) -> Result<()> {
        self.db.execute(
            "UPDATE versions SET state=2 WHERE id=?1 AND server=?2 AND nonce=?3 AND state=0",
            params![b.version, b.server, b.nonce],
        )?;
        self.scheduler.retire(b);
        Ok(())
    }
    pub fn pin(&mut self, server: &str, pane: &str) -> Result<Lease> {
        policy::id(server)?;
        policy::id(pane)?;
        let tx = immediate(&mut self.db)?;
        let version: i64 = tx
            .query_row(
                "SELECT current FROM servers WHERE id=? AND enabled AND current IS NOT NULL",
                [server],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Missing)?;
        tx.execute("INSERT INTO pins(server,pane,version,token) VALUES(?1,?2,?3,lower(hex(randomblob(16)))) ON CONFLICT(server,pane) DO UPDATE SET version=excluded.version,token=excluded.token",params![server,pane,version])?;
        let lease = lease(&tx, server, pane)?;
        tx.commit()?;
        Ok(lease)
    }
    pub fn restore_pin(&self, server: &str, pane: &str) -> Result<Lease> {
        policy::id(server)?;
        policy::id(pane)?;
        lease(&self.db, server, pane)
    }
    /// A stale close callback must not release a replacement pane's lease.
    pub fn release(&mut self, pin: &Lease) -> Result<bool> {
        Ok(self.db.execute(
            "DELETE FROM pins WHERE server=?1 AND pane=?2 AND version=?3 AND token=?4",
            params![pin.server, pin.pane, pin.version, pin.token],
        )? == 1)
    }
    pub fn set_enabled(&mut self, server: &str, enabled: bool) -> Result<()> {
        policy::id(server)?;
        let tx = immediate(&mut self.db)?;
        tx.execute("INSERT INTO servers(id,mount,enabled) VALUES(?1,'',?2) ON CONFLICT(id) DO UPDATE SET enabled=excluded.enabled",params![server,enabled])?;
        if !enabled {
            tx.execute(
                "UPDATE versions SET state=2 WHERE server=? AND state=0",
                [server],
            )?;
        }
        tx.commit()?;
        if !enabled {
            self.scheduler.disconnect(server);
        }
        Ok(())
    }
    /// Force revalidation/GETs without discarding the last complete generation.
    pub fn request_rebuild(&mut self, server: &str) -> Result<()> {
        policy::id(server)?;
        let tx = immediate(&mut self.db)?;
        if tx.execute("INSERT INTO servers(id,mount,rebuild) VALUES(?1,'',1) ON CONFLICT(id) DO UPDATE SET rebuild=1 WHERE servers.enabled",[server])?==0{return Err(Error::Missing);}
        tx.execute(
            "UPDATE versions SET state=2 WHERE server=? AND state=0",
            [server],
        )?;
        tx.commit()?;
        self.scheduler.disconnect(server);
        Ok(())
    }
    pub fn clear(&mut self, server: &str) -> Result<()> {
        policy::id(server)?;
        let tx = immediate(&mut self.db)?;
        tx.execute(
            "UPDATE servers SET current=NULL,rebuild=0 WHERE id=?",
            [server],
        )?;
        tx.execute(
            "UPDATE versions SET state=2 WHERE server=? AND state=0",
            [server],
        )?;
        tx.commit()?;
        self.scheduler.disconnect(server);
        self.gc()?;
        Ok(())
    }
    /// Instance removal (all panes must already be closed). Unlike `clear`,
    /// discard all its durable pane leases and permit a fresh mount registration.
    pub fn forget_server(&mut self, server: &str) -> Result<()> {
        policy::id(server)?;
        let tx = immediate(&mut self.db)?;
        tx.execute("DELETE FROM pins WHERE server=?", [server])?;
        tx.execute("UPDATE servers SET current=NULL WHERE id=?", [server])?;
        tx.execute(
            "DELETE FROM entries WHERE version IN (SELECT id FROM versions WHERE server=?)",
            [server],
        )?;
        tx.execute("DELETE FROM versions WHERE server=?", [server])?;
        tx.execute("DELETE FROM servers WHERE id=?", [server])?;
        tx.commit()?;
        self.scheduler.disconnect(server);
        self.gc()?;
        Ok(())
    }
    pub fn usage(&self, server: &str) -> Result<Value> {
        policy::id(server)?;
        let (enabled,rebuild,current,fp)=self.db.query_row("SELECT s.enabled,s.rebuild,s.current,v.fingerprint FROM servers s LEFT JOIN versions v ON v.id=s.current WHERE s.id=?",[server],|r|Ok((r.get::<_,bool>(0)?,r.get::<_,bool>(1)?,r.get::<_,Option<i64>>(2)?,r.get::<_,Option<String>>(3)?))).optional()?.unwrap_or((true,false,None,None));
        let (items, bytes): (i64, i64) = self.db.query_row(
            "SELECT count(*),coalesce(sum(size),0) FROM entries WHERE version=?",
            [current],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let pins: i64 =
            self.db
                .query_row("SELECT count(*) FROM pins WHERE server=?", [server], |r| {
                    r.get(0)
                })?;
        let owned:i64=self.db.query_row("SELECT coalesce(sum(size),0) FROM blobs WHERE id IN (SELECT e.blob FROM entries e JOIN versions v ON v.id=e.version WHERE v.server=?1 AND (v.state=0 OR v.id=(SELECT current FROM servers WHERE id=?1) OR EXISTS(SELECT 1 FROM pins p WHERE p.version=v.id)))",[server],|r|r.get(0))?;
        let (global_blobs, global_bytes): (i64, i64) = self.db.query_row(
            "SELECT count(*),coalesce(sum(size),0) FROM blobs",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(
            json!({"serverId":server,"enabled":enabled,"rebuildPending":rebuild,"current":fp,"items":items,"bytes":bytes,"referencedBytes":owned,"pins":pins,"globalBlobBytes":global_bytes,"globalBlobs":global_blobs,"databaseBytes":fs::metadata(self.root.join("public-assets.sqlite3"))?.len(),"nativeReplacement":false,"coverage":if current.is_some(){"first-screen"}else{"none"},"allRoutesCovered":false}),
        )
    }
    pub fn command(&mut self, server_id: &str, op: &str) -> std::result::Result<Value, String> {
        let mut run = || -> Result<Value> {
            policy::id(server_id)?;
            match op {
                "usage" => self.usage(server_id),
                "clear" => {
                    self.clear(server_id)?;
                    self.usage(server_id)
                }
                "gc" => Ok(serde_json::to_value(self.gc()?)?),
                "disable" | "enable" => {
                    self.set_enabled(server_id, op == "enable")?;
                    self.usage(server_id)
                }
                "rebuild" => {
                    self.request_rebuild(server_id)?;
                    self.usage(server_id)
                }
                _ => Err(invalid("unknown asset command")),
            }
        };
        (run)().map_err(|e| e.to_string())
    }
}
fn lease(db: &Connection, server: &str, pane: &str) -> Result<Lease> {
    db.query_row(
        "SELECT version,token FROM pins WHERE server=?1 AND pane=?2",
        params![server, pane],
        |r| {
            Ok(Lease {
                server: server.to_owned(),
                pane: pane.to_owned(),
                version: r.get(0)?,
                token: r.get(1)?,
            })
        },
    )
    .optional()?
    .ok_or(Error::Missing)
}
pub(crate) fn immediate(db: &mut Connection) -> Result<Transaction<'_>> {
    Ok(db.transaction_with_behavior(TransactionBehavior::Immediate)?)
}
pub(crate) fn active(db: &Connection, b: &Build) -> Result<()> {
    let valid:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM versions v JOIN servers s ON s.id=v.server WHERE v.id=?1 AND s.enabled AND s.id=?2 AND v.nonce=?3 AND v.state=0 AND s.mount=?4 AND v.encoding=?5)",params![b.version,b.server,b.nonce,b.mount.as_str(),b.encoding],|r|r.get(0))?;
    if valid {
        Ok(())
    } else {
        Err(Error::Missing)
    }
}
