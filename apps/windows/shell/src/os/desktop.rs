//! A private, invisible top-level HWND on a dedicated message thread. No web messages.
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::{
    io,
    mem::size_of,
    ptr::{null, null_mut},
    rc::Rc,
};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{
    HPOWERNOTIFY, RegisterSuspendResumeNotification, UnregisterSuspendResumeNotification,
};
use windows_sys::Win32::System::RemoteDesktop::*;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, GetCurrentThreadId, INFINITE, SetEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[repr(u8)]
#[serde(rename_all = "camelCase")]
pub enum DesktopState {
    Unknown = 0,
    Locked = 1,
    Unlocked = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DesktopReason {
    Started,
    SessionLocked,
    SessionChanged,
    Suspended,
    Resumed,
    Verified,
    MonitorLost,
}

/// Unknown and Locked both invalidate all private panes, including pending opens.
/// Unlocked permits a new explicit open; it never restores an old pane or identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopEvent {
    pub state: DesktopState,
    pub reason: DesktopReason,
}

fn session_id() -> io::Result<u32> {
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if session == 0 {
        return Err(io::Error::other("not an interactive Windows session"));
    }
    Ok(session)
}

fn classify(
    expected: u32,
    level: u32,
    id: u32,
    status: WTS_CONNECTSTATE_CLASS,
    flags: i32,
) -> DesktopState {
    if expected == 0 || level != 1 || id != expected || status != WTSActive {
        return DesktopState::Unknown;
    }
    match flags as u32 {
        WTS_SESSIONSTATE_UNLOCK => DesktopState::Unlocked,
        WTS_SESSIONSTATE_LOCK => DesktopState::Locked,
        _ => DesktopState::Unknown,
    }
}

fn query(session: u32) -> DesktopState {
    let mut buffer = null_mut();
    let mut bytes = 0;
    if unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            session,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
    } == 0
        || buffer.is_null()
    {
        return DesktopState::Unknown;
    }
    let info = buffer.cast::<WTSINFOEXW>();
    let state = if (bytes as usize) >= size_of::<WTSINFOEXW>()
        && info.is_aligned()
        && unsafe { (*info).Level } == 1
    {
        // Do not copy (or inspect/log) usernames, domain names or activity timestamps.
        let l1 = unsafe { &(*info).Data.WTSInfoExLevel1 };
        classify(session, 1, l1.SessionId, l1.SessionState, l1.SessionFlags)
    } else {
        DesktopState::Unknown
    };
    unsafe {
        WTSFreeMemory(buffer.cast());
    }
    state
}

pub(super) fn current_desktop() -> DesktopState {
    session_id().map(query).unwrap_or(DesktopState::Unknown)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Signal {
    Lock,
    Disconnect,
    Recheck,
    Sleep,
    AutoWake,
    UserWake,
}

fn signal(session: u32, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<Signal> {
    let code = u32::try_from(wp).ok()?;
    match msg {
        WM_WTSSESSION_CHANGE if u32::try_from(lp).ok() == Some(session) => match code {
            WTS_SESSION_LOCK => Some(Signal::Lock),
            WTS_CONSOLE_DISCONNECT
            | WTS_REMOTE_DISCONNECT
            | WTS_SESSION_LOGOFF
            | WTS_SESSION_TERMINATE => Some(Signal::Disconnect),
            // 0xF is WTS_SESSION_DESKTOP_READY, missing from some SDK projections.
            WTS_CONSOLE_CONNECT
            | WTS_REMOTE_CONNECT
            | WTS_SESSION_LOGON
            | WTS_SESSION_UNLOCK
            | WTS_SESSION_REMOTE_CONTROL
            | 0xF => Some(Signal::Recheck),
            _ => None,
        },
        WM_POWERBROADCAST => match code {
            PBT_APMSUSPEND | PBT_APMSTANDBY => Some(Signal::Sleep),
            PBT_APMRESUMEAUTOMATIC => Some(Signal::AutoWake),
            PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL | PBT_APMRESUMESTANDBY => {
                Some(Signal::UserWake)
            }
            _ => None,
        },
        _ => None,
    }
}

struct Listener {
    session: u32,
    state: Arc<AtomicU8>,
    callback: Box<dyn Fn(DesktopEvent)>,
    sleeping: Cell<bool>,
    revision: Cell<u64>,
    failed: Cell<bool>,
}
impl Listener {
    fn publish(&self, state: DesktopState, reason: DesktopReason) {
        if self.failed.get() {
            return;
        }
        self.state.store(state as u8, Ordering::SeqCst);
        // Never allow Rust unwinding across USER32's WNDPROC boundary.
        if catch_unwind(AssertUnwindSafe(|| {
            (self.callback)(DesktopEvent { state, reason })
        }))
        .is_err()
        {
            self.failed.set(true);
            self.state
                .store(DesktopState::Unknown as u8, Ordering::SeqCst);
            unsafe {
                PostQuitMessage(1);
            }
        }
    }
    fn apply(&self, signal: Signal, verify: impl FnOnce() -> DesktopState) {
        if self.failed.get() {
            return;
        }
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        let reason = match signal {
            Signal::Lock => {
                self.publish(DesktopState::Locked, DesktopReason::SessionLocked);
                return;
            }
            Signal::Disconnect => {
                self.publish(DesktopState::Unknown, DesktopReason::SessionChanged);
                return;
            }
            Signal::Sleep => {
                self.sleeping.set(true);
                self.publish(DesktopState::Unknown, DesktopReason::Suspended);
                return;
            }
            Signal::AutoWake => {
                self.sleeping.set(false);
                self.publish(DesktopState::Unknown, DesktopReason::Resumed);
                return;
            }
            Signal::UserWake => {
                self.sleeping.set(false);
                DesktopReason::Resumed
            }
            Signal::Recheck => DesktopReason::SessionChanged,
        };
        // Invalidate the prior desktop BEFORE the possibly blocking native query.
        self.publish(DesktopState::Unknown, reason);
        if !self.sleeping.get() && revision == self.revision.get() && !self.failed.get() {
            let observed = verify();
            // A sent window message can reenter during a native query/callback.
            if observed != DesktopState::Unknown && revision == self.revision.get() {
                self.publish(observed, DesktopReason::Verified);
            }
        }
    }
}

thread_local! { static LISTENER: RefCell<Option<Rc<Listener>>> = const { RefCell::new(None) }; }
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let listener = LISTENER.with(|slot| slot.borrow().clone());
    if let Some(l) = listener {
        if let Some(s) = signal(l.session, msg, wp, lp) {
            l.apply(s, || query(l.session));
            return isize::from(msg == WM_POWERBROADCAST);
        }
        if msg == WM_CLOSE || msg == WM_NCDESTROY || (msg == WM_ENDSESSION && wp != 0) {
            l.publish(DesktopState::Unknown, DesktopReason::MonitorLost);
            l.failed.set(true);
            unsafe {
                PostQuitMessage(0);
            }
            if msg == WM_CLOSE {
                return 0;
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

struct NativeWindow {
    hwnd: HWND,
    instance: HINSTANCE,
    class: Vec<u16>,
    session_registered: bool,
    power: HPOWERNOTIFY,
}
impl NativeWindow {
    fn register() -> io::Result<Self> {
        let instance = unsafe { GetModuleHandleW(null()) };
        if instance.is_null() {
            return Err(io::Error::last_os_error());
        }
        let class: Vec<_> = format!("NarraFork.Connector.Desktop.v1.{}\0", unsafe {
            GetCurrentThreadId()
        })
        .encode_utf16()
        .collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut this = Self {
            hwnd: null_mut(),
            instance,
            class,
            session_registered: false,
            power: 0,
        };
        this.hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                this.class.as_ptr(),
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
        if this.hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        if unsafe { WTSRegisterSessionNotification(this.hwnd, NOTIFY_FOR_THIS_SESSION) } == 0 {
            return Err(io::Error::last_os_error());
        }
        this.session_registered = true;
        this.power =
            unsafe { RegisterSuspendResumeNotification(this.hwnd, DEVICE_NOTIFY_WINDOW_HANDLE) };
        if this.power == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(this)
    }
}
impl Drop for NativeWindow {
    fn drop(&mut self) {
        unsafe {
            if self.power != 0 {
                UnregisterSuspendResumeNotification(self.power);
            }
            if self.session_registered {
                WTSUnRegisterSessionNotification(self.hwnd);
            }
            if !self.hwnd.is_null() {
                DestroyWindow(self.hwnd);
            }
            UnregisterClassW(self.class.as_ptr(), self.instance);
        }
    }
}

fn pump(stop: &OwnedHandle) {
    let handle = stop.as_raw_handle();
    let mut msg = MSG::default();
    loop {
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(1, &handle, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if result != WAIT_OBJECT_0 + 1 {
            return;
        } // Stop event or native wait failure.
        // Bound draining so a flooded queue does not prevent orderly shutdown.
        for _ in 0..64 {
            if unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            if msg.message == WM_QUIT {
                return;
            }
            unsafe {
                DispatchMessageW(&msg);
            }
        }
    }
}

pub struct OsMonitor {
    state: Arc<AtomicU8>,
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
}
impl OsMonitor {
    /// On failure keep the manager and treat the desktop as Unknown. Callback runs
    /// on the monitor thread; enqueue UI work, never synchronously wait for the UI.
    pub fn start(callback: impl Fn(DesktopEvent) + Send + 'static) -> io::Result<Self> {
        let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let stop = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw) });
        let state = Arc::new(AtomicU8::new(DesktopState::Unknown as u8));
        let (watch_state, watch_stop) = (state.clone(), stop.clone());
        let (ready_tx, ready_rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("nf-desktop-monitor".into())
            .spawn(move || {
                let (session, _window) =
                    match session_id().and_then(|s| NativeWindow::register().map(|w| (s, w))) {
                        Ok(v) => v,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                let listener = Rc::new(Listener {
                    session,
                    state: watch_state,
                    callback: Box::new(callback),
                    sleeping: Cell::new(false),
                    revision: Cell::new(0),
                    failed: Cell::new(false),
                });
                LISTENER.with(|slot| *slot.borrow_mut() = Some(listener.clone()));
                let initial = query(session); // Register BOTH sources before measuring the initial state.
                if listener.revision.get() == 0 {
                    listener.publish(initial, DesktopReason::Started);
                }
                let _ = ready_tx.send(if listener.failed.get() {
                    Err(io::Error::other("desktop monitor unavailable"))
                } else {
                    Ok(())
                });
                pump(&watch_stop);
                listener.publish(DesktopState::Unknown, DesktopReason::MonitorLost);
                LISTENER.with(|slot| slot.borrow_mut().take());
                // NativeWindow unregisters and destroys the HWND here, on the owning thread.
            })?;
        let this = Self {
            state,
            stop,
            worker: Some(worker),
        };
        ready_rx
            .recv()
            .map_err(|_| io::Error::other("desktop monitor unavailable"))??;
        Ok(this)
    }
    pub fn state(&self) -> DesktopState {
        match self.state.load(Ordering::SeqCst) {
            1 => DesktopState::Locked,
            2 => DesktopState::Unlocked,
            _ => DesktopState::Unknown,
        }
    }
}
impl Drop for OsMonitor {
    fn drop(&mut self) {
        self.state
            .store(DesktopState::Unknown as u8, Ordering::SeqCst);
        unsafe {
            SetEvent(self.stop.as_raw_handle());
        }
        if let Some(worker) = self.worker.take() {
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_disconnected_or_mismatched_desktop_never_unlocks() {
        assert_eq!(classify(8, 1, 8, WTSActive, 1), DesktopState::Unlocked);
        assert_eq!(classify(8, 1, 8, WTSActive, 0), DesktopState::Locked);
        for s in [
            classify(8, 1, 8, WTSDisconnected, 1),
            classify(8, 1, 8, WTSActive, -1),
            classify(8, 2, 8, WTSActive, 1),
            classify(8, 1, 9, WTSActive, 1),
            classify(0, 1, 0, WTSActive, 1),
        ] {
            assert_eq!(s, DesktopState::Unknown);
        }
        assert_eq!(
            signal(8, WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK as usize, 9),
            None
        );
    }
    #[test]
    fn suspend_and_auto_wake_never_reopen_or_even_claim_presence() {
        let (tx, rx) = mpsc::channel();
        let l = Listener {
            session: 4,
            state: Arc::new(AtomicU8::new(2)),
            callback: Box::new(move |v| tx.send(v).unwrap()),
            sleeping: Cell::new(false),
            revision: Cell::new(0),
            failed: Cell::new(false),
        };
        l.apply(Signal::Sleep, || panic!("no positive query while sleeping"));
        l.apply(Signal::Recheck, || panic!("no unlock while sleeping"));
        l.apply(Signal::AutoWake, || {
            panic!("unattended resume is not an unlock")
        });
        l.apply(Signal::UserWake, || DesktopState::Unlocked);
        let states: Vec<_> = rx.try_iter().map(|e| e.state).collect();
        assert_eq!(
            states,
            [
                DesktopState::Unknown,
                DesktopState::Unknown,
                DesktopState::Unknown,
                DesktopState::Unknown,
                DesktopState::Unlocked
            ]
        );
    }
    #[test]
    fn reentrant_lock_invalidates_an_older_positive_query() {
        let (tx, rx) = mpsc::channel();
        let l = Listener {
            session: 7,
            state: Arc::new(AtomicU8::new(0)),
            callback: Box::new(move |v| tx.send(v).unwrap()),
            sleeping: Cell::new(false),
            revision: Cell::new(0),
            failed: Cell::new(false),
        };
        l.apply(Signal::Recheck, || {
            l.apply(Signal::Lock, || unreachable!());
            DesktopState::Unlocked
        });
        assert_eq!(
            rx.try_iter().map(|e| e.state).collect::<Vec<_>>(),
            [DesktopState::Unknown, DesktopState::Locked]
        );
    }
    #[test]
    #[ignore = "requires an interactive Windows session with WTS and power registration"]
    fn live_monitor_registers_reports_a_fact_and_shuts_down() {
        let (tx, rx) = mpsc::channel();
        let monitor = OsMonitor::start(move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        let e = rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        assert_eq!(e.reason, DesktopReason::Started);
        assert_eq!(e.state, monitor.state());
        drop(monitor);
        assert!(rx.try_iter().any(|v| v.state == DesktopState::Unknown && v.reason == DesktopReason::MonitorLost));
    }
}
