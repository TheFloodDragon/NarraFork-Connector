//! The NSIS registration and this process must refer to the same installed binary.
use super::{AUMID, CLASS_TEXT, CLSID, denied, elevated};
use std::{
    ffi::OsString,
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, PROPERTYKEY};
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_AppUserModel_ToastActivatorCLSID,
};
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::*;
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

#[cfg(not(feature = "standalone"))]
const APP_KEY: &str = r"Software\Classes\AppUserModelId\app.narrafork.connector";
#[cfg(feature = "standalone")]
const APP_KEY: &str = r"Software\Classes\AppUserModelId\app.narrafork.connector.standalone";
#[cfg(not(feature = "standalone"))]
const SERVER_KEY: &str =
    r"Software\Classes\CLSID\{6DAFD726-F00D-4025-8A44-C4D8C5FD7449}\LocalServer32";
#[cfg(feature = "standalone")]
const SERVER_KEY: &str =
    r"Software\Classes\CLSID\{F8026E70-84F0-48C7-B5B8-01AE5E6F0C05}\LocalServer32";
#[cfg(not(feature = "standalone"))]
const SHORTCUT_NAME: &str = "NarraFork Connector.lnk";
#[cfg(feature = "standalone")]
const SHORTCUT_NAME: &str = "NarraFork Connector Standalone.lnk";

fn read_reg(key: &str, value: PCWSTR) -> io::Result<OsString> {
    let key = HSTRING::from(key);
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let mut size = 0;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            value,
            flags,
            None,
            None,
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS || !(2..=65536).contains(&size) || size % 2 != 0 {
        return Err(denied());
    }
    let mut buf = vec![0u16; (size / 2) as usize];
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            value,
            flags,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS || size < 2 || size % 2 != 0 || size as usize > buf.len() * 2 {
        return Err(denied());
    }
    let buf = &buf[..size as usize / 2];
    if buf.last() != Some(&0) || buf[..buf.len() - 1].contains(&0) {
        return Err(denied());
    }
    Ok(OsString::from_wide(&buf[..buf.len() - 1]))
}

fn same_file(first: &Path, second: &Path) -> bool {
    if !first.is_absolute() || !second.is_absolute() {
        return false;
    }
    matches!((fs::canonicalize(first), fs::canonicalize(second)), (Ok(a), Ok(b)) if a == b)
}

pub(super) fn registered_exe() -> io::Result<PathBuf> {
    // User-writable registration must never become a privileged file operation.
    if elevated() != Some(false) {
        return Err(denied());
    }
    let exe = read_reg(SERVER_KEY, w!("ServerExecutable"))?;
    let canonical = std::env::current_exe()?;
    if !same_file(Path::new(&exe), &canonical) {
        return Err(denied());
    }
    let mut cmd = OsString::from("\"");
    cmd.push(&exe);
    cmd.push("\" --nf-toast-com");
    if read_reg(SERVER_KEY, PCWSTR::null())? != cmd
        || read_reg(APP_KEY, w!("CustomActivator"))? != CLASS_TEXT
    {
        return Err(denied());
    }
    Ok(canonical)
}

struct TaskString(PWSTR);
impl Drop for TaskString {
    fn drop(&mut self) {
        unsafe {
            CoTaskMemFree(Some(self.0.0.cast()));
        }
    }
}
fn prop(store: &IPropertyStore, key: &PROPERTYKEY) -> io::Result<PROPVARIANT> {
    // windows-rs clears the returned PROPVARIANT on Drop.
    unsafe { store.GetValue(key) }.map_err(|_| denied())
}

fn shortcut_file() -> io::Result<PathBuf> {
    let file = PathBuf::from(read_reg(APP_KEY, w!("StartMenuShortcut"))?);
    let root = TaskString(
        unsafe { SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None) }
            .map_err(|_| denied())?,
    );
    if root.0.is_null() {
        return Err(denied());
    }
    let root = PathBuf::from(OsString::from_wide(unsafe { root.0.as_wide() }));
    if file.file_name() != Some(std::ffi::OsStr::new(SHORTCUT_NAME))
        || !file.is_absolute()
        || !fs::canonicalize(&file)?.starts_with(fs::canonicalize(&root)?)
    {
        return Err(denied());
    }
    Ok(file)
}

fn check_shortcut(path: &Path, exe: &Path, install: bool) -> io::Result<()> {
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|_| denied())?;
    let file: IPersistFile = link.cast().map_err(|_| denied())?;
    let name = HSTRING::from(path.as_os_str());
    unsafe { file.Load(&name, if install { STGM_READWRITE } else { STGM_READ }) }
        .map_err(|_| denied())?;
    let mut target = vec![0; 32768];
    let mut args = [0; 2];
    unsafe { link.GetPath(&mut target, null_mut(), SLGP_RAWPATH.0 as u32) }
        .map_err(|_| denied())?;
    unsafe { link.GetArguments(&mut args) }.map_err(|_| denied())?;
    let end = target.iter().position(|v| *v == 0).ok_or_else(denied)?;
    if args[0] != 0 || !same_file(Path::new(&OsString::from_wide(&target[..end])), exe) {
        return Err(denied());
    }
    let store: IPropertyStore = link.cast().map_err(|_| denied())?;
    let id = prop(&store, &PKEY_AppUserModel_ID)?;
    let text = TaskString(unsafe { PropVariantToStringAlloc(&id) }.map_err(|_| denied())?);
    if text.0.is_null()
        || !unsafe { text.0.as_wide() }
            .iter()
            .copied()
            .eq(AUMID.encode_utf16())
    {
        return Err(denied());
    }
    if install {
        let val = unsafe { InitPropVariantFromCLSID(&CLSID) }.map_err(|_| denied())?;
        unsafe {
            store
                .SetValue(&PKEY_AppUserModel_ToastActivatorCLSID, &val)
                .and_then(|_| store.Commit())
                .and_then(|_| file.Save(&name, true))
        }
        .map_err(|_| denied())?;
    } else {
        let id = prop(&store, &PKEY_AppUserModel_ToastActivatorCLSID)?;
        if unsafe { PropVariantToGUID(&id) }.map_err(|_| denied())? != CLSID {
            return Err(denied());
        }
    }
    Ok(())
}

pub(super) fn verify(install: bool) -> io::Result<()> {
    let exe = registered_exe()?;
    let link = shortcut_file()?;
    if install {
        check_shortcut(&link, &exe, true)?;
    }
    check_shortcut(&link, &exe, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_shortcut_persists_and_reloads_exact_activator_and_target() {
        let _rt = super::super::RtApartment::enter().unwrap();
        let exe = std::env::current_exe().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "nf-toast-link-{:?}",
            unsafe { CoCreateGuid() }.unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_file(self.0.join("synthetic.lnk"));
                let _ = fs::remove_dir(&self.0);
            }
        }
        let fixture = Fixture(dir);
        let path = fixture.0.join("synthetic.lnk");
        {
            let link: IShellLinkW =
                unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
            unsafe { link.SetPath(&HSTRING::from(exe.as_os_str())) }.unwrap();
            let store: IPropertyStore = link.cast().unwrap();
            let value = PROPVARIANT::from(AUMID);
            unsafe {
                store.SetValue(&PKEY_AppUserModel_ID, &value).unwrap();
                store.Commit().unwrap();
            }
            let file: IPersistFile = link.cast().unwrap();
            unsafe { file.Save(&HSTRING::from(path.as_os_str()), true) }.unwrap();
        }
        assert!(check_shortcut(&path, &exe, false).is_err());
        check_shortcut(&path, &exe, true).unwrap();
        check_shortcut(&path, &exe, false).unwrap();
        assert!(check_shortcut(&path, &fixture.0.join("not-our-exe"), false).is_err());
    }
}
