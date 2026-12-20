use super::{AUMID, CLSID, READY, RtApartment, denied, elevated, identity};
use crate::notices::Activation;
#[path = "caller.rs"]
mod caller;
use std::{
    ffi::c_void,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};
use windows::Win32::Foundation::{
    CLASS_E_NOAGGREGATION, E_ACCESSDENIED, E_FAIL, E_INVALIDARG, E_POINTER,
};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CoRegisterClassObject, CoRevokeClassObject, IClassFactory,
    IClassFactory_Impl, REGCLS_MULTIPLEUSE,
};
use windows::Win32::UI::Notifications::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    NOTIFICATION_USER_INPUT_DATA,
};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::core::{BOOL, Error, GUID, IUnknown, Interface, PCWSTR, Ref, implement};

type OnOpen = Arc<dyn Fn(Activation) + Send + Sync>;

// Both input strings are COM-marshalled LPCWSTR. Stop on the first terminator;
// never allocate or scan an unbounded payload supplied by another local client.
fn ascii(value: PCWSTR, count: usize) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let mut out = String::with_capacity(count);
    for i in 0..count {
        let c = unsafe { *value.0.add(i) };
        if c == 0 {
            return Some(out);
        }
        if c > 127 {
            return None;
        }
        out.push(c as u8 as char);
    }
    (unsafe { *value.0.add(count) } == 0).then_some(out)
}

fn argument(value: PCWSTR) -> Option<Activation> {
    if value.is_null() {
        return None;
    }
    let mut out = String::with_capacity(72);
    // An ASCII view ID is 32 bytes; a decision is decide:<view ID>:<local nonce> (72).
    for i in 0..=72 {
        let c = unsafe { *value.0.add(i) };
        if c == 0 {
            return Activation::parse(&out);
        }
        if c > 127 || i == 72 {
            return None;
        }
        out.push(c as u8 as char);
    }
    None
}

#[implement(INotificationActivationCallback)]
struct Activator {
    on_open: OnOpen,
    live: Arc<AtomicBool>,
}
impl INotificationActivationCallback_Impl for Activator_Impl {
    fn Activate(
        &self,
        app: &PCWSTR,
        args: &PCWSTR,
        _: *const NOTIFICATION_USER_INPUT_DATA,
        count: u32,
    ) -> windows::core::Result<()> {
        if !self.live.load(Ordering::Acquire)
            || count != 0
            || ascii(*app, AUMID.len()).as_deref() != Some(AUMID)
        {
            return Err(Error::from_hresult(E_ACCESSDENIED));
        }
        let activation = argument(*args).ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
        if !matches!(activation, Activation::View(_))
            && (!caller::trusted_notification_process()
                || !NotificationRuntime::decision_desktop_unlocked())
        {
            return Err(Error::from_hresult(E_ACCESSDENIED));
        }
        // Arbitrary COM clients may at most send a view hint. A decision additionally requires
        // a system notification RPC caller plus a live, one-use grant kept by the native host.
        catch_unwind(AssertUnwindSafe(|| (self.on_open)(activation)))
            .map_err(|_| Error::from_hresult(E_FAIL))
    }
}

#[implement(IClassFactory)]
struct Factory {
    on_open: OnOpen,
    live: Arc<AtomicBool>,
}
impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        unsafe {
            *out = null_mut();
        }
        if !outer.is_null() {
            return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
        }
        let activator: INotificationActivationCallback = Activator {
            on_open: self.on_open.clone(),
            live: self.live.clone(),
        }
        .into();
        unsafe { activator.query(iid, out).ok() }
    }
    fn LockServer(&self, _: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

// An MTA server receives COM calls on RPC threads. Keep the class registered
// throughout both ordinary and SCM-initiated cold starts. No URI/shell handler.
pub struct NotificationRuntime {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}
impl NotificationRuntime {
    pub(crate) fn decision_desktop_unlocked() -> bool {
        super::current_desktop() == super::DesktopState::Unlocked
    }
    pub fn start(on_open: impl Fn(Activation) + Send + Sync + 'static) -> io::Result<Self> {
        let (ready, result) = mpsc::channel();
        let (stop, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("nf-toast-activation".into())
            .spawn(move || {
                let start = (|| {
                    if elevated() != Some(false) {
                        return Err(denied());
                    }
                    let apartment = RtApartment::enter()?;
                    identity::verify(false)?;
                    unsafe {
                        SetCurrentProcessExplicitAppUserModelID(&windows::core::HSTRING::from(
                            AUMID,
                        ))
                    }
                    .map_err(|_| denied())?;
                    if READY
                        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                    {
                        return Err(io::Error::other("notification runtime already active"));
                    }
                    let live = Arc::new(AtomicBool::new(true));
                    let factory: IClassFactory = Factory {
                        on_open: Arc::new(on_open),
                        live: live.clone(),
                    }
                    .into();
                    let cookie = unsafe {
                        CoRegisterClassObject(
                            &CLSID,
                            &factory,
                            CLSCTX_LOCAL_SERVER,
                            REGCLS_MULTIPLEUSE,
                        )
                    }
                    .map_err(|_| {
                        READY.store(0, Ordering::Release);
                        denied()
                    })?;
                    Ok((apartment, cookie, live))
                })();
                match start {
                    Ok((_apartment, cookie, live)) => {
                        READY.store(2, Ordering::Release);
                        let _ = ready.send(Ok(()));
                        let _ = rx.recv();
                        live.store(false, Ordering::Release);
                        unsafe {
                            let _ = CoRevokeClassObject(cookie);
                        }
                        READY.store(0, Ordering::Release);
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                    }
                }
            })?;
        let guard = Self {
            stop: Some(stop),
            thread: Some(thread),
        };
        result.recv().map_err(|_| denied())??;
        Ok(guard)
    }
}
impl Drop for NotificationRuntime {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::notifications::card::valid_action;
    use windows::Win32::System::Com::{CoCreateGuid, CoCreateInstance};
    use windows::core::HSTRING;
    #[test]
    fn real_com_factory_accepts_only_bounded_opaque_handles_and_no_user_input() {
        let _rt = RtApartment::enter().unwrap();
        let (tx, rx) = mpsc::channel();
        let live = Arc::new(AtomicBool::new(true));
        let factory: IClassFactory = Factory {
            on_open: Arc::new(move |id| {
                tx.send(id).unwrap();
            }),
            live: live.clone(),
        }
        .into();
        let id = unsafe { CoCreateGuid() }.unwrap();
        let cookie = unsafe {
            CoRegisterClassObject(&id, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)
        }
        .unwrap();
        struct Cookie(u32);
        impl Drop for Cookie {
            fn drop(&mut self) {
                unsafe {
                    let _ = CoRevokeClassObject(self.0);
                }
            }
        }
        let _cookie = Cookie(cookie); // transient fixture only; no product class/registry entry.
        let (t1, t2) = (
            "0123456789abcdefedcba98765432100",
            "0123456789ABCDEFedcba98765432100",
        );
        assert!(valid_action(t1));
        assert_eq!(t2.len(), t1.len());
        assert!(!valid_action(t2));
        std::thread::scope(|s| {
            s.spawn(|| {
                let _mta = RtApartment::enter().unwrap();
                let a: INotificationActivationCallback =
                    unsafe { CoCreateInstance(&id, None, CLSCTX_LOCAL_SERVER) }.unwrap();
                let activate = |app: &str, v: &str| unsafe {
                    a.Activate(&HSTRING::from(app), &HSTRING::from(v), &[])
                };
                assert!(activate(AUMID, t1).is_ok());
                assert!(activate(AUMID, &format!("decide:{t1}:{t1}")).is_err());
                assert!(activate(AUMID, &format!("decide:{t1}:{}", "b".repeat(32))).is_err());
                assert!(activate(AUMID, &format!("{t1}:{}", "a".repeat(32))).is_err());
                assert!(activate("other.app", t1).is_err());
                let other_product = if cfg!(feature = "standalone") {
                    "app.narrafork.connector"
                } else {
                    "app.narrafork.connector.standalone"
                };
                assert!(activate(other_product, t1).is_err());
                assert!(activate(AUMID, t2).is_err());
                assert!(activate(AUMID, "https://example.org/").is_err());
                assert!(
                    unsafe {
                        a.Activate(
                            &HSTRING::from(AUMID),
                            &HSTRING::from(t1),
                            &[NOTIFICATION_USER_INPUT_DATA::default()],
                        )
                    }
                    .is_err()
                );
                live.store(false, Ordering::Release);
                assert!(activate(AUMID, t1).is_err());
            })
            .join()
            .unwrap()
        });
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [Activation::View(t1.into())]
        );
    }
}
