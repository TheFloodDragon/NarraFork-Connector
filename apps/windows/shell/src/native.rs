//! UI-STA only. Tauri owns the HWND, not the remote WebView2 controller.
#[path = "native/activity.rs"]
mod activity;
#[cfg(test)]
#[path = "native/compatibility_tests.rs"]
mod compatibility_tests;
#[path = "native/desktop.rs"]
pub(crate) mod desktop;
#[path = "native/guard.rs"]
mod guard;
#[path = "native/platform.rs"]
mod platform;
#[path = "native/policy.rs"]
mod policy;
#[path = "native/popup.rs"]
pub mod popup;
#[path = "native/save.rs"]
pub(crate) mod save;
#[path = "native/session.rs"]
pub(crate) mod session;
#[path = "native/shortcuts.rs"]
pub(crate) mod shortcuts;
#[path = "native/sound_owner.rs"]
pub(crate) mod sound_owner;
#[cfg(test)]
#[path = "native/tests.rs"]
mod tests;

use platform::{BrowserHandle, Result};
use policy::Mount;
use std::{
    cell::{Cell, RefCell},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
};
use url::Url;
use webview2_com::{
    BrowserProcessExitedEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::*,
};
use windows::{
    Win32::Foundation::{HWND, RECT},
    core::{BOOL, Interface, PCWSTR},
};

#[derive(Clone, Copy, Debug)]
pub enum NativeEvent {
    BrowserStarted(u32),
    /// The verified controller is ready to start navigating, not a loaded document.
    Ready,
    Failed(&'static str),
    CloseRequested,
    BrowserExited,
    DownloadFailed(&'static str),
    DownloadStarted,
    DownloadCompleted,
    PopupRequested(u128),
    ExternalRequested(u128),
    Shortcut(shortcuts::Action),
    ZoomChanged(f64),
}

pub fn runtime_allowed() -> bool {
    platform::runtime_allowed()
}

pub(crate) fn check_startup_runtime() -> std::result::Result<(), crate::StartupFailure> {
    platform::check_startup_runtime()
}

pub struct NativePane(Rc<State>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaneMode {
    Open,
    Warm,
}

// Keep an ordinary-sized viewport for SPA layout without assigning a visible host slot.
const WARM_VIEWPORT: RECT = RECT {
    left: 0,
    top: 0,
    right: 1024,
    bottom: 720,
};

struct State {
    notify: Box<dyn Fn(NativeEvent) -> bool>,
    mount: Mount,
    mode: Cell<PaneMode>,
    activity: activity::Background,
    sound: sound_owner::Lease,
    proxy_auth: Option<std::sync::Arc<crate::network::HttpProxyAuth>>,
    expected: PathBuf,
    parent: Cell<HWND>,
    bounds: Cell<RECT>,
    closed: Cell<bool>,
    drop_target_enabled: Cell<bool>,
    allowed: Cell<bool>,
    secured: Cell<bool>,
    navigated: Cell<bool>,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    popup: RefCell<Option<Rc<popup::Request>>>,
    downloads: RefCell<Vec<ICoreWebView2DownloadOperation>>,
    download_scope: RefCell<Option<save::Scope>>,
    download_frames: Cell<usize>,
    download_intents: save::Intents,
    session: session::Capture,
    shortcuts: shortcuts::Router,
    browser: RefCell<Option<BrowserHandle>>,
    picker: RefCell<Option<windows::Win32::UI::Shell::IFileSaveDialog>>,
    picking: Cell<bool>,
    timer: Cell<Option<usize>>,
    doc: Cell<u64>,
    // The environment, not the closed controller, delivers the final process-group exit.
    exit: RefCell<Option<(ICoreWebView2Environment5, i64)>>,
}

impl NativePane {
    pub fn create(
        window: &tauri::Window,
        data_path: &Path,
        endpoint: &Url,
        proxy: &crate::network::BrowserProxy,
        on_event: impl Fn(NativeEvent) -> bool + 'static,
    ) -> Result<Self> {
        Self::create_configured(
            platform::parent(window)?,
            data_path,
            endpoint,
            proxy,
            on_event,
        )
    }
    #[cfg(test)]
    fn create_in(
        parent: HWND,
        data_path: &Path,
        endpoint: &Url,
        on_event: impl Fn(NativeEvent) -> bool + 'static,
    ) -> Result<Self> {
        Self::create_configured(
            parent,
            data_path,
            endpoint,
            &crate::network::BrowserProxy::direct(),
            on_event,
        )
    }
    fn create_configured(
        parent: HWND,
        data_path: &Path,
        endpoint: &Url,
        proxy: &crate::network::BrowserProxy,
        on_event: impl Fn(NativeEvent) -> bool + 'static,
    ) -> Result<Self> {
        Self::create_with_mode(parent, data_path, endpoint, proxy, PaneMode::Open, on_event)
    }
    fn create_with_mode(
        parent: HWND,
        data_path: &Path,
        endpoint: &Url,
        proxy: &crate::network::BrowserProxy,
        mode: PaneMode,
        on_event: impl Fn(NativeEvent) -> bool + 'static,
    ) -> Result<Self> {
        if !runtime_allowed() {
            return Err("WEBVIEW_RUNTIME_OVERRIDE");
        }
        let proxy_auth = proxy.credentials()?;
        // WebView2 also reports a URI for origin auth. Keep document and proxy origins distinct.
        if proxy_auth
            .as_ref()
            .is_some_and(|auth| auth.matches_origin(endpoint))
        {
            return Err("proxyOriginConflict");
        }
        let mount = Mount::new(endpoint).ok_or("INVALID_REMOTE_MOUNT")?;
        let expected = platform::folder(data_path)?;
        let data: Vec<u16> = data_path.as_os_str().encode_wide().chain(Some(0)).collect();
        if data[..data.len() - 1].contains(&0) {
            return Err("PROFILE_DIRECTORY_UNSAFE");
        }
        let state = State::new(parent, expected, mount, proxy_auth, mode, on_event);
        let pending = state.clone();
        let done =
            CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, env| {
                if let Some(env) = status.ok().and(env) {
                    if let Err(e) = pending.environment(env) {
                        pending.fail(e);
                    }
                } else {
                    pending.fail("RUNTIME_ENVIRONMENT_FAILED");
                }
                Ok(())
            }));
        let options = CoreWebView2EnvironmentOptions::default();
        unsafe {
            options.set_exclusive_user_data_folder_access(true);
            options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE);
            options.set_allow_single_sign_on_using_os_primary_account(false);
            options.set_are_browser_extensions_enabled(false);
            let options: ICoreWebView2EnvironmentOptions = options.into();
            let arguments: Vec<u16> = proxy.arguments().encode_utf16().chain(Some(0)).collect();
            options
                .SetAdditionalBrowserArguments(PCWSTR(arguments.as_ptr()))
                .map_err(|_| "RUNTIME_PROXY_UNAVAILABLE")?;
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(data.as_ptr()),
                &options,
                &done,
            )
        }
        .map_err(|_| "RUNTIME_ENVIRONMENT_UNAVAILABLE")?;
        Ok(Self(state))
    }
}

impl Drop for NativePane {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl State {
    fn new(
        parent: HWND,
        expected: PathBuf,
        mount: Mount,
        proxy_auth: Option<std::sync::Arc<crate::network::HttpProxyAuth>>,
        mode: PaneMode,
        on_event: impl Fn(NativeEvent) -> bool + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            notify: Box::new(on_event),
            mount,
            mode: Cell::new(mode),
            activity: activity::Background::default(),
            sound: sound_owner::Lease::new(&expected, mode == PaneMode::Open),
            proxy_auth,
            expected,
            parent: Cell::new(parent),
            bounds: Cell::default(),
            closed: Cell::new(false),
            drop_target_enabled: Cell::new(false),
            allowed: Cell::new(false),
            secured: Cell::new(false),
            navigated: Cell::new(false),
            controller: RefCell::default(),
            popup: RefCell::default(),
            downloads: RefCell::default(),
            download_scope: RefCell::default(),
            download_frames: Cell::new(0),
            download_intents: save::Intents::default(),
            session: session::Capture::default(),
            shortcuts: shortcuts::Router::default(),
            browser: RefCell::default(),
            exit: RefCell::default(),
            picker: RefCell::default(),
            picking: Cell::new(false),
            timer: Cell::new(None),
            doc: Cell::new(0),
        })
    }
    fn environment(self: &Rc<Self>, env: ICoreWebView2Environment) -> Result<()> {
        if platform::user_data(&env)? != self.expected {
            return Err("RUNTIME_PROFILE_MISMATCH");
        }
        let env5: ICoreWebView2Environment5 = env.cast().map_err(|_| "RUNTIME_EXIT_UNSUPPORTED")?;
        let ticket = self.clone();
        let mut token = 0;
        unsafe {
            env5.add_BrowserProcessExited(
                &BrowserProcessExitedEventHandler::create(Box::new(move |_, args| {
                    let mut pid = 0;
                    let mut kind = COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND::default();
                    let normal = args.as_ref().is_some_and(|a| {
                        a.BrowserProcessId(&mut pid).is_ok()
                            && a.BrowserProcessExitKind(&mut kind).is_ok()
                            && kind == COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND_NORMAL
                    });
                    let verified = normal
                        && ticket
                            .browser
                            .borrow()
                            .as_ref()
                            .is_some_and(|p| p.pid == pid && p.exited());
                    let registration = ticket.exit.borrow_mut().take();
                    if let Some((e, t)) = registration {
                        let _ = e.remove_BrowserProcessExited(t);
                    }
                    if !ticket.closed.get() {
                        ticket.fail("RUNTIME_PROCESS_EXITED");
                    }
                    if verified {
                        (ticket.notify)(NativeEvent::BrowserExited);
                    }
                    Ok(())
                })),
                &mut token,
            )
        }
        .map_err(|_| "RUNTIME_EXIT_UNSUPPORTED")?;
        self.exit.replace(Some((env5, token)));
        if let Some(pid) = platform::browser_in(&env)? {
            self.announce(pid)?;
        }
        if self.closed.get() {
            if self.browser.borrow().is_none() {
                self.release_unstarted_exit();
            }
            return Ok(());
        }
        let pending = self.clone();
        let environment = env.clone();
        let then = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |hr, controller| {
                if let Some(controller) = hr.ok().and(controller) {
                    pending.controller.replace(Some(controller.clone()));
                    if let Err(e) = pending.configure(&environment, &controller) {
                        pending.fail(e);
                    }
                } else {
                    pending.fail("RUNTIME_CONTROLLER_FAILED");
                }
                Ok(())
            },
        ));
        unsafe { env.CreateCoreWebView2Controller(self.parent.get(), &then) }
            .map_err(|_| "RUNTIME_CONTROLLER_FAILED")
    }
    fn release_unstarted_exit(&self) {
        if let Some((e, t)) = self.exit.borrow_mut().take() {
            unsafe {
                let _ = e.remove_BrowserProcessExited(t);
            }
        }
    }
    fn configure(
        self: &Rc<Self>,
        env: &ICoreWebView2Environment,
        c: &ICoreWebView2Controller,
    ) -> Result<()> {
        unsafe { c.SetIsVisible(false) }.map_err(|_| "RUNTIME_CONTROLLER_FAILED")?;
        let core = unsafe { c.CoreWebView2() }.map_err(|_| "RUNTIME_CONTROLLER_FAILED")?;
        let mut pid = 0;
        unsafe { core.BrowserProcessId(&mut pid) }.map_err(|_| "RUNTIME_PROCESS_UNVERIFIED")?;
        self.announce(pid)?;
        self.live()?;
        platform::profile(&core, &self.expected)?;
        guard::install(self, c, &core, env).map_err(|_| "RUNTIME_SECURITY_UNSUPPORTED")?;
        if self.is_warm() {
            platform::set_renderer_mute(&core, true)?;
            guard::suppress_warm_dialogs(&core)?;
        }
        // The host can move this pane while asynchronous controller creation is in flight.
        unsafe { c.SetParentWindow(self.parent.get()) }.map_err(|_| "NATIVE_REPARENT_FAILED")?;
        self.secured.set(true);
        self.apply_bounds()?;
        self.navigate_if_ready()
    }
    fn navigate_if_ready(self: &Rc<Self>) -> Result<()> {
        self.live()?;
        if !self.allowed.get() || !self.secured.get() || self.navigated.get() {
            return Ok(());
        }
        if self.browser.borrow().as_ref().is_none_or(|p| p.exited()) {
            return Err("RUNTIME_PROCESS_NOT_ALIVE");
        }
        let c = self.current().ok_or("NATIVE_NOT_READY")?;
        let core = unsafe { c.CoreWebView2() }.map_err(|_| "NATIVE_NOT_READY")?;
        // A final owner generation/lock check before any remote navigation. No URL leaves the STA.
        if !(self.notify)(NativeEvent::Ready) {
            return Err("BROWSER_OWNER_REJECTED");
        }
        self.live()?;
        // This includes a normal controller claimed before creation finished. A
        // hidden first navigation must already be inaudible before loading starts.
        if self.is_warm() || !self.visible_bounds() {
            platform::set_renderer_mute(&core, true)?;
        }
        self.navigated.set(true);
        let popup = self.popup.borrow().clone();
        if let Some(request) = popup {
            request.attach(self, &core)?;
            self.popup.borrow_mut().take();
        } else {
            let entry: Vec<u16> = self.mount.entry().encode_utf16().chain(Some(0)).collect();
            unsafe { core.Navigate(PCWSTR(entry.as_ptr())) }
                .map_err(|_| "NATIVE_NAVIGATION_FAILED")?;
        }
        self.apply_bounds()
    }
}

impl NativePane {
    /// Claim this warm controller in place. Layout and normal input still belong to the owner.
    pub(crate) fn promote_warm(&self) -> Result<()> {
        let state = &self.0;
        state.live()?;
        if !state.is_warm() {
            return Ok(());
        }
        let restore = || {
            if !state.secured.get() {
                state.sound.register(&state.expected);
                return Ok(None);
            }
            let core = unsafe { state.current().ok_or("NATIVE_NOT_READY")?.CoreWebView2() }
                .map_err(|_| "NATIVE_NOT_READY")?;
            guard::restore_script_dialogs(&core)?;
            // A claim is not visibility. Stay muted until the host places this tab.
            state.sound.register(&state.expected);
            Ok(Some(core))
        };
        let core = match restore() {
            Ok(core) => core,
            Err(e) => {
                state.fail(e);
                return Err(e);
            }
        };
        state.live()?;
        state.bounds.set(RECT::default());
        state.mode.set(PaneMode::Open);
        if let Some(core) = core {
            sound_owner::offer_current(state, &core);
            shortcuts::activate(state);
        }
        Ok(())
    }
    /// Called by the trusted owner only after durable PID recording.
    pub fn allow_navigation(&self) -> Result<()> {
        self.0.live()?;
        if self.0.browser.borrow().is_none() {
            return Err("BROWSER_NOT_RECORDED");
        }
        self.0.allowed.set(true);
        let result = self.0.navigate_if_ready();
        if let Err(e) = result {
            self.0.fail(e);
        }
        result
    }
    pub fn set_bounds(&self, x: i32, y: i32, w: u32, h: u32) -> Result<()> {
        self.0.live()?;
        let right = x
            .checked_add_unsigned(w)
            .filter(|_| x >= 0)
            .ok_or("INVALID_NATIVE_BOUNDS")?;
        let bottom = y
            .checked_add_unsigned(h)
            .filter(|_| y >= 0)
            .ok_or("INVALID_NATIVE_BOUNDS")?;
        if !self.0.is_warm() {
            self.0.bounds.set(RECT {
                left: x,
                top: y,
                right,
                bottom,
            });
        }
        self.0.apply_bounds()
    }
    pub fn set_parent(&self, window: &tauri::Window) -> Result<()> {
        self.0.live()?;
        let parent = platform::parent(window)?;
        save::cancel(&self.0);
        self.0.bounds.set(RECT::default());
        self.0.apply_bounds()?;
        if let Some(c) = self.0.current() {
            unsafe { c.SetParentWindow(parent) }.map_err(|_| "NATIVE_REPARENT_FAILED")?;
        }
        self.0.parent.set(parent);
        self.parent_moved()
    }
    pub fn parent_moved(&self) -> Result<()> {
        self.0.live()?;
        if let Some(c) = self.0.current() {
            unsafe { c.NotifyParentWindowPositionChanged() }
                .map_err(|_| "NATIVE_POSITION_FAILED")?;
        }
        Ok(())
    }
    pub fn focus(&self) -> Result<()> {
        self.0.live()?;
        if !self.0.interactive() {
            return Err("NATIVE_NOT_VISIBLE");
        }
        let c = self.0.current().ok_or("NATIVE_NOT_READY")?;
        unsafe { c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) }
            .map_err(|_| "NATIVE_FOCUS_FAILED")
    }
    pub fn go_back(&self) -> Result<()> {
        self.0.live()?;
        if self.0.is_warm() || !self.0.navigated.get() {
            return Err("NATIVE_NOT_READY");
        }
        let c = self.0.current().ok_or("NATIVE_NOT_READY")?;
        unsafe {
            let view = c.CoreWebView2().map_err(|_| "NATIVE_NOT_READY")?;
            let mut can = BOOL::default();
            view.CanGoBack(&mut can)
                .map_err(|_| "NATIVE_HISTORY_UNAVAILABLE")?;
            if !can.as_bool() {
                return Err("NO_PREVIOUS_PAGE");
            }
            view.GoBack().map_err(|_| "NATIVE_HISTORY_UNAVAILABLE")
        }
    }
}

impl State {
    fn live(&self) -> Result<()> {
        if self.closed.get() {
            Err("NATIVE_PANE_CLOSED")
        } else {
            Ok(())
        }
    }
    fn current(&self) -> Option<ICoreWebView2Controller> {
        self.controller.borrow().clone()
    }
    fn is_warm(&self) -> bool {
        self.mode.get() == PaneMode::Warm
    }
    fn visible_bounds(&self) -> bool {
        let r = self.bounds.get();
        r.right > r.left && r.bottom > r.top
    }
    fn interactive(&self) -> bool {
        !self.is_warm()
            && !self.closed.get()
            && self.allowed.get()
            && self.secured.get()
            && self.navigated.get()
            && self.visible_bounds()
    }
    fn apply_bounds(self: &Rc<Self>) -> Result<()> {
        let show = self.interactive();
        if show && self.activity.set_running(true) {
            self.refresh_background();
        }
        if let Some(c) = self.current() {
            if self.drop_target_enabled.get() != show {
                if guard::set_drop_target(&c, show).is_err() {
                    self.fail("RUNTIME_SECURITY_UNSUPPORTED");
                    return Err("RUNTIME_SECURITY_UNSUPPORTED");
                }
                self.drop_target_enabled.set(show);
            }
            let bounds = self.activity.viewport(self.bounds.get());
            let mute = |value| {
                let core = unsafe { c.CoreWebView2() }.map_err(|_| "NATIVE_NOT_READY")?;
                platform::set_renderer_mute(&core, value)
            };
            if show {
                unsafe { c.SetBounds(bounds).and_then(|_| c.SetIsVisible(true)) }
                    .map_err(|_| "NATIVE_BOUNDS_FAILED")?;
                mute(false)?;
            } else {
                // Never leave a live hidden renderer audible or reporting visible, even
                // if a caller ignores a failed hide during a tab or tray transition.
                if self.navigated.get()
                    && let Err(reason) = mute(true)
                {
                    self.fail(reason);
                    return Err(reason);
                }
                if unsafe { c.SetIsVisible(false) }.is_err() {
                    self.fail("NATIVE_BOUNDS_FAILED");
                    return Err("NATIVE_BOUNDS_FAILED");
                }
                unsafe { c.SetBounds(bounds) }.map_err(|_| "NATIVE_BOUNDS_FAILED")?;
            }
        }
        if !show && self.activity.wants_suspend() {
            self.refresh_background();
        }
        session::visible(self);
        Ok(())
    }
    fn close(&self) {
        self.closed.set(true);
        session::invalidate(self);
        self.sound.reset(None);
        popup::cancel(self);
        let popup = self.popup.borrow_mut().take();
        drop(popup);
        save::cancel(self);
        let downloads = std::mem::take(&mut *self.downloads.borrow_mut());
        for operation in downloads {
            unsafe {
                let _ = operation.Cancel();
            }
        }
        let controller = self.controller.borrow_mut().take();
        if let Some(controller) = controller {
            if guard::set_drop_target(&controller, false).is_ok() {
                self.drop_target_enabled.set(false);
            }
            unsafe {
                let _ = controller.SetIsVisible(false);
                if let Ok(view) = controller.CoreWebView2() {
                    let _ = platform::set_renderer_mute(&view, true);
                    let _ = view.Stop();
                }
                if controller.Close().is_ok() {
                    self.sound.closed();
                } else {
                    self.sound.close_failed();
                }
            }
        } else {
            self.sound.closed();
        }
    }
    fn fail(&self, why: &'static str) {
        let was_live = !self.closed.get();
        self.close();
        if self.browser.borrow().is_none() {
            self.release_unstarted_exit();
        }
        if was_live {
            (self.notify)(NativeEvent::Failed(why));
        }
    }
    fn announce(&self, pid: u32) -> Result<()> {
        if let Some(existing) = self.browser.borrow().as_ref() {
            return if existing.pid == pid && !existing.exited() {
                Ok(())
            } else {
                Err("RUNTIME_PROCESS_CHANGED")
            };
        }
        self.browser.replace(Some(BrowserHandle::open(pid)?));
        if !(self.notify)(NativeEvent::BrowserStarted(pid)) {
            return Err("BROWSER_OWNER_REJECTED");
        }
        Ok(())
    }
}
