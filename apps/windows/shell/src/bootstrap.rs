//! First-install code delivery. Only the two built-in public origins can deliver code;
//! neither renderer URLs, filenames nor service credentials participate in the request.
//! This module never starts the downloaded program and never changes the current version.
//!
//! Protocol: NarraFork/NarraFork's `narrafork-updates/update-index-v1.json`, or the
//! official server's `/api/v3/products/narrafork/mirror/{index,availability,assets}`.
//! SHA-256 and SHA-512 protect integrity; HTTPS is the upstream trust anchor, not a
//! detached publisher signature. The supervisor owns the subsequent activation.
#[path = "bootstrap/http.rs"]
mod http;
#[path = "bootstrap/metadata.rs"]
mod metadata;
#[cfg(test)]
mod tests;

use metadata::version_cmp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const RECEIPT: &str = "installation.json";
const PARTIAL_PREFIX: &str = ".nf-bootstrap-";
const CHUNK_BYTES: usize = 64 * 1024;
const MAX_BINARY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_RECEIPT_BYTES: u64 = 8 * 1024;
/// A conservative protocol floor, not a claim that every earlier NarraFork is broken.
/// v0.9.16 is the release whose home isolation and full-asset protocol were inspected.
pub const MINIMUM_VERSION: &str = "0.9.16";

/// Share the release protocol ordering with cold-start recovery; do not guess a downgrade by path.
pub(crate) fn compare_versions(left: &str, right: &str) -> Option<std::cmp::Ordering> {
    version_cmp(left, right)
}

/// Contains only bounded public artifact facts. No signed redirect URL or local path.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstalledRelease {
    pub schema_version: u32,
    pub version: String,
    pub platform: String,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
    pub sha512: String,
    pub source: String,
    pub prerelease: bool,
}

/// Download and atomically publish an immutable release directory. `runtime` and
/// `downloads` are absolute host-owned directories on the same volume (the product
/// profile layout provides this). All failure paths leave the current runtime alone.
/// A cancelled/interrupted attempt is removed; a process crash is recovered under
/// the exclusive download lease on the next attempt. Partial files are never resumed
/// against potentially changed metadata. Progress excludes public metadata bytes;
/// reaching the total is not installation success until this function returns Ok.
pub fn install(
    runtime: &Path,
    downloads: &Path,
    source: &str,
    cancel: &AtomicBool,
    progress: impl Fn(u64, Option<u64>),
) -> Result<PathBuf, &'static str> {
    if !matches!(source, "github" | "official") {
        return Err("bootstrapInvalidSource");
    }
    check_cancel(cancel)?;
    let platform = platform()?;
    checked_dir(runtime, true)?;
    checked_dir(downloads, true)?;
    let versions = runtime.join("versions");
    checked_dir(&versions, true)?;
    let _lease = download_lease(downloads)?;
    clean_interrupted(downloads)?;
    progress(0, None);

    let deadline = Instant::now() + Duration::from_secs(30 * 60);
    let client = http::Client::new(cancel, deadline)?;
    let selection = metadata::resolve(&client, source, platform)?;
    let details = selection.details;
    let target = versions.join(format!(
        "{}-{}-{}",
        details.version,
        details.platform,
        &details.sha256[..16]
    ));
    check_cancel(cancel)?;
    progress(0, Some(details.size));
    if fs::symlink_metadata(&target).is_ok() {
        return existing(&target, &details, cancel).map(|binary| {
            progress(details.size, Some(details.size));
            binary
        });
    }

    // Selection has already frozen version/name/size/digests and, for the official
    // source, verified that the mirror actually has the full executable.
    let mut response = client.get(&selection.url, selection.origin)?;
    response.expect_length(details.size)?;
    let mut staged = Staged::new(downloads)?;
    let partial = staged.path.join("payload.part");
    let mut file = OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .open(&partial)
        .map_err(|_| "bootstrapStorageFailed")?;
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; CHUNK_BYTES];
    loop {
        check_cancel(cancel)?;
        let read = response.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        bytes = bytes
            .checked_add(read as u64)
            .ok_or("bootstrapSizeMismatch")?;
        if bytes > details.size || bytes > MAX_BINARY_BYTES {
            return Err("bootstrapSizeMismatch");
        }
        file.write_all(&buffer[..read])
            .map_err(|_| "bootstrapStorageFailed")?;
        sha256.update(&buffer[..read]);
        sha512.update(&buffer[..read]);
        progress(bytes, Some(details.size));
    }
    check_cancel(cancel)?;
    if bytes != details.size {
        return Err("bootstrapSizeMismatch");
    }
    compare_hashes(&details, &sha256.finalize(), &sha512.finalize())?;
    verify_pe(&mut file, &details.platform, details.size)?;
    file.sync_all().map_err(|_| "bootstrapStorageFailed")?;
    drop(file);
    // Both names are fixed locally, never interpreted from Content-Disposition.
    fs::rename(&partial, staged.path.join(&details.filename))
        .map_err(|_| "bootstrapStorageFailed")?;
    write_receipt(&staged.path, &details)?;
    check_cancel(cancel)?;
    checked_dir(&versions, false)?;
    checked_dir(&staged.path, false)?;
    // Move the whole completed directory on the same volume. Do not overwrite an
    // existing version (which may be the supervisor's still-running executable).
    if fs::symlink_metadata(&target).is_ok() {
        return Err("bootstrapInstalledConflict");
    }
    fs::rename(&staged.path, &target).map_err(|_| "bootstrapPublishFailed")?;
    staged.published = true;
    // Commit is the cancellation linearization point: after rename, success is
    // returned even if the caller concurrently requests cancellation.
    Ok(target.join(details.filename))
}

/// Public facts about an already-published artifact; does not establish integrity.
/// The caller should use `installed` before starting it, not trust this JSON alone.
pub fn receipt(binary: &Path) -> Result<InstalledRelease, &'static str> {
    let directory = binary.parent().ok_or("bootstrapInvalidReceipt")?;
    let details = read_receipt(directory)?;
    if binary.file_name().and_then(|name| name.to_str()) != Some(&details.filename) {
        return Err("bootstrapInvalidReceipt");
    }
    Ok(details)
}

/// Recover a verified local installation without a network request. It is safe to
/// use after a crash between publication and the supervisor persisting its pointer.
/// A corrupt highest compatible version is an error, never a silent downgrade.
pub fn installed(runtime: &Path) -> Result<Option<PathBuf>, &'static str> {
    if !runtime.is_absolute() {
        return Err("bootstrapUnsafePath");
    }
    let versions = runtime.join("versions");
    match fs::symlink_metadata(&versions) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("bootstrapStorageFailed"),
        Ok(_) => checked_dir(&versions, false)?,
    }
    let platform = platform()?;
    let mut candidates = Vec::new();
    for (count, entry) in fs::read_dir(&versions)
        .map_err(|_| "bootstrapStorageFailed")?
        .enumerate()
    {
        if count >= 256 {
            return Err("bootstrapStorageFailed");
        }
        let entry = entry.map_err(|_| "bootstrapStorageFailed")?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let separator = format!("-{platform}-");
        let Some((version, digest)) = name.rsplit_once(&separator) else {
            continue;
        };
        if digest.len() != 16
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !version_cmp(version, MINIMUM_VERSION).is_some_and(|order| !order.is_lt())
        {
            continue;
        }
        let path = entry.path();
        // A directory in our exact namespace with damaged metadata is not absence:
        // do not silently choose an older release or redownload over a live one.
        let details = read_receipt(&path)?;
        if details.platform != platform
            || details.version != version
            || directory_name(&details) != name
        {
            return Err("bootstrapInstalledConflict");
        }
        candidates.push((path, details));
    }
    candidates.sort_by(|left, right| {
        // Keep the same stable-first preference as the network selector.
        left.1.prerelease.cmp(&right.1.prerelease).then_with(|| {
            version_cmp(&right.1.version, &left.1.version).unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    let Some((directory, details)) = candidates.first() else {
        return Ok(None);
    };
    existing(directory, details, &AtomicBool::new(false)).map(Some)
}

fn directory_name(details: &InstalledRelease) -> String {
    format!(
        "{}-{}-{}",
        details.version,
        details.platform,
        &details.sha256[..16]
    )
}

fn existing(
    directory: &Path,
    expected: &InstalledRelease,
    cancel: &AtomicBool,
) -> Result<PathBuf, &'static str> {
    checked_dir(directory, false)?;
    let found = read_receipt(directory)?;
    if found.version != expected.version
        || found.platform != expected.platform
        || found.filename != expected.filename
        || found.size != expected.size
        || found.sha256 != expected.sha256
        || found.sha512 != expected.sha512
        || found.prerelease != expected.prerelease
    {
        return Err("bootstrapInstalledConflict");
    }
    let path = directory.join(&found.filename);
    let metadata = fs::symlink_metadata(&path).map_err(|_| "bootstrapStorageFailed")?;
    if !metadata.is_file() || reparse(&metadata) || metadata.len() != found.size {
        return Err("bootstrapInstalledConflict");
    }
    let mut file = File::open(&path).map_err(|_| "bootstrapStorageFailed")?;
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut buffer = [0u8; CHUNK_BYTES];
    let mut bytes = 0u64;
    loop {
        check_cancel(cancel)?;
        let read = file
            .read(&mut buffer)
            .map_err(|_| "bootstrapStorageFailed")?;
        if read == 0 {
            break;
        }
        bytes = bytes
            .checked_add(read as u64)
            .ok_or("bootstrapSizeMismatch")?;
        if bytes > found.size {
            return Err("bootstrapSizeMismatch");
        }
        sha256.update(&buffer[..read]);
        sha512.update(&buffer[..read]);
    }
    if bytes != found.size {
        return Err("bootstrapSizeMismatch");
    }
    compare_hashes(&found, &sha256.finalize(), &sha512.finalize())?;
    verify_pe(&mut file, &found.platform, found.size)?;
    Ok(path)
}

fn compare_hashes(
    details: &InstalledRelease,
    sha256: &[u8],
    sha512: &[u8],
) -> Result<(), &'static str> {
    let expected256 = metadata::decode_hex(&details.sha256).ok_or("bootstrapInvalidMetadata")?;
    let expected512 = metadata::decode_sha512(&details.sha512).ok_or("bootstrapInvalidMetadata")?;
    if expected256.as_slice() != sha256 || expected512.as_slice() != sha512 {
        return Err("bootstrapChecksumMismatch");
    }
    Ok(())
}

fn verify_pe(file: &mut File, platform: &str, size: u64) -> Result<(), &'static str> {
    let invalid = "bootstrapArchitectureMismatch";
    let mut dos = [0u8; 64];
    file.seek(SeekFrom::Start(0)).map_err(|_| invalid)?;
    file.read_exact(&mut dos).map_err(|_| invalid)?;
    if &dos[..2] != b"MZ" {
        return Err(invalid);
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap()) as u64;
    if offset < 64 || offset > 1024 * 1024 || offset + 24 + 112 > size {
        return Err(invalid);
    }
    file.seek(SeekFrom::Start(offset)).map_err(|_| invalid)?;
    let mut header = [0u8; 24 + 112];
    file.read_exact(&mut header).map_err(|_| invalid)?;
    let machine = u16::from_le_bytes([header[4], header[5]]);
    let expected_machine = match platform {
        "win-x64-baseline" => 0x8664,
        "win-arm64" => 0xaa64,
        _ => return Err(invalid),
    };
    let optional_size = u16::from_le_bytes([header[20], header[21]]) as u64;
    let flags = u16::from_le_bytes([header[22], header[23]]);
    let subsystem = u16::from_le_bytes([header[24 + 68], header[24 + 69]]);
    if &header[..4] != b"PE\0\0"
        || machine != expected_machine
        || optional_size < 112
        || offset + 24 + optional_size > size
        || flags & 0x2 == 0
        || flags & 0x2000 != 0
        || header[24..26] != [0x0b, 0x02] // PE32+, not a 32-bit shim.
        || !matches!(subsystem, 2 | 3)
    {
        return Err(invalid);
    }
    Ok(())
}

fn write_receipt(directory: &Path, details: &InstalledRelease) -> Result<(), &'static str> {
    let bytes = serde_json::to_vec(details).map_err(|_| "bootstrapInvalidReceipt")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(RECEIPT))
        .map_err(|_| "bootstrapStorageFailed")?;
    file.write_all(&bytes)
        .map_err(|_| "bootstrapStorageFailed")?;
    file.sync_all().map_err(|_| "bootstrapStorageFailed")
}

fn read_receipt(directory: &Path) -> Result<InstalledRelease, &'static str> {
    checked_dir(directory, false)?;
    let path = directory.join(RECEIPT);
    let metadata = fs::symlink_metadata(&path).map_err(|_| "bootstrapInvalidReceipt")?;
    if !metadata.is_file() || reparse(&metadata) || metadata.len() > MAX_RECEIPT_BYTES {
        return Err("bootstrapInvalidReceipt");
    }
    let mut bytes = Vec::new();
    File::open(&path)
        .map_err(|_| "bootstrapInvalidReceipt")?
        .take(MAX_RECEIPT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "bootstrapInvalidReceipt")?;
    if bytes.len() as u64 > MAX_RECEIPT_BYTES {
        return Err("bootstrapInvalidReceipt");
    }
    let details: InstalledRelease =
        serde_json::from_slice(&bytes).map_err(|_| "bootstrapInvalidReceipt")?;
    metadata::validate_details(&details).map_err(|_| "bootstrapInvalidReceipt")?;
    Ok(details)
}

fn checked_dir(path: &Path, create: bool) -> Result<(), &'static str> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err("bootstrapUnsafePath");
    }
    // Reject junctions as well as ordinary symlinks, including parent components.
    // Do this before create_dir_all, so a pre-existing link is never used to create
    // directories outside the host-owned profile.
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.is_dir() && !reparse(&metadata) => {}
            Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err("bootstrapUnsafePath"),
        }
    }
    if create {
        fs::create_dir_all(path).map_err(|_| "bootstrapStorageFailed")?;
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| "bootstrapStorageFailed")?;
    if !metadata.is_dir() || reparse(&metadata) {
        return Err("bootstrapUnsafePath");
    }
    Ok(())
}

fn reparse(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn download_lease(downloads: &Path) -> Result<File, &'static str> {
    let path = downloads.join(".nf-bootstrap.lock");
    if let Ok(metadata) = fs::symlink_metadata(&path)
        && (!metadata.is_file() || reparse(&metadata))
    {
        return Err("bootstrapUnsafePath");
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let file = options.open(path).map_err(|_| "bootstrapBusy")?;
    file.try_lock().map_err(|_| "bootstrapBusy")?;
    Ok(file) // Persistent empty lock file; an OS lease, not a stale PID marker.
}

struct Staged {
    path: PathBuf,
    published: bool,
}
impl Staged {
    fn new(downloads: &Path) -> Result<Self, &'static str> {
        let path = downloads.join(format!("{PARTIAL_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&path).map_err(|_| "bootstrapStorageFailed")?;
        Ok(Self {
            path,
            published: false,
        })
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        if !self.published {
            // The directory is exclusively ours. remove_dir_all does not follow
            // symlinks; the next lease also handles a failed cleanup/crash.
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn clean_interrupted(downloads: &Path) -> Result<(), &'static str> {
    for (count, entry) in fs::read_dir(downloads)
        .map_err(|_| "bootstrapStorageFailed")?
        .enumerate()
    {
        if count >= 1024 {
            return Err("bootstrapStorageFailed");
        }
        let entry = entry.map_err(|_| "bootstrapStorageFailed")?;
        let name = entry.file_name();
        let Some(suffix) = name
            .to_str()
            .and_then(|name| name.strip_prefix(PARTIAL_PREFIX))
        else {
            continue;
        };
        if suffix.len() != 32
            || !suffix
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path()).map_err(|_| "bootstrapStorageFailed")?;
        if !metadata.is_dir() || reparse(&metadata) {
            return Err("bootstrapUnsafePath");
        }
        fs::remove_dir_all(entry.path()).map_err(|_| "bootstrapStorageFailed")?;
    }
    Ok(())
}

pub(super) fn check_cancel(cancel: &AtomicBool) -> Result<(), &'static str> {
    if cancel.load(Ordering::Acquire) {
        Err("bootstrapCancelled")
    } else {
        Ok(())
    }
}

/// Use the native Windows machine, not the emulated shell's process architecture.
/// Baseline x64 is deliberately selected even on AVX2-capable processors.
pub fn platform() -> Result<&'static str, &'static str> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GetNativeSystemInfo, SYSTEM_INFO};
        let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        unsafe { GetNativeSystemInfo(&mut info) };
        match unsafe { info.Anonymous.Anonymous.wProcessorArchitecture } {
            9 => Ok("win-x64-baseline"),
            12 => Ok("win-arm64"),
            _ => Err("bootstrapUnsupportedArchitecture"),
        }
    }
    #[cfg(not(windows))]
    {
        Err("bootstrapUnsupportedArchitecture")
    }
}
