//! A remote controller is a child of this clipping HWND, never a Tauri Webview.
use super::{NativeEvent, NativePane, PaneMode, State, platform};
use std::{
    cell::RefCell,
    path::Path,
    ptr::null_mut,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use tauri::Window;
use url::Url;
use windows::{
    Win32::{
        Foundation::HWND,
        System::{
            Com::{APTTYPE, APTTYPE_MAINSTA, APTTYPE_STA, APTTYPEQUALIFIER, CoGetApartmentType},
            Threading::{GetCurrentProcessId, GetCurrentThreadId},
        },
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    },
    core::w,
};
use windows_sys::Win32::{
    Foundation::{HWND as Raw, RECT},
    Graphics::Gdi::{DEFAULT_GUI_FONT, GetStockObject},
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
};

const ERR: &str = "nativeWindowUnavailable";
pub(crate) struct Surface {
    hwnd: Raw,
    badge: Raw,
}

fn parent(win: &Window) -> platform::Result<Raw> {
    if win.label() != crate::workspace::MANAGER {
        return platform::parent(win).map(|h| h.0);
    }
    // Only the original bundled management Webview may be a sibling, never the parent.
    let views = win.webviews();
    if views.len() != 1 || views[0].label() != crate::workspace::MANAGER {
        return Err(ERR);
    }
    let h = win.hwnd().map_err(|_| ERR)?;
    let mut pid = 0;
    let mut apt = APTTYPE::default();
    unsafe {
        if GetWindowThreadProcessId(h, Some(&mut pid)) != GetCurrentThreadId()
            || pid != GetCurrentProcessId()
        {
            return Err(ERR);
        }
        CoGetApartmentType(&mut apt, &mut APTTYPEQUALIFIER::default()).map_err(|_| ERR)?;
    }
    if apt != APTTYPE_STA && apt != APTTYPE_MAINSTA {
        return Err(ERR);
    }
    Ok(h.0)
}

impl Surface {
    pub(crate) fn new(win: &Window, title: &str) -> platform::Result<Self> {
        Self::in_parent(parent(win)?, title)
    }
    fn in_parent(parent: Raw, title: &str) -> platform::Result<Self> {
        let text: Vec<_> = title.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                w!("STATIC").as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                0,
                0,
                0,
                0,
                parent,
                null_mut(),
                null_mut(),
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err(ERR);
            }
            let badge = CreateWindowExW(
                0,
                w!("STATIC").as_ptr(),
                text.as_ptr(),
                WS_CHILD | WS_VISIBLE | 0x80 | 0x200 | 0x4000,
                0,
                0,
                0,
                0,
                hwnd,
                null_mut(),
                null_mut(),
                std::ptr::null(),
            );
            if badge.is_null() {
                DestroyWindow(hwnd);
                return Err(ERR);
            }
            SendMessageW(
                badge,
                WM_SETFONT,
                GetStockObject(DEFAULT_GUI_FONT) as usize,
                1,
            );
            Ok(Self { hwnd, badge })
        }
    }
    pub(crate) fn handle(&self) -> HWND {
        HWND(self.hwnd)
    }
    pub(crate) fn failed(&self) {
        let text = w!(
            "  页面未载入：关闭此页后，从管理页重新打开。  |  Page unavailable: close this page and reopen it from Manager."
        );
        unsafe {
            SetWindowTextW(self.badge, text.as_ptr());
        }
    }
    pub(crate) fn hide(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }
    pub(crate) fn place(
        &self,
        x: i32,
        y: u32,
        width: u32,
        height: u32,
        header: u32,
    ) -> platform::Result<()> {
        let (y, w, h, header) = (
            i32::try_from(y),
            i32::try_from(width),
            i32::try_from(height),
            i32::try_from(header),
        );
        let (Ok(y), Ok(w), Ok(h), Ok(header)) = (y, w, h, header) else {
            return Err(ERR);
        };
        unsafe {
            if SetWindowPos(self.badge, HWND_TOP, 0, 0, w, header, SWP_NOACTIVATE) == 0
                || SetWindowPos(
                    self.hwnd,
                    HWND_TOP,
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                ) == 0
            {
                return Err(ERR);
            }
        }
        Ok(())
    }
    pub(crate) fn reparent(&self, target: &Window, title: &str) -> platform::Result<()> {
        self.reparent_to(parent(target)?, title)
    }
    fn reparent_to(&self, target: Raw, title: &str) -> platform::Result<()> {
        let text: Vec<_> = title.encode_utf16().chain(Some(0)).collect();
        self.hide();
        unsafe {
            if SetParent(self.hwnd, target).is_null() {
                return Err(ERR);
            }
            SetWindowTextW(self.badge, text.as_ptr());
        }
        Ok(())
    }
    pub(crate) fn shown(&self) -> bool {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            IsWindowVisible(self.hwnd) != 0
                && IsIconic(GetAncestor(self.hwnd, GA_ROOT)) == 0
                && GetClientRect(self.hwnd, &mut r) != 0
                && r.right > 0
                && r.bottom > 0
        }
    }
    pub(crate) fn foreground(&self) -> bool {
        foreground(self.handle())
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires Windows WebView2 and an interactive desktop"]
fn child_bounds_tab_switch_and_detach_preserve_the_original_document() {
    use super::tests::{
        ENTRY, StoragePage, exited, open, pump_until, ready, run_directory, test_window,
    };
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2_3, ICoreWebView2_8};
    use windows::{
        Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        core::{BOOL, Interface},
    };
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    let manager = test_window();
    let detached = test_window();
    let dir = run_directory();
    let a = Surface::in_parent(manager.0, "First tab").unwrap();
    let b = Surface::in_parent(manager.0, "Second tab").unwrap();
    let pa = dir.join("one");
    let pb = dir.join("two");
    std::fs::create_dir(&pa).unwrap();
    std::fs::create_dir(&pb).unwrap();
    let (first, fa) = open(a.handle(), &pa);
    let fb = Rc::new(RefCell::new(Vec::new()));
    let log = fb.clone();
    let second = NativePane::create_warm_on(
        &b,
        &pb,
        &Url::parse(ENTRY).unwrap(),
        &crate::network::BrowserProxy::direct(),
        move |event| {
            log.borrow_mut().push(event);
            true
        },
    )
    .unwrap();
    assert!(second.0.current().is_none());
    second.promote_warm().unwrap();
    first.set_bounds(0, 31, 600, 300).unwrap();
    a.place(0, 44, 600, 331, 31).unwrap();
    second.hide_on(&b).unwrap();
    ready(&[(&first, &fa), (&second, &fb)]);
    let mut muted = BOOL::default();
    unsafe {
        second
            .0
            .current()
            .unwrap()
            .CoreWebView2()
            .unwrap()
            .cast::<ICoreWebView2_8>()
            .unwrap()
            .IsMuted(&mut muted)
            .unwrap();
    }
    assert!(
        !muted.as_bool(),
        "a claim before controller ready is a normal creation"
    );
    let one = StoragePage::install(&first);
    let two = StoragePage::install(&second);
    one.visit(&first, "", "empty");
    one.visit(&first, "?a", "alpha");
    two.visit(&second, "", "empty");
    let core = unsafe { first.0.current().unwrap().CoreWebView2().unwrap() };
    let activity = core.cast::<ICoreWebView2_3>().unwrap();
    let is_suspended = || {
        let mut flag = BOOL::default();
        unsafe { activity.IsSuspended(&mut flag).unwrap() };
        flag.as_bool()
    };
    let before = one.loaded.borrow().len();
    first.hide_on(&a).unwrap();
    first.set_background_running(false);
    pump_until(&is_suspended);
    first.set_background_running(true);
    pump_until(|| !is_suspended());
    second.set_bounds(0, 31, 600, 300).unwrap();
    b.place(0, 44, 600, 331, 31).unwrap();
    let mut visible = BOOL::default();
    unsafe {
        first.0.current().unwrap().IsVisible(&mut visible).unwrap();
    }
    assert!(
        !visible.as_bool(),
        "resume must not reveal a hidden controller"
    );
    assert_eq!(first.focus(), Err("NATIVE_NOT_VISIBLE"));
    first.set_background_running(false);
    pump_until(&is_suspended);
    a.reparent_to(detached.0, "Detached").unwrap();
    first.parent_moved().unwrap();
    first.set_bounds(0, 31, 600, 300).unwrap();
    a.place(0, 0, 600, 331, 31).unwrap();
    pump_until(|| !is_suspended());
    unsafe {
        assert_eq!(GetParent(a.hwnd), detached.0);
        assert_eq!(GetParent(b.hwnd), manager.0);
        let mut rect = windows::Win32::Foundation::RECT::default();
        first.0.current().unwrap().Bounds(&mut rect).unwrap();
        assert_eq!(rect.top, 31);
        assert_eq!(core, first.0.current().unwrap().CoreWebView2().unwrap());
        assert_eq!(
            platform::string(|p| core.DocumentTitle(p)).unwrap(),
            "probe:alpha"
        );
        let settings = core.Settings().unwrap();
        settings.IsWebMessageEnabled(&mut visible).unwrap();
        assert!(!visible.as_bool());
        settings.AreHostObjectsAllowed(&mut visible).unwrap();
        assert!(!visible.as_bool());
    }
    assert_eq!(
        one.loaded.borrow().len(),
        before,
        "tab switch and reparent must not reload"
    );
    drop(activity);
    drop(core);
    drop(first);
    drop(second);
    pump_until(|| exited(&fa) && exited(&fb));
    drop(a);
    drop(b);
    unsafe {
        DestroyWindow(manager.0);
        DestroyWindow(detached.0);
        CoUninitialize();
    }
    std::fs::remove_dir_all(dir).unwrap();
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}
fn foreground(hwnd: HWND) -> bool {
    unsafe {
        let root = GetAncestor(hwnd.0, GA_ROOT);
        !root.is_null()
            && GetForegroundWindow() == root
            && IsWindowVisible(hwnd.0) != 0
            && IsIconic(root) == 0
    }
}

impl NativePane {
    pub(crate) fn create_on(
        surface: &Surface,
        path: &Path,
        url: &Url,
        proxy: &crate::network::BrowserProxy,
        notify: impl Fn(NativeEvent) -> bool + 'static,
    ) -> platform::Result<Self> {
        Self::create_configured(surface.handle(), path, url, proxy, notify)
    }
    /// Uses the ordinary navigation/PID handoff, but cannot display or accept input yet.
    pub(crate) fn create_warm_on(
        surface: &Surface,
        path: &Path,
        url: &Url,
        proxy: &crate::network::BrowserProxy,
        notify: impl Fn(NativeEvent) -> bool + 'static,
    ) -> platform::Result<Self> {
        surface.hide();
        Self::create_with_mode(surface.handle(), path, url, proxy, PaneMode::Warm, notify)
    }
    pub(crate) fn hide_on(&self, surface: &Surface) -> platform::Result<()> {
        // Hide the clipping HWND first. A failed COM call must not leave the old tab exposed.
        surface.hide();
        if self.0.visible_bounds() {
            super::popup::cancel(&self.0);
            discard(&self.0);
        }
        self.set_bounds(0, 0, 0, 0)
    }
}

// The link stays on the STA; the worker gets a nonce, reads the trusted directory, and returns
// only its server mounts. A tab switch/navigation/lock cannot redeem an old browser gesture.
struct Link {
    nonce: u128,
    owner: Weak<State>,
    document: u64,
    source: String,
    target: Url,
    at: Instant,
}
thread_local! { static LINKS:RefCell<Vec<Link>> = const { RefCell::new(Vec::new()) }; }
const TTL: Duration = Duration::from_secs(4);
fn discard(owner: &State) {
    LINKS.with(|all| {
        all.borrow_mut()
            .retain(|l| !std::ptr::eq(l.owner.as_ptr(), owner))
    });
}
pub(super) fn offer(owner: &Rc<State>, source: String, raw: &str) {
    if !owner.interactive() || !foreground(owner.parent.get()) || !owner.mount.document(&source) {
        return;
    }
    let Some(target) = owner.mount.external(raw) else {
        return;
    };
    let nonce = uuid::Uuid::new_v4().as_u128();
    let added = LINKS.with(|all| {
        let mut all = all.borrow_mut();
        all.retain(|l| l.owner.strong_count() != 0 && l.at.elapsed() < TTL);
        if all.len() >= 6
            || all
                .iter()
                .any(|l| std::ptr::eq(l.owner.as_ptr(), Rc::as_ptr(owner)))
        {
            return false;
        }
        all.push(Link {
            nonce,
            owner: Rc::downgrade(owner),
            document: owner.doc.get(),
            source,
            target,
            at: Instant::now(),
        });
        true
    });
    if added && !(owner.notify)(NativeEvent::ExternalRequested(nonce)) {
        discard(owner);
    }
}

/// No user-supplied arguments, shell, file path or non-HTTP protocol can reach this method.
pub(crate) struct External {
    hwnd: HWND,
    owner: Weak<State>,
    document: u64,
    source: String,
    target: Url,
}
impl NativePane {
    pub(crate) fn take_external(&self, nonce: u128, mounts: &[String]) -> Option<External> {
        let l = LINKS.with(|all| {
            let mut all = all.borrow_mut();
            let i = all.iter().position(|l| {
                l.nonce == nonce && std::ptr::eq(l.owner.as_ptr(), Rc::as_ptr(&self.0))
            })?;
            Some(all.swap_remove(i))
        })?;
        let t = &self.0;
        if l.at.elapsed() >= TTL
            || !t.interactive()
            || !foreground(t.parent.get())
            || l.document != t.doc.get()
            || !t.mount.document(&l.source)
        {
            return None;
        }
        let core = unsafe { t.current()?.CoreWebView2().ok()? };
        if platform::string(|p| unsafe { core.Source(p) }).ok()? != l.source
            || !super::policy::outside_directory(&l.target, mounts)
        {
            return None;
        }
        Some(External {
            hwnd: t.parent.get(),
            owner: l.owner,
            document: l.document,
            source: l.source,
            target: l.target,
        })
    }
}
impl External {
    pub(crate) fn launch(self, still_active: impl Fn() -> bool) -> platform::Result<()> {
        let valid = || {
            still_active()
                && foreground(self.hwnd)
                && self.owner.upgrade().is_some_and(|t| {
                    t.interactive()
                        && t.doc.get() == self.document
                        && t.parent.get() == self.hwnd
                        && t.current()
                            .and_then(|c| unsafe { c.CoreWebView2().ok() })
                            .is_some_and(|c| {
                                platform::string(|p| unsafe { c.Source(p) })
                                    .is_ok_and(|s| s == self.source)
                            })
                })
        };
        if !valid() {
            return Err("NATIVE_NOT_VISIBLE");
        }
        if super::policy::confirm_external(&self.target) {
            let text: Vec<_> = format!(
                "在默认浏览器中打开此链接？\nOpen this link in your default browser?\n\n{}",
                self.target.origin().ascii_serialization()
            )
            .encode_utf16()
            .chain(Some(0))
            .collect();
            let yes = unsafe {
                MessageBoxW(
                    GetAncestor(self.hwnd.0, GA_ROOT),
                    text.as_ptr(),
                    w!("NarraFork Connector").as_ptr(),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                )
            };
            if yes != IDYES || !valid() {
                return Err("cancelled");
            }
        }
        let url: Vec<_> = self.target.as_str().encode_utf16().chain(Some(0)).collect();
        let result = unsafe {
            ShellExecuteW(
                GetAncestor(self.hwnd.0, GA_ROOT),
                w!("open").as_ptr(),
                url.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result as isize <= 32 {
            Err("EXTERNAL_BROWSER_UNAVAILABLE")
        } else {
            Ok(())
        }
    }
}
