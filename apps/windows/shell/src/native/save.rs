//! All choices, WebView2 operations and manager records belong to this UI STA.
#[path = "save/http.rs"]
mod http;
#[path = "save/intent.rs"]
mod intent;
#[path = "save/protection.rs"]
mod protection;
#[path = "save/queue.rs"]
mod queue;
use super::{
    NativeEvent, NativePane, State,
    platform::{folder, string},
};
pub(super) use http::guard_requests;
pub(super) use http::{ticket_navigation, ticket_window};
pub(super) use intent::{Intents, blob_window, install as install_intent};
pub(crate) use protection::reveal;
use queue::{Item, Status};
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
            WindowsAndMessaging::{GA_ROOT, GetAncestor, KillTimer, SetTimer},
        },
    },
    core::{HRESULT, PCWSTR, Result, w},
};

const MAX_BYTES: i64 = 1024 * 1024 * 1024;
const MAX_TIME: Duration = Duration::from_secs(30 * 60);
const CLEANUP_TIME: Duration = Duration::from_secs(10);

pub(crate) struct Scope {
    server: String,
    active: Rc<dyn Fn() -> bool>,
    proxy: crate::network::BrowserProxy,
}

impl NativePane {
    pub(crate) fn bind_downloads(
        &self,
        server: &str,
        proxy: &crate::network::BrowserProxy,
        active: impl Fn() -> bool + 'static,
    ) {
        let mut scope = self.0.download_scope.borrow_mut();
        if scope.is_none() && crate::partition::valid_id(server) {
            *scope = Some(Scope {
                server: server.to_owned(),
                active: Rc::new(active),
                proxy: proxy.clone(),
            });
        }
    }
}

fn authorized(t: &State) -> bool {
    !t.is_warm()
        && !t.closed.get()
        && t.download_scope
            .borrow()
            .as_ref()
            .is_some_and(|s| (s.active)())
}

pub(crate) fn list() -> serde_json::Value {
    queue::list()
}
pub(crate) fn clear() {
    queue::clear();
}

pub(crate) fn has_active() -> bool {
    live_count() != 0
}

// Cancel -> wait for writer handles and temporary-file cleanup -> exit. Keep pumping the
// STA, including a nested picker, instead of sleeping in Quit or blocking a COM callback.
type Drain = (Instant, Box<dyn FnOnce(bool)>);
thread_local! { static DRAINS: RefCell<BTreeMap<usize,Drain>> = const {RefCell::new(BTreeMap::new())};
static CLEANUP_FAILED: Cell<bool> = const { Cell::new(false) }; }

pub(crate) fn after_cleanup(done: impl FnOnce(bool) + 'static) {
    if !has_active() {
        done(!CLEANUP_FAILED.with(Cell::get));
        return;
    }
    let id = unsafe { SetTimer(None, 0, 50, Some(drain_tick)) };
    if id == 0 {
        done(false);
        return;
    }
    DRAINS.with(|d| {
        d.borrow_mut().insert(id, (Instant::now(), Box::new(done)));
    });
}
unsafe extern "system" fn drain_tick(_: HWND, _: u32, id: usize, _: u32) {
    let clean = !has_active();
    if !clean
        && !DRAINS.with(|d| {
            d.borrow()
                .get(&id)
                .is_some_and(|(at, _)| at.elapsed() > CLEANUP_TIME + Duration::from_secs(1))
        })
    {
        return;
    }
    unsafe {
        let _ = KillTimer(None, id);
    }
    let job = DRAINS.with(|d| d.borrow_mut().remove(&id));
    if let Some((_, done)) = job {
        done(clean && !CLEANUP_FAILED.with(Cell::get));
    }
}

pub(crate) fn forget_server(server: &str) {
    forget(Some(server));
}
pub(crate) fn forget_all() {
    forget(None);
}

fn forget(server: Option<&str>) {
    // Remove records before canceling. Reentrant callbacks cannot republish a forgotten item.
    queue::forget(server);
    http::forget(server);
    let matches = |item: &Item| server.is_none_or(|s| item.server_id == s);
    let pending: Vec<_> = PENDING.with(|m| {
        m.borrow()
            .values()
            .filter(|p| matches(&p.item))
            .cloned()
            .collect()
    });
    let active: Vec<_> = ACTIVE.with(|m| {
        m.borrow()
            .values()
            .filter(|p| matches(&p.item))
            .cloned()
            .collect()
    });
    for p in pending {
        p.stop("DOWNLOAD_SOURCE_CLOSED");
    }
    for j in active {
        j.cancel("DOWNLOAD_SOURCE_CLOSED");
        j.poll();
    }
}

pub(crate) fn cancel_task(id: &str) -> std::result::Result<(), &'static str> {
    let item = queue::lookup(id).ok_or("downloadNotFound")?;
    if item.status.get().terminal() || item.status.get() == Status::Canceling {
        return Ok(());
    }
    if http::cancel_id(id) {
        return Ok(());
    }
    let pending = PENDING.with(|j| j.borrow().values().find(|p| p.item.id == id).cloned());
    if let Some(p) = pending {
        p.stop("DOWNLOAD_USER_CANCELED");
    }
    let job = ACTIVE.with(|j| j.borrow().values().find(|j| j.item.id == id).cloned());
    if let Some(j) = job {
        j.cancel("DOWNLOAD_USER_CANCELED");
        j.poll();
    }
    Ok(())
}

// All COM state lives on the UI STA. No map/RefCell borrow survives a COM call.
// Timer callbacks run after DownloadStarting/StateChanged, never a modal loop in them.
thread_local! {
    static PENDING: RefCell<BTreeMap<usize, Rc<Pending>>> = const { RefCell::new(BTreeMap::new()) };
    static ACTIVE: RefCell<BTreeMap<usize, Rc<Transfer>>> = const { RefCell::new(BTreeMap::new()) };
}

fn finish(owner: &Weak<State>, item: &Item, status: Status, reason: Option<&'static str>) {
    if reason == Some("DOWNLOAD_CLEANUP_FAILED") {
        CLEANUP_FAILED.with(|v| v.set(true));
    }
    if item.finish(status, reason)
        && queue::lookup(&item.id).is_some()
        && let Some(t) = owner.upgrade().filter(|t| authorized(t))
    {
        if status == Status::Failed {
            (t.notify)(NativeEvent::DownloadFailed(
                reason.unwrap_or("DOWNLOAD_SAVE_FAILED"),
            ));
        } else if status == Status::Completed {
            (t.notify)(NativeEvent::DownloadCompleted);
        }
    }
}

// Adapter/provenance failures happen before a transfer exists. Give them the same
// bounded, URL-free history and visible native feedback as an ordinary failed save.
fn failed_intent(owner: &Rc<State>, reason: &'static str) {
    let server = owner
        .download_scope
        .borrow()
        .as_ref()
        .filter(|s| (s.active)())
        .map(|s| s.server.clone());
    let Some(server) = server.filter(|_| !owner.closed.get() && !owner.is_warm()) else {
        return;
    };
    if let Some(item) = Item::new(&server, "blob", "download.bin".into(), None) {
        finish(&Rc::downgrade(owner), &item, Status::Failed, Some(reason));
    } else {
        (owner.notify)(NativeEvent::DownloadFailed(reason));
    }
}

struct Pending {
    item: Rc<Item>,
    owner: Weak<State>,
    epoch: u64,
    args: ICoreWebView2DownloadStartingEventArgs,
    operation: ICoreWebView2DownloadOperation,
    pin: Rc<intent::BlobPin>,
    defer: RefCell<Option<ICoreWebView2Deferral>>,
    canceled: Cell<bool>,
    stopped: Cell<Option<&'static str>>,
    showing: Cell<bool>,
    created: Instant,
    expected: i64,
}

impl Pending {
    fn stop(&self, why: &'static str) {
        if self.canceled.replace(true) {
            return;
        }
        self.stopped.set(Some(why));
        self.item.status.set(Status::Canceling);
        if self.complete(false).is_err() {
            finish(
                &self.owner,
                &self.item,
                Status::Failed,
                Some("DOWNLOAD_CANCEL_FAILED"),
            );
        } else {
            finish(
                &self.owner,
                &self.item,
                if why == "DOWNLOAD_TIMEOUT" {
                    Status::Failed
                } else {
                    Status::Canceled
                },
                Some(why),
            );
        }
        if let Some(t) = self.owner.upgrade() {
            let picker = t.picker.borrow().clone();
            if let Some(d) = picker {
                unsafe {
                    let _ = d.Close(E_ABORT);
                }
            }
        }
    }

    fn complete(&self, allow: bool) -> Result<()> {
        let Some(defer) = self.defer.borrow_mut().take() else {
            return Ok(());
        };
        let cancel = !allow || self.canceled.get();
        if cancel {
            self.pin.release();
        }
        let decision = unsafe { self.args.SetCancel(cancel) };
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
        let _ = self.complete(false);
    }
}

pub(super) fn start(
    owner: &Rc<State>,
    args: ICoreWebView2DownloadStartingEventArgs,
    op: ICoreWebView2DownloadOperation,
) -> Result<()> {
    unsafe {
        args.SetCancel(true)?;
        args.SetHandled(true)?;
    }
    if !owner.interactive() || !current(owner, owner.doc.get()) {
        return Ok(());
    }
    let uri = string(|p| unsafe { op.Uri(p) })?;
    let server = owner
        .download_scope
        .borrow()
        .as_ref()
        .map(|s| s.server.clone())
        .ok_or(E_FAIL)?;
    if !owner.mount.blob(&uri) {
        // The browser may already have sent a GET for an unreviewed URL. Never send a
        // second one. Local firewall 403s for the two supported ticket routes are not jobs.
        if owner.mount.resource(&uri, false)
            && !http::resource_candidate(owner, &uri)
            && let Some(item) = Item::new(&server, "http", "download.bin".into(), None)
        {
            finish(
                &Rc::downgrade(owner),
                &item,
                Status::Failed,
                Some("DOWNLOAD_UNSUPPORTED_RESPONSE"),
            );
        }
        return Ok(());
    }
    let pin = intent::pin(owner, &uri);
    // DownloadStarting has no source-frame API. A one-use native permit can replace
    // the conservative no-iframe fallback, never an origin/referrer or a JS assertion.
    if !intent::consume(owner, &uri) && (owner.download_intents.managed() || !no_frames(owner)) {
        failed_intent(owner, "DOWNLOAD_UNVERIFIED_SOURCE");
        return Ok(());
    }
    pin.hold();
    let mime = string(|p| unsafe { op.MimeType(p) })?;
    if !safe_mime(&mime) {
        if let Some(item) = Item::new(&server, "blob", "download.bin".into(), None) {
            finish(
                &Rc::downgrade(owner),
                &item,
                Status::Failed,
                Some("DOWNLOAD_NOT_ATTACHMENT"),
            );
        }
        return Ok(());
    }
    let mut expected = -1;
    unsafe {
        op.TotalBytesToReceive(&mut expected)?;
    }
    let hint = string(|p| unsafe { args.ResultFilePath(p) }).unwrap_or_default();
    let name = Path::new(&hint)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| safe_name(s))
        .unwrap_or("download.bin")
        .to_owned();
    let Some(item) = Item::new(
        &server,
        "blob",
        name,
        (0..=MAX_BYTES).contains(&expected).then_some(expected),
    ) else {
        return Ok(());
    };
    let weak = Rc::downgrade(owner);
    if !protection::allowed() {
        finish(
            &weak,
            &item,
            Status::Failed,
            Some("DOWNLOAD_POLICY_BLOCKED"),
        );
        return Ok(());
    }
    if owner.picking.get() || live_count() >= 4 {
        finish(&weak, &item, Status::Failed, Some("DOWNLOAD_BUSY"));
        return Ok(());
    }
    if !(-1..=MAX_BYTES).contains(&expected) {
        finish(&weak, &item, Status::Failed, Some("DOWNLOAD_SIZE_LIMIT"));
        return Ok(());
    }
    let defer = unsafe { args.GetDeferral() }
        .inspect_err(|_| finish(&weak, &item, Status::Failed, Some("DOWNLOAD_SAVE_FAILED")))?;
    let task = Rc::new(Pending {
        item,
        owner: weak,
        epoch: owner.doc.get(),
        args,
        operation: op,
        pin,
        defer: RefCell::new(Some(defer)),
        canceled: Cell::new(false),
        stopped: Cell::new(None),
        showing: Cell::new(false),
        created: Instant::now(),
        expected,
    });
    owner.picking.set(true);
    let id = unsafe { SetTimer(None, 0, 100, Some(pick_tick)) };
    if id == 0 {
        finish(
            &task.owner,
            &task.item,
            Status::Failed,
            Some("DOWNLOAD_SAVE_FAILED"),
        );
        return Err(E_FAIL.into());
    }
    owner.timer.set(Some(id));
    PENDING.with(|jobs| {
        jobs.borrow_mut().insert(id, task);
    });
    (owner.notify)(NativeEvent::DownloadStarted);
    Ok(())
}

fn no_frames(t: &State) -> bool {
    t.download_frames.get() == 0 && t.download_scope.borrow().is_some()
}

fn live_count() -> usize {
    PENDING.with(|m| m.borrow().len()) + ACTIVE.with(|m| m.borrow().len()) + http::count()
}

fn valid_progress(expected: Option<i64>, previous: i64, total: i64, bytes: i64) -> bool {
    (-1..=MAX_BYTES).contains(&total)
        && (0..=MAX_BYTES).contains(&bytes)
        && bytes >= previous
        && expected.is_none_or(|e| total == e)
        && (total == -1 || bytes <= total)
}

fn safe_mime(raw: &str) -> bool {
    let kind = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        kind.as_str(),
        "application/octet-stream"
            | "application/zip"
            | "application/x-zip-compressed"
            | "application/pdf"
            | "application/json"
            | "application/jsonl"
            | "application/x-ndjson"
            | "text/plain"
            | "text/markdown"
            | "text/csv"
            | "image/png"
            | "image/jpeg"
            | "image/webp"
    )
}

pub(super) fn cancel(owner: &State) {
    intent::cancel(owner);
    http::cancel_owner(owner);
    if let Some(id) = owner.timer.take() {
        unsafe {
            let _ = KillTimer(None, id);
        }
        let task = PENDING.with(|jobs| jobs.borrow_mut().remove(&id));
        if let Some(task) = task {
            task.stop("DOWNLOAD_SOURCE_CLOSED");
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
        job.cancel("DOWNLOAD_SOURCE_CLOSED");
        job.poll();
    }
}

unsafe extern "system" fn pick_tick(_: HWND, _: u32, id: usize, _: u32) {
    let task = PENDING.with(|jobs| jobs.borrow().get(&id).cloned());
    let Some(task) = task else { return };
    // Show pumps messages. Its repeated timer can only cancel an expired picker.
    if task.showing.replace(true) {
        if task.created.elapsed() >= MAX_TIME {
            task.stop("DOWNLOAD_TIMEOUT");
        } else if !task
            .owner
            .upgrade()
            .is_some_and(|t| authorized(&t) && t.visible_bounds() && t.doc.get() == task.epoch)
        {
            task.stop("DOWNLOAD_SOURCE_CLOSED");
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
                    finish(
                        &task.owner,
                        &task.item,
                        Status::Failed,
                        Some("DOWNLOAD_CANCEL_FAILED"),
                    );
                }
            } else if job.is_none() {
                finish(
                    &task.owner,
                    &task.item,
                    Status::Canceled,
                    Some(task.stopped.get().unwrap_or("DOWNLOAD_USER_CANCELED")),
                );
            }
        }
        Err(_) => {
            let _ = task.complete(false);
            finish(
                &task.owner,
                &task.item,
                Status::Failed,
                Some("DOWNLOAD_SAVE_FAILED"),
            );
        }
    }
}

fn current(t: &State, epoch: u64) -> bool {
    authorized(t)
        && t.navigated.get()
        && t.doc.get() == epoch
        && t.current()
            .and_then(|c| unsafe { c.CoreWebView2().ok() })
            .is_some_and(|core| {
                string(|p| unsafe { core.Source(p) }).is_ok_and(|s| t.mount.document(&s))
            })
        && authorized(t)
        && t.doc.get() == epoch
}

fn choose(task: &Pending, t: &Rc<State>) -> Result<Option<Rc<Transfer>>> {
    if task.canceled.get() || !t.visible_bounds() || !current(t, task.epoch) {
        task.stopped.set(Some("DOWNLOAD_SOURCE_CLOSED"));
        return Ok(None);
    }
    #[cfg(test)]
    if let Some(selection) = tests::selection() {
        return match selection {
            Some(path) => accept(task, t, &path),
            None => Ok(None),
        };
    }
    let hint = task.item.name.borrow().clone();
    match pick_file(t, &hint)? {
        Some(path) => accept(task, t, &path),
        None => Ok(None),
    }
}

fn pick_file(t: &State, hint: &str) -> Result<Option<PathBuf>> {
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
        let wide: Vec<u16> = hint.encode_utf16().chain(Some(0)).collect();
        dialog.SetFileName(PCWSTR(wide.as_ptr()))?;
        t.picker.replace(Some(dialog.clone()));
        let shown = dialog.Show(Some(GetAncestor(t.parent.get(), GA_ROOT)));
        t.picker.borrow_mut().take();
        if let Err(e) = shown {
            return if e.code() == E_ABORT || e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let _owned = CoTaskMemPWSTR::from(name);
        let selected = name.to_string().map_err(|_| E_FAIL)?;
        Ok(Some(PathBuf::from(selected)))
    }
}

fn accept(task: &Pending, t: &Rc<State>, path: &Path) -> Result<Option<Rc<Transfer>>> {
    if task.canceled.get() || !t.visible_bounds() || !current(t, task.epoch) {
        task.stopped.set(Some("DOWNLOAD_SOURCE_CLOSED"));
        return Ok(None);
    }
    let staged = stage(t, path)?;
    let temporary_path = browser_path(&staged.temporary)?;
    let dos = PathBuf::from(std::ffi::OsString::from_wide(
        &temporary_path[..temporary_path.len() - 1],
    ));
    if disk(fs::canonicalize(&dos))? != staged.temporary {
        return Err(E_FAIL.into());
    }
    let job = Rc::new(Transfer {
        item: task.item.clone(),
        owner: Rc::downgrade(t),
        epoch: task.epoch,
        operation: task.operation.clone(),
        pin: task.pin.clone(),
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
        failure: Cell::new(None),
        cancellation: Cell::new("DOWNLOAD_USER_CANCELED"),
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
                                job.abort(interruption(&op));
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
        // The manager owns progress and cancellation. Never expose the temporary name.
        unsafe {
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
        job.abort(Some("DOWNLOAD_SAVE_FAILED"));
        return Err(e);
    }
    if task.canceled.get() || !current(t, task.epoch) {
        job.cancel("DOWNLOAD_SOURCE_CLOSED");
        return Ok(None);
    }
    task.item.name.replace(
        path.file_name()
            .and_then(|n| n.to_str())
            .ok_or(E_FAIL)?
            .to_owned(),
    );
    task.item.status.set(Status::Receiving);
    Ok(Some(job))
}

fn stage(t: &State, path: &Path) -> Result<Staged> {
    let parent = folder(path.parent().ok_or(E_FAIL)?).map_err(|_| E_FAIL)?;
    if t.expected
        .parent()
        .and_then(Path::parent)
        .is_none_or(|private| parent.starts_with(private))
        || !protection::local_disk(&parent)
    {
        return Err(E_FAIL.into());
    }
    let staged = Staged::new(path)?;
    if staged.destination.parent() != Some(parent.as_path()) {
        return Err(E_FAIL.into());
    }
    Ok(staged)
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Receiving,
    Canceling(Instant),
    Done,
}

struct Transfer {
    item: Rc<Item>,
    owner: Weak<State>,
    epoch: u64,
    operation: ICoreWebView2DownloadOperation,
    pin: Rc<intent::BlobPin>,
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
    failure: Cell<Option<&'static str>>,
    cancellation: Cell<&'static str>,
    last_received: Cell<i64>,
}

impl Transfer {
    fn cancel(&self, why: &'static str) {
        if self.phase.get() == Phase::Receiving {
            self.cancellation.set(why);
        }
        self.abort(None);
    }

    fn abort(&self, reason: Option<&'static str>) {
        if self.phase.get() != Phase::Receiving {
            return;
        }
        if let Some(reason) = reason {
            self.failure.set(Some(reason));
        }
        self.phase.set(Phase::Canceling(Instant::now()));
        self.item.status.set(Status::Canceling);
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
                self.cancel("DOWNLOAD_SOURCE_CLOSED");
            }
        }
        let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
        let state_result = unsafe { self.operation.State(&mut state) };
        if self.phase.get() == Phase::Receiving {
            if state_result.is_err() {
                self.abort(Some("DOWNLOAD_STATE_FAILED"));
            } else if state == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED {
                self.abort(interruption(&self.operation));
            } else {
                let (mut bytes, mut total) = (-1, -1);
                let valid = unsafe {
                    self.operation.BytesReceived(&mut bytes).is_ok()
                        && self.operation.TotalBytesToReceive(&mut total).is_ok()
                } && valid_progress(
                    self.item.total.get(),
                    self.last_received.get(),
                    total,
                    bytes,
                );
                if !valid {
                    self.abort(Some(if bytes > MAX_BYTES || total > MAX_BYTES {
                        "DOWNLOAD_SIZE_LIMIT"
                    } else {
                        "DOWNLOAD_SIZE_MISMATCH"
                    }));
                } else {
                    self.last_received.set(bytes);
                    self.item.received.set(bytes);
                    if total >= 0 {
                        self.item.total.set(Some(total));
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
                            self.cancel("DOWNLOAD_SOURCE_CLOSED");
                        } else if !protection::allowed() {
                            self.abort(Some("DOWNLOAD_POLICY_BLOCKED"));
                        } else if total >= 0 && bytes != total {
                            self.abort(Some("DOWNLOAD_SIZE_MISMATCH"));
                        } else {
                            let since = self.commit_started.get().unwrap_or_else(|| {
                                let now = Instant::now();
                                self.commit_started.set(Some(now));
                                self.item.status.set(Status::Checking);
                                now
                            });
                            let committed = self
                                .file
                                .borrow_mut()
                                .as_mut()
                                .ok_or_else(|| windows::core::Error::from(E_FAIL))
                                .and_then(|f| {
                                    f.commit_if(bytes as u64, || {
                                        self.owner.upgrade().is_some_and(|t| {
                                            authorized(&t) && t.doc.get() == self.epoch
                                        }) && self.phase.get() == Phase::Receiving
                                    })
                                });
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
        self.pin.release();
        let file = self.file.borrow_mut().take();
        let committed = file.as_ref().is_some_and(|file| file.committed);
        if committed && let Some(file) = &file {
            self.item.remember_folder(file);
        }
        drop(file);
        if let Some(t) = self.owner.upgrade() {
            let mut tracked = std::mem::take(&mut *t.downloads.borrow_mut());
            tracked.retain(|op| op != &self.operation);
            t.downloads.borrow_mut().extend(tracked);
        }
        if committed {
            finish(&self.owner, &self.item, Status::Completed, None);
        } else if let Some(reason) = self.failure.take() {
            finish(&self.owner, &self.item, Status::Failed, Some(reason));
        } else {
            finish(
                &self.owner,
                &self.item,
                Status::Canceled,
                Some(self.cancellation.get()),
            );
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
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if self.phase.get() != Phase::Done {
            self.abort(None);
        }
        self.detach();
    }
}

fn interruption(op: &ICoreWebView2DownloadOperation) -> Option<&'static str> {
    let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
    if unsafe { op.InterruptReason(&mut reason) }.is_err() {
        return Some("DOWNLOAD_STATE_FAILED");
    }
    match reason {
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED => None,
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_FILE_BLOCKED_BY_POLICY => {
            Some("DOWNLOAD_POLICY_BLOCKED")
        }
        _ => Some("DOWNLOAD_INTERRUPTED"),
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
    initial: Option<(u32, u32, u32)>,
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
        let directories = Self::pin(&parent)?;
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
            initial: None,
            committed: false,
        })
    }

    fn pin(parent: &Path) -> Result<Vec<File>> {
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
        if folder(parent).map_err(|_| E_FAIL)? != parent {
            return Err(E_FAIL.into());
        }
        Ok(directories)
    }

    fn writer(&mut self) -> Result<File> {
        let file = disk(
            OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&self.temporary),
        )?;
        let meta = disk(file.metadata())?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe {
            GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)?;
        }
        if !meta.is_file()
            || meta.file_attributes() & 0x400 != 0
            || meta.len() != 0
            || info.nNumberOfLinks != 1
        {
            return Err(E_FAIL.into());
        }
        self.initial = Some((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ));
        Ok(file)
    }

    #[cfg(test)]
    fn commit(&mut self, expected: u64) -> Result<()> {
        self.commit_if(expected, || true)
    }

    fn commit_if(&mut self, expected: u64, permitted: impl FnOnce() -> bool) -> Result<()> {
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
            || self.initial.is_some_and(|id| {
                id != (
                    info.dwVolumeSerialNumber,
                    info.nFileIndexHigh,
                    info.nFileIndexLow,
                )
            })
            || !absent(&self.partial)
        {
            return Err(E_FAIL.into());
        }
        disk(file.sync_all())?;
        if !permitted() {
            return Err(E_ABORT.into());
        }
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
    connector_app::download::safe_filename(s)
}

#[cfg(test)]
#[path = "save/tests.rs"]
mod tests;
