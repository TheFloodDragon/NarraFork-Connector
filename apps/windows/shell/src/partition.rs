//! The UDF and its crash journal are owned by this host, never by the renderer.
use crate::{StartupCheck, StartupFailure, StartupReason, StartupStage};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
        FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    },
};

type R<T> = Result<T, &'static str>;
const BLOCKED: &str = "profileCleanupPending";
const REPARSE: u32 = 0x400;

pub fn valid_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn invalid_directory(check: StartupCheck) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, check)
}

fn real_dir_io(path: &Path, create: bool) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_attributes() & REPARSE != 0 => {
            Err(invalid_directory(StartupCheck::ReparsePoint))
        }
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => Err(invalid_directory(StartupCheck::NotDirectory)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !create {
                return Ok(false);
            }
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            if real_dir_io(path, false)? {
                Ok(true)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "profile directory disappeared",
                ))
            }
        }
        Err(error) => Err(error),
    }
}

fn real_dir(path: &Path, create: bool) -> R<bool> {
    real_dir_io(path, create).map_err(|_| BLOCKED)
}

pub(crate) fn ensure_private_directory(path: &Path) -> R<()> {
    directory_chain(path, true)
}

fn directory_failure(stage: StartupStage, error: io::Error) -> StartupFailure {
    let reason = match error.kind() {
        io::ErrorKind::PermissionDenied => StartupReason::PermissionDenied,
        io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory => {
            StartupReason::UnsafeConfiguration
        }
        _ => StartupReason::Unavailable,
    };
    let failure = StartupFailure::capture(stage, reason, &error);
    if let Some(check) = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<StartupCheck>())
    {
        failure.with_check(*check)
    } else {
        match error.kind() {
            io::ErrorKind::NotADirectory => failure.with_check(StartupCheck::NotDirectory),
            io::ErrorKind::InvalidInput => failure.with_check(StartupCheck::InvalidComponent),
            _ => failure,
        }
    }
}

#[cfg(feature = "standalone")]
/// Startup preserves the actual Win32 error; runtime callers retain their stable protocol code.
pub(crate) fn prepare_private_directory(path: &Path) -> Result<(), StartupFailure> {
    directory_chain_io(path, true)
        .map_err(|error| directory_failure(StartupStage::ProfileRoot, error))
}

#[cfg(feature = "standalone")]
pub(crate) fn check_private_directory(path: &Path) -> Result<(), StartupFailure> {
    directory_chain_io(path, false)
        .map_err(|error| directory_failure(StartupStage::ProfileRoot, error))
}

fn directory_chain(path: &Path, create: bool) -> R<()> {
    directory_chain_io(path, create).map_err(|_| BLOCKED)
}

fn directory_chain_io(path: &Path, create: bool) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(invalid_directory(StartupCheck::RelativePath));
    }
    let mut at = PathBuf::new();
    for c in path.components() {
        use std::path::Component::*;
        match c {
            Normal(x) => {
                at.push(x);
                if !real_dir_io(&at, create)? {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "profile directory is absent",
                    ));
                }
            }
            Prefix(_) | RootDir => at.push(c),
            ParentDir => return Err(invalid_directory(StartupCheck::ParentTraversal)),
            _ => return Err(invalid_directory(StartupCheck::InvalidComponent)),
        }
    }
    Ok(())
}

fn plain_file_or_absent(path: &Path) -> R<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.file_attributes() & REPARSE == 0 => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(BLOCKED),
    }
}

// Only used to distinguish an unreported browser during the small asynchronous
// environment-creation window across an OS reboot. Unsupported NT class => keep pending.
fn boot_id() -> Option<[u8; 16]> {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            class: u32,
            out: *mut std::ffi::c_void,
            len: u32,
            written: *mut u32,
        ) -> i32;
    }
    #[repr(C, align(8))]
    struct BootInfo([u8; 32]);
    let mut out = BootInfo([0; 32]);
    let mut written = 0;
    let status =
        unsafe { NtQuerySystemInformation(90, out.0.as_mut_ptr().cast(), 32, &mut written) };
    let id: [u8; 16] = out.0[..16].try_into().ok()?;
    (status >= 0 && written >= 16 && id != [0; 16]).then_some(id)
}

fn process_stamp(pid: u32) -> R<Option<i64>> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return if io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32)
        {
            Ok(None)
        } else {
            Err(BLOCKED)
        };
    }
    let mut c = FILETIME::default();
    let mut e = FILETIME::default();
    let mut k = FILETIME::default();
    let mut u = FILETIME::default();
    let ok = unsafe { GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u) };
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    unsafe { CloseHandle(handle) };
    match (ok, wait) {
        (_, WAIT_OBJECT_0) => Ok(None),
        (v, WAIT_TIMEOUT) if v != 0 => {
            i64::try_from(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
                .map(Some)
                .map_err(|_| BLOCKED)
        }
        _ => Err(BLOCKED),
    }
}

pub struct Partitions {
    root: PathBuf,
    manager_dir: &'static str,
    db: Mutex<Connection>,
    _exclusive: File,
}

fn host_lock_failure(error: io::Error) -> StartupFailure {
    let reason = match error.raw_os_error() {
        Some(code)
            if code == ERROR_SHARING_VIOLATION as i32 || code == ERROR_LOCK_VIOLATION as i32 =>
        {
            StartupReason::AlreadyRunning
        }
        _ if error.kind() == io::ErrorKind::PermissionDenied => StartupReason::PermissionDenied,
        _ => StartupReason::Unavailable,
    };
    StartupFailure::capture(StartupStage::Profiles, reason, &error)
}

impl Partitions {
    pub fn open(root: &Path) -> std::result::Result<Self, StartupFailure> {
        Self::open_with_manager_dir(root, "manager")
    }

    pub fn open_with_manager_dir(
        root: &Path,
        manager_dir: &'static str,
    ) -> std::result::Result<Self, StartupFailure> {
        if !matches!(manager_dir, "manager" | "webview") {
            return Err(StartupFailure::local(StartupStage::Profiles, BLOCKED));
        }
        directory_chain_io(root, true)
            .map_err(|error| directory_failure(StartupStage::Profiles, error))?;
        let lock = root.join("host.lock");
        plain_file_or_absent(&lock)?;
        let exclusive = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(lock)
            .map_err(host_lock_failure)?;
        for name in ["profiles", "retired", manager_dir, "core"] {
            real_dir_io(&root.join(name), true)
                .map_err(|error| directory_failure(StartupStage::Profiles, error))?;
        }
        let journal = root.join("partition-journal.sqlite3");
        for s in [
            "partition-journal.sqlite3",
            "partition-journal.sqlite3-journal",
            "partition-journal.sqlite3-wal",
            "partition-journal.sqlite3-shm",
        ] {
            plain_file_or_absent(&root.join(s))?;
        }
        let db = Connection::open(journal).map_err(|_| BLOCKED)?;
        db.execute_batch("PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; CREATE TABLE IF NOT EXISTS claims(profile TEXT PRIMARY KEY, server TEXT NOT NULL) STRICT; CREATE TABLE IF NOT EXISTS leases(ticket TEXT PRIMARY KEY, profile TEXT NOT NULL REFERENCES claims(profile), boot BLOB, pid INTEGER, stamp INTEGER) STRICT;").map_err(|_|BLOCKED)?;
        Ok(Self {
            root: root.into(),
            manager_dir,
            db: Mutex::new(db),
            _exclusive: exclusive,
        })
    }
    pub fn manager(&self) -> PathBuf {
        self.root.join(self.manager_dir)
    }

    /// Durable opening marker BEFORE any asynchronous COM creation can run.
    pub fn prepare(&self, server: &str, profile: &str, ticket: &str) -> R<PathBuf> {
        if ![server, profile, ticket].iter().all(|v| valid_id(v)) {
            return Err(BLOCKED);
        }
        let path = self.root.join("profiles").join(profile);
        directory_chain(path.parent().ok_or(BLOCKED)?, false)?;
        directory_chain(&self.root.join("retired"), false)?;
        if real_dir(&self.root.join("retired").join(profile), false)? {
            return Err(BLOCKED);
        }
        let mut db = self.db.lock().map_err(|_| BLOCKED)?;
        let tx = db.transaction().map_err(|_| BLOCKED)?;
        let claimed = tx
            .query_row(
                "SELECT server FROM claims WHERE profile=?1",
                [profile],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|_| BLOCKED)?;
        match claimed {
            Some(owner) if owner == server => (),
            None if !real_dir(&path, false)? => {
                tx.execute("INSERT INTO claims VALUES(?1,?2)", params![profile, server])
                    .map_err(|_| BLOCKED)?;
            }
            _ => return Err(BLOCKED),
        }
        let boot = boot_id();
        tx.execute(
            "INSERT INTO leases(ticket,profile,boot) VALUES(?1,?2,?3)",
            params![ticket, profile, boot.as_ref().map(|v| v.as_slice())],
        )
        .map_err(|_| BLOCKED)?;
        tx.commit().map_err(|_| BLOCKED)?;
        real_dir(&path, true)?;
        Ok(path)
    }
    pub fn started(&self, ticket: &str, pid: u32) -> R<()> {
        let now = process_stamp(pid)?.ok_or(BLOCKED)?;
        let db = self.db.lock().map_err(|_| BLOCKED)?;
        let n=db.execute("UPDATE leases SET pid=?2,stamp=?3 WHERE ticket=?1 AND (pid IS NULL OR (pid=?2 AND stamp=?3))",params![ticket,pid,now]).map_err(|_|BLOCKED)?;
        if n == 1 { Ok(()) } else { Err(BLOCKED) }
    }
    /// Called only for a proved process exit, or when COM was never invoked.
    pub fn finished(&self, ticket: &str) -> R<()> {
        self.db
            .lock()
            .map_err(|_| BLOCKED)?
            .execute("DELETE FROM leases WHERE ticket=?1", [ticket])
            .map_err(|_| BLOCKED)?;
        Ok(())
    }
    pub fn erase(&self, server: &str, profile: &str) -> R<()> {
        if !valid_id(server) || !valid_id(profile) {
            return Err(BLOCKED);
        }
        let mut db = self.db.lock().map_err(|_| BLOCKED)?;
        let tx = db.transaction().map_err(|_| BLOCKED)?;
        let live = self.root.join("profiles").join(profile);
        let retired = self.root.join("retired").join(profile);
        for p in [&live, &retired] {
            directory_chain(p.parent().ok_or(BLOCKED)?, false)?;
        }
        let exists = real_dir(&live, false)?;
        let moved = real_dir(&retired, false)?;
        let owner = tx
            .query_row(
                "SELECT server FROM claims WHERE profile=?1",
                [profile],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|_| BLOCKED)?;
        match owner {
            None if !exists && !moved => return Ok(()),
            Some(s) if s == server => (),
            _ => return Err(BLOCKED),
        }
        let boot = boot_id();
        let mut q = tx
            .prepare("SELECT boot,pid,stamp FROM leases WHERE profile=?1")
            .map_err(|_| BLOCKED)?;
        let tickets = q
            .query_map([profile], |r| {
                Ok((
                    r.get::<_, Option<Vec<u8>>>(0)?,
                    r.get::<_, Option<u32>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })
            .map_err(|_| BLOCKED)?;
        for t in tickets {
            let (old, pid, stamp) = t.map_err(|_| BLOCKED)?;
            if let (Some(a), Some(b)) = (old, boot) {
                if a.len() == 16 && a != b {
                    continue;
                }
            }
            if let (Some(p), Some(s)) = (pid, stamp) {
                if p != 0 && s > 0 && process_stamp(p)? != Some(s) {
                    continue;
                }
            }
            return Err(BLOCKED);
        }
        drop(q);
        if exists && moved {
            return Err(BLOCKED);
        }
        if exists {
            fs::rename(&live, &retired).map_err(|_| BLOCKED)?;
        }
        if real_dir(&retired, false)? {
            // Rust's Windows remove_dir_all uses handle-relative, no-follow traversal.
            fs::remove_dir_all(&retired).map_err(|_| BLOCKED)?;
        }
        if real_dir(&live, false)? || real_dir(&retired, false)? {
            return Err(BLOCKED);
        }
        tx.execute("DELETE FROM leases WHERE profile=?1", [profile])
            .map_err(|_| BLOCKED)?;
        tx.execute(
            "DELETE FROM claims WHERE profile=?1 AND server=?2",
            params![profile, server],
        )
        .map_err(|_| BLOCKED)?;
        tx.commit().map_err(|_| BLOCKED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_windows_lock_conflicts_are_existing_instances() {
        for code in [ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION] {
            let failure = host_lock_failure(io::Error::from_raw_os_error(code as i32));
            assert!(failure.is_already_running());
            assert!(failure.to_string().contains(&format!("Win32: {code}")));
        }
        for code in [5, 3, 112] {
            let failure = host_lock_failure(io::Error::from_raw_os_error(code));
            assert!(!failure.is_already_running());
            assert!(failure.to_string().contains(&format!("Win32: {code}")));
        }
    }

    #[test]
    fn lock_permission_error_keeps_no_filename_or_exception_text() {
        let failure = host_lock_failure(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "C:\\Users\\private\\profile\\host.lock credential=private",
        ));
        assert_eq!(
            failure,
            StartupFailure::new(StartupStage::Profiles, StartupReason::PermissionDenied),
        );
        assert!(!failure.is_already_running());
        assert!(!failure.to_string().contains("private"));
        assert!(!failure.to_string().contains("host.lock"));
    }
    fn id(c: char) -> String {
        c.to_string().repeat(32)
    }
    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("nf-host-test-{}", uuid::Uuid::new_v4().simple()))
    }
    #[test]
    fn strict_path_components() {
        for x in ["..", "CON", "/a", "ABCDEF", &"A".repeat(32)] {
            assert!(!valid_id(x))
        }
        assert!(valid_id(&id('a')));
    }
    #[test]
    fn erase_checks_real_process_and_leaves_other_profile() {
        let p = dir();
        {
            let store = Partitions::open(&p).unwrap();
            let duplicate = Partitions::open(&p)
                .err()
                .expect("second host must be blocked");
            assert!(duplicate.is_already_running());
            let a = store.prepare(&id('a'), &id('b'), &id('c')).unwrap();
            let b = store.prepare(&id('d'), &id('e'), &id('f')).unwrap();
            fs::write(a.join("dummy"), b"A").unwrap();
            fs::write(b.join("dummy"), b"B").unwrap();
            store.started(&id('c'), std::process::id()).unwrap();
            assert!(store.erase(&id('a'), &id('b')).is_err());
            assert!(store.erase(&id('d'), &id('b')).is_err());
            store.finished(&id('c')).unwrap();
            store.erase(&id('a'), &id('b')).unwrap();
            assert!(!a.exists());
            assert_eq!(fs::read(b.join("dummy")).unwrap(), b"B");
        }
        fs::remove_dir_all(p).unwrap()
    }
    #[test]
    fn crash_preserves_unknown_browser_and_refuses_unclaimed_dir() {
        let p = dir();
        {
            let s = Partitions::open(&p).unwrap();
            s.prepare(&id('a'), &id('b'), &id('c')).unwrap();
        }
        {
            let s = Partitions::open(&p).unwrap();
            assert!(s.erase(&id('a'), &id('b')).is_err());
            let extra = p.join("profiles").join(id('d'));
            fs::create_dir(&extra).unwrap();
            assert!(s.erase(&id('a'), &id('d')).is_err());
            assert!(extra.exists());
        }
        fs::remove_dir_all(p).unwrap()
    }
}
