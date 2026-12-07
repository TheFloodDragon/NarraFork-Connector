//! Real WebView2 regression fixtures; all responses are generated locally and deny outbound access.
use super::tests::{exited, open, pump_until, ready, run_directory, test_window};
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
use webview2_com::{
    NavigationCompletedEventHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler,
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
                    "/test/"|"/test/outline"|"/test/outline/fixture/page"|"/test/projects/p/teams/t"|"/test/settings/outline-import"|"/test/settings/remote-access"|"/test/settings/workspace"=>(HTML,"text/html; charset=utf-8"),
                    "/test/compat.js"=>(SCRIPT,"text/javascript"),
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
        "settings/outline-import",
        "settings/remote-access",
        "settings/workspace",
    ] {
        fixture.visit(&pane, path, "compat:route:ok");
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
