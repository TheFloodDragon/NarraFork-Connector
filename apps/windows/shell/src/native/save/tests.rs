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
            NativePane::create_in(hwnd, &profile, &Url::parse(ENTRY).unwrap(), move |event| {
                record.borrow_mut().push(event);
                true
            })
            .unwrap();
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
        unsafe {
            core.add_WebResourceRequested(&WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let a = args.ok_or(E_POINTER)?;
                let uri = string(|p| a.Request()?.Uri(p))?;
                if uri.starts_with("blob:") { return Ok(()) }
                log.borrow_mut().push(uri.clone());
                let (body, content): (&[u8], _) = if uri == ENTRY || uri.starts_with(&format!("{ENTRY}?")) {
                    (br#"<!doctype html><meta charset=utf-8><title>Download fixture</title><script src='download.js'></script>"#,
                     w!("Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; script-src 'self'"))
                } else if uri == format!("{ENTRY}download.js") {
                    (br#"addEventListener('load',()=>{const mode=new URLSearchParams(location.search).get('save');
                        if(!mode)return;setTimeout(()=>{const bytes=new Uint8Array(mode==='empty'?0:262144);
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
                        assert!(string(|p| args.DownloadOperation()?.Uri(p))?.starts_with("blob:"));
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
        let url: Vec<u16> = format!("{ENTRY}{query}")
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
        pump_until(|| {
            ACTIVE.with(|jobs| jobs.borrow().is_empty())
                && PENDING.with(|jobs| jobs.borrow().is_empty())
        });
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
        if self.pane.is_some() {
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
    // The same abort entry used by IProgressDialog's cancel button.
    job.abort(None);
    job.abort(None);
    f.done();
    assert!(!target.exists());
    assert!(f.failures().is_empty(), "{:?}", f.failures());
    assert!(job.token.get().is_none() && job.timer.get().is_none());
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
