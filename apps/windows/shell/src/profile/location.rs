//! Standalone first run. Keep the locator outside the selected tree so it can be found before
//! opening a database, creating a WebView, acquiring the client lock or starting a service.
use super::{
    ShellApartment, ShellPath, StandalonePaths, ensure_layout, profile_io_failure,
    storage::{read_file, write_file},
};
use crate::{StartupCheck, StartupFailure, StartupReason, StartupStage, partition};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::null_mut,
};
use windows::{
    Win32::{
        Foundation::{E_ABORT, ERROR_CANCELLED},
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::Shell::*,
    },
    core::{HRESULT, w},
};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, GetDriveTypeW},
    UI::{Controls::*, WindowsAndMessaging::IDCANCEL},
};

const LOCATOR: &str = ".connector-location.json";
const MARKER: &str = ".profile-id";
const MAX_LOCATOR: u64 = 128 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Location {
    parent: PathBuf,
    id: String,
}

fn invalid() -> StartupFailure {
    StartupFailure::new(
        StartupStage::ProfileRoot,
        StartupReason::UnsafeConfiguration,
    )
    .with_check(StartupCheck::InvalidComponent)
}

fn storage_error(code: String) -> StartupFailure {
    if code == "hostedSettingsInvalid" {
        invalid()
    } else {
        StartupFailure::new(StartupStage::ProfileRoot, StartupReason::Unavailable)
    }
}

/// Only a local filesystem folder selected by the shell. Never interpret a UNC path, device
/// namespace, alternate stream or traversal in a saved locator. Check without creating parents.
fn custom_root(parent: &Path) -> Result<PathBuf, StartupFailure> {
    let mut parts = parent.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(invalid());
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return Err(invalid());
    };
    if parts.next() != Some(Component::RootDir)
        || parts.any(|part| {
            !matches!(part, Component::Normal(name) if name.to_str().is_some_and(|s|
            !s.contains([':', '\0']) && !s.ends_with([' ', '.'])))
        })
    {
        return Err(invalid());
    }
    // Drive letters may refer to mapped network shares.
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    if !matches!(
        unsafe { GetDriveTypeW(drive.as_ptr()) },
        DRIVE_FIXED | DRIVE_REMOVABLE
    ) {
        return Err(StartupFailure::new(
            StartupStage::ProfileRoot,
            StartupReason::Unavailable,
        ));
    }
    partition::check_private_directory(parent)?;
    Ok(parent.join(".connector"))
}

fn initialized(root: &Path) -> Result<bool, StartupFailure> {
    match fs::symlink_metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(profile_io_failure(e)),
        Ok(_) => {
            partition::check_private_directory(root)?;
            fs::read_dir(root)
                .map_err(profile_io_failure)?
                .next()
                .transpose()
                .map(|first| first.is_some())
                .map_err(profile_io_failure)
        }
    }
}

fn existing(default: &Path, locator: &Path) -> Result<Option<StandalonePaths>, StartupFailure> {
    let Some(bytes) = read_file(locator, MAX_LOCATOR).map_err(storage_error)? else {
        // Existing installations predate the locator. Do not prompt, move or rewrite them.
        return initialized(default)?
            .then(|| ensure_layout(default))
            .transpose();
    };
    let saved: Location = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if !partition::valid_id(&saved.id) {
        return Err(invalid());
    }
    let root = custom_root(&saved.parent)?;
    partition::check_private_directory(&root)?;
    let marker = read_file(&root.join(MARKER), 32).map_err(storage_error)?;
    if marker.as_deref() != Some(saved.id.as_bytes()) {
        return Err(StartupFailure::new(
            StartupStage::ProfileRoot,
            StartupReason::DirectoryMismatch,
        ));
    }
    ensure_layout(&root).map(Some)
}

pub(crate) fn open(
    default: &Path,
    choose: impl FnOnce() -> Result<Option<PathBuf>, StartupFailure>,
) -> Result<Option<StandalonePaths>, StartupFailure> {
    let home = default.parent().ok_or_else(invalid)?;
    let locator = home.join(LOCATOR);
    if let Some(paths) = existing(default, &locator)? {
        return Ok(Some(paths));
    }
    let Some(parent) = choose()? else {
        return Ok(None);
    };
    partition::prepare_private_directory(home)?;
    // Another first launch may have completed while the native picker was open. Hold an
    // exclusive, ephemeral file only for the commit, not for the duration of user interaction.
    let _init = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_DELETE_ON_CLOSE)
        .open(home.join(".connector-init.lock"))
        .map_err(profile_io_failure)?;
    if let Some(paths) = existing(default, &locator)? {
        return Ok(Some(paths));
    }
    if parent == home {
        return ensure_layout(default).map(Some);
    }
    let root = custom_root(&parent)?;
    if initialized(&root)? {
        // Never auto-adopt an unrelated executable, profile or server configuration.
        return Err(StartupFailure::new(
            StartupStage::ProfileRoot,
            StartupReason::DirectoryMismatch,
        ));
    }
    let location = Location {
        parent,
        id: uuid::Uuid::new_v4().simple().to_string(),
    };
    let bytes = serde_json::to_vec(&location).map_err(|_| invalid())?;
    if bytes.len() as u64 > MAX_LOCATOR {
        return Err(invalid());
    }
    let paths = ensure_layout(&root)?;
    write_file(&root.join(MARKER), location.id.as_bytes()).map_err(storage_error)?;
    write_file(&locator, &bytes).map_err(storage_error)?;
    Ok(Some(paths))
}

// An existing empty private folder may have different permissions from its parent.
fn selectable(parent: &Path) -> Result<bool, StartupFailure> {
    let root = custom_root(parent)?;
    if initialized(&root)? {
        return Ok(false);
    }
    let directory = if root.is_dir() { &root } else { parent };
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_DELETE_ON_CLOSE)
        .open(directory.join(format!(".nf-check-{}", uuid::Uuid::new_v4().simple())))
        .map_err(profile_io_failure)?;
    Ok(true)
}

fn pick_folder(default: &Path) -> windows::core::Result<Option<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_PICKFOLDERS
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_NOCHANGEDIR
                | FOS_NODEREFERENCELINKS
                | FOS_DONTADDTORECENT,
        )?;
        // The last shell location or a redirected Documents folder may be offline. Start in
        // the nearest available parent without creating the default store just to browse.
        if let Some(folder) = default.ancestors().skip(1).find(|p| p.is_dir()) {
            let wide: Vec<_> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                windows::core::PCWSTR(wide.as_ptr()),
                None,
            ) {
                let _ = dialog.SetFolder(&item);
            }
        }
        dialog.SetTitle(w!(
            "选择数据目录（将在其中创建 .connector） / Choose data folder"
        ))?;
        if let Err(e) = dialog.Show(None) {
            return if e.code() == E_ABORT || e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let selected = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let _owned = ShellPath(selected.0);
        Ok(Some(PathBuf::from(OsString::from_wide(selected.as_wide()))))
    }
}

/// Runs only on the main STA. Neither the folder nor the button selection crosses the IPC bridge.
pub(crate) fn choose(default: &Path) -> Result<Option<PathBuf>, StartupFailure> {
    let _apartment = ShellApartment::initialize()?;
    let mut retry = false;
    loop {
        let note = if retry {
            "位置不可用。请选择本机可写文件夹，且其中的 .connector 不存在或为空。\nChoose a writable local folder with no existing .connector data.\n\n"
        } else {
            ""
        };
        let content: Vec<u16> = format!("{note}服务程序、配置、工作区和客户端数据将保存在同一位置。\nService, settings, workspaces and client data will stay together.\n\n默认位置 / Default:\n{}\0", default.display()).encode_utf16().collect();
        let buttons = [
            TASKDIALOG_BUTTON { nButtonID: 100, pszButtonText: w!("使用默认目录 / Use default folder").as_ptr() },
            TASKDIALOG_BUTTON { nButtonID: 101, pszButtonText: w!("选择其他目录… / Browse…\n在所选文件夹内创建 .connector / Creates .connector inside the selected folder").as_ptr() },
        ];
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            dwFlags: TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION,
            dwCommonButtons: TDCBF_CANCEL_BUTTON,
            pszWindowTitle: w!("NarraFork Connector Standalone").as_ptr(),
            pszMainInstruction: w!("选择数据目录 / Choose a data folder").as_ptr(),
            pszContent: content.as_ptr(),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: 100,
            ..Default::default()
        };
        let mut choice = IDCANCEL;
        let result = unsafe { TaskDialogIndirect(&config, &mut choice, null_mut(), null_mut()) };
        if result < 0 {
            return Err(
                StartupFailure::new(StartupStage::ProfileRoot, StartupReason::Unavailable)
                    .with_code(crate::StartupCode::HResult(result)),
            );
        }
        match choice {
            100 => return Ok(default.parent().map(Path::to_owned)),
            101 => {
                let selected = pick_folder(default).map_err(|error| {
                    StartupFailure::capture(
                        StartupStage::ProfileRoot,
                        StartupReason::Unavailable,
                        &error,
                    )
                })?;
                if let Some(parent) = selected {
                    if selectable(&parent) == Ok(true) {
                        return Ok(Some(parent));
                    }
                    retry = true;
                }
            }
            _ => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests;
