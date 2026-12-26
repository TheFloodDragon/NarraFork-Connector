use super::*;
use std::{
    fs,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::{
    Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

pub(super) fn pump_until(mut condition: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(45);
    while !condition() {
        assert!(
            Instant::now() < end,
            "WebView2 event timeout; test directories retained"
        );
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            MsgWaitForMultipleObjectsEx(None, 25, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

pub(super) fn test_window() -> HWND {
    unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("Connector offline controller test"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            800,
            440,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap()
}

pub(super) fn run_directory() -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "connector-native-test-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir(&root).unwrap();
    root
}

type Events = Rc<RefCell<Vec<NativeEvent>>>;
pub(super) const ENTRY: &str = "https://fixture.connector.invalid/test/";

#[test]
#[ignore = "needs an interactive desktop and stable WebView2 Runtime"]
fn webview_http_proxy_answers_the_proxy_challenge() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::mpsc,
    };

    const PAGE: &str = "http://auth-proxy-fixture.invalid/work/";
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (send, receive) = mpsc::channel();
    let fixture = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut lines = BufReader::new((&mut stream).take(16384)).lines();
            let request = lines
                .next()
                .and_then(std::result::Result::ok)
                .unwrap_or_default();
            let mut authenticated = false;
            for line in lines
                .map_while(std::result::Result::ok)
                .take_while(|line| !line.is_empty())
            {
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("proxy-authorization") {
                        authenticated = value.trim() == "Basic Zml4dHVyZTpwYXNzd29yZA==";
                    }
                }
            }
            if request != format!("GET {PAGE} HTTP/1.1") {
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            } else if !authenticated {
                let _ = stream.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"fixture\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            } else {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
                send.send(()).unwrap();
                break;
            }
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let key = [29; 32];
    let engine = connector_app::Engine::open_with_proxy_key(dir.path(), Some(&key)).unwrap();
    let settings = serde_json::json!({
        "op":"network.set","proxy":{"mode":"http","host":"127.0.0.1","port":port},
        "credentials":{"username":"fixture","password":"password"},
    });
    let reply: serde_json::Value =
        serde_json::from_str(&engine.call(&settings.to_string())).unwrap();
    assert_eq!(reply["ok"], true);
    drop(engine);
    let engine = connector_app::Engine::open_with_proxy_key(dir.path(), Some(&key)).unwrap();
    let proxy = crate::network::BrowserProxy::from_engine(&engine).unwrap();
    let profile = dir.path().join("profile");
    fs::create_dir(&profile).unwrap();
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    let hwnd = test_window();
    let events: Events = Rc::default();
    let record = events.clone();
    let pane = NativePane::create_configured(
        hwnd,
        &profile,
        &Url::parse(PAGE).unwrap(),
        &proxy,
        move |e| {
            record.borrow_mut().push(e);
            true
        },
    )
    .unwrap();
    ready(&[(&pane, &events)]);
    pane.allow_navigation().unwrap();
    pump_until(|| receive.try_recv().is_ok());
    fixture.join().unwrap();
    drop(pane);
    pump_until(|| exited(&events));
    unsafe {
        let _ = DestroyWindow(hwnd);
        CoUninitialize();
    }
}

pub(super) fn open(hwnd: HWND, path: &Path) -> (NativePane, Events) {
    let events: Events = Rc::default();
    let record = events.clone();
    let pane = NativePane::create_in(hwnd, path, &Url::parse(ENTRY).unwrap(), move |e| {
        record.borrow_mut().push(e);
        true
    })
    .unwrap();
    (pane, events)
}

pub(super) fn ready(panes: &[(&NativePane, &Events)]) {
    pump_until(|| {
        for (_, events) in panes {
            for e in events.borrow().iter() {
                if let NativeEvent::Failed(reason) = e {
                    panic!("{reason}");
                }
            }
        }
        panes.iter().all(|(pane, _)| pane.0.secured.get())
    });
}

pub(super) fn assert_drop_target(pane: &NativePane, expected: bool) {
    let controller = pane.0.current().unwrap();
    let target = controller.cast::<ICoreWebView2Controller4>().unwrap();
    let mut enabled = BOOL::default();
    unsafe { target.AllowExternalDrop(&mut enabled).unwrap() };
    assert_eq!(enabled.as_bool(), expected);
}

pub(super) fn exited(events: &Events) -> bool {
    events
        .borrow()
        .iter()
        .any(|e| matches!(e, NativeEvent::BrowserExited))
}

fn facts(pane: &NativePane) -> (u32, PathBuf, PathBuf) {
    unsafe {
        let core = pane.0.current().unwrap().CoreWebView2().unwrap();
        let env = core
            .cast::<ICoreWebView2_2>()
            .unwrap()
            .Environment()
            .unwrap();
        let udf = platform::user_data(&env).unwrap();
        let profile = core.cast::<ICoreWebView2_13>().unwrap().Profile().unwrap();
        let profile = platform::string(|p| profile.ProfilePath(p)).unwrap();
        let mut pid = 0;
        core.BrowserProcessId(&mut pid).unwrap();
        assert_ne!(pid, 0);
        assert_eq!(Some(pid), platform::browser_in(&env).unwrap());
        (pid, udf, fs::canonicalize(profile).unwrap())
    }
}

pub(super) struct StoragePage {
    pub(super) loaded: Rc<RefCell<Vec<bool>>>,
}

impl StoragePage {
    pub(super) fn install(pane: &NativePane) -> Self {
        use webview2_com::{NavigationCompletedEventHandler, WebResourceRequestedEventHandler};
        use windows::Win32::{Foundation::E_POINTER, UI::Shell::SHCreateMemStream};
        const HTML: &[u8] = br#"<!doctype html><meta charset=utf-8><title>loading</title><script src="marker.js"></script>"#;
        // Plain first-party page code; no ExecuteScript, host object, web message or storage API in the host.
        const JS: &[u8] = br#"const k='connector-smoke-public-marker';
            if(location.search==='?a')localStorage.setItem(k,'alpha');
            if(location.search==='?b')localStorage.setItem(k,'beta');
            if(location.search==='?a2')localStorage.setItem(k,'alpha2');
            document.title='probe:'+ (localStorage.getItem(k)??'empty');"#;
        let loaded = Rc::new(RefCell::new(Vec::new()));
        let report = loaded.clone();
        let mut token = 0;
        unsafe {
            let core = pane.0.current().unwrap().CoreWebView2().unwrap();
            let env = core
                .cast::<ICoreWebView2_2>()
                .unwrap()
                .Environment()
                .unwrap();
            core.add_WebResourceRequested(&WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let a = args.ok_or(E_POINTER)?;
                let uri = platform::string(|p| a.Request()?.Uri(p))?;
                let part = uri.strip_prefix(ENTRY);
                let response = match part {
                    Some("" | "?a" | "?b" | "?a2" | "?read") => {
                        let body = SHCreateMemStream(Some(HTML)).ok_or(E_POINTER)?;
                        env.CreateWebResourceResponse(&body, 200, w!("OK"), w!("Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; script-src 'self'"))?
                    }
                    Some("marker.js") => {
                        let body = SHCreateMemStream(Some(JS)).ok_or(E_POINTER)?;
                        env.CreateWebResourceResponse(&body, 200, w!("OK"), w!("Content-Type: text/javascript\r\nCache-Control: no-store"))?
                    }
                    _ => env.CreateWebResourceResponse(None, 403, w!("Forbidden"), w!("Content-Length: 0"))?,
                };
                a.SetResponse(&response)
            })), &mut token).unwrap();
            core.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, a| {
                    let mut success = BOOL::default();
                    a.ok_or(E_POINTER)?.IsSuccess(&mut success)?;
                    report.borrow_mut().push(success.as_bool());
                    Ok(())
                })),
                &mut token,
            )
            .unwrap();
        }
        Self { loaded }
    }

    pub(super) fn visit(&self, pane: &NativePane, action: &str, marker: &str) {
        let before = self.loaded.borrow().len();
        let url = format!("{ENTRY}{action}");
        let core = unsafe { pane.0.current().unwrap().CoreWebView2().unwrap() };
        if action.is_empty() {
            pane.allow_navigation().unwrap();
        } else {
            let wide: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
            unsafe { core.Navigate(PCWSTR(wide.as_ptr())).unwrap() }
        }
        pump_until(|| self.loaded.borrow().len() > before);
        assert_eq!(self.loaded.borrow().last(), Some(&true));
        assert_eq!(
            platform::string(|p| unsafe { core.Source(p) }).unwrap(),
            url
        );
        let title = format!("probe:{marker}");
        pump_until(|| platform::string(|p| unsafe { core.DocumentTitle(p) }).unwrap() == title);
    }
}

// No service, network request, injected script or credentials. Run explicitly on interactive
// Windows with an Evergreen runtime. Failed/unknown exits never delete the temporary UDF.
#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_controllers_stay_blank_and_exit_independently() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    let hwnd = test_window();
    let root = run_directory();
    let (left_path, right_path) = (root.join("left"), root.join("right"));
    fs::create_dir(&left_path).unwrap();
    fs::create_dir(&right_path).unwrap();
    let (left, a) = open(hwnd, &left_path);
    let (right, b) = open(hwnd, &right_path);
    left.set_bounds(0, 20, 400, 400).unwrap();
    right.set_bounds(400, 20, 400, 400).unwrap();
    ready(&[(&left, &a), (&right, &b)]);
    assert_drop_target(&left, false);
    assert_drop_target(&right, false);
    for (pane, x) in [(&left, 0), (&right, 400)] {
        assert!(!pane.0.navigated.get());
        let c = pane.0.current().unwrap();
        let core = unsafe { c.CoreWebView2().unwrap() };
        let src = platform::string(|p| unsafe { core.Source(p) }).unwrap();
        assert!(src.is_empty() || src == "about:blank");
        let mut visible = BOOL::default();
        let mut bounds = RECT::default();
        unsafe {
            c.IsVisible(&mut visible).unwrap();
            c.Bounds(&mut bounds).unwrap();
        }
        assert!(!visible.as_bool());
        assert_eq!(bounds.left, x);
        assert_eq!(bounds.right, x + 400);
    }
    assert_ne!(
        left.0.browser.borrow().as_ref().unwrap().pid,
        right.0.browser.borrow().as_ref().unwrap().pid
    );
    verify_authorized_navigation(&left);
    assert_drop_target(&left, true);
    assert!(!right.0.navigated.get());
    drop(left);
    pump_until(|| exited(&a));
    assert!(!exited(&b));
    drop(right);
    pump_until(|| exited(&b));
    assert!(root.join("left").exists() && root.join("right").exists());
    unsafe {
        DestroyWindow(hwnd).unwrap();
        CoUninitialize();
    }
    fs::remove_dir_all(root).unwrap();
}

fn verify_authorized_navigation(left: &NativePane) {
    use webview2_com::{NavigationCompletedEventHandler, WebResourceRequestedEventHandler};
    let controller = left.0.current().unwrap();
    let core = unsafe { controller.CoreWebView2().unwrap() };
    let reports = Rc::new(RefCell::new(Vec::new()));
    let completed = reports.clone();
    let mut token = 0;
    let entry = left.0.mount.entry().to_owned();
    let local_entry = entry.clone();
    unsafe {
        let env = core
            .cast::<ICoreWebView2_2>()
            .unwrap()
            .Environment()
            .unwrap();
        let fixture = env
            .CreateWebResourceResponse(
                None,
                200,
                w!("OK"),
                w!("Content-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: 0"),
            )
            .unwrap();
        let blocked = env
            .CreateWebResourceResponse(None, 403, w!("Forbidden"), w!("Content-Length: 0"))
            .unwrap();
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, a| {
                let a = a.ok_or(windows::Win32::Foundation::E_POINTER)?;
                let s = platform::string(|p| a.Request()?.Uri(p))?;
                a.SetResponse(if s == local_entry { &fixture } else { &blocked })
            })),
            &mut token,
        )
        .unwrap();
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                let a = args.ok_or(windows::Win32::Foundation::E_POINTER)?;
                let mut success = BOOL::default();
                a.IsSuccess(&mut success)?;
                completed.borrow_mut().push(success.as_bool());
                Ok(())
            })),
            &mut token,
        )
        .unwrap();
    }
    left.allow_navigation().unwrap();
    pump_until(|| !reports.borrow().is_empty());
    assert!(reports.borrow()[0]);
    assert_eq!(
        platform::string(|p| unsafe { core.Source(p) }).unwrap(),
        entry
    );
    let mut visible = BOOL::default();
    unsafe { controller.IsVisible(&mut visible).unwrap() };
    assert!(visible.as_bool());
    unsafe {
        core.Navigate(w!("https://fixture.connector.invalid/other/"))
            .unwrap();
    }
    pump_until(|| reports.borrow().len() >= 2);
    assert!(!reports.borrow()[1]);
    assert_eq!(
        platform::string(|p| unsafe { core.Source(p) }).unwrap(),
        entry
    );
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn same_server_windows_share_storage_survive_close_and_reopen() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    let windows = [test_window(), test_window(), test_window()];
    let root = run_directory();
    let a_path = root.join("A");
    let b_path = root.join("B");
    fs::create_dir(&a_path).unwrap();
    fs::create_dir(&b_path).unwrap();
    // Request both A controllers concurrently on different real top-level HWNDs, using
    // the same production exclusive-UDF options. B even visits the identical origin/URL.
    let (first, one) = open(windows[0], &a_path);
    let (second, two) = open(windows[1], &a_path);
    let (other, b) = open(windows[2], &b_path);
    ready(&[(&first, &one), (&second, &two), (&other, &b)]);
    let af = facts(&first);
    let bf = facts(&other);
    assert_eq!(af, facts(&second));
    assert_eq!(af.1, fs::canonicalize(&a_path).unwrap());
    assert_eq!(bf.1, fs::canonicalize(&b_path).unwrap());
    assert!(af.2.starts_with(&af.1) && bf.2.starts_with(&bf.1));
    assert_ne!(af.0, bf.0);
    assert_ne!(af.2, bf.2);
    let original_a = BrowserHandle::open(af.0).unwrap();
    let pa = StoragePage::install(&first);
    let pa2 = StoragePage::install(&second);
    let pb = StoragePage::install(&other);
    pa.visit(&first, "", "empty");
    pa.visit(&first, "?a", "alpha");
    pa2.visit(&second, "", "alpha");
    pb.visit(&other, "", "empty");
    pb.visit(&other, "?b", "beta");

    drop(first);
    unsafe {
        DestroyWindow(windows[0]).unwrap();
    }
    pa2.visit(&second, "?read", "alpha");
    pa2.visit(&second, "?a2", "alpha2");
    assert!(!original_a.exited() && !exited(&one) && !exited(&two));
    drop(second);
    unsafe {
        DestroyWindow(windows[1]).unwrap();
    }
    pump_until(|| exited(&one) && exited(&two));
    assert!(original_a.exited());
    assert!(!exited(&b));

    let hwnd = test_window();
    let (again, reopened_events) = open(hwnd, &a_path);
    ready(&[(&again, &reopened_events)]);
    let recovered = facts(&again);
    assert_eq!((&recovered.1, &recovered.2), (&af.1, &af.2));
    StoragePage::install(&again).visit(&again, "", "alpha2");
    pb.visit(&other, "?read", "beta");
    drop(again);
    drop(other);
    pump_until(|| exited(&reopened_events) && exited(&b));
    for events in [&one, &two, &b, &reopened_events] {
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|e| matches!(e, NativeEvent::BrowserExited))
                .count(),
            1
        );
    }
    unsafe {
        DestroyWindow(hwnd).unwrap();
        DestroyWindow(windows[2]).unwrap();
        CoUninitialize();
    }
    fs::remove_dir_all(root).unwrap();
}
