use crate::{StartupCode, StartupFailure, StartupReason, StartupStage};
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

pub(super) fn set_renderer_mute(core: &ICoreWebView2, mute: bool) -> Result<()> {
    let audio: ICoreWebView2_8 = core.cast().map_err(|_| "RUNTIME_WARM_MUTE_UNSUPPORTED")?;
    let mut actual = windows::core::BOOL::default();
    if unsafe { audio.IsMuted(&mut actual) }.is_ok() && actual.as_bool() == mute {
        return Ok(());
    }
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

const MIN_WEBVIEW2_VERSION: [u32; 4] = [132, 0, 0, 0];
type StartupResult<T> = std::result::Result<T, StartupFailure>;

/// Inspect the stable Runtime without starting a browser or installing anything.
/// Match the channel used by the remote environments, never an Edge preview fallback.
pub(super) fn check_startup_runtime() -> StartupResult<()> {
    check_runtime_policy(runtime_allowed())?;
    let options = webview2_com::CoreWebView2EnvironmentOptions::default();
    unsafe { options.set_release_channels(COREWEBVIEW2_RELEASE_CHANNELS_STABLE) };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let mut ptr = PWSTR::null();
    let result = unsafe {
        GetAvailableCoreWebView2BrowserVersionStringWithOptions(
            PCWSTR::null(),
            &options,
            &mut ptr,
        )
    };
    let _allocation = CoTaskMemPWSTR::from(ptr);
    if let Err(error) = result {
        return validate_runtime_probe(Err(error.code().0));
    }
    if ptr.is_null() {
        return Err(StartupFailure::new(
            StartupStage::Runtime,
            StartupReason::Unverified,
        ));
    }
    let version = unsafe { PCWSTR(ptr.0).to_string() }.map_err(|error| {
        StartupFailure::capture(StartupStage::Runtime, StartupReason::Unverified, &error)
    })?;
    validate_runtime_probe(Ok(&version))
}

fn check_runtime_policy(allowed: bool) -> StartupResult<()> {
    if !allowed {
        return Err(StartupFailure::new(
            StartupStage::RuntimeConfiguration,
            StartupReason::UnsafeConfiguration,
        ));
    }
    Ok(())
}

fn validate_runtime_probe(probe: std::result::Result<&str, i32>) -> StartupResult<()> {
    let raw = probe.map_err(|code| {
        let reason = if code == windows::core::HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0).0 {
            StartupReason::MissingRuntime
        } else {
            StartupReason::Unavailable
        };
        StartupFailure::new(StartupStage::Runtime, reason).with_code(StartupCode::HResult(code))
    })?;
    let invalid = || StartupFailure::new(StartupStage::Runtime, StartupReason::Unverified);
    if raw.is_empty() || raw.len() > 64 {
        return Err(invalid());
    }
    let mut observed = [0u32; 4];
    let mut parts = raw.split('.');
    for value in &mut observed {
        let part = parts.next().ok_or_else(invalid)?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        *value = part.parse().map_err(|_| invalid())?;
    }
    if parts.next().is_some() {
        return Err(invalid());
    }
    if observed < MIN_WEBVIEW2_VERSION {
        return Err(StartupFailure::new(
            StartupStage::Runtime,
            StartupReason::OutdatedRuntime,
        ));
    }
    Ok(())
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

#[cfg(test)]
mod startup_runtime_tests {
    use super::*;

    #[test]
    fn overridden_runtime_configuration_is_rejected_before_probing() {
        assert_eq!(
            check_runtime_policy(false),
            Err(StartupFailure::new(
                StartupStage::RuntimeConfiguration,
                StartupReason::UnsafeConfiguration,
            )),
        );
        assert!(check_runtime_policy(true).is_ok());
    }

    #[test]
    fn excessive_version_data_is_not_echoed_as_a_diagnostic() {
        let version = "9".repeat(65);
        let failure = validate_runtime_probe(Ok(&version)).unwrap_err();
        assert_eq!(failure, StartupFailure::new(StartupStage::Runtime, StartupReason::Unverified));
        assert!(!failure.to_string().contains(&version));
    }

    #[test]
    fn only_missing_runtime_hresult_is_classified_as_missing() {
        let missing = windows::core::HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0).0;
        let denied = windows::core::HRESULT::from_win32(ERROR_ACCESS_DENIED.0).0;
        assert_eq!(
            validate_runtime_probe(Err(missing)),
            Err(StartupFailure::new(StartupStage::Runtime, StartupReason::MissingRuntime)
                .with_code(StartupCode::HResult(missing))),
        );
        assert_eq!(
            validate_runtime_probe(Err(denied)),
            Err(StartupFailure::new(StartupStage::Runtime, StartupReason::Unavailable)
                .with_code(StartupCode::HResult(denied))),
        );
    }

    #[test]
    fn stable_runtime_must_meet_the_installer_minimum() {
        for version in ["132.0.0.0", "132.0.1.2", "158.0.4370.45"] {
            assert!(validate_runtime_probe(Ok(version)).is_ok());
        }
        for version in ["0.0.0.0", "131.9999.9999.9999"] {
            assert_eq!(
                validate_runtime_probe(Ok(version)),
                Err(StartupFailure::new(StartupStage::Runtime, StartupReason::OutdatedRuntime)),
            );
        }
        let minimum = MIN_WEBVIEW2_VERSION.map(|part| part.to_string()).join(".");
        assert!(include_str!("../../installer/hooks.nsh")
            .contains(&format!("!define NF_MIN_ENGINE \"{minimum}\"")));
    }

    #[test]
    fn preview_or_malformed_version_is_not_an_installed_stable_runtime() {
        for version in [
            "", "158", "158.0.0", "158.0.0.0.1", "158.0.0.0 beta",
            "158.0.0.0\0", " 158.0.0.0", "158.-1.0.0", "4294967296.0.0.0",
        ] {
            assert_eq!(
                validate_runtime_probe(Ok(version)),
                Err(StartupFailure::new(StartupStage::Runtime, StartupReason::Unverified)),
            );
        }
    }
}
