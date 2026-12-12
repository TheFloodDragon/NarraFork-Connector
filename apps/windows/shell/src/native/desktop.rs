//! A remote controller is a child of this clipping HWND, never a Tauri Webview.
use super::{NativeEvent, NativePane, PaneMode, State, platform};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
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
    badge: Rc<Badge>,
}

// UI-STA only. Weak timer entries cannot keep a closed or reparented surface alive.
struct Badge {
    hwnd: Raw,
    area: Cell<(i32, i32)>,
    compact: Cell<bool>,
    title: RefCell<Vec<u16>>,
    preparing: Cell<bool>,
    failed: Cell<bool>,
    timer: Cell<usize>,
    deadline: Cell<Option<Instant>>,
}
fn zoom_label(factor: f64) -> Option<String> {
    let percent = (factor * 100.0).round();
    (factor.is_finite()
        && factor > 0.0
        && percent.is_finite()
        && (1.0..=10_000.0).contains(&percent))
    .then(|| format!("  {percent:.0}%  "))
}
fn status_rect(width: i32, height: i32, compact: bool) -> RECT {
    let width = width.max(0);
    let height = height.max(0);
    let span = if compact {
        height.saturating_mul(3).min(width)
    } else {
        width
    };
    RECT {
        left: width - span,
        top: 0,
        right: width,
        bottom: height,
    }
}
const NOTICE_MS: u32 = 2000;
thread_local! {
    static NOTICES: RefCell<BTreeMap<usize, Weak<Badge>>> = const { RefCell::new(BTreeMap::new()) };
}
impl Badge {
    fn cancel(&self) {
        let timer = self.timer.replace(0);
        self.deadline.set(None);
        if timer != 0 {
            unsafe {
                KillTimer(null_mut(), timer);
            }
            // The UI registry can be dropped after this thread-local timer map.
            let _ = NOTICES.try_with(|all| all.borrow_mut().remove(&timer));
        }
    }
    fn restore(&self) -> platform::Result<()> {
        if self.failed.get() || self.timer.get() != 0 {
            return Ok(());
        }
        self.compact.set(false);
        if !self.preparing.get() {
            unsafe {
                ShowWindow(self.hwnd, SW_HIDE);
            }
            return Ok(());
        }
        let title = self.title.borrow();
        if unsafe { SetWindowTextW(self.hwnd, title.as_ptr()) } == 0 {
            return Err(ERR);
        }
        self.show()
    }
    fn position(&self, reveal: bool) -> platform::Result<()> {
        let (width, height) = self.area.get();
        let bounds = status_rect(width, height, self.compact.get());
        let flags = SWP_NOACTIVATE | if reveal { SWP_SHOWWINDOW } else { 0 };
        if unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                flags,
            )
        } == 0
        {
            return Err(ERR);
        }
        Ok(())
    }
    fn show(&self) -> platform::Result<()> {
        self.position(true)
    }
    fn notice(self: &Rc<Self>, text: &str, compact: bool) -> platform::Result<()> {
        if self.failed.get() {
            return Ok(());
        }
        self.cancel();
        self.compact.set(compact);
        let text: Vec<_> = text.encode_utf16().chain(Some(0)).collect();
        if unsafe { SetWindowTextW(self.hwnd, text.as_ptr()) } == 0 {
            return Err(ERR);
        }
        self.show()?;
        let deadline = Instant::now() + Duration::from_millis(u64::from(NOTICE_MS));
        let timer = unsafe { SetTimer(null_mut(), 0, NOTICE_MS, Some(notice_tick)) };
        if timer == 0 {
            let _ = self.restore();
            return Err(ERR);
        }
        self.timer.set(timer);
        self.deadline.set(Some(deadline));
        NOTICES.with(|all| all.borrow_mut().insert(timer, Rc::downgrade(self)));
        Ok(())
    }
}
unsafe extern "system" fn notice_tick(_: Raw, _: u32, timer: usize, _: u32) {
    let owner = NOTICES
        .try_with(|all| all.borrow().get(&timer).cloned())
        .ok()
        .flatten();
    let Some(badge) = owner.and_then(|owner| owner.upgrade()) else {
        return;
    };
    // A queued message for a cancelled timer must not expire a newer notice early,
    // even if Windows has recycled the timer ID in the meantime.
    if badge.timer.get() == timer
        && badge
            .deadline
            .get()
            .is_some_and(|deadline| Instant::now() >= deadline)
    {
        badge.cancel();
        let _ = badge.restore();
    }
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
        let text: Vec<_> = format!("  正在准备网页... | Preparing page... {title}")
            .encode_utf16()
            .chain(Some(0))
            .collect();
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
            // Compose the readout independently of the GPU-backed WebView2 content.
            // It remains a child of this clip, without activation and with mouse input
            // passing through, rather than a new top-level or privileged web overlay.
            let create_badge = |style| {
                CreateWindowExW(
                    style,
                    w!("STATIC").as_ptr(),
                    text.as_ptr(),
                    WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | 0x80 | 0x200 | 0x4000,
                    0,
                    0,
                    0,
                    0,
                    hwnd,
                    null_mut(),
                    null_mut(),
                    std::ptr::null(),
                )
            };
            let mut badge = create_badge(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE);
            if badge.is_null() {
                badge = create_badge(WS_EX_NOACTIVATE);
            }
            if badge.is_null() {
                DestroyWindow(hwnd);
                return Err(ERR);
            }
            // A layered HWND is invisible until its alpha/color-key attributes are set.
            // Keep the ordinary control as a fallback; optional compositing must never
            // prevent an otherwise usable remote page from opening.
            if SetLayeredWindowAttributes(badge, 0, 255, LWA_ALPHA) == 0 {
                SetWindowLongPtrW(badge, GWL_EXSTYLE, WS_EX_NOACTIVATE as isize);
            }
            SendMessageW(
                badge,
                WM_SETFONT,
                GetStockObject(DEFAULT_GUI_FONT) as usize,
                1,
            );
            Ok(Self {
                hwnd,
                badge: Rc::new(Badge {
                    hwnd: badge,
                    area: Cell::new((0, 0)),
                    compact: Cell::new(false),
                    title: RefCell::new(text),
                    preparing: Cell::new(true),
                    failed: Cell::new(false),
                    timer: Cell::new(0),
                    deadline: Cell::new(None),
                }),
            })
        }
    }
    pub(crate) fn handle(&self) -> HWND {
        HWND(self.hwnd)
    }
    pub(crate) fn failed(&self) {
        self.badge.cancel();
        self.badge.compact.set(false);
        self.badge.failed.set(true);
        let text = w!(
            "  页面未载入：关闭此页后，从管理页重新打开。  |  Page unavailable: close this page and reopen it from Manager."
        );
        unsafe {
            SetWindowTextW(self.badge.hwnd, text.as_ptr());
        }
        let _ = self.badge.show();
    }
    pub(crate) fn set_ready(&self, ready: bool) {
        if self.badge.preparing.replace(!ready) != !ready {
            let _ = self.badge.restore();
        }
    }
    pub(crate) fn shortcut_unavailable(&self) -> platform::Result<()> {
        self.badge.notice(
            "  此页面未提供该操作。  |  This page does not expose that action.",
            false,
        )
    }
    pub(crate) fn zoom_changed(&self, factor: f64) -> platform::Result<()> {
        let Some(label) = zoom_label(factor) else {
            return Ok(());
        };
        self.badge.notice(&label, true)
    }
    pub(crate) fn hide(&self) {
        self.badge.cancel();
        let _ = self.badge.restore();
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
        status_height: u32,
    ) -> platform::Result<()> {
        let (y, w, h, status_height) = (
            i32::try_from(y),
            i32::try_from(width),
            i32::try_from(height),
            i32::try_from(status_height.min(height)),
        );
        let (Ok(y), Ok(w), Ok(h), Ok(status_height)) = (y, w, h, status_height) else {
            return Err(ERR);
        };
        self.badge.area.set((w, status_height));
        if unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        } == 0
        {
            return Err(ERR);
        }
        // Moving/showing the clip can reposition WebView2's child windows. Raise the
        // readout afterwards, without revealing one that has already expired.
        self.badge.position(false)
    }
    pub(crate) fn reparent(&self, target: &Window, title: &str) -> platform::Result<()> {
        self.reparent_to(parent(target)?, title)
    }
    fn reparent_to(&self, target: Raw, title: &str) -> platform::Result<()> {
        let text: Vec<_> = format!("  正在准备网页... | Preparing page... {title}")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        self.hide();
        unsafe {
            if SetParent(self.hwnd, target).is_null() {
                return Err(ERR);
            }
            self.badge.title.replace(text);
            if !self.badge.failed.get() {
                let _ = self.badge.restore();
            }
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
    first.set_bounds(0, 0, 600, 331).unwrap();
    a.place(0, 44, 600, 331, 31).unwrap();
    second.hide_on(&b).unwrap();
    ready(&[(&first, &fa), (&second, &fb)]);
    a.set_ready(true);
    b.set_ready(true);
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
    second.set_bounds(0, 0, 600, 331).unwrap();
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
    first.set_bounds(0, 0, 600, 331).unwrap();
    a.place(0, 0, 600, 331, 31).unwrap();
    pump_until(|| !is_suspended());
    unsafe {
        assert_eq!(GetParent(a.hwnd), detached.0);
        assert_eq!(GetParent(b.hwnd), manager.0);
        let mut rect = windows::Win32::Foundation::RECT::default();
        first.0.current().unwrap().Bounds(&mut rect).unwrap();
        assert_eq!(rect.top, 0);
        assert_eq!(rect.bottom, 331);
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
#[cfg(test)]
mod notice_tests {
    use super::*;

    fn text(surface: &Surface) -> String {
        let mut buffer = [0u16; 256];
        let length = unsafe {
            GetWindowTextW(surface.badge.hwnd, buffer.as_mut_ptr(), buffer.len() as i32)
        };
        String::from_utf16(&buffer[..length as usize]).unwrap()
    }
    fn visible(surface: &Surface) -> bool {
        (unsafe { GetWindowLongPtrW(surface.badge.hwnd, GWL_STYLE) } as u32 & WS_VISIBLE) != 0
    }

    #[test]
    fn zoom_readout_is_bounded_and_uses_the_actual_rounded_factor() {
        for (factor, label) in [
            (0.5, "50%"),
            (1.0, "100%"),
            (1.25, "125%"),
            (1.5, "150%"),
            (1.333_333, "133%"),
        ] {
            assert_eq!(zoom_label(factor).unwrap().trim(), label);
        }
        for factor in [
            0.0,
            -1.0,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::MAX,
            101.0,
        ] {
            assert!(zoom_label(factor).is_none());
        }
    }

    #[test]
    fn compact_status_stays_inside_its_own_native_content() {
        for (width, height) in [
            (640, 31),
            (1, 1),
            (0, 31),
            (-1, 31),
            (20, -1),
            (i32::MAX, i32::MAX),
        ] {
            for compact in [false, true] {
                let rect = status_rect(width, height, compact);
                assert!(rect.left >= 0);
                assert_eq!(rect.right, width.max(0));
                assert_eq!(rect.top, 0);
                assert_eq!(rect.bottom, height.max(0));
                assert!(rect.right - rect.left <= width.max(0));
            }
        }
        let rect = status_rect(640, 31, true);
        assert_eq!((rect.left, rect.right, rect.bottom), (547, 640, 31));
    }

    #[test]
    fn zoom_readout_composes_above_overlapping_native_children_without_activation() {
        let parent = super::super::tests::test_window();
        let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let surface = Surface::in_parent(parent.0, "Fixture").unwrap();
        surface.set_ready(true);
        surface.place(0, 0, 640, 360, 31).unwrap();
        // A later-created, full-size native child reproduces the browser's overlap.
        // This is a Win32 z-order fixture, not a claim of WebView2 GPU pixel coverage.
        let content = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC").as_ptr(),
                w!("Overlapping content").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                0,
                0,
                640,
                360,
                surface.hwnd,
                null_mut(),
                null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!content.is_null());
        // Child creation does not guarantee top-of-z-order placement. Establish
        // the overlap explicitly, without activating either fixture window.
        assert_ne!(
            unsafe { SetWindowPos(content, HWND_TOP, 0, 0, 640, 360, SWP_NOACTIVATE) },
            0
        );
        assert_eq!(unsafe { GetTopWindow(surface.hwnd) }, content);
        surface.zoom_changed(1.25).unwrap();
        assert_eq!(unsafe { GetTopWindow(surface.hwnd) }, surface.badge.hwnd);
        let style = unsafe { GetWindowLongPtrW(surface.badge.hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(style & WS_EX_NOACTIVATE, 0);
        if style & WS_EX_LAYERED != 0 {
            assert_ne!(style & WS_EX_TRANSPARENT, 0);
            let (mut color, mut alpha, mut flags) = (0, 0, 0);
            assert_ne!(
                unsafe {
                    GetLayeredWindowAttributes(
                        surface.badge.hwnd,
                        &mut color,
                        &mut alpha,
                        &mut flags,
                    )
                },
                0
            );
            assert_eq!(alpha, 255, "the readout must not be fully transparent");
            assert_ne!(flags & LWA_ALPHA, 0);
        }
        assert_ne!(
            unsafe { SetWindowPos(content, HWND_TOP, 0, 0, 640, 360, SWP_NOACTIVATE) },
            0
        );
        surface.place(0, 0, 480, 240, 31).unwrap();
        assert_eq!(unsafe { GetTopWindow(surface.hwnd) }, surface.badge.hwnd);
        assert!(visible(&surface));
        surface.hide();
        surface.place(0, 0, 480, 240, 31).unwrap();
        assert!(
            !visible(&surface),
            "layout must not resurrect an expired notice"
        );
        assert_eq!(
            unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() },
            focus,
        );
        drop(surface);
        unsafe {
            DestroyWindow(parent.0);
        }
    }

    // Hidden Win32 controls only; no WebView2, physical input or foreground activation.
    #[test]
    fn zoom_overlay_refreshes_without_resizing_or_focusing_its_surface() {
        let parent = super::super::tests::test_window();
        let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let surface = Surface::in_parent(parent.0, "Fixture").unwrap();
        surface.set_ready(true);
        surface.place(0, 0, 640, 360, 31).unwrap();
        let mut before = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            assert_ne!(GetClientRect(surface.hwnd, &mut before), 0);
        }
        surface.zoom_changed(1.25).unwrap();
        assert!(visible(&surface));
        assert!(surface.badge.compact.get());
        assert_eq!(text(&surface).trim(), "125%");
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut readout = frame;
        unsafe {
            assert_ne!(GetWindowRect(surface.hwnd, &mut frame), 0);
            assert_ne!(GetWindowRect(surface.badge.hwnd, &mut readout), 0);
        }
        assert_eq!(readout.right, frame.right);
        assert_eq!(readout.right - readout.left, 93);
        let old = surface.badge.timer.get();
        surface.zoom_changed(1.5).unwrap();
        let timer = surface.badge.timer.get();
        unsafe {
            notice_tick(null_mut(), 0, old, 0);
        }
        assert_eq!(surface.badge.timer.get(), timer);
        assert_eq!(text(&surface).trim(), "150%");
        surface.zoom_changed(f64::NAN).unwrap();
        assert_eq!(surface.badge.timer.get(), timer);
        let mut after = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            assert_ne!(GetClientRect(surface.hwnd, &mut after), 0);
        }
        assert_eq!((before.right, before.bottom), (after.right, after.bottom));
        surface.badge.deadline.set(Some(Instant::now()));
        unsafe {
            notice_tick(null_mut(), 0, timer, 0);
        }
        assert!(!visible(&surface));
        surface.zoom_changed(1.0).unwrap();
        assert_eq!(text(&surface).trim(), "100%");
        surface.hide();
        assert!(!visible(&surface));
        assert_eq!(surface.badge.timer.get(), 0);
        surface.failed();
        surface.zoom_changed(1.25).unwrap();
        assert!(!surface.badge.compact.get());
        assert!(text(&surface).contains("Page unavailable"));
        assert_eq!(
            unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() },
            focus,
        );
        drop(surface);
        unsafe {
            DestroyWindow(parent.0);
        }
    }

    #[test]
    fn unavailable_notice_expires_without_changing_focus() {
        let parent = super::super::tests::test_window();
        let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        let surface = Surface::in_parent(parent.0, "Fixture").unwrap();
        surface.set_ready(true);
        assert!(!visible(&surface));
        surface.shortcut_unavailable().unwrap();
        assert!(visible(&surface));
        assert!(text(&surface).contains("does not expose that action"));
        let old = surface.badge.timer.get();
        assert_ne!(old, 0);
        surface.shortcut_unavailable().unwrap();
        let current = surface.badge.timer.get();
        unsafe {
            notice_tick(null_mut(), 0, old, 0);
        }
        assert_eq!(surface.badge.timer.get(), current);
        assert!(visible(&surface));
        surface.badge.deadline.set(Some(Instant::now()));
        unsafe {
            notice_tick(null_mut(), 0, current, 0);
        }
        assert_eq!(surface.badge.timer.get(), 0);
        assert!(!visible(&surface));
        surface.shortcut_unavailable().unwrap();
        surface.hide();
        assert_eq!(surface.badge.timer.get(), 0);
        assert!(!visible(&surface));
        assert_eq!(
            unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() },
            focus,
        );
        drop(surface);
        unsafe {
            DestroyWindow(parent.0);
        }
    }

    #[test]
    fn preparing_overlay_retires_at_ready_without_losing_failure_status() {
        let parent = super::super::tests::test_window();
        let surface = Surface::in_parent(parent.0, "Fixture").unwrap();
        assert!(visible(&surface));
        assert!(text(&surface).contains("Preparing page"));
        surface.shortcut_unavailable().unwrap();
        let timer = surface.badge.timer.get();
        surface.badge.deadline.set(Some(Instant::now()));
        unsafe {
            notice_tick(null_mut(), 0, timer, 0);
        }
        assert!(visible(&surface));
        assert!(text(&surface).contains("Preparing page"));
        surface.set_ready(true);
        assert!(!visible(&surface));
        surface.set_ready(false);
        assert!(visible(&surface));
        surface.failed();
        surface.set_ready(true);
        assert!(visible(&surface));
        assert!(text(&surface).contains("Page unavailable"));
        drop(surface);
        unsafe {
            DestroyWindow(parent.0);
        }
    }

    #[test]
    fn failure_and_drop_cancel_notices_without_stale_window_writes() {
        let parent = super::super::tests::test_window();
        let surface = Surface::in_parent(parent.0, "Fixture").unwrap();
        surface.set_ready(true);
        surface.shortcut_unavailable().unwrap();
        let timer = surface.badge.timer.get();
        surface.failed();
        assert_eq!(surface.badge.timer.get(), 0);
        unsafe {
            notice_tick(null_mut(), 0, timer, 0);
        }
        surface.shortcut_unavailable().unwrap();
        assert!(visible(&surface));
        assert!(text(&surface).contains("Page unavailable"));
        drop(surface);
        let surface = Surface::in_parent(parent.0, "Replacement").unwrap();
        surface.set_ready(true);
        surface.shortcut_unavailable().unwrap();
        let timer = surface.badge.timer.get();
        drop(surface);
        assert!(NOTICES.with(|all| !all.borrow().contains_key(&timer)));
        unsafe {
            notice_tick(null_mut(), 0, timer, 0);
            DestroyWindow(parent.0);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.badge.cancel();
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
