//! UI-STA registry. Tauri owns the window and local manager; each remote pane owns a separate native clipping HWND and WebView2 controller.
use crate::{
    app::{Host, Job, Server},
    native::{
        NativeEvent, NativePane,
        desktop::Surface,
        shortcuts::{Action, Bindings},
    },
    network::BrowserProxy,
    preload::{Binding, RenderMode, Reservation},
};
use serde::Serialize;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::Path,
    rc::Rc,
    sync::atomic::Ordering,
};
use tauri::{AppHandle, Manager, Window, WindowBuilder};

type R<T> = Result<T, &'static str>;
pub const WORK: &str = "workspace";
pub const MANAGER: &str = "manager";
const ERR: &str = "nativeWindowUnavailable";
// Shared with the fixed CSS track in desktop-tabs.css. A remote controller has no API for this inset.
const TAB_STRIP_DIP: f64 = 44.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Slot {
    Left,
    Right,
}
impl Slot {
    pub fn parse(s: Option<&str>) -> R<Self> {
        match s {
            None | Some("left") => Ok(Self::Left),
            Some("right") => Ok(Self::Right),
            _ => Err("invalidSlot"),
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub pane_id: String,
    pub server_id: String,
    pub auth_epoch: u64,
    pub slot: Slot,
    pub detached: bool,
    pub main_tab: bool,
    pub active: bool,
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_error: Option<&'static str>,
}
struct Pane {
    info: Info,
    window: Window,
    server: Server,
    view: Option<NativePane>, // must drop before the clipping HWND
    surface: Surface,
    host: Host,
    proxy: BrowserProxy,
    generation: u64,
}
impl Pane {
    fn relocate(&mut self, window: Window, slot: Slot) {
        let main_tab = window.label() == MANAGER;
        self.info.main_tab = main_tab;
        self.info.detached = !main_tab && window.label() != WORK;
        self.info.slot = slot;
        self.info.active = !main_tab;
        self.window = window;
    }
    fn live(&self) -> bool {
        self.host.active(self.generation)
    }
    fn exposed(&self) -> bool {
        self.live() && (!self.info.main_tab || self.info.active) && self.surface.shown()
    }
    fn visible(&self) -> bool {
        self.info.ready && self.view.is_some() && self.exposed()
    }
}

#[derive(Clone)]
pub(crate) struct WarmInfo {
    pub pane_id: String,
    pub reservation: Reservation,
}
struct WarmPane {
    pane: Pane,
    reservation: Reservation,
    adopted: Rc<Cell<bool>>,
}
impl WarmPane {
    fn current(&self) -> bool {
        self.pane.live() && self.pane.host.preload_current(&self.reservation)
    }
}

struct Panes {
    items: BTreeMap<String, Pane>,
    order: Vec<String>,
    focus: Option<String>,
    last_viewed: Option<String>,
    warm: Option<WarmPane>, // not a registered pane before an explicit open
    render_mode: RenderMode,
    ratio: u32,
}
thread_local! { static UI: RefCell<Panes> = const { RefCell::new(Panes::new()) }; }
impl Panes {
    const fn new() -> Self {
        Self {
            items: BTreeMap::new(),
            order: Vec::new(),
            focus: None,
            last_viewed: None,
            warm: None,
            render_mode: RenderMode::Off,
            ratio: 50,
        }
    }
    fn insert(&mut self, p: Pane) {
        let id = p.info.pane_id.clone();
        let main_tab = p.info.main_tab;
        self.order.push(id.clone());
        self.items.insert(id.clone(), p);
        if main_tab {
            self.select(Some(&id));
        } else {
            self.focus = Some(id);
        }
    }
    fn can_prepare_warm(&self, id: &str, server_id: &str) -> bool {
        self.warm.is_none()
            && !self.items.contains_key(id)
            && !self.items.values().any(|p| p.server.id == server_id)
    }
    fn hide(&self, p: &Pane) {
        if let Some(v) = &p.view {
            let _ = v.hide_on(&p.surface);
            let is_current = self.last_viewed.as_deref() == Some(p.info.pane_id.as_str());
            v.set_background_running(p.live() && self.render_mode.keeps_hidden(is_current));
        } else {
            p.surface.hide();
        }
    }
    fn reconcile_hidden(&self) {
        for p in self.items.values().filter(|p| !p.exposed()) {
            self.hide(p);
        }
    }
    fn remember_viewed(&mut self, id: &str) {
        if self.last_viewed.as_deref() != Some(id) {
            self.last_viewed = Some(id.to_owned());
            if self.render_mode == RenderMode::Current {
                self.reconcile_hidden();
            }
        }
    }
    fn select(&mut self, id: Option<&str>) {
        for (key, p) in &mut self.items {
            if p.info.main_tab {
                p.info.active = Some(key.as_str()) == id;
            }
        }
        self.focus = id.map(str::to_owned);
    }
    fn tab_ids(&self) -> Vec<String> {
        self.order
            .iter()
            .filter(|id| self.items.get(*id).is_some_and(|p| p.info.main_tab))
            .cloned()
            .collect()
    }
    fn fallback(&mut self, old: &[String], removed: Option<&str>) {
        if let Some(id) = removed {
            let adjacent = neighbour(old, id, |k| {
                self.items.get(k).is_some_and(|p| p.info.main_tab)
            });
            self.select(adjacent.as_deref());
        }
        for id in [&mut self.focus, &mut self.last_viewed] {
            if id.as_ref().is_some_and(|k| !self.items.contains_key(k)) {
                *id = None;
            }
        }
    }
}
fn preferred<'a>(
    last: Option<&'a str>,
    order: &'a [String],
    eligible: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    last.filter(|id| eligible(id)).or_else(|| {
        order
            .iter()
            .rev()
            .map(String::as_str)
            .find(|id| eligible(id))
    })
}
fn neighbour(tabs: &[String], removed: &str, keep: impl Fn(&str) -> bool) -> Option<String> {
    let index = tabs.iter().position(|t| t == removed)?;
    tabs[index + 1..]
        .iter()
        .chain(tabs[..index].iter().rev())
        .find(|t| keep(t))
        .cloned()
}
fn title(s: &Server, slot: Slot, main_tab: bool) -> String {
    let clean = |v: &str| {
        v.chars()
            .filter(|c| {
                !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            .take(96)
            .collect::<String>()
    };
    let location = if main_tab {
        "NF"
    } else if slot == Slot::Left {
        "A"
    } else {
        "B"
    };
    let account = s
        .user_id
        .as_deref()
        .map(|u| format!("Connector account: {}  |  ", clean(u)))
        .unwrap_or_default();
    format!(
        "  {location}  |  {}  |  {account}Page identity unverified",
        clean(&s.name)
    )
}
pub fn make_window(app: &AppHandle, label: &str) -> R<Window> {
    if let Some(w) = app.get_window(label) {
        return Ok(w);
    }
    if label == MANAGER {
        return Err(ERR);
    }
    WindowBuilder::new(app, label)
        .title("NarraFork Connector | Workspace")
        .inner_size(1040., 720.)
        .min_inner_size(320., 200.)
        .visible(false)
        .center()
        .build()
        .map_err(|_| ERR)
}
fn geometry(w: u32, h: u32, ratio: u32, both: bool, slot: Slot) -> (i32, u32, u32, u32) {
    let split = (u64::from(w) * u64::from(ratio.clamp(20, 80)) / 100) as u32;
    let (x, width) = match (both, slot) {
        (true, Slot::Left) => (0, split.saturating_sub(1)),
        (true, Slot::Right) => (split as i32, w - split),
        _ => (0, w),
    };
    // Status controls overlay the native content; they never reserve a browser inset.
    (x, width, 0, h)
}
fn inset(label: &str, h: u32, dpi: f64) -> u32 {
    if label == MANAGER {
        ((TAB_STRIP_DIP * dpi).ceil() as u32).min(h)
    } else {
        0
    }
}
fn layout(s: &Panes, w: &Window) -> R<()> {
    let members: Vec<_> = s
        .items
        .values()
        .filter(|p| p.window.label() == w.label())
        .collect();
    if members.is_empty() {
        return Ok(());
    }
    let (Ok(size), Ok(scale), Ok(shown), Ok(minimized)) = (
        w.inner_size(),
        w.scale_factor(),
        w.is_visible(),
        w.is_minimized(),
    ) else {
        for p in members {
            s.hide(p);
        }
        return Err(ERR);
    };
    let y = inset(w.label(), size.height, scale);
    let h = size.height - y;
    let status_height = (31. * scale).round().clamp(1., 256.) as u32;
    let position = |p: &Pane| {
        (shown && !minimized && p.live() && (!p.info.main_tab || p.info.active))
            .then(|| {
                geometry(
                    size.width,
                    h,
                    s.ratio,
                    w.label() == WORK && members.len() > 1,
                    p.info.slot,
                )
            })
            .filter(|(_, width, _, height)| *width > 0 && *height > 0)
    };
    // Zero bounds and hide the clip before switching tabs or trying to suspend the renderer.
    for p in members.iter().filter(|p| position(p).is_none()) {
        s.hide(p);
    }
    let mut result = Ok(());
    for p in &members {
        if let Some((x, width, top, height)) = position(p) {
            let placed = (|| {
                p.surface.set_ready(p.info.ready);
                if let Some(v) = &p.view {
                    v.set_background_running(true);
                    v.set_bounds(0, top as i32, width, height)?;
                }
                p.surface.place(x, y, width, h, status_height)
            })();
            if placed.is_err() {
                s.hide(p);
                if result.is_ok() {
                    result = placed;
                }
            }
        }
    }
    result
}
pub fn relayout(w: &Window) {
    UI.with(|c| {
        if let Ok(s) = c.try_borrow() {
            let _ = layout(&s, w);
            for p in s.items.values().filter(|p| p.window.label() == w.label()) {
                if let Some(v) = &p.view {
                    let _ = v.parent_moved();
                }
            }
        }
    });
}
pub(crate) fn set_render_mode(mode: RenderMode) {
    UI.with(|c| {
        let mut s = c.borrow_mut();
        s.render_mode = mode;
        s.reconcile_hidden();
    });
}
pub(crate) fn note_window_focus(w: &Window) {
    relayout(w);
    UI.with(|c| {
        let Ok(mut s) = c.try_borrow_mut() else {
            return;
        };
        let eligible = |id: &str| {
            s.items
                .get(id)
                .is_some_and(|p| p.window.label() == w.label() && p.view.is_some() && p.exposed())
        };
        let prior = s
            .focus
            .as_deref()
            .filter(|id| eligible(id))
            .or(s.last_viewed.as_deref());
        if let Some(id) = preferred(prior, &s.order, eligible).map(str::to_owned) {
            s.remember_viewed(&id);
        }
    });
}
pub fn geometry_state() -> serde_json::Value {
    UI.with(|c| {
        let s = c.borrow();
        serde_json::json!({"ratio":s.ratio,"focusedPane":s.focus})
    })
}
pub fn list() -> Vec<Info> {
    UI.with(|c| {
        let s = c.borrow();
        s.order
            .iter()
            .filter_map(|k| s.items.get(k).map(|p| p.info.clone()))
            .collect()
    })
}
pub(crate) fn existing_page(binding: &Binding, epoch: u64) -> Option<String> {
    UI.with(|c| {
        let s = c.borrow();
        preferred(s.last_viewed.as_deref(), &s.order, |id| {
            s.items.get(id).is_some_and(|p| {
                p.generation == epoch
                    && p.live()
                    && p.view.is_some()
                    && binding_matches(&p.server, binding)
            })
        })
        .map(str::to_owned)
    })
}
pub fn has_panes(label: &str) -> bool {
    UI.with(|c| c.borrow().items.values().any(|p| p.window.label() == label))
}
pub fn visible_panes_for(server_id: &str) -> usize {
    UI.with(|c| {
        c.borrow()
            .items
            .values()
            .filter(|p| p.server.id == server_id && p.visible())
            .count()
    })
}
pub fn source_visible(host: &Host, id: &str) -> bool {
    UI.with(|c| {
        c.try_borrow().is_ok_and(|s| {
            s.items
                .get(id)
                .is_some_and(|p| host.active(p.generation) && p.visible() && p.surface.foreground())
        })
    })
}
pub fn for_each_view(mut f: impl FnMut(&str, &NativePane)) {
    UI.with(|c| {
        let s = c.borrow();
        for p in s.items.values() {
            if let Some(v) = &p.view {
                f(&p.server.id, v)
            }
        }
    });
}
pub fn set_pane_shortcuts(id: &str, bindings: Bindings) -> R<()> {
    UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !p.live() {
            return Err("deviceLocked");
        }
        p.view.as_ref().ok_or(ERR)?.set_shortcuts(bindings);
        Ok(())
    })
}
pub fn pane_server(id: &str) -> Option<String> {
    UI.with(|c| {
        c.borrow()
            .items
            .get(id)
            .filter(|p| p.live())
            .map(|p| p.server.id.clone())
    })
}
fn show_window(w: &Window, host: &Host, generation: u64) -> R<()> {
    if !host.active(generation) {
        return Err("deviceLocked");
    }
    w.unminimize().map_err(|_| ERR)?;
    if !host.active(generation) {
        return Err("deviceLocked");
    }
    w.show().map_err(|_| ERR)
}
fn layout_viewed(w: &Window, id: &str) -> R<()> {
    UI.with(|c| {
        let mut s = c.borrow_mut();
        layout(&s, w)?;
        if s.items
            .get(id)
            .is_some_and(|p| p.view.is_some() && p.exposed())
        {
            s.remember_viewed(id);
        }
        Ok(())
    })
}
fn changed(w: &Window) {
    // This is a constant invalidation signal to the bundled local view only. It carries no
    // data, and the remote controllers have neither script injection nor a Tauri event bus.
    if let Some(v) = w.app_handle().get_webview(MANAGER) {
        let _ = v.eval("window.dispatchEvent(new Event('connector:tabs-changed'))");
    }
}
fn notify(host: Host, ticket: String, epoch: u64) -> impl Fn(NativeEvent) -> bool {
    move |e| {
        let accepted = !matches!(
            e,
            NativeEvent::BrowserStarted(_)
                | NativeEvent::Ready
                | NativeEvent::PopupRequested(_)
                | NativeEvent::ExternalRequested(_)
                | NativeEvent::Shortcut(_)
                | NativeEvent::ZoomChanged(_)
        ) || host.active(epoch);
        host.tx.send(Job::Native(ticket.clone(), e)).is_ok() && accepted
    }
}
fn binding_matches(srv: &Server, binding: &Binding) -> bool {
    srv.web_binding().as_ref() == Some(binding)
}
fn route_warm_event(
    e: NativeEvent,
    adopted: bool,
    current: impl FnOnce() -> bool,
    forward: impl FnOnce(NativeEvent) -> bool,
) -> bool {
    if adopted {
        return forward(e);
    }
    match e {
        NativeEvent::BrowserStarted(_) | NativeEvent::Ready => {
            let accepted = current();
            // Even a revoked launch may own a browser process. Keep its durable bookkeeping.
            forward(e) && accepted
        }
        NativeEvent::Failed(_) | NativeEvent::BrowserExited => forward(e),
        _ => false,
    }
}
fn warm_notify(
    host: Host,
    id: String,
    reservation: Reservation,
    adopted: Rc<Cell<bool>>,
) -> impl Fn(NativeEvent) -> bool {
    let forward = notify(host.clone(), id, reservation.generation);
    move |e| {
        route_warm_event(
            e,
            adopted.get(),
            || host.preload_current(&reservation),
            &forward,
        )
    }
}
fn make_pane(
    win: Window,
    host: Host,
    id: String,
    srv: Server,
    slot: Slot,
    surface: Surface,
    view: NativePane,
    epoch: u64,
    proxy: &BrowserProxy,
) -> Pane {
    let main_tab = win.label() == MANAGER;
    let detached = !main_tab && win.label() != WORK;
    Pane {
        info: Info {
            pane_id: id,
            server_id: srv.id.clone(),
            auth_epoch: srv.auth_epoch,
            slot,
            main_tab,
            detached,
            active: !main_tab,
            ready: false,
            error: None,
            download_error: None,
        },
        window: win,
        server: srv,
        view: Some(view),
        surface,
        host,
        proxy: proxy.clone(),
        generation: epoch,
    }
}
fn record(
    win: Window,
    host: Host,
    id: String,
    srv: Server,
    slot: Slot,
    surface: Surface,
    view: NativePane,
    epoch: u64,
    bindings: Bindings,
    proxy: &BrowserProxy,
) {
    let owner = host.clone();
    view.bind_downloads(&srv.id, proxy, move || owner.active(epoch));
    let gate = host.clone();
    view.set_shortcut_guard(move || gate.active(epoch));
    view.set_shortcuts(bindings);
    let pane = make_pane(
        win.clone(),
        host.clone(),
        id,
        srv,
        slot,
        surface,
        view,
        epoch,
        proxy,
    );
    UI.with(|c| c.borrow_mut().insert(pane));
    let _ = host.tx.send(Job::Visibility);
    changed(&win);
}

pub(crate) fn warm_info() -> Option<WarmInfo> {
    UI.with(|c| {
        let s = c.borrow();
        let warm = s.warm.as_ref()?;
        Some(WarmInfo {
            pane_id: warm.pane.info.pane_id.clone(),
            reservation: warm.reservation.clone(),
        })
    })
}

/// An error allows the worker to remove the prepared lease: no async native launch was accepted.
pub(crate) fn create_warm(
    win: Window,
    host: Host,
    id: String,
    srv: Server,
    path: &Path,
    reservation: Reservation,
    proxy: &BrowserProxy,
    bindings: Bindings,
) -> R<()> {
    let epoch = reservation.generation;
    let validate = || {
        if !host.active(epoch) {
            return Err("deviceLocked");
        }
        if !binding_matches(&srv, &reservation.binding) || !host.preload_current(&reservation) {
            return Err("preloadExpired");
        }
        if win.label() != MANAGER || !UI.with(|c| c.borrow().can_prepare_warm(&id, &srv.id)) {
            return Err(ERR);
        }
        Ok(())
    };
    validate()?;
    let url = url::Url::parse(&srv.url).map_err(|_| "invalidEndpoint")?;
    let surface = Surface::new(&win, &title(&srv, Slot::Left, true))?;
    validate()?;
    let adopted = Rc::new(Cell::new(false));
    let view = NativePane::create_warm_on(
        &surface,
        path,
        &url,
        proxy,
        warm_notify(
            host.clone(),
            id.clone(),
            reservation.clone(),
            adopted.clone(),
        ),
    )?;
    // Bind before any navigation so the native download frame tracker sees the original page.
    // Input and downloads remain gated until that same controller is registered as a real pane.
    let owner = host.clone();
    let downloads = adopted.clone();
    view.bind_downloads(&srv.id, proxy, move || {
        downloads.get() && owner.active(epoch)
    });
    let gate = host.clone();
    let shortcuts = adopted.clone();
    view.set_shortcut_guard(move || shortcuts.get() && gate.active(epoch));
    view.set_shortcuts(bindings);
    let warm = WarmPane {
        pane: make_pane(win, host, id, srv, Slot::Left, surface, view, epoch, proxy),
        reservation,
        adopted,
    };
    let stale = UI.with(|c| {
        let mut s = c.borrow_mut();
        if warm.current() && s.can_prepare_warm(&warm.pane.info.pane_id, &warm.pane.server.id) {
            s.warm = Some(warm);
            None
        } else {
            Some(warm)
        }
    });
    drop(stale);
    Ok(())
}

pub(crate) fn drop_warm(id: Option<&str>) -> bool {
    let removed = UI.with(|c| {
        let mut s = c.borrow_mut();
        if s.warm
            .as_ref()
            .is_some_and(|warm| id.is_none_or(|id| warm.pane.info.pane_id == id))
        {
            s.warm.take()
        } else {
            None
        }
    });
    let did_remove = removed.is_some();
    drop(removed);
    did_remove
}

pub(crate) fn adopt_warm(
    target: Window,
    reservation: &Reservation,
    srv: Server,
    slot: Slot,
    bindings: Bindings,
) -> R<bool> {
    if !binding_matches(&srv, &reservation.binding) {
        return Ok(false);
    }
    let warm = UI.with(|c| {
        let mut s = c.borrow_mut();
        if !s
            .warm
            .as_ref()
            .is_some_and(|warm| warm.reservation == *reservation && warm.current())
        {
            return Ok(None);
        }
        if target.label() != MANAGER
            && s.items
                .values()
                .any(|p| p.window.label() == target.label() && p.info.slot == slot)
        {
            return Err("slotOccupied");
        }
        Ok(s.warm.take())
    })?;
    let Some(mut warm) = warm else {
        return Ok(false);
    };
    let main_tab = target.label() == MANAGER;
    let Some(view) = &warm.pane.view else {
        return Ok(false);
    };
    // Move the clipping HWND, never the WebView2 document, controller, or profile lease.
    if view.hide_on(&warm.pane.surface).is_err()
        || warm
            .pane
            .surface
            .reparent(&target, &title(&srv, slot, main_tab))
            .is_err()
        || view.parent_moved().is_err()
        || !warm.current()
        || view.promote_warm().is_err()
    {
        return Ok(false);
    }
    view.set_shortcuts(bindings);
    let id = warm.pane.info.pane_id.clone();
    let host = warm.pane.host.clone();
    let epoch = reservation.generation;
    let was_visible = target.is_visible().unwrap_or(false);
    let result = (|| {
        show_window(&target, &host, epoch)?;
        if !warm.current() {
            return Err("preloadExpired");
        }
        warm.pane.server = srv;
        warm.pane.relocate(target.clone(), slot);
        let rollback = UI.with(|c| {
            let mut s = c.borrow_mut();
            let active = s
                .items
                .values()
                .find(|p| p.info.main_tab && p.info.active)
                .map(|p| p.info.pane_id.clone());
            let focus = s.focus.clone();
            s.insert(warm.pane);
            let result = layout(&s, &target).and_then(|_| {
                if host.preload_current(reservation) {
                    Ok(())
                } else {
                    Err("preloadExpired")
                }
            });
            if let Err(e) = result {
                let failed = s.items.remove(&id);
                s.order.retain(|k| k != &id);
                s.select(active.as_deref());
                s.focus = focus;
                Some((e, failed))
            } else {
                warm.adopted.set(true);
                if let Some(view) = s.items.get(&id).and_then(|p| p.view.as_ref()) {
                    // The initial document may have finished before its shortcut gate opened.
                    let gate = host.clone();
                    view.set_shortcut_guard(move || gate.active(epoch));
                }
                s.remember_viewed(&id);
                None
            }
        });
        if let Some((e, failed)) = rollback {
            drop(failed);
            relayout(&target);
            return Err(e);
        }
        let _ = target.set_focus();
        let _ = host.tx.send(Job::Visibility);
        changed(&target);
        Ok(true)
    })();
    if result.is_err() && !was_visible && !main_tab && !has_panes(target.label()) {
        let _ = target.hide();
    }
    result
}
pub fn create(
    win: Window,
    host: Host,
    id: String,
    srv: Server,
    slot: Slot,
    path: &Path,
    epoch: u64,
    proxy: &BrowserProxy,
    bindings: Bindings,
) -> R<()> {
    if !host.active(epoch) {
        return Err("deviceLocked");
    }
    let url = url::Url::parse(&srv.url).map_err(|_| "invalidEndpoint")?;
    let surface = Surface::new(&win, &title(&srv, slot, win.label() == MANAGER))?;
    let view = NativePane::create_on(
        &surface,
        path,
        &url,
        proxy,
        notify(host.clone(), id.clone(), epoch),
    )?;
    record(
        win.clone(),
        host.clone(),
        id.clone(),
        srv,
        slot,
        surface,
        view,
        epoch,
        bindings,
        proxy,
    );
    if !host.active(epoch) {
        drop_where(|p| p.pane_id == id);
        return Err("deviceLocked");
    }
    show_window(&win, &host, epoch)?;
    layout_viewed(&win, &id)?;
    let _ = win.set_focus();
    Ok(())
}
/// The requested document, COM objects and WebView2 deferral never leave the UI STA.
pub fn popup_context(host: &Host, id: &str, nonce: u128) -> R<(Server, u64)> {
    UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !host.active(p.generation) {
            return Err("deviceLocked");
        }
        if !p.visible()
            || !p.surface.foreground()
            || !p.view.as_ref().is_some_and(|v| v.popup_pending(nonce))
        {
            return Err("popupExpired");
        }
        Ok((p.server.clone(), p.generation))
    })
}
/// An error here means no controller creation was invoked, so the prepared lease may be removed.
pub fn create_popup(
    win: Window,
    host: Host,
    opener: String,
    nonce: u128,
    id: String,
    srv: Server,
    path: &Path,
    epoch: u64,
    bindings: Bindings,
) -> R<()> {
    let (current, generation) = popup_context(&host, &opener, nonce)?;
    if !win.label().starts_with("popup-")
        || generation != epoch
        || current.profile != srv.profile
        || current.auth_epoch != srv.auth_epoch
        || current.url != srv.url
    {
        return Err("popupExpired");
    }
    let slot = Slot::Left;
    let surface = Surface::new(&win, &title(&srv, slot, false))?;
    let (width, height) = UI
        .with(|c| {
            c.borrow()
                .items
                .get(&opener)
                .and_then(|p| p.view.as_ref())
                .and_then(|v| v.popup_size(nonce))
        })
        .ok_or("popupExpired")?;
    win.set_size(tauri::LogicalSize::new(width, height))
        .map_err(|_| ERR)?;
    let (view, proxy) = UI.with(|c| -> R<_> {
        let s = c.borrow();
        let p = s.items.get(&opener).ok_or("paneClosed")?;
        let view = p.view.as_ref().ok_or("paneClosed")?.create_popup_on(
            nonce,
            &surface,
            path,
            notify(host.clone(), id.clone(), epoch),
        )?;
        Ok((view, p.proxy.clone()))
    })?;
    record(
        win.clone(),
        host.clone(),
        id.clone(),
        srv,
        slot,
        surface,
        view,
        epoch,
        bindings,
        &proxy,
    );
    // Show the independent window only once the native NewWindow deferral is attached. Do not
    // steal focus from the opener while it is being revalidated, and never expose a blank popup.
    if !host.active(epoch) {
        fail(&id, "deviceLocked");
    } else if let Err(e) = UI.with(|c| layout(&c.borrow(), &win)) {
        fail(&id, e);
    }
    Ok(())
}
pub fn launch_external(host: &Host, id: &str, nonce: u128, mounts: &[String]) -> R<()> {
    let (url, epoch) = UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !host.active(p.generation) || !p.visible() || !p.surface.foreground() {
            return Err("NATIVE_NOT_VISIBLE");
        }
        Ok((
            p.view
                .as_ref()
                .and_then(|v| v.take_external(nonce, mounts))
                .ok_or("externalExpired")?,
            p.generation,
        ))
    })?;
    if !host.active(epoch) {
        return Err("deviceLocked");
    }
    // Confirmation can pump UI messages. Check the host epoch and identity again afterwards.
    url.launch(|| host.active(epoch) && source_visible(host, id))
}
pub fn navigate(host: &Host, id: &str) -> R<()> {
    UI.with(|c| {
        let s = c.borrow();
        if let Some(warm) = s.warm.as_ref().filter(|warm| warm.pane.info.pane_id == id) {
            if !host.active(warm.pane.generation) || !warm.current() {
                return Err("preloadExpired");
            }
            return warm.pane.view.as_ref().ok_or(ERR)?.allow_navigation();
        }
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !host.active(p.generation) {
            return Err("deviceLocked");
        }
        p.view.as_ref().ok_or(ERR)?.allow_navigation()
    })
}
pub fn ready(id: &str) {
    let owner = UI.with(|c| {
        let mut s = c.borrow_mut();
        if let Some(warm) = s.warm.as_mut().filter(|warm| warm.pane.info.pane_id == id) {
            if warm.current() && warm.pane.view.is_some() {
                warm.pane.info.ready = true;
                warm.pane.surface.set_ready(true);
            }
            return None;
        }
        let p = s.items.get_mut(id)?;
        if !p.live() || p.view.is_none() {
            return None;
        }
        p.info.ready = true;
        p.surface.set_ready(true);
        Some((p.window.clone(), p.host.clone(), p.generation))
    });
    if let Some((win, host, epoch)) = owner {
        if win.label().starts_with("popup-") {
            if let Err(e) = show_window(&win, &host, epoch).and_then(|_| layout_viewed(&win, id)) {
                fail(id, e);
                return;
            }
            let _ = win.set_focus();
        }
        changed(&win);
    }
}
pub fn fail(id: &str, why: &'static str) {
    if drop_warm(Some(id)) {
        return;
    }
    let stale = UI.with(|c| {
        let mut s = c.borrow_mut();
        let p = s.items.get_mut(id)?;
        p.info.ready = false;
        p.info.error = Some(why);
        p.surface.failed();
        Some((p.window.clone(), p.view.take()))
    });
    if let Some((w, view)) = stale {
        drop(view);
        changed(&w);
    }
}
pub fn download_failed(id: &str, why: &'static str) {
    UI.with(|c| {
        if let Some(p) = c.borrow_mut().items.get_mut(id) {
            p.info.download_error = Some(why)
        }
    });
}
pub fn download_completed(id: &str) {
    UI.with(|c| {
        if let Some(p) = c.borrow_mut().items.get_mut(id) {
            p.info.download_error = None
        }
    });
}
pub fn back(id: &str) -> R<()> {
    UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !p.live() {
            return Err("deviceLocked");
        }
        p.view.as_ref().ok_or(ERR)?.go_back()
    })
}
pub fn page_shortcut(id: &str, action: Action) -> R<()> {
    UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !p.visible() || !p.surface.foreground() {
            return Err("NATIVE_NOT_VISIBLE");
        }
        p.view.as_ref().ok_or(ERR)?.page_shortcut(action)
    })
}
pub fn shortcut_unavailable(id: &str) -> R<()> {
    UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !p.visible() || !p.surface.foreground() {
            return Err("NATIVE_NOT_VISIBLE");
        }
        // A status update only: never select a tab, reveal Manager or move input focus.
        p.surface.shortcut_unavailable()
    })
}
pub fn zoom_changed(id: &str, factor: f64) -> R<()> {
    UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !p.visible() || !p.surface.foreground() {
            return Err("NATIVE_NOT_VISIBLE");
        }
        p.surface.zoom_changed(factor)
    })
}
pub fn focus(id: &str) -> R<()> {
    let (w, host, epoch) = UI.with(|c| {
        let mut s = c.borrow_mut();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !p.live() {
            return Err("deviceLocked");
        }
        let data = (p.window.clone(), p.host.clone(), p.generation);
        if p.info.main_tab {
            s.select(Some(id));
        } else {
            s.focus = Some(id.to_owned());
        }
        Ok(data)
    })?;
    show_window(&w, &host, epoch)?;
    layout_viewed(&w, id)?;
    w.set_focus().map_err(|_| ERR)?;
    let _ = host.tx.send(Job::Visibility);
    changed(&w);
    UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        if p.visible() {
            p.view.as_ref().ok_or(ERR)?.focus()
        } else {
            Ok(())
        }
    })
}
pub fn focus_manager() -> R<()> {
    let manager = UI.with(|c| {
        let mut s = c.borrow_mut();
        s.select(None);
        s.items
            .values()
            .find(|p| p.info.main_tab)
            .map(|p| (p.window.clone(), p.host.clone(), p.generation))
    });
    if let Some((w, host, epoch)) = manager {
        UI.with(|c| layout(&c.borrow(), &w))?;
        let _ = host.tx.send(Job::Visibility);
        changed(&w);
        if !host.active(epoch) {
            return Err("deviceLocked");
        }
        if let Some(v) = w.app_handle().get_webview(MANAGER) {
            v.set_focus().map_err(|_| ERR)?;
        }
    }
    Ok(())
}
pub fn cycle_tab(source: Option<&str>, forward: bool) -> R<()> {
    let next = UI.with(|c| {
        let s = c.borrow();
        let tabs = s.tab_ids();
        if tabs.is_empty() {
            return Err("NO_OTHER_TAB");
        }
        if let Some(k) = source {
            let p = s.items.get(k).ok_or("paneClosed")?;
            if !p.info.main_tab || !p.visible() || !p.surface.foreground() {
                return Err("NO_OTHER_TAB");
            }
        }
        let active = tabs
            .iter()
            .position(|id| s.items[id].info.active)
            .map_or(0, |i| i + 1);
        let total = tabs.len() + 1;
        let next = (active + if forward { 1 } else { total - 1 }) % total;
        Ok(next.checked_sub(1).map(|i| tabs[i].clone()))
    })?;
    match next {
        Some(id) => focus(&id),
        None => focus_manager(),
    }
}
pub fn tile(ratio: u32) -> R<()> {
    UI.with(|c| {
        let mut s = c.borrow_mut();
        if !(20..=80).contains(&ratio) {
            return Err("invalidRatio");
        }
        s.ratio = ratio;
        if let Some(p) = s.items.values().find(|p| p.window.label() == WORK) {
            layout(&s, &p.window)?;
        }
        Ok(())
    })
}
pub fn move_to(id: &str, target: Window, slot: Slot) -> R<()> {
    let (old, empty, host, epoch) = UI.with(|c| {
        let mut s = c.borrow_mut();
        let tabs = s.tab_ids();
        if target.label() != MANAGER
            && s.items
                .iter()
                .any(|(k, p)| k != id && p.window.label() == target.label() && p.info.slot == slot)
        {
            return Err("slotOccupied");
        }
        let p = s.items.get_mut(id).ok_or("paneClosed")?;
        if !p.live() {
            return Err("deviceLocked");
        }
        let old = p.window.clone();
        let main = target.label() == MANAGER;
        let lost = p.info.main_tab && p.info.active && !main;
        let host = p.host.clone();
        let epoch = p.generation;
        let view = p.view.as_ref().ok_or(ERR)?;
        view.hide_on(&p.surface)?;
        if let Err(e) = p.surface.reparent(&target, &title(&p.server, slot, main)) {
            let _ = layout(&s, &old);
            return Err(e);
        }
        let _ = view.parent_moved();
        p.relocate(target.clone(), slot);
        if lost {
            s.fallback(&tabs, Some(id));
        }
        if main {
            s.select(Some(id));
        } else {
            s.focus = Some(id.to_owned());
        }
        let empty = !s.items.values().any(|p| p.window.label() == old.label());
        Ok((old, empty, host, epoch))
    })?;
    if old.label() != target.label() {
        if empty && old.label() != MANAGER {
            let _ = old.destroy();
        } else {
            relayout(&old);
        }
    }
    let _ = host.tx.send(Job::Visibility);
    changed(&target);
    if !host.active(epoch) {
        return Err("deviceLocked");
    }
    if let Err(e) = show_window(&target, &host, epoch) {
        relayout(&target);
        return Err(e);
    }
    layout_viewed(&target, id)?;
    let _ = target.set_focus();
    Ok(())
}
pub fn drop_where(pred: impl Fn(&Info) -> bool) {
    drop_matching(|p| pred(&p.info), false);
}
pub fn close_where(pred: impl Fn(&Info) -> bool) {
    drop_matching(|p| pred(&p.info), true);
}
// Release COM before destroying its HWND; a manager with zero tabs is still the local application.
fn drop_matching(pred: impl Fn(&Pane) -> bool, explicit: bool) {
    let (removed, warm, wins) = UI.with(|c| {
        let mut s = c.borrow_mut();
        let warm = if !explicit && s.warm.as_ref().is_some_and(|w| pred(&w.pane)) {
            s.warm.take()
        } else {
            None
        };
        let tabs = s.tab_ids();
        let active = tabs.iter().find(|k| s.items[*k].info.active).cloned();
        let ids: Vec<_> = s
            .items
            .iter()
            .filter(|(_, p)| pred(p))
            .map(|(id, _)| id.clone())
            .collect();
        let removed: Vec<_> = ids.iter().filter_map(|id| s.items.remove(id)).collect();
        s.order.retain(|id| !ids.contains(id));
        s.fallback(
            &tabs,
            active.as_deref().filter(|k| ids.iter().any(|id| id == k)),
        );
        let mut windows = BTreeMap::new();
        for p in &removed {
            let key = p.window.label();
            windows.entry(key.to_owned()).or_insert_with(|| {
                (
                    p.window.clone(),
                    !s.items.values().any(|p| p.window.label() == key),
                )
            });
        }
        (removed, warm, windows)
    });
    drop(warm);
    let host = removed.first().map(|p| (p.host.clone(), p.window.clone()));
    if explicit {
        for p in removed.iter().filter(|p| p.live()) {
            p.host.preload_closed(&p.info.server_id);
        }
    }
    drop(removed);
    for (w, empty) in wins.into_values() {
        if empty && w.label() != MANAGER {
            let _ = w.destroy();
        } else if w.is_focused().unwrap_or(false) {
            note_window_focus(&w);
        } else {
            relayout(&w);
        }
    }
    if let Some((h, w)) = host {
        let _ = h.tx.send(Job::Visibility);
        changed(&w);
    }
}
// Only called for a confirmed native window close, not for lock or open rollback.
pub fn drop_window(label: &str) {
    drop_matching(|p| p.window.label() == label, true);
}
pub fn lock_visibility(host: &Host) {
    host.unlocked.store(false, Ordering::SeqCst);
    host.generation.fetch_add(1, Ordering::SeqCst);
    host.clear_preloads();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lanes_are_disjoint_at_tiny_and_large_sizes() {
        for w in [0, 1, 9, 1001, 3840] {
            for ratio in [20, 50, 80] {
                let l = geometry(w, 900, ratio, true, Slot::Left);
                let r = geometry(w, 900, ratio, true, Slot::Right);
                assert!(l.1 <= r.0 as u32);
                assert_eq!(r.0 as u32 + r.1, w);
                assert_eq!(l.2, 0);
                assert_eq!(r.2, 0);
                assert_eq!(l.3, 900);
                assert_eq!(r.3, 900);
            }
        }
    }
    #[test]
    fn only_manager_reserves_uncoverable_tab_strip() {
        for scale in [1., 1.25, 1.5, 2., 3.] {
            for height in [0, 1, 40, 600] {
                let y = inset(MANAGER, height, scale);
                assert_eq!(y, height.min((44. * scale).ceil() as u32));
                let (_, w, top, h) = geometry(521, height - y, 50, false, Slot::Left);
                assert_eq!(w, 521);
                assert_eq!(top, 0);
                assert_eq!(y + h, height);
                assert_eq!(inset(WORK, height, scale), 0);
            }
        }
    }
    #[test]
    fn normal_pages_keep_the_full_content_height_without_a_status_inset() {
        for height in [0, 1, 30, 31, 32, 700] {
            for split in [false, true] {
                for slot in [Slot::Left, Slot::Right] {
                    let (_, _, top, content) = geometry(1000, height, 50, split, slot);
                    assert_eq!(top, 0);
                    assert_eq!(content, height);
                }
            }
        }
    }
    #[test]
    fn choosing_the_local_manager_does_not_forget_the_last_remote_page() {
        let mut s = Panes::new();
        assert_eq!(s.render_mode, RenderMode::Off);
        s.render_mode = RenderMode::Current;
        s.select(Some("remote"));
        s.remember_viewed("remote");
        s.select(None);
        assert_eq!(s.focus, None);
        assert_eq!(s.last_viewed.as_deref(), Some("remote"));
        s.fallback(&[], None);
        assert!(s.last_viewed.is_none());
    }

    #[test]
    fn existing_lookup_prefers_last_viewed_then_newest_matching_pane() {
        let order = vec!["last-viewed".into(), "newer".into(), "wrong-binding".into()];
        assert_eq!(
            preferred(Some("last-viewed"), &order, |_| true),
            Some("last-viewed")
        );
        assert_eq!(
            preferred(None, &order, |id| id != "wrong-binding"),
            Some("newer")
        );
        assert_eq!(
            preferred(Some("wrong-binding"), &order, |id| id == "newer"),
            Some("newer")
        );
        assert_eq!(preferred(Some("deleted"), &order, |_| false), None);
    }

    #[test]
    fn reuse_requires_the_entire_current_web_binding() {
        let server = Server {
            id: "a".repeat(32),
            profile: "b".repeat(32),
            name: "Fixture".into(),
            url: "https://example.invalid/app".into(),
            selected: true,
            auth_epoch: 3,
            user_id: Some("account".into()),
            cleanup: None,
            login_mode: None,
            login_state: None,
            verified_at: None,
        };
        let binding = server.web_binding().unwrap();
        assert!(binding_matches(&server, &binding));
        for changed in [
            Server {
                id: "c".repeat(32),
                ..server.clone()
            },
            Server {
                profile: "c".repeat(32),
                ..server.clone()
            },
            Server {
                url: "https://example.invalid/other".into(),
                ..server.clone()
            },
            Server {
                auth_epoch: 4,
                ..server.clone()
            },
            Server {
                user_id: None,
                ..server.clone()
            },
            Server {
                selected: false,
                ..server.clone()
            },
            Server {
                cleanup: Some("pending".into()),
                ..server.clone()
            },
        ] {
            assert!(!binding_matches(&changed, &binding));
        }
        let renamed = Server {
            name: "New name".into(),
            ..server
        };
        assert!(binding_matches(&renamed, &binding));
    }

    #[test]
    fn hidden_warm_events_keep_bookkeeping_but_need_adoption_for_interaction() {
        let route = |event, adopted, current| {
            let sent = Cell::new(false);
            let accepted = route_warm_event(
                event,
                adopted,
                || current,
                |_| {
                    sent.set(true);
                    true
                },
            );
            (sent.get(), accepted)
        };
        for event in [NativeEvent::BrowserStarted(42), NativeEvent::Ready] {
            assert_eq!(route(event, false, true), (true, true));
            assert_eq!(route(event, false, false), (true, false));
        }
        for event in [NativeEvent::Failed(ERR), NativeEvent::BrowserExited] {
            assert_eq!(route(event, false, false), (true, true));
        }
        for event in [
            NativeEvent::PopupRequested(1),
            NativeEvent::ExternalRequested(1),
            NativeEvent::Shortcut(Action::CloseTab),
            NativeEvent::ZoomChanged(1.25),
            NativeEvent::CloseRequested,
            NativeEvent::DownloadStarted,
            NativeEvent::DownloadFailed(ERR),
            NativeEvent::DownloadCompleted,
        ] {
            assert_eq!(route(event, false, true), (false, false));
            assert_eq!(route(event, true, false), (true, true));
        }
    }

    #[test]
    fn closing_or_detaching_active_chooses_next_then_previous() {
        let tabs = vec!["a".into(), "b".into(), "c".into()];
        assert_eq!(neighbour(&tabs, "b", |_| true).as_deref(), Some("c"));
        assert_eq!(neighbour(&tabs, "c", |k| k == "a").as_deref(), Some("a"));
        assert_eq!(neighbour(&tabs, "a", |_| false), None);
    }
}
