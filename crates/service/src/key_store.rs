//! The native host supplies a random, OS-protected KEK for one (NF, auth epoch).
//! It wraps independent random Store keys; it is never itself a Store key or a KDF seed.
#[cfg(test)]
mod tests;
use chacha20poly1305::{aead::AeadInPlace, KeyInit, Tag, XChaCha20Poly1305, XNonce};
use connector_sync::{
    store::{CacheKey, KeyError, KeyId, KeyProvider, Limits, Store},
    Identity,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::{
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, ErrorKind},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use zeroize::Zeroizing;

use super::{epoch_ok, valid_id, Result};

const READER: &str = "reader";
const LAYOUT: &str = ".layout.lock";
const OWNER: &str = "owner.lock";
const KEYS: &str = "slots.sqlite";
const DATA: &str = "history.sqlite";
const FILES: &[&str] = &[
    OWNER,
    KEYS,
    "slots.sqlite-journal",
    DATA,
    "history.sqlite-wal",
    "history.sqlite-shm",
    "history.sqlite-journal",
];
const SHARES: u64 = 256;
const MIB: u64 = 1 << 20;
// High water includes both databases and all journals. Check before each Store transaction;
// one transaction can transiently cross it. This is separate from the hard ciphertext budget.
const DISK_HIGH_WATER: u64 = 12 * MIB;
const MAX_SLOTS: i64 = 16;
const APPLICATION_ID: i64 = 0x4e464b31; // NFK1
const TABLE: &str = "CREATE TABLE slots(slot BLOB PRIMARY KEY CHECK(slot=x'00' OR (length(slot)=33 AND substr(slot,1,1)=x'01')),sealed BLOB NOT NULL CHECK(length(sealed)=72)) STRICT, WITHOUT ROWID";
const UNAVAILABLE: &str = "readerCacheUnavailable";
const INVALID: &str = "invalidCacheIdentity";
const BUSY: &str = "readerCacheBusy";
const QUOTA: &str = "readerCacheQuota";

type KeyResult<T> = std::result::Result<T, KeyError>;

fn unavailable<T>(_: T) -> String {
    UNAVAILABLE.to_owned()
}
fn key_error<T>(_: T) -> KeyError {
    KeyError::Unavailable
}

pub(super) fn partition(limits: Limits) -> Limits {
    let hard = Limits::default();
    let share = limits.global_bytes.min(hard.global_bytes) / SHARES;
    Limits {
        per_identity_bytes: limits
            .per_identity_bytes
            .min(hard.per_identity_bytes)
            .min(share),
        global_bytes: share,
        lease_secs: limits.lease_secs.min(hard.lease_secs),
        retention_secs: limits.retention_secs.min(hard.retention_secs),
    }
}

fn slot(id: &KeyId) -> Vec<u8> {
    match id {
        KeyId::Catalog => vec![0],
        KeyId::Binding(binding) => {
            let mut v = vec![1];
            v.extend_from_slice(binding);
            v
        }
    }
}

struct Wrapping {
    kek: Zeroizing<[u8; 32]>,
    prefix: Zeroizing<Vec<u8>>,
}

impl Wrapping {
    fn new(who: &Identity, key: &[u8]) -> Result<Self> {
        if !valid_id(who.server_id()) || !epoch_ok(who.auth_epoch()) || key.len() != 32 {
            return Err(INVALID.into());
        }
        let mut kek = Zeroizing::new([0; 32]);
        kek.copy_from_slice(key);
        let domain = b"nf/reader/wrapped-slot/v1\0";
        let mut prefix = Zeroizing::new(Vec::with_capacity(
            domain.len() + 20 + who.server_id().len() + who.user_id().len(),
        ));
        prefix.extend_from_slice(domain);
        for field in [
            who.server_id().as_bytes(),
            who.user_id().as_bytes(),
            &who.auth_epoch().to_be_bytes(),
        ] {
            prefix.extend_from_slice(&(field.len() as u32).to_be_bytes());
            prefix.extend_from_slice(field);
        }
        Ok(Self { kek, prefix })
    }

    fn aad(&self, slot: &[u8]) -> Zeroizing<Vec<u8>> {
        let mut aad = Zeroizing::new(Vec::with_capacity(self.prefix.len() + 4 + slot.len()));
        aad.extend_from_slice(&self.prefix);
        aad.extend_from_slice(&(slot.len() as u32).to_be_bytes());
        aad.extend_from_slice(slot);
        aad
    }

    fn seal(&self, slot: &[u8], key: &CacheKey) -> KeyResult<[u8; 72]> {
        let mut blob = [0; 72];
        getrandom::getrandom(&mut blob[..24]).map_err(|_| KeyError::RandomUnavailable)?;
        let cipher = XChaCha20Poly1305::new((&*self.kek).into());
        let mut msg = Zeroizing::new([0; 32]);
        msg.copy_from_slice(key.as_bytes());
        let tag = cipher
            .encrypt_in_place_detached(
                XNonce::from_slice(&blob[..24]),
                &self.aad(slot),
                &mut msg[..],
            )
            .map_err(key_error)?;
        blob[24..56].copy_from_slice(&msg[..]);
        blob[56..].copy_from_slice(&tag);
        Ok(blob)
    }

    fn unseal(&self, slot: &[u8], blob: &[u8; 72]) -> KeyResult<CacheKey> {
        let mut msg = Zeroizing::new([0; 32]);
        msg.copy_from_slice(&blob[24..56]);
        let cipher = XChaCha20Poly1305::new((&*self.kek).into());
        cipher
            .decrypt_in_place_detached(
                XNonce::from_slice(&blob[..24]),
                &self.aad(slot),
                &mut msg[..],
                Tag::from_slice(&blob[56..]),
            )
            .map_err(key_error)?;
        Ok(CacheKey::from_bytes(*msg))
    }

    fn load(&self, db: &Connection, slot: &[u8]) -> KeyResult<Option<CacheKey>> {
        let blob: Option<[u8; 72]> = db
            .query_row("SELECT sealed FROM slots WHERE slot=?", [slot], |r| {
                r.get(0)
            })
            .optional()
            .map_err(key_error)?;
        blob.as_ref()
            .map(|sealed| self.unseal(slot, sealed))
            .transpose()
    }

    fn authenticate(&self, db: &Connection) -> KeyResult<()> {
        self.load(db, &[0])?.ok_or(KeyError::Unavailable).map(drop)
    }
}

struct WrappedKeys {
    db: Mutex<Connection>,
    wrap: Wrapping,
    dir: PathBuf,
    // Held until Store (and therefore its SQLite connection) is dropped. Cleanup cannot race it.
    _owner: File,
}

impl KeyProvider for WrappedKeys {
    fn load(&self, id: &KeyId) -> KeyResult<Option<CacheKey>> {
        if *id == KeyId::Catalog {
            inspect(&self.dir, true).map_err(key_error)?;
        }
        let db = self.db.lock().map_err(key_error)?;
        self.wrap.load(&db, &slot(id))
    }

    fn create(&self, id: &KeyId, key: &CacheKey) -> KeyResult<()> {
        let mut db = self.db.lock().map_err(key_error)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(key_error)?;
        self.wrap.authenticate(&tx)?;
        let slot = slot(id);
        if self.wrap.load(&tx, &slot)?.is_some() {
            return Err(KeyError::AlreadyExists);
        }
        let count: i64 = tx
            .query_row("SELECT count(*) FROM slots", [], |r| r.get(0))
            .map_err(key_error)?;
        if count >= MAX_SLOTS {
            return Err(KeyError::Unavailable);
        }
        let sealed = self.wrap.seal(&slot, key)?;
        tx.execute(
            "INSERT INTO slots(slot,sealed) VALUES(?,?)",
            params![slot, &sealed[..]],
        )
        .map_err(key_error)?;
        tx.commit().map_err(key_error)
    }

    fn remove(&self, id: &KeyId) -> KeyResult<()> {
        let mut db = self.db.lock().map_err(key_error)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(key_error)?;
        let slot = slot(id);
        if *id != KeyId::Catalog {
            self.wrap.authenticate(&tx)?;
        }
        if self.wrap.load(&tx, &slot)?.is_some() {
            tx.execute("DELETE FROM slots WHERE slot=?", [&slot[..]])
                .map_err(key_error)?;
        }
        tx.commit().map_err(key_error)
    }
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unavailable(e)),
    }
}

fn link(m: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and mount points, which aren't all reported as symlinks.
        if m.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    m.file_type().is_symlink()
}

fn regular(m: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 {
            return false;
        }
    }
    !link(m) && m.is_file()
}

fn private_dir(m: &Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if m.permissions().mode() & 0o077 != 0 {
            return Err(UNAVAILABLE.into());
        }
    }
    if !m.is_dir() || link(m) {
        return Err(UNAVAILABLE.into());
    }
    Ok(())
}

fn mkdir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn open_file(path: &Path, create: bool, exclusive_create: bool) -> Result<File> {
    if let Some(m) = metadata(path)? {
        if !regular(&m) {
            return Err(UNAVAILABLE.into());
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true)
        .write(true)
        .create(create)
        .create_new(exclusive_create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let f = opts.open(path).map_err(unavailable)?;
    if !regular(&f.metadata().map_err(unavailable)?) {
        return Err(UNAVAILABLE.into());
    }
    Ok(f)
}

fn take_lock(path: &Path, create: bool) -> Result<File> {
    let f = open_file(path, create, false)?;
    if f.metadata().map_err(unavailable)?.len() != 0 {
        return Err(UNAVAILABLE.into());
    }
    f.try_lock().map_err(|_| BUSY.to_owned())?;
    Ok(f)
}

fn layout(root: &Path, create: bool) -> Result<Option<(PathBuf, File)>> {
    // The native root is an existing OS-private app-data path, not a URL or UI property.
    if !root.is_absolute() || root.components().any(|c| c == Component::ParentDir) {
        return Err(INVALID.into());
    }
    for d in root.ancestors() {
        let m = metadata(d)?.ok_or_else(|| UNAVAILABLE.to_owned())?;
        if !m.is_dir() || link(&m) {
            return Err(UNAVAILABLE.into());
        }
    }
    let dir = root.join(READER);
    if create {
        match mkdir(&dir) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(unavailable(e)),
        }
    }
    let Some(m) = metadata(&dir)? else {
        return Ok(None);
    };
    private_dir(&m)?;
    let guard = take_lock(&dir.join(LAYOUT), true)?;
    Ok(Some((dir, guard)))
}

fn scope_paths(base: &Path, id: &str, epoch: u64) -> Result<(PathBuf, PathBuf)> {
    if !valid_id(id) || !epoch_ok(epoch) {
        return Err(INVALID.into());
    }
    let name = format!("{id}-{epoch}");
    Ok((base.join(&name), base.join(format!(".new-{name}"))))
}

fn matches_nf(name: &OsStr, id: &str) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some((nf, n)) = name.strip_prefix(".new-").unwrap_or(name).split_once('-') else {
        return false;
    };
    nf == id
        && n.parse::<u64>()
            .is_ok_and(|e| epoch_ok(e) && e.to_string() == n)
}

fn budget(base: &Path, creating: bool) -> Result<()> {
    // Unknown and incomplete entries also consume a reservation. Never walk another NF.
    let mut used = u64::from(creating);
    for entry in fs::read_dir(base).map_err(unavailable)? {
        if entry.map_err(unavailable)?.file_name() != OsStr::new(LAYOUT) {
            used += 1;
            if used > SHARES {
                return Err(QUOTA.into());
            }
        }
    }
    Ok(())
}

fn inspect(dir: &Path, enforce_budget: bool) -> Result<()> {
    private_dir(&fs::symlink_metadata(dir.parent().ok_or(INVALID)?).map_err(unavailable)?)?;
    private_dir(&fs::symlink_metadata(dir).map_err(unavailable)?)?;
    let mut bytes = 0u64;
    for entry in fs::read_dir(dir).map_err(unavailable)? {
        let entry = entry.map_err(unavailable)?;
        if !FILES
            .iter()
            .any(|&name| entry.file_name() == OsStr::new(name))
        {
            return Err(UNAVAILABLE.into());
        }
        // The entry's own type is checked; never canonicalize/follow a pre-existing sidecar.
        let m = fs::symlink_metadata(entry.path()).map_err(unavailable)?;
        if !regular(&m) {
            return Err(UNAVAILABLE.into());
        }
        bytes = bytes.checked_add(m.len()).ok_or(QUOTA)?;
        if enforce_budget && bytes > DISK_HIGH_WATER {
            return Err(QUOTA.into());
        }
    }
    Ok(())
}

fn require_pair(dir: &Path) -> Result<()> {
    inspect(dir, true)?;
    for n in [KEYS, DATA] {
        let m = metadata(&dir.join(n))?.ok_or_else(|| UNAVAILABLE.to_owned())?;
        if !regular(&m) || m.len() < 100 {
            return Err(UNAVAILABLE.into());
        }
    }
    if !metadata(&dir.join(OWNER))?.is_some_and(|m| regular(&m) && m.len() == 0) {
        return Err(UNAVAILABLE.into());
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(unavailable)?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

// Directory operations are under the layout lock. The OS releases `owner.lock` on crash.
// Unlink only the known files of this exact identity; do not recursively remove foreign data.
fn reclaim(dir: &Path) -> Result<()> {
    if metadata(dir)?.is_none() {
        return Ok(());
    }
    inspect(dir, false)?;
    let path = dir.join(OWNER);
    let owner = if metadata(&path)?.is_some() {
        Some(take_lock(&path, false)?)
    } else {
        None
    };
    for &n in FILES.iter().filter(|&&n| n != OWNER) {
        let path = dir.join(n);
        if let Some(m) = metadata(&path)? {
            if !regular(&m) {
                return Err(UNAVAILABLE.into());
            }
            fs::remove_file(path).map_err(unavailable)?;
        }
    }
    drop(owner);
    if metadata(&path)?.is_some() {
        fs::remove_file(path).map_err(unavailable)?;
    }
    fs::remove_dir(dir).map_err(unavailable)?;
    sync_dir(dir.parent().ok_or(INVALID)?)
}

pub(super) fn has_store(root: &Path, id: &str, epoch: u64) -> Result<bool> {
    if !valid_id(id) || !epoch_ok(epoch) {
        return Err(INVALID.into());
    }
    let Some((base, _guard)) = layout(root, false)? else {
        return Ok(false);
    };
    let (dir, staging) = scope_paths(&base, id, epoch)?;
    if metadata(&staging)?.is_some() {
        return Err(UNAVAILABLE.into());
    }
    if metadata(&dir)?.is_none() {
        return Ok(false);
    }
    require_pair(&dir)?;
    Ok(true)
}

pub(super) fn clear_epoch(root: &Path, id: &str, epoch: u64) -> Result<()> {
    if !valid_id(id) || !epoch_ok(epoch) {
        return Err(INVALID.into());
    }
    let Some((base, _guard)) = layout(root, false)? else {
        return Ok(());
    };
    let (dir, staging) = scope_paths(&base, id, epoch)?;
    reclaim(&dir)?;
    reclaim(&staging)
}

pub(super) fn clear(root: &Path, id: &str) -> Result<()> {
    if !valid_id(id) {
        return Err(INVALID.into());
    }
    let Some((base, _guard)) = layout(root, false)? else {
        return Ok(());
    };
    for entry in fs::read_dir(&base).map_err(unavailable)? {
        let entry = entry.map_err(unavailable)?;
        if matches_nf(&entry.file_name(), id) {
            reclaim(&entry.path())?;
        }
    }
    Ok(())
}

fn database(path: &Path, writable: bool) -> Result<Connection> {
    let access = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(
        path,
        access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(unavailable)?;
    db.busy_timeout(Duration::from_secs(2))
        .map_err(unavailable)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;")
        .map_err(unavailable)?;
    Ok(db)
}

fn check_integrity(db: &Connection) -> Result<()> {
    let check: String = db
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(unavailable)?;
    if check != "ok" {
        return Err(UNAVAILABLE.into());
    }
    Ok(())
}

fn check_slots(db: &Connection, wrap: &Wrapping) -> Result<()> {
    let app: i64 = db
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(unavailable)?;
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(unavailable)?;
    let count: i64 = db
        .query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))
        .map_err(unavailable)?;
    if app != APPLICATION_ID || version != 1 || count != 1 {
        return Err(UNAVAILABLE.into());
    }
    let table: String = db
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type='table' AND name='slots'",
            [],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    if table != TABLE {
        return Err(UNAVAILABLE.into());
    }
    check_integrity(db)?;
    wrap.authenticate(db).map_err(unavailable)?;
    let mut stmt = db
        .prepare("SELECT slot,sealed FROM slots LIMIT 17")
        .map_err(unavailable)?;
    let mut rows = stmt.query([]).map_err(unavailable)?;
    let mut n = 0;
    while let Some(row) = rows.next().map_err(unavailable)? {
        n += 1;
        if n > MAX_SLOTS {
            return Err(UNAVAILABLE.into());
        }
        let slot: Vec<u8> = row.get(0).map_err(unavailable)?;
        let blob = row.get(1).map_err(unavailable)?;
        wrap.unseal(&slot, &blob).map_err(unavailable)?;
    }
    Ok(())
}

fn key_database(dir: &Path, wrap: &Wrapping, create: bool) -> Result<Connection> {
    let path = dir.join(KEYS);
    if create {
        drop(open_file(&path, true, true)?);
    }
    let mut db = database(&path, true)?;
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;")
        .map_err(unavailable)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    if create {
        tx.execute_batch(TABLE).map_err(unavailable)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)
            .map_err(unavailable)?;
        tx.pragma_update(None, "user_version", 1)
            .map_err(unavailable)?;
        let root = CacheKey::generate().map_err(unavailable)?;
        let sealed = wrap.seal(&[0], &root).map_err(unavailable)?;
        tx.execute(
            "INSERT INTO slots(slot,sealed) VALUES(x'00',?)",
            [&sealed[..]],
        )
        .map_err(unavailable)?;
    }
    check_slots(&tx, wrap)?;
    tx.commit().map_err(unavailable)?;
    // A fixed, small integer table never needs a large database or a persistent WAL.
    let mode: String = db
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(unavailable)?;
    let max_pages: i64 = db
        .query_row("PRAGMA max_page_count=32", [], |r| r.get(0))
        .map_err(unavailable)?;
    if mode != "delete" || max_pages != 32 {
        return Err(UNAVAILABLE.into());
    }
    Ok(db)
}

fn check_history(dir: &Path) -> Result<()> {
    // Reject a foreign/partial database before Store can switch its journal mode or trim it.
    // Reject unexpected triggers, views and tables even if the version was forged to equal 1.
    let db = database(&dir.join(DATA), false)?;
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(unavailable)?;
    let (tables, indexes, extras): (i64, i64, i64) = db
        .query_row(
            "SELECT
        count(*) FILTER(WHERE type='table' AND name IN ('header','scopes','objects','pages','retired')),
        count(*) FILTER(WHERE type='index' AND name IN ('scope_age','expiry_hours','expiry_minutes')),
        count(*) FILTER(WHERE type NOT IN ('table','index')
            OR (type='table' AND name NOT IN ('header','scopes','objects','pages','retired'))
            OR (type='index' AND sql IS NOT NULL AND name NOT IN ('scope_age','expiry_hours','expiry_minutes')))
        FROM sqlite_schema",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(unavailable)?;
    if version != 1 || tables != 5 || indexes != 3 || extras != 0 {
        return Err(UNAVAILABLE.into());
    }
    check_integrity(&db)
}

pub(super) fn verify(root: &Path, identity: &Identity, kek: &[u8]) -> Result<()> {
    let wrap = Wrapping::new(identity, kek)?;
    let (base, _guard) = layout(root, false)?.ok_or(UNAVAILABLE)?;
    let (dir, staging) = scope_paths(&base, identity.server_id(), identity.auth_epoch())?;
    if metadata(&staging)?.is_some() {
        return Err(UNAVAILABLE.into());
    }
    require_pair(&dir)?;
    let mut db = database(&dir.join(KEYS), false)?;
    let tx = db.transaction().map_err(unavailable)?;
    check_slots(&tx, &wrap)?;
    tx.commit().map_err(unavailable)
}

fn mount(dir: &Path, wrap: Wrapping, limits: Limits, create: bool) -> Result<Store> {
    if create {
        inspect(dir, true)?;
    } else {
        require_pair(dir)?;
    }
    let owner = take_lock(&dir.join(OWNER), create)?;
    let db = key_database(dir, &wrap, create)?;
    if !create {
        check_history(dir)?;
    }
    let keys = Arc::new(WrappedKeys {
        db: Mutex::new(db),
        wrap,
        dir: dir.to_owned(),
        _owner: owner,
    });
    Store::open(dir.join(DATA), keys, limits).map_err(unavailable)
}

pub(super) fn open(root: &Path, identity: &Identity, kek: &[u8], limits: Limits) -> Result<Store> {
    let wrap = Wrapping::new(identity, kek)?;
    let limits = partition(limits);
    let (base, _guard) = layout(root, true)?.ok_or(UNAVAILABLE)?;
    let (dir, staging) = scope_paths(&base, identity.server_id(), identity.auth_epoch())?;
    if metadata(&staging)?.is_some() {
        return Err(UNAVAILABLE.into());
    }
    let create = metadata(&dir)?.is_none();
    budget(&base, create)?;
    if !create {
        return mount(&dir, wrap, limits, false);
    }

    // Publish BOTH initialized databases, or neither. No possibly pre-existing path is ever
    // initialized, adopted, reset or cleaned on an open/verification failure. Explicit cleanup
    // can reclaim an abandoned .new directory from a process which died before the rename.
    mkdir(&staging).map_err(unavailable)?;
    let built = (|| -> Result<()> {
        drop(mount(&staging, wrap, limits, true)?);
        require_pair(&staging)?;
        sync_dir(&staging)?;
        fs::rename(&staging, &dir).map_err(unavailable)?;
        sync_dir(&base)
    })();
    if let Err(error) = built {
        // Only this call's unpublished staging area can be rolled back.
        let _ = reclaim(&staging);
        return Err(error);
    }
    mount(&dir, Wrapping::new(identity, kek)?, limits, false)
}
