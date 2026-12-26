//! A deferred window.open stays on the UI STA; the worker receives only a native nonce.
use super::{
    NativeEvent, NativePane, State, guard,
    platform::{self, string},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::Path,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND},
        UI::WindowsAndMessaging::{KillTimer, SetTimer},
    },
    core::{BOOL, IUnknown, Interface, Result},
};

const MAX_PENDING: usize = 6;
const MAX_TIME: Duration = Duration::from_secs(15);
thread_local! {
    static PENDING: RefCell<BTreeMap<u128, Rc<Request>>> = const { RefCell::new(BTreeMap::new()) };
}

pub(super) struct Request {
    nonce: u128,
    owner: Weak<State>,
    child: RefCell<Weak<State>>,
    epoch: u64,
    source: String,
    target: String,
    args: ICoreWebView2NewWindowRequestedEventArgs,
    defer: RefCell<Option<ICoreWebView2Deferral>>,
    created: Instant,
    timer: Cell<usize>,
    claimed: Cell<bool>,
    done: Cell<bool>,
}

fn same_object<A: Interface, B: Interface>(a: &A, b: &B) -> bool {
    a.cast::<IUnknown>()
        .ok()
        .zip(b.cast::<IUnknown>().ok())
        .is_some_and(|(a, b)| a == b)
}

// A same-origin URL is insufficient: a same-origin child can use exactly the top URL.
// Require the runtime's original initiating frame identity and kind as well.
pub(super) fn top_source(
    owner: &State,
    sender: &ICoreWebView2,
    args: &ICoreWebView2NewWindowRequestedEventArgs,
) -> Result<Option<String>> {
    if !owner.interactive() || owner.popup.borrow().is_some() {
        return Ok(None);
    }
    let epoch = owner.doc.get();
    unsafe {
        let current = owner.current().ok_or(E_POINTER)?.CoreWebView2()?;
        if !same_object(&current, sender) {
            return Ok(None);
        }
        let original = args
            .cast::<ICoreWebView2NewWindowRequestedEventArgs3>()?
            .OriginalSourceFrameInfo()?;
        let frame = original.cast::<ICoreWebView2FrameInfo2>()?;
        let (mut id, mut main) = (0, 0);
        let mut kind = COREWEBVIEW2_FRAME_KIND_UNKNOWN;
        frame.FrameId(&mut id)?;
        frame.FrameKind(&mut kind)?;
        current.cast::<ICoreWebView2_20>()?.FrameId(&mut main)?;
        if id != main || kind != COREWEBVIEW2_FRAME_KIND_MAIN_FRAME {
            return Ok(None);
        }
        let source = string(|p| original.Source(p))?;
        if source != string(|p| current.Source(p))?
            || !owner.mount.document(&source)
            || owner.doc.get() != epoch
            || !owner.interactive()
        {
            return Ok(None);
        }
        Ok(Some(source))
    }
}

fn provenance(
    owner: &State,
    sender: &ICoreWebView2,
    args: &ICoreWebView2NewWindowRequestedEventArgs,
) -> Result<Option<(String, String)>> {
    if !owner.interactive() || owner.popup.borrow().is_some() {
        return Ok(None);
    }
    let mut gesture = BOOL::default();
    unsafe { args.IsUserInitiated(&mut gesture)? };
    if !gesture.as_bool() {
        return Ok(None);
    }
    let Some(source) = top_source(owner, sender, args)? else {
        return Ok(None);
    };
    let target = string(|p| unsafe { args.Uri(p) })?;
    if !(owner.mount.document(&target) || owner.mount.external(&target).is_some()) {
        return Ok(None);
    }
    Ok(Some((source, target)))
}

pub(super) fn request(
    owner: &Rc<State>,
    sender: Option<ICoreWebView2>,
    args: ICoreWebView2NewWindowRequestedEventArgs,
) -> Result<()> {
    // Fail closed also when an API is missing. Only ordinary popups receive a NewWindow.
    if let Err(error) = unsafe { args.SetHandled(true) } {
        owner.fail("POPUP_POLICY_FAILED");
        return Err(error);
    }
    let Some(sender) = sender else {
        return Ok(());
    };
    if super::save::ticket_window(owner, &sender, &args)?
        || super::save::blob_window(owner, &sender, &args)?
    {
        return Ok(());
    }
    let decision = provenance(owner, &sender, &args);
    #[cfg(test)]
    tests::request_decision(owner, &sender, &args, &decision);
    let Ok(Some((source, target))) = decision else {
        return Ok(());
    };
    if !owner.mount.document(&target) {
        super::desktop::offer(owner, source, &target);
        return Ok(());
    }
    let available = PENDING.with(|pending| {
        let pending = pending.borrow();
        pending.len() < MAX_PENDING
            && !pending
                .values()
                .any(|p| std::ptr::eq(p.owner.as_ptr(), Rc::as_ptr(owner)))
    });
    if !available {
        return Ok(());
    }
    let nonce = uuid::Uuid::new_v4().as_u128();
    let defer = unsafe { args.GetDeferral()? };
    let task = Rc::new(Request {
        nonce,
        owner: Rc::downgrade(owner),
        child: RefCell::default(),
        epoch: owner.doc.get(),
        source,
        target,
        args,
        defer: RefCell::new(Some(defer)),
        created: Instant::now(),
        timer: Cell::new(0),
        claimed: Cell::new(false),
        done: Cell::new(false),
    });
    let timer = unsafe { SetTimer(None, 0, 100, Some(tick)) };
    if timer == 0 {
        task.abort();
        return Ok(());
    }
    task.timer.set(timer);
    PENDING.with(|pending| {
        pending.borrow_mut().insert(nonce, task.clone());
    });
    if !(owner.notify)(NativeEvent::PopupRequested(nonce)) {
        task.abort();
    }
    Ok(())
}

impl Request {
    fn valid(&self) -> bool {
        if self.done.get() || self.created.elapsed() >= MAX_TIME {
            return false;
        }
        self.owner.upgrade().is_some_and(|owner| {
            owner.interactive()
                && owner.doc.get() == self.epoch
                && owner.mount.document(&self.target)
                && owner
                    .current()
                    .and_then(|c| unsafe { c.CoreWebView2().ok() })
                    .is_some_and(|c| {
                        string(|p| unsafe { c.Source(p) })
                            .is_ok_and(|s| s == self.source && owner.mount.document(&s))
                    })
        })
    }
    fn finish(&self) -> Result<()> {
        self.done.set(true);
        let timer = self.timer.replace(0);
        if timer != 0 {
            unsafe {
                let _ = KillTimer(None, timer);
            }
        }
        let removed = PENDING.with(|pending| pending.borrow_mut().remove(&self.nonce));
        drop(removed);
        let defer = self.defer.borrow_mut().take();
        if let Some(defer) = defer {
            unsafe {
                defer.Complete()?;
            }
        }
        Ok(())
    }
    fn abort(&self) {
        if self.done.replace(true) {
            return;
        }
        let child = self.child.borrow().upgrade();
        if let Some(child) = child {
            child.fail("POPUP_REQUEST_EXPIRED");
        }
        let _ = unsafe { self.args.SetHandled(true) };
        let _ = self.finish();
    }
    pub(super) fn attach(&self, child: &Rc<State>, core: &ICoreWebView2) -> platform::Result<()> {
        if !self.valid() {
            self.abort();
            return Err("POPUP_REQUEST_EXPIRED");
        }
        let owner = self.owner.upgrade().ok_or("POPUP_OPENER_CLOSED")?;
        let original = unsafe { owner.current().ok_or("POPUP_OPENER_CLOSED")?.CoreWebView2() }
            .map_err(|_| "POPUP_OPENER_CLOSED")?;
        unsafe {
            let source = string(|p| core.Source(p)).map_err(|_| "POPUP_CONTROLLER_UNVERIFIED")?;
            if !source.is_empty() && source != "about:blank" {
                return Err("POPUP_CONTROLLER_ALREADY_NAVIGATED");
            }
            let env = original
                .cast::<ICoreWebView2_2>()
                .and_then(|v| v.Environment())
                .map_err(|_| "POPUP_ENVIRONMENT_UNVERIFIED")?;
            let other_env = core
                .cast::<ICoreWebView2_2>()
                .and_then(|v| v.Environment())
                .map_err(|_| "POPUP_ENVIRONMENT_UNVERIFIED")?;
            if !same_object(&env, &other_env) {
                return Err("POPUP_ENVIRONMENT_MISMATCH");
            }
            let profile = original
                .cast::<ICoreWebView2_13>()
                .and_then(|v| v.Profile())
                .map_err(|_| "POPUP_PROFILE_UNVERIFIED")?;
            let other = core
                .cast::<ICoreWebView2_13>()
                .and_then(|v| v.Profile())
                .map_err(|_| "POPUP_PROFILE_UNVERIFIED")?;
            let path =
                string(|p| profile.ProfilePath(p)).map_err(|_| "POPUP_PROFILE_UNVERIFIED")?;
            let other_path =
                string(|p| other.ProfilePath(p)).map_err(|_| "POPUP_PROFILE_UNVERIFIED")?;
            let (mut private, mut other_private) = (BOOL::default(), BOOL::default());
            profile
                .IsInPrivateModeEnabled(&mut private)
                .map_err(|_| "POPUP_PROFILE_UNVERIFIED")?;
            other
                .IsInPrivateModeEnabled(&mut other_private)
                .map_err(|_| "POPUP_PROFILE_UNVERIFIED")?;
            if path != other_path || private != other_private {
                return Err("POPUP_PROFILE_MISMATCH");
            }
            // No Navigate/ExecuteScript/DOM access on this controller: WebView2 establishes
            // the real WindowProxy, opener and initial navigation when the deferral completes.
            self.args
                .SetNewWindow(core)
                .map_err(|_| "POPUP_BIND_FAILED")?;
            guard::resources(child, core, &env).map_err(|_| "RUNTIME_SECURITY_UNSUPPORTED")?;
            #[cfg(test)]
            tests::after_bind(core, &env);
            self.finish().map_err(|_| "POPUP_COMPLETION_FAILED")?;
        }
        Ok(())
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        let timer = self.timer.replace(0);
        if timer != 0 {
            unsafe {
                let _ = KillTimer(None, timer);
            }
        }
        if let Some(defer) = self.defer.get_mut().take() {
            unsafe {
                let _ = self.args.SetHandled(true);
                let _ = defer.Complete();
            }
        }
    }
}

unsafe extern "system" fn tick(_: HWND, _: u32, id: usize, _: u32) {
    let tasks: Vec<_> = PENDING.with(|pending| {
        pending
            .borrow()
            .values()
            .filter(|p| p.timer.get() == id)
            .cloned()
            .collect()
    });
    for task in tasks {
        if !task.valid() {
            task.abort();
        }
    }
}

pub(super) fn cancel(owner: &State) {
    let tasks: Vec<_> = PENDING.with(|pending| {
        pending
            .borrow()
            .values()
            .filter(|p| {
                std::ptr::eq(p.owner.as_ptr(), owner)
                    || std::ptr::eq(p.child.borrow().as_ptr(), owner)
            })
            .cloned()
            .collect()
    });
    for task in tasks {
        task.abort();
    }
}

pub fn reject(nonce: u128) {
    let task = PENDING.with(|pending| pending.borrow().get(&nonce).cloned());
    if let Some(task) = task {
        task.abort();
    }
}

impl NativePane {
    pub fn popup_pending(&self, nonce: u128) -> bool {
        PENDING
            .with(|pending| pending.borrow().get(&nonce).cloned())
            .is_some_and(|task| {
                std::ptr::eq(task.owner.as_ptr(), Rc::as_ptr(&self.0))
                    && !task.claimed.get()
                    && task.valid()
            })
    }
    pub fn popup_size(&self, nonce: u128) -> Option<(u32, u32)> {
        if !self.popup_pending(nonce) {
            return None;
        }
        let task = PENDING.with(|pending| pending.borrow().get(&nonce).cloned())?;
        unsafe {
            let features = task.args.WindowFeatures().ok()?;
            let mut sized = BOOL::default();
            features.HasSize(&mut sized).ok()?;
            if !sized.as_bool() {
                return Some((1040, 720));
            }
            let (mut width, mut height) = (0, 0);
            features.Width(&mut width).ok()?;
            features.Height(&mut height).ok()?;
            Some((width.clamp(320, 1920), height.clamp(200, 1440)))
        }
    }
    pub(crate) fn create_popup_on(
        &self,
        nonce: u128,
        surface: &super::desktop::Surface,
        path: &Path,
        on_event: impl Fn(NativeEvent) -> bool + 'static,
    ) -> platform::Result<Self> {
        self.create_popup_in(nonce, surface.handle(), path, on_event)
    }
    fn create_popup_in(
        &self,
        nonce: u128,
        parent: HWND,
        path: &Path,
        on_event: impl Fn(NativeEvent) -> bool + 'static,
    ) -> platform::Result<Self> {
        if !self.popup_pending(nonce) {
            return Err("POPUP_REQUEST_EXPIRED");
        }
        let expected = platform::folder(path)?;
        if expected != self.0.expected {
            return Err("POPUP_PROFILE_MISMATCH");
        }
        let env = unsafe {
            self.0
                .current()
                .ok_or("POPUP_OPENER_CLOSED")?
                .CoreWebView2()
                .and_then(|v| v.cast::<ICoreWebView2_2>())
                .and_then(|v| v.Environment())
        }
        .map_err(|_| "POPUP_ENVIRONMENT_UNVERIFIED")?;
        let request = PENDING
            .with(|pending| pending.borrow().get(&nonce).cloned())
            .ok_or("POPUP_REQUEST_EXPIRED")?;
        if request.claimed.replace(true) {
            return Err("POPUP_REQUEST_CLAIMED");
        }
        let state = State::new(
            parent,
            expected,
            self.0.mount.clone(),
            self.0.proxy_auth.clone(),
            super::PaneMode::Open,
            on_event,
        );
        request.child.replace(Rc::downgrade(&state));
        state.popup.replace(Some(request));
        // From here the lease stays until the shared browser's proved exit, even if
        // asynchronous controller creation fails. All earlier Err paths invoked no creation.
        if let Err(error) = state.environment(env) {
            state.fail(error);
        }
        Ok(Self(state))
    }
}

#[cfg(test)]
#[path = "popup/tests.rs"]
mod tests;
