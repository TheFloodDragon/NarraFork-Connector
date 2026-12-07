use super::*;
use crate::native::NativePane;
use std::{collections::VecDeque, io::Write};
use url::Url;
use webview2_com::{
    DownloadStartingEventHandler, NavigationCompletedEventHandler, WebResourceRequestedEventHandler,
};
use windows::{
    Win32::{
        Foundation::E_POINTER,
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{Shell::SHCreateMemStream, WindowsAndMessaging::*},
    },
    core::Interface,
};

thread_local! {
    static SELECTIONS: RefCell<VecDeque<Option<PathBuf>>> = const { RefCell::new(VecDeque::new()) };
}

// Only replaces the interactive picker. DownloadStarting, deferral, blob transport,
// StateChanged, progress UI, filesystem commit, navigation and close remain real.
pub(super) fn selection() -> Option<Option<PathBuf>> {
    SELECTIONS.with(|p| p.borrow_mut().pop_front())
}

pub(super) fn observe_failure(job: &Transfer, reason: Option<&'static str>) {
    let (mut state, mut interrupt) = (
        COREWEBVIEW2_DOWNLOAD_STATE::default(),
        COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default(),
    );
    let (mut bytes, mut total) = (-1, -1);
    unsafe {
        let _ = job.operation.State(&mut state);
        let _ = job.operation.InterruptReason(&mut interrupt);
        let _ = job.operation.BytesReceived(&mut bytes);
        let _ = job.operation.TotalBytesToReceive(&mut total);
    }
    let file = job.file.borrow();
    let size = file
        .as_ref()
        .and_then(|f| fs::metadata(&f.temporary).ok())
        .map(|m| m.len());
    let partial = file.as_ref().is_some_and(|f| f.partial.exists());
    eprintln!(
        "synthetic download reason={reason:?} state={} interrupt={} bytes={bytes}/{total} expected={} staged={size:?} partial={partial}",
        state.0, interrupt.0, job.expected
    );
}

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("connector-save-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn browser_download_path_is_local_absolute_dos_and_keeps_unicode() {
    let root = Directory::new();
    let directory = root.0.join("下载");
    fs::create_dir(&directory).unwrap();
    let normal = directory.join("文件.bin");
    fs::write(&normal, b"unicode path payload").unwrap();
    let canonical = fs::canonicalize(&normal).unwrap();
    let converted = browser_path(&canonical).unwrap();
    let dos = PathBuf::from(std::ffi::OsString::from_wide(
        &converted[..converted.len() - 1],
    ));
    assert!(!dos.as_os_str().to_string_lossy().starts_with(r"\\?\"));
    assert_eq!(fs::canonicalize(&dos).unwrap(), canonical);
    assert_eq!(fs::read(dos).unwrap(), b"unicode path payload");
    assert_eq!(browser_path(&normal).unwrap(), wide(&normal));
    assert!(browser_path(Path::new(r"\\server\share\file.bin")).is_err());
    assert!(browser_path(Path::new(r"C:file.bin")).is_err());
}

#[test]
fn file_names_cannot_be_paths_devices_or_programs() {
    for name in ["example.pdf", "comments.json", "capture.png"] {
        assert!(safe_name(name));
    }
    for name in [
        "COM1.txt",
        "LPT1.log",
        "CONIN$.bin",
        "NUL.txt",
        "file.bin.exe",
        "folder/file.zip",
        "name:stream.txt",
        ".hidden.json",
        "safe\u{202e}exe.pdf",
    ] {
        assert!(!safe_name(name));
    }
}

#[test]
fn staged_file_commits_only_complete_bytes_once() {
    let root = Directory::new();
    let target = root.0.join("result.bin");
    let mut file = Staged::new(&target).unwrap();
    assert!(!target.exists());
    assert_eq!(
        file.temporary.parent(),
        Some(fs::canonicalize(&root.0).unwrap().as_path())
    );
    fs::write(&file.temporary, b"complete payload").unwrap();
    assert!(file.commit(100).is_err());
    assert!(!target.exists());
    file.commit(16).unwrap();
    file.commit(16).unwrap();
    file.cleanup().unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"complete payload");
    assert!(!file.temporary.exists());
}

#[test]
fn empty_blob_can_commit_as_empty_file() {
    let root = Directory::new();
    let target = root.0.join("empty.bin");
    let mut file = Staged::new(&target).unwrap();
    file.commit(0).unwrap();
    assert_eq!(fs::metadata(target).unwrap().len(), 0);
}

#[test]
fn existing_target_and_commit_race_never_overwrite() {
    let root = Directory::new();
    let target = root.0.join("existing.bin");
    fs::write(&target, b"original").unwrap();
    assert!(Staged::new(&target).is_err());
    let target = root.0.join("raced.bin");
    let mut file = Staged::new(&target).unwrap();
    fs::write(&file.temporary, b"new").unwrap();
    fs::write(&target, b"winner").unwrap();
    assert!(file.commit(3).is_err());
    file.cleanup().unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"winner");
}

#[test]
fn cancel_drop_and_partial_cleanup_are_idempotent() {
    let root = Directory::new();
    let target = root.0.join("cancel.bin");
    let mut file = Staged::new(&target).unwrap();
    fs::write(&file.partial, b"half").unwrap();
    assert!(file.commit(0).is_err());
    file.cleanup().unwrap();
    file.cleanup().unwrap();
    drop(file);
    assert!(!target.exists());
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
    let file = Staged::new(&target).unwrap();
    fs::write(&file.temporary, b"partial").unwrap();
    drop(file);
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
}

#[test]
fn pinned_directory_cannot_be_replaced_during_download() {
    let root = Directory::new();
    let parent = root.0.join("downloads");
    fs::create_dir(&parent).unwrap();
    let file = Staged::new(&parent.join("result.bin")).unwrap();
    assert!(fs::rename(&parent, root.0.join("renamed")).is_err());
    drop(file);
    fs::rename(&parent, root.0.join("renamed")).unwrap();
}

#[test]
fn shared_file_or_open_writer_cannot_be_committed() {
    let root = Directory::new();
    let target = root.0.join("result.bin");
    let mut file = Staged::new(&target).unwrap();
    let mut writer = OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(&file.temporary)
        .unwrap();
    writer.write_all(b"data").unwrap();
    assert!(file.commit(4).is_err());
    assert!(file.cleanup().is_err());
    drop(writer);
    let alias = root.0.join("alias.bin");
    fs::hard_link(&file.temporary, &alias).unwrap();
    assert!(file.commit(4).is_err());
    file.cleanup().unwrap();
    assert_eq!(fs::read(alias).unwrap(), b"data");
    assert!(!target.exists());
}

const ENTRY: &str = "https://fixture.connector.invalid/test/";
type Events = Rc<RefCell<Vec<NativeEvent>>>;

fn pump_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(45);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "WebView2 download fixture timed out"
        );
        unsafe {
            let mut msg = MSG::default();
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            } else {
                MsgWaitForMultipleObjectsEx(None, 15, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
}

struct Fixture {
    entry: String,
    pane: Option<NativePane>,
    events: Events,
    loaded: Rc<Cell<usize>>,
    starting: Rc<Cell<usize>>,
    requests: Rc<RefCell<Vec<String>>>,
    output: PathBuf,
    root: Directory,
    hwnd: HWND,
}

impl Fixture {
    fn new() -> Self {
        Self::at(ENTRY)
    }
    fn at(entry: &str) -> Self {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Connector offline download test"),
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
            .unwrap()
        };
        let root = Directory::new();
        let profile = root.0.join("private/profiles/pane");
        let output = root.0.join("downloads");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir(&output).unwrap();
        let events: Events = Rc::default();
        let record = events.clone();
        let pane =
            NativePane::create_in(hwnd, &profile, &Url::parse(entry).unwrap(), move |event| {
                record.borrow_mut().push(event);
                true
            })
            .unwrap();
        pane.bind_downloads(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &crate::network::BrowserProxy::direct(),
            || true,
        );
        pane.set_bounds(0, 0, 800, 440).unwrap();
        pump_until(|| {
            for event in events.borrow().iter() {
                if let NativeEvent::Failed(code) = event {
                    panic!("{code}");
                }
            }
            pane.0.secured.get()
        });
        let core = unsafe { pane.0.current().unwrap().CoreWebView2().unwrap() };
        let env = unsafe {
            core.cast::<ICoreWebView2_2>()
                .unwrap()
                .Environment()
                .unwrap()
        };
        let loaded = Rc::new(Cell::new(0));
        let starting = Rc::new(Cell::new(0));
        let requests: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = requests.clone();
        let navs = loaded.clone();
        let downloads = starting.clone();
        let page = entry.to_owned();
        unsafe {
            core.add_WebResourceRequested(&WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let a = args.ok_or(E_POINTER)?;
                let uri = string(|p| a.Request()?.Uri(p))?;
                if uri.starts_with("blob:") { return Ok(()) }
                // Never replace a host denial. Ticket paths are deliberately not recorded.
                if let Ok(prior)=a.Response() { let mut status=0;prior.StatusCode(&mut status)?;if status==403 {return Ok(());} }
                if uri.contains("?ticket="){return Ok(());}
                log.borrow_mut().push(uri.clone());
                let (body, content): (&[u8], _) = if uri == page || uri.starts_with(&format!("{page}?")) {
                    (br#"<!doctype html><meta charset=utf-8><title>Download fixture</title><script src='download.js'></script>"#,
                     w!("Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; script-src 'self'"))
                } else if uri == format!("{page}download.js") {
                    (br#"addEventListener('load',()=>{const mode=new URLSearchParams(location.search).get('save');
                        if(!mode)return;
                        if(mode==='reserved'){const b=document.createElement('button');b.onclick=()=>{const tab=window.open('about:blank','_blank');if(!tab)return;setTimeout(()=>{tab.location.replace('api/fs/download?ticket=synthetic_file_12345678');tab.opener=null;},20);};document.body.append(b);return;}
                        setTimeout(()=>{const bytes=new Uint8Array(mode==='empty'?0:262144);
                        if(mode==='ticket'){const a=document.createElement('a');a.href='api/storage/export/download?ticket=synthetic_export_12345678';a.download='export.zip';a.rel='noopener';document.body.append(a);a.click();a.remove();return}
                        for(let i=0;i<bytes.length;i++)bytes[i]=i%251;
                        const a=document.createElement('a');a.href=URL.createObjectURL(new Blob([bytes],{type:'application/octet-stream'}));
                        a.download='fixture.bin';document.body.append(a);a.click();a.remove();},50)});"#,
                     w!("Content-Type: text/javascript\r\nCache-Control: no-store"))
                } else { (&[], w!("Content-Type: text/plain\r\nContent-Length: 0")) };
                let stream = SHCreateMemStream(Some(body)).ok_or(E_POINTER)?;
                let response = env.CreateWebResourceResponse(&stream, 200, w!("OK"), content)?;
                a.SetResponse(&response)
            })), &mut 0).unwrap();
            core.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, _| {
                    navs.set(navs.get() + 1);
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
                        let _ = args.DownloadOperation()?;
                        downloads.set(downloads.get() + 1);
                        Ok(())
                    })),
                    &mut 0,
                )
                .unwrap();
        }
        pane.allow_navigation().unwrap();
        pump_until(|| loaded.get() > 0);
        Self {
            entry: entry.to_owned(),
            pane: Some(pane),
            events,
            loaded,
            starting,
            requests,
            output,
            root,
            hwnd,
        }
    }

    fn visit(&self, query: &str) {
        let before = self.loaded.get();
        let core = unsafe {
            self.pane
                .as_ref()
                .unwrap()
                .0
                .current()
                .unwrap()
                .CoreWebView2()
                .unwrap()
        };
        let url: Vec<u16> = format!("{}{query}", self.entry)
            .encode_utf16()
            .chain(Some(0))
            .collect();
        unsafe {
            core.Navigate(PCWSTR(url.as_ptr())).unwrap();
        }
        pump_until(|| self.loaded.get() > before);
    }

    fn begin(&self, mode: &str, filename: &str) -> PathBuf {
        let path = self.output.join(filename);
        SELECTIONS.with(|p| p.borrow_mut().push_back(Some(path.clone())));
        let before = self.starting.get();
        self.visit(&format!("?save={mode}"));
        pump_until(|| self.starting.get() == before + 1 && ACTIVE.with(|j| !j.borrow().is_empty()));
        assert!(
            !path.exists(),
            "destination became visible before completed-state commit"
        );
        path
    }

    fn done(&self) {
        pump_until(|| !has_active());
        assert!(SELECTIONS.with(|p| p.borrow().is_empty()));
        for file in fs::read_dir(&self.output).unwrap() {
            assert!(
                !file
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".connector-")
            );
        }
    }

    fn failures(&self) -> Vec<&'static str> {
        self.events
            .borrow()
            .iter()
            .filter_map(|e| match e {
                NativeEvent::DownloadFailed(code) => Some(*code),
                _ => None,
            })
            .collect()
    }

    fn completed(&self) -> usize {
        self.events
            .borrow()
            .iter()
            .filter(|event| matches!(event, NativeEvent::DownloadCompleted))
            .count()
    }

    fn close(&mut self) {
        drop(self.pane.take());
        pump_until(|| {
            self.events
                .borrow()
                .iter()
                .any(|e| matches!(e, NativeEvent::BrowserExited))
        });
        self.done();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            drop(self.pane.take());
            // Preserve the original assertion: never run another asserting message-pump
            // or filesystem assertion while unwinding this dedicated test thread.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
                CoUninitialize();
            }
            return;
        } else if self.pane.is_some() {
            self.close();
        }
        // Release callbacks/COM wrappers before uninitializing the test STA.
        unsafe {
            DestroyWindow(self.hwnd).unwrap();
            CoUninitialize();
        }
        assert!(self.root.0.exists());
    }
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_blob_download_commits_and_cleans_cancel_navigation_close() {
    let mut f = Fixture::new();
    let target = f.begin("success", "complete.bin");
    f.done();
    assert!(f.failures().is_empty(), "{:?}", f.failures());
    assert_eq!(
        fs::read(&target).unwrap(),
        (0..262144).map(|n| (n % 251) as u8).collect::<Vec<_>>()
    );
    assert!(f.failures().is_empty(), "{:?}", f.failures());
    assert_eq!(f.completed(), 1);

    let target = f.begin("empty", "empty.bin");
    f.done();
    assert_eq!(fs::metadata(target).unwrap().len(), 0);
    assert_eq!(f.completed(), 2);

    let target = f.begin("cancel", "cancel.bin");
    let job = ACTIVE.with(|j| j.borrow().values().next().unwrap().clone());
    cancel_task(&job.item.id).unwrap();
    cancel_task(&job.item.id).unwrap();
    f.done();
    assert!(!target.exists());
    assert!(f.failures().is_empty(), "{:?}", f.failures());
    assert!(job.token.get().is_none() && job.timer.get().is_none());
    assert_eq!(job.item.status.get(), Status::Canceled);
    drop(job);

    let target = f.begin("collision", "raced.bin");
    fs::write(&target, b"existing winner").unwrap();
    f.done();
    assert_eq!(fs::read(&target).unwrap(), b"existing winner");
    assert_eq!(f.failures(), ["DOWNLOAD_SAVE_FAILED"]);
    assert!(!f.pane.as_ref().unwrap().0.closed.get());
    assert_eq!(f.completed(), 2, "failure must not report completion");
    let target = f.begin("recovered", "recovered.bin");
    f.done();
    assert_eq!(fs::metadata(target).unwrap().len(), 262144);
    assert_eq!(f.completed(), 3);
    assert!(matches!(
        f.events.borrow().last(),
        Some(NativeEvent::DownloadCompleted)
    ));
    f.events
        .borrow_mut()
        .retain(|e| !matches!(e, NativeEvent::DownloadFailed(_)));

    let target = f.begin("navigate", "navigate.bin");
    f.visit("?next");
    f.done();
    assert!(!target.exists());
    assert!(f.failures().is_empty(), "{:?}", f.failures());

    let target = f.begin("close", "close.bin");
    f.close();
    assert!(!target.exists());
    assert!(f.failures().is_empty(), "{:?}", f.failures());
    assert_eq!(
        f.starting.get(),
        7,
        "each user download must have one operation"
    );
    assert!(
        f.requests.borrow().iter().all(|url| url.starts_with(ENTRY)),
        "fixture escaped its synthetic origin"
    );
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_blob_picker_cancel_has_no_file_or_error() {
    let f = Fixture::new();
    SELECTIONS.with(|p| p.borrow_mut().push_back(None));
    f.visit("?save=cancel-picker");
    pump_until(|| f.starting.get() == 1 && SELECTIONS.with(|p| p.borrow().is_empty()));
    f.done();
    assert_eq!(fs::read_dir(&f.output).unwrap().count(), 0);
    assert!(f.failures().is_empty(), "{:?}", f.failures());
    assert!(!f.pane.as_ref().unwrap().0.picking.get());
}

#[test]
fn unknown_length_and_zero_length_never_bypass_byte_bounds_or_regress() {
    assert!(valid_progress(None, 0, -1, 128));
    assert!(valid_progress(None, 128, 256, 180));
    assert!(valid_progress(Some(0), 0, 0, 0));
    assert!(!valid_progress(Some(256), 128, -1, 180));
    assert!(!valid_progress(Some(256), 128, 256, 127));
    assert!(!valid_progress(None, 0, -1, MAX_BYTES + 1));
    assert!(!valid_progress(None, 0, -2, 1));
    assert!(!valid_progress(None, 0, 4, 5));
}

#[test]
fn native_writer_rejects_replaced_staging_file_and_last_moment_revocation() {
    let dir = Directory::new();
    let target = dir.0.join("verified.bin");
    let mut stage = Staged::new(&target).unwrap();
    stage.writer().unwrap().write_all(b"abc").unwrap();
    assert!(stage.commit_if(3, || false).is_err());
    assert!(!target.exists());
    let moved = dir.0.join("original.tmp");
    fs::rename(&stage.temporary, &moved).unwrap();
    fs::write(&stage.temporary, b"bad").unwrap();
    assert!(stage.commit_if(3, || true).is_err());
    assert!(!target.exists());
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_anchor_gets_one_attachment_and_no_browser_replay() {
    verify_ticket(false);
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_nf_reserved_file_tab_becomes_one_download_without_a_popup() {
    verify_ticket(true);
}

fn verify_ticket(reserved: bool) {
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::mpsc,
        thread,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let entry = format!("http://{}/test/", listener.local_addr().unwrap());
    let f = Fixture::at(&entry);
    let (stop_tx, stop_rx) = mpsc::channel();
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        let mut claims = 0;
        let start = Instant::now();
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    // Chromium may preconnect without sending a request. This cannot spend
                    // a ticket; keep listening for the actual native GET.
                    if !matches!(reader.read_line(&mut line),Ok(n) if n>0) {
                        continue;
                    }
                    if line.starts_with("GET /test/api/storage/export/download?ticket=")
                        || line.starts_with("GET /test/api/fs/download?ticket=")
                    {
                        claims += 1;
                    }
                    while line != "\r\n" {
                        line.clear();
                        if reader.read_line(&mut line).unwrap() == 0 {
                            break;
                        }
                    }
                    drop(reader);
                    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=example.txt\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n").unwrap();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    match stop_rx.recv_timeout(Duration::from_millis(10)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout)
                            if start.elapsed() < Duration::from_secs(25) => {}
                        _ => break,
                    }
                }
                Err(e) => panic!("synthetic listener {e}"),
            }
        }
        claims
    });
    let path = f.output.join("user-chosen.txt");
    SELECTIONS.with(|s| s.borrow_mut().push_back(Some(path.clone())));
    if reserved {
        f.visit("?save=reserved");
        let core = unsafe {
            f.pane
                .as_ref()
                .unwrap()
                .0
                .current()
                .unwrap()
                .CoreWebView2()
                .unwrap()
        };
        // A test-only Chromium gesture drives the real button in our isolated local fixture.
        let payload = serde_json::json!({"expression":"document.querySelector('button').click()","userGesture":true,"returnByValue":true});
        let args: Vec<_> = payload.to_string().encode_utf16().chain(Some(0)).collect();
        unsafe {
            core.CallDevToolsProtocolMethod(
                w!("Runtime.evaluate"),
                PCWSTR(args.as_ptr()),
                &webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    |_, _| Ok(()),
                )),
            )
            .unwrap();
        }
    } else {
        f.visit("?save=ticket");
    }
    let start = Instant::now();
    pump_until(|| {
        f.completed() > 0 || !f.failures().is_empty() || start.elapsed() >= Duration::from_secs(12)
    });
    let _ = stop_tx.send(());
    let claims = server.join().unwrap();
    assert_eq!(
        f.completed(),
        1,
        "claims={claims} intercepted={} failures={:?} queue={}",
        f.starting.get(),
        f.failures(),
        list()
    );
    assert_eq!(claims, 1);
    assert!(
        !f.events
            .borrow()
            .iter()
            .any(|e| matches!(e, NativeEvent::PopupRequested(_)))
    );
    f.done();
    assert_eq!(fs::read(&path).unwrap(), b"hello");
    let view = list();
    assert_eq!(view["items"][0]["name"], "user-chosen.txt");
    assert_eq!(view["items"][0]["status"], "completed");
    assert_eq!(view["items"][0]["received"], 5);
    assert!(view["items"][0]["total"].is_null());
    assert_eq!(view["items"][0]["canReveal"], true);
    for secret in ["synthetic_export", "http://", "downloads\\\\"] {
        assert!(!view.to_string().contains(secret));
    }
}
