//! Cancel the browser-owned request *before* the wire, then redeem exactly once using a
//! fixed-purpose NF ticket client. Neither a WebView2 download URI nor a redirect is fetched.
use super::*;
use connector_app::download::{DownloadKind, Ticket, TicketError, TicketEvent, TicketReader};
use std::{
    collections::{HashSet, hash_map::RandomState},
    hash::BuildHasher,
};
use windows::core::{BOOL, Interface};

thread_local! {
    static JOBS: RefCell<BTreeMap<usize,Rc<Job>>> = const { RefCell::new(BTreeMap::new()) };
    // No bearer or URL retained. Exhaustion intentionally requires a fresh app session;
    // clearing visible history must never make a live ticket redeemable a second time.
    static SPENT: RefCell<(RandomState,RandomState,HashSet<(u64,u64)>)> = RefCell::new((RandomState::new(),RandomState::new(),HashSet::new()));
}

fn claim(raw: &str) -> bool {
    SPENT.with(|s| {
        let mut s = s.borrow_mut();
        let key = (s.0.hash_one(raw), s.1.hash_one(raw));
        s.2.len() < 8192 && s.2.insert(key)
    })
}

struct Job {
    owner: Weak<State>,
    epoch: u64,
    // Once the native save target is accepted, only this application/server gate owns
    // the transfer. Closing its source tab must not revoke an already admitted file.
    authority: Rc<dyn Fn() -> bool>,
    origin: String,
    handed_off: Cell<bool>,
    item: Rc<Item>,
    reader: TicketReader,
    timer: Cell<usize>,
    busy: Cell<bool>,
    selecting: Cell<bool>,
    done: Cell<bool>,
    stop: Cell<Option<(Status, &'static str)>>,
    attachment: RefCell<Option<protection::Attachment>>,
    created: Instant,
}

fn candidate(t: &State, raw: &str) -> bool {
    let Some(relative) = raw.strip_prefix(t.mount.entry()) else {
        return false;
    };
    let route = relative.split(['?', '#']).next().unwrap_or("");
    matches!(route, "api/fs/download" | "api/storage/export/download")
        || route
            .strip_prefix("api/shares/")
            .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

// Only this private source, constructed after WebView2 proves the real initiating main
// frame, may bypass the conservative whole-page iframe guard. URL/referrer evidence cannot.
enum TicketSource {
    UnknownFrame,
    VerifiedMainFrame,
}

// popup::request has already marked every candidate handled, before any browser GET.
// A ticket issued asynchronously need not retain the original click's user activation.
pub(in crate::native) fn ticket_window(
    t: &Rc<State>,
    sender: &ICoreWebView2,
    args: &ICoreWebView2NewWindowRequestedEventArgs,
) -> Result<bool> {
    let raw = zeroize::Zeroizing::new(string(|p| unsafe { args.Uri(p) })?);
    if !candidate(t, &raw) {
        return Ok(false);
    }
    if super::super::popup::top_source(t, sender, args).is_ok_and(|source| source.is_some()) {
        begin(t, &raw, TicketSource::VerifiedMainFrame);
    }
    // Malformed tickets, child frames and missing provenance APIs stay handled too.
    Ok(true)
}

pub(in crate::native) fn ticket_navigation(
    t: &Rc<State>,
    sender: Option<&ICoreWebView2>,
    args: &ICoreWebView2NavigationStartingEventArgs,
) -> Result<bool> {
    let raw = zeroize::Zeroizing::new(string(|p| unsafe { args.Uri(p) })?);
    if !candidate(t, &raw) {
        return Ok(false);
    }
    unsafe {
        args.SetCancel(true)?;
    }
    if !t.interactive() || !no_frames(t) {
        return Ok(true);
    }
    let (mut redirect, mut gesture) = (BOOL::default(), BOOL::default());
    unsafe {
        args.IsRedirected(&mut redirect)?;
        args.IsUserInitiated(&mut gesture)?;
    }
    let source = sender.and_then(|c| string(|p| unsafe { c.Source(p) }).ok());
    if !redirect.as_bool()
        && gesture.as_bool()
        && source.as_deref().is_some_and(|s| t.mount.document(s))
    {
        begin(t, &raw, TicketSource::UnknownFrame);
    }
    Ok(true)
}

// Handles <a download> which need not raise NavigationStarting. The caller has already
// installed a local response so neither the browser nor its download retries can own this GET.
pub(in crate::native) fn resource_candidate(t: &State, raw: &str) -> bool {
    candidate(t, raw)
}

pub(in crate::native) fn guard_requests(
    t: &Rc<State>,
    core: &ICoreWebView2,
    env: &ICoreWebView2Environment,
) -> Result<()> {
    use webview2_com::{
        FrameCreatedEventHandler, FrameDestroyedEventHandler, WebResourceRequestedEventHandler,
    };
    let owner = Rc::downgrade(t);
    unsafe {
        core.cast::<ICoreWebView2_4>()?.add_FrameCreated(
            &FrameCreatedEventHandler::create(Box::new(move |_, a| {
                if let Some(t) = owner.upgrade() {
                    // A frame created during preload remains part of this controller
                    // when the trusted owner later binds its download scope.
                    t.download_frames
                        .set(t.download_frames.get().saturating_add(1));
                }
                let owner = owner.clone();
                a.ok_or(E_FAIL)?.Frame()?.add_Destroyed(
                    &FrameDestroyedEventHandler::create(Box::new(move |_, _| {
                        if let Some(t) = owner.upgrade() {
                            t.download_frames
                                .set(t.download_frames.get().saturating_sub(1));
                        }
                        Ok(())
                    })),
                    &mut 0,
                )
            })),
            &mut 0,
        )?;
        let owner = Rc::downgrade(t);
        let blocked=env.CreateWebResourceResponse(None,403,w!("Forbidden"),w!("Content-Length: 0\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff"))?;
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |sender, a| {
                let Some(t) = owner.upgrade() else {
                    return Ok(());
                };
                let a = a.ok_or(E_FAIL)?;
                let uri = zeroize::Zeroizing::new(string(|p| a.Request()?.Uri(p))?);
                if !resource_candidate(&t, &uri) {
                    return Ok(());
                }
                if let Err(e) = a.SetResponse(&blocked) {
                    t.fail("RUNTIME_RESOURCE_POLICY_FAILED");
                    return Err(e);
                }
                if let Some(core) = sender
                    && t.interactive()
                    && no_frames(&t)
                {
                    resource(&t, &core, &a, &uri)?;
                }
                Ok(())
            })),
            &mut 0,
        )
    }
}

pub(in crate::native) fn resource(
    t: &Rc<State>,
    core: &ICoreWebView2,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    raw: &str,
) -> Result<()> {
    // URL/referrer evidence cannot prove the initiating frame, even for direct callers.
    if !t.interactive() || !no_frames(t) {
        return Ok(());
    }
    let req = unsafe { args.Request()? };
    let mut kind = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS::default();
    unsafe {
        args.cast::<ICoreWebView2WebResourceRequestedEventArgs2>()?
            .RequestedSourceKind(&mut kind)?;
    }
    if kind != COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT
        || string(|p| unsafe { req.Method(p) })? != "GET"
    {
        return Ok(());
    }
    let now = string(|p| unsafe { core.Source(p) })?;
    // Browser-supplied referrer is corroboration of the initiating private NF page. No
    // Authorization or Cookie value is accessed; an absent/stripped referrer is not authority.
    let headers = unsafe { req.Headers()? };
    let referrer = string(|p| unsafe { headers.GetHeader(w!("Referer"), p) }).unwrap_or_default();
    if t.mount.document(&now)
        && t.mount.document(&referrer)
        && now.split('#').next() == referrer.split('#').next()
    {
        begin(t, raw, TicketSource::UnknownFrame);
    }
    Ok(())
}

fn begin(t: &Rc<State>, raw: &str, source: TicketSource) {
    let epoch = t.doc.get();
    if !t.interactive()
        || matches!(source, TicketSource::UnknownFrame) && !no_frames(t)
        || !current(t, epoch)
    {
        return;
    }
    // Exact shares are save-only responses, not trusted private documents/resources.
    // Keep public_path closed; classification uses the shared canonical mount parser.
    let Some(kind @ (DownloadKind::FsTicket | DownloadKind::ExportTicket | DownloadKind::Share)) =
        DownloadKind::parse(t.mount.entry(), raw)
    else {
        return;
    };
    let Some(ticket) = Ticket::parse(t.mount.entry(), raw) else {
        return;
    };
    let Some((server, route, authority)) = t
        .download_scope
        .borrow()
        .as_ref()
        .map(|s| (s.server.clone(), s.proxy.download_route(), s.active.clone()))
    else {
        return;
    };
    if matches!(kind, DownloadKind::FsTicket | DownloadKind::ExportTicket) && !claim(raw) {
        return;
    }
    let Some(item) = Item::new(&server, "http", "download.bin".into(), None) else {
        return;
    };
    let owner = Rc::downgrade(t);
    let fail = |code| finish(&owner, &item, Status::Failed, Some(code));
    let Ok(origin) = url::Url::parse(t.mount.entry()).map(|u| u.origin().ascii_serialization())
    else {
        fail("DOWNLOAD_UNSUPPORTED_RESPONSE");
        return;
    };
    let Ok((proxy, credentials)) = route else {
        fail("DOWNLOAD_INTERRUPTED");
        return;
    };
    if !protection::allowed() {
        fail("DOWNLOAD_POLICY_BLOCKED");
        return;
    }
    if live_count() >= 4 || t.picking.get() {
        fail("DOWNLOAD_BUSY");
        return;
    }
    let timer = unsafe { SetTimer(None, 0, 100, Some(tick)) };
    if timer == 0 {
        fail("DOWNLOAD_SAVE_FAILED");
        return;
    }
    let Ok(reader) = ticket.start_with_credentials(proxy, credentials) else {
        unsafe {
            let _ = KillTimer(None, timer);
        }
        fail("DOWNLOAD_INTERRUPTED");
        return;
    };
    let job = Rc::new(Job {
        owner,
        epoch,
        authority,
        origin,
        handed_off: Cell::new(false),
        item,
        reader,
        timer: Cell::new(timer),
        busy: Cell::new(false),
        selecting: Cell::new(false),
        done: Cell::new(false),
        stop: Cell::new(None),
        attachment: RefCell::default(),
        created: Instant::now(),
    });
    JOBS.with(|j| {
        j.borrow_mut().insert(timer, job);
    });
    (t.notify)(NativeEvent::DownloadStarted);
}

pub(super) fn count() -> usize {
    JOBS.with(|j| j.borrow().len())
}
fn jobs(f: impl Fn(&Job) -> bool) -> Vec<Rc<Job>> {
    JOBS.with(|m| m.borrow().values().filter(|j| f(j)).cloned().collect())
}
pub(super) fn cancel_id(id: &str) -> bool {
    let mut found = false;
    for j in jobs(|j| j.item.id == id) {
        found = true;
        j.stop(Status::Canceled, "DOWNLOAD_USER_CANCELED");
    }
    found
}
pub(super) fn cancel_owner(t: &State) {
    for j in jobs(|j| std::ptr::eq(j.owner.as_ptr(), t) && !j.handed_off.get()) {
        j.stop(Status::Canceled, "DOWNLOAD_SOURCE_CLOSED");
    }
}
pub(super) fn forget(server: Option<&str>) {
    for j in jobs(|j| server.is_none_or(|s| j.item.server_id == s)) {
        j.stop(Status::Canceled, "DOWNLOAD_SOURCE_CLOSED");
    }
}
unsafe extern "system" fn tick(_: HWND, _: u32, id: usize, _: u32) {
    let j = JOBS.with(|m| m.borrow().get(&id).cloned());
    if let Some(j) = j {
        j.poll();
    }
}

impl Job {
    fn stop(&self, status: Status, why: &'static str) {
        if self.done.get() || self.stop.get().is_some() {
            return;
        }
        self.stop.set(Some((status, why)));
        self.item.status.set(Status::Canceling);
        self.reader.cancel();
        if self.selecting.get()
            && let Some(t) = self.owner.upgrade()
        {
            let picker = t.picker.borrow().clone();
            if let Some(p) = picker {
                unsafe {
                    let _ = p.Close(E_ABORT);
                }
            }
        }
    }

    // Keep both native dialogs inside the same visible, cancelable selection. Once
    // the writer is handed off there may no longer be a source window to prompt on.
    fn select(
        &self,
        t: &State,
        hint: &str,
    ) -> std::result::Result<protection::Attachment, (Status, &'static str)> {
        let canceled = (Status::Canceled, "DOWNLOAD_USER_CANCELED");
        let failed = (Status::Failed, "DOWNLOAD_SAVE_FAILED");
        let blocked = (Status::Failed, "DOWNLOAD_POLICY_BLOCKED");
        #[cfg(test)]
        let (selection, synthetic_picker) = match tests::selection() {
            Some(path) => (Ok(path), true),
            None => (pick_file(t, hint), false),
        };
        #[cfg(not(test))]
        let selection = pick_file(t, hint);
        let path = selection.map_err(|_| failed)?.ok_or(canceled)?;
        if !current(t, self.epoch) || !t.visible_bounds() || self.stop.get().is_some() {
            return Err((Status::Canceled, "DOWNLOAD_SOURCE_CLOSED"));
        }
        let staged = stage(t, &path).map_err(|_| failed)?;
        if !protection::allowed() {
            return Err(blocked);
        }
        protection::Attachment::prepare(staged, &self.origin, |target| {
            #[cfg(test)]
            if synthetic_picker {
                return Ok(ATTACHMENT_ACTION_SAVE);
            }
            unsafe { target.Prompt(GetAncestor(t.parent.get(), GA_ROOT), ATTACHMENT_PROMPT_SAVE) }
        })
        .map_err(|_| blocked)?
        .ok_or(canceled)
    }

    fn poll(&self) {
        if self.done.get() {
            return;
        }
        let owner = self.owner.upgrade();
        if self.created.elapsed() >= MAX_TIME {
            self.stop(Status::Failed, "DOWNLOAD_TIMEOUT");
        }
        if !(self.authority)()
            || (!self.handed_off.get()
                && owner.as_ref().is_none_or(|t| {
                    !authorized(t)
                        || t.doc.get() != self.epoch
                        || self.selecting.get() && !t.visible_bounds()
                }))
        {
            self.stop(Status::Canceled, "DOWNLOAD_SOURCE_CLOSED");
        }
        if self.busy.replace(true) {
            return;
        }
        struct Idle<'a>(&'a Cell<bool>);
        impl Drop for Idle<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _idle = Idle(&self.busy);
        self.item.received.set(self.reader.received() as i64);
        match self.reader.poll() {
            Ok(None) => {}
            Ok(Some(TicketEvent::Headers(meta, ready))) => {
                if self.stop.get().is_some() {
                    return;
                }
                let Some(t) = owner else {
                    self.stop(Status::Canceled, "DOWNLOAD_SOURCE_CLOSED");
                    return;
                };
                if !current(&t, self.epoch) || !t.visible_bounds() {
                    self.stop(Status::Canceled, "DOWNLOAD_SOURCE_CLOSED");
                    return;
                }
                let hint = meta
                    .filename
                    .as_deref()
                    .filter(|s| safe_name(s))
                    .unwrap_or("download.bin");
                self.item.name.replace(hint.to_owned());
                self.item.total.set(meta.total.map(|n| n as i64));
                if t.picking.replace(true) {
                    self.stop(Status::Failed, "DOWNLOAD_BUSY");
                    return;
                }
                self.selecting.set(true);
                let selection = self.select(&t, hint);
                self.selecting.set(false);
                t.picking.set(false);
                if self.stop.get().is_some() {
                    return;
                }
                let mut attachment = match selection {
                    Ok(attachment) => attachment,
                    Err((status, reason)) => {
                        self.stop(status, reason);
                        return;
                    }
                };
                if !current(&t, self.epoch) || !t.visible_bounds() || self.stop.get().is_some() {
                    self.stop(Status::Canceled, "DOWNLOAD_SOURCE_CLOSED");
                    return;
                }
                let result = (|| -> Result<()> {
                    let writer = attachment.staged.writer()?;
                    self.item.name.replace(
                        attachment
                            .staged
                            .destination
                            .file_name()
                            .and_then(|n| n.to_str())
                            .ok_or(E_FAIL)?
                            .to_owned(),
                    );
                    self.attachment.replace(Some(attachment));
                    ready.accept(writer).map_err(|_| E_FAIL)?;
                    Ok(())
                })();
                if result.is_err() {
                    self.stop(Status::Failed, "DOWNLOAD_SAVE_FAILED");
                } else {
                    self.handed_off.set(true);
                    self.item.status.set(Status::Receiving);
                }
            }
            Ok(Some(TicketEvent::End(result))) => {
                if let Some((status, why)) = self.stop.get() {
                    self.end(status, Some(why));
                    return;
                }
                if let Err(e) = result {
                    self.end(Status::Failed, Some(reason(e)));
                    return;
                }
                if !self.handed_off.get() || !(self.authority)() {
                    self.end(Status::Canceled, Some("DOWNLOAD_SOURCE_CLOSED"));
                    return;
                }
                self.item.status.set(Status::Checking);
                let Some(mut attachment) = self.attachment.borrow_mut().take() else {
                    self.end(Status::Failed, Some("DOWNLOAD_SAVE_FAILED"));
                    return;
                };
                let checked = protection::allowed() && attachment.scan().is_ok();
                let staged = &mut attachment.staged;
                let outcome = if let Some(stop) = self.stop.get() {
                    (stop.0, Some(stop.1))
                } else if !(self.authority)() {
                    (Status::Canceled, Some("DOWNLOAD_SOURCE_CLOSED"))
                } else if !checked {
                    (Status::Failed, Some("DOWNLOAD_POLICY_BLOCKED"))
                } else if staged
                    .commit_if(self.reader.received(), || {
                        (self.authority)() && self.stop.get().is_none()
                    })
                    .is_err()
                {
                    (Status::Failed, Some("DOWNLOAD_SAVE_FAILED"))
                } else {
                    self.item.remember_folder(staged);
                    (Status::Completed, None)
                };
                self.attachment.replace(Some(attachment));
                self.end(outcome.0, outcome.1);
            }
            Err(e) => {
                let (status, why) = self.stop.get().unwrap_or((Status::Failed, reason(e)));
                self.end(status, Some(why));
            }
        }
    }
    fn end(&self, mut status: Status, mut why: Option<&'static str>) {
        if self.done.replace(true) {
            return;
        }
        let timer = self.timer.replace(0);
        unsafe {
            let _ = KillTimer(None, timer);
        }
        let removed = JOBS.with(|j| j.borrow_mut().remove(&timer));
        drop(removed);
        if let Some(mut attachment) = self.attachment.borrow_mut().take()
            && attachment.staged.cleanup().is_err()
        {
            status = Status::Failed;
            why = Some("DOWNLOAD_CLEANUP_FAILED");
        }
        finish(&self.owner, &self.item, status, why);
    }
}

fn reason(e: TicketError) -> &'static str {
    match e {
        TicketError::Limit => "DOWNLOAD_SIZE_LIMIT",
        TicketError::Timeout => "DOWNLOAD_TIMEOUT",
        TicketError::WrongContentType | TicketError::HttpStatus(_) | TicketError::Redirect => {
            "DOWNLOAD_NOT_ATTACHMENT"
        }
        TicketError::Protocol => "DOWNLOAD_SIZE_MISMATCH",
        TicketError::ServiceUnavailable => "DOWNLOAD_SAVE_FAILED",
        _ => "DOWNLOAD_INTERRUPTED",
    }
}
