//! Real WebView2 regression fixtures; all responses are generated locally and deny outbound access.
use super::tests::{
    assert_drop_target, exited, open, pump_until, ready, run_directory, test_window,
};
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, DownloadStartingEventHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    WebMessageReceivedEventHandler, WebResourceRequestedEventHandler,
};
use windows::{
    Win32::{
        Foundation::E_POINTER,
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{Shell::SHCreateMemStream, WindowsAndMessaging::DestroyWindow},
    },
    core::w,
};

const ENTRY: &str = "https://fixture.connector.invalid/test/";
const HTML:&[u8]=br#"<!doctype html><meta charset=utf-8><title>compat:loading</title><body><script src="/test/compat.js"></script></body>"#;
const SCRIPT:&[u8]=br#"'use strict';
const q=new URLSearchParams(location.search), which=q.get('case');
const finish=(x)=>document.title='compat:'+x;
const bridge=()=>{try{window.chrome?.webview?.postMessage('synthetic-must-not-arrive');}catch{}};
bridge();
if(which==='sound') {
  window.addEventListener('narrafork:connector-sound-owner-v1',event=>{
    if(event.detail==='waiting') { event.preventDefault(); finish('sound:yielded'); }
  });
} else if(which==='frames') {
  const seen=new Set(), frames=[];
  const markup=label=>'<script>let denied=false;try{localStorage.setItem("synthetic-forbidden","yes")}catch{denied=true;}try{window.chrome?.webview?.postMessage("synthetic-must-not-arrive")}catch{};parent.postMessage({label:"'+label+'",denied},"*");</scr'+'ipt>';
  window.addEventListener('message',e=>{
    if(!frames.some(f=>f.contentWindow===e.source)||e.origin!=='null'||!e.data?.denied)return;
    seen.add(e.data.label);if(seen.has('srcdoc')&&seen.has('resource'))finish('frames:ok');
  });
  const a=document.createElement('iframe');a.sandbox='allow-scripts';a.srcdoc=markup('srcdoc');frames.push(a);document.body.append(a);
  const b=document.createElement('iframe');b.sandbox='allow-scripts';b.src='/test/api/plugins/fixture.html';frames.push(b);document.body.append(b);
} else if(which==='workers') {
  const blob=URL.createObjectURL(new Blob(['postMessage("blob")'],{type:'text/javascript'}));
  const make=(url,label,options)=>new Promise((resolve,reject)=>{const w=new Worker(url,options);w.onmessage=e=>{w.terminate();e.data===label?resolve():reject(new Error('unexpected'))};w.onerror=()=>{w.terminate();reject(new Error('worker'))};});
  Promise.all([make('/test/worker.js','classic'),make('/test/module.js','module',{type:'module'}),make(blob,'blob')]).then(()=>finish('workers:ok'),()=>finish('workers:failed')).finally(()=>URL.revokeObjectURL(blob));
} else if(which==='boundary') {
  window.addEventListener('message',e=>{if(e.data==='forbidden-child-loaded')finish('boundary:failed')});
  const one=document.createElement('iframe');one.src='https://fixture.connector.invalid/other/frame.html';document.body.append(one);
  const two=document.createElement('iframe');two.src='https://fixture.connector.invalid/test/shared/narrators/id';document.body.append(two);
  const three=document.createElement('iframe');three.src='https://tauri.localhost/index.html';document.body.append(three);
  Promise.all(['https://fixture.connector.invalid/other/private','https://fixture.connector.invalid/test/shared/secret','https://tauri.localhost/ipc'].map(u=>fetch(u).then(r=>{if(r.ok)throw new Error('allowed')},()=>undefined))).then(()=>finish('boundary:ok'),()=>finish('boundary:failed'));
} else finish('route:ok');
"#;
const FRAME:&[u8]=br#"<!doctype html><script>let denied=false;try{localStorage.setItem('synthetic-forbidden','yes')}catch{denied=true;}try{window.chrome?.webview?.postMessage('synthetic-must-not-arrive')}catch{}parent.postMessage({label:'resource',denied},'*');</script>"#;

struct Fixture {
    loaded: Rc<RefCell<Vec<bool>>>,
    requests: Rc<RefCell<BTreeMap<String, usize>>>,
    messages: Rc<Cell<usize>>,
    denied: Rc<RefCell<BTreeSet<String>>>,
}
impl Fixture {
    fn install(pane: &NativePane) -> Self {
        Self::install_script(pane, SCRIPT)
    }
    fn install_script(pane: &NativePane, script: &'static [u8]) -> Self {
        let loaded = Rc::new(RefCell::new(Vec::new()));
        let requests = Rc::new(RefCell::new(BTreeMap::new()));
        let messages = Rc::new(Cell::new(0));
        let denied = Rc::new(RefCell::new(BTreeSet::new()));
        let load = loaded.clone();
        let req = requests.clone();
        let msgs = messages.clone();
        let blocked = denied.clone();
        unsafe {
            let core = pane.0.current().unwrap().CoreWebView2().unwrap();
            let env = core
                .cast::<ICoreWebView2_2>()
                .unwrap()
                .Environment()
                .unwrap();
            core.add_WebResourceRequested(&WebResourceRequestedEventHandler::create(Box::new(move|_,args| {
                let a=args.ok_or(E_POINTER)?;let uri=platform::string(|p|a.Request()?.Uri(p))?;
                *req.borrow_mut().entry(uri.clone()).or_insert(0)+=1;
                // Do not override production denials: otherwise a permissive test responder
                // would falsely report success despite a broken guard.
                if let Ok(response)=a.Response() {
                    let mut code=0;response.StatusCode(&mut code)?;
                    if code==403 {blocked.borrow_mut().insert(uri);return Ok(());}
                }
                if uri.starts_with("blob:") {return Ok(());}
                let url=Url::parse(&uri).map_err(|_|E_POINTER)?;
                let (body,mime):(&[u8],&str)=match url.path() {
                    "/test/"|"/test/outline"|"/test/outline/fixture/page"|"/test/projects/p/teams/t"|"/test/settings/account"|"/test/settings/outline-import"|"/test/settings/remote-access"|"/test/settings/workspace"=>(HTML,"text/html; charset=utf-8"),
                    "/test/compat.js"=>(script,"text/javascript"),
                    "/test/api/plugins/fixture.html"=>(FRAME,"text/html; charset=utf-8"),
                    "/test/worker.js"=>(b"postMessage('classic');","text/javascript"),
                    "/test/module.js"=>(b"import {value} from './dependency.js';postMessage(value);","text/javascript"),
                    "/test/dependency.js"=>(b"export const value='module';","text/javascript"),
                    _=>{let response=env.CreateWebResourceResponse(None,200,w!("OK"),w!("Content-Type: text/plain\r\nContent-Length: 0\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *"))?;return a.SetResponse(&response);}
                };
                if url.origin().ascii_serialization()!="https://fixture.connector.invalid" {return Err(E_POINTER.into());}
                let headers=format!("Content-Type: {mime}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nContent-Security-Policy: default-src 'none'; script-src 'self' 'unsafe-inline' blob:; worker-src 'self' blob:; frame-src 'self' blob: https://fixture.connector.invalid https://tauri.localhost; connect-src 'self' https://fixture.connector.invalid https://tauri.localhost");
                let wide:Vec<u16>=headers.encode_utf16().chain(Some(0)).collect();
                let body=SHCreateMemStream(Some(body)).ok_or(E_POINTER)?;
                let reply=env.CreateWebResourceResponse(&body,200,w!("OK"),PCWSTR(wide.as_ptr()))?;
                a.SetResponse(&reply)
            })),&mut 0).unwrap();
            core.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, a| {
                    let mut ok = BOOL::default();
                    a.ok_or(E_POINTER)?.IsSuccess(&mut ok)?;
                    load.borrow_mut().push(ok.as_bool());
                    Ok(())
                })),
                &mut 0,
            )
            .unwrap();
            core.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_, _| {
                    msgs.set(msgs.get() + 1);
                    Ok(())
                })),
                &mut 0,
            )
            .unwrap();
        }
        Self {
            loaded,
            requests,
            messages,
            denied,
        }
    }
    fn visit(&self, pane: &NativePane, relative: &str, expected: &str) {
        let url = format!("{ENTRY}{relative}");
        let view = unsafe { pane.0.current().unwrap().CoreWebView2().unwrap() };
        let wide: Vec<_> = url.encode_utf16().chain(Some(0)).collect();
        if !pane.0.allowed.get() {
            pane.allow_navigation().unwrap();
            pump_until(|| !self.loaded.borrow().is_empty());
        }
        let before = self.loaded.borrow().len();
        unsafe {
            view.Navigate(PCWSTR(wide.as_ptr())).unwrap();
        }
        pump_until(|| {
            self.loaded.borrow().len() > before
                && platform::string(|p| unsafe { view.Source(p) }).is_ok_and(|s| s == url)
        });
        pump_until(|| {
            platform::string(|p| unsafe { view.DocumentTitle(p) })
                .is_ok_and(|s| s == expected || s.ends_with(":failed"))
        });
        assert_eq!(
            platform::string(|p| unsafe { view.DocumentTitle(p) }).unwrap(),
            expected
        );
        assert_eq!(
            self.messages.get(),
            0,
            "Remote document reached native web-message callback"
        );
    }
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn original_sandbox_frames_workers_and_reviewed_routes_load_without_host_ipc() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    let root = run_directory();
    let profile_id = uuid::Uuid::new_v4().simple().to_string();
    let profile = root.join(&profile_id);
    fs::create_dir(&profile).unwrap();
    let hwnd = test_window();
    let (pane, events) = open(hwnd, &profile);
    pane.set_bounds(0, 0, 700, 400).unwrap();
    ready(&[(&pane, &events)]);
    let fixture = Fixture::install(&pane);
    use crate::notices::SoundKind::{Chat, Waiting};
    assert!(!sound_owner::may_play(&profile_id, Waiting));
    fixture.visit(&pane, "?case=sound", "compat:sound:yielded");
    pump_until(|| sound_owner::may_play(&profile_id, Waiting));
    assert!(!sound_owner::may_play(&profile_id, Chat));
    fixture.visit(&pane, "?case=frames", "compat:frames:ok");
    assert!(
        !sound_owner::may_play(&profile_id, Waiting),
        "navigation must restore legacy ownership"
    );
    assert_eq!(
        fixture
            .requests
            .borrow()
            .get("https://fixture.connector.invalid/test/api/plugins/fixture.html"),
        Some(&1)
    );
    fixture.visit(&pane, "?case=workers", "compat:workers:ok");
    assert_eq!(
        fixture
            .requests
            .borrow()
            .get("https://fixture.connector.invalid/test/dependency.js"),
        Some(&1)
    );
    fixture.visit(&pane, "?case=boundary", "compat:boundary:ok");
    for blocked in [
        "https://fixture.connector.invalid/other/private",
        "https://fixture.connector.invalid/test/shared/secret",
        "https://tauri.localhost/ipc",
    ] {
        assert!(
            fixture.denied.borrow().contains(blocked),
            "Production resource guard must reject {blocked}"
        );
    }
    for path in [
        "outline",
        "outline/fixture/page",
        "projects/p/teams/t",
        "settings/account",
        "settings/outline-import",
        "settings/remote-access",
        "settings/workspace",
    ] {
        fixture.visit(&pane, path, "compat:route:ok");
    }
    // NF 0.11 pushes the settings index, then replaces it with Account. These SPA
    // navigations must not trigger the native navigation guard.
    {
        let core = unsafe { pane.0.current().unwrap().CoreWebView2().unwrap() };
        for (method, path) in [
            ("pushState", "settings"),
            ("replaceState", "settings/account"),
        ] {
            let url = format!("{ENTRY}{path}");
            fixture_gesture(&core, &format!("history.{method}({{}}, '', {url:?}); 1"));
            pump_until(|| {
                pane.0.closed.get()
                    || platform::string(|p| unsafe { core.Source(p) }).is_ok_and(|s| s == url)
            });
            assert!(
                !pane.0.closed.get(),
                "SPA navigation closed the pane: {path}"
            );
        }
    }
    assert_eq!(fixture.messages.get(), 0);
    drop(pane);
    pump_until(|| exited(&events));
    assert!(sound_owner::may_play(&profile_id, Waiting));
    unsafe {
        DestroyWindow(hwnd).unwrap();
        CoUninitialize();
    }
    fs::remove_dir_all(root).unwrap();
}

const WARM_TICKET: &str =
    "https://fixture.connector.invalid/test/api/fs/download?ticket=fixture_warm_123456";
const CLAIMED_TICKET: &str = "https://fixture.connector.invalid/test/api/storage/export/download?ticket=fixture_claim_123456";
const WARM_SCRIPT: &[u8] = br#"'use strict';
window.addEventListener('narrafork:connector-sound-owner-v1', event => {
  if(event.detail==='waiting'){event.preventDefault();document.title='warm:claimed';}
});
alert('fixture');
const accepted=confirm('fixture') || prompt('fixture','default')==='default';
fetch('api/fs/download?ticket=fixture_warm_123456').then(response=>{
  document.title=!accepted && response.status===403 ? 'warm:loaded' : 'warm:failed';
});
"#;

fn fixture_gesture(core: &ICoreWebView2, expression: &str) {
    fixture_command(
        core,
        w!("Runtime.evaluate"),
        serde_json::json!({"expression":expression,"userGesture":true,"returnByValue":true}),
    );
}

fn fixture_command(core: &ICoreWebView2, method: PCWSTR, params: serde_json::Value) {
    let wide: Vec<_> = params.to_string().encode_utf16().chain(Some(0)).collect();
    let done = Rc::new(Cell::new(None));
    let result = done.clone();
    unsafe {
        core.CallDevToolsProtocolMethod(
            method,
            PCWSTR(wide.as_ptr()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, json| {
                result.set(Some(
                    hr.is_ok()
                        && serde_json::from_str::<serde_json::Value>(&json)
                            .is_ok_and(|v| v.get("exceptionDetails").is_none()),
                ));
                Ok(())
            })),
        )
        .unwrap();
    }
    pump_until(|| done.get().is_some());
    assert_eq!(done.get(), Some(true));
}

// Target just this renderer, never the desktop mouse. Do not inject the adapter
// from the test: the production DOMContentLoaded handler must install it.
#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn dock_tab_moves_in_page_without_a_windows_drop_target() {
    const DRAG: &[u8] = br#"
      const root = document.createElement('div');
      root.setAttribute('data-dockview-surface', 'workspace:fixture');
      root.innerHTML = '<div class="dv-tab" draggable="true">Panel</div><div class="dv-render-overlay"></div>';
      document.body.append(root);
      const [tab, target] = root.children;
      tab.style.height = '36px';
      target.style.height = '100px';
      let transfer;
      tab.ondragstart = e => { transfer = e.dataTransfer; };
      target.ondragover = e => { e.preventDefault(); };
      target.ondrop = e => {
        if (transfer && transfer === e.dataTransfer && e.clientX === 120) target.append(tab);
      };
      tab.ondragend = () => { document.title = target.contains(tab) ? 'moved' : 'drag:failed'; };
      document.title = 'ready';
    "#;
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    let root = run_directory();
    let profile = root.join("drag");
    fs::create_dir(&profile).unwrap();
    let hwnd = test_window();
    let (pane, events) = open(hwnd, &profile);
    pane.set_bounds(0, 0, 700, 400).unwrap();
    ready(&[(&pane, &events)]);
    let fixture = Fixture::install_script(&pane, DRAG);
    fixture.visit(&pane, "", "ready");
    let controller = pane.0.current().unwrap();
    guard::set_drop_target(&controller, false).unwrap();
    let view = unsafe { controller.CoreWebView2().unwrap() };
    fixture_command(
        &view,
        w!("Emulation.setFocusEmulationEnabled"),
        serde_json::json!({"enabled":true}),
    );
    for (kind, x, y, buttons) in [
        ("mousePressed", 20, 20, 1),
        ("mouseMoved", 65, 60, 1),
        ("mouseMoved", 120, 80, 1),
        ("mouseReleased", 120, 80, 0),
    ] {
        fixture_command(
            &view,
            w!("Input.dispatchMouseEvent"),
            serde_json::json!({"type":kind,"x":x,"y":y,"button":"left","buttons":buttons,"clickCount":1}),
        );
    }
    let title = || platform::string(|p| unsafe { view.DocumentTitle(p) }).unwrap();
    pump_until(|| title() != "ready");
    assert_eq!(title(), "moved");
    assert_eq!(fixture.messages.get(), 0);
    drop((view, controller, pane));
    pump_until(|| exited(&events));
    unsafe {
        DestroyWindow(hwnd).unwrap();
        CoUninitialize();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn warm_document_is_muted_before_navigation_and_promotes_without_reloading() {
    use crate::{
        network::BrowserProxy,
        notices::SoundKind::{Chat, Waiting},
    };
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    let root = run_directory();
    let profile_id = uuid::Uuid::new_v4().simple().to_string();
    let path = root.join(&profile_id);
    fs::create_dir(&path).unwrap();
    let hwnd = test_window();
    let events = Rc::new(RefCell::new(Vec::new()));
    let log = events.clone();
    let epoch = sound_owner::epoch(&profile_id);
    let proxy = BrowserProxy::direct();
    let pane = NativePane::create_with_mode(
        hwnd,
        &path,
        &Url::parse(ENTRY).unwrap(),
        &proxy,
        PaneMode::Warm,
        move |e| {
            log.borrow_mut().push(e);
            true
        },
    )
    .unwrap();
    // Warm viewports have real dimensions but cannot be assigned a visible layout.
    pane.set_bounds(0, 0, 700, 400).unwrap();
    assert!(!pane.0.visible_bounds());
    ready(&[(&pane, &events)]);
    let controller = pane.0.current().unwrap();
    let core = unsafe { controller.CoreWebView2().unwrap() };
    let fixture = Fixture::install_script(&pane, WARM_SCRIPT);
    let started_muted = Rc::new(Cell::new(None));
    let mute_at_start = started_muted.clone();
    let blocked_blob = Rc::new(Cell::new(None));
    let blob_result = blocked_blob.clone();
    let mut flag = BOOL::default();
    unsafe {
        controller.IsVisible(&mut flag).unwrap();
        assert!(!flag.as_bool());
        let mut viewport = RECT::default();
        controller.Bounds(&mut viewport).unwrap();
        assert_eq!((viewport.right, viewport.bottom), (1024, 720));
        core.Settings()
            .unwrap()
            .AreDefaultScriptDialogsEnabled(&mut flag)
            .unwrap();
        assert!(!flag.as_bool());
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |view, args| {
                if platform::string(|p| args.ok_or(E_POINTER)?.Uri(p))? == ENTRY {
                    let mut muted = BOOL::default();
                    view.ok_or(E_POINTER)?
                        .cast::<ICoreWebView2_8>()?
                        .IsMuted(&mut muted)?;
                    mute_at_start.set(Some(muted.as_bool()));
                }
                Ok(())
            })),
            &mut 0,
        )
        .unwrap();
        core.cast::<ICoreWebView2_4>()
            .unwrap()
            .add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut cancel = BOOL::default();
                    let mut handled = BOOL::default();
                    args.Cancel(&mut cancel)?;
                    args.Handled(&mut handled)?;
                    blob_result.set(Some(cancel.as_bool() && handled.as_bool()));
                    Ok(())
                })),
                &mut 0,
            )
            .unwrap();
    }
    pane.allow_navigation().unwrap();
    let title = || platform::string(|p| unsafe { core.DocumentTitle(p) }).unwrap_or_default();
    pump_until(|| !fixture.loaded.borrow().is_empty() && title().starts_with("warm:"));
    assert_eq!(title(), "warm:loaded");
    assert_eq!(started_muted.get(), Some(true));
    assert!(fixture.denied.borrow().contains(WARM_TICKET));
    assert_eq!(pane.focus(), Err("NATIVE_NOT_VISIBLE"));
    assert_eq!(sound_owner::epoch(&profile_id), epoch);
    pane.set_background_running(false);
    assert!(!pane.0.activity.wants_suspend());
    assert!(!pane.0.interactive());
    assert_drop_target(&pane, false);

    fixture_gesture(&core, "window.open('/test/outline','_blank'); 1");
    fixture_gesture(
        &core,
        "window.open('https://example.com/guide','_blank'); 1",
    );
    fixture_gesture(
        &core,
        "const a=document.createElement('a');\n\
         a.href=URL.createObjectURL(new Blob(['fixture'],{type:'text/plain'}));\n\
         a.download='fixture.txt'; document.body.append(a); a.click(); a.remove(); 1",
    );
    pump_until(|| blocked_blob.get().is_some());
    assert_eq!(blocked_blob.get(), Some(true));
    let lifecycle_only = || {
        events
            .borrow()
            .iter()
            .all(|e| matches!(e, NativeEvent::BrowserStarted(_) | NativeEvent::Ready))
    };
    assert!(lifecycle_only());

    fixture_gesture(
        &core,
        "const f=document.createElement('iframe'); f.setAttribute('sandbox','allow-scripts');\n\
         f.src='api/plugins/fixture.html'; document.body.append(f); 1",
    );
    pump_until(|| pane.0.download_frames.get() != 0);
    let loads = fixture.loaded.borrow().len();
    pane.promote_warm().unwrap();
    assert_drop_target(&pane, false);
    pane.bind_downloads(&profile_id, &proxy, || true);
    pane.set_bounds(0, 0, 700, 400).unwrap();
    pump_until(|| title() == "warm:claimed" && sound_owner::may_play(&profile_id, Waiting));
    assert!(!sound_owner::may_play(&profile_id, Chat));
    assert_eq!(fixture.loaded.borrow().len(), loads);
    assert!(pane.0.download_frames.get() > 0);
    assert_eq!(pane.0.current().as_ref(), Some(&controller));
    assert_drop_target(&pane, true);
    unsafe {
        core.cast::<ICoreWebView2_8>()
            .unwrap()
            .IsMuted(&mut flag)
            .unwrap();
        assert!(!flag.as_bool());
        core.Settings()
            .unwrap()
            .AreDefaultScriptDialogsEnabled(&mut flag)
            .unwrap();
        assert!(flag.as_bool());
    }
    // A previously opened controller keeps a layout for virtualized bubbles, but
    // stays hidden and muted, and cannot mark read. Re-show uses the same document.
    pane.set_bounds(0, 0, 0, 0).unwrap();
    pane.set_background_running(true);
    assert!(!pane.0.interactive());
    assert_drop_target(&pane, false);
    unsafe {
        controller.IsVisible(&mut flag).unwrap();
        assert!(!flag.as_bool());
        core.cast::<ICoreWebView2_8>()
            .unwrap()
            .IsMuted(&mut flag)
            .unwrap();
        assert!(flag.as_bool());
        let mut bounds = RECT::default();
        controller.Bounds(&mut bounds).unwrap();
        assert_eq!((bounds.right, bounds.bottom), (700, 400));
    }
    let receipt = format!("{ENTRY}api/narrators/test/mark-read");
    platform::evaluate_without_gesture(&core, r#"(() => {
        Promise.all([fetch('api/narrators/test/messages'),
                     fetch('api/narrators/test/mark-read', {method:'PATCH'})]).then(([messages, read]) => {
            const bubble = document.createElement('p');
            bubble.textContent = 'background message';
            document.body.append(bubble);
            document.title = messages.ok && read.status === 403 && document.hidden
                && document.visibilityState === 'hidden' && bubble.offsetHeight > 0
                ? 'warm:rendered' : 'warm:failed';
        });
        return 1;
    })()"#, |_| {}).unwrap();
    pump_until(|| matches!(title().as_str(), "warm:rendered" | "warm:failed"));
    assert_eq!(title(), "warm:rendered");
    assert!(fixture.denied.borrow().contains(&receipt));
    pane.set_bounds(0, 0, 700, 400).unwrap();
    assert_drop_target(&pane, true);
    assert_eq!(fixture.loaded.borrow().len(), loads);
    unsafe {
        core.cast::<ICoreWebView2_8>()
            .unwrap()
            .IsMuted(&mut flag)
            .unwrap();
        assert!(!flag.as_bool());
    }
    fixture_gesture(&core, &format!("fetch({CLAIMED_TICKET:?}); 1"));
    pump_until(|| fixture.denied.borrow().contains(CLAIMED_TICKET));
    assert!(!save::has_active());
    assert!(lifecycle_only());
    drop(core);
    drop(controller);
    drop(pane);
    pump_until(|| exited(&events));
    unsafe {
        DestroyWindow(hwnd).unwrap();
        CoUninitialize();
    }
    fs::remove_dir_all(root).unwrap();
}
