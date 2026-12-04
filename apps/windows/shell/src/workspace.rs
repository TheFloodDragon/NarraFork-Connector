//! Only this UI-thread registry owns COM controllers and child HWNDs.
use crate::{
    app::{Host, Job, Server},
    native::{NativeEvent, NativePane},
};
use serde::Serialize;
use std::{cell::RefCell, collections::BTreeMap, path::Path, sync::atomic::Ordering};
use tauri::{AppHandle, Manager, Window, WindowBuilder};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{DEFAULT_GUI_FONT, GetStockObject},
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos,
        WM_SETFONT, WS_CHILD, WS_VISIBLE,
    },
};

type R<T> = Result<T, &'static str>;
pub const WORK: &str = "workspace";
const ERR: &str = "nativeWindowUnavailable";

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
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_error: Option<&'static str>,
}

struct Badge(HWND);
impl Badge {
    fn new(win: &Window, title: &str) -> R<Self> {
        let parent = win.hwnd().map_err(|_| ERR)?.0;
        let name: Vec<_> = title.encode_utf16().chain(Some(0)).collect();
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        let h = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                name.as_ptr(),
                WS_CHILD | WS_VISIBLE | 0x80 | 0x200 | 0x4000,
                0,
                0,
                0,
                0,
                parent,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if h.is_null() {
            return Err(ERR);
        }
        unsafe { SendMessageW(h, WM_SETFONT, GetStockObject(DEFAULT_GUI_FONT) as usize, 1) };
        Ok(Self(h))
    }
    fn size(&self, x: i32, w: u32, h: u32) -> R<()> {
        let ok = unsafe {
            SetWindowPos(
                self.0,
                std::ptr::null_mut(),
                x,
                0,
                w as i32,
                h as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
        if ok == 0 { Err(ERR) } else { Ok(()) }
    }
}
impl Drop for Badge {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

struct Pane {
    info: Info,
    window: Window,
    server: Server,
    view: Option<NativePane>,
    badge: Badge,
    generation: u64,
}
#[derive(Default)]
struct Panes {
    items: BTreeMap<String, Pane>,
    ratio: u32,
}
thread_local! {static UI:RefCell<Panes>=RefCell::new(Panes{items:BTreeMap::new(),ratio:50});}

fn title(s: &Server, slot: Slot) -> String {
    let filtered = |v: &str| {
        v.chars()
            .filter(|c| {
                !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            .take(96)
            .collect::<String>()
    };
    format!(
        "  {}  |  {}  |  {}",
        if slot == Slot::Left { "A" } else { "B" },
        filtered(&s.name),
        s.user_id
            .as_ref()
            .map(|u| format!(
                "Connector account: {} | Page identity unverified",
                filtered(u)
            ))
            .unwrap_or_else(|| "Page identity unverified".to_string())
    )
}
pub fn make_window(app: &AppHandle, label: &str) -> R<Window> {
    if let Some(w) = app.get_window(label) {
        return Ok(w);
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
fn layout(s: &Panes, w: &Window) -> R<()> {
    let size = w.inner_size().map_err(|_| ERR)?;
    let header = (31. * w.scale_factor().map_err(|_| ERR)?)
        .round()
        .clamp(22., 160.) as u32;
    let members: Vec<_> = s
        .items
        .values()
        .filter(|v| v.window.label() == w.label())
        .collect();
    for p in &members {
        let (x, width, top, height) = geometry(
            size.width,
            size.height,
            s.ratio,
            members.len() > 1,
            p.info.slot,
            header,
        );
        p.badge.size(x, width, top)?;
        if let Some(v) = &p.view {
            v.set_bounds(x, top as i32, width, height)?;
        }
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
    })
}
pub fn geometry_state() -> serde_json::Value {
    UI.with(|c| serde_json::json!({"ratio":c.borrow().ratio,"focusedPane":null}))
}
pub fn list() -> Vec<Info> {
    UI.with(|c| c.borrow().items.values().map(|p| p.info.clone()).collect())
}
pub fn slot_occupied(slot: Slot) -> bool {
    UI.with(|c| {
        c.borrow()
            .items
            .values()
            .any(|p| !p.info.detached && p.info.slot == slot)
    })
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
) -> R<()> {
    if !host.active(epoch) {
        return Err("deviceLocked");
    }
    let url = url::Url::parse(&srv.url).map_err(|_| "invalidEndpoint")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().ends_with('/')
    {
        return Err("invalidEndpoint");
    }
    let badge = Badge::new(&win, &title(&srv, slot))?;
    let sender = host.clone();
    let ticket = id.clone();
    let view = NativePane::create(&win, path, &url, proxy, move |event| {
        let gated = matches!(
            event,
            NativeEvent::BrowserStarted(_) | NativeEvent::Ready | NativeEvent::PopupRequested(_)
        );
        if gated && !sender.active(epoch) {
            let _ = sender.tx.send(Job::Native(ticket.clone(), event));
            return false;
        }
        sender.tx.send(Job::Native(ticket.clone(), event)).is_ok()
    })?;
    let state = Pane {
        info: Info {
            pane_id: id.clone(),
            server_id: srv.id.clone(),
            auth_epoch: srv.auth_epoch,
            slot,
            detached: win.label() != WORK,
            ready: false,
            error: None,
            download_error: None,
        },
        window: win.clone(),
        server: srv,
        view: Some(view),
        badge,
        generation: epoch,
    };
    UI.with(|p| -> R<()> {
        let mut map = p.borrow_mut();
        map.items.insert(id.clone(), state);
        if let Err(e) = layout(&map, &win) {
            map.items.remove(&id);
            return Err(e);
        }
        Ok(())
    })?;
    if !host.active(epoch) {
        drop_where(|i| i.pane_id == id);
        return Err("deviceLocked");
    }
    win.show().map_err(|_| ERR)?;
    let _ = win.set_focus();
    Ok(())
}
/// Resolve only the native ticket. Neither a page URL nor COM objects leave the UI thread.
pub fn popup_context(host: &Host, id: &str, nonce: u128) -> R<(Server, u64)> {
    UI.with(|c| {
        let s = c.borrow();
        let pane = s.items.get(id).ok_or("paneClosed")?;
        if !host.active(pane.generation) {
            return Err("deviceLocked");
        }
        if !pane.info.ready || !pane.view.as_ref().is_some_and(|v| v.popup_pending(nonce)) {
            return Err("popupExpired");
        }
        Ok((pane.server.clone(), pane.generation))
    })
}

/// An Err here means controller creation was never invoked, so the prepared lease may be removed.
pub fn create_popup(
    win: Window,
    host: Host,
    opener: String,
    nonce: u128,
    id: String,
    srv: Server,
    path: &Path,
    epoch: u64,
) -> R<()> {
    let (current, generation) = popup_context(&host, &opener, nonce)?;
    if generation != epoch
        || current.profile != srv.profile
        || current.auth_epoch != srv.auth_epoch
        || current.url != srv.url
    {
        return Err("popupExpired");
    }
    let slot = Slot::Left;
    let badge = Badge::new(&win, &title(&srv, slot))?;
    let size = UI
        .with(|c| {
            c.borrow()
                .items
                .get(&opener)
                .and_then(|p| p.view.as_ref())
                .and_then(|v| v.popup_size(nonce))
        })
        .ok_or("popupExpired")?;
    win.set_size(tauri::LogicalSize::new(size.0, size.1))
        .map_err(|_| ERR)?;
    let sender = host.clone();
    let ticket = id.clone();
    let view = UI.with(|c| {
        let s = c.borrow();
        s.items
            .get(&opener)
            .and_then(|p| p.view.as_ref())
            .ok_or("paneClosed")?
            .create_popup(nonce, &win, path, move |event| {
                let gated = matches!(
                    event,
                    NativeEvent::BrowserStarted(_)
                        | NativeEvent::Ready
                        | NativeEvent::PopupRequested(_)
                );
                if gated && !sender.active(epoch) {
                    let _ = sender.tx.send(Job::Native(ticket.clone(), event));
                    return false;
                }
                sender.tx.send(Job::Native(ticket.clone(), event)).is_ok()
            })
    })?;
    UI.with(|c| {
        c.borrow_mut().items.insert(
            id.clone(),
            Pane {
                info: Info {
                    pane_id: id.clone(),
                    server_id: srv.id.clone(),
                    auth_epoch: srv.auth_epoch,
                    slot,
                    detached: true,
                    ready: false,
                    error: None,
                    download_error: None,
                },
                window: win.clone(),
                server: srv,
                view: Some(view),
                badge,
                generation: epoch,
            },
        );
    });
    // Once COM creation starts, failures must retain the browser lease until BrowserExited.
    let result = if !host.active(epoch) {
        Err("deviceLocked")
    } else {
        UI.with(|c| layout(&c.borrow(), &win))
            .and_then(|_| win.show().map_err(|_| ERR))
    };
    if let Err(error) = result {
        fail(&id, error);
    } else {
        let _ = win.set_focus();
    }
    Ok(())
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
    UI.with(|c| {
        if let Some(p) = c.borrow_mut().items.get_mut(id) {
            p.info.ready = true;
        }
    })
}
pub fn fail(id: &str, why: &'static str) {
    UI.with(|c| {
        if let Some(p) = c.borrow_mut().items.get_mut(id) {
            p.info.ready = false;
            p.info.error = Some(why);
            let _ = p.view.take();
        }
    })
}
pub fn download_failed(id: &str, why: &'static str) {
    UI.with(|c| {
        if let Some(p) = c.borrow_mut().items.get_mut(id) {
            p.info.download_error = Some(why);
        }
    });
}
pub fn download_completed(id: &str) {
    UI.with(|c| {
        if let Some(p) = c.borrow_mut().items.get_mut(id) {
            p.info.download_error = None;
        }
    });
}
pub fn back(id: &str) -> R<()> {
    UI.with(|c| {
        c.borrow()
            .items
            .get(id)
            .ok_or("paneClosed")?
            .view
            .as_ref()
            .ok_or(ERR)?
            .go_back()
    })
}
pub fn focus(id: &str) -> R<()> {
    UI.with(|c| {
        let s = c.borrow();
        let p = s.items.get(id).ok_or("paneClosed")?;
        p.window.unminimize().map_err(|_| ERR)?;
        p.window.set_focus().map_err(|_| ERR)?;
        p.view.as_ref().ok_or(ERR)?.focus()
    })
}
pub fn tile(ratio: u32) -> R<()> {
    UI.with(|c| {
        let mut s = c.borrow_mut();
        if !(20..=80).contains(&ratio) {
            return Err("invalidRatio");
        }
        s.ratio = ratio;
        if let Some(p) = s.items.values().find(|p| !p.info.detached) {
            layout(&s, &p.window)?;
        }
        Ok(())
    })
}

pub fn move_to(id: &str, target: Window, slot: Slot) -> R<()> {
    UI.with(|c| {
        let mut s = c.borrow_mut();
        if s.items
            .iter()
            .any(|(k, p)| k != id && p.window.label() == target.label() && p.info.slot == slot)
        {
            return Err("slotOccupied");
        }
        let p = s.items.get_mut(id).ok_or("paneClosed")?;
        let old = p.window.clone();
        let new_badge = Badge::new(&target, &title(&p.server, slot))?;
        p.view.as_ref().ok_or(ERR)?.set_parent(&target)?;
        p.window = target.clone();
        p.badge = new_badge;
        p.info.slot = slot;
        p.info.detached = target.label() != WORK;
        layout(&s, &target)?;
        if old.label() != target.label() {
            if s.items.values().any(|p| p.window.label() == old.label()) {
                layout(&s, &old)?;
            } else {
                let _ = old.destroy();
            }
        }
        target.show().map_err(|_| ERR)?;
        let _ = target.set_focus();
        Ok(())
    })
}
// Release COM and the badge before destroying their HWND. Do not clear site data.
pub fn drop_where(pred: impl Fn(&Info) -> bool) {
    let wins = UI.with(|c| {
        let mut s = c.borrow_mut();
        let windows: BTreeMap<_, _> = s
            .items
            .values()
            .filter(|p| pred(&p.info))
            .map(|p| (p.window.label().to_owned(), p.window.clone()))
            .collect();
        s.items.retain(|_, p| !pred(&p.info));
        windows
            .into_values()
            .map(|w| {
                let empty = !s.items.values().any(|p| p.window.label() == w.label());
                (w, empty)
            })
            .collect::<Vec<_>>()
    });
    for (w, empty) in wins {
        if empty {
            let _ = w.destroy();
        } else {
            relayout(&w)
        }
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
    drop_where(|p| ids.contains(&p.pane_id))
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
                assert_eq!(l.2 + l.3, 900)
            }
        }
    }
    #[test]
    fn single_view_uses_full_client_width() {
        assert_eq!(
            geometry(500, 200, 30, false, Slot::Right, 30),
            (0, 500, 30, 170)
        );
    }
}
