//! Fixed, native-only WinCred targets. The caller owns the current identity lease.
//! The vault is not a sandbox against programs running as the same Windows user.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    ERROR_NOT_FOUND, WAIT_ABANDONED, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Credentials::*;
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use zeroize::{Zeroize, Zeroizing};

const MAX: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;
const LOGIN_TAG: &[u8; 4] = b"NFL1";
const KEY_LEN: usize = 32;
// Keep hosted targets unchanged: engine tiers share one vault, product modes do not.
#[cfg(not(feature = "standalone"))]
const VAULT_NAMESPACE: &str = "NarraFork.Connector";
#[cfg(feature = "standalone")]
const VAULT_NAMESPACE: &str = "NarraFork.Connector.Standalone";
#[cfg(not(feature = "standalone"))]
const PROXY_KEY_TARGET: &str = "NarraFork.Connector/v1/settings/proxy-key\0";
#[cfg(feature = "standalone")]
const PROXY_KEY_TARGET: &str = "NarraFork.Connector.Standalone/v1/settings/proxy-key\0";

#[derive(Clone, Copy)]
enum Slot {
    Session,
    Login,
    CacheKey,
    ProxyKey,
}

impl Slot {
    fn target(self, profile: &str) -> Vec<u16> {
        let name = match self {
            Self::Session => "session",
            Self::Login => "login",
            Self::CacheKey => "cache-key",
            Self::ProxyKey => return PROXY_KEY_TARGET.encode_utf16().collect(),
        };
        format!("{VAULT_NAMESPACE}/v1/{profile}/{name}\0")
            .encode_utf16()
            .collect()
    }
}

fn check_profile(profile: &str) -> io::Result<()> {
    if profile.len() == 32
        && profile
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid local profile",
        ))
    }
}

// Cross-session as well as cross-process: CRED_PERSIST_LOCAL_MACHINE is not session-local.
struct ProfileLock(OwnedHandle);

impl ProfileLock {
    fn acquire(profile: &str) -> io::Result<Self> {
        check_profile(profile)?;
        Self::acquire_named(profile)
    }

    fn acquire_named(purpose: &str) -> io::Result<Self> {
        let name: Vec<_> = format!(r"Global\{VAULT_NAMESPACE}.Vault.v1.{purpose}")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let raw = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 5000) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(handle)),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            WAIT_TIMEOUT => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "credential store busy",
            )),
            _ => Err(io::Error::other("credential lock not acquired")),
        }
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0.as_raw_handle());
        }
    }
}

fn bad_blob() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid credential blob")
}
struct CredBlock(*mut CREDENTIALW);

impl Drop for CredBlock {
    fn drop(&mut self) {
        // CredReadW owns one allocation. Scrub its blob before releasing it.
        let item = unsafe { &*self.0 };
        let len = item.CredentialBlobSize as usize;
        if !item.CredentialBlob.is_null() && len <= MAX {
            unsafe { std::slice::from_raw_parts_mut(item.CredentialBlob, len) }.zeroize();
        }
        unsafe {
            CredFree(self.0.cast());
        }
    }
}

fn load(profile: &str, slot: Slot) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    let target = slot.target(profile);
    let mut p = null_mut();
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut p) } == 0 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
            Ok(None)
        } else {
            Err(e)
        };
    }
    if p.is_null() {
        return Err(bad_blob());
    }
    let block = CredBlock(p);
    let item = unsafe { &*block.0 };
    let len = item.CredentialBlobSize as usize;
    if item.Type != CRED_TYPE_GENERIC
        || item.Persist != CRED_PERSIST_LOCAL_MACHINE
        || item.CredentialBlob.is_null()
        || !(1..=MAX).contains(&len)
    {
        return Err(bad_blob());
    }
    let bytes = unsafe { std::slice::from_raw_parts(item.CredentialBlob, len) };
    Ok(Some(Zeroizing::new(bytes.to_vec())))
}

fn store(profile: &str, slot: Slot, bytes: &[u8]) -> io::Result<()> {
    if !(1..=MAX).contains(&bytes.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "credential exceeds native limits or is empty",
        ));
    }
    let mut target = slot.target(profile);
    // CredWriteW declares the blob pointer mutable but takes this structure as input.
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: bytes.len() as u32,
        CredentialBlob: bytes.as_ptr().cast_mut(),
        ..Default::default()
    };
    if unsafe { CredWriteW(&cred, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if load(profile, slot)?.as_deref().map(Vec::as_slice) != Some(bytes) {
        return Err(io::Error::other("credential write not confirmed"));
    }
    Ok(())
}

fn erase(profile: &str, slot: Slot) -> io::Result<()> {
    let target = slot.target(profile);
    if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(ERROR_NOT_FOUND as i32) {
            return Err(e);
        }
    }
    if load(profile, slot)?.is_some() {
        return Err(io::Error::other("credential removal not confirmed"));
    }
    Ok(())
}

pub fn read_session(profile: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    let _guard = ProfileLock::acquire(profile)?;
    load(profile, Slot::Session)
}
pub fn write_session(profile: &str, token: &[u8]) -> io::Result<()> {
    let _guard = ProfileLock::acquire(profile)?;
    store(profile, Slot::Session, token)
}
pub fn forget_session(profile: &str) -> io::Result<()> {
    let _guard = ProfileLock::acquire(profile)?;
    erase(profile, Slot::Session)
}

/// Subtractive WebView revocation must not delete a newer or independent native session.
pub fn forget_session_matching(profile: &str, digest: &[u8; 32]) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    let _guard = ProfileLock::acquire(profile)?;
    if let Some(token) = load(profile, Slot::Session)? {
        let actual: [u8; 32] = Sha256::digest(token.as_slice()).into();
        if &actual == digest {
            erase(profile, Slot::Session)?;
        }
    }
    Ok(())
}

fn encode_login(user: &str, password: &str) -> io::Result<Zeroizing<Vec<u8>>> {
    let len = user.len().saturating_add(password.len()).saturating_add(6);
    if len > MAX
        || user.is_empty()
        || password.is_empty()
        || user.contains('\0')
        || password.contains('\0')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "credentials empty or too large for native store",
        ));
    }
    // Both strings belong inside the protected blob, not WinCred metadata.
    let mut bytes = Zeroizing::new(Vec::with_capacity(len));
    bytes.extend_from_slice(LOGIN_TAG);
    bytes.extend_from_slice(&(user.len() as u16).to_le_bytes());
    bytes.extend_from_slice(user.as_bytes());
    bytes.extend_from_slice(password.as_bytes());
    Ok(bytes)
}

pub(super) type Login = (Zeroizing<String>, Zeroizing<String>);
fn decode_login(input: &[u8]) -> io::Result<Login> {
    if input.len() < 8 || input.len() > MAX || !input.starts_with(LOGIN_TAG) {
        return Err(bad_blob());
    }
    let split = 6 + u16::from_le_bytes([input[4], input[5]]) as usize;
    if split <= 6 || split >= input.len() || input[6..].contains(&0) {
        return Err(bad_blob());
    }
    let user = std::str::from_utf8(&input[6..split]).map_err(|_| bad_blob())?;
    let password = std::str::from_utf8(&input[split..]).map_err(|_| bad_blob())?;
    Ok((
        Zeroizing::new(user.to_owned()),
        Zeroizing::new(password.to_owned()),
    ))
}

pub fn read_login(profile: &str) -> io::Result<Option<Login>> {
    let _guard = ProfileLock::acquire(profile)?;
    load(profile, Slot::Login)?
        .map(|bytes| decode_login(&bytes))
        .transpose()
}
pub fn write_login(profile: &str, username: &str, password: &str, consent: bool) -> io::Result<()> {
    if !consent {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "remembering login was not requested",
        ));
    }
    let _guard = ProfileLock::acquire(profile)?;
    store(profile, Slot::Login, &encode_login(username, password)?)
}
pub fn forget_login(profile: &str) -> io::Result<()> {
    let _guard = ProfileLock::acquire(profile)?;
    erase(profile, Slot::Login)
}

/// Save only a freshly verified native session. A complete login and its session are
/// written and read back under one cross-process profile lock; callers may publish
/// credentials_saved only after this returns. None preserves an existing login.
pub fn save_verified(
    profile: &str,
    token: &[u8],
    login: Option<(&str, &str, bool)>,
) -> io::Result<bool> {
    let _guard = ProfileLock::acquire(profile)?;
    commit_verified(&mut NativeVault(profile), token, login)
}

trait VerifiedVault {
    fn read(&mut self, slot: Slot) -> io::Result<Option<Zeroizing<Vec<u8>>>>;
    fn write(&mut self, slot: Slot, value: Option<&[u8]>) -> io::Result<()>;
}
struct NativeVault<'a>(&'a str);
impl VerifiedVault for NativeVault<'_> {
    fn read(&mut self, slot: Slot) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        load(self.0, slot)
    }
    fn write(&mut self, slot: Slot, value: Option<&[u8]>) -> io::Result<()> {
        match value {
            Some(value) => store(self.0, slot, value),
            None => erase(self.0, slot),
        }
    }
}
fn commit_verified(
    vault: &mut impl VerifiedVault,
    token: &[u8],
    login: Option<(&str, &str, bool)>,
) -> io::Result<bool> {
    if token.is_empty() || token.len() > MAX || !token.iter().all(u8::is_ascii_graphic) {
        return Err(bad_blob());
    }
    // Validate before writing either slot. Never persist a username alone.
    let wanted_login = login
        .filter(|(_, _, consent)| *consent)
        .map(|(user, password, _)| encode_login(user, password))
        .transpose()?;
    let previous_session = vault.read(Slot::Session)?;
    let previous_login = vault.read(Slot::Login)?;
    // A corrupt old pair is not silently relabeled as saved credentials.
    if let Some(old) = &previous_login {
        decode_login(old)?;
    }
    let desired_login = if login.is_some() {
        wanted_login.as_deref().map(Vec::as_slice)
    } else {
        previous_login.as_deref().map(Vec::as_slice)
    };
    let result = (|| {
        vault.write(Slot::Session, Some(token))?;
        if login.is_some() {
            vault.write(Slot::Login, desired_login)?;
        }
        if vault.read(Slot::Session)?.as_deref().map(Vec::as_slice) != Some(token)
            || vault.read(Slot::Login)?.as_deref().map(Vec::as_slice) != desired_login
        {
            return Err(io::Error::other("verified credentials were not confirmed"));
        }
        Ok(desired_login.is_some())
    })();
    if result.is_err() {
        // WinCred has no multi-target transaction. Roll back both slots while still
        // holding the lock; failed rollback remains an error, never a saved fact.
        let _ = vault.write(
            Slot::Session,
            previous_session.as_deref().map(Vec::as_slice),
        );
        let _ = vault.write(Slot::Login, previous_login.as_deref().map(Vec::as_slice));
    }
    result
}

fn random_bytes(len: usize) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(vec![0; len]);
    if unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            len as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    } < 0
    {
        return Err(io::Error::other("native random generator failed"));
    }
    Ok(bytes)
}
pub fn cache_key(profile: &str) -> io::Result<Zeroizing<Vec<u8>>> {
    let _guard = ProfileLock::acquire(profile)?;
    key(profile, Slot::CacheKey)
}

pub fn proxy_settings_key() -> io::Result<Zeroizing<Vec<u8>>> {
    let _guard = ProfileLock::acquire_named("proxy-settings")?;
    key("", Slot::ProxyKey)
}

fn key(profile: &str, slot: Slot) -> io::Result<Zeroizing<Vec<u8>>> {
    match load(profile, slot)? {
        Some(key) if key.len() == KEY_LEN => Ok(key),
        Some(_) => Err(bad_blob()), // Never treat a corrupt key as a new cache.
        None => {
            let key = random_bytes(KEY_LEN)?;
            store(profile, slot, &key)?;
            Ok(key)
        }
    }
}

/// Only after durable logout/removal intent; never for close, suspend or disconnect.
/// Try all slots. The host must retain its cleanup tombstone on any error.
pub fn cleanup(profile: &str) -> io::Result<()> {
    let _guard = ProfileLock::acquire(profile)?;
    let mut failure = None;
    for slot in [Slot::Session, Slot::Login, Slot::CacheKey] {
        if let Err(e) = erase(profile, slot) {
            failure.get_or_insert(e);
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_canonical_local_profile_ids() {
        assert!(check_profile("1234567890abcdef1234567890abcdef").is_ok());
        for s in [
            "",
            "0123",
            "ABCDEF1234567890abcdef1234567890",
            "https://example.org/",
            "0000000000000000000000000000000/",
            "0000000000000000000000000000000\0",
        ] {
            assert!(check_profile(s).is_err());
        }
    }
    #[test]
    fn login_is_atomic_framed_utf8_and_memory_only_until_saved() {
        let blob = encode_login("a|b", "p\n\u{e9}").unwrap();
        let (name, pass) = decode_login(&blob).unwrap();
        assert!(name.as_str() == "a|b" && pass.as_str() == "p\n\u{e9}");
        assert!(decode_login(&blob[..6]).is_err());
        assert!(decode_login(b"NFL1\xff\xffbad").is_err());
        assert!(encode_login("u", &"x".repeat(MAX)).is_err());
        assert!(
            write_login("not-a-profile", "u", "p", false)
                .unwrap_err()
                .kind()
                == io::ErrorKind::PermissionDenied
        );
    }
    #[derive(Default)]
    struct MemoryVault {
        session: Option<Zeroizing<Vec<u8>>>,
        login: Option<Zeroizing<Vec<u8>>>,
        writes: usize,
        fail_write: Option<usize>,
        corrupt_confirmation: bool,
    }
    impl VerifiedVault for MemoryVault {
        fn read(&mut self, slot: Slot) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
            if self.corrupt_confirmation && self.writes == 2 && matches!(slot, Slot::Session) {
                return Ok(Some(Zeroizing::new(b"nfs_wrong_confirmation".to_vec())));
            }
            let value = match slot {
                Slot::Session => &self.session,
                Slot::Login => &self.login,
                _ => unreachable!(),
            };
            Ok(value.as_ref().map(|v| Zeroizing::new(v.to_vec())))
        }
        fn write(&mut self, slot: Slot, value: Option<&[u8]>) -> io::Result<()> {
            self.writes += 1;
            if self.fail_write == Some(self.writes) {
                return Err(io::Error::other("fixture write failure"));
            }
            let target = match slot {
                Slot::Session => &mut self.session,
                Slot::Login => &mut self.login,
                _ => unreachable!(),
            };
            *target = value.map(|v| Zeroizing::new(v.to_vec()));
            Ok(())
        }
    }
    #[test]
    fn verified_pair_and_session_are_confirmed_together_without_reading_windows_vault() {
        let mut vault = MemoryVault::default();
        assert_eq!(
            commit_verified(&mut vault, b"nfs_fixture", Some(("user", "password", true))).unwrap(),
            true
        );
        let (user, password) = decode_login(vault.login.as_ref().unwrap()).unwrap();
        assert_eq!(user.as_str(), "user");
        assert_eq!(password.as_str(), "password");
        assert_eq!(vault.session.as_ref().unwrap().as_slice(), b"nfs_fixture");
        assert_eq!(
            commit_verified(&mut vault, b"nfs_web_session", None).unwrap(),
            true
        );
        assert!(vault.login.is_some()); // candidate cannot synthesize or discard the password pair
        assert_eq!(
            commit_verified(
                &mut vault,
                b"nfs_no_save",
                Some(("user", "password", false))
            )
            .unwrap(),
            false
        );
        assert!(vault.login.is_none());
    }
    #[test]
    fn partial_write_or_failed_readback_never_reports_saved_and_rolls_back_both_slots() {
        for readback in [false, true] {
            let old_login = encode_login("old-user", "old-password").unwrap();
            let mut vault = MemoryVault {
                session: Some(Zeroizing::new(b"nfs_old".to_vec())),
                login: Some(old_login.clone()),
                fail_write: (!readback).then_some(2),
                corrupt_confirmation: readback,
                ..Default::default()
            };
            assert!(
                commit_verified(
                    &mut vault,
                    b"nfs_new",
                    Some(("new-user", "new-password", true))
                )
                .is_err()
            );
            assert_eq!(vault.session.as_ref().unwrap().as_slice(), b"nfs_old");
            assert_eq!(
                vault.login.as_ref().unwrap().as_slice(),
                old_login.as_slice()
            );
        }
    }
    #[test]
    fn partial_or_malformed_saved_credentials_never_start_a_verified_commit() {
        let mut vault = MemoryVault::default();
        assert!(commit_verified(&mut vault, b"nfs_fixture", Some(("user", "", true))).is_err());
        assert_eq!(vault.writes, 0);
        vault.login = Some(Zeroizing::new(b"legacy-password-only".to_vec()));
        assert!(commit_verified(&mut vault, b"nfs_fixture", None).is_err());
        assert_eq!(vault.writes, 0);
    }

    struct TestProfile(String);
    impl TestProfile {
        fn new() -> Self {
            use std::fmt::Write;
            let mut id = String::new();
            for b in random_bytes(16).unwrap().iter() {
                write!(id, "{b:02x}").unwrap();
            }
            Self(id)
        }
    }
    impl Drop for TestProfile {
        fn drop(&mut self) {
            let _ = cleanup(&self.0);
        }
    }
    #[test]
    #[ignore = "writes synthetic random-profile credentials to the current Windows user vault"]
    fn live_vault_isolated_partition_consent_and_verified_cleanup() {
        let a = TestProfile::new();
        let b = TestProfile::new();
        assert!(read_login(&a.0).unwrap().is_none());
        assert!(write_login(&a.0, "fixture", "fixture-password", false).is_err());
        assert!(read_login(&a.0).unwrap().is_none());
        write_login(&a.0, "fixture", "fixture-password", true).unwrap();
        let (user, password) = read_login(&a.0).unwrap().unwrap();
        assert!(user.as_str() == "fixture" && password.as_str() == "fixture-password");
        write_session(&b.0, b"second").unwrap();
        write_session(&a.0, b"first").unwrap();
        let keys = std::thread::scope(|s| {
            let t = s.spawn(|| cache_key(&a.0).unwrap());
            (cache_key(&a.0).unwrap(), t.join().unwrap())
        });
        assert!(keys.0.len() == 32 && keys.0 == keys.1);
        assert!(keys.0 != cache_key(&b.0).unwrap());
        forget_login(&a.0).unwrap();
        assert!(read_login(&a.0).unwrap().is_none() && read_session(&a.0).unwrap().is_some());
        cleanup(&a.0).unwrap();
        cleanup(&a.0).unwrap();
        assert!(load(&a.0, Slot::CacheKey).unwrap().is_none());
        assert!(read_session(&a.0).unwrap().is_none());
        assert!(read_session(&b.0).unwrap().unwrap().as_slice() == b"second");
        forget_session(&b.0).unwrap();
    }
}
