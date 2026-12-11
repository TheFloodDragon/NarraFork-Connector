//! C callers own their input memory. UI replies contain no native pointers or secrets.
use crate::{fail, Engine, MAX_REQUEST};
use std::{
    collections::HashMap,
    ffi::{c_char, CString},
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    ptr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
};

static HANDLES: OnceLock<Mutex<HashMap<u64, Arc<Engine>>>> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);
fn handles() -> &'static Mutex<HashMap<u64, Arc<Engine>>> {
    HANDLES.get_or_init(Mutex::default)
}
pub(crate) fn lookup(id: u64) -> Option<Arc<Engine>> {
    handles().lock().ok()?.get(&id).cloned()
}

/// The caller guarantees a valid pointer through the first NUL or limit+1 bytes.
unsafe fn bounded<'a>(p: *const c_char, max: usize) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    for n in 0..=max {
        if unsafe { *p.add(n) } == 0 {
            return std::str::from_utf8(unsafe { std::slice::from_raw_parts(p.cast(), n) }).ok();
        }
    }
    None
}
fn alloc(s: String) -> *mut c_char {
    CString::new(s).map_or(ptr::null_mut(), CString::into_raw)
}

#[no_mangle]
pub unsafe extern "C" fn nf_open(dir: *const c_char) -> u64 {
    unsafe { nf_open_with_proxy_key(dir, ptr::null(), 0) }
}

#[no_mangle]
pub unsafe extern "C" fn nf_open_with_proxy_key(
    dir: *const c_char,
    key: *const u8,
    key_len: usize,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        let raw = unsafe { bounded(dir, 4096) }?;
        let path = Path::new(raw);
        if !path.is_absolute() {
            return None;
        }
        let key = match (key.is_null(), key_len) {
            (true, 0) => None,
            (false, 32) => Some(unsafe { &*key.cast::<[u8; 32]>() }),
            _ => return None,
        };
        let engine = Arc::new(Engine::open_with_proxy_key(path, key).ok()?);
        let mut set = handles().lock().ok()?;
        if set.len() >= 32 {
            return None;
        }
        let id = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |i| i.checked_add(1))
            .ok()?;
        set.insert(id, engine);
        Some(id)
    }))
    .ok()
    .flatten()
    .unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn nf_proxy_credentials(id: u64, out: *mut u8, capacity: usize) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let engine = lookup(id).ok_or(())?;
        let Some(credentials) = engine.active_proxy_credentials().map_err(|_| ())? else {
            return Ok(0);
        };
        let bytes = crate::proxy_settings::pack_credentials(credentials);
        if out.is_null() || capacity < bytes.len() {
            return Err(());
        }
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
        Ok(bytes.len() as i32)
    }))
    .unwrap_or(Err(()))
    .unwrap_or(-1)
}
unsafe fn invoke(id: u64, p: *const c_char, native: bool) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(engine) = lookup(id) else {
            return alloc(fail("closed"));
        };
        let Some(text) = (unsafe { bounded(p, MAX_REQUEST) }) else {
            return alloc(fail("invalidRequest"));
        };
        alloc(if native {
            engine.call_native(text)
        } else {
            engine.call(text)
        })
    }))
    .unwrap_or_else(|_| alloc(fail("internal")))
}
#[no_mangle]
pub unsafe extern "C" fn nf_call(id: u64, p: *const c_char) -> *mut c_char {
    unsafe { invoke(id, p, false) }
}
#[no_mangle]
pub unsafe extern "C" fn nf_call_native(id: u64, p: *const c_char) -> *mut c_char {
    unsafe { invoke(id, p, true) }
}
#[no_mangle]
pub unsafe extern "C" fn nf_free(p: *mut c_char) {
    if !p.is_null() {
        drop(unsafe { CString::from_raw(p) });
    }
}
#[no_mangle]
pub extern "C" fn nf_close(id: u64) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let engine = handles()
            .lock()
            .ok()
            .and_then(|mut handles| handles.remove(&id));
        if let Some(engine) = engine {
            engine.shutdown();
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    #[test]
    fn handles_are_revocable_and_inputs_are_bounded() {
        unsafe {
            let dir = tempfile::tempdir().unwrap();
            let path = CString::new(dir.path().to_str().unwrap()).unwrap();
            let h = nf_open(path.as_ptr());
            assert_ne!(h, 0);
            let req = c"{\"op\":\"list\"}";
            let read = |p: *mut c_char| {
                assert!(!p.is_null());
                let result = CStr::from_ptr(p).to_str().unwrap().to_owned();
                nf_free(p);
                result
            };
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&read(nf_call(h, req.as_ptr()))).unwrap()
                    ["data"],
                serde_json::json!([])
            );
            assert!(read(nf_call(h, ptr::null())).contains("invalidRequest"));
            let large = vec![b'x'; MAX_REQUEST + 1];
            assert!(read(nf_call(h, large.as_ptr().cast())).contains("invalidRequest"));
            nf_close(h);
            nf_close(h);
            assert!(read(nf_call(h, req.as_ptr())).contains("closed"));
            nf_free(ptr::null_mut());
        }
    }
}
