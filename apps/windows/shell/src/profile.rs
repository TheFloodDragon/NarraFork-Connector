//! Product profile selection and durable per-variant data roots.
//!
//! Standalone defaults to the user's NarraFork home. The standard Connector keeps using Tauri's
//! app-local-data directory. Only the native host selects and remembers paths, before WebView startup.
#[cfg(feature = "standalone")]
pub(crate) mod location;
#[cfg(feature = "standalone")]
pub(crate) mod settings;
#[cfg(feature = "standalone")]
pub(crate) mod storage;
use crate::{StartupCheck, StartupCode, StartupFailure, StartupReason, StartupStage};
use std::{
    ffi::OsString,
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr,
};
use tauri::{AppHandle, Manager};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows_sys::Win32::{
    Foundation::ERROR_ACCESS_DENIED,
    UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_Profile, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProductMode {
    Standard,
    Standalone,
}

impl ProductMode {
    pub fn current() -> Self {
        if cfg!(feature = "standalone") {
            Self::Standalone
        } else {
            Self::Standard
        }
    }

    pub fn is_standalone(self) -> bool {
        self == Self::Standalone
    }

    /// Resolve only the selected product's root on the UI thread, before any WebView exists.
    pub fn data_root(self, app: &AppHandle) -> Result<PathBuf, StartupFailure> {
        let _apartment = ShellApartment::initialize()?;
        let root = match self {
            Self::Standard => match app.path().app_local_data_dir() {
                Ok(root) => root,
                // Tauri's dirs lookup verifies existence and erases the HRESULT on failure.
                // Ask for the same current (possibly redirected) folder, without that check;
                // Partitions still verifies and creates the directory without following reparses.
                Err(tauri::Error::UnknownPath)
                    if app.config().app.app_directories_override.is_none() =>
                {
                    known_folder(&FOLDERID_LocalAppData)?.join(&app.config().identifier)
                }
                Err(error) => {
                    return Err(StartupFailure::capture(
                        StartupStage::ProfileRoot,
                        StartupReason::Unavailable,
                        &error,
                    ));
                }
            },
            Self::Standalone => standalone_root()?,
        };
        if !root.is_absolute() {
            return Err(StartupFailure::new(
                StartupStage::ProfileRoot,
                StartupReason::UnsafeConfiguration,
            )
            .with_check(StartupCheck::RelativePath));
        }
        Ok(root)
    }
}

fn profile_io_failure(error: io::Error) -> StartupFailure {
    let reason = match error.kind() {
        io::ErrorKind::PermissionDenied => StartupReason::PermissionDenied,
        io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory => {
            StartupReason::UnsafeConfiguration
        }
        _ => StartupReason::Unavailable,
    };
    let failure = StartupFailure::capture(StartupStage::ProfileRoot, reason, &error);
    match error.kind() {
        io::ErrorKind::NotADirectory => failure.with_check(StartupCheck::NotDirectory),
        io::ErrorKind::InvalidInput => failure.with_check(StartupCheck::InvalidComponent),
        _ => failure,
    }
}

/// Resolve the host-selected parent, not the product root or any private child.
/// Windows profile/known-folder parents can legitimately be redirected. Keeping the final
/// component untouched lets Partitions continue rejecting product-root and child reparses.
pub(crate) fn resolve_product_root(root: &Path) -> Result<PathBuf, StartupFailure> {
    if !root.is_absolute() {
        return Err(StartupFailure::new(
            StartupStage::ProfileRoot,
            StartupReason::UnsafeConfiguration,
        )
        .with_check(StartupCheck::RelativePath));
    }
    let (Some(parent), Some(private_name)) = (root.parent(), root.file_name()) else {
        return Ok(root.to_owned());
    };
    let mut existing = parent.to_owned();
    let mut missing = Vec::new();
    loop {
        match fs::symlink_metadata(&existing) {
            Ok(_) => {
                let mut resolved = dunce::canonicalize(&existing).map_err(profile_io_failure)?;
                if !fs::metadata(&resolved)
                    .map_err(profile_io_failure)?
                    .is_dir()
                {
                    return Err(StartupFailure::new(
                        StartupStage::ProfileRoot,
                        StartupReason::UnsafeConfiguration,
                    )
                    .with_check(StartupCheck::NotDirectory));
                }
                // First-launch parents may not exist yet. Append their unchanged components
                // to the resolved existing anchor; only the worker prepares directories.
                for component in missing.iter().rev() {
                    resolved.push(component);
                }
                resolved.push(private_name);
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name() else {
                    return Err(profile_io_failure(error));
                };
                missing.push(name.to_owned());
                if !existing.pop() {
                    return Err(profile_io_failure(error));
                }
            }
            Err(error) => return Err(profile_io_failure(error)),
        }
    }
}

struct ShellApartment;
impl ShellApartment {
    fn initialize() -> Result<Self, StartupFailure> {
        // Startup has no window yet. Do not rely on a later WebView to initialize COM.
        // S_FALSE is also success and requires a matching CoUninitialize on this thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(|error| {
            StartupFailure::capture(
                StartupStage::ProfileRoot,
                StartupReason::Unavailable,
                &error,
            )
        })?;
        Ok(Self)
    }
}
impl Drop for ShellApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct ShellPath(windows_sys::core::PWSTR);
impl Drop for ShellPath {
    fn drop(&mut self) {
        // SHGetKnownFolderPath can allocate even when it reports a failure.
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

fn known_folder(folder: &windows_sys::core::GUID) -> Result<PathBuf, StartupFailure> {
    let mut path = ShellPath(ptr::null_mut());
    let result = unsafe {
        SHGetKnownFolderPath(
            folder,
            KF_FLAG_DONT_VERIFY as u32,
            ptr::null_mut(),
            &mut path.0,
        )
    };
    if result < 0 {
        let reason = if result == windows::core::HRESULT::from_win32(ERROR_ACCESS_DENIED).0 {
            StartupReason::PermissionDenied
        } else {
            StartupReason::Unavailable
        };
        return Err(StartupFailure::new(StartupStage::ProfileRoot, reason)
            .with_code(StartupCode::HResult(result)));
    }
    if path.0.is_null() {
        return Err(StartupFailure::new(
            StartupStage::ProfileRoot,
            StartupReason::Unverified,
        ));
    }
    let value = windows::core::PWSTR(path.0);
    let root = PathBuf::from(OsString::from_wide(unsafe { value.as_wide() }));
    if !root.is_absolute() {
        return Err(StartupFailure::new(
            StartupStage::ProfileRoot,
            StartupReason::UnsafeConfiguration,
        )
        .with_check(StartupCheck::RelativePath));
    }
    Ok(root)
}

/// Keep the existing USERPROFILE/HOME layout; resolve the real Windows profile when neither is usable.
/// A Standalone launch must not first depend on ordinary Connector's LocalAppData folder.
pub fn standalone_root() -> Result<PathBuf, StartupFailure> {
    let home = [std::env::var_os("USERPROFILE"), std::env::var_os("HOME")]
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        .find(|path| path.is_absolute());
    let home = match home {
        Some(home) => home,
        None => known_folder(&FOLDERID_Profile)?,
    };
    Ok(home.join(".narrafork").join(".connector"))
}

#[cfg(feature = "standalone")]
/// Prepare the fixed subdirectory layout and return absolute, normalized locations.
pub fn ensure_layout(root: &Path) -> Result<StandalonePaths, StartupFailure> {
    if !root.is_absolute() {
        return Err(StartupFailure::new(
            StartupStage::ProfileRoot,
            StartupReason::UnsafeConfiguration,
        )
        .with_check(StartupCheck::RelativePath));
    }
    for component in [
        "client",
        "client/webview",
        "client/core",
        "server-data",
        "server-data/tmp",
        "runtime",
        "runtime/versions",
        "workspaces",
        "downloads",
        "updates",
        "logs",
    ] {
        crate::partition::prepare_private_directory(&root.join(component))?;
    }
    Ok(StandalonePaths {
        root: root.to_owned(),
        client: root.join("client"),
        webview: root.join("client/webview"),
        core: root.join("client/core"),
        server_home: root.join("server-data"),
        runtime: root.join("runtime"),
        workspaces: root.join("workspaces"),
        downloads: root.join("downloads"),
        updates: root.join("updates"),
        logs: root.join("logs"),
    })
}

#[cfg(feature = "standalone")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandalonePaths {
    pub root: PathBuf,
    pub client: PathBuf,
    pub webview: PathBuf,
    pub core: PathBuf,
    pub server_home: PathBuf,
    pub runtime: PathBuf,
    pub workspaces: PathBuf,
    pub downloads: PathBuf,
    pub updates: PathBuf,
    pub logs: PathBuf,
}
