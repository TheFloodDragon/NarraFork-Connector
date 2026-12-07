//! UI-STA registry. Tauri owns the window and local manager; each remote pane owns a separate native clipping HWND and WebView2 controller.
use crate::{
    app::{Host, Job, Server},
    native::{
        NativeEvent, NativePane,
        desktop::Surface,
        shortcuts::{Action, Bindings},
    },
};
use serde::Serialize;
use std::{cell::RefCell, collections::BTreeMap, path::Path, sync::atomic::Ordering};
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
    proxy: crate::network::BrowserProxy,
    generation: u64,
}
impl Pane {
    fn live(&self) -> bool {
        self.host.active(self.generation)
    }
    fn visible(&self) -> bool {
        self.live()
            && self.info.ready
            && self.view.is_some()
            && self.surface.shown()
            && (!self.info.main_tab || self.info.active)
    }
}
struct Panes {
    items: BTreeMap<String, Pane>,
    order: Vec<String>,
    focus: Option<String>,
    ratio: u32,
}
thread_local! {static UI:RefCell<Panes>=const { RefCell::new(Panes{items:BTreeMap::new(), order:Vec::new(), focus:None, ratio:50}) };}
impl Panes {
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
        if self
            .focus
            .as_ref()
            .is_some_and(|k| !self.items.contains_key(k))
        {
            self.focus = None;
        }
    }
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
        .content_protected(true)
        .visible(false)
        .center()
        .build()
        .map_err(|_| ERR)
}
fn geometry(
    w: u32,
    h: u32,
    ratio: u32,
    both: bool,
    slot: Slot,
    header: u32,
) -> (i32, u32, u32, u32) {
    let split = (u64::from(w) * u64::from(ratio.clamp(20, 80)) / 100) as u32;
    let (x, width) = match (both, slot) {
        (true, Slot::Left) => (0, split.saturating_sub(1)),
        (true, Slot::Right) => (split as i32, w - split),
        _ => (0, w),
    };
    let top = header.min(h);
    (x, width, top, h - top)
}
fn inset(label: &str, h: u32, dpi: f64) -> u32 {
    if label == MANAGER {
        ((TAB_STRIP_DIP * dpi).ceil() as u32).min(h)
    } else {
        0
    }
}
fn layout(s: &Panes, w: &Window) -> R<()> {
    let size = w.inner_size().map_err(|_| ERR)?;
    let scale = w.scale_factor().map_err(|_| ERR)?;
    let y = inset(w.label(), size.height, scale);
    let usable = size.width > 0 && size.height > y && !w.is_minimized().unwrap_or(true);
    let h = size.height - y;
    let header = (31. * scale).round().clamp(1., 256.) as u32;
    let members: Vec<_> = s
        .items
        .values()
        .filter(|p| p.window.label() == w.label())
        .collect();
    let selected = |p: &Pane| usable && p.live() && (!p.info.main_tab || p.info.active);
    // A hidden tab must have both a hidden native window and zero controller bounds. Do this
    // before showing its successor, including while async controller creation is still pending.
    for p in members.iter().filter(|p| !selected(p)) {
        p.surface.hide();
        if let Some(v) = &p.view {
            let _ = v.hide_on(&p.surface);
        }
    }
    for p in members.iter().filter(|p| selected(p)) {
        let (x, width, badge, height) = geometry(
            size.width,
            h,
            s.ratio,
            w.label() == WORK && members.len() > 1,
            p.info.slot,
            header,
        );
        if let Some(v) = &p.view {
            v.set_bounds(0, badge as i32, width, height)?;
        }
        p.surface.place(x, y, width, h, badge)?;
    }
    Ok(())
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
        ) || host.active(epoch);
        host.tx.send(Job::Native(ticket.clone(), e)).is_ok() && accepted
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
    proxy: &crate::network::BrowserProxy,
) {
    let owner = host.clone();
    view.bind_downloads(&srv.id, proxy, move || owner.active(epoch));
    let gate = host.clone();
    view.set_shortcut_guard(move || gate.active(epoch));
    view.set_shortcuts(bindings);
    let main_tab = win.label() == MANAGER;
    let detached = !main_tab && win.label() != WORK;
    let info = Info {
        pane_id: id.clone(),
        server_id: srv.id.clone(),
        auth_epoch: srv.auth_epoch,
        slot,
        main_tab,
        detached,
        active: !main_tab,
        ready: false,
        error: None,
        download_error: None,
    };
    UI.with(|c| {
        let mut s = c.borrow_mut();
        s.order.push(id.clone());
        s.items.insert(
            id.clone(),
            Pane {
                info,
                window: win.clone(),
                server: srv,
                view: Some(view),
                surface,
                host: host.clone(),
                proxy: proxy.clone(),
                generation: epoch,
            },
        );
        if main_tab {
            s.select(Some(&id));
        } else {
            s.focus = Some(id);
        }
    });
    let _ = host.tx.send(Job::Visibility);
    changed(&win);
}
pub fn create(
    win: Window,
    host: Host,
    id: String,
    srv: Server,
    slot: Slot,
    path: &Path,
    epoch: u64,
    proxy: &crate::network::BrowserProxy,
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
    UI.with(|c| layout(&c.borrow(), &win))?;
    win.unminimize().map_err(|_| ERR)?;
    win.show().map_err(|_| ERR)?;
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
        let p = s.items.get(id).ok_or("paneClosed")?;
        if !host.active(p.generation) {
            return Err("deviceLocked");
        }
        p.view.as_ref().ok_or(ERR)?.allow_navigation()
    })
}
pub fn ready(id: &str) {
    let win = UI.with(|c| {
        let mut s = c.borrow_mut();
        let p = s.items.get_mut(id)?;
        if !p.live() || p.view.is_none() {
            return None;
        }
        p.info.ready = true;
        Some(p.window.clone())
    });
    if let Some(win) = win {
        if win.label().starts_with("popup-") {
            let _ = win.show();
            let _ = win.set_focus();
        }
        changed(&win);
    }
}
pub fn fail(id: &str, why: &'static str) {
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
    w.unminimize().map_err(|_| ERR)?;
    if !host.active(epoch) {
        return Err("deviceLocked");
    }
    w.show().map_err(|_| ERR)?;
    UI.with(|c| layout(&c.borrow(), &w))?;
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
        p.window = target.clone();
        p.info.main_tab = main;
        p.info.detached = !main && target.label() != WORK;
        p.info.slot = slot;
        p.info.active = !main;
        let _ = view.parent_moved();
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
    target.unminimize().map_err(|_| ERR)?;
    target.show().map_err(|_| ERR)?;
    UI.with(|c| layout(&c.borrow(), &target))?;
    let _ = target.set_focus();
    Ok(())
}
// Release COM before destroying its HWND; a manager with zero tabs is still the local application.
pub fn drop_where(pred: impl Fn(&Info) -> bool) {
    let (removed, wins) = UI.with(|c| {
        let mut s = c.borrow_mut();
        let tabs = s.tab_ids();
        let active = tabs.iter().find(|k| s.items[*k].info.active).cloned();
        let ids: Vec<_> = s
            .items
            .iter()
            .filter(|(_, p)| pred(&p.info))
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
        (removed, windows)
    });
    let host = removed.first().map(|p| (p.host.clone(), p.window.clone()));
    drop(removed);
    for (w, empty) in wins.into_values() {
        if empty && w.label() != MANAGER {
            let _ = w.destroy();
        } else {
            relayout(&w);
        }
    }
    if let Some((h, w)) = host {
        let _ = h.tx.send(Job::Visibility);
        changed(&w);
    }
}
pub fn drop_window(label: &str) {
    let ids = UI.with(|c| {
        c.borrow()
            .items
            .values()
            .filter(|p| p.window.label() == label)
            .map(|p| p.info.pane_id.clone())
            .collect::<Vec<_>>()
    });
    drop_where(|p| ids.contains(&p.pane_id));
}
pub fn lock_visibility(host: &Host) {
    host.unlocked.store(false, Ordering::SeqCst);
    host.generation.fetch_add(1, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lanes_are_disjoint_at_tiny_and_large_sizes() {
        for w in [0, 1, 9, 1001, 3840] {
            for ratio in [20, 50, 80] {
                let l = geometry(w, 900, ratio, true, Slot::Left, 34);
                let r = geometry(w, 900, ratio, true, Slot::Right, 34);
                assert!(l.1 <= r.0 as u32);
                assert_eq!(r.0 as u32 + r.1, w);
                assert_eq!(l.2 + l.3, 900);
            }
        }
    }
    #[test]
    fn only_manager_reserves_uncoverable_tab_strip() {
        for scale in [1., 1.25, 1.5, 2., 3.] {
            for height in [0, 1, 40, 600] {
                let y = inset(MANAGER, height, scale);
                assert_eq!(y, height.min((44. * scale).ceil() as u32));
                let (_, w, b, h) = geometry(521, height - y, 50, false, Slot::Left, 31);
                assert_eq!(w, 521);
                assert_eq!(y + b + h, height);
                assert_eq!(inset(WORK, height, scale), 0);
            }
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
