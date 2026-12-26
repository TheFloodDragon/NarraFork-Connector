//! Native download ABI. File descriptors and capability URLs never pass through management JSON.
#![deny(unsafe_op_in_unsafe_fn)]
use crate::{ffi, render};
use std::{
    ffi::{c_char, CString},
    panic::{catch_unwind, AssertUnwindSafe},
    ptr, slice, str,
};

unsafe fn input<'a>(data: *const u8, len: usize, max: usize) -> Option<&'a str> {
    if data.is_null() || len == 0 || len > max || data.addr().checked_add(len).is_none() {
        return None;
    }
    // The trusted host guarantees a readable allocation for this synchronous call.
    str::from_utf8(unsafe { slice::from_raw_parts(data, len) }).ok()
}
fn reply(value: String) -> *mut c_char {
    CString::new(value).map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// Each immutable input range must remain valid through this call. `fd` is a host-owned,
/// empty, regular, unlinked private staging file. The core duplicates it; ownership stays
/// with the caller. No network request starts unless consent is exactly one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_download_start(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    profile: *const u8,
    profile_len: usize,
    target: *const u8,
    target_len: usize,
    fd: i32,
    limit: u64,
    consent: u8,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        if consent != 1 {
            return None;
        }
        let engine = ffi::lookup(handle)?;
        let id = unsafe { input(id, id_len, 32) }?;
        let profile = unsafe { input(profile, profile_len, 41) }?;
        let target = unsafe { input(target, target_len, 8192) }?;
        #[cfg(unix)]
        {
            let file = crate::downloads::scratch_file(fd).ok()?;
            engine
                .start_download(id, epoch, profile, target, file, limit)
                .ok()
        }
        #[cfg(not(unix))]
        {
            let _ = (engine, id, epoch, profile, target, fd, limit);
            None
        }
    }))
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// A redacted snapshot only; use nf_free for the returned allocation.
#[unsafe(no_mangle)]
pub extern "C" fn nf_download_status(handle: u64, job: u64) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        let result = ffi::lookup(handle)
            .ok_or_else(|| "closed".to_owned())
            .and_then(|engine| engine.download_snapshot(job))
            .and_then(|snapshot| {
                serde_json::to_value(snapshot).map_err(|_| "downloadUnavailable".into())
            });
        reply(render(result))
    }))
    .unwrap_or(ptr::null_mut())
}
#[unsafe(no_mangle)]
pub extern "C" fn nf_download_cancel(handle: u64, job: u64) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        ffi::lookup(handle).is_some_and(|engine| engine.cancel_download(job).is_ok())
    }))
    .map_or(-1, |ok| if ok { 0 } else { -1 })
}
#[unsafe(no_mangle)]
pub extern "C" fn nf_download_release(handle: u64, job: u64) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        ffi::lookup(handle).is_some_and(|engine| engine.release_download(job).is_ok())
    }))
    .map_or(-1, |ok| if ok { 0 } else { -1 })
}
/// Report successful publication only after the host's save operation has completed.
#[unsafe(no_mangle)]
pub extern "C" fn nf_download_commit(handle: u64, job: u64) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        ffi::lookup(handle).is_some_and(|engine| engine.commit_download(job).is_ok())
    }))
    .map_or(-1, |ok| if ok { 0 } else { -1 })
}

unsafe fn optional_bytes<'a>(data: *const u8, len: usize, max: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if data.is_null() || len > max || data.addr().checked_add(len).is_none() {
        return None;
    }
    Some(unsafe { slice::from_raw_parts(data, len) })
}

/// # Safety
/// Input ranges are immutable and readable for this call. Returned safe metadata uses nf_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_export_methods(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    profile: *const u8,
    profile_len: usize,
    consent: u8,
) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        let result = (|| {
            if consent != 1 {
                return Err("exportConsentRequired".into());
            }
            let engine = ffi::lookup(handle).ok_or("closed")?;
            let id = unsafe { input(id, id_len, 32) }.ok_or("invalidServerId")?;
            let profile = unsafe { input(profile, profile_len, 32) }.ok_or("invalidProfile")?;
            engine.export_methods(id, epoch, profile)
        })();
        reply(render(result))
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// As nf_download_start, with borrowed native form secrets. No credential or capability is
/// serialized to management JSON. The host wipes its inputs on every return path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_export_download(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    profile: *const u8,
    profile_len: usize,
    selection: u8,
    method: u8,
    password: *const u8,
    password_len: usize,
    code: *const u8,
    code_len: usize,
    passphrase: *const u8,
    passphrase_len: usize,
    fd: i32,
    limit: u64,
    consent: u8,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        if consent != 1 {
            return None;
        }
        let engine = ffi::lookup(handle)?;
        let id = unsafe { input(id, id_len, 32) }?;
        let profile = unsafe { input(profile, profile_len, 32) }?;
        let password = unsafe { optional_bytes(password, password_len, 4096) }?;
        let code = unsafe { optional_bytes(code, code_len, 128) }?;
        let passphrase = unsafe { optional_bytes(passphrase, passphrase_len, 4096) }?;
        #[cfg(unix)]
        {
            let file = crate::downloads::scratch_file(fd).ok()?;
            engine
                .start_export_download(
                    id, epoch, profile, selection, method, password, code, passphrase, file, limit,
                )
                .ok()
        }
        #[cfg(not(unix))]
        {
            let _ = (
                engine, id, epoch, profile, selection, method, password, code, passphrase, fd,
                limit,
            );
            None
        }
    }))
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// # Safety
/// As nf_download_start. The share handle is a current online reader handle, not a share ID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_reader_share_download(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    profile: *const u8,
    profile_len: usize,
    narrator: *const u8,
    narrator_len: usize,
    share_handle: u64,
    fd: i32,
    limit: u64,
    consent: u8,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        if consent != 1 {
            return None;
        }
        let engine = ffi::lookup(handle)?;
        let id = unsafe { input(id, id_len, 32) }?;
        let profile = unsafe { input(profile, profile_len, 32) }?;
        let narrator = unsafe { input(narrator, narrator_len, 128) }?;
        #[cfg(unix)]
        {
            let file = crate::downloads::scratch_file(fd).ok()?;
            engine
                .start_reader_share_download(
                    id,
                    epoch,
                    profile,
                    narrator,
                    share_handle,
                    file,
                    limit,
                )
                .ok()
        }
        #[cfg(not(unix))]
        {
            let _ = (
                engine,
                id,
                epoch,
                profile,
                narrator,
                share_handle,
                fd,
                limit,
            );
            None
        }
    }))
    .ok()
    .flatten()
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_handles_and_invalid_inputs_never_start_transfers() {
        assert_eq!(
            unsafe {
                nf_download_start(
                    0,
                    ptr::null(),
                    0,
                    1,
                    ptr::null(),
                    0,
                    ptr::null(),
                    0,
                    -1,
                    1024,
                    1,
                )
            },
            0
        );
        assert_eq!(nf_download_cancel(0, 1), -1);
        assert_eq!(nf_download_release(0, 1), -1);
        assert_eq!(nf_download_commit(0, 1), -1);
        let result = nf_download_status(0, 1);
        assert!(!result.is_null());
        unsafe {
            assert!(std::ffi::CStr::from_ptr(result)
                .to_str()
                .unwrap()
                .contains("closed"));
            ffi::nf_free(result);
        }
    }
}
