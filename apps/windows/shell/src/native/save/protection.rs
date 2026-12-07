use super::*;
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, S_OK},
        Storage::FileSystem::GetDriveTypeW,
        System::Registry::*,
        UI::WindowsAndMessaging::SW_SHOWNORMAL,
    },
    core::Interface,
};

pub(super) fn allowed() -> bool {
    // A custom save path cannot classify everything Edge's organizational download policies
    // classify. Fail closed for any restriction, unreadable policy, or WebView override.
    if !super::super::runtime_allowed() {
        return false;
    }
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY] {
            let (mut value, mut size) = (0u32, 4u32);
            let rc = unsafe {
                RegGetValueW(
                    root,
                    w!(r"SOFTWARE\Policies\Microsoft\Edge"),
                    w!("DownloadRestrictions"),
                    RRF_RT_REG_DWORD | view,
                    None,
                    Some((&raw mut value).cast()),
                    Some(&mut size),
                )
            };
            if rc != ERROR_FILE_NOT_FOUND
                && rc != ERROR_PATH_NOT_FOUND
                && !(rc == ERROR_SUCCESS && size == 4 && value == 0)
            {
                return false;
            }
        }
    }
    true
}

pub(super) fn local_disk(path: &Path) -> bool {
    path.ancestors()
        .last()
        .and_then(|p| browser_path(p).ok())
        .is_some_and(|root| matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3))
}

pub(super) fn scan(staged: &Staged, origin: &str) -> Result<()> {
    let name = wide(staged.destination.file_name().ok_or(E_FAIL)?.as_ref());
    let file = browser_path(&staged.temporary)?;
    // Mark the file with the real server's zone, never a bearer URL, private route or query.
    let origin: Vec<_> = origin.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let a: IAttachmentExecute =
            CoCreateInstance(&AttachmentServices, None, CLSCTX_INPROC_SERVER)?;
        a.SetLocalPath(PCWSTR(file.as_ptr()))?;
        a.SetFileName(PCWSTR(name.as_ptr()))?;
        a.SetSource(PCWSTR(origin.as_ptr()))?;
        // CheckPolicy returns S_FALSE when a prompt is mandatory. The ordinary projection
        // erases S_FALSE; never treat a prompt or a policy failure as automatic approval.
        if (a.vtable().CheckPolicy)(a.as_raw()) != S_OK {
            return Err(E_FAIL.into());
        }
        a.Save()
    }
}

#[derive(Clone)]
pub(super) struct SavedFolder {
    path: PathBuf,
    identity: (u32, u32, u32),
}

fn identity(file: &File) -> Result<(u32, u32, u32)> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut i)?;
    }
    Ok((i.dwVolumeSerialNumber, i.nFileIndexHigh, i.nFileIndexLow))
}

impl Item {
    pub(super) fn remember_folder(&self, file: &Staged) {
        if let Some(path) = file.destination.parent()
            && let Some(id) = file._directories.last().and_then(|f| identity(f).ok())
        {
            self.folder.replace(Some(SavedFolder {
                path: path.to_owned(),
                identity: id,
            }));
            self.can_reveal.set(true);
        }
    }
}

pub(crate) fn reveal(id: &str) -> std::result::Result<(), &'static str> {
    const UNAVAILABLE: &str = "downloadFolderUnavailable";
    let item = queue::lookup(id).ok_or("downloadNotFound")?;
    if item.status.get() != Status::Completed {
        return Err(UNAVAILABLE);
    }
    let saved = item.folder.borrow().clone().ok_or(UNAVAILABLE)?;
    let result = (|| {
        if folder(&saved.path).ok().as_ref() != Some(&saved.path) || !local_disk(&saved.path) {
            return Err(UNAVAILABLE);
        }
        let pins = Staged::pin(&saved.path).map_err(|_| UNAVAILABLE)?;
        if pins.last().and_then(|f| identity(f).ok()) != Some(saved.identity) {
            return Err(UNAVAILABLE);
        }
        let path = browser_path(&saved.path).map_err(|_| UNAVAILABLE)?;
        // Fixed folder-only verb; no file name, arguments, URL or caller-supplied path. Keep
        // all ancestors pinned while Explorer resolves the validated canonical directory.
        let opened = unsafe {
            ShellExecuteW(
                None,
                w!("explore"),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if opened.0 as usize <= 32 {
            return Err(UNAVAILABLE);
        }
        Ok(())
    })();
    if result.is_err() {
        item.folder.borrow_mut().take();
        item.can_reveal.set(false);
    }
    result
}
