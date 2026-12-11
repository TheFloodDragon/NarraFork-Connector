use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
use webview2_com::{CoTaskMemPWSTR, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::{
        Foundation::*,
        System::{Com::*, Registry::*, Threading::*},
        UI::WindowsAndMessaging::GetWindowThreadProcessId,
    },
    core::{Interface, PCWSTR, PWSTR, Result as ComResult},
};

pub(super) type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn set_warm_mute(core: &ICoreWebView2, mute: bool) -> Result<()> {
    let audio: ICoreWebView2_8 = core.cast().map_err(|_| "RUNTIME_WARM_MUTE_UNSUPPORTED")?;
    let mut actual = windows::core::BOOL::default();
    unsafe {
        audio
            .SetIsMuted(mute)
            .and_then(|_| audio.IsMuted(&mut actual))
    }
    .map_err(|_| "RUNTIME_WARM_MUTE_FAILED")?;
    if actual.as_bool() == mute {
        Ok(())
    } else {
        Err("RUNTIME_WARM_MUTE_FAILED")
    }
}

/// Execute only host-authored page adapters. WebView2 ExecuteScript can confer transient
/// activation even on load, which makes a subsequent timer look like a user popup.
pub(super) fn evaluate_without_gesture(
    view: &ICoreWebView2,
    source: &str,
    done: impl FnOnce(u8) + 'static,
) -> ComResult<()> {
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    let params = serde_json::json!({"expression":source,"userGesture":false,"silent":true,"returnByValue":true,"awaitPromise":false});
    let args: Vec<_> = params.to_string().encode_utf16().chain(Some(0)).collect();
    unsafe {
        view.CallDevToolsProtocolMethod(
            windows::core::w!("Runtime.evaluate"),
            PCWSTR(args.as_ptr()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, json| {
                let v = (hr.is_ok() && json.len() <= 256)
                    .then(|| serde_json::from_str::<serde_json::Value>(&json).ok())
                    .flatten();
                let n = v
                    .filter(|v| {
                        v.get("exceptionDetails").is_none() && v["result"]["type"] == "number"
                    })
                    .and_then(|v| v["result"]["value"].as_u64())
                    .filter(|n| *n <= 15)
                    .unwrap_or(0);
                done(n as u8);
                Ok(())
            })),
        )
    }
}

/// Registry values under the WebView2 policy branch can override even the folder passed to
/// the loader. Do not read (much less log) values, or opt in to debugging/extension policy.
pub(super) fn runtime_allowed() -> bool {
    if std::env::vars_os().any(|(k, v)| {
        !v.is_empty()
            && k.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("WEBVIEW2_")
    }) {
        return false;
    }
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            let mut h = HKEY::default();
            let rc = unsafe {
                RegOpenKeyExW(
                    root,
                    windows::core::w!("SOFTWARE\\Policies\\Microsoft\\Edge\\WebView2"),
                    Some(0),
                    KEY_READ | view,
                    &mut h,
                )
            };
            if rc == ERROR_FILE_NOT_FOUND || rc == ERROR_PATH_NOT_FOUND {
                continue;
            }
            if rc != ERROR_SUCCESS {
                return false;
            }
            let (mut keys, mut values) = (0, 0);
            let rc = unsafe {
                RegQueryInfoKeyW(
                    h,
                    None,
                    None,
                    None,
                    Some(&mut keys),
                    None,
                    None,
                    Some(&mut values),
                    None,
                    None,
                    None,
                    None,
                )
            };
            unsafe {
                let _ = RegCloseKey(h);
            }
            if rc != ERROR_SUCCESS || keys != 0 || values != 0 {
                return false;
            }
        }
    }
    true
}

pub(super) fn parent(window: &tauri::Window) -> Result<HWND> {
    if !window.webviews().is_empty() {
        return Err("REMOTE_PARENT_HAS_WEBVIEW");
    }
    let hwnd = window.hwnd().map_err(|_| "NATIVE_WINDOW_UNAVAILABLE")?;
    let mut process = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
    if thread != unsafe { GetCurrentThreadId() } || process != unsafe { GetCurrentProcessId() } {
        return Err("NATIVE_WINDOW_WRONG_THREAD");
    }
    let (mut apt, mut qualifier) = (APTTYPE::default(), APTTYPEQUALIFIER::default());
    unsafe { CoGetApartmentType(&mut apt, &mut qualifier) }.map_err(|_| "NATIVE_STA_REQUIRED")?;
    if apt != APTTYPE_STA && apt != APTTYPE_MAINSTA {
        return Err("NATIVE_STA_REQUIRED");
    }
    Ok(hwnd)
}

pub(super) fn folder(path: &Path) -> Result<PathBuf> {
    use std::path::{Component, Prefix};
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err("PROFILE_DIRECTORY_UNSAFE");
    }
    for dir in path.ancestors() {
        let meta = fs::symlink_metadata(dir).map_err(|_| "PROFILE_DIRECTORY_UNAVAILABLE")?;
        if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
            return Err("PROFILE_DIRECTORY_UNSAFE");
        } // FILE_ATTRIBUTE_REPARSE_POINT
    }
    fs::canonicalize(path).map_err(|_| "PROFILE_DIRECTORY_UNAVAILABLE")
}

pub(super) fn string(get: impl FnOnce(*mut PWSTR) -> ComResult<()>) -> ComResult<String> {
    let mut ptr = PWSTR::null();
    let hr = get(&mut ptr);
    let _free = CoTaskMemPWSTR::from(ptr);
    hr?;
    if ptr.is_null() {
        return Err(E_POINTER.into());
    }
    unsafe { PCWSTR(ptr.0).to_string() }.map_err(|_| E_INVALIDARG.into())
}

pub(super) fn user_data(env: &ICoreWebView2Environment) -> Result<PathBuf> {
    let e: ICoreWebView2Environment7 = env.cast().map_err(|_| "RUNTIME_PROFILE_UNSUPPORTED")?;
    let reported =
        string(|ptr| unsafe { e.UserDataFolder(ptr) }).map_err(|_| "RUNTIME_PROFILE_UNVERIFIED")?;
    folder(Path::new(&reported))
}

pub(super) fn profile(core: &ICoreWebView2, expected: &Path) -> Result<()> {
    let e: ICoreWebView2_2 = core.cast().map_err(|_| "RUNTIME_PROFILE_UNSUPPORTED")?;
    let actual_env = unsafe { e.Environment() }.map_err(|_| "RUNTIME_PROFILE_UNVERIFIED")?;
    if user_data(&actual_env)? != expected {
        return Err("RUNTIME_PROFILE_MISMATCH");
    }
    let c: ICoreWebView2_13 = core.cast().map_err(|_| "RUNTIME_PROFILE_UNSUPPORTED")?;
    let p = unsafe { c.Profile() }.map_err(|_| "RUNTIME_PROFILE_UNVERIFIED")?;
    let path =
        string(|ptr| unsafe { p.ProfilePath(ptr) }).map_err(|_| "RUNTIME_PROFILE_UNVERIFIED")?;
    let path = folder(Path::new(&path))?;
    let mut private = windows::core::BOOL::default();
    unsafe { p.IsInPrivateModeEnabled(&mut private) }.map_err(|_| "RUNTIME_PROFILE_UNVERIFIED")?;
    if private.as_bool() || path == expected || !path.starts_with(expected) {
        return Err("RUNTIME_PROFILE_MISMATCH");
    }
    let p: ICoreWebView2Profile6 = p.cast().map_err(|_| "RUNTIME_PROFILE_UNSUPPORTED")?;
    unsafe {
        p.SetIsPasswordAutosaveEnabled(false)
            .and_then(|_| p.SetIsGeneralAutofillEnabled(false))
    }
    .map_err(|_| "RUNTIME_PROFILE_POLICY_FAILED")
}

pub(super) fn browser_in(env: &ICoreWebView2Environment) -> Result<Option<u32>> {
    let e: ICoreWebView2Environment8 = env.cast().map_err(|_| "RUNTIME_PROCESS_UNSUPPORTED")?;
    let list = unsafe { e.GetProcessInfos() }.map_err(|_| "RUNTIME_PROCESS_UNVERIFIED")?;
    let mut count = 0;
    unsafe { list.Count(&mut count) }.map_err(|_| "RUNTIME_PROCESS_UNVERIFIED")?;
    let mut result = None;
    for index in 0..count {
        let info =
            unsafe { list.GetValueAtIndex(index) }.map_err(|_| "RUNTIME_PROCESS_UNVERIFIED")?;
        let mut kind = COREWEBVIEW2_PROCESS_KIND::default();
        unsafe { info.Kind(&mut kind) }.map_err(|_| "RUNTIME_PROCESS_UNVERIFIED")?;
        if kind != COREWEBVIEW2_PROCESS_KIND_BROWSER {
            continue;
        }
        let mut id = 0;
        unsafe { info.ProcessId(&mut id) }.map_err(|_| "RUNTIME_PROCESS_UNVERIFIED")?;
        if id <= 0 || result.replace(id as u32).is_some() {
            return Err("RUNTIME_PROCESS_UNVERIFIED");
        }
    }
    Ok(result)
}

pub(super) struct BrowserHandle {
    pub(super) pid: u32,
    handle: HANDLE,
}
impl BrowserHandle {
    pub(super) fn open(pid: u32) -> Result<Self> {
        if pid == 0 {
            return Err("RUNTIME_PROCESS_UNVERIFIED");
        }
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
            .map_err(|_| "RUNTIME_PROCESS_UNVERIFIED")?;
        let this = Self { pid, handle };
        if unsafe { WaitForSingleObject(this.handle, 0) } != WAIT_TIMEOUT {
            return Err("RUNTIME_PROCESS_NOT_ALIVE");
        }
        Ok(this)
    }
    pub(super) fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
    }
}
impl Drop for BrowserHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}
