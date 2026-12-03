//! Consume only the existing WebView2 Blob download. Never fetch or reopen its URI.
use super::{
    NativeEvent, State,
    platform::{folder, string},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    mem::{offset_of, size_of},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use webview2_com::{CoTaskMemPWSTR, Microsoft::Web::WebView2::Win32::*, StateChangedEventHandler};
use windows::{
    Win32::{
        Foundation::{E_ABORT, E_FAIL, ERROR_CANCELLED, HANDLE, HWND},
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
            FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FileRenameInfo, GetFileInformationByHandle, SetFileInformationByHandle,
        },
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{
            Shell::*,
            WindowsAndMessaging::{KillTimer, SetTimer},
        },
    },
    core::{HRESULT, PCWSTR, Result, w},
};

const MAX_BYTES: i64 = 1024 * 1024 * 1024;
const MAX_TIME: Duration = Duration::from_secs(30 * 60);
const CLEANUP_TIME: Duration = Duration::from_secs(10);

// All COM state lives on the UI STA. No map/RefCell borrow survives a COM call.
// Timer callbacks run after DownloadStarting/StateChanged, never a modal loop in them.
thread_local! {
    static PENDING: RefCell<BTreeMap<usize, Rc<Pending>>> = const { RefCell::new(BTreeMap::new()) };
    static ACTIVE: RefCell<BTreeMap<usize, Rc<Transfer>>> = const { RefCell::new(BTreeMap::new()) };
}

fn report(owner: &Weak<State>, reason: &'static str) {
    if let Some(t) = owner.upgrade() {
        (t.notify)(NativeEvent::DownloadFailed(reason));
    }
}

struct Pending {
    owner: Weak<State>,
    epoch: u64,
    args: ICoreWebView2DownloadStartingEventArgs,
    operation: ICoreWebView2DownloadOperation,
    defer: RefCell<Option<ICoreWebView2Deferral>>,
    canceled: Cell<bool>,
    showing: Cell<bool>,
    created: Instant,
    expected: i64,
}

impl Pending {
    fn complete(&self, allow: bool) -> Result<()> {
        let Some(defer) = self.defer.borrow_mut().take() else {
            return Ok(());
        };
        let decision = unsafe { self.args.SetCancel(!allow || self.canceled.get()) };
        // Complete even when the decision failed, so WebView2 cannot retain a deferral forever.
        let completed = unsafe { defer.Complete() };
        decision.and(completed)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(t) = self.owner.upgrade() {
            t.picking.set(false);
        }
        if self.complete(false).is_err() {
            report(&self.owner, "DOWNLOAD_CANCEL_FAILED");
        }
    }
}

pub(super) fn start(
    owner: &Rc<State>,
    args: ICoreWebView2DownloadStartingEventArgs,
    op: ICoreWebView2DownloadOperation,
) -> Result<()> {
    unsafe { args.SetCancel(true).and_then(|_| args.SetHandled(true)) }
        .inspect_err(|_| report(&Rc::downgrade(owner), "DOWNLOAD_SAVE_FAILED"))?;
    if owner.picking.get()
        || ACTIVE.with(|jobs| {
            jobs.borrow()
                .values()
                .filter(|job| job.owner.ptr_eq(&Rc::downgrade(owner)))
                .count()
                >= 4
        })
    {
        return Ok(());
    }
    // Defend this entry as well as guard.rs: an unknown/network source must never be resumed.
    let mut expected = -1;
    if !string(|p| unsafe { op.Uri(p) }).is_ok_and(|s| owner.mount.blob(&s)) {
        return Ok(());
    }
    unsafe { op.TotalBytesToReceive(&mut expected) }
        .inspect_err(|_| report(&Rc::downgrade(owner), "DOWNLOAD_STATE_FAILED"))?;
    if !(0..=MAX_BYTES).contains(&expected) {
        report(&Rc::downgrade(owner), "DOWNLOAD_SIZE_LIMIT");
        return Ok(());
    }
    let defer = unsafe { args.GetDeferral() }
        .inspect_err(|_| report(&Rc::downgrade(owner), "DOWNLOAD_SAVE_FAILED"))?;
    let task = Rc::new(Pending {
        owner: Rc::downgrade(owner),
        epoch: owner.doc.get(),
        args,
        operation: op,
        defer: RefCell::new(Some(defer)),
        canceled: Cell::new(false),
        showing: Cell::new(false),
        created: Instant::now(),
        expected,
    });
    owner.picking.set(true);
    let id = unsafe { SetTimer(None, 0, 100, Some(pick_tick)) };
    if id == 0 {
        report(&task.owner, "DOWNLOAD_SAVE_FAILED");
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
        let task = PENDING.with(|jobs| jobs.borrow_mut().remove(&id));
        if let Some(task) = task {
            task.canceled.set(true);
        }
    }
    let picker = owner.picker.borrow_mut().take();
    if let Some(d) = picker {
        unsafe {
            let _ = d.Close(E_ABORT);
        }
    }
    let active: Vec<_> = ACTIVE.with(|jobs| {
        jobs.borrow()
            .values()
            .filter(|job| std::ptr::eq(job.owner.as_ptr(), owner))
            .cloned()
            .collect()
    });
    for job in active {
        job.abort(None);
        job.poll();
    }
}

unsafe extern "system" fn pick_tick(_: HWND, _: u32, id: usize, _: u32) {
    let task = PENDING.with(|jobs| jobs.borrow().get(&id).cloned());
    let Some(task) = task else { return };
    // Show pumps messages. Its repeated timer can only cancel an expired picker.
    if task.showing.replace(true) {
        if task.created.elapsed() >= MAX_TIME && !task.canceled.replace(true) {
            if let Some(t) = task.owner.upgrade() {
                let picker = t.picker.borrow().clone();
                if let Some(d) = picker {
                    unsafe {
                        let _ = d.Close(E_ABORT);
                    }
                }
            }
            report(&task.owner, "DOWNLOAD_TIMEOUT");
        }
        return;
    }
    let result = task.owner.upgrade().map_or(Ok(None), |t| choose(&task, &t));
    unsafe {
        let _ = KillTimer(None, id);
    }
    let removed = PENDING.with(|jobs| jobs.borrow_mut().remove(&id));
    drop(removed);
    if let Some(t) = task.owner.upgrade() {
        if t.timer.get() == Some(id) {
            t.timer.set(None);
        }
    }
    match result {
        Ok(job) => {
            if task.complete(job.is_some()).is_err() {
                if let Some(job) = job {
                    job.abort(Some("DOWNLOAD_SAVE_FAILED"));
                } else {
                    report(&task.owner, "DOWNLOAD_CANCEL_FAILED");
                }
            }
        }
        Err(_) => {
            let _ = task.complete(false);
            report(&task.owner, "DOWNLOAD_SAVE_FAILED");
        }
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

fn choose(task: &Pending, t: &Rc<State>) -> Result<Option<Rc<Transfer>>> {
    if task.canceled.get() || !current(t, task.epoch) {
        return Ok(None);
    }
    #[cfg(test)]
    if let Some(selection) = tests::selection() {
        return match selection {
            Some(path) => accept(task, t, &path),
            None => Ok(None),
        };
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
        if let Err(e) = shown {
            return if task.canceled.get()
                || e.code() == E_ABORT
                || e.code() == HRESULT::from_win32(ERROR_CANCELLED.0)
            {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let _owned = CoTaskMemPWSTR::from(name);
        let selected = name.to_string().map_err(|_| E_FAIL)?;
        accept(task, t, Path::new(&selected))
    }
}

fn accept(task: &Pending, t: &Rc<State>, path: &Path) -> Result<Option<Rc<Transfer>>> {
    if task.canceled.get() || !current(t, task.epoch) {
        return Ok(None);
    }
    let parent = folder(path.parent().ok_or(E_FAIL)?).map_err(|_| E_FAIL)?;
    if t.expected
        .parent()
        .and_then(Path::parent)
        .is_none_or(|private| parent.starts_with(private))
    {
        return Err(E_FAIL.into());
    }
    let staged = Staged::new(path)?;
    if staged.destination.parent() != Some(parent.as_path()) {
        return Err(E_FAIL.into());
    }
    let temporary_path = browser_path(&staged.temporary)?;
    let dos = PathBuf::from(std::ffi::OsString::from_wide(
        &temporary_path[..temporary_path.len() - 1],
    ));
    if disk(fs::canonicalize(&dos))? != staged.temporary {
        return Err(E_FAIL.into());
    }
    let job = Rc::new(Transfer {
        owner: Rc::downgrade(t),
        epoch: task.epoch,
        operation: task.operation.clone(),
        file: RefCell::new(Some(staged)),
        expected: task.expected,
        created: task.created,
        phase: Cell::new(Phase::Receiving),
        completed_event: Cell::new(false),
        commit_started: Cell::new(None),
        terminal: Cell::new(false),
        busy: Cell::new(false),
        token: Cell::new(None),
        timer: Cell::new(None),
        progress: RefCell::new(None),
        failure: Cell::new(None),
        last_received: Cell::new(0),
    });
    let result = (|| {
        let weak = Rc::downgrade(&job);
        let mut token = 0;
        unsafe {
            job.operation.add_StateChanged(
                &StateChangedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(job) = weak.upgrade() {
                        let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
                        if let Some(op) = sender.filter(|op| op.State(&mut state).is_ok()) {
                            if state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED {
                                job.completed_event.set(true);
                            }
                            if state != COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
                                job.terminal.set(true);
                            }
                            if state == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED
                                && job.phase.get() == Phase::Receiving
                            {
                                let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
                                let user = op.InterruptReason(&mut reason).is_ok()
                                    && reason
                                        == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED;
                                job.abort(if user {
                                    None
                                } else {
                                    Some("DOWNLOAD_INTERRUPTED")
                                });
                            }
                        } else if job.phase.get() == Phase::Receiving {
                            job.failure.set(Some("DOWNLOAD_STATE_FAILED"));
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        job.token.set(Some(token));
        // The browser UI would advertise the temporary name as a completed/openable file.
        // Use a nonmodal OS progress/cancel dialog, ending it only after our commit/cleanup.
        let progress: IProgressDialog =
            unsafe { CoCreateInstance(&CLSID_ProgressDialog, None, CLSCTX_INPROC_SERVER)? };
        job.progress.replace(Some(progress.clone()));
        unsafe {
            progress.SetTitle(w!("Saving download"))?;
            let filename = wide(path.file_name().ok_or(E_FAIL)?.as_ref());
            progress.SetLine(1, PCWSTR(filename.as_ptr()), false, None)?;
            progress.SetCancelMsg(w!("Canceling download and removing temporary files"), None)?;
            progress.StartProgressDialog(
                Some(t.parent.get()),
                None,
                PROGDLG_NOTIME | PROGDLG_NOMINIMIZE,
                None,
            )?;
            task.args
                .SetResultFilePath(PCWSTR(temporary_path.as_ptr()))?;
        }
        let id = unsafe { SetTimer(None, 0, 100, Some(transfer_tick)) };
        if id == 0 {
            return Err(E_FAIL.into());
        }
        job.timer.set(Some(id));
        ACTIVE.with(|jobs| {
            jobs.borrow_mut().insert(id, job.clone());
        });
        t.downloads.borrow_mut().push(job.operation.clone());
        Ok(())
    })();
    if let Err(e) = result {
        job.abort(None);
        return Err(e);
    }
    if task.canceled.get() || !current(t, task.epoch) {
        job.abort(None);
        return Ok(None);
    }
    Ok(Some(job))
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Receiving,
    Canceling(Instant),
    Done,
}

struct Transfer {
    owner: Weak<State>,
    epoch: u64,
    operation: ICoreWebView2DownloadOperation,
    file: RefCell<Option<Staged>>,
    expected: i64,
    created: Instant,
    phase: Cell<Phase>,
    completed_event: Cell<bool>,
    commit_started: Cell<Option<Instant>>,
    terminal: Cell<bool>,
    busy: Cell<bool>,
    token: Cell<Option<i64>>,
    timer: Cell<Option<usize>>,
    progress: RefCell<Option<IProgressDialog>>,
    failure: Cell<Option<&'static str>>,
    last_received: Cell<i64>,
}

impl Transfer {
    fn abort(&self, reason: Option<&'static str>) {
        if self.phase.get() != Phase::Receiving {
            return;
        }
        if let Some(reason) = reason {
            self.failure.set(Some(reason));
        }
        self.phase.set(Phase::Canceling(Instant::now()));
        #[cfg(test)]
        tests::observe_failure(self, reason);
        if unsafe { self.operation.Cancel() }.is_err() && self.failure.get().is_none() {
            self.failure.set(Some("DOWNLOAD_CANCEL_FAILED"));
        }
    }

    fn poll(&self) {
        if self.busy.replace(true) {
            return;
        }
        struct Busy<'a>(&'a Cell<bool>);
        impl Drop for Busy<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _busy = Busy(&self.busy);
        if self.phase.get() == Phase::Done {
            return;
        }
        if self.phase.get() == Phase::Receiving {
            if let Some(reason) = self.failure.get() {
                self.abort(Some(reason));
            } else if self.created.elapsed() >= MAX_TIME {
                self.abort(Some("DOWNLOAD_TIMEOUT"));
            } else if !self
                .owner
                .upgrade()
                .is_some_and(|t| current(&t, self.epoch))
            {
                self.abort(None);
            }
        }
        let progress = self.progress.borrow().clone();
        if progress
            .as_ref()
            .is_some_and(|p| unsafe { p.HasUserCancelled().as_bool() })
        {
            self.abort(None);
        }
        let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
        let state_result = unsafe { self.operation.State(&mut state) };
        if self.phase.get() == Phase::Receiving {
            if state_result.is_err() {
                self.abort(Some("DOWNLOAD_STATE_FAILED"));
            } else if state == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED {
                let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
                let user = unsafe { self.operation.InterruptReason(&mut reason) }.is_ok()
                    && reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED;
                self.abort(if user {
                    None
                } else {
                    Some("DOWNLOAD_INTERRUPTED")
                });
            } else {
                let (mut bytes, mut total) = (-1, -1);
                let valid = unsafe {
                    self.operation.BytesReceived(&mut bytes).is_ok()
                        && self.operation.TotalBytesToReceive(&mut total).is_ok()
                } && total == self.expected
                    && bytes >= self.last_received.get()
                    && bytes <= total;
                if !valid {
                    self.abort(Some("DOWNLOAD_SIZE_MISMATCH"));
                } else {
                    self.last_received.set(bytes);
                    if let Some(p) = progress.as_ref() {
                        if unsafe {
                            p.SetProgress64(
                                (bytes as u64).min((total as u64).saturating_sub(1)),
                                (total as u64).max(1),
                            )
                        }
                        .is_err()
                        {
                            self.abort(Some("DOWNLOAD_SAVE_FAILED"));
                        }
                    }
                    if self.phase.get() == Phase::Receiving
                        && state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED
                        && self.completed_event.get()
                    {
                        // No COM calls between the last epoch/cancel check and the filesystem rename.
                        let current = self
                            .owner
                            .upgrade()
                            .is_some_and(|t| current(&t, self.epoch));
                        if !current || self.phase.get() != Phase::Receiving {
                            self.abort(None);
                        } else if bytes != total {
                            self.abort(Some("DOWNLOAD_SIZE_MISMATCH"));
                        } else {
                            let since = self.commit_started.get().unwrap_or_else(|| {
                                let now = Instant::now();
                                self.commit_started.set(Some(now));
                                now
                            });
                            let committed = self
                                .file
                                .borrow_mut()
                                .as_mut()
                                .ok_or_else(|| windows::core::Error::from(E_FAIL))
                                .and_then(|f| f.commit(total as u64));
                            match committed {
                                Ok(()) => {
                                    self.finish();
                                    return;
                                }
                                Err(error) => {
                                    #[cfg(test)]
                                    eprintln!("synthetic commit HRESULT={:#x}", error.code().0);
                                    // COMPLETED can precede the release of a runtime/scanner handle.
                                    // Retry only local sharing/locking failures, never Resume the Blob.
                                    if matches!(error.code().0 as u32, 0x80070020 | 0x80070021)
                                        && since.elapsed() < CLEANUP_TIME
                                    {
                                        return;
                                    }
                                    self.abort(Some("DOWNLOAD_SAVE_FAILED"));
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Phase::Canceling(since) = self.phase.get() {
            // Cancel is asynchronous. Keep the operation and its callbacks until writing stops.
            if self.terminal.get()
                || state_result.is_ok() && state != COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS
                || state_result.is_err()
            {
                let clean = self
                    .file
                    .borrow_mut()
                    .as_mut()
                    .is_none_or(|f| f.cleanup().is_ok());
                if clean {
                    self.finish();
                    return;
                }
            }
            if since.elapsed() >= CLEANUP_TIME {
                self.failure.set(Some("DOWNLOAD_CLEANUP_FAILED"));
                self.finish();
            }
        }
    }

    fn finish(&self) {
        if self.phase.replace(Phase::Done) == Phase::Done {
            return;
        }
        self.detach();
        let file = self.file.borrow_mut().take();
        let committed = file.as_ref().is_some_and(|file| file.committed);
        drop(file);
        if let Some(t) = self.owner.upgrade() {
            let mut tracked = std::mem::take(&mut *t.downloads.borrow_mut());
            tracked.retain(|op| op != &self.operation);
            t.downloads.borrow_mut().extend(tracked);
        }
        if let Some(reason) = self.failure.take() {
            report(&self.owner, reason);
        } else if committed {
            if let Some(owner) = self.owner.upgrade() {
                (owner.notify)(NativeEvent::DownloadCompleted);
            }
        }
        if let Some(id) = self.timer.take() {
            unsafe {
                let _ = KillTimer(None, id);
            }
            let removed = ACTIVE.with(|jobs| jobs.borrow_mut().remove(&id));
            drop(removed);
        }
    }

    fn detach(&self) {
        if let Some(token) = self.token.take() {
            if unsafe { self.operation.remove_StateChanged(token) }.is_err() {
                self.failure.set(Some("DOWNLOAD_STATE_FAILED"));
            }
        }
        let progress = self.progress.borrow_mut().take();
        if let Some(p) = progress {
            if unsafe { p.StopProgressDialog() }.is_err() {
                self.failure.set(Some("DOWNLOAD_SAVE_FAILED"));
            }
        }
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if self.phase.get() != Phase::Done {
            self.abort(None);
        }
        self.detach();
        if let Some(reason) = self.failure.take() {
            report(&self.owner, reason);
        }
    }
}

unsafe extern "system" fn transfer_tick(_: HWND, _: u32, id: usize, _: u32) {
    let job = ACTIVE.with(|jobs| jobs.borrow().get(&id).cloned());
    if let Some(job) = job {
        job.poll();
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn browser_path(path: &Path) -> Result<Vec<u16>> {
    use std::path::{Component, Prefix};
    let Component::Prefix(prefix) = path.components().next().ok_or(E_FAIL)? else {
        return Err(E_FAIL.into());
    };
    let mut name = wide(path);
    match prefix.kind() {
        // WebView2 takes a browser path. Rust canonicalization's Win32 extended prefix is
        // retained for disk operations only; never turn it into a file URL or a network path.
        Prefix::VerbatimDisk(_) => {
            name.drain(..4);
        }
        Prefix::Disk(_) => {}
        _ => return Err(E_FAIL.into()),
    }
    if !path.is_absolute() || name[..name.len() - 1].contains(&0) {
        return Err(E_FAIL.into());
    }
    Ok(name)
}
fn disk<T>(result: std::io::Result<T>) -> Result<T> {
    result.map_err(|error| {
        windows::core::Error::from_hresult(
            error
                .raw_os_error()
                .map_or(E_FAIL, |code| HRESULT::from_win32(code as u32)),
        )
    })
}
fn absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

struct Staged {
    destination: PathBuf,
    temporary: PathBuf,
    partial: PathBuf,
    // Deny FILE_SHARE_DELETE on every ancestor. A checked path cannot be swapped for a
    // junction/renamed directory while WebView2 writes or we commit/delete by path.
    _directories: Vec<File>,
    committed: bool,
}

impl Staged {
    fn new(path: &Path) -> Result<Self> {
        if !path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(safe_name)
            || wide(path).len() > 4096
        {
            return Err(E_FAIL.into());
        }
        let parent = folder(path.parent().ok_or(E_FAIL)?).map_err(|_| E_FAIL)?;
        let mut directories = Vec::new();
        for ancestor in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let file = disk(
                OpenOptions::new()
                    .access_mode(FILE_GENERIC_READ.0)
                    .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
                    .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
                    .open(ancestor),
            )?;
            let meta = disk(file.metadata())?;
            if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
                return Err(E_FAIL.into());
            }
            directories.push(file);
        }
        if folder(&parent).map_err(|_| E_FAIL)? != parent {
            return Err(E_FAIL.into());
        }
        let destination = parent.join(path.file_name().ok_or(E_FAIL)?);
        if !absent(&destination) {
            return Err(E_FAIL.into());
        }
        let temporary = parent.join(format!(".connector-{}.part", uuid::Uuid::new_v4()));
        let partial = temporary.with_extension("part.crdownload");
        disk(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary),
        )?;
        Ok(Self {
            destination,
            temporary,
            partial,
            _directories: directories,
            committed: false,
        })
    }

    fn commit(&mut self, expected: u64) -> Result<()> {
        if self.committed {
            return Ok(());
        }
        // Chrome must have closed its writer. Pin this exact regular, singly-linked file
        // exclusively, validate the complete size, then rename that handle without replacement.
        let file = disk(
            OpenOptions::new()
                .read(true)
                .access_mode(FILE_GENERIC_WRITE.0 | FILE_READ_ATTRIBUTES.0 | DELETE.0)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&self.temporary),
        )?;
        let meta = disk(file.metadata())?;
        let handle = HANDLE(file.as_raw_handle());
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe {
            GetFileInformationByHandle(handle, &mut info)?;
        }
        if !meta.is_file()
            || meta.file_attributes() & 0x400 != 0
            || meta.len() != expected
            || expected > MAX_BYTES as u64
            || info.nNumberOfLinks != 1
            || !absent(&self.partial)
        {
            return Err(E_FAIL.into());
        }
        disk(file.sync_all())?;
        let name = wide(&self.destination);
        let bytes = offset_of!(FILE_RENAME_INFO, FileName) + name.len() * 2;
        // u64 provides the structure's pointer alignment on both Windows target architectures.
        let mut storage = vec![0u64; bytes.div_ceil(size_of::<u64>())];
        let rename = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        unsafe {
            (*rename).Anonymous.ReplaceIfExists = false;
            (*rename).RootDirectory = HANDLE::default();
            (*rename).FileNameLength = ((name.len() - 1) * 2) as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                (*rename).FileName.as_mut_ptr(),
                name.len(),
            );
            SetFileInformationByHandle(handle, FileRenameInfo, rename.cast(), bytes as u32)?;
        }
        self.committed = true;
        Ok(())
    }

    fn cleanup(&mut self) -> Result<()> {
        if self.committed {
            return Ok(());
        }
        let mut failed = false;
        for path in [&self.partial, &self.temporary] {
            if let Err(e) = fs::remove_file(path) {
                failed |= e.kind() != std::io::ErrorKind::NotFound;
            }
        }
        if failed { Err(E_FAIL.into()) } else { Ok(()) }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = self.cleanup();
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

#[cfg(test)]
#[path = "save/tests.rs"]
mod tests;
