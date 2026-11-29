use std::{
    cell::Cell,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::*;
use crate::model::{Cursor, Identity, PageKey, WindowPage};

#[derive(Default)]
struct Vault {
    slots: Mutex<HashMap<KeyId, [u8; 32]>>,
    fail_remove: AtomicBool,
}

impl KeyProvider for Vault {
    fn load(&self, id: &KeyId) -> std::result::Result<Option<CacheKey>, KeyError> {
        Ok(self
            .slots
            .lock()
            .unwrap()
            .get(id)
            .copied()
            .map(CacheKey::from_bytes))
    }
    fn create(&self, id: &KeyId, key: &CacheKey) -> std::result::Result<(), KeyError> {
        use std::collections::hash_map::Entry;
        match self.slots.lock().unwrap().entry(*id) {
            Entry::Occupied(_) => Err(KeyError::AlreadyExists),
            Entry::Vacant(slot) => {
                slot.insert(*key.as_bytes());
                Ok(())
            }
        }
    }
    fn remove(&self, id: &KeyId) -> std::result::Result<(), KeyError> {
        if self.fail_remove.load(Ordering::Relaxed) {
            return Err(KeyError::Unavailable);
        }
        self.slots.lock().unwrap().remove(id);
        Ok(())
    }
}

struct Rig {
    store: Store,
    keys: Arc<Vault>,
    dir: TempDir,
}
impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(Vault::default());
        let store = Store::open(
            dir.path().join("native.sqlite"),
            keys.clone(),
            Limits::default(),
        )
        .unwrap();
        Self { store, keys, dir }
    }
    fn file(&self) -> PathBuf {
        self.dir.path().join("native.sqlite")
    }
    fn peer(&self) -> Store {
        Store::open(self.file(), self.keys.clone(), Limits::default()).unwrap()
    }
    fn slot(&self, who: &Identity) -> KeyId {
        self.store
            .tx(None, Gate::Metadata, |tx, _| {
                Ok(KeyId::Binding(tx.slots(who).1))
            })
            .unwrap()
    }
}

fn id(nf: &str, user: &str, epoch: u64) -> Identity {
    Identity::new(nf, user, epoch).unwrap()
}
fn a(who: &Identity, t: i64) -> Access<'_> {
    Access::new(who, t, DeviceState::Unlocked)
}
fn begin(store: &Store, who: &Identity, n: &str, t: i64) -> ObjectPermit {
    store
        .authorize_object(a(who, t), n, CachePolicy::Owned)
        .unwrap()
        .unwrap()
}
fn put(store: &Store, who: &Identity, n: &str, key: PageKey, text: &str, t: i64) {
    let permit = begin(store, who, n, t);
    store
        .write(a(who, t), &permit, &key, &WindowPage::sample(n, key, text))
        .unwrap();
}
fn read(store: &Store, who: &Identity, n: &str, key: PageKey, t: i64) -> Result<Option<Value>> {
    Ok(store
        .load(a(who, t), n, &key)?
        .map(|p| serde_json::to_value(p.page).unwrap()))
}

#[test]
fn no_store_denial_and_locked_state_invalidate_earlier_tickets_across_connections() {
    let r = Rig::new();
    let other = r.peer();
    let who = id("nf01", "u01", 1);
    r.store.bind(a(&who, 10)).unwrap();
    put(&r.store, &who, "n01", PageKey::Tail, "old tail", 10);
    put(&r.store, &who, "n01", PageKey::Before(12), "old before", 10);
    put(&r.store, &who, "n02", PageKey::Tail, "kept", 10);
    let pending = begin(&r.store, &who, "n01", 10);
    let page = WindowPage::sample("n01", PageKey::Tail, "late");
    for policy in [CachePolicy::NoStore, CachePolicy::OnlineOnly] {
        assert!(other
            .authorize_object(a(&who, 11), "n01", policy)
            .unwrap()
            .is_none());
        assert!(read(&r.store, &who, "n01", PageKey::Tail, 11)
            .unwrap()
            .is_none());
        assert!(read(&r.store, &who, "n01", PageKey::Before(12), 11)
            .unwrap()
            .is_none());
        let _fresh = begin(&other, &who, "n01", 11);
        assert_eq!(
            r.store.write(a(&who, 11), &pending, &PageKey::Tail, &page),
            Err(StoreError::StalePermit)
        );
    }
    assert!(read(&other, &who, "n02", PageKey::Tail, 11)
        .unwrap()
        .is_some());
    let ticket = begin(&r.store, &who, "n01", 12);
    assert_eq!(
        r.store.write(
            a(&who, 12),
            &ticket,
            &PageKey::Tail,
            &WindowPage::sample("n02", PageKey::Tail, "wrong")
        ),
        Err(StoreError::StalePermit)
    );
    assert_eq!(
        r.store
            .write(a(&who, 12), &ticket, &PageKey::Before(3), &page),
        Err(StoreError::StalePermit)
    );
    assert!(matches!(
        other.load(
            Access::new(&who, 13, DeviceState::Locked),
            "n02",
            &PageKey::Tail
        ),
        Err(StoreError::Locked)
    ));
    assert_eq!(
        read(&r.store, &who, "n02", PageKey::Tail, 13),
        Err(StoreError::Locked)
    );
    r.store.unlock_device(a(&who, 14)).unwrap();
    assert_eq!(
        other.write(a(&who, 14), &ticket, &PageKey::Tail, &page),
        Err(StoreError::StalePermit)
    );
    assert!(read(&r.store, &who, "n02", PageKey::Tail, 14)
        .unwrap()
        .is_some());
    let fresh = begin(&other, &who, "n02", 14);
    r.store.freeze(a(&who, 15)).unwrap();
    assert_eq!(r.peer().bind(a(&who, 15)), Err(StoreError::Frozen));
    assert_eq!(
        read(&other, &who, "n02", PageKey::Tail, 15),
        Err(StoreError::Frozen)
    );
    other.resume_after_revalidation(a(&who, 16)).unwrap();
    assert!(read(&r.store, &who, "n02", PageKey::Tail, 16)
        .unwrap()
        .is_none());
    assert_eq!(
        other.write(
            a(&who, 16),
            &fresh,
            &PageKey::Tail,
            &WindowPage::sample("n02", PageKey::Tail, "401 late")
        ),
        Err(StoreError::StalePermit)
    );
}

#[test]
fn exclusive_account_binding_and_durable_logout_do_not_touch_the_other_nf() {
    let r = Rig::new();
    let old = id("alpha", "alice", 1);
    let next = id("alpha", "motion", 2);
    let b = id("bravo", "alice", 1);
    r.store.bind(a(&old, 1)).unwrap();
    r.store.bind(a(&b, 1)).unwrap();
    assert_eq!(r.store.bind(a(&next, 1)), Err(StoreError::StaleIdentity));
    put(&r.store, &old, "twins", PageKey::Tail, "alpha marker", 2);
    put(&r.store, &b, "twins", PageKey::Tail, "bravo marker", 2);
    let old_key = r.slot(&old);
    let b_key = r.slot(&b);
    let alpha_secret = r.keys.load(&old_key).unwrap().unwrap();
    let bravo_secret = r.keys.load(&b_key).unwrap().unwrap();
    assert!(alpha_secret.as_bytes() != bravo_secret.as_bytes());
    let pending = begin(&r.store, &old, "twins", 3);
    r.keys.fail_remove.store(true, Ordering::Relaxed);
    assert_eq!(
        r.store.logout(a(&old, 3)),
        Err(StoreError::Key(KeyError::Unavailable))
    );
    let other = r.peer();
    assert_eq!(other.bind(a(&old, 3)), Err(StoreError::StaleIdentity));
    assert_eq!(other.bind(a(&next, 3)), Err(StoreError::CleanupPending));
    assert_eq!(
        read(&other, &old, "twins", PageKey::Tail, 3),
        Err(StoreError::StaleIdentity)
    );
    assert_eq!(
        other.write(
            a(&old, 3),
            &pending,
            &PageKey::Tail,
            &WindowPage::sample("twins", PageKey::Tail, "late")
        ),
        Err(StoreError::StaleIdentity)
    );
    assert!(read(&other, &b, "twins", PageKey::Tail, 3)
        .unwrap()
        .unwrap()
        .to_string()
        .contains("bravo marker"));
    r.keys.fail_remove.store(false, Ordering::Relaxed);
    assert_eq!(other.retry_key_cleanup().unwrap(), 1);
    assert!(r.keys.load(&old_key).unwrap().is_none());
    assert!(r.keys.load(&b_key).unwrap().is_some());
    other.bind(a(&next, 4)).unwrap();
    assert!(read(&other, &next, "twins", PageKey::Tail, 4)
        .unwrap()
        .is_none());
    assert_eq!(r.store.logout(a(&old, 4)), Err(StoreError::StaleIdentity));
    assert!(read(&r.store, &b, "twins", PageKey::Tail, 4)
        .unwrap()
        .is_some());
    let same_user_new = id("alpha", "motion", 3);
    put(&other, &next, "twins", PageKey::Tail, "previous epoch", 5);
    other.bind(a(&same_user_new, 6)).unwrap();
    assert!(r.keys.load(&r.slot(&next)).unwrap().is_none());
    assert!(read(&other, &same_user_new, "twins", PageKey::Tail, 6)
        .unwrap()
        .is_none());
    assert_eq!(
        read(&r.store, &next, "twins", PageKey::Tail, 6),
        Err(StoreError::StaleIdentity)
    );
}

#[test]
fn missing_or_replaced_os_key_is_never_auto_provisioned_for_an_existing_identity() {
    let r = Rig::new();
    let who = id("alpha", "user", 1);
    let b = id("bravo", "user", 1);
    r.store.bind(a(&who, 5)).unwrap();
    r.store.bind(a(&b, 5)).unwrap();
    put(&r.store, &who, "item", PageKey::Tail, "secret", 6);
    put(&r.store, &b, "item", PageKey::Tail, "other", 6);
    let slot = r.slot(&who);
    r.keys.remove(&slot).unwrap();
    let other = r.peer();
    assert_eq!(other.bind(a(&who, 6)), Err(StoreError::MissingKey));
    assert_eq!(
        read(&other, &who, "item", PageKey::Tail, 6),
        Err(StoreError::MissingKey)
    );
    assert!(r.keys.load(&slot).unwrap().is_none());
    r.keys
        .create(&slot, &CacheKey::generate().unwrap())
        .unwrap();
    assert_eq!(other.bind(a(&who, 6)), Err(StoreError::Integrity));
    assert_eq!(
        read(&other, &who, "item", PageKey::Tail, 6),
        Err(StoreError::Integrity)
    );
    assert!(read(&other, &b, "item", PageKey::Tail, 6)
        .unwrap()
        .is_some());
    // Safety transitions only need the non-content catalog key.
    other.invalidate_object(a(&who, 5), "item").unwrap();
    other.logout(a(&who, 5)).unwrap();
    r.keys.remove(&KeyId::Catalog).unwrap();
    assert!(matches!(
        Store::open(r.file(), r.keys.clone(), Limits::default()),
        Err(StoreError::MissingKey)
    ));
    assert!(r.keys.load(&KeyId::Catalog).unwrap().is_none());
    assert_eq!(
        read(&other, &b, "item", PageKey::Tail, 7),
        Err(StoreError::MissingKey)
    );
}

#[test]
fn trusted_clock_lease_and_retention_are_independent_restarts_never_renew() {
    let r = Rig::new();
    let who = id("n", "u", 9);
    r.store.bind(a(&who, 1)).unwrap();
    r.store
        .set_limits(
            a(&who, 1),
            Limits {
                lease_secs: 4,
                retention_secs: 9,
                ..Limits::default()
            },
        )
        .unwrap();
    put(&r.store, &who, "item", PageKey::Tail, "hello", 2);
    let other = r.peer();
    let cached = other
        .load(a(&who, 5), "item", &PageKey::Tail)
        .unwrap()
        .unwrap();
    assert_eq!((cached.confirmed_at, cached.expires_at), (2, 6));
    assert_eq!(
        read(&other, &who, "item", PageKey::Tail, 4),
        Err(StoreError::ClockRollback)
    );
    assert_eq!(
        read(&r.store, &who, "item", PageKey::Tail, -1),
        Err(StoreError::InvalidTime)
    );
    assert!(read(&r.peer(), &who, "item", PageKey::Tail, 6)
        .unwrap()
        .is_none());
    assert!(other.usage(a(&who, 6)).unwrap().identity_bytes > 0);
    assert_eq!(other.usage(a(&who, 11)).unwrap().identity_bytes, 0);
    assert_eq!(
        read(&r.store, &who, "item", PageKey::Tail, 2),
        Err(StoreError::ClockRollback)
    );
    r.store
        .set_limits(
            a(&who, 12),
            Limits {
                lease_secs: u64::MAX,
                retention_secs: u64::MAX,
                per_identity_bytes: u64::MAX,
                global_bytes: u64::MAX,
            },
        )
        .unwrap();
    assert_eq!(other.limits(), Limits::default());
    let ticket = begin(&r.store, &who, "item", 12);
    assert_eq!(
        other.write(
            a(&who, 28),
            &ticket,
            &PageKey::Tail,
            &WindowPage::sample("item", PageKey::Tail, "late")
        ),
        Err(StoreError::StalePermit)
    );
}

#[test]
fn global_and_identity_budgets_are_byte_limits_and_policy_tightening_is_immediate() {
    let r = Rig::new();
    let who = id("alpha", "u", 1);
    let b = id("bravo", "u", 1);
    r.store.bind(a(&who, 0)).unwrap();
    r.store.bind(a(&b, 0)).unwrap();
    put(&r.store, &who, "n01", PageKey::Tail, "data", 1);
    let size = r.store.usage(a(&who, 1)).unwrap().identity_bytes;
    assert!(size > 40);
    r.store
        .set_identity_limits(
            a(&who, 1),
            Some(Limits {
                per_identity_bytes: size,
                ..Limits::default()
            }),
        )
        .unwrap();
    put(&r.store, &who, "n02", PageKey::Tail, "data", 2);
    assert!(read(&r.store, &who, "n01", PageKey::Tail, 2)
        .unwrap()
        .is_none());
    assert!(read(&r.store, &who, "n02", PageKey::Tail, 2)
        .unwrap()
        .is_some());
    put(&r.store, &b, "n01", PageKey::Tail, "data", 3);
    assert_eq!(r.store.usage(a(&who, 3)).unwrap().global_bytes, size * 2);
    r.store
        .set_limits(
            a(&who, 3),
            Limits {
                global_bytes: size,
                ..Limits::default()
            },
        )
        .unwrap();
    assert_eq!(r.store.usage(a(&who, 3)).unwrap().identity_bytes, 0);
    assert_eq!(r.store.usage(a(&b, 3)).unwrap().identity_bytes, size);
    r.store
        .set_identity_limits(
            a(&b, 4),
            Some(Limits {
                lease_secs: 1,
                ..Limits::default()
            }),
        )
        .unwrap();
    assert!(read(&r.store, &b, "n01", PageKey::Tail, 4)
        .unwrap()
        .is_none());
    r.store.set_limits(a(&who, 4), Limits::default()).unwrap();
    r.store.set_identity_limits(a(&b, 4), None).unwrap();
    assert!(read(&r.store, &b, "n01", PageKey::Tail, 4)
        .unwrap()
        .is_none());
    put(&r.store, &who, "n02", PageKey::Tail, "data", 5);
    let stamp = begin(&r.store, &who, "n02", 5);
    assert_eq!(
        r.store.write(
            a(&who, 5),
            &stamp,
            &PageKey::Tail,
            &WindowPage::sample("n02", PageKey::Tail, &"X".repeat(size as usize))
        ),
        Err(StoreError::Quota)
    );
    assert!(read(&r.store, &who, "n02", PageKey::Tail, 5)
        .unwrap()
        .is_none());
    put(&r.store, &b, "n02", PageKey::Tail, "data", 6);
    r.store
        .set_identity_limits(
            a(&b, 6),
            Some(Limits {
                per_identity_bytes: 0,
                ..Limits::default()
            }),
        )
        .unwrap();
    assert!(r
        .store
        .authorize_object(a(&b, 6), "n02", CachePolicy::Owned)
        .unwrap()
        .is_none());
    assert_eq!(r.store.usage(a(&b, 6)).unwrap().identity_bytes, 0);
}

fn blob(db: &Connection, n: i64) -> Vec<u8> {
    db.query_row(
        "SELECT ciphertext FROM pages ORDER BY id LIMIT 1 OFFSET ?1",
        [n],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn aead_rejects_blob_swaps_across_pages_objects_bindings_and_numeric_metadata() {
    let r = Rig::new();
    let alice = id("alpha", "u", 1);
    let bob = id("beta", "u", 1);
    r.store.bind(a(&alice, 1)).unwrap();
    r.store.bind(a(&bob, 1)).unwrap();
    put(&r.store, &alice, "root", PageKey::Tail, "original", 1);
    put(
        &r.store,
        &alice,
        "root",
        PageKey::Before(20),
        "other page",
        1,
    );
    put(&r.store, &alice, "item", PageKey::Tail, "other narrator", 1);
    put(&r.store, &bob, "root", PageKey::Tail, "other identity", 1);
    let raw = Connection::open(r.file()).unwrap();
    let original = blob(&raw, 0);
    for offset in [1, 2, 3] {
        let replacement = blob(&raw, offset);
        raw.execute(
            "UPDATE pages SET ciphertext=?1 WHERE id=(SELECT min(id) FROM pages)",
            [replacement],
        )
        .unwrap();
        assert_eq!(
            read(&r.store, &alice, "root", PageKey::Tail, 1),
            Err(StoreError::Integrity)
        );
    }
    raw.execute(
        "UPDATE pages SET ciphertext=?1 WHERE id=(SELECT min(id) FROM pages)",
        [original],
    )
    .unwrap();
    assert!(read(&r.store, &alice, "root", PageKey::Tail, 1)
        .unwrap()
        .is_some());
    raw.execute("UPDATE pages SET schedule=(SELECT schedule FROM pages ORDER BY id DESC LIMIT 1) WHERE id=(SELECT min(id) FROM pages)",[]).unwrap();
    assert_eq!(
        read(&r.store, &alice, "root", PageKey::Tail, 1),
        Err(StoreError::Integrity)
    );
    assert!(read(&r.store, &bob, "root", PageKey::Tail, 1)
        .unwrap()
        .is_some());
    let ciphertext: Vec<u8> = raw
        .query_row(
            "SELECT control FROM scopes ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    raw.execute(
        "UPDATE scopes SET control=?1 WHERE rowid=(SELECT min(rowid) FROM scopes)",
        [ciphertext],
    )
    .unwrap();
    assert_eq!(
        read(&r.store, &alice, "root", PageKey::Tail, 1),
        Err(StoreError::Integrity)
    );
}

fn assert_clean(path: &Path, markers: &[&str]) {
    let bytes = fs::read(path).unwrap();
    for marker in markers {
        let little: Vec<u8> = marker.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let big: Vec<u8> = marker.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for pattern in [marker.as_bytes(), little.as_slice(), big.as_slice()] {
            assert!(
                !bytes.windows(pattern.len()).any(|w| w == pattern),
                "fixture material appeared in {}",
                path.display()
            );
        }
    }
}

#[test]
fn main_wal_indexes_temp_and_database_backup_receive_no_private_plaintext() {
    let r = Rig::new();
    let markers = [
        "SERVER_6db75_47286",
        "USER_86cc9_9de98",
        "NARRATOR_3a3c9_4723a",
        "BODY_782b9482627778a6fa922",
        "CURSOR_bfe815a53c",
        "SOURCE_68ddc3ec3",
    ];
    let who = id(markers[0], markers[1], 77);
    r.store.bind(a(&who, 10)).unwrap();
    let mut page = WindowPage::sample(markers[2], PageKey::Before(98765432), markers[3]);
    page.cursor = Some(Cursor {
        parent_last_message_id: Some(markers[4].into()),
        child_anchors: vec![],
    });
    page.rows[0].id = markers[5].into();
    page.version = 37;
    let permit = begin(&r.store, &who, markers[2], 10);
    r.store
        .write(a(&who, 10), &permit, &PageKey::Before(98765432), &page)
        .unwrap();
    let readback = read(&r.store, &who, markers[2], PageKey::Before(98765432), 10)
        .unwrap()
        .unwrap();
    assert_eq!(readback, serde_json::to_value(&page).unwrap());
    let backup = r.dir.path().join("backup.sqlite");
    {
        let db = r.store.db.lock().unwrap();
        let mode: i64 = db
            .query_row("PRAGMA temp_store", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, 2);
        db.execute_batch(
            "CREATE TEMP TABLE test_sort AS SELECT ciphertext FROM pages ORDER BY ciphertext;",
        )
        .unwrap();
        db.execute("VACUUM main INTO ?1", [backup.to_str().unwrap()])
            .unwrap();
        // This is the real live WAL, not a fixture or a manually encrypted file.
        let live_wal = r.dir.path().join("native.sqlite-wal");
        assert!(fs::metadata(&live_wal).unwrap().len() > 32);
        assert_clean(&live_wal, &markers);
        db.execute_batch("PRAGMA wal_checkpoint(FULL);").unwrap();
    }
    assert!(fs::metadata(r.file()).unwrap().len() > 4096);
    assert!(fs::metadata(&backup).unwrap().len() > 4096);
    for entry in fs::read_dir(r.dir.path()).unwrap() {
        assert_clean(&entry.unwrap().path(), &markers);
    }
    let backed = Store::open(&backup, r.keys.clone(), Limits::default()).unwrap();
    assert_eq!(
        read(&backed, &who, markers[2], PageKey::Before(98765432), 10).unwrap(),
        Some(readback)
    );
    r.store.logout(a(&who, 11)).unwrap();
    assert_eq!(
        read(&backed, &who, markers[2], PageKey::Before(98765432), 11),
        Err(StoreError::MissingKey)
    );
}

#[test]
fn physical_database_ceiling_rejects_growth_and_preserves_committed_windows() {
    let r = Rig::new();
    let who = id("volume01", "user01", 1);
    r.store.bind(a(&who, 1)).unwrap();
    put(&r.store, &who, "n1", PageKey::Tail, "durable", 1);
    {
        let db = r.store.db.lock().unwrap();
        let size: u32 = db.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
        let ceiling: u32 = db
            .query_row("PRAGMA max_page_count", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ceiling, (782u32 * 1024 * 1024).div_ceil(size));
        let checkpoint: u32 = db
            .query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))
            .unwrap();
        assert_eq!(checkpoint, (1024 * 1024 / size).max(1));
        let journal: i64 = db
            .query_row("PRAGMA journal_size_limit", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal, 8 * 1024 * 1024);
        // Real SQLITE_FULL, with no huge buffers or user-data files.
        let small = Limits {
            global_bytes: 0,
            ..Limits::default()
        };
        db::physical_limits(&db, small).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let error = db
            .execute("UPDATE pages SET ciphertext=zeroblob(36*1024*1024)", [])
            .unwrap_err();
        assert!(
            matches!(error,rusqlite::Error::SqliteFailure(code,_) if code.code==rusqlite::ErrorCode::DiskFull)
        );
        let _ = db.execute_batch("ROLLBACK");
    }
    assert!(read(&r.store, &who, "n1", PageKey::Tail, 2)
        .unwrap()
        .unwrap()
        .to_string()
        .contains("durable"));
}

// Deterministic keys exist only in this child-process test; no key file or CLI credential.
struct ProcessVault;
impl KeyProvider for ProcessVault {
    fn load(&self, id: &KeyId) -> std::result::Result<Option<CacheKey>, KeyError> {
        let bytes: [u8; 32] = match id {
            KeyId::Catalog => [19; 32],
            KeyId::Binding(binding) => Sha256::digest(binding).into(),
        };
        Ok(Some(CacheKey::from_bytes(bytes)))
    }
    fn create(&self, _: &KeyId, _: &CacheKey) -> std::result::Result<(), KeyError> {
        Err(KeyError::AlreadyExists)
    }
    fn remove(&self, _: &KeyId) -> std::result::Result<(), KeyError> {
        Ok(())
    }
}

thread_local! { static CRASH: Cell<bool> = const {Cell::new(false)}; }
pub(super) fn after_page_insert() {
    if CRASH.with(Cell::get) {
        std::process::exit(73);
    }
}
const CHILD_PATH: &str = "NF_PRIVATE_STORE_TEST_CRASH_PATH";

#[test]
fn process_crash_child() {
    let Some(path) = std::env::var_os(CHILD_PATH) else {
        return;
    };
    let store = Store::open(
        PathBuf::from(path),
        Arc::new(ProcessVault),
        Limits::default(),
    )
    .unwrap();
    let who = id("restart01", "user01", 1);
    let permit = begin(&store, &who, "n1", 11);
    store
        .db
        .lock()
        .unwrap()
        .execute_batch("PRAGMA cache_size=8; PRAGMA cache_spill=ON;")
        .unwrap();
    let mut next = WindowPage::sample("n1", PageKey::Tail, &"uncommitted-window".repeat(65536));
    next.version = 71;
    next.cursor = Some(Cursor {
        parent_last_message_id: Some("uncommitted-cursor".into()),
        child_anchors: vec![],
    });
    CRASH.with(|c| c.set(true));
    let _ = store.write(a(&who, 11), &permit, &PageKey::Tail, &next);
    panic!("test did not reach the transaction crash point");
}

#[test]
fn process_exit_during_replace_recovers_whole_page_cursor_and_version() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("restart.sqlite");
    let who = id("restart01", "user01", 1);
    let b = id("restart02", "user01", 1);
    let prior = {
        let store = Store::open(&file, Arc::new(ProcessVault), Limits::default()).unwrap();
        store.bind(a(&who, 10)).unwrap();
        store.bind(a(&b, 10)).unwrap();
        let mut prior = WindowPage::sample("n1", PageKey::Tail, "committed-window");
        prior.version = 70;
        prior.cursor = Some(Cursor {
            parent_last_message_id: Some("committed-cursor".into()),
            child_anchors: vec![],
        });
        let p = begin(&store, &who, "n1", 10);
        store
            .write(a(&who, 10), &p, &PageKey::Tail, &prior)
            .unwrap();
        put(&store, &b, "n1", PageKey::Tail, "committed-other-nf", 10);
        serde_json::to_value(prior).unwrap()
    };
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store::tests::process_crash_child",
            "--test-threads=1",
        ])
        .env(CHILD_PATH, &file)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let wal = dir.path().join("restart.sqlite-wal");
    assert!(fs::metadata(&wal).unwrap().len() > 32);
    let store = Store::open(&file, Arc::new(ProcessVault), Limits::default()).unwrap();
    assert_eq!(
        read(&store, &who, "n1", PageKey::Tail, 11).unwrap(),
        Some(prior)
    );
    assert!(read(&store, &b, "n1", PageKey::Tail, 11)
        .unwrap()
        .unwrap()
        .to_string()
        .contains("committed-other-nf"));
}
