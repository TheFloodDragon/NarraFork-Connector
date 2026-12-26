use super::*;
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, S_FALSE, S_OK},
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

// SetLocalPath takes precedence over SetFileName in the Windows prompt. Keep the
// user-selected name separate so the prompt never describes a random .part file.
pub(super) struct Attachment {
    pub(super) staged: Staged,
    target: IAttachmentExecute,
    file: IAttachmentExecute,
    confirmed: bool,
}

fn needs_prompt(target: HRESULT, file: HRESULT) -> Result<bool> {
    match (target, file) {
        (S_OK, S_OK) => Ok(false),
        (S_OK | S_FALSE, S_OK | S_FALSE) => Ok(true),
        _ => Err(E_FAIL.into()),
    }
}

fn save_choice(choice: Result<ATTACHMENT_ACTION>) -> Result<bool> {
    match choice {
        Ok(ATTACHMENT_ACTION_SAVE) => Ok(true),
        Ok(ATTACHMENT_ACTION_CANCEL) => Ok(false),
        Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(false),
        _ => Err(E_FAIL.into()),
    }
}

impl Attachment {
    pub(super) fn prepare(
        staged: Staged,
        origin: &str,
        prompt: impl FnOnce(&IAttachmentExecute) -> Result<ATTACHMENT_ACTION>,
    ) -> Result<Option<Self>> {
        let name = wide(staged.destination.file_name().ok_or(E_FAIL)?.as_ref());
        let path = browser_path(&staged.temporary)?;
        // Only the real server's origin, never a bearer URL, private route or query.
        let origin: Vec<_> = origin.encode_utf16().chain(Some(0)).collect();
        let (target, file) = unsafe {
            let target: IAttachmentExecute =
                CoCreateInstance(&AttachmentServices, None, CLSCTX_INPROC_SERVER)?;
            target.SetFileName(PCWSTR(name.as_ptr()))?;
            target.SetSource(PCWSTR(origin.as_ptr()))?;
            let file: IAttachmentExecute =
                CoCreateInstance(&AttachmentServices, None, CLSCTX_INPROC_SERVER)?;
            file.SetLocalPath(PCWSTR(path.as_ptr()))?;
            file.SetFileName(PCWSTR(name.as_ptr()))?;
            file.SetSource(PCWSTR(origin.as_ptr()))?;
            (target, file)
        };
        let mut attachment = Self {
            staged,
            target,
            file,
            confirmed: false,
        };
        if attachment.requires_confirmation()? {
            if !save_choice(prompt(&attachment.target))? {
                return Ok(None);
            }
            attachment.confirmed = true;
        }
        Ok(Some(attachment))
    }

    fn requires_confirmation(&self) -> Result<bool> {
        // The normal projection discards S_FALSE (prompt), which is not a denial.
        let policy = |a: &IAttachmentExecute| unsafe { (a.vtable().CheckPolicy)(a.as_raw()) };
        needs_prompt(policy(&self.target), policy(&self.file))
    }

    pub(super) fn scan(&self) -> Result<()> {
        // The source window may be gone after handoff. Never infer consent if
        // policy changed during the transfer, and always run Save on the actual bytes.
        if self.requires_confirmation()? && !self.confirmed {
            return Err(E_FAIL.into());
        }
        unsafe { self.file.Save() }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_is_not_a_denial_and_never_overrides_one() {
        assert!(!needs_prompt(S_OK, S_OK).unwrap());
        assert!(needs_prompt(S_FALSE, S_OK).unwrap());
        assert!(needs_prompt(S_OK, S_FALSE).unwrap());
        assert!(needs_prompt(S_FALSE, S_FALSE).unwrap());
        for blocked in [E_FAIL, HRESULT(2)] {
            assert!(needs_prompt(blocked, S_FALSE).is_err());
            assert!(needs_prompt(S_OK, blocked).is_err());
        }
    }

    #[test]
    fn only_an_explicit_save_accepts_the_attachment_prompt() {
        assert!(save_choice(Ok(ATTACHMENT_ACTION_SAVE)).unwrap());
        assert!(!save_choice(Ok(ATTACHMENT_ACTION_CANCEL)).unwrap());
        let closed = HRESULT::from_win32(ERROR_CANCELLED.0);
        assert!(!save_choice(Err(closed.into())).unwrap());
        assert!(save_choice(Ok(ATTACHMENT_ACTION_EXEC)).is_err());
        assert!(save_choice(Err(E_FAIL.into())).is_err());
    }
}
