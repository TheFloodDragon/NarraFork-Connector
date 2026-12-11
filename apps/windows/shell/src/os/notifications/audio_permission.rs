//! A silent toast + WinMM must also honor Windows' saved "play notification sounds"
//! switches. Treat a missing user override as the OS default; other read errors are not consent.
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    },
    core::{PCWSTR, w},
};

const SETTINGS: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings");
#[cfg(not(feature = "standalone"))]
const APP: PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\app.narrafork.connector");
#[cfg(feature = "standalone")]
const APP: PCWSTR = w!(
    r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\app.narrafork.connector.standalone"
);

fn missing(code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND
}
fn dword(key: PCWSTR, name: PCWSTR) -> Result<Option<u32>, ()> {
    let (mut value, mut len) = (0u32, 4u32);
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut len),
        )
    };
    if missing(rc) {
        Ok(None)
    } else if rc == ERROR_SUCCESS && len == 4 {
        Ok(Some(value))
    } else {
        Err(())
    }
}

fn has_sound_file() -> bool {
    // Query metadata only. Never follow, open or expose the OS-provided sound path.
    // REG_NONE or an empty REG_SZ is a per-app sound veto. Unknown formats are silent.
    let (mut value_type, mut len) = (REG_VALUE_TYPE::default(), 0u32);
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            APP,
            w!("SoundFile"),
            RRF_RT_ANY | RRF_NOEXPAND,
            Some(&mut value_type),
            None,
            Some(&mut len),
        )
    };
    missing(rc)
        || (rc == ERROR_SUCCESS && (value_type == REG_SZ || value_type == REG_EXPAND_SZ) && len > 2)
}

pub(super) fn user_allows_sound() -> bool {
    matches!(
        dword(SETTINGS, w!("NOC_GLOBAL_SETTING_ALLOW_NOTIFICATION_SOUND")),
        Ok(None | Some(1))
    ) && matches!(dword(APP, w!("AllowSound")), Ok(None | Some(1)))
        && has_sound_file()
}
