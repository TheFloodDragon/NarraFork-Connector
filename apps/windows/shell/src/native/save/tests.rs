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
    static SELECTION_DELAY: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

// Only replaces the interactive picker. DownloadStarting, deferral, blob transport,
// StateChanged, progress UI, filesystem commit, navigation and close remain real.
pub(super) fn selection() -> Option<Option<PathBuf>> {
    let delay = SELECTION_DELAY.with(|d| d.replace(Duration::ZERO));
    if !delay.is_zero() {
        let start = Instant::now();
        // Like IFileSaveDialog::Show, keep pumping the STA while a person chooses.
        pump_until(|| start.elapsed() >= delay);
    }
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
fn file_names_are_portable_save_only_hints_not_paths_or_devices() {
    for name in [
        "example.pdf",
        "comments.json",
        "capture.png",
        "share.html",
        "README",
        "file.bin.exe",
    ] {
        assert!(safe_name(name));
    }
    for name in [
        "COM1.txt",
        "LPT1.log",
        "CONIN$.bin",
        "NUL.txt",
        "folder/file.zip",
        "name:stream.txt",
        ".hidden.json",
        "safe\u{202e}exe.pdf",
    ] {
        assert!(!safe_name(name));
    }
}

#[test]
fn native_attachment_checks_the_selected_name_and_scans_before_commit() {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
    let dir = Directory::new();
    let target = dir.0.join("report.txt");
    let staged = Staged::new(&target).unwrap();
    let mut attachment = protection::Attachment::prepare(staged, "https://fixture.invalid", |_| {
        Ok(ATTACHMENT_ACTION_SAVE)
    })
    .unwrap()
    .unwrap();
    attachment
        .staged
        .writer()
        .unwrap()
        .write_all(b"hello")
        .unwrap();
    attachment.scan().unwrap();
    assert!(!target.exists());
    attachment.staged.commit(5).unwrap();
    drop(attachment);
    assert_eq!(fs::read(target).unwrap(), b"hello");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    unsafe { CoUninitialize() };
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
    uncanceled_http: Rc<Cell<usize>>,
    requests: Rc<RefCell<Vec<String>>>,
    download_owner: Rc<Cell<bool>>,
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
        let download_owner = Rc::new(Cell::new(true));
        let gate = download_owner.clone();
        pane.bind_downloads(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &crate::network::BrowserProxy::direct(),
            move || gate.get(),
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
        let uncanceled_http = Rc::new(Cell::new(0));
        let escapes = uncanceled_http.clone();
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
                     w!("Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; frame-src 'self'"))
                } else if uri == format!("{page}download.js") {
                    (br#"addEventListener('load',()=>{const mode=new URLSearchParams(location.search).get('save');
                        if(!mode)return;
                        function ticket(){const a=document.createElement('a');
                          a.href=mode.startsWith('share')?'api/shares/synthetic_share_1234'+(mode==='share-preview'?'/preview-info':''):
                            mode==='frame-source'?'api/fs/download?ticket=synthetic_file_12345678':
                            'api/storage/export/download?ticket='+(mode==='ticket-malformed'?'short':'synthetic_export_12345678');
                          if(mode==='frame-source')a.target='_blank';else if(mode!=='share-link')a.download='export.zip';
                          a.rel=mode==='ticket-no-referrer'?'noreferrer':'noopener';
                          if(mode==='ticket-no-referrer')a.referrerPolicy='no-referrer';
                          document.body.append(a);a.click();a.remove();}
                        if(window!==window.top){
                          if(mode==='frame-source')setTimeout(()=>{ticket();parent.document.title='ticket:dispatched';},50);
                          if(mode==='blob-forged-frame')setTimeout(()=>{const raw=URL.createObjectURL(new Blob(['forbidden child bytes'],{type:'text/plain'}));
                            const a=document.createElement('a');a.href='about:blank#nf-download='+raw;a.target='_blank';document.body.append(a);a.click();URL.revokeObjectURL(raw);parent.document.title='blob:dispatched';},50);
                          return;}
                        if(mode==='frame-source'||mode==='reserved-frame'||mode==='share-frame'||mode==='blob-csv-frame'||mode==='blob-forged-frame'){const f=document.createElement('iframe');f.src=location.href;document.body.append(f);}
                        if(mode==='frame-source'||mode==='blob-forged-frame')return;
                        if(mode.startsWith('reserved')){const b=document.createElement('button');b.onclick=()=>{
                          const tab=window.open('about:blank','_blank');if(!tab)return;
                          if(mode==='reserved-stale')history.replaceState(null,'','?moved');
                          setTimeout(()=>{tab.location.replace('api/fs/download?ticket=synthetic_file_12345678');tab.opener=null;document.title='ticket:dispatched';},mode==='reserved-slow'?5500:20);
                        };document.body.append(b);return;}
                        if(mode==='ticket-picker'){
                          setTimeout(async()=>{
                            const base=new URL('.',location.href);
                            history.replaceState(null,'',new URL('settings/storage',base));
                            if(typeof window.showSaveFilePicker==='function'){
                              try{await window.showSaveFilePicker({suggestedName:'narrafork-export-2026-12-26.zip',types:[{description:'ZIP',accept:{'application/zip':['.zip']}}]});document.title='picker:unexpected';return;}
                              catch(e){if(e.name!=='SecurityError'){document.title='picker:cancelled';return;}}
                            }
                            const a=document.createElement('a');a.href=new URL('api/storage/export/download?ticket=synthetic_export_12345678',base);a.download='export.zip';a.click();
                            document.title='picker:fallback';
                          },50);return;}
                        if(mode.startsWith('ticket')||mode.startsWith('share')){setTimeout(()=>{ticket();if(mode==='ticket-duplicate')ticket();document.title='ticket:dispatched';},50);return;}
                        setTimeout(()=>{const bytes=new Uint8Array(mode==='empty'?0:262144);
                        for(let i=0;i<bytes.length;i++)bytes[i]=i%251;
                        const mime=mode==='blob-csv-frame'?'text/csv':mode==='blob-codes-detached'?'text/plain':mode==='blob-manifest-detached'?'application/json':'application/octet-stream';
                        const a=document.createElement('a'), raw=URL.createObjectURL(new Blob([bytes],{type:mime}));a.href=raw;
                        a.download=mode==='blob-csv-frame'?'usage.csv':mode==='blob-codes-detached'?'backup-codes.txt':mode==='blob-manifest-detached'?'manifest.json':'fixture.bin';
                        if(!mode.endsWith('-detached'))document.body.append(a);
                        if(mode==='blob-late-cancel')window.addEventListener('click',e=>{if(e.target===a)e.preventDefault();});
                        a.click();
                        if(mode.startsWith('blob-'))URL.revokeObjectURL(raw);a.remove();document.title='blob:dispatched';},50)});"#,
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
                        downloads.set(downloads.get() + 1);
                        // A local 403 can still raise DownloadStarting for an <a download>. Observe
                        // the actual decision made by the earlier native guard, including hidden panes.
                        let canceled = (|| -> Result<bool> {
                            let mut cancel = windows::core::BOOL::default();
                            let mut handled = windows::core::BOOL::default();
                            args.Cancel(&mut cancel)?;
                            args.Handled(&mut handled)?;
                            Ok(cancel.as_bool() && handled.as_bool())
                        })();
                        if !canceled.unwrap_or(false) {
                            escapes.set(escapes.get() + 1);
                        }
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
            uncanceled_http,
            requests,
            download_owner,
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

    fn core(&self) -> ICoreWebView2 {
        unsafe {
            self.pane
                .as_ref()
                .unwrap()
                .0
                .current()
                .unwrap()
                .CoreWebView2()
                .unwrap()
        }
    }

    fn title(&self) -> String {
        string(|p| unsafe { self.core().DocumentTitle(p) }).unwrap_or_default()
    }

    fn evaluate(&self, expression: &str, gesture: bool) {
        // Test-only input for an isolated local fixture, never production download authority.
        let payload =
            serde_json::json!({"expression":expression,"userGesture":gesture,"returnByValue":true});
        let args: Vec<_> = payload.to_string().encode_utf16().chain(Some(0)).collect();
        let done = Rc::new(Cell::new(false));
        let reply = done.clone();
        unsafe {
            self.core()
                .CallDevToolsProtocolMethod(
                    w!("Runtime.evaluate"),
                    PCWSTR(args.as_ptr()),
                    &webview2_com::CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                        move |_, _| {
                            reply.set(true);
                            Ok(())
                        },
                    )),
                )
                .unwrap();
        }
        pump_until(|| done.get());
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
    verify_ticket("ticket");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_settings_zip_picker_uses_the_ticket_fallback_not_browser_cancellation() {
    verify_ticket("ticket-picker");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_nf_reserved_file_tab_becomes_one_download_without_a_popup() {
    verify_ticket("reserved");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_main_frame_with_an_unrelated_iframe() {
    verify_ticket("reserved-frame");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_reserved_after_transient_activation_expires() {
    verify_ticket("reserved-slow");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_without_referrer_uses_native_frame_identity() {
    verify_ticket("ticket-no-referrer");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_duplicates_and_history_clear_never_redeem_again() {
    verify_ticket("ticket-duplicate");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_download_center_cancel_cleans_and_keeps_a_record() {
    verify_ticket("ticket-cancel");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_subframe_with_the_top_url_is_rejected() {
    verify_ticket("frame-source");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_hidden_stale_and_revoked_sources_are_rejected() {
    for mode in ["ticket-background", "reserved-stale", "ticket-owner-closed"] {
        verify_ticket(mode);
    }
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_ticket_malformed_candidate_is_handled_without_a_job() {
    verify_ticket("ticket-malformed");
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_exact_share_links_and_download_anchors_use_one_unauthenticated_native_get() {
    for mode in [
        "share-link",
        "share-download",
        "share-html",
        "share-frame",
        "share-preview",
    ] {
        verify_ticket(mode);
    }
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_settings_blobs_use_verified_main_frame_with_detached_and_immediate_revoke() {
    let f = Fixture::new();
    for (mode, name) in [
        ("blob-csv-frame", "usage.csv"),
        ("blob-codes-detached", "backup-codes.txt"),
        ("blob-manifest-detached", "manifest.json"),
    ] {
        let target = f.begin(mode, name);
        f.done();
        assert_eq!(
            fs::read(target).unwrap(),
            (0..262144).map(|n| (n % 251) as u8).collect::<Vec<_>>()
        );
        assert!(f.failures().is_empty(), "{mode}: {:?}", f.failures());
    }
    assert_eq!(f.completed(), 3);
    assert!(
        !f.events
            .borrow()
            .iter()
            .any(|e| matches!(e, NativeEvent::PopupRequested(_)))
    );
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_blob_remains_pinned_across_a_long_save_dialog() {
    let f = Fixture::new();
    SELECTION_DELAY.with(|d| d.set(Duration::from_secs(12)));
    let target = f.begin("blob-codes-detached", "codes-after-dialog.txt");
    f.done();
    assert_eq!(fs::metadata(target).unwrap().len(), 262144);
    assert_eq!(f.completed(), 1);
    assert!(f.failures().is_empty(), "{:?}", f.failures());
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_child_frame_cannot_forge_a_blob_intent_and_late_site_cancel_is_final() {
    for mode in ["blob-forged-frame", "blob-late-cancel"] {
        queue::forget(None);
        let f = Fixture::new();
        f.visit(&format!("?save={mode}"));
        pump_until(|| f.title() == "blob:dispatched");
        let settle = Instant::now();
        pump_until(|| settle.elapsed() >= Duration::from_millis(300));
        f.done();
        assert_eq!(f.completed(), 0);
        assert_eq!(f.starting.get(), 0);
        assert_eq!(fs::read_dir(&f.output).unwrap().count(), 0);
        assert!(!f.events.borrow().iter().any(|e| matches!(
            e,
            NativeEvent::PopupRequested(_) | NativeEvent::DownloadStarted
        )));
        if mode == "blob-forged-frame" {
            assert_eq!(f.failures(), ["DOWNLOAD_UNVERIFIED_SOURCE"]);
            let records = list().to_string();
            assert!(!records.contains("blob:http") && !records.contains("forbidden child bytes"));
        } else {
            assert!(f.failures().is_empty());
            assert!(list()["items"].as_array().unwrap().is_empty());
        }
    }
}

#[test]
#[ignore = "requires the Windows WebView2 Runtime and an interactive desktop"]
fn real_http_handoff_outlives_its_document_but_not_server_or_device_revocation() {
    for mode in [
        "share-handoff-navigate",
        "ticket-handoff-close",
        "share-handoff-forget",
        "ticket-handoff-lock",
    ] {
        verify_ticket(mode);
    }
}

fn verify_ticket(mode: &str) {
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::mpsc,
        thread,
    };
    queue::forget(None);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let entry = format!("http://{}/test/", listener.local_addr().unwrap());
    let mut f = Fixture::at(&entry);
    // Hold the body at the server until the host, not WebView2, owns the writer.
    let delayed = mode.contains("-handoff-");
    let (body_tx, body_rx) = mpsc::channel::<()>();
    let (stop_tx, stop_rx) = mpsc::channel();
    listener.set_nonblocking(true).unwrap();
    let html = mode == "share-html";
    let server = thread::spawn(move || {
        let mut claims = 0;
        let mut forwarded_credentials = false;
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
                        || line.starts_with("GET /test/api/shares/synthetic_share_1234 HTTP/")
                    {
                        claims += 1;
                    }
                    while line != "\r\n" {
                        line.clear();
                        if !matches!(reader.read_line(&mut line),Ok(n) if n>0) {
                            break;
                        }
                        let header = line.to_ascii_lowercase();
                        forwarded_credentials |=
                            ["authorization:", "cookie:", "range:", "referer:"]
                                .iter()
                                .any(|name| header.starts_with(name));
                    }
                    drop(reader);
                    // Cancellation may close the peer before the fixture writes its response.
                    let response: &[u8] = if html {
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Disposition: attachment; filename=example.html\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
                    } else {
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=example.txt\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
                    };
                    if delayed && claims == 1 {
                        let headers =
                            response.windows(4).position(|v| v == b"\r\n\r\n").unwrap() + 4;
                        let _ = stream.write_all(&response[..headers]);
                        if body_rx.recv_timeout(Duration::from_secs(20)).is_ok() {
                            let _ = stream.write_all(&response[headers..]);
                        }
                    } else {
                        let _ = stream.write_all(response);
                    }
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
        (claims, forwarded_credentials)
    });
    let rejected = matches!(
        mode,
        "frame-source"
            | "ticket-background"
            | "reserved-stale"
            | "ticket-owner-closed"
            | "ticket-malformed"
            | "share-preview"
    );
    let canceling = mode == "ticket-cancel";
    let path = f.output.join("user-chosen.txt");
    if !rejected {
        SELECTIONS.with(|s| {
            s.borrow_mut().push_back((!canceling).then(|| path.clone()));
        });
    }
    f.visit(&format!("?save={mode}"));
    if mode == "ticket-background" {
        f.pane.as_ref().unwrap().set_bounds(0, 0, 0, 0).unwrap();
    }
    if mode == "ticket-owner-closed" {
        f.download_owner.set(false);
    }
    if mode == "reserved-frame" {
        pump_until(|| f.pane.as_ref().unwrap().0.download_frames.get() > 0);
    }
    if mode.starts_with("reserved") {
        f.evaluate("document.querySelector('button').click()", true);
    }
    if rejected {
        pump_until(|| f.title() == "ticket:dispatched");
        // Drain the native window request posted by the actual child/hidden document.
        let at = Instant::now();
        pump_until(|| at.elapsed() >= Duration::from_millis(250));
        assert!(list()["items"].as_array().unwrap().is_empty());
        assert!(!has_active());
        f.pane.as_ref().unwrap().set_bounds(0, 0, 800, 440).unwrap();
        f.download_owner.set(true);
    } else if delayed {
        pump_until(|| list()["items"][0]["status"] == "receiving");
        assert!(!path.exists());
        let server_id = list()["items"][0]["serverId"].as_str().unwrap().to_owned();
        forget_server("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        assert_eq!(list()["items"][0]["status"], "receiving");
        match mode {
            "share-handoff-navigate" => f.visit("?after=handoff"),
            "ticket-handoff-close" => drop(f.pane.take()),
            "share-handoff-forget" => forget_server(&server_id),
            "ticket-handoff-lock" => f.download_owner.set(false),
            _ => unreachable!(),
        }
        body_tx.send(()).unwrap();
        f.done();
        match mode {
            "share-handoff-forget" | "ticket-handoff-lock" => {
                assert!(!path.exists());
                assert_eq!(fs::read_dir(&f.output).unwrap().count(), 0);
                if mode == "share-handoff-forget" {
                    assert!(list()["items"].as_array().unwrap().is_empty());
                } else {
                    assert_eq!(list()["items"][0]["status"], "canceled");
                }
            }
            _ => {
                assert_eq!(list()["items"][0]["status"], "completed");
                assert_eq!(fs::read(&path).unwrap(), b"hello");
                if f.pane.is_none() {
                    pump_until(|| {
                        f.events
                            .borrow()
                            .iter()
                            .any(|e| matches!(e, NativeEvent::BrowserExited))
                    });
                }
            }
        }
    } else if canceling {
        pump_until(|| {
            f.events
                .borrow()
                .iter()
                .any(|e| matches!(e, NativeEvent::DownloadStarted))
        });
        let view = list();
        assert_eq!(view["items"].as_array().unwrap().len(), 1);
        assert_eq!(view["items"][0]["status"], "choosing");
        let id = view["items"][0]["id"].as_str().unwrap().to_owned();
        clear();
        assert_eq!(list()["items"][0]["id"], id);
        cancel_task(&id).unwrap();
        cancel_task(&id).unwrap();
        // A cancellation before headers never consumes the test-only picker selection.
        SELECTIONS.with(|s| s.borrow_mut().clear());
        f.done();
        let view = list();
        assert_eq!(view["items"][0]["status"], "canceled");
        assert_eq!(view["items"][0]["canReveal"], false);
        assert_eq!(f.completed(), 0);
        assert!(!path.exists());
        assert_eq!(fs::read_dir(&f.output).unwrap().count(), 0);
    } else {
        let start = Instant::now();
        pump_until(|| {
            f.completed() > 0
                || !f.failures().is_empty()
                || start.elapsed() >= Duration::from_secs(12)
        });
        assert_eq!(f.completed(), 1, "mode={mode} queue={}", list());
        f.done();
        assert_eq!(fs::read(&path).unwrap(), b"hello");
        let view = list();
        assert_eq!(view["items"].as_array().unwrap().len(), 1);
        assert_eq!(view["items"][0]["name"], "user-chosen.txt");
        assert_eq!(view["items"][0]["status"], "completed");
        assert_eq!(view["items"][0]["received"], 5);
        assert!(view["items"][0]["total"].is_null());
        assert_eq!(view["items"][0]["canReveal"], true);
        for secret in [
            "synthetic_export",
            "synthetic_file",
            "http://",
            "downloads\\",
        ] {
            assert!(!view.to_string().contains(secret));
        }
        if mode == "ticket-duplicate" {
            clear();
            f.evaluate(
                "const a=document.createElement('a');a.href='api/storage/export/download?ticket=synthetic_export_12345678';a.download='export.zip';document.body.append(a);a.click();a.remove();",
                false,
            );
            let at = Instant::now();
            pump_until(|| at.elapsed() >= Duration::from_millis(250));
            assert!(!has_active());
            assert!(list()["items"].as_array().unwrap().is_empty());
        }
    }
    f.done();
    let _ = stop_tx.send(());
    let (claims, forwarded_credentials) = server.join().unwrap();
    if rejected {
        assert_eq!(claims, 0, "mode={mode}");
    } else if canceling {
        assert!(claims <= 1, "canceling must never retry");
    } else {
        assert_eq!(claims, 1, "mode={mode}");
    }
    assert!(!forwarded_credentials);
    assert_eq!(
        f.uncanceled_http.get(),
        0,
        "browser download escaped native cancellation: mode={mode}"
    );
    if rejected {
        assert_eq!(fs::read_dir(&f.output).unwrap().count(), 0, "mode={mode}");
        assert_eq!(f.completed(), 0, "mode={mode}");
        assert!(
            !f.events
                .borrow()
                .iter()
                .any(|e| matches!(e, NativeEvent::DownloadStarted)),
            "mode={mode}"
        );
    } else {
        assert_eq!(
            f.starting.get(),
            0,
            "unexpected browser download event: mode={mode}"
        );
    }
    assert!(f.failures().is_empty(), "{:?}", f.failures());
    assert!(f.pane.as_ref().is_none_or(|pane| !pane.0.closed.get()));
    assert!(
        !f.events
            .borrow()
            .iter()
            .any(|e| matches!(e, NativeEvent::PopupRequested(_)))
    );
    clear();
    assert!(list()["items"].as_array().unwrap().is_empty());
}
