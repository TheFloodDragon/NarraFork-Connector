//! Trusted native entry points. Never dispatch credentials from a webview or JSON.
//! Secret inputs are borrowed; ownership and erasure of the original stay with the host.
#![deny(unsafe_op_in_unsafe_fn)]

use crate::{
    account::{PASSWORD_SOURCE, SESSION_SOURCE, WEB_SOURCE},
    ffi,
    registry::valid_id,
    Engine,
};
use serde_json::Value;
use std::{
    ops::Range,
    panic::{catch_unwind, AssertUnwindSafe},
    slice, str,
};
use zeroize::Zeroize;

const ID: usize = 32;
const USER: usize = 128;
const PASSWORD: usize = 4096;
const CODE: usize = 128;
const SESSION: usize = 16_384;
const KEY: usize = 32;
const MAX_EPOCH: u64 = (1 << 53) - 1;
const INVALID: i32 = -1;
const STALE: i32 = -2;
const UNAVAILABLE: i32 = -3;
const DENIED: i32 = -4;
const MISMATCH: i32 = -7;
const UNSUPPORTED: i32 = -8;

type Status<T> = Result<T, i32>;

fn text(value: &[u8], max: usize) -> bool {
    !value.is_empty() && value.len() <= max && str::from_utf8(value).is_ok()
}

fn valid_epoch(epoch: u64) -> bool {
    (1..=MAX_EPOCH).contains(&epoch)
}

fn boundary(f: impl FnOnce() -> Status<i32>) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(code) | Err(code)) => code,
        Err(_) => UNAVAILABLE,
    }
}

// Wipe partial writes on all exits, including unwinding between a copy and its final check.
fn copy_session(out: &mut [u8], produce: impl FnOnce(&mut [u8]) -> i32) -> i32 {
    if out.len() != SESSION {
        return INVALID;
    }
    struct Pending<'a> {
        out: &'a mut [u8],
        published: bool,
    }
    impl Drop for Pending<'_> {
        fn drop(&mut self) {
            if !self.published {
                self.out.zeroize();
            }
        }
    }
    out.zeroize();
    let mut pending = Pending {
        out,
        published: false,
    };
    let rc = produce(pending.out);
    if rc < 0 {
        return rc;
    }
    let n = rc as usize;
    if n == 0 || n > SESSION || !pending.out[..n].iter().all(u8::is_ascii_graphic) {
        return UNAVAILABLE;
    }
    pending.out[n..].zeroize();
    pending.published = true;
    rc
}

impl Engine {
    pub(crate) fn secret_scope(&self, id: &str, epoch: u64) -> Status<()> {
        if !valid_id(id) || !valid_epoch(epoch) {
            return Err(INVALID);
        }
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(STALE);
        }
        // server() returns an owned snapshot: no registry or handle-table lock crosses IO or bind.
        let server = self.server(id).map_err(|e| {
            if e == "unknownServer" {
                STALE
            } else {
                UNAVAILABLE
            }
        })?;
        if server.auth_epoch != epoch || !server.selected || server.cleanup.is_some() {
            return Err(STALE);
        }
        Ok(())
    }

    fn reserve_secret_scope(&self, id: &str, epoch: u64) -> Status<()> {
        self.secret_scope(id, epoch)?;
        self.reserve_native_login(id, epoch).map_err(|e| {
            if e == "identityModeConflict" {
                MISMATCH
            } else {
                STALE
            }
        })
    }

    /// Compatibility synchronous entry; queued native hosts must use authenticate_guarded.
    /// Consent here never opts the user into password storage.
    pub fn authenticate(
        &self,
        id: &str,
        epoch: u64,
        user: &[u8],
        pass: &[u8],
        consent: bool,
    ) -> i32 {
        self.authenticate_inner(id, epoch, user, pass, consent, None)
    }
    pub fn authenticate_guarded(
        &self,
        id: &str,
        epoch: u64,
        expected_fence: u64,
        user: &[u8],
        pass: &[u8],
        consent: bool,
    ) -> i32 {
        self.authenticate_inner(id, epoch, user, pass, consent, Some(expected_fence))
    }
    fn proof_fence(
        &self,
        id: &str,
        epoch: u64,
        background_restore: bool,
        expected: Option<u64>,
    ) -> Status<u64> {
        if expected.is_some_and(|fence| !valid_epoch(fence)) {
            return Err(INVALID);
        }
        self.secret_scope(id, epoch)?;
        self.account_manual_login_at(id, epoch, background_restore, expected)
            .map_err(|e| {
                if e == "stateUnavailable" {
                    UNAVAILABLE
                } else {
                    STALE
                }
            })
    }
    fn authenticate_inner(
        &self,
        id: &str,
        epoch: u64,
        user: &[u8],
        pass: &[u8],
        consent: bool,
        expected: Option<u64>,
    ) -> i32 {
        if !consent {
            return DENIED;
        }
        if !text(user, USER) || !text(pass, PASSWORD) {
            return INVALID;
        }
        let fence = match self.proof_fence(id, epoch, false, expected) {
            Ok(fence) => fence,
            Err(rc) => return rc,
        };
        if let Err(rc) = self.reserve_secret_scope(id, epoch) {
            return rc;
        }
        let rc = self
            .services
            .authenticate(id, epoch, user, pass, consent, |subject| {
                self.bind_credential_source(id, epoch, fence, subject, PASSWORD_SOURCE)
            });
        self.account_auth_result(id, epoch, fence, PASSWORD_SOURCE, rc)
    }

    pub fn mfa(&self, id: &str, epoch: u64, method: u8, code: &[u8], consent: bool) -> i32 {
        if !consent {
            return DENIED;
        }
        if !matches!(method, 1 | 2) {
            return UNSUPPORTED;
        }
        if !text(code, CODE) {
            return INVALID;
        }
        if let Err(rc) = self.secret_scope(id, epoch) {
            return rc;
        }
        let (source, fence) = match self.account_mfa_source(id, epoch) {
            Ok(provenance) => provenance,
            Err(_) => return STALE,
        };
        let rc = self
            .services
            .mfa(id, epoch, method, code, consent, |subject| {
                self.bind_credential_source(id, epoch, fence, subject, source)
            });
        self.account_auth_result(id, epoch, fence, source, rc)
    }

    /// Validate an existing session; never retry with a saved password here.
    pub fn restore(&self, id: &str, epoch: u64, token: &[u8], consent: bool) -> i32 {
        self.restore_inner(id, epoch, token, consent, None)
    }
    pub fn restore_guarded(
        &self,
        id: &str,
        epoch: u64,
        expected_fence: u64,
        token: &[u8],
        consent: bool,
    ) -> i32 {
        self.restore_inner(id, epoch, token, consent, Some(expected_fence))
    }
    fn restore_inner(
        &self,
        id: &str,
        epoch: u64,
        token: &[u8],
        consent: bool,
        expected: Option<u64>,
    ) -> i32 {
        if !consent {
            return DENIED;
        }
        if !text(token, SESSION) {
            return INVALID;
        }
        let fence = match self.proof_fence(id, epoch, true, expected) {
            Ok(fence) => fence,
            Err(rc) => return rc,
        };
        if let Err(rc) = self.reserve_secret_scope(id, epoch) {
            return rc;
        }
        let rc = self.services.restore(id, epoch, token, consent, |subject| {
            self.bind_credential_source(id, epoch, fence, subject, SESSION_SOURCE)
        });
        self.account_auth_result(id, epoch, fence, SESSION_SOURCE, rc)
    }

    /// A native adapter may submit only its own current, independent site partition.
    /// The token is an untrusted candidate until a fresh fixed same-mount /me succeeds.
    pub fn webview_session(
        &self,
        id: &str,
        epoch: u64,
        profile: &[u8],
        mount: &[u8],
        token: &[u8],
        consent: bool,
    ) -> i32 {
        self.webview_session_inner(id, epoch, profile, mount, token, consent, None)
    }
    pub fn webview_session_guarded(
        &self,
        id: &str,
        epoch: u64,
        expected_fence: u64,
        profile: &[u8],
        mount: &[u8],
        token: &[u8],
        consent: bool,
    ) -> i32 {
        self.webview_session_inner(
            id,
            epoch,
            profile,
            mount,
            token,
            consent,
            Some(expected_fence),
        )
    }
    fn webview_session_inner(
        &self,
        id: &str,
        epoch: u64,
        profile: &[u8],
        mount: &[u8],
        token: &[u8],
        consent: bool,
        expected: Option<u64>,
    ) -> i32 {
        if !consent {
            return DENIED;
        }
        if profile.len() != ID || !text(mount, 2048) || token.len() > SESSION {
            return INVALID;
        }
        if let Err(rc) = self.secret_scope(id, epoch) {
            return rc;
        }
        let server = match self.server(id) {
            Ok(s) => s,
            Err(_) => return STALE,
        };
        if !server.web_enabled
            || profile != server.profile.as_bytes()
            || mount != server.url.as_bytes()
        {
            return STALE;
        }
        let fence = match self.proof_fence(id, epoch, false, expected) {
            Ok(fence) => fence,
            Err(rc) => return rc,
        };
        let rc = self
            .services
            .webview_session(id, epoch, token, true, |subject| {
                self.bind_credential_source(id, epoch, fence, subject, WEB_SOURCE)
            });
        // A rejected or restricted candidate never leaves an unrelated old proof advertised.
        if matches!(rc, INVALID | UNSUPPORTED) {
            let _ = self.services.cancel_auth(id, epoch);
        }
        self.account_auth_result(id, epoch, fence, WEB_SOURCE, rc)
    }

    pub fn cache_key(&self, id: &str, epoch: u64, key: &[u8], consent: bool) -> i32 {
        if !consent {
            return DENIED;
        }
        if key.len() != KEY {
            return INVALID;
        }
        if let Err(rc) = self.secret_scope(id, epoch) {
            return rc;
        }
        self.services.cache_key(id, epoch, key, consent)
    }

    pub fn session_copy(&self, id: &str, epoch: u64, out: &mut [u8], consent: bool) -> i32 {
        copy_session(out, |out| {
            if !consent {
                return DENIED;
            }
            if let Err(rc) = self.secret_scope(id, epoch) {
                return rc;
            }
            let rc = self.services.session_copy(id, epoch, out, consent);
            // The host must still check its epoch when committing to its own vault.
            if rc > 0 {
                if let Err(e) = self.secret_scope(id, epoch) {
                    return e;
                }
            }
            rc
        })
    }

    pub(crate) fn service_selected(&self, id: &str) -> Result<(), String> {
        let s = self.server(id)?;
        if !s.selected || s.cleanup.is_some() {
            return Err("notSelected".into());
        }
        self.services
            .select(id, &s.url, s.auth_epoch, s.user_id.as_deref())
    }

    pub(crate) fn service_disconnect(&self, id: &str, forget: bool) -> Result<(), String> {
        let s = self.server(id)?;
        self.services.disconnect(id, &s.url, forget)
    }

    fn service_scope_selected(&self, req: &Value) -> Result<(), String> {
        let id = req
            .get("serverId")
            .and_then(Value::as_str)
            .ok_or("invalidServerId")?;
        let s = self.server(id)?;
        if !s.selected || s.cleanup.is_some() {
            return Err("notSelected".into());
        }
        Ok(())
    }

    pub(crate) fn service_request(&self, req: &Value) -> Result<Value, String> {
        match req.get("op").and_then(Value::as_str) {
            Some(
                "reader.open" | "reader.preview" | "reader.view" | "reader.page" | "reader.recent"
                | "reader.forget",
            ) => {
                self.service_scope_selected(req)?;
                self.services.request(req)
            }
            // Release is allowed to narrow a scope during teardown. Status is a public projection.
            Some("reader.release" | "service.status") => self.services.request(req),
            Some("reader.clear") => {
                // Disconnected servers still own local reader data. Never treat a caller's ID as a path.
                let id = req
                    .get("serverId")
                    .and_then(Value::as_str)
                    .ok_or("invalidServerId")?;
                self.server(id)?;
                self.services.request(req)
            }
            _ => Err("unsupportedServiceOperation".into()),
        }
    }

    pub(crate) fn service_native(&self, req: &Value) -> Result<Value, String> {
        match req.get("op").and_then(Value::as_str) {
            Some("service.streaming" | "service.actions") => {
                self.service_scope_selected(req)?;
                self.services.native(req)
            }
            Some("service.notice" | "service.decide" | "service.decision") => {
                let deciding = req["op"] == "service.decision";
                let fields = req.as_object().ok_or("invalidRequest")?;
                if fields.keys().any(|k| {
                    !matches!(k.as_str(), "op" | "serverId" | "authEpoch" | "actionId")
                        && !(deciding && k == "verb")
                }) || (deciding && !matches!(req["verb"].as_str(), Some("approve" | "deny")))
                {
                    return Err("invalidRequestFields".into());
                }
                let id = req["serverId"]
                    .as_str()
                    .filter(|s| valid_id(s))
                    .ok_or("invalidServerId")?;
                let epoch = req["authEpoch"]
                    .as_u64()
                    .filter(|e| valid_epoch(*e))
                    .ok_or("invalidEpoch")?;
                if !req["actionId"].as_str().is_some_and(valid_id) {
                    return Err("invalidActionId".into());
                }
                let fallback = || {
                    if deciding {
                        serde_json::json!({"status":"unavailable","fallback":"inbox","retry":false})
                    } else {
                        serde_json::json!({"status":"unavailable","fallback":"inbox"})
                    }
                };
                let current =
                    || self.secret_scope(id, epoch).is_ok() && self.services.is_verified(id, epoch);
                if !current() {
                    return Ok(fallback());
                }
                // The service proves read access to the exact target, not just ownership of an OS notification.
                let result = self.services.native(req);
                Ok(if current() {
                    result.unwrap_or_else(|_| fallback())
                } else {
                    fallback()
                })
            }
            _ => Err("unsupportedNativeOperation".into()),
        }
    }

    pub(crate) fn service_reconcile(&self, req: &Value) -> Result<(), String> {
        self.services.reconcile(req)
    }

    pub(crate) fn trusted_scope(&self, req: &Value) -> Result<Value, String> {
        if req.get("op").and_then(Value::as_str) != Some("device.scope") {
            return Err("unsupportedNativeOperation".into());
        }
        let id = req
            .get("serverId")
            .and_then(Value::as_str)
            .ok_or("invalidServerId")?;
        let selected = req
            .get("selected")
            .and_then(Value::as_bool)
            .ok_or("invalidSelection")?;
        let s = self.server(id)?;
        if selected && (!s.selected || s.cleanup.is_some()) {
            return Err("notSelected".into());
        }
        // Services computes verified, authEpoch and userId from its own verified state.
        self.services.trusted_scope(req)
    }
}

// These checks catch malformed lengths, NULL and wrapping ranges, not whether memory is mapped.
fn span(ptr: *const u8, len: usize, min: usize, max: usize) -> Status<Range<usize>> {
    if ptr.is_null() || !(min..=max).contains(&len) {
        return Err(INVALID);
    }
    let start = ptr.addr();
    Ok(start..start.checked_add(len).ok_or(INVALID)?)
}

struct Input(*const u8, usize);
impl Input {
    /// The caller supplies a valid immutable allocation for the duration of the borrow.
    unsafe fn read(&self, min: usize, max: usize) -> Status<&[u8]> {
        span(self.0, self.1, min, max)?;
        // SAFETY: the external caller guarantees readability; size is checked at a maximum of 16 KiB.
        Ok(unsafe { slice::from_raw_parts(self.0, self.1) })
    }
}

struct Call {
    handle: u64,
    id: Input,
    epoch: u64,
    consent: u8,
}
impl Call {
    fn new(handle: u64, id: *const u8, len: usize, epoch: u64, consent: u8) -> Self {
        Self {
            handle,
            id: Input(id, len),
            epoch,
            consent,
        }
    }

    // All foreign references are scoped to this synchronous call; lookup only clones an Arc.
    unsafe fn run<T>(&self, op: impl FnOnce(&Engine, &str) -> Status<T>) -> Status<T> {
        if self.consent != 1 {
            return Err(DENIED);
        }
        if self.handle == 0 || !valid_epoch(self.epoch) {
            return Err(INVALID);
        }
        // SAFETY: the exported function forwards its input contract.
        let bytes = unsafe { self.id.read(ID, ID)? };
        let id = str::from_utf8(bytes)
            .ok()
            .filter(|v| valid_id(v))
            .ok_or(INVALID)?;
        let engine = ffi::lookup(self.handle).ok_or(STALE)?;
        op(&engine, id)
    }
}

/// # Safety
/// Each input pointer/count pair must be readable, initialized and immutable for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_authenticate(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    user: *const u8,
    user_len: usize,
    pass: *const u8,
    pass_len: usize,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: all three borrows are local to the synchronous native call.
    boundary(|| unsafe {
        call.run(|e, id| {
            Ok(e.authenticate(
                id,
                epoch,
                Input(user, user_len).read(1, USER)?,
                Input(pass, pass_len).read(1, PASSWORD)?,
                true,
            ))
        })
    })
}

/// # Safety
/// The id range follows `nf_authenticate`. Capture before queueing, never after a cancellation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_auth_fence(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
) -> u64 {
    let call = Call::new(handle, id, id_len, epoch, 1);
    // SAFETY: the only foreign borrow is the bounded synchronous id input.
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        call.run(|e, id| Ok(e.auth_fence(id, epoch)))
    })) {
        Ok(Ok(fence)) => fence,
        _ => 0,
    }
}

/// # Safety
/// All input ranges follow `nf_authenticate`; expected_fence was captured before native queueing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_authenticate_guarded(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    expected_fence: u64,
    user: *const u8,
    user_len: usize,
    pass: *const u8,
    pass_len: usize,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: bounded, immutable input borrows remain within the call.
    boundary(|| unsafe {
        call.run(|e, id| {
            Ok(e.authenticate_guarded(
                id,
                epoch,
                expected_fence,
                Input(user, user_len).read(1, USER)?,
                Input(pass, pass_len).read(1, PASSWORD)?,
                true,
            ))
        })
    })
}

/// # Safety
/// Both input ranges follow `nf_authenticate`; capture expected_fence before native queueing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_restore_guarded(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    expected_fence: u64,
    token: *const u8,
    token_len: usize,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: bounded, immutable input borrows remain within the call.
    boundary(|| unsafe {
        call.run(|e, id| {
            Ok(e.restore_guarded(
                id,
                epoch,
                expected_fence,
                Input(token, token_len).read(1, SESSION)?,
                true,
            ))
        })
    })
}

/// # Safety
/// All inputs follow `nf_webview_session`; expected_fence belongs to the captured document/token lease.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_webview_session_guarded(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    expected_fence: u64,
    profile: *const u8,
    profile_len: usize,
    mount: *const u8,
    mount_len: usize,
    token: *const u8,
    token_len: usize,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: only bounded immutable input ranges are borrowed for this synchronous call.
    boundary(|| unsafe {
        call.run(|e, id| {
            Ok(e.webview_session_guarded(
                id,
                epoch,
                expected_fence,
                Input(profile, profile_len).read(ID, ID)?,
                Input(mount, mount_len).read(1, 2048)?,
                Input(token, token_len).read(1, SESSION)?,
                true,
            ))
        })
    })
}

/// # Safety
/// Both input ranges must satisfy the input contract of `nf_authenticate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_mfa(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    method: u8,
    code: *const u8,
    code_len: usize,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: bounded, immutable, call-scoped borrows of caller input.
    boundary(|| unsafe {
        call.run(|e, id| {
            Ok(e.mfa(
                id,
                epoch,
                method,
                Input(code, code_len).read(1, CODE)?,
                true,
            ))
        })
    })
}

/// # Safety
/// Both input ranges must satisfy the input contract of `nf_authenticate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_restore(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    token: *const u8,
    token_len: usize,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: bounded, immutable, call-scoped borrows of caller input.
    boundary(|| unsafe {
        call.run(|e, id| Ok(e.restore(id, epoch, Input(token, token_len).read(1, SESSION)?, true)))
    })
}

/// # Safety
/// All input ranges obey `nf_authenticate`; profile is exactly 32 UTF-8 bytes and mount <=2048.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_webview_session(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    profile: *const u8,
    profile_len: usize,
    mount: *const u8,
    mount_len: usize,
    token: *const u8,
    token_len: usize,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: only bounded immutable input ranges are borrowed for this synchronous call.
    boundary(|| unsafe {
        call.run(|e, id| {
            Ok(e.webview_session(
                id,
                epoch,
                Input(profile, profile_len).read(ID, ID)?,
                Input(mount, mount_len).read(1, 2048)?,
                Input(token, token_len).read(1, SESSION)?,
                true,
            ))
        })
    })
}

/// # Safety
/// Inputs obey `nf_authenticate`. A null/zero token means the vault explicitly has no session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_startup_restore(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    attempt: u64,
    token: *const u8,
    token_len: usize,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, 1);
    // SAFETY: the empty-token case does not form a slice from a null pointer.
    boundary(|| unsafe {
        if !valid_epoch(attempt) {
            return Err(INVALID);
        }
        call.run(|e, id| {
            let input = Input(token, token_len);
            let token = if token_len == 0 {
                &[]
            } else {
                input.read(1, SESSION)?
            };
            Ok(e.startup_restore(id, epoch, attempt, token))
        })
    })
}

/// # Safety
/// All three input ranges obey `nf_authenticate`; an issued attempt is not permission to retain input.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_startup_authenticate(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    attempt: u64,
    user: *const u8,
    user_len: usize,
    pass: *const u8,
    pass_len: usize,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, 1);
    // SAFETY: all borrowed inputs remain bounded and local to this call.
    boundary(|| unsafe {
        if !valid_epoch(attempt) {
            return Err(INVALID);
        }
        call.run(|e, id| {
            Ok(e.startup_authenticate(
                id,
                epoch,
                attempt,
                Input(user, user_len).read(1, USER)?,
                Input(pass, pass_len).read(1, PASSWORD)?,
            ))
        })
    })
}

/// # Safety
/// The id range obeys `nf_authenticate`. Flags are exactly 0 or 1; only a native vault writes receipts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_credentials_saved(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    has_username: u8,
    has_password: u8,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: only the bounded id is borrowed; no secret is copied or serialized.
    boundary(|| unsafe {
        if has_username > 1 || has_password > 1 || has_username != has_password {
            return Err(INVALID);
        }
        call.run(|e, id| {
            Ok(e.credentials_saved(id, epoch, has_username == 1, has_password == 1, true))
        })
    })
}

/// # Safety
/// The id input obeys `nf_authenticate`. Cancellation only narrows an existing native scope.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_cancel_auth(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, 1);
    // SAFETY: the id borrow is bounded to this synchronous call.
    boundary(|| unsafe { call.run(|e, id| Ok(e.cancel_auth(id, epoch))) })
}

/// # Safety
/// Both inputs obey `nf_authenticate`; digest is exactly 32 raw SHA-256 bytes, not hex or JSON.
/// Returns 1 only after matching and retiring that exact restored session, 0 on a stale/non-match.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_retire_web_session(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    digest: *const u8,
    digest_len: usize,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, 1);
    // SAFETY: bounded immutable call-scoped borrows; this can only narrow existing authority.
    boundary(|| unsafe {
        call.run(|engine, id| {
            Ok(engine.retire_web_session(id, epoch, Input(digest, digest_len).read(32, 32)?))
        })
    })
}

/// # Safety
/// Both input ranges must satisfy the input contract of `nf_authenticate`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_cache_key(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    key: *const u8,
    key_len: usize,
    consent: u8,
) -> i32 {
    let call = Call::new(handle, id, id_len, epoch, consent);
    // SAFETY: bounded, immutable, call-scoped borrows; key bytes need not be UTF-8.
    boundary(|| unsafe {
        call.run(|e, id| Ok(e.cache_key(id, epoch, Input(key, key_len).read(KEY, KEY)?, true)))
    })
}

/// # Safety
/// `id` obeys the input contract; `out` must be an exclusively writable, separate allocation
/// range of exactly `SESSION` bytes. It need not be initialized. The caller wipes it after use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nf_session_copy(
    handle: u64,
    id: *const u8,
    id_len: usize,
    epoch: u64,
    out: *mut u8,
    cap: usize,
    consent: u8,
) -> i32 {
    boundary(|| {
        let dest = span(out, cap, SESSION, SESSION)?;
        if !id.is_null()
            && id_len != 0
            && id.addr() < dest.end
            && dest.start < id.addr().saturating_add(id_len)
        {
            return Err(INVALID);
        }
        // SAFETY: output is exclusive, present, bounded and disjoint from id. Initialize before
        // forming a Rust slice; even a closed handle or denied consent must not expose old bytes.
        unsafe { out.write_bytes(0, cap) };
        let call = Call::new(handle, id, id_len, epoch, consent);
        unsafe {
            call.run(|e, id| {
                Ok(e.session_copy(id, epoch, slice::from_raw_parts_mut(out, cap), true))
            })
        }
    })
}

/// Called by the application (not any document) after packaging the platform verifier's AAR.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_narrafork_connector_CoreBindings_initVerifier<'local>(
    mut env: jni::EnvUnowned<'local>,
    _receiver: jni::objects::JObject<'local>,
    context: jni::objects::JObject<'local>,
) -> jni::sys::jboolean {
    if env.as_raw().is_null() || context.as_raw().is_null() {
        return jni::sys::JNI_FALSE;
    }
    // with_env catches Rust panics. Do not log VM exceptions or enable any fallback verifier.
    match env
        .with_env(|env| -> jni::errors::Result<bool> {
            Ok(connector_service::init_android_verifier(env, context).is_ok())
        })
        .into_outcome()
    {
        jni::Outcome::Ok(true) => jni::sys::JNI_TRUE,
        _ => jni::sys::JNI_FALSE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::CString, mem::MaybeUninit, ptr};

    const NF: &[u8; ID] = b"0123456789abcdef0123456789abcdef";

    // A real revocable C handle, isolated app directory, no network or stored credentials.
    struct Host {
        h: u64,
        _dir: tempfile::TempDir,
    }
    impl Host {
        fn open() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = CString::new(dir.path().to_str().unwrap()).unwrap();
            let h = unsafe { ffi::nf_open(path.as_ptr()) };
            assert_ne!(h, 0);
            Self { h, _dir: dir }
        }
    }
    impl Drop for Host {
        fn drop(&mut self) {
            ffi::nf_close(self.h);
        }
    }

    #[test]
    fn cap_checks_precede_slicing_and_count_bytes_not_characters() {
        assert!(!text(b"", USER));
        assert!(text(&[b'x'; USER], USER));
        assert!(!text(&[b'x'; USER + 1], USER));
        assert!(!text(&[0xff], CODE));
        assert!(!text("\u{e9}".as_bytes(), 1));
        assert!(text("\u{e9}".as_bytes(), 2));
        assert!(valid_epoch(1) && valid_epoch(MAX_EPOCH));
        assert!(!valid_epoch(0) && !valid_epoch(MAX_EPOCH + 1));
        assert!(span(ptr::null(), 1, 1, USER).is_err());
        assert!(span(NF.as_ptr(), usize::MAX, 1, USER).is_err());
        assert!(span(ptr::without_provenance(usize::MAX - 2), 3, 1, USER).is_err());
    }

    #[test]
    fn consent_is_exactly_one_and_not_equivalent_to_any_nonzero_byte() {
        let id = NF.as_ptr();
        let p = b"synthetic";
        let key = [0xff; KEY];
        let mut out = vec![0x99; SESSION];
        for flag in [0, 2, 255] {
            unsafe {
                assert_eq!(
                    nf_authenticate(1, id, ID, 1, p.as_ptr(), p.len(), p.as_ptr(), p.len(), flag),
                    DENIED
                );
                assert_eq!(nf_mfa(1, id, ID, 1, 1, p.as_ptr(), p.len(), flag), DENIED);
                assert_eq!(nf_restore(1, id, ID, 1, p.as_ptr(), p.len(), flag), DENIED);
                assert_eq!(
                    nf_cache_key(1, id, ID, 1, key.as_ptr(), key.len(), flag),
                    DENIED
                );
                out.fill(0x99);
                assert_eq!(
                    nf_session_copy(1, id, ID, 1, out.as_mut_ptr(), SESSION, flag),
                    DENIED
                );
                assert!(out.iter().all(|&b| b == 0));
            }
        }
    }

    #[test]
    fn copying_is_all_or_nothing_on_rejection_panic_or_bad_producer() {
        let mut out = vec![0xbc; SESSION];
        for rc in [0, SESSION as i32 + 1, STALE] {
            let actual = copy_session(&mut out, |buf| {
                buf[..4].copy_from_slice(b"test");
                rc
            });
            assert_eq!(actual, if rc < 0 { rc } else { UNAVAILABLE });
            assert!(out.iter().all(|&b| b == 0));
        }
        // A positive status alone cannot publish unwritten bytes.
        assert_eq!(copy_session(&mut out, |_| 1), UNAVAILABLE);
        assert_eq!(
            boundary(|| Ok(copy_session(&mut out, |buf| {
                buf[0] = b'x';
                panic!("synthetic copy interruption")
            }))),
            UNAVAILABLE
        );
        assert!(out.iter().all(|&b| b == 0));
        assert_eq!(
            copy_session(&mut out, |buf| {
                buf.fill(b'z');
                buf[..2].copy_from_slice(b"nf");
                2
            }),
            2
        );
        assert_eq!(&out[..2], b"nf");
        assert!(out[2..].iter().all(|&b| b == 0));
    }

    #[test]
    fn ffi_rejects_wrong_capacity_and_aliases_without_writing_them() {
        unsafe {
            let mut out = vec![0x77; SESSION];
            let p = out.as_mut_ptr();
            assert_eq!(
                nf_session_copy(0, NF.as_ptr(), ID, 1, p, SESSION - 1, 1),
                INVALID
            );
            assert_eq!(
                nf_session_copy(0, NF.as_ptr(), ID, 1, ptr::null_mut(), SESSION, 1),
                INVALID
            );
            assert_eq!(
                nf_session_copy(0, p.cast_const(), ID, 1, p, SESSION, 1),
                INVALID
            );
            assert_eq!(
                nf_session_copy(0, p.add(SESSION - ID), ID, 1, p, SESSION, 1),
                INVALID
            );
            assert!(out.iter().all(|&b| b == 0x77));
            // A native caller can provide an uninitialized buffer: Rust initializes before borrowing.
            let mut raw = [MaybeUninit::<u8>::uninit(); SESSION];
            assert_eq!(
                nf_session_copy(0, NF.as_ptr(), ID, 1, raw.as_mut_ptr().cast(), SESSION, 1),
                INVALID
            );
            assert!(raw.iter().all(|b| b.assume_init() == 0));
        }
    }

    #[test]
    fn live_handle_rejects_malformed_input_without_selecting_or_sending() {
        unsafe {
            let host = Host::open();
            let (h, id, p, k) = (host.h, NF.as_ptr(), b"synthetic", [0xff; KEY]);
            let alpha = [b'X'; ID];
            let broken = [0xff];
            let over = [b'x'; PASSWORD + 1];
            assert_eq!(
                nf_authenticate(
                    h,
                    ptr::null(),
                    ID,
                    1,
                    p.as_ptr(),
                    p.len(),
                    p.as_ptr(),
                    p.len(),
                    1
                ),
                INVALID
            );
            assert_eq!(
                nf_authenticate(
                    h,
                    alpha.as_ptr(),
                    ID,
                    1,
                    p.as_ptr(),
                    p.len(),
                    p.as_ptr(),
                    p.len(),
                    1
                ),
                INVALID
            );
            assert_eq!(
                nf_authenticate(
                    h,
                    id,
                    ID,
                    1,
                    p.as_ptr(),
                    p.len(),
                    over.as_ptr(),
                    over.len(),
                    1
                ),
                INVALID
            );
            assert_eq!(
                nf_authenticate(h, id, ID, 1, broken.as_ptr(), 1, p.as_ptr(), p.len(), 1),
                INVALID
            );
            assert_eq!(nf_mfa(h, id, ID, 1, 3, p.as_ptr(), p.len(), 1), UNSUPPORTED);
            assert_eq!(nf_mfa(h, id, ID, 1, 1, ptr::null(), 0, 1), INVALID);
            assert_eq!(nf_restore(h, id, ID, 1, broken.as_ptr(), 1, 1), INVALID);
            assert_eq!(
                nf_restore(h, id, ID, MAX_EPOCH + 1, p.as_ptr(), p.len(), 1),
                INVALID
            );
            assert_eq!(nf_cache_key(h, id, ID, 1, k.as_ptr(), KEY - 1, 1), INVALID);
            // Actual binary keys are not decoded as text. An unknown NF still cannot accept a key.
            assert_eq!(nf_cache_key(h, id, ID, 1, k.as_ptr(), KEY, 1), STALE);
        }
    }

    #[test]
    fn unselected_or_closed_host_cannot_export_a_session_or_assert_a_scope() {
        let host = Host::open();
        let engine = ffi::lookup(host.h).unwrap();
        let added: Value = serde_json::from_str(
            &engine.call(r#"{"op":"add","url":"https://fixture.invalid/nf/"}"#),
        )
        .unwrap();
        let id = added["data"]["id"].as_str().unwrap();
        let epoch = added["data"]["authEpoch"].as_u64().unwrap();
        let mut out = vec![0xa1; SESSION];
        assert_eq!(
            engine.authenticate(id, epoch, b"fixture", b"input", true),
            STALE
        );
        assert_eq!(engine.mfa(id, epoch, 2, b"0000-0000", true), STALE);
        assert_eq!(engine.restore(id, epoch, b"nfs_fixture", true), STALE);
        assert_eq!(engine.cache_key(id, epoch, &[0; KEY], true), STALE);
        assert_eq!(engine.session_copy(id, epoch, &mut out, true), STALE);
        assert!(out.iter().all(|&b| b == 0));
        let fake_scope = serde_json::json!({"op":"device.scope","serverId":id,"selected":true,
            "visiblePanes":1,"verified":true,"userId":"fixture","authEpoch":epoch});
        assert!(engine.trusted_scope(&fake_scope).is_err());
        for op in [
            "nf_authenticate",
            "mfa",
            "restore",
            "cache_key",
            "session_copy",
        ] {
            let req = serde_json::json!({"op":op, "serverId":id});
            assert!(engine.service_request(&req).is_err() && engine.service_native(&req).is_err());
            assert_eq!(
                serde_json::from_str::<Value>(&engine.call(&req.to_string())).unwrap()["ok"],
                false
            );
            assert_eq!(
                serde_json::from_str::<Value>(&engine.call_native(&req.to_string())).unwrap()["ok"],
                false
            );
        }
        ffi::nf_close(host.h);
        out.fill(0x9c);
        assert_eq!(
            unsafe {
                nf_session_copy(
                    host.h,
                    id.as_ptr(),
                    id.len(),
                    epoch,
                    out.as_mut_ptr(),
                    out.len(),
                    1,
                )
            },
            STALE
        );
        assert!(out.iter().all(|&b| b == 0));
        assert_eq!(engine.restore(id, epoch, b"nfs_fixture", true), STALE);
    }

    #[test]
    fn rejected_registry_binds_never_grant_session_export() {
        let host = Host::open();
        let engine = ffi::lookup(host.h).unwrap();
        // Represent the durable half of the transaction only: no service selection, probe or /me.
        let entry = {
            let mut registry = engine.registry.lock().unwrap();
            let entry = registry
                .add("https://fixture.invalid/mount/", None)
                .unwrap();
            registry.select(&entry.id, true).unwrap()
        };
        let (id, epoch) = (entry.id.as_str(), entry.auth_epoch);
        assert_eq!(
            engine.bind_verified(id, epoch + 1, "late").unwrap_err(),
            "staleIdentity"
        );
        assert!(engine.server(id).unwrap().user_id.is_none());
        assert!(engine.bind_verified(id, epoch, "bound").is_ok());
        assert_eq!(
            engine.bind_verified(id, epoch, "different").unwrap_err(),
            "identityChanged"
        );
        assert_eq!(engine.server(id).unwrap().user_id.as_deref(), Some("bound"));
        let cannot_copy = |e| {
            let mut out = vec![0xa1; SESSION];
            let rc = unsafe {
                nf_session_copy(
                    host.h,
                    id.as_ptr(),
                    id.len(),
                    e,
                    out.as_mut_ptr(),
                    out.len(),
                    1,
                )
            };
            assert_eq!(rc, STALE);
            assert!(out.iter().all(|&b| b == 0));
        };
        cannot_copy(epoch); // A matching durable binding on its own is not a verified token.
        let logged_out = engine
            .registry
            .lock()
            .unwrap()
            .begin_cleanup(id, false)
            .unwrap();
        assert!(logged_out.auth_epoch > epoch);
        assert_eq!(
            engine.bind_verified(id, epoch, "bound").unwrap_err(),
            "staleIdentity"
        );
        assert!(engine.server(id).unwrap().user_id.is_none());
        cannot_copy(epoch);
        cannot_copy(logged_out.auth_epoch);
    }

    #[test]
    fn web_and_native_entries_coexist_but_unverified_profiles_never_export_session() {
        let host = Host::open();
        let engine = ffi::lookup(host.h).unwrap();
        let entry = {
            let mut registry = engine.registry.lock().unwrap();
            let s = registry.add("https://fixture.invalid/web/", None).unwrap();
            registry.select(&s.id, true).unwrap()
        };
        let (id, epoch) = (entry.id.as_str(), entry.auth_epoch);
        engine.service_selected(id).unwrap(); // Initial locked facts defer every network request.
                                              // Denied consent / malformed UTF-8 must not reserve either entry.
        assert_eq!(
            engine.authenticate(id, epoch, b"test", b"input", false),
            DENIED
        );
        assert_eq!(engine.restore(id, epoch, &[0xff], true), INVALID);
        assert_eq!(engine.mfa(id, epoch, 1, b"123456", true), STALE); // No challenge; MFA cannot reserve.
        let open = serde_json::json!({"op":"open","serverId":id}).to_string();
        assert_eq!(
            serde_json::from_str::<Value>(&engine.call(&open)).unwrap()["ok"],
            true
        );
        let (u, p, t) = (b"fixture", b"input", b"nfs_fixture");
        unsafe {
            assert_eq!(
                nf_authenticate(
                    host.h,
                    id.as_ptr(),
                    id.len(),
                    epoch,
                    u.as_ptr(),
                    u.len(),
                    p.as_ptr(),
                    p.len(),
                    1
                ),
                STALE
            );
            assert_eq!(
                nf_restore(host.h, id.as_ptr(), id.len(), epoch, t.as_ptr(), t.len(), 1),
                STALE
            );
        }
        let current = engine.server(id).unwrap();
        assert!(current.web_enabled && current.native_enabled);
        assert_eq!(current.login_mode.as_deref(), Some("web"));
        assert_eq!(current.profile, entry.profile);
        assert!(current.user_id.is_none() && current.credential_source.is_none());
        assert!(!engine.services.is_verified(id, epoch));
        let mut out = vec![0x44; SESSION];
        assert_eq!(engine.session_copy(id, epoch, &mut out, true), STALE);
        assert!(out.iter().all(|&b| b == 0));
    }

    #[test]
    fn clearing_a_disconnected_reader_preserves_local_bindings_and_other_servers() {
        let host = Host::open();
        let engine = ffi::lookup(host.h).unwrap();
        let (bound, other) = {
            let mut reg = engine.registry.lock().unwrap();
            let a = reg.add("https://fixture.invalid/a/", None).unwrap();
            let b = reg.add("https://fixture.invalid/b/", None).unwrap();
            reg.select(&a.id, true).unwrap();
            reg.bind(&a.id, a.auth_epoch, "bound").unwrap();
            (reg.select(&a.id, false).unwrap(), b)
        };
        let clear = |id: &str| {
            let req = serde_json::json!({"op":"reader.clear","serverId":id});
            serde_json::from_str::<Value>(&engine.call(&req.to_string())).unwrap()
        };
        assert_eq!(clear(&bound.id)["data"]["cleared"], true);
        assert_eq!(engine.server(&bound.id).unwrap(), bound);
        assert_eq!(engine.server(&other.id).unwrap(), other);
        assert_eq!(clear("not-a-server")["ok"], false);
        assert_eq!(clear("00000000000000000000000000000000")["ok"], false);
    }

    #[test]
    fn stale_native_notice_can_only_fall_back_and_is_not_a_json_navigation_command() {
        let host = Host::open();
        let engine = ffi::lookup(host.h).unwrap();
        let entry = engine
            .registry
            .lock()
            .unwrap()
            .add("https://fixture.invalid/notice/", None)
            .unwrap();
        let mut req = serde_json::json!({"op":"service.notice","serverId":entry.id,"authEpoch":entry.auth_epoch,
            "actionId":"0123456789abcdef0123456789abcdef"});
        let fallback = serde_json::json!({"status":"unavailable","fallback":"inbox"});
        assert_eq!(engine.service_native(&req).unwrap(), fallback);
        assert_eq!(
            serde_json::from_str::<Value>(&engine.call(&req.to_string())).unwrap()["ok"],
            false
        );
        engine
            .registry
            .lock()
            .unwrap()
            .select(&entry.id, true)
            .unwrap();
        req["authEpoch"] = serde_json::json!(entry.auth_epoch + 1);
        assert_eq!(engine.service_native(&req).unwrap(), fallback);
        req["url"] = serde_json::json!("https://other.invalid/");
        assert!(engine.service_native(&req).is_err());
    }
}

#[cfg(test)]
mod account_ffi_tests {
    use super::*;
    use serde_json::json;
    use std::{ffi::CString, ptr};

    #[test]
    fn account_abi_rejects_invalid_flags_handles_and_bounded_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let path = CString::new(dir.path().to_str().unwrap()).unwrap();
        let handle = unsafe { ffi::nf_open(path.as_ptr()) };
        assert_ne!(handle, 0);
        let engine = ffi::lookup(handle).unwrap();
        let result: Value = serde_json::from_str(
            &engine.call(&json!({"op":"add","url":"https://account-fixture.invalid/"}).to_string()),
        )
        .unwrap();
        let id = result["data"]["id"].as_str().unwrap();
        let epoch = result["data"]["authEpoch"].as_u64().unwrap();
        engine.select_server(id, true).unwrap();
        let profile = engine.server(id).unwrap().profile;
        let mount = b"https://account-fixture.invalid/";
        let token = b"nfs_fixture";
        let user = b"fixture-user";
        let pass = b"fixture-pass";
        unsafe {
            assert_eq!(nf_auth_fence(0, id.as_ptr(), ID, epoch), 0);
            assert_eq!(nf_auth_fence(handle, ptr::null(), ID, epoch), 0);
            let captured = nf_auth_fence(handle, id.as_ptr(), ID, epoch);
            assert!(captured > 0);
            assert_eq!(nf_cancel_auth(handle, id.as_ptr(), ID, epoch), 0);
            let digest = [0u8; 32];
            let before_retire = nf_auth_fence(handle, id.as_ptr(), ID, epoch);
            assert_eq!(
                nf_retire_web_session(handle, id.as_ptr(), ID, epoch, ptr::null(), 32),
                INVALID
            );
            assert_eq!(
                nf_retire_web_session(handle, id.as_ptr(), ID, epoch, digest.as_ptr(), 31),
                INVALID
            );
            assert_eq!(
                nf_retire_web_session(handle, id.as_ptr(), ID, epoch + 1, digest.as_ptr(), 32),
                0
            );
            assert_eq!(
                nf_retire_web_session(handle, id.as_ptr(), ID, epoch, digest.as_ptr(), 32),
                0
            );
            assert_eq!(nf_auth_fence(handle, id.as_ptr(), ID, epoch), before_retire);
            assert_eq!(
                nf_authenticate_guarded(
                    handle,
                    id.as_ptr(),
                    ID,
                    epoch,
                    captured,
                    user.as_ptr(),
                    user.len(),
                    pass.as_ptr(),
                    pass.len(),
                    1
                ),
                STALE
            );
            assert_eq!(
                nf_restore_guarded(
                    handle,
                    id.as_ptr(),
                    ID,
                    epoch,
                    captured,
                    token.as_ptr(),
                    token.len(),
                    1
                ),
                STALE
            );
            assert_eq!(
                nf_startup_restore(handle, id.as_ptr(), ID, epoch, 1, ptr::null(), 0),
                STALE
            );
            assert_eq!(
                nf_startup_restore(handle, id.as_ptr(), ID, epoch, 1, ptr::null(), 1),
                INVALID
            );
            assert_eq!(
                nf_startup_restore(handle, id.as_ptr(), ID, epoch, 0, ptr::null(), 0),
                INVALID
            );
            assert_eq!(
                nf_startup_authenticate(
                    handle,
                    id.as_ptr(),
                    ID,
                    epoch,
                    0,
                    user.as_ptr(),
                    user.len(),
                    pass.as_ptr(),
                    pass.len()
                ),
                INVALID
            );
            assert_eq!(
                nf_credentials_saved(handle, id.as_ptr(), ID, epoch, 1, 0, 1),
                INVALID
            );
            assert_eq!(
                nf_credentials_saved(handle, id.as_ptr(), ID, epoch, 2, 2, 1),
                INVALID
            );
            assert_eq!(
                nf_credentials_saved(handle, id.as_ptr(), ID, epoch, 0, 0, 2),
                DENIED
            );
            assert_eq!(
                nf_webview_session(
                    handle,
                    id.as_ptr(),
                    ID,
                    epoch,
                    profile.as_ptr(),
                    ID,
                    mount.as_ptr(),
                    mount.len(),
                    token.as_ptr(),
                    token.len(),
                    0
                ),
                DENIED
            );
            assert_eq!(
                nf_webview_session_guarded(
                    handle,
                    id.as_ptr(),
                    ID,
                    epoch,
                    captured,
                    profile.as_ptr(),
                    ID - 1,
                    mount.as_ptr(),
                    mount.len(),
                    token.as_ptr(),
                    token.len(),
                    1
                ),
                INVALID
            );
        }
        ffi::nf_close(handle);
        unsafe {
            assert_eq!(nf_auth_fence(handle, id.as_ptr(), ID, epoch), 0);
            assert_eq!(nf_cancel_auth(handle, id.as_ptr(), ID, epoch), STALE);
            assert_eq!(
                nf_retire_web_session(handle, id.as_ptr(), ID, epoch, [0u8; 32].as_ptr(), 32),
                STALE
            );
        }
    }
}
