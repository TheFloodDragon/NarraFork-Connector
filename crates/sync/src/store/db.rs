use std::{path::Path, time::Duration};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::{
    crypto::{existing, provision, random_tag, seal, tag, unseal, Tag},
    CacheKey, KeyId, KeyProvider, Limits, Result, StoreError,
};

const SCHEMA: &str = "
CREATE TABLE header (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), salt BLOB NOT NULL CHECK(length(salt)=32),
    control BLOB NOT NULL
) STRICT;
CREATE TABLE scopes (
    nf BLOB PRIMARY KEY CHECK(length(nf)=32), binding BLOB NOT NULL UNIQUE CHECK(length(binding)=32),
    control BLOB NOT NULL
) STRICT;
CREATE TABLE objects (
    binding BLOB NOT NULL REFERENCES scopes(binding) ON DELETE CASCADE, obj BLOB NOT NULL CHECK(length(obj)=32),
    generation BLOB NOT NULL CHECK(length(generation)=32), touched BLOB NOT NULL CHECK(length(touched)=32),
    PRIMARY KEY(binding,obj)
) STRICT;
CREATE TABLE pages (
    id INTEGER PRIMARY KEY, binding BLOB NOT NULL, obj BLOB NOT NULL, page BLOB NOT NULL CHECK(length(page)=32),
    expiry_hour BLOB NOT NULL CHECK(length(expiry_hour)=32), expiry_minute BLOB NOT NULL CHECK(length(expiry_minute)=32),
    schedule BLOB NOT NULL, ciphertext BLOB NOT NULL,
    UNIQUE(binding,obj,page), FOREIGN KEY(binding,obj) REFERENCES objects(binding,obj) ON DELETE CASCADE
) STRICT;
CREATE INDEX scope_age ON pages(binding,id);
CREATE INDEX expiry_hours ON pages(expiry_hour);
CREATE INDEX expiry_minutes ON pages(expiry_minute,id);
CREATE TABLE retired (binding BLOB PRIMARY KEY CHECK(length(binding)=32), proof BLOB NOT NULL) STRICT;
PRAGMA user_version=1;";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Header {
    pub clock: i64,
    pub locked: bool,
    pub device_generation: u64,
    pub limits: Limits,
    pub gc_due: Option<i64>,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum State {
    Pending,
    Active,
    Frozen,
    LoggedOut,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Scope {
    pub epoch: u64,
    pub state: State,
    pub key_proof: Option<Tag>,
    pub limits: Option<Limits>,
}

pub(super) fn open(
    path: &Path,
    provider: &dyn KeyProvider,
    limits: Limits,
) -> Result<(Connection, Tag)> {
    let existed = path.try_exists().map_err(|_| StoreError::Database)?;
    // Do not interpret a caller's pathname as a SQLite URI (shared cache, memory DB, etc.).
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(3))?;
    db.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;
                      PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
    )?;
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::Database);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let salt = if version == 1 {
        let (salt, bytes): (Tag, Vec<u8>) = tx.query_row(
            "SELECT salt,control FROM header WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let key = existing(provider, &KeyId::Catalog)?;
        let mut header: Header = unseal(&key, b"header", &[&salt], &bytes)?;
        // Opening another handle cannot silently relax a previously tightened live policy.
        let tighter = limits.intersect(header.limits);
        if tighter != header.limits {
            enforce_limits(&tx, None, header.limits, tighter)?;
            header.limits = tighter;
            save_header(&tx, &key, &salt, &header)?;
        }
        salt
    } else if !existed && version == 0 {
        let count: i64 = tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
        if count != 0 {
            return Err(StoreError::Integrity);
        }
        let key = provision(provider, &KeyId::Catalog)?;
        let salt = random_tag()?;
        let header = Header {
            clock: 0,
            locked: false,
            device_generation: 0,
            limits,
            gc_due: None,
        };
        let encrypted = seal(&key, b"header", &[&salt], &header)?;
        tx.execute_batch(SCHEMA)?;
        tx.execute(
            "INSERT INTO header VALUES(1,?1,?2)",
            params![&salt[..], encrypted],
        )?;
        salt
    } else {
        // A preexisting, empty/foreign/unsupported database is never adopted as first use.
        return Err(StoreError::Integrity);
    };
    let key = existing(provider, &KeyId::Catalog)?;
    physical_limits(&tx, header(&tx, &key, &salt)?.limits)?;
    tx.commit()?;
    Ok((db, salt))
}

pub(super) fn header(conn: &Connection, root: &CacheKey, salt: &Tag) -> Result<Header> {
    let bytes: Vec<u8> = conn.query_row(
        "SELECT control FROM header WHERE singleton=1 AND salt=?1",
        [&salt[..]],
        |r| r.get(0),
    )?;
    unseal(root, b"header", &[salt], &bytes)
}

pub(super) fn save_header(
    conn: &Connection,
    root: &CacheKey,
    salt: &Tag,
    hdr: &Header,
) -> Result<()> {
    let bytes = seal(root, b"header", &[salt], hdr)?;
    if conn.execute(
        "UPDATE header SET control=?1 WHERE singleton=1 AND salt=?2",
        params![bytes, &salt[..]],
    )? != 1
    {
        return Err(StoreError::Integrity);
    }
    Ok(())
}

pub(super) fn scope(
    conn: &Connection,
    root: &CacheKey,
    salt: &Tag,
    nf: &Tag,
) -> Result<Option<(Tag, Scope)>> {
    let result: Option<(Tag, Vec<u8>)> = conn
        .query_row(
            "SELECT binding,control FROM scopes WHERE nf=?1",
            [&nf[..]],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    result
        .map(|(binding, bytes)| {
            unseal(root, b"scope", &[salt, nf, &binding], &bytes).map(|scope| (binding, scope))
        })
        .transpose()
}

pub(super) fn save_scope(
    conn: &Connection,
    root: &CacheKey,
    salt: &Tag,
    nf: &Tag,
    binding: &Tag,
    scope: &Scope,
) -> Result<()> {
    let bytes = seal(root, b"scope", &[salt, nf, binding], scope)?;
    conn.execute(
        "INSERT INTO scopes(nf,binding,control) VALUES(?1,?2,?3)
                  ON CONFLICT(nf) DO UPDATE SET binding=excluded.binding,control=excluded.control",
        params![&nf[..], &binding[..], bytes],
    )?;
    Ok(())
}

pub(super) fn clear(conn: &Connection, binding: &Tag) -> Result<()> {
    conn.execute("DELETE FROM objects WHERE binding=?1", [&binding[..]])?;
    Ok(())
}

pub(super) fn retire(conn: &Connection, root: &CacheKey, salt: &Tag, binding: &Tag) -> Result<()> {
    clear(conn, binding)?;
    let proof = tag(root, b"retired", &[salt, binding]);
    conn.execute(
        "INSERT OR IGNORE INTO retired VALUES(?1,?2)",
        params![&binding[..], &proof[..]],
    )?;
    Ok(())
}

pub(super) fn delete_key(
    conn: &Connection,
    keys: &dyn KeyProvider,
    root: &CacheKey,
    salt: &Tag,
    binding: &Tag,
) -> Result<()> {
    let proof: Option<Tag> = conn
        .query_row(
            "SELECT proof FROM retired WHERE binding=?1",
            [&binding[..]],
            |r| r.get(0),
        )
        .optional()?;
    let Some(proof) = proof else { return Ok(()) };
    if proof != tag(root, b"retired", &[salt, binding]) {
        return Err(StoreError::Integrity);
    }
    // A forged queue entry or accidentally reattached slot must never destroy a live key.
    let nf: Option<Tag> = conn
        .query_row(
            "SELECT nf FROM scopes WHERE binding=?1",
            [&binding[..]],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(nf) = nf {
        let (_, scope) = scope(conn, root, salt, &nf)?.ok_or(StoreError::Integrity)?;
        if scope.state != State::LoggedOut {
            return Err(StoreError::Integrity);
        }
    }
    keys.remove(&KeyId::Binding(*binding))?;
    conn.execute("DELETE FROM retired WHERE binding=?1", [&binding[..]])?;
    Ok(())
}

pub(super) fn usage(conn: &Connection, binding: Option<&Tag>) -> Result<u64> {
    let total: i64 = if let Some(b) = binding {
        conn.query_row(
            "SELECT coalesce(sum(length(ciphertext)),0) FROM pages WHERE binding=?1",
            [&b[..]],
            |r| r.get(0),
        )?
    } else {
        conn.query_row(
            "SELECT coalesce(sum(length(ciphertext)),0) FROM pages",
            [],
            |r| r.get(0),
        )?
    };
    u64::try_from(total).map_err(|_| StoreError::Integrity)
}

pub(super) fn trim(conn: &Connection, binding: Option<&Tag>, cap: u64) -> Result<()> {
    if usage(conn, binding)? <= cap {
        return Ok(());
    }
    // The single writer's insertion order needs no plaintext timestamp index.
    conn.execute("DELETE FROM pages WHERE id IN (
        SELECT id FROM (SELECT id, sum(length(ciphertext)) OVER (ORDER BY id DESC ROWS UNBOUNDED PRECEDING) AS bytes
        FROM pages WHERE ?1 IS NULL OR binding=?1) WHERE bytes>?2)", params![binding.map(|b| &b[..]), cap as i64])?;
    Ok(())
}

pub(super) fn enforce_limits(
    conn: &Connection,
    binding: Option<&Tag>,
    before: Limits,
    limits: Limits,
) -> Result<()> {
    // A shorter time policy invalidates old snapshots and outstanding object tickets.
    // No absolute time enters SQL, even temporarily during policy/retention maintenance.
    if !limits.enabled()
        || limits.lease_secs < before.lease_secs
        || limits.retention_secs < before.retention_secs
    {
        conn.execute(
            "DELETE FROM objects WHERE ?1 IS NULL OR binding=?1",
            [binding.map(|v| &v[..])],
        )?;
        return Ok(());
    }
    if binding.is_some() {
        trim(conn, binding, limits.per_identity_bytes)?;
    } else {
        conn.execute("DELETE FROM pages WHERE id IN (
          SELECT id FROM (SELECT id, sum(length(ciphertext)) OVER (PARTITION BY binding ORDER BY id DESC ROWS UNBOUNDED PRECEDING) AS bytes
          FROM pages) WHERE bytes>?1)", [limits.per_identity_bytes as i64])?;
        trim(conn, None, limits.global_bytes)?;
    }
    Ok(())
}

pub(super) fn physical_limits(conn: &Connection, limits: Limits) -> Result<()> {
    let page_size = u64::from(conn.query_row("PRAGMA page_size", [], |r| r.get::<_, u32>(0))?);
    let bytes = limits.global_bytes + limits.global_bytes / 2 + 32 * 1024 * 1024;
    let pages = bytes.div_ceil(page_size).max(64);
    let _: i64 = conn.query_row(&format!("PRAGMA max_page_count={pages}"), [], |r| r.get(0))?;
    // Checkpointing cannot bound a live WAL pinned by another reader or a large transaction.
    let auto = (1024 * 1024 / page_size).max(1);
    conn.pragma_update(None, "wal_autocheckpoint", auto as i64)?;
    conn.pragma_update(None, "journal_size_limit", 8 * 1024 * 1024i64)?;
    Ok(())
}
