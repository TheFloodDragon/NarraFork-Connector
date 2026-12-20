//! Authenticate the caller of a write activation. A correct AUMID is not caller authentication.
//! Failure to obtain local RPC/process evidence is a denial, never a fallback to trusting args.
use std::{
    ffi::{OsString, c_void},
    fs,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr::null_mut,
};
use windows::core::GUID;
use windows_sys::Win32::System::{
    SystemInformation::GetSystemWindowsDirectoryW,
    Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
};

// RPC_CALL_ATTRIBUTES_V2_W from rpcasync.h. A narrow ABI declaration avoids enabling the
// entire RPC bindings surface for a single native-only check. No pointer field is dereferenced.
#[repr(C)]
struct CallAttributes {
    version: u32,
    flags: u32,
    server_name_len: u32,
    server_name: *mut u16,
    client_name_len: u32,
    client_name: *mut u16,
    authentication_level: u32,
    authentication_service: u32,
    null_session: i32,
    kernel_mode_caller: i32,
    protocol: u32,
    local: i32,
    client_pid: *mut c_void,
    call_status: u32,
    call_type: i32,
    local_address: *mut c_void,
    op_num: u16,
    interface_id: GUID,
}
#[link(name = "rpcrt4")]
unsafe extern "system" {
    fn RpcServerInqCallAttributesW(binding: *mut c_void, attributes: *mut c_void) -> i32;
}

fn call_pid(attributes: &CallAttributes) -> Option<u32> {
    // RPC_PROTSEQ_LRPC, rcclLocal, RPC_CALL_STATUS_IN_PROGRESS, rctNormal.
    if attributes.protocol != 3
        || attributes.local != 1
        || attributes.call_status != 1
        || attributes.call_type != 1
        || attributes.null_session != 0
        || attributes.kernel_mode_caller != 0
    {
        return None;
    }
    u32::try_from(attributes.client_pid as usize)
        .ok()
        .filter(|pid| *pid != 0)
}
fn system_image(image: &str, windows: &str) -> bool {
    // Only installed Windows notification/shell components, never an executable basename,
    // user-supplied environment variable, command line, registry registration or package name.
    const IMAGES: &[&str] = &[
        "System32\\svchost.exe",
        "System32\\RuntimeBroker.exe",
        "explorer.exe",
        "System32\\ShellHost.exe",
        "SystemApps\\ShellExperienceHost_cw5n1h2txyewy\\ShellExperienceHost.exe",
        "SystemApps\\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\\StartMenuExperienceHost.exe",
        "SystemApps\\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\\ShellHost.exe",
    ];
    let windows = windows.trim_end_matches('\\');
    !windows.is_empty()
        && IMAGES
            .iter()
            .any(|relative| image.eq_ignore_ascii_case(&format!("{windows}\\{relative}")))
}

pub(super) fn trusted_notification_process() -> bool {
    // Query the *current* RPC call; never accept a caller PID supplied in the toast payload.
    let mut attributes: CallAttributes = unsafe { std::mem::zeroed() };
    attributes.version = 2;
    attributes.flags = 0x10 | 0x20; // RPC_QUERY_CLIENT_PID | RPC_QUERY_IS_CLIENT_LOCAL
    if unsafe { RpcServerInqCallAttributesW(null_mut(), (&raw mut attributes).cast()) } != 0 {
        return false;
    }
    let Some(pid) = call_pid(&attributes) else {
        return false;
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut image = [0u16; 32768];
    let mut length = image.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_WIN32,
            image.as_mut_ptr(),
            &mut length,
        )
    } == 0
        || length == 0
        || length as usize >= image.len()
    {
        return false;
    }
    let image = PathBuf::from(OsString::from_wide(&image[..length as usize]));
    let mut root = [0u16; 32768];
    let length =
        unsafe { GetSystemWindowsDirectoryW(root.as_mut_ptr(), root.len() as u32) } as usize;
    if length == 0 || length >= root.len() {
        return false;
    }
    let root = PathBuf::from(OsString::from_wide(&root[..length]));
    match (fs::canonicalize(image), fs::canonicalize(root)) {
        (Ok(image), Ok(root)) => system_image(&image.to_string_lossy(), &root.to_string_lossy()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rpc_v2_layout_and_missing_call_fail_closed() {
        assert_eq!(
            std::mem::size_of::<CallAttributes>(),
            if std::mem::size_of::<usize>() == 8 {
                112
            } else {
                84
            }
        );
        assert!(!trusted_notification_process());
        let mut a: CallAttributes = unsafe { std::mem::zeroed() };
        assert!(call_pid(&a).is_none());
        a.protocol = 3;
        a.local = 1;
        a.call_status = 1;
        a.call_type = 1;
        a.client_pid = 42usize as *mut c_void;
        assert_eq!(call_pid(&a), Some(42));
        a.call_status = 2;
        assert!(call_pid(&a).is_none());
        a.call_status = 1;
        a.local = 2;
        assert!(call_pid(&a).is_none());
        a.local = 1;
        a.null_session = 1;
        assert!(call_pid(&a).is_none());
    }
    #[test]
    fn executable_name_or_windows_path_prefix_is_not_caller_proof() {
        let root = r"\\?\C:\Windows";
        assert!(system_image(r"\\?\C:\Windows\System32\svchost.exe", root));
        assert!(system_image(
            r"\\?\c:\windows\system32\RUNTIMEBROKER.EXE",
            root
        ));
        for bad in [
            r"C:\Users\alice\svchost.exe",
            r"\\?\C:\Windows.evil\System32\svchost.exe",
            r"\\?\C:\Windows\Temp\explorer.exe",
            r"\\?\C:\Windows\System32\rundll32.exe",
            r"\\?\C:\Windows\System32\svchost.exe.evil",
            r"\\?\C:\Windows\System32\..\Temp\svchost.exe",
        ] {
            assert!(!system_image(bad, root), "{bad}");
        }
        assert!(!system_image("explorer.exe", ""));
    }
}
