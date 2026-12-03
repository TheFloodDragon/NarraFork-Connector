//! Offline WebView2 tests: CDP gives a browser user gesture only to our synthetic document.
use super::*;
use crate::{
    native::tests::{exited, pump_until, ready, run_directory, test_window},
    partition::Partitions,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler,
};
use windows::{
    Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{Shell::SHCreateMemStream, WindowsAndMessaging::DestroyWindow},
    },
    core::{PCWSTR, w},
};

const ENTRY: &str = "https://fixture.connector.invalid/test/";
const HTML: &[u8] = br#"<!doctype html><meta charset=utf-8><title>popup:loading</title><body style="margin:0"><script src="/test/popup.js"></script></body>"#;
const SCRIPT: &[u8] = br#"'use strict';
const mode=new URLSearchParams(location.search).get('case')??'good';
const title=x=>document.title='popup:'+x;
addEventListener('error',e=>title('script-error:'+e.message));
const bridge=()=>{try{window.chrome?.webview?.postMessage('synthetic-must-not-arrive')}catch{}};bridge();
const button=(name,fn)=>{const b=document.createElement('button');b.textContent=name;b.style='position:absolute;left:0;top:0;width:180px;height:80px';b.onclick=fn;document.body.append(b);};
if(location.pathname==='/test/windows/panel'){
 const ok=window.opener!==null&&localStorage.getItem('popup-marker')==='parent'&&opener.localStorage.getItem('popup-marker')==='parent';
 localStorage.setItem('popup-marker','child');title(ok?'child:ok':'child:failed');
 if(opener)opener.postMessage('synthetic-child-ready',location.origin);
 button('close',()=>window.close());
}else if(mode==='read'){title('stored:'+localStorage.getItem('popup-marker'));
}else if(mode==='frame'&&window===top){
 const iframe=document.createElement('iframe');iframe.src=location.href;iframe.style='border:0;width:500px;height:300px';iframe.onload=()=>title('frame:ready');document.body.append(iframe);
 addEventListener('message',e=>{if(e.source===iframe.contentWindow&&e.data==='attempted')title('attempted')});
}else if(mode==='timer'){
 setTimeout(()=>{window.open('/test/windows/panel','_blank','popup');title('attempted')},25);
}else{
 localStorage.setItem('popup-marker','parent');
 let popup;
 addEventListener('message',e=>{if(e.origin===location.origin&&e.source===popup&&e.data==='synthetic-child-ready'){
   title('linked:'+String(localStorage.getItem('popup-marker')==='child'));
   const timer=setInterval(()=>{if(popup.closed){clearInterval(timer);title('closed:'+localStorage.getItem('popup-marker'))}},10);
 }});
 button('open',()=>{
   const targets={cross:'https://other.invalid/test/windows/panel',crossmount:'/other/windows/panel',public:'/test/shared/narrators/x',unknown:'/test/unreviewed-route',blank:'about:blank'};
   popup=window.open(targets[mode]??('/test/windows/panel?descriptor='+encodeURIComponent('x'.repeat(33000))),'_blank','popup,width=1280,height=800');
   title('attempted');if(window!==top)parent.postMessage('attempted',location.origin);
 });title('ready');
}
"#;

type Events = Rc<RefCell<Vec<NativeEvent>>>;
fn open(hwnd: HWND, path: &Path) -> (NativePane, Events) {
    let events: Events = Rc::default();
    let record = events.clone();
    let pane = NativePane::create_in(hwnd, path, &url::Url::parse(ENTRY).unwrap(), move |event| {
        eprintln!("popup parent event: {event:?}");
        record.borrow_mut().push(event);
        true
    })
    .unwrap();
    (pane, events)
}
fn wait(phase: &str, mut condition: impl FnMut() -> bool) {
    eprintln!("popup waiting: {phase}");
    let started = Instant::now();
    pump_until(|| {
        assert!(
            started.elapsed() < Duration::from_secs(40),
            "popup timed out at phase: {phase}"
        );
        condition()
    });
    eprintln!("popup completed: {phase} ({:?})", started.elapsed());
}
#[derive(Clone)]
struct Fixture {
    messages: Rc<Cell<usize>>,
    loaded: Rc<RefCell<Vec<(u64, bool)>>>,
    started: Rc<RefCell<Vec<(u64, String)>>>,
    requests: Rc<RefCell<Vec<String>>>,
}
thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static CHILDREN: RefCell<Vec<Fixture>> = const { RefCell::new(Vec::new()) };
}
pub(super) fn request_decision(
    owner: &State,
    sender: &ICoreWebView2,
    args: &ICoreWebView2NewWindowRequestedEventArgs,
    decision: &Result<Option<(String, String)>>,
) {
    unsafe {
        let mut gesture = BOOL::default();
        let _ = args.IsUserInitiated(&mut gesture);
        let frame = args
            .cast::<ICoreWebView2NewWindowRequestedEventArgs3>()
            .and_then(|a| a.OriginalSourceFrameInfo())
            .and_then(|f| f.cast::<ICoreWebView2FrameInfo2>());
        let (mut id, mut main) = (0, 0);
        let mut kind = COREWEBVIEW2_FRAME_KIND_UNKNOWN;
        if let Ok(frame) = frame {
            let _ = frame.FrameId(&mut id);
            let _ = frame.FrameKind(&mut kind);
        }
        if let Ok(view) = sender.cast::<ICoreWebView2_20>() {
            let _ = view.FrameId(&mut main);
        }
        eprintln!(
            "popup decision: accepted={} api_error={} gesture={} frame={} main={} kind={:?} closed={} doc={} pending={}",
            matches!(decision, Ok(Some(_))),
            decision.is_err(),
            gesture.as_bool(),
            id,
            main,
            kind,
            owner.closed.get(),
            owner.doc.get(),
            owner.popup.borrow().is_some()
        );
    }
}
pub(super) fn after_bind(core: &ICoreWebView2, env: &ICoreWebView2Environment) {
    eprintln!("popup after SetNewWindow: installing fixture");
    if ENABLED.get() {
        CHILDREN.with(|rows| rows.borrow_mut().push(Fixture::install(core, env)));
    }
}
impl Fixture {
    fn install(core: &ICoreWebView2, env: &ICoreWebView2Environment) -> Self {
        let this = Self {
            messages: Rc::default(),
            loaded: Rc::default(),
            started: Rc::default(),
            requests: Rc::default(),
        };
        let requests = this.requests.clone();
        let messages = this.messages.clone();
        let loaded = this.loaded.clone();
        let started = this.started.clone();
        let env = env.clone();
        unsafe {
            core.add_WebResourceRequested(&WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let args = args.ok_or(E_POINTER)?;
                let uri = string(|p| args.Request()?.Uri(p))?;
                requests.borrow_mut().push(uri.clone());
                // Preserve the production guard's denied response. Every other request is
                // answered locally as well, so this harness never falls through to a service.
                let url = url::Url::parse(&uri).map_err(|_| E_POINTER)?;
                let denied=args.Response().is_ok();
                eprintln!("popup resource: {} denied={denied}",url.path());
                if denied { return Ok(()); }
                let (body, mime) = if uri.starts_with(ENTRY) {
                    match url.path() {
                        "/test/" | "/test/settings" | "/test/windows/panel" => (HTML, "text/html; charset=utf-8"),
                        "/test/popup.js" => (SCRIPT, "text/javascript"),
                        _ => (b"".as_slice(), "text/plain"),
                    }
                } else { (b"".as_slice(), "text/plain") };
                let body = SHCreateMemStream(Some(body)).ok_or(E_POINTER)?;
                let header = format!("Content-Type: {mime}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; frame-src 'self'");
                let wide: Vec<_> = header.encode_utf16().chain(Some(0)).collect();
                args.SetResponse(&env.CreateWebResourceResponse(&body, 200, w!("OK"), PCWSTR(wide.as_ptr()))?)
            })), &mut 0).unwrap();
            core.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut id = 0;
                    args.NavigationId(&mut id)?;
                    let uri = string(|p| args.Uri(p))?;
                    started.borrow_mut().push((id, uri));
                    Ok(())
                })),
                &mut 0,
            )
            .unwrap();
            core.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                    let mut ok = BOOL::default();
                    let args = args.ok_or(E_POINTER)?;
                    args.IsSuccess(&mut ok)?;
                    let mut error = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                    let _ = args.WebErrorStatus(&mut error);
                    let path = sender
                        .and_then(|c| string(|p| c.Source(p)).ok())
                        .and_then(|s| url::Url::parse(&s).ok())
                        .map(|u| u.path().to_owned());
                    eprintln!(
                        "popup navigation completed: path={path:?} success={} error={error:?}",
                        ok.as_bool()
                    );
                    let mut id = 0;
                    args.NavigationId(&mut id)?;
                    loaded.borrow_mut().push((id, ok.as_bool()));
                    Ok(())
                })),
                &mut 0,
            )
            .unwrap();
            core.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_, _| {
                    messages.set(messages.get() + 1);
                    Ok(())
                })),
                &mut 0,
            )
            .unwrap();
        }
        this
    }
    fn pane(pane: &NativePane) -> Self {
        let core = core(pane);
        let env = unsafe {
            core.cast::<ICoreWebView2_2>()
                .unwrap()
                .Environment()
                .unwrap()
        };
        Self::install(&core, &env)
    }
}
fn core(pane: &NativePane) -> ICoreWebView2 {
    unsafe { pane.0.current().unwrap().CoreWebView2().unwrap() }
}
fn wait_title(pane: &NativePane, expected: &str) {
    let mut previous = String::new();
    let started = Instant::now();
    let mut diagnosed = false;
    wait(expected, || {
        if !diagnosed && started.elapsed() > Duration::from_secs(3) {
            diagnosed = true;
            let params = r#"{"expression":"({path:location.pathname,ready:document.readyState,html:document.documentElement.outerHTML,mode:typeof mode,marker:localStorage.getItem('popup-marker')})","returnByValue":true}"#;
            let wide: Vec<_> = params.encode_utf16().chain(Some(0)).collect();
            unsafe {
                core(pane)
                    .CallDevToolsProtocolMethod(
                        w!("Runtime.evaluate"),
                        PCWSTR(wide.as_ptr()),
                        &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                            move |hr, result| {
                                eprintln!("popup local fixture snapshot: {hr:?} {result}");
                                Ok(())
                            },
                        )),
                    )
                    .unwrap();
            }
        }
        assert!(!pane.0.closed.get(), "pane closed while waiting {expected}");
        let title = string(|p| unsafe { core(pane).DocumentTitle(p) }).unwrap_or_default();
        if title != previous {
            eprintln!("popup synthetic title: {title}");
            previous = title;
        }
        previous == expected
    });
}
fn visit(fixture: &Fixture, pane: &NativePane, mode: &str) {
    let before = fixture.started.borrow().len();
    let target = format!("{ENTRY}?case={mode}");
    let url: Vec<_> = target.encode_utf16().chain(Some(0)).collect();
    unsafe {
        core(pane).Navigate(PCWSTR(url.as_ptr())).unwrap();
    }
    wait(&format!("navigate {mode}"), || {
        let started = fixture.started.borrow();
        started
            .iter()
            .skip(before)
            .filter(|(_, uri)| uri == &target)
            .any(|(id, _)| {
                fixture
                    .loaded
                    .borrow()
                    .iter()
                    .any(|(completed, ok)| completed == id && *ok)
            })
            && string(|p| unsafe { core(pane).Source(p) }).is_ok_and(|s| s == target)
    });
}
fn click(pane: &NativePane) -> Rc<Cell<Option<bool>>> {
    let core = core(pane);
    let done = Rc::new(Cell::new(None));
    let result = done.clone();
    // Hidden HWNDs have no reliable compositor hit-test surface. Use Chromium's
    // test-only userGesture option on our fixture's button; production still checks
    // IsUserInitiated and OriginalSourceFrameInfo from the real WebView2 event.
    // The iframe case clicks inside the same-origin child, not a parent surrogate.
    let json = r#"{"expression":"(document.querySelector('iframe')?.contentDocument??document).querySelector('button').click()","userGesture":true,"returnByValue":true}"#;
    let wide: Vec<_> = json.encode_utf16().chain(Some(0)).collect();
    unsafe {
        core.CallDevToolsProtocolMethod(
            w!("Runtime.evaluate"),
            PCWSTR(wide.as_ptr()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, response| {
                let ok = hr.is_ok()
                    && serde_json::from_str::<serde_json::Value>(&response)
                        .is_ok_and(|v| v.get("exceptionDetails").is_none());
                eprintln!("popup synthetic browser gesture complete: {ok}");
                result.set(Some(ok));
                Ok(())
            })),
        )
        .unwrap();
    }
    // window.open may delay this callback until the host completes the deferral.
    done
}
fn nonce(events: &Events) -> Option<u128> {
    events.borrow().iter().rev().find_map(|event| {
        if let NativeEvent::PopupRequested(nonce) = event {
            Some(*nonce)
        } else {
            None
        }
    })
}
fn requests(events: &Events) -> usize {
    events
        .borrow()
        .iter()
        .filter(|event| matches!(event, NativeEvent::PopupRequested(_)))
        .count()
}
fn pid(pane: &NativePane) -> u32 {
    pane.0.browser.borrow().as_ref().unwrap().pid
}
fn secure_settings(pane: &NativePane) {
    unsafe {
        let settings = core(pane).Settings().unwrap();
        for getter in [
            ICoreWebView2Settings::IsWebMessageEnabled,
            ICoreWebView2Settings::AreHostObjectsAllowed,
            ICoreWebView2Settings::AreDevToolsEnabled,
        ] {
            let mut enabled = BOOL::default();
            getter(&settings, &mut enabled).unwrap();
            assert!(!enabled.as_bool());
        }
    }
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn user_popup_has_real_opener_shared_storage_and_independent_close() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    ENABLED.set(true);
    let root = run_directory();
    let parts = Partitions::open(&root).unwrap();
    let server = uuid::Uuid::new_v4().simple().to_string();
    let profile = uuid::Uuid::new_v4().simple().to_string();
    let first = uuid::Uuid::new_v4().simple().to_string();
    let second = uuid::Uuid::new_v4().simple().to_string();
    let path = parts.prepare(&server, &profile, &first).unwrap();
    let parent_window = test_window();
    let child_window = test_window();
    let (parent, events) = open(parent_window, &path);
    parent.set_bounds(0, 0, 700, 400).unwrap();
    ready(&[(&parent, &events)]);
    parts.started(&first, pid(&parent)).unwrap();
    let fixture = Fixture::pane(&parent);
    parent.allow_navigation().unwrap();
    wait("initial parent navigation completed", || {
        fixture.loaded.borrow().iter().any(|(_, ok)| *ok)
    });
    wait_title(&parent, "popup:ready");
    let input = click(&parent);
    wait("request accepted", || nonce(&events).is_some());
    let ticket = nonce(&events).unwrap();
    assert!(parent.popup_pending(ticket));
    assert_eq!(parent.popup_size(ticket), Some((1280, 800)));
    let child_path = parts.prepare(&server, &profile, &second).unwrap();
    let child_events: Events = Rc::default();
    let log = child_events.clone();
    let child = parent
        .create_popup_in(ticket, child_window, &child_path, move |e| {
            eprintln!("popup child event: {e:?}");
            log.borrow_mut().push(e);
            true
        })
        .unwrap();
    child.set_bounds(0, 0, 700, 400).unwrap();
    ready(&[(&child, &child_events)]);
    parts.started(&second, pid(&child)).unwrap();
    assert_eq!(pid(&parent), pid(&child));
    assert!(!child.0.navigated.get());
    secure_settings(&parent);
    secure_settings(&child);
    child.allow_navigation().unwrap();
    wait_title(&child, "popup:child:ok");
    wait_title(&parent, "popup:linked:true");
    wait("browser gesture acknowledgement after NewWindow", || {
        input.get().is_some()
    });
    assert_eq!(input.get(), Some(true));
    assert!(!parent.popup_pending(ticket));
    wait("child navigation completed", || {
        CHILDREN.with(|rows| {
            rows.borrow()
                .first()
                .is_some_and(|f| f.loaded.borrow().iter().any(|(_, ok)| *ok))
        })
    });
    CHILDREN.with(|rows| {
        let rows = rows.borrow();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].loaded.borrow().iter().any(|(_, ok)| *ok));
        assert_eq!(rows[0].messages.get(), 0);
        assert!(
            rows[0]
                .requests
                .borrow()
                .iter()
                .any(|u| u.contains("/windows/panel?descriptor=") && u.len() > 16 * 1024)
        );
    });
    click(&child);
    wait("child WindowCloseRequested", || {
        child_events
            .borrow()
            .iter()
            .any(|e| matches!(e, NativeEvent::CloseRequested))
    });
    wait_title(&parent, "popup:closed:child");
    assert!(child.0.closed.get());
    assert!(!parent.0.closed.get());
    drop(child);
    assert!(!exited(&events) && !exited(&child_events));
    assert!(parts.erase(&server, &profile).is_err());
    assert!(path.exists());
    visit(&fixture, &parent, "read");
    wait_title(&parent, "popup:stored:child");
    assert_eq!(fixture.messages.get(), 0);
    drop(parent);
    wait("shared browser exit", || {
        exited(&events) && exited(&child_events)
    });
    parts.finished(&first).unwrap();
    parts.finished(&second).unwrap();
    assert!(path.exists());
    CHILDREN.with(|rows| rows.borrow_mut().clear());
    ENABLED.set(false);
    unsafe {
        DestroyWindow(child_window).unwrap();
        DestroyWindow(parent_window).unwrap();
        CoUninitialize();
    }
    drop(parts);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn popup_rejects_untrusted_targets_subframes_timers_and_stale_tickets() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    let root = run_directory();
    let path = root.join("profile");
    std::fs::create_dir(&path).unwrap();
    let hwnd = test_window();
    let (pane, events) = open(hwnd, &path);
    pane.set_bounds(0, 0, 700, 400).unwrap();
    ready(&[(&pane, &events)]);
    let fixture = Fixture::pane(&pane);
    pane.allow_navigation().unwrap();
    wait("initial parent navigation completed", || {
        fixture.loaded.borrow().iter().any(|(_, ok)| *ok)
    });
    wait_title(&pane, "popup:ready");
    for mode in [
        "cross",
        "crossmount",
        "public",
        "unknown",
        "blank",
        "frame",
        "timer",
    ] {
        visit(&fixture, &pane, mode);
        if mode != "timer" {
            wait_title(
                &pane,
                if mode == "frame" {
                    "popup:frame:ready"
                } else {
                    "popup:ready"
                },
            );
            click(&pane);
        }
        wait_title(&pane, "popup:attempted");
        assert_eq!(requests(&events), 0, "unexpected permitted {mode}");
    }
    visit(&fixture, &pane, "good");
    wait_title(&pane, "popup:ready");
    click(&pane);
    wait("request accepted", || nonce(&events).is_some());
    let first = nonce(&events).unwrap();
    assert!(pane.popup_pending(first));
    visit(&fixture, &pane, "read");
    wait_title(&pane, "popup:stored:parent");
    wait("navigation cancels stale request", || {
        PENDING.with(|pending| !pending.borrow().contains_key(&first))
    });
    assert!(pane.create_popup_in(first, hwnd, &path, |_| true).is_err());
    visit(&fixture, &pane, "good");
    wait_title(&pane, "popup:ready");
    click(&pane);
    wait("second request accepted", || requests(&events) == 2);
    let second = nonce(&events).unwrap();
    assert_ne!(first, second);
    let started = Instant::now();
    wait("15-second deferral timeout", || {
        PENDING.with(|pending| !pending.borrow().contains_key(&second))
    });
    assert!(started.elapsed() < MAX_TIME + Duration::from_secs(3));
    assert!(!pane.popup_pending(second));
    visit(&fixture, &pane, "good");
    wait_title(&pane, "popup:ready");
    click(&pane);
    wait("third request accepted", || requests(&events) == 3);
    let third = nonce(&events).unwrap();
    pane.0.close();
    assert!(!pane.popup_pending(third));
    assert_eq!(fixture.messages.get(), 0);
    drop(pane);
    wait("parent browser exit", || exited(&events));
    unsafe {
        DestroyWindow(hwnd).unwrap();
        CoUninitialize();
    }
    std::fs::remove_dir_all(root).unwrap();
}
