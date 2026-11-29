use super::*;
use connector_sync::{
    store::{Access, DeviceState, StoreError},
    AccessClass, HttpWindow, PageKey, ReaderBlock, ReaderStatus, Session,
};
use serde_json::json;
use std::process::Command;

const A: &str = "11111111111111111111111111111111";
const B: &str = "22222222222222222222222222222222";
const USER: &str = "synthetic-user-without-a-disk-identifier";
const KEK: &[u8; 32] = &[0xa7; 32];
const TEXT: &str = "synthetic cold start body that must not occur on disk";
const NARRATOR: &str = "synthetic-private-object";

fn who(id: &str, epoch: u64) -> Identity {
    Identity::new(id, USER, epoch).unwrap()
}
fn dir(root: &Path, id: &str, epoch: u64) -> PathBuf {
    scope_paths(&root.join(READER), id, epoch).unwrap().0
}
fn open_at(root: &Path, who: &Identity) -> Store {
    open(root, who, KEK, Limits::default()).unwrap()
}
fn access(who: &Identity, time: i64) -> Access<'_> {
    Access::new(who, time, DeviceState::Unlocked)
}
fn absent(path: &Path, marks: &[&[u8]]) {
    for e in fs::read_dir(path).unwrap() {
        let bytes = fs::read(e.unwrap().path()).unwrap();
        for mark in marks {
            assert!(
                !bytes.windows(mark.len()).any(|s| s == *mark),
                "found a plaintext marker"
            );
        }
    }
}

fn provider(dir: &Path, identity: &Identity, create: bool) -> WrappedKeys {
    let wrap = Wrapping::new(identity, KEK).unwrap();
    let db = key_database(dir, &wrap, create).unwrap();
    WrappedKeys {
        db: Mutex::new(db),
        wrap,
        dir: dir.to_owned(),
        _owner: take_lock(&dir.join(OWNER), create).unwrap(),
    }
}

#[test]
fn insert_only_slots_do_not_resurrect_or_accept_transplanted_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let identity = who(A, 7);
    let base = tmp.path().join(READER);
    mkdir(&base).unwrap();
    let path = base.join("private");
    mkdir(&path).unwrap();
    let slot_id = KeyId::Binding([0x91; 32]);
    let other = KeyId::Binding([0x92; 32]);
    let key = CacheKey::generate().unwrap();
    let replacement = CacheKey::generate().unwrap();
    let p = provider(&path, &identity, true);
    let catalog = p.load(&KeyId::Catalog).unwrap().unwrap();
    assert_ne!(catalog.as_bytes(), KEK);
    assert!(p.load(&slot_id).unwrap().is_none());
    p.create(&slot_id, &key).unwrap();
    assert_eq!(
        p.create(&slot_id, &replacement),
        Err(KeyError::AlreadyExists)
    );
    p.create(&other, &replacement).unwrap();
    assert_eq!(
        p.load(&slot_id).unwrap().unwrap().as_bytes(),
        key.as_bytes()
    );
    drop(p);
    absent(
        &path,
        &[
            KEK,
            key.as_bytes(),
            replacement.as_bytes(),
            catalog.as_bytes(),
            USER.as_bytes(),
        ],
    );

    let p = provider(&path, &identity, false);
    assert_eq!(
        p.load(&KeyId::Catalog).unwrap().unwrap().as_bytes(),
        catalog.as_bytes()
    );
    assert_eq!(
        p.load(&slot_id).unwrap().unwrap().as_bytes(),
        key.as_bytes()
    );
    let stored: [u8; 72] =
        p.db.lock()
            .unwrap()
            .query_row(
                "SELECT sealed FROM slots WHERE slot=?",
                [slot(&slot_id)],
                |r| r.get(0),
            )
            .unwrap();
    assert!(p.wrap.unseal(&slot(&other), &stored).is_err());
    assert!(p.wrap.unseal(&slot(&KeyId::Catalog), &stored).is_err());
    for wrong in [
        who(B, 7),
        who(A, 8),
        Identity::new(A, "different-user", 7).unwrap(),
    ] {
        assert!(Wrapping::new(&wrong, KEK)
            .unwrap()
            .unseal(&slot(&slot_id), &stored)
            .is_err());
    }
    // Never classify a corrupt record as AlreadyExists or erase it on the caller's behalf.
    p.db.lock()
        .unwrap()
        .execute(
            "UPDATE slots SET sealed=? WHERE slot=?",
            params![&stored[..], slot(&other)],
        )
        .unwrap();
    assert!(matches!(p.load(&other), Err(KeyError::Unavailable)));
    assert_eq!(p.create(&other, &replacement), Err(KeyError::Unavailable));
    assert_eq!(p.remove(&other), Err(KeyError::Unavailable));
    p.remove(&slot_id).unwrap();
    p.remove(&slot_id).unwrap();
    assert!(p.load(&slot_id).unwrap().is_none());
    drop(p);
    assert!(key_database(&path, &Wrapping::new(&identity, KEK).unwrap(), false).is_err());
}

fn save_page_and_crash(root: &Path) -> ! {
    let identity = who(A, 1);
    let db = open_at(root, &identity);
    let mut s = Session::with_store(identity.clone(), db, 10).unwrap();
    // Synthetic native ACL only; production must not infer this class from UI or JSON.
    let pane = s.open(NARRATOR, AccessClass::OwnedOrdinary, 10).unwrap();
    let ticket = s.begin_read(&pane, PageKey::Tail, 10).unwrap();
    let body = serde_json::to_vec(&json!({"messageVersion":7,"minSeq":5,"maxSeq":5,"hasPrev":false,"hasNext":false,
        "messages":[{"id":"m5","seq":5,"narratorId":NARRATOR,"role":"user","contentJson":[{"type":"text","text":TEXT}]}]})).unwrap();
    s.finish_read(&ticket, HttpWindow::ok(&body, None), 11)
        .unwrap();
    verify(root, &identity, KEK).unwrap();
    assert!(verify(root, &identity, &[0xbb; 32]).is_err());
    assert!(clear_epoch(root, A, 1).is_err());
    // Bypass destructors: preserve the WAL/SHM exactly as a terminated writer left them.
    // The parent can then scan *every* file, including OS-locked regions on Windows.
    std::process::exit(74)
}

const CHILD: &str = "NF_SERVICE_KEY_STORE_SYNTHETIC_COLD_START";

#[test]
fn cold_reader_child() {
    let Some(root) = std::env::var_os(CHILD) else {
        return;
    };
    if std::env::var_os("NF_KEY_STORE_TEST_WRITER").is_some() {
        save_page_and_crash(Path::new(&root));
    }
    let identity = who(A, 1);
    let db = open_at(Path::new(&root), &identity);
    let mut s = Session::with_store(identity, db, 12).unwrap();
    let pane = s.open(NARRATOR, AccessClass::OwnedOrdinary, 12).unwrap();
    s.disconnect();
    let view = s.view(&pane, PageKey::Tail, 12, false).unwrap();
    assert_eq!(view.status, ReaderStatus::Offline);
    assert_eq!(view.confirmed_at, Some(11));
    assert!(matches!(view.rows[0].blocks.first(), Some(ReaderBlock::Text{text}) if text == TEXT));
}

#[test]
fn process_restart_uses_existing_random_keys_without_writing_plaintext() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(!has_store(tmp.path(), A, 1).unwrap());
    let writer = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "key_store::tests::cold_reader_child",
            "--test-threads=1",
        ])
        .env(CHILD, tmp.path())
        .env("NF_KEY_STORE_TEST_WRITER", "1")
        .output()
        .unwrap();
    assert_eq!(
        writer.status.code(),
        Some(74),
        "{} {}",
        String::from_utf8_lossy(&writer.stdout),
        String::from_utf8_lossy(&writer.stderr)
    );
    assert!(has_store(tmp.path(), A, 1).unwrap());
    let path = dir(tmp.path(), A, 1);
    assert!(fs::metadata(path.join("history.sqlite-wal")).unwrap().len() > 32);
    absent(
        &path,
        &[TEXT.as_bytes(), NARRATOR.as_bytes(), USER.as_bytes(), KEK],
    );
    let before = [
        fs::read(path.join(KEYS)).unwrap(),
        fs::read(path.join(DATA)).unwrap(),
    ];
    let wrong = Identity::new(A, "other-user", 1).unwrap();
    assert!(open(tmp.path(), &wrong, KEK, Limits::default()).is_err());
    assert!(open(tmp.path(), &who(A, 1), &[0x87; 32], Limits::default()).is_err());
    assert_eq!(
        before,
        [
            fs::read(path.join(KEYS)).unwrap(),
            fs::read(path.join(DATA)).unwrap()
        ]
    );
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "key_store::tests::cold_reader_child",
            "--test-threads=1",
        ])
        .env(CHILD, tmp.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "cold reader failed: {} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
    absent(
        &path,
        &[TEXT.as_bytes(), NARRATOR.as_bytes(), USER.as_bytes(), KEK],
    );
}

#[test]
fn logout_destroys_only_the_target_slot_and_file_cleanup_is_scoped() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a = who(A, 1);
    let b = who(B, 1);
    let db_b = open(root, &b, &[0x45; 32], Limits::default()).unwrap();
    db_b.bind(access(&b, 1)).unwrap();
    let db_a = open_at(root, &a);
    db_a.bind(access(&a, 1)).unwrap();
    db_a.logout(access(&a, 2)).unwrap();
    drop(db_a);
    let keys = database(&dir(root, A, 1).join(KEYS), false).unwrap();
    let slots: i64 = keys
        .query_row("SELECT count(*) FROM slots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(slots, 1);
    drop(keys);
    let reopened = open_at(root, &a);
    assert_eq!(reopened.bind(access(&a, 3)), Err(StoreError::StaleIdentity));
    drop(reopened);
    let a2 = who(A, 2);
    drop(open(root, &a2, &[0xd1; 32], Limits::default()).unwrap());
    clear_epoch(root, A, 1).unwrap();
    assert!(!has_store(root, A, 1).unwrap());
    assert!(has_store(root, A, 2).unwrap());
    clear(root, A).unwrap();
    clear(root, A).unwrap();
    assert!(!has_store(root, A, 2).unwrap());
    db_b.bind(access(&b, 5)).unwrap();
    verify(root, &b, &[0x45; 32]).unwrap();
}

#[test]
fn empty_foreign_missing_and_corrupt_files_are_not_reinitialized() {
    for name in [KEYS, DATA] {
        let tmp = tempfile::tempdir().unwrap();
        let identity = who(A, 1);
        let store = open_at(tmp.path(), &identity);
        store.bind(access(&identity, 1)).unwrap();
        drop(store);
        let dir = dir(tmp.path(), A, 1);
        let target = dir.join(name);
        let sibling = dir.join(if name == KEYS { DATA } else { KEYS });
        let good = fs::read(&target).unwrap();
        let other = fs::read(&sibling).unwrap();
        for bytes in [&[][..], &[0x2a; 1024][..]] {
            fs::write(&target, bytes).unwrap();
            assert!(open(tmp.path(), &identity, KEK, Limits::default()).is_err());
            assert_eq!(fs::read(&target).unwrap(), bytes);
            assert_eq!(fs::read(&sibling).unwrap(), other);
        }
        fs::remove_file(&target).unwrap();
        assert!(open(tmp.path(), &identity, KEK, Limits::default()).is_err());
        assert!(!target.exists());
        let foreign = Connection::open(&target).unwrap();
        foreign.execute_batch("CREATE TABLE foreign_data(value TEXT); INSERT INTO foreign_data VALUES('do not replace'); PRAGMA user_version=1;").unwrap();
        drop(foreign);
        let previous = fs::read(&target).unwrap();
        assert!(open(tmp.path(), &identity, KEK, Limits::default()).is_err());
        assert_eq!(fs::read(&target).unwrap(), previous);
        fs::write(&target, good).unwrap();
        open_at(tmp.path(), &identity)
            .bind(access(&identity, 2))
            .unwrap();
    }
}

#[test]
fn active_binding_missing_from_key_table_is_not_reseeded_on_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let a = who(A, 1);
    let db = open_at(tmp.path(), &a);
    db.bind(access(&a, 1)).unwrap();
    drop(db);
    let path = dir(tmp.path(), A, 1).join(KEYS);
    let vault = database(&path, true).unwrap();
    assert_eq!(
        vault
            .execute("DELETE FROM slots WHERE slot!=x'00'", [])
            .unwrap(),
        1
    );
    drop(vault);
    let db = open_at(tmp.path(), &a);
    assert_eq!(db.bind(access(&a, 2)), Err(StoreError::MissingKey));
    drop(db);
    assert_eq!(
        database(&path, false)
            .unwrap()
            .query_row("SELECT count(*) FROM slots", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn policy_shares_disk_high_water_and_directory_reservations_are_enforced() {
    let tmp = tempfile::tempdir().unwrap();
    let l = Limits {
        per_identity_bytes: 8000,
        global_bytes: 256 * 4000 + 8,
        retention_secs: 112,
        lease_secs: 20,
    };
    let want = Limits {
        per_identity_bytes: 4000,
        global_bytes: 4000,
        retention_secs: 112,
        lease_secs: 20,
    };
    assert_eq!(partition(l), want);
    let limits = Limits {
        per_identity_bytes: u64::MAX,
        global_bytes: u64::MAX,
        retention_secs: u64::MAX,
        lease_secs: u64::MAX,
    };
    assert!(partition(limits).global_bytes * SHARES <= Limits::default().global_bytes);
    let a = who(A, 1);
    let s = open(tmp.path(), &a, KEK, l).unwrap();
    s.bind(access(&a, 1)).unwrap();
    assert_eq!(s.effective_limits(access(&a, 1)).unwrap(), want);
    // Simulate oversized disk contents already present. Subsequent Store transactions fail
    // closed, including reads; explicit cleanup remains available without touching another NF.
    let side = open_file(
        &dir(tmp.path(), A, 1).join("history.sqlite-journal"),
        true,
        true,
    )
    .unwrap();
    side.set_len(DISK_HIGH_WATER + 1).unwrap();
    drop(side);
    assert!(s.effective_limits(access(&a, 2)).is_err());
    drop(s);
    assert!(open(tmp.path(), &a, KEK, l).is_err());
    clear_epoch(tmp.path(), A, 1).unwrap();
    let base = tmp.path().join(READER);
    for i in 0..SHARES {
        mkdir(&base.join(format!("{i:032x}-1"))).unwrap();
    }
    assert!(matches!(open(tmp.path(), &a, KEK, l), Err(e) if e == QUOTA));
    assert!(!dir(tmp.path(), A, 1).exists());
}

#[test]
fn partial_staging_traversal_and_unknown_files_cannot_damage_a_neighbor() {
    let tmp = tempfile::tempdir().unwrap();
    let a = who(A, 1);
    assert!(open(tmp.path(), &a, &[0; 31], Limits::default()).is_err());
    assert!(clear(tmp.path(), "../not-an-id").is_err());
    assert!(has_store(tmp.path(), A, 0).is_err());
    assert!(clear_epoch(&tmp.path().join("child/.."), A, 1).is_err());
    let b = open(tmp.path(), &who(B, 1), &[0x5e; 32], Limits::default()).unwrap();
    let (dest, staging) = scope_paths(&tmp.path().join(READER), A, 1).unwrap();
    mkdir(&staging).unwrap();
    fs::write(staging.join(KEYS), []).unwrap();
    assert!(open(tmp.path(), &a, KEK, Limits::default()).is_err());
    assert!(!dest.exists());
    assert_eq!(fs::metadata(staging.join(KEYS)).unwrap().len(), 0);
    clear_epoch(tmp.path(), A, 1).unwrap();
    drop(open_at(tmp.path(), &a));
    fs::write(dest.join("foreign"), b"unowned content").unwrap();
    assert!(clear(tmp.path(), A).is_err());
    assert_eq!(fs::read(dest.join("foreign")).unwrap(), b"unowned content");
    assert!(dest.join(KEYS).exists());
    b.bind(access(&who(B, 1), 4)).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn a_link_in_the_scope_or_its_wal_path_never_reads_or_deletes_the_target() {
    #[cfg(unix)]
    use std::os::unix::fs::{symlink as link_file, symlink as link_dir};
    #[cfg(windows)]
    use std::os::windows::fs::{symlink_dir as link_dir, symlink_file as link_file};
    let tmp = tempfile::tempdir().unwrap();
    let neighbor = tempfile::tempdir().unwrap();
    let a = who(A, 1);
    let path = dir(tmp.path(), A, 1);
    drop(open_at(tmp.path(), &a));
    let marker = neighbor.path().join("untouched");
    fs::write(&marker, b"keep me").unwrap();
    let wal = path.join("history.sqlite-wal");
    let linked = link_file(&marker, &wal);
    // Unprivileged Windows installs may forbid *creating* any symlink in the first place.
    #[cfg(windows)]
    if linked
        .as_ref()
        .is_err_and(|e| e.raw_os_error() == Some(1314))
    {
        return;
    }
    linked.unwrap();
    assert!(open(tmp.path(), &a, KEK, Limits::default()).is_err());
    assert!(clear_epoch(tmp.path(), A, 1).is_err());
    assert_eq!(fs::read(&marker).unwrap(), b"keep me");
    fs::remove_file(&wal).unwrap();
    clear_epoch(tmp.path(), A, 1).unwrap();
    link_dir(neighbor.path(), &path).unwrap();
    assert!(has_store(tmp.path(), A, 1).is_err());
    assert!(clear(tmp.path(), A).is_err());
    assert_eq!(fs::read(&marker).unwrap(), b"keep me");
}
