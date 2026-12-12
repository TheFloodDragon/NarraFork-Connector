//! A private tool HWND receives Explorer callbacks on the UI thread. No menu item accepts data.
use crate::lifecycle::{Choice, Close};
use std::{
    cell::{Cell, RefCell},
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    ptr::{null, null_mut},
    rc::Rc,
};
use windows_sys::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Manager,
    Downloads,
    SetPause(bool),
    Exit,
    Lost,
}
const ICON: u32 = 1;
const CALLBACK: u32 = WM_APP + 41;
// On a second launch, only the instance holding the same profile lock may be asked to reveal
// its LOCAL manager. This hint never takes a path, changes policy, or unlocks a desktop.
const REOPEN: u32 = WM_APP + 42;
const ACK: LRESULT = 0x4e46;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn class(root: &Path) -> Vec<u16> {
    let mut hash = DefaultHasher::new();
    root.hash(&mut hash);
    wide(&format!(
        "NarraFork.Connector.Tray.v1.{:016x}",
        hash.finish()
    ))
}

pub fn reopen_existing(root: &Path) -> bool {
    let hwnd = unsafe { FindWindowW(class(root).as_ptr(), null()) };
    let mut answer = 0;
    !hwnd.is_null()
        && unsafe {
            SendMessageTimeoutW(
                hwnd,
                REOPEN,
                0,
                0,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                1200,
                &mut answer,
            ) != 0
        }
        && answer == ACK as usize
}

struct Tray {
    hwnd: HWND,
    instance: HINSTANCE,
    class: Vec<u16>,
    icon: HICON,
    restarted: u32,
    installed: Cell<bool>,
    paused: Cell<Option<bool>>,
    notify: Box<dyn Fn(Action)>,
}
thread_local! {static TRAY: RefCell<Option<Rc<Tray>>> = const {RefCell::new(None)};}
fn current() -> Option<Rc<Tray>> {
    TRAY.with(|s| s.borrow().clone())
}
impl Tray {
    fn data(&self) -> NOTIFYICONDATAW {
        let mut tip = [0; 128];
        let title = if cfg!(feature = "standalone") {
            "NarraFork Connector Standalone"
        } else {
            "NarraFork Connector"
        };
        for (to, ch) in tip.iter_mut().zip(title.encode_utf16()) {
            *to = ch;
        }
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: CALLBACK,
            hIcon: self.icon,
            szTip: tip,
            ..Default::default()
        }
    }
    fn check(&self) -> bool {
        let mut data = self.data();
        if self.installed.get() && unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0 {
            return true;
        }
        self.installed.set(false);
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
            return false;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) } == 0 {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            return false;
        }
        self.installed.set(true);
        true
    }
    fn menu(&self, point: POINT) {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        struct Menu(HMENU);
        impl Drop for Menu {
            fn drop(&mut self) {
                unsafe {
                    DestroyMenu(self.0);
                }
            }
        }
        let menu = Menu(menu);
        let append = |id: usize, title: &str, flags| unsafe {
            AppendMenuW(menu.0, flags, id, wide(title).as_ptr()) != 0
        };
        let paused = self.paused.get();
        let name = if paused == Some(true) {
            "恢复后台同步"
        } else {
            "暂停后台同步"
        };
        if !(append(1, "打开管理器", MF_STRING)
            && append(2, "下载中心", MF_STRING)
            && append(0, "", MF_SEPARATOR)
            && append(
                3,
                name,
                if paused.is_none() {
                    MF_GRAYED
                } else {
                    MF_STRING
                },
            )
            && append(4, "完全退出", MF_STRING))
        {
            return;
        }
        unsafe { SetForegroundWindow(self.hwnd) };
        let choice = unsafe {
            TrackPopupMenu(
                menu.0,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                self.hwnd,
                null(),
            )
        };
        unsafe { PostMessageW(self.hwnd, WM_NULL, 0, 0) };
        let action = match choice {
            1 => Some(Action::Manager),
            2 => Some(Action::Downloads),
            3 => paused.map(|old| Action::SetPause(!old)),
            4 => Some(Action::Exit),
            _ => None,
        };
        if let Some(action) = action {
            (self.notify)(action)
        } else {
            unsafe { Shell_NotifyIconW(NIM_SETFOCUS, &self.data()) };
        }
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            if self.installed.get() {
                Shell_NotifyIconW(NIM_DELETE, &self.data());
            }
            DestroyWindow(self.hwnd);
            UnregisterClassW(self.class.as_ptr(), self.instance);
        }
    }
}
unsafe extern "system" fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(tray) = current().filter(|t| t.hwnd == hwnd) {
        if msg == REOPEN && wp == 0 && lp == 0 {
            (tray.notify)(Action::Manager);
            return ACK;
        }
        if msg == tray.restarted {
            tray.installed.set(false);
            if !tray.check() {
                (tray.notify)(Action::Lost);
            }
            return 0;
        }
        if msg == CALLBACK && ((lp as u32 >> 16) == ICON) {
            match lp as u32 & 0xffff {
                n if n == NIN_SELECT || n == NIN_SELECT | NINF_KEY => {
                    (tray.notify)(Action::Manager)
                }
                WM_CONTEXTMENU => tray.menu(POINT {
                    x: wp as i16 as i32,
                    y: (wp >> 16) as i16 as i32,
                }),
                _ => (),
            }
            return 0;
        }
        // The process, not an unsolicited WM_CLOSE, owns this recovery window.
        if msg == WM_CLOSE {
            return 0;
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// UI thread only. This HWND also receives the registered TaskbarCreated message after Explorer restarts.
pub fn install(root: &Path, notify: impl Fn(Action) + 'static) -> bool {
    if current().is_some() {
        return ready();
    }
    let class = class(root);
    let instance = unsafe { GetModuleHandleW(null()) };
    let restarted = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
    if instance.is_null() || restarted == 0 {
        return false;
    }
    let mut icon = unsafe { LoadIconW(instance, IDI_APPLICATION) }; // bundled Tauri icon resource 32512
    if icon.is_null() {
        icon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
    }
    let wc = WNDCLASSW {
        lpfnWndProc: Some(handle),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    if icon.is_null() || unsafe { RegisterClassW(&wc) } == 0 {
        return false;
    }
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        unsafe { UnregisterClassW(class.as_ptr(), instance) };
        return false;
    }
    let tray = Rc::new(Tray {
        hwnd,
        instance,
        class,
        icon,
        restarted,
        installed: Cell::new(false),
        paused: Cell::new(None),
        notify: Box::new(notify),
    });
    TRAY.with(|s| *s.borrow_mut() = Some(tray.clone()));
    tray.check()
}
pub fn ready() -> bool {
    current().is_some_and(|t| t.check())
}
pub fn set_paused(value: Option<bool>) {
    if let Some(t) = current() {
        t.paused.set(value);
    }
}
pub fn remove() {
    let tray = TRAY.with(|s| s.borrow_mut().take());
    drop(tray); // DestroyWindow reenters the window proc; release the TLS borrow first.
}

pub fn ask_close(hwnd: HWND, background: bool, prefer_background: bool, downloads: bool) -> Choice {
    use windows_sys::Win32::UI::Controls::*;
    if hwnd.is_null() {
        return Choice::once(Close::Cancel);
    }
    let caption = wide(if cfg!(feature = "standalone") {
        "NarraFork Connector Standalone"
    } else {
        "NarraFork Connector"
    });
    let heading = wide("关闭最后一个窗口？");
    let detail = match (cfg!(feature = "standalone"), background, downloads) {
        (true, true, _) => "窗口将收至托盘并保留页面，NarraFork 服务继续运行。登录信息会保留。",
        (true, false, _) => "系统托盘不可用。完全退出也会停止受管 NarraFork 服务，登录信息会保留。",
        (false, true, false) => "留在托盘会隐藏窗口并保留已打开的页面。",
        (false, true, true) => "留在托盘会保留页面；完全退出将中止未完成的下载。",
        (false, false, false) => "系统托盘当前不可用。完全退出将停止后台同步，登录信息会保留。",
        (false, false, true) => {
            "系统托盘当前不可用。完全退出将中止下载并停止后台同步，登录信息会保留。"
        }
    };
    let content = wide(detail);
    let remember = wide("记住我的选择（下次不再提醒）");
    let run = wide(if cfg!(feature = "standalone") {
        "留在系统托盘\n受管 NarraFork 服务继续运行并保留页面；后台渲染与同步分别按设置运行。"
    } else {
        "留在系统托盘\n保留已打开的页面；后台渲染与同步分别按设置运行。"
    });
    let quit = wide(if cfg!(feature = "standalone") {
        "完全退出\n关闭所有页面，并停止受管 NarraFork 服务及其终端。"
    } else {
        "完全退出\n关闭所有页面，并停止后台工作。"
    });
    let mut buttons = Vec::new();
    if background {
        buttons.push(TASKDIALOG_BUTTON {
            nButtonID: 100,
            pszButtonText: run.as_ptr(),
        });
    }
    buttons.push(TASKDIALOG_BUTTON {
        nButtonID: 101,
        pszButtonText: quit.as_ptr(),
    });
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: hwnd,
        dwFlags: TDF_USE_COMMAND_LINKS
            | TDF_ALLOW_DIALOG_CANCELLATION
            | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: caption.as_ptr(),
        pszMainInstruction: heading.as_ptr(),
        pszContent: content.as_ptr(),
        pszVerificationText: remember.as_ptr(),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: if prefer_background && background {
            100
        } else {
            IDCANCEL
        },
        ..Default::default()
    };
    let mut choice = IDCANCEL;
    let mut checked = 0;
    if unsafe { TaskDialogIndirect(&config, &mut choice, null_mut(), &mut checked) } >= 0 {
        let action = match choice {
            100 if background => Close::Background,
            101 => Close::Exit,
            _ => Close::Cancel,
        };
        return Choice {
            action,
            remember: checked != 0,
        };
    }
    let text = if background {
        format!("{detail}\n\n是：留在系统托盘\n否：完全退出\n取消：保留窗口")
    } else {
        format!("{detail}\n\n确定要完全退出吗？")
    };
    let flags = if background {
        MB_YESNOCANCEL | MB_DEFBUTTON3
    } else {
        MB_YESNO | MB_DEFBUTTON2
    };
    let action = match unsafe {
        MessageBoxW(
            hwnd,
            wide(&text).as_ptr(),
            caption.as_ptr(),
            flags | MB_ICONQUESTION,
        )
    } {
        IDYES if background => Close::Background,
        IDNO if background => Close::Exit,
        IDYES => Close::Exit,
        _ => Close::Cancel,
    };
    Choice::once(action) // the fallback has no verification checkbox
}

pub fn preference_not_saved(hwnd: HWND) {
    unsafe {
        MessageBoxW(
            hwnd,
            wide("未能保存关窗偏好。窗口已保留，请重新关闭后选择。").as_ptr(),
            wide("NarraFork Connector").as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}

pub fn confirm_exit(hwnd: HWND, downloads: bool) -> bool {
    let msg = if cfg!(feature = "standalone") {
        "要关闭原页并停止受管 NarraFork 服务及其终端吗？会先请求优雅关闭，登录和服务数据会保留。"
    } else if downloads {
        "完全退出将中止未完成的下载，并关闭所有页面。仍要退出吗？"
    } else {
        "要完全退出并停止后台同步吗？打开的页面将关闭，登录信息会保留。"
    };
    unsafe {
        MessageBoxW(
            hwnd,
            wide(msg).as_ptr(),
            wide("NarraFork Connector").as_ptr(),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDYES
    }
}

#[cfg(feature = "standalone")]
pub fn confirm_forced_service_exit(hwnd: HWND, activity: crate::managed_process::Activity) -> bool {
    let detail = match activity {
        crate::managed_process::Activity::Active(count) => {
            format!("仍检测到 {count} 个客户端连接。")
        }
        crate::managed_process::Activity::Unknown => {
            "当前无法确认客户端连接状态；服务可能正在迁移或更新。".into()
        }
        crate::managed_process::Activity::Idle => "未检测到客户端连接，但服务尚未结束。".into(),
    };
    let message = format!(
        "NarraFork 尚未完成优雅关闭。{detail}\n\n强制终止会中断正在运行的任务和终端，未保存的数据可能丢失。\n\n是：强制终止服务并退出\n否：继续等待（也可稍后从托盘再次选择退出）"
    );
    unsafe {
        MessageBoxW(
            hwnd,
            wide(&message).as_ptr(),
            wide("NarraFork Connector Standalone").as_ptr(),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDYES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an interactive Windows desktop with Explorer"]
    fn explorer_icon_recovers_local_manager_and_leaves_no_activation_window_after_removal() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let events = seen.clone();
        let root = std::env::temp_dir().join(format!("nf-tray-test-{}", std::process::id()));
        struct Remove;
        impl Drop for Remove {
            fn drop(&mut self) {
                remove();
            }
        }
        let _remove = Remove;
        assert!(install(&root, move |event| events.borrow_mut().push(event)));
        assert!(ready());
        assert!(reopen_existing(&root));
        assert!(!reopen_existing(&root.join("unrelated")));
        let tray = current().unwrap();
        unsafe {
            SendMessageW(tray.hwnd, REOPEN, 0, 1); // no parameters accepted
            SendMessageW(
                tray.hwnd,
                CALLBACK,
                0,
                ((ICON << 16) | NIN_SELECT | NINF_KEY) as isize,
            );
            SendMessageW(tray.hwnd, CALLBACK, 0, ((2 << 16) | NIN_SELECT) as isize);
        }
        assert_eq!(&*seen.borrow(), &[Action::Manager, Action::Manager]);
        assert_ne!(unsafe { Shell_NotifyIconW(NIM_DELETE, &tray.data()) }, 0);
        unsafe {
            SendMessageW(tray.hwnd, tray.restarted, 0, 0);
        }
        assert!(ready());
        assert!(!seen.borrow().contains(&Action::Lost));
        drop(tray);
        remove();
        assert!(!ready());
        assert!(!reopen_existing(&root));
    }
}
