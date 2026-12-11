//! Cold-start identity and update adoption. An image lease remains held across digest I/O.
use super::config::{Config, read_file, write_file};
use crate::{bootstrap, managed_process::LockedImage, profile::StandalonePaths};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::{
    fs,
    os::windows::fs::FileExt,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_BINARY: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Artifact {
    pub relative: String,
    pub version: String,
    pub sha256: String,
    pub sha512: String,
    pub size: u64,
    pub prerelease: bool,
}
impl Artifact {
    pub fn validate(&self) -> Result<(), String> {
        if self.relative.len() > 1024
            || self.relative.is_empty()
            || self.relative.contains(['\\', ':', '%'])
            || Path::new(&self.relative)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            || !self
                .relative
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b))
            || !Path::new(&self.relative)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            || !valid_version(&self.version)
            || self.size < 200
            || self.size > MAX_BINARY
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || STANDARD
                .decode(&self.sha512)
                .ok()
                .is_none_or(|bytes| bytes.len() != 64)
        {
            return Err("hostedArtifactInvalid".into());
        }
        Ok(())
    }
    pub fn path(&self, paths: &StandalonePaths) -> Result<PathBuf, String> {
        self.validate()?;
        Ok(paths.runtime.join(&self.relative))
    }
}

pub(super) struct Prepared {
    pub image: LockedImage,
    pub artifact: Artifact,
}

pub(super) fn prepare(
    paths: &StandalonePaths,
    config: &Config,
    cancel: &AtomicBool,
) -> Result<Option<Prepared>, String> {
    if let Some(artifact) = &config.artifact {
        if let Some(prepared) = recover_handoff(paths, artifact, cancel)? {
            return Ok(Some(prepared));
        }
        let image = LockedImage::open(&artifact.path(paths)?)?;
        let actual = fingerprint(
            paths,
            &image,
            &artifact.version,
            artifact.prerelease,
            cancel,
        )?;
        if actual.relative != artifact.relative
            || actual.sha256 != artifact.sha256
            || actual.sha512 != artifact.sha512
            || actual.size != artifact.size
        {
            return Err("hostedArtifactChanged".into());
        }
        return Ok(Some(Prepared {
            image,
            artifact: actual,
        }));
    }
    let Some(path) = bootstrap::installed(&paths.runtime).map_err(str::to_owned)? else {
        return Ok(None);
    };
    prepare_install(paths, &path, cancel).map(Some)
}

pub(super) fn prepare_install(
    paths: &StandalonePaths,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<Prepared, String> {
    let image = LockedImage::open(path)?;
    let receipt = bootstrap::receipt(image.path()).map_err(str::to_owned)?;
    let artifact = fingerprint(paths, &image, &receipt.version, receipt.prerelease, cancel)?;
    if artifact.sha256 != receipt.sha256
        || artifact.sha512 != receipt.sha512
        || artifact.size != receipt.size
    {
        return Err("bootstrapChecksumMismatch".into());
    }
    if let Some(recovered) = recover_handoff(paths, &artifact, cancel)? {
        return Ok(recovered);
    }
    Ok(Prepared { image, artifact })
}

pub(super) fn confirm_update(
    paths: &StandalonePaths,
    image: &LockedImage,
    version: &str,
    previous: Option<&Artifact>,
    cancel: &AtomicBool,
) -> Result<Artifact, String> {
    let version = version.split_once('+').map_or(version, |(v, _)| v);
    if !valid_version(version) {
        return Err("hostedArtifactInvalid".into());
    }
    let artifact = fingerprint(
        paths,
        image,
        version,
        version.contains('-') || previous.is_some_and(|p| p.prerelease),
        cancel,
    )?;
    if previous.is_some_and(|p| {
        p.relative == artifact.relative
            && p.version == artifact.version
            && p.sha256 == artifact.sha256
            && p.sha512 == artifact.sha512
            && p.size == artifact.size
    }) {
        return Ok(artifact);
    }
    // The original NarraFork update service has already checked the release. Recheck its placed
    // descriptor while the actual Ready image is held; never accept a guessed executable name.
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Placed {
        version: String,
        file_name: String,
        new_binary_path: Option<PathBuf>,
        update_path: Option<PathBuf>,
        placed: bool,
        sha512: String,
        size_bytes: u64,
    }
    let bytes = read_file(
        &paths.server_home.join("updates/placed-update.json"),
        64 * 1024,
    )?
    .ok_or_else(|| "hostedUpdateIdentityMissing".to_owned())?;
    let placed: Placed =
        serde_json::from_slice(&bytes).map_err(|_| "hostedUpdateIdentityInvalid".to_owned())?;
    let selected = placed
        .new_binary_path
        .as_ref()
        .or(placed.update_path.as_ref())
        .ok_or_else(|| "hostedUpdateIdentityInvalid".to_owned())?;
    let selected =
        fs::canonicalize(selected).map_err(|_| "hostedUpdateIdentityInvalid".to_owned())?;
    if !placed.placed
        || placed.version != artifact.version
        || selected != image.path()
        || image.path().file_name().and_then(|n| n.to_str()) != Some(placed.file_name.as_str())
        || placed.sha512 != artifact.sha512
        || placed.size_bytes != artifact.size
    {
        return Err("hostedUpdateIdentityInvalid".into());
    }
    Ok(artifact)
}

fn fingerprint(
    paths: &StandalonePaths,
    image: &LockedImage,
    version: &str,
    prerelease: bool,
    cancel: &AtomicBool,
) -> Result<Artifact, String> {
    let root =
        fs::canonicalize(&paths.runtime).map_err(|_| "hostedStorageUnavailable".to_owned())?;
    let relative = image
        .path()
        .strip_prefix(root)
        .map_err(|_| "hostedArtifactOutsideRuntime".to_owned())?;
    let mut parts = Vec::new();
    for part in relative.components() {
        let Component::Normal(part) = part else {
            return Err("hostedArtifactOutsideRuntime".into());
        };
        parts.push(
            part.to_str()
                .ok_or_else(|| "hostedArtifactInvalid".to_owned())?,
        );
    }
    // Pinning the file handle prevents writes, deletion and name replacement during all hashing.
    let file = image.file();
    let size = file
        .metadata()
        .map_err(|_| "hostedArtifactUnavailable".to_owned())?
        .len();
    if !(200..=MAX_BINARY).contains(&size) {
        return Err("hostedArtifactInvalid".into());
    }
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("bootstrapCancelled".into());
        }
        let read = file
            .seek_read(&mut buffer, bytes)
            .map_err(|_| "hostedArtifactUnavailable".to_owned())?;
        if read == 0 {
            break;
        }
        bytes = bytes
            .checked_add(read as u64)
            .filter(|n| *n <= size)
            .ok_or_else(|| "hostedArtifactChanged".to_owned())?;
        sha256.update(&buffer[..read]);
        sha512.update(&buffer[..read]);
    }
    if bytes != size {
        return Err("hostedArtifactChanged".into());
    }
    let artifact = Artifact {
        relative: parts.join("/"),
        version: version.to_owned(),
        sha256: sha256
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        sha512: STANDARD.encode(sha512.finalize()),
        size,
        prerelease,
    };
    artifact.validate()?;
    Ok(artifact)
}

fn valid_version(version: &str) -> bool {
    if version.is_empty()
        || version.len() > 128
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return false;
    }
    let core = version.split('-').next().unwrap_or_default();
    let parts: Vec<_> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
}

const HANDOFF_FILE: &str = "handoff.json";

/// Frozen before Ready, including the selected updater digest when it is still available.
/// A missing digest means stop and ask for recovery, never permission to execute the old artifact.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Intent {
    schema_version: u32,
    relative: String,
    version: String,
    sha512: Option<String>,
    size: Option<u64>,
    #[serde(default)]
    nonce: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingUpdate {
    version: String,
    file_name: String,
    new_binary_path: Option<PathBuf>,
    update_path: Option<PathBuf>,
    placed: bool,
    sha512: String,
    size_bytes: u64,
}
impl PendingUpdate {
    fn path(&self) -> Result<PathBuf, String> {
        let path = self
            .new_binary_path
            .as_ref()
            .or(self.update_path.as_ref())
            .ok_or_else(|| "hostedUpdateInterrupted".to_owned())?;
        fs::canonicalize(path).map_err(|_| "hostedUpdateInterrupted".into())
    }
}
impl Intent {
    fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1
            || !valid_version(&self.version)
            || self.relative.is_empty()
            || self.relative.len() > 1024
            || !self
                .relative
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b))
            || Path::new(&self.relative)
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            || !Path::new(&self.relative)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            || self
                .size
                .is_some_and(|size| !(200..=MAX_BINARY).contains(&size))
            || self.nonce.as_ref().is_some_and(|nonce| {
                nonce.is_empty() || nonce.len() > 256 || nonce.chars().any(char::is_control)
            })
            || self.sha512.as_ref().is_some_and(|digest| {
                STANDARD
                    .decode(digest)
                    .ok()
                    .is_none_or(|bytes| bytes.len() != 64)
            })
        {
            return Err("hostedUpdateInterrupted".into());
        }
        Ok(())
    }
    fn satisfied_by(&self, current: &Artifact) -> bool {
        match bootstrap::compare_versions(&current.version, &self.version) {
            Some(std::cmp::Ordering::Greater) => true,
            Some(std::cmp::Ordering::Equal) => {
                current.relative == self.relative
                    || self.sha512.as_deref() == Some(current.sha512.as_str())
                        && self.size == Some(current.size)
            }
            _ => false,
        }
    }
    fn exact_identity(&self, current: &Artifact) -> bool {
        self.version == current.version
            && self.sha512.as_deref() == Some(current.sha512.as_str())
            && self.size == Some(current.size)
    }
    fn store(&self, paths: &StandalonePaths) -> Result<(), String> {
        self.validate()?;
        write_file(
            &paths.runtime.join(HANDOFF_FILE),
            &serde_json::to_vec(self).map_err(|_| "hostedUpdateInterrupted".to_owned())?,
        )
    }
    fn prepare(
        &self,
        paths: &StandalonePaths,
        current: &Artifact,
        cancel: &AtomicBool,
    ) -> Result<Prepared, String> {
        self.validate()?;
        let expected = self
            .sha512
            .as_deref()
            .ok_or_else(|| "hostedUpdateInterrupted".to_owned())?;
        let size = self
            .size
            .ok_or_else(|| "hostedUpdateInterrupted".to_owned())?;
        let image = LockedImage::open(&paths.runtime.join(&self.relative))?;
        let artifact = fingerprint(
            paths,
            &image,
            &self.version,
            self.version.contains('-') || current.prerelease,
            cancel,
        )?;
        if artifact.relative != self.relative
            || artifact.sha512 != expected
            || artifact.size != size
        {
            return Err("hostedUpdateInterrupted".into());
        }
        Ok(Prepared { image, artifact })
    }
}
fn pending_update(paths: &StandalonePaths) -> Result<PendingUpdate, String> {
    let bytes = read_file(
        &paths.server_home.join("updates/placed-update.json"),
        64 * 1024,
    )?
    .ok_or_else(|| "hostedUpdateInterrupted".to_owned())?;
    let update: PendingUpdate =
        serde_json::from_slice(&bytes).map_err(|_| "hostedUpdateInterrupted".to_owned())?;
    if !update.placed || !valid_version(&update.version) {
        return Err("hostedUpdateInterrupted".into());
    }
    Ok(update)
}
fn runtime_relative(paths: &StandalonePaths, path: &Path) -> Result<String, String> {
    let root =
        fs::canonicalize(&paths.runtime).map_err(|_| "hostedStorageUnavailable".to_owned())?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "hostedArtifactOutsideRuntime".to_owned())?;
    let mut parts = Vec::new();
    for part in relative.components() {
        let Component::Normal(part) = part else {
            return Err("hostedArtifactOutsideRuntime".into());
        };
        parts.push(
            part.to_str()
                .ok_or_else(|| "hostedArtifactInvalid".to_owned())?,
        );
    }
    Ok(parts.join("/"))
}
fn intent_for(
    paths: &StandalonePaths,
    image: &LockedImage,
    version: &str,
) -> Result<Intent, String> {
    let relative = runtime_relative(paths, image.path())?;
    let update = pending_update(paths).ok().filter(|update| {
        update.version == version
            && update.path().is_ok_and(|path| path == image.path())
            && image.path().file_name().and_then(|name| name.to_str())
                == Some(update.file_name.as_str())
    });
    let nonce = if update.is_some() {
        recovery_nonce(paths, version)?
    } else {
        None
    };
    let intent = Intent {
        schema_version: 1,
        relative,
        version: version.to_owned(),
        nonce,
        sha512: update.as_ref().map(|u| u.sha512.clone()),
        size: update.map(|u| u.size_bytes),
    };
    intent.validate()?;
    Ok(intent)
}
/// Called only after the supervisor proved a real candidate image in its non-breakaway job.
pub(super) fn record_handoff(
    paths: &StandalonePaths,
    image: &LockedImage,
    version: &str,
) -> Result<(), String> {
    let version = version
        .split_once('+')
        .map_or(version, |(version, _)| version);
    intent_for(paths, image, version)?.store(paths)
}
fn read_intent(paths: &StandalonePaths) -> Result<Option<Intent>, String> {
    let Some(bytes) = read_file(&paths.runtime.join(HANDOFF_FILE), 8 * 1024)? else {
        return Ok(None);
    };
    let intent: Intent =
        serde_json::from_slice(&bytes).map_err(|_| "hostedUpdateInterrupted".to_owned())?;
    intent.validate()?;
    Ok(Some(intent))
}
fn recover_handoff(
    paths: &StandalonePaths,
    current: &Artifact,
    cancel: &AtomicBool,
) -> Result<Option<Prepared>, String> {
    let known = read_intent(paths)?;
    if let Some(intent) = &known {
        if !intent.satisfied_by(current) {
            return intent.prepare(paths, current, cancel).map(Some);
        }
    }
    let root =
        fs::canonicalize(&paths.runtime).map_err(|_| "hostedStorageUnavailable".to_owned())?;
    let current_path =
        fs::canonicalize(current.path(paths)?).unwrap_or_else(|_| root.join(&current.relative));
    // The server writes execPath in its durable lock before database migration. This protects the
    // crash window before Connector ever got to observe the new PID or freeze its local intent.
    if let Some(bytes) = read_file(&paths.server_home.join("narrafork.lock"), 32 * 1024)? {
        let lock: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "hostedUpdateInterrupted".to_owned())?;
        let path = lock
            .get("execPath")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "hostedUpdateInterrupted".to_owned())?;
        let observed = fs::canonicalize(path).map_err(|_| "hostedUpdateInterrupted".to_owned())?;
        if observed != current_path {
            if !observed.starts_with(&root) {
                return Err("hostedInstanceConflict".into());
            }
            let update = pending_update(paths)?;
            if update.path()? != observed {
                return Err("hostedUpdateInterrupted".into());
            }
            let image = LockedImage::open(&observed)?;
            let intent = intent_for(paths, &image, &update.version)?;
            if !intent.satisfied_by(current) {
                intent.store(paths)?;
                return intent.prepare(paths, current, cancel).map(Some);
            }
        }
    }
    // A merely downloaded placed record is not an activation. A nonce-stamped recovery snapshot
    // records an attempted handoff. Even failed/claimed snapshots are evidence against blind rollback.
    if let Some(bytes) = read_file(
        &paths
            .server_home
            .join("updates/planned-update-recovery.json"),
        32 * 1024 * 1024,
    )? {
        let manifest: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "hostedUpdateInterrupted".to_owned())?;
        if manifest
            .get("handoffMarkerNonce")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|nonce| !nonce.is_empty())
        {
            let target = manifest
                .get("targetVersion")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "hostedUpdateInterrupted".to_owned())?;
            let already_confirmed = known.as_ref().is_some_and(|intent| {
                intent.exact_identity(current)
                    && intent.version == target
                    && intent.nonce.is_some()
                    && intent.nonce.as_deref()
                        == manifest
                            .get("handoffMarkerNonce")
                            .and_then(serde_json::Value::as_str)
            });
            if !already_confirmed
                && !bootstrap::compare_versions(&current.version, target)
                    .is_some_and(|order| order.is_gt())
            {
                let update = pending_update(paths)?;
                if update.version != target {
                    return Err("hostedUpdateInterrupted".into());
                }
                let image = LockedImage::open(&update.path()?)?;
                let intent = intent_for(paths, &image, target)?;
                if !intent.satisfied_by(current) {
                    intent.store(paths)?;
                    return intent.prepare(paths, current, cancel).map(Some);
                }
            }
        }
    }
    Ok(None)
}
/// Retain exact completion evidence for a durably selected, now Ready artifact. Never overwrite
/// a newer intent because an older delayed callback completed its digest calculation.
pub(super) fn complete_handoff(paths: &StandalonePaths, current: &Artifact) -> Result<(), String> {
    if let Some(intent) = read_intent(paths)? {
        if intent.satisfied_by(current) {
            // Keep exact identity and its nonce as completion evidence. A later prepared release
            // may replace/clean placed-update.json while this already-confirmed version remains valid.
            let nonce = if intent.exact_identity(current) {
                intent.nonce
            } else {
                None
            };
            Intent {
                schema_version: 1,
                relative: current.relative.clone(),
                version: current.version.clone(),
                sha512: Some(current.sha512.clone()),
                size: Some(current.size),
                nonce,
            }
            .store(paths)?;
        }
    }
    Ok(())
}

fn recovery_nonce(paths: &StandalonePaths, version: &str) -> Result<Option<String>, String> {
    let Some(bytes) = read_file(
        &paths
            .server_home
            .join("updates/planned-update-recovery.json"),
        32 * 1024 * 1024,
    )?
    else {
        return Ok(None);
    };
    let manifest: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "hostedUpdateInterrupted".to_owned())?;
    if manifest
        .get("targetVersion")
        .and_then(serde_json::Value::as_str)
        != Some(version)
    {
        return Ok(None);
    }
    Ok(manifest
        .get("handoffMarkerNonce")
        .and_then(serde_json::Value::as_str)
        .filter(|nonce| {
            !nonce.is_empty() && nonce.len() <= 256 && !nonce.chars().any(char::is_control)
        })
        .map(str::to_owned))
}
