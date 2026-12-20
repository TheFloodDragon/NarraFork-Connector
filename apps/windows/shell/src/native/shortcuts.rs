//! Window-scoped WebView2 accelerators. Only a native key can start a shell action;
//! page code may veto it, but never chooses the action, destination, or owner.
use super::{NativeEvent, NativePane, State, platform};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, DOMContentLoadedEventHandler, FocusChangedEventHandler,
    Microsoft::Web::WebView2::Win32::*, SourceChangedEventHandler,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND},
        UI::{
            Input::KeyboardAndMouse::GetKeyState,
            WindowsAndMessaging::{KillTimer, SetTimer},
        },
    },
    core::{Interface, Result},
};

#[path = "../../../../../crates/policy/src/shortcut.rs"]
mod grammar;
const PAGE: &str = include_str!("shortcut_page.js");
const WINDOW: Duration = Duration::from_millis(450);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Action {
    Save,
    Search,
    NextTab,
    PrevTab,
    CloseTab,
    Downloads,
    Unavailable,
}
const ACTIONS: [Action; 6] = [
    Action::Save,
    Action::Search,
    Action::NextTab,
    Action::PrevTab,
    Action::CloseTab,
    Action::Downloads,
];

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Bindings([String; 6]);
impl Bindings {
    pub(crate) fn new(enabled: bool, keys: [String; 6]) -> Self {
        if !enabled
            || keys
                .iter()
                .enumerate()
                .any(|(i, s)| !grammar::valid(s) || (!s.is_empty() && keys[..i].contains(s)))
        {
            return Self::default();
        }
        Self(keys)
    }
    fn resolve(&self, chord: &str) -> Option<Action> {
        if chord.is_empty() {
            return None;
        }
        self.0.iter().position(|s| s == chord).map(|i| ACTIONS[i])
    }
}

pub(crate) struct Router {
    bindings: RefCell<Bindings>,
    guard: RefCell<Option<Box<dyn Fn() -> bool>>>,
    // Per controller, not a secret or a credential: removing/replacing this property grants no privilege.
    name: String,
    serial: Cell<u64>,
    installed: Cell<Option<u64>>,
    key_ticket: Cell<u64>,
}
impl Default for Router {
    fn default() -> Self {
        Self {
            bindings: Default::default(),
            guard: RefCell::default(),
            name: format!("__nfKeys_{}", uuid::Uuid::new_v4().simple()),
            serial: Cell::new(0),
            installed: Cell::new(None),
            key_ticket: Cell::new(0),
        }
    }
}
fn bump(value: &Cell<u64>) -> u64 {
    let next = value.get().wrapping_add(1);
    value.set(next);
    next
}
fn eligible_route(entry: &str, source: &str) -> bool {
    // The mount/route allowlist is checked separately. No keys or adapter on authentication pages.
    let Some(route) = source.strip_prefix(entry) else {
        return false;
    };
    let route = route
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    !matches!(route.split('/').next(), Some("login" | "oauth"))
        && route != "settings/providers/tokendance/callback"
}
fn authorized(owner: &State) -> Option<ICoreWebView2> {
    if owner.is_warm()
        || owner.closed.get()
        || !owner.secured.get()
        || !owner.allowed.get()
        || !owner.navigated.get()
        || !owner
            .shortcuts
            .guard
            .borrow()
            .as_ref()
            .is_some_and(|guard| guard())
    {
        return None;
    }
    let core = unsafe { owner.current()?.CoreWebView2() }.ok()?;
    let source = platform::string(|p| unsafe { core.Source(p) }).ok()?;
    (owner.mount.document(&source) && eligible_route(owner.mount.entry(), &source)).then_some(core)
}
fn ready(owner: &State) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetForegroundWindow, IsIconic, IsWindowVisible,
    };
    let hwnd = owner.parent.get().0;
    let foreground = unsafe {
        let root = GetAncestor(hwnd, GA_ROOT);
        !root.is_null()
            && GetForegroundWindow() == root
            && IsWindowVisible(hwnd) != 0
            && IsIconic(root) == 0
    };
    foreground
        && owner.interactive()
        && !owner.picking.get()
        && owner.shortcuts.installed.get() == Some(owner.doc.get())
        && authorized(owner).is_some()
}
fn execute(core: &ICoreWebView2, script: String, done: impl FnOnce(u8) + 'static) -> Result<()> {
    platform::evaluate_without_gesture(core, &script, move |n| done(if n <= 3 { n } else { 0 }))
}
fn invoke(router: &Router, mode: u8, action: Action) -> String {
    // Clamp the return in the renderer before crossing COM. Native never receives renderer content.
    format!(
        "(()=>{{if(window!==top)return 0;const f=window['{}'];if(typeof f!=='function')return 0;const n=f({mode},{});return n===1?1:n===2?2:n===3?3:0}})()",
        router.name, action as u8
    )
}
pub(super) fn activate(owner: &Rc<State>) {
    let router = &owner.shortcuts;
    let serial = bump(&router.serial);
    router.installed.set(None);
    let Some(core) = authorized(owner) else {
        return;
    };
    let epoch = owner.doc.get();
    let bindings = router.bindings.borrow().clone();
    // Serialize only policy-validated keys and the host's canonical mount, not page-provided inputs.
    let Ok(keys) = serde_json::to_string(&bindings.0) else {
        return;
    };
    let Ok(entry) = serde_json::to_string(owner.mount.entry()) else {
        return;
    };
    let script = format!("{PAGE}('{}',{keys},{entry})", router.name);
    let owner = Rc::downgrade(owner);
    let _ = execute(&core, script, move |n| {
        if let Some(t) = owner.upgrade().filter(|t| {
            !t.closed.get() && t.doc.get() == epoch && t.shortcuts.serial.get() == serial
        }) {
            t.shortcuts.installed.set((n == 1).then_some(epoch));
        }
    });
}

// AcceleratorKeyPressed is synchronous for a windowed controller. Never wait in it or
// swallow the original key: a terminal, iframe or IME must receive its real, trusted input.
// After returning, consume the short-lived top-document receipt. This is never a listener
// for a web message. JS on its own cannot cause a poll (not even from a first-party frame).
struct Stroke {
    owner: Weak<State>,
    epoch: u64,
    serial: u64,
    ticket: u64,
    action: Action,
    started: Instant,
}
impl Stroke {
    fn current(&self) -> Option<Rc<State>> {
        self.owner.upgrade().filter(|t| {
            self.started.elapsed() <= WINDOW
                && t.doc.get() == self.epoch
                && t.shortcuts.serial.get() == self.serial
                && t.shortcuts.key_ticket.get() == self.ticket
                && ready(t)
        })
    }
}
thread_local! { static QUEUE: RefCell<BTreeMap<usize, Stroke>> = const { RefCell::new(BTreeMap::new()) }; }
fn later(stroke: Stroke, delay: u32) {
    if QUEUE.with(|q| q.borrow().len() >= 64) {
        return;
    }
    let id = unsafe { SetTimer(None, 0, delay, Some(tick)) };
    if id != 0 {
        QUEUE.with(|q| q.borrow_mut().insert(id, stroke));
    }
}
unsafe extern "system" fn tick(_: HWND, _: u32, id: usize, _: u32) {
    let _ = unsafe { KillTimer(None, id) };
    let Some(stroke) = QUEUE.with(|q| q.borrow_mut().remove(&id)) else {
        return;
    };
    let Some(t) = stroke.current() else { return };
    let Some(core) = authorized(&t) else { return };
    let script = invoke(&t.shortcuts, 0, stroke.action);
    let _ = execute(&core, script, move |n| {
        let Some(t) = stroke.current() else { return };
        match n {
            // Pages may only suppress this physical key. No renderer-controlled action ID or argument.
            1 if !matches!(stroke.action, Action::Save | Action::Search) => {
                (t.notify)(NativeEvent::Shortcut(stroke.action));
            }
            3 if matches!(stroke.action, Action::Save | Action::Search) => {
                (t.notify)(NativeEvent::Shortcut(Action::Unavailable));
            }
            0 => later(stroke, 30), // renderer has not processed keydown (or a frame owns it)
            _ => {}
        }
    });
}
fn browser_zoom_key(key: u32, ctrl: bool, alt: bool, shift: bool, win: bool) -> bool {
    ctrl && !alt
        && !win
        && match key {
            0xbb | 0x6b => true, // Ctrl+= / Ctrl++ and numpad +
            0xbd | 0x6d | 0x30 | 0x60 => !shift, // Ctrl+- and Ctrl+0, including numpad
            _ => false,
        }
}
fn physical(key: u32, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<String> {
    if win {
        return None;
    }
    let prefix = match (ctrl, alt, shift) {
        (true, false, false) => "Ctrl+",
        (true, false, true) => "Ctrl+Shift+",
        (false, true, true) => "Alt+Shift+",
        _ => return None,
    };
    let chord = match key {
        9 => format!("{prefix}Tab"),
        48..=57 | 65..=90 => format!("{prefix}{}", char::from_u32(key)?),
        _ => return None,
    };
    grammar::valid(&chord).then_some(chord)
}
pub(super) fn install(
    owner: &Rc<State>,
    controller: &ICoreWebView2Controller,
    core: &ICoreWebView2,
) -> Result<()> {
    let mut token = 0;
    unsafe {
        let weak = Rc::downgrade(owner);
        core.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
            &DOMContentLoadedEventHandler::create(Box::new(move |_, _| {
                if let Some(t) = weak.upgrade() {
                    activate(&t);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(owner);
        core.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |_, args| {
                let mut new_document = windows::core::BOOL::default();
                args.ok_or(E_POINTER)?.IsNewDocument(&mut new_document)?;
                if !new_document.as_bool() {
                    if let Some(t) = weak.upgrade() {
                        // SPA input/filter changes must not reinstall listeners. An auth boundary
                        // or a new document invalidates receipts and gets a fresh installation.
                        if authorized(&t).is_none() {
                            bump(&t.shortcuts.serial);
                            t.shortcuts.installed.set(None);
                        } else if t.shortcuts.installed.get() != Some(t.doc.get()) {
                            activate(&t);
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(owner);
        controller.add_LostFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                if let Some(t) = weak.upgrade() {
                    bump(&t.shortcuts.key_ticket);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let weak = Rc::downgrade(owner);
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let a = args.ok_or(E_POINTER)?;
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                a.KeyEventKind(&mut kind)?;
                if !matches!(
                    kind,
                    COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                        | COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                ) {
                    return Ok(());
                }
                let mut key = 0;
                let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                a.VirtualKey(&mut key)?;
                a.PhysicalKeyStatus(&mut status)?;
                if status.IsKeyReleased.as_bool() {
                    return Ok(());
                }
                let down = |vk| GetKeyState(vk) < 0;
                let (ctrl, alt, shift, win) = (
                    down(0x11),
                    down(0x12),
                    down(0x10),
                    down(0x5b) || down(0x5c),
                );
                let Some(t) = weak.upgrade() else {
                    return Ok(());
                };
                let action = physical(key, ctrl, alt, shift, win)
                    .as_deref()
                    .and_then(|chord| t.shortcuts.bindings.borrow().resolve(chord));
                // Keep browser Save/Find/Reload/DevTools disabled. Only let WebView2 handle
                // zoom, including repeats, before it processes this key. Never SetHandled
                // or read the remote DOM here; the actual factor arrives via ZoomFactorChanged.
                // A configured Ctrl+0 action still owns its key instead of resetting zoom.
                if action.is_none() && browser_zoom_key(key, ctrl, alt, shift, win) {
                    if t.interactive()
                        && !t.picking.get()
                        && t.shortcuts.guard.borrow().as_ref().is_some_and(|guard| guard())
                    {
                        a.cast::<ICoreWebView2AcceleratorKeyPressedEventArgs2>()?
                            .SetIsBrowserAcceleratorKeyEnabled(true)?;
                    }
                    return Ok(());
                }
                let Some(action) = action.filter(|_| !status.WasKeyDown.as_bool()) else {
                    return Ok(());
                };
                // No cross-process focus/DOM requests during synchronous input. tick() rechecks source.
                if !t.interactive()
                    || t.shortcuts.installed.get() != Some(t.doc.get())
                    || t.picking.get()
                {
                    return Ok(());
                }
                later(
                    Stroke {
                        owner: weak.clone(),
                        epoch: t.doc.get(),
                        serial: t.shortcuts.serial.get(),
                        ticket: bump(&t.shortcuts.key_ticket),
                        action,
                        started: Instant::now(),
                    },
                    10,
                );
                Ok(())
            })),
            &mut token,
        )
    }
}
impl NativePane {
    pub(crate) fn set_shortcut_guard(&self, guard: impl Fn() -> bool + 'static) {
        self.0.shortcuts.guard.replace(Some(Box::new(guard)));
        if self.0.shortcuts.installed.get() != Some(self.0.doc.get()) {
            activate(&self.0);
        }
    }
    pub(crate) fn set_shortcuts(&self, bindings: Bindings) {
        if *self.0.shortcuts.bindings.borrow() != bindings {
            self.0.shortcuts.bindings.replace(bindings);
            activate(&self.0);
        }
    }
    /// Trusted manager only; takes a fixed semantic action, never a key, string or script from the page.
    pub(crate) fn page_shortcut(&self, action: Action) -> platform::Result<()> {
        if !matches!(action, Action::Save | Action::Search) {
            return Err("shortcutUnavailable");
        }
        let router = &self.0.shortcuts;
        if router.bindings.borrow().0[action as usize].is_empty() || !ready(&self.0) {
            return Err("shortcutUnavailable");
        }
        let core = authorized(&self.0).ok_or("shortcutUnavailable")?;
        let weak = Rc::downgrade(&self.0);
        let (epoch, serial) = (self.0.doc.get(), router.serial.get());
        execute(&core, invoke(router, 1, action), move |n| {
            if n != 1 {
                if let Some(t) = weak.upgrade().filter(|t| {
                    t.doc.get() == epoch && t.shortcuts.serial.get() == serial && ready(t)
                }) {
                    (t.notify)(NativeEvent::Shortcut(Action::Unavailable));
                }
            }
        })
        .map_err(|_| "shortcutUnavailable")
    }
}
#[cfg(test)]
#[path = "shortcut_tests.rs"]
mod tests;
