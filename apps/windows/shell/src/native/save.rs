//! Complete the existing WebView2 download, never acquire the ticket/response again.
use super::{
    State,
    platform::{folder, string},
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    rc::{Rc, Weak},
};
use webview2_com::{CoTaskMemPWSTR, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::{
        Foundation::{E_ABORT, E_FAIL, HWND},
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{
            Shell::*,
            WindowsAndMessaging::{KillTimer, SetTimer},
        },
    },
    core::{PCWSTR, Result, w},
};

// WebView2 forbids modal nested message loops from within a COM event. Its deferral is
// acquired in DownloadStarting, but the native picker is shown on a later UI turn.
thread_local! { static PENDING: RefCell<BTreeMap<usize, Pending>> = const { RefCell::new(BTreeMap::new()) }; }

struct Pending {
    owner: Weak<State>,
    epoch: u64,
    args: ICoreWebView2DownloadStartingEventArgs,
    operation: ICoreWebView2DownloadOperation,
    defer: ICoreWebView2Deferral,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(t) = self.owner.upgrade() {
            t.picking.set(false);
        }
        unsafe {
            let _ = self.defer.Complete();
        }
    }
}

pub(super) fn start(
    owner: &Rc<State>,
    args: ICoreWebView2DownloadStartingEventArgs,
    op: ICoreWebView2DownloadOperation,
) -> Result<()> {
    if owner.picking.get() {
        return Ok(());
    }
    let defer = unsafe { args.GetDeferral()? };
    let task = Pending {
        owner: Rc::downgrade(owner),
        epoch: owner.doc.get(),
        args,
        operation: op,
        defer,
    };
    owner.picking.set(true);
    let id = unsafe { SetTimer(None, 0, 10, Some(tick)) };
    if id == 0 {
        return Err(E_FAIL.into());
    }
    owner.timer.set(Some(id));
    PENDING.with(|jobs| {
        jobs.borrow_mut().insert(id, task);
    });
    Ok(())
}

pub(super) fn cancel(owner: &State) {
    if let Some(id) = owner.timer.take() {
        unsafe {
            let _ = KillTimer(None, id);
        }
        let removed = PENDING.with(|jobs| jobs.borrow_mut().remove(&id));
        drop(removed);
    }
    let picker = owner.picker.borrow_mut().take();
    if let Some(d) = picker {
        unsafe {
            let _ = d.Close(E_ABORT);
        }
    }
}

unsafe extern "system" fn tick(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    let task = PENDING.with(|jobs| jobs.borrow_mut().remove(&id));
    if let Some(task) = task
        && let Some(t) = task.owner.upgrade()
    {
        t.timer.set(None);
        let _ = choose(&task, &t);
    }
}

fn current(t: &State, epoch: u64) -> bool {
    !t.closed.get()
        && t.navigated.get()
        && t.visible_bounds()
        && t.doc.get() == epoch
        && t.current()
            .and_then(|c| unsafe { c.CoreWebView2().ok() })
            .is_some_and(|core| {
                string(|p| unsafe { core.Source(p) }).is_ok_and(|s| t.mount.document(&s))
            })
}

fn choose(task: &Pending, t: &State) -> Result<()> {
    if !current(t, task.epoch) {
        return Ok(());
    }
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_NOCHANGEDIR
                | FOS_NODEREFERENCELINKS
                | FOS_PATHMUSTEXIST
                | FOS_DONTADDTORECENT,
        )?;
        dialog.SetTitle(w!("Save download as a new file"))?;
        let hint = string(|p| task.args.ResultFilePath(p)).unwrap_or_default();
        let hint = Path::new(&hint)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| safe_name(n))
            .unwrap_or("download.bin");
        let wide: Vec<u16> = hint.encode_utf16().chain(Some(0)).collect();
        dialog.SetFileName(PCWSTR(wide.as_ptr()))?;
        t.picker.replace(Some(dialog.clone()));
        let shown = dialog.Show(Some(t.parent.get()));
        t.picker.borrow_mut().take();
        shown?;
        if !current(t, task.epoch) {
            return Ok(());
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let _owned = CoTaskMemPWSTR::from(name);
        let selected = name.to_string().map_err(|_| E_FAIL)?;
        let path = Path::new(&selected);
        if !path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(safe_name)
        {
            return Ok(());
        }
        let Ok(parent) = folder(path.parent().ok_or(E_FAIL)?) else {
            return Ok(());
        };
        if t.expected
            .parent()
            .and_then(Path::parent)
            .is_none_or(|private| parent.starts_with(private))
        {
            return Ok(());
        }
        if !std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        task.args.SetResultFilePath(PCWSTR(name.0))?;
        // Retain the built-in progress/cancel dialog. The path and response are already fixed.
        task.args.SetHandled(false)?;
        t.downloads.borrow_mut().push(task.operation.clone());
        task.args.SetCancel(false)
    }
}

fn safe_name(s: &str) -> bool {
    if s.is_empty()
        || s.len() > 180
        || s.starts_with('.')
        || s.ends_with(['.', ' '])
        || s.chars().any(|c| {
            c.is_control()
                || "<>:/|?*".contains(c)
                || matches!(u32::from(c), 34 | 92 | 0x202a..=0x202e | 0x2066..=0x2069)
        })
    {
        return false;
    }
    let stem = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    if matches!(
        stem.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
    ) || port.is_some_and(|n| {
        n.len() == 1 && n.as_bytes()[0].is_ascii_digit()
            || matches!(n, "\u{b9}" | "\u{b2}" | "\u{b3}")
    }) {
        return false;
    }
    s.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "bin"
                | "zip"
                | "json"
                | "jsonl"
                | "csv"
                | "txt"
                | "md"
                | "log"
                | "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "pdf"
        )
    })
}

#[test]
fn file_names_cannot_be_paths_devices_or_programs() {
    for name in ["example.pdf", "comments.json", "capture.png"] {
        assert!(safe_name(name));
    }
    for name in [
        "COM1.txt",
        "LPT1.log",
        "CONIN$.bin",
        "NUL.txt",
        "file.bin.exe",
        "folder/file.zip",
        "name:stream.txt",
        ".hidden.json",
        "safe\u{202e}exe.pdf",
    ] {
        assert!(!safe_name(name));
    }
}
