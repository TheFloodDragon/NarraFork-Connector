//! Management JS requests gestures and receives metadata, never account secrets.
use crate::{
    app::{Host, Job, Reply, Server, core, selected},
    os,
};
use connector_app::Engine;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use zeroize::Zeroizing;

const MFA_LIFETIME: Duration = Duration::from_secs(120);
pub(crate) type WebConsent = BTreeMap<(String, u64, String, String), bool>;

struct Remember {
    user: Zeroizing<String>,
    password: Zeroizing<String>,
    consent: bool,
    // Startup consumes an existing saved fact; it must not manufacture fresh user consent.
    publish: bool,
}
pub(crate) struct PendingLogin {
    server: Server,
    generation: u64,
    deadline: Instant,
    serial: uuid::Uuid,
    engine: Arc<Engine>,
    remember: Remember,
}
impl PendingLogin {
    fn matches(&self, s: &Server, generation: u64, now: Instant) -> bool {
        now < self.deadline
            && self.generation == generation
            && self.server.id == s.id
            && self.server.auth_epoch == s.auth_epoch
            && self.server.profile == s.profile
            && self.server.url == s.url
            && self.server.user_id == s.user_id
    }
}

fn cancel_pending(pending: PendingLogin) {
    let engine = pending.engine.clone();
    let id = pending.server.id.clone();
    let epoch = pending.server.auth_epoch;
    drop(pending);
    // Pure local revocation. Finish before another admission can see an empty slot
    // and capture a newer fence; an old timeout must not cancel a fresh gesture.
    let _ = engine.cancel_auth(&id, epoch);
}
pub(crate) fn prune_pending(host: &Host, engine: &Engine) {
    let mut slot = host.pending_auth.lock().unwrap_or_else(|e| e.into_inner());
    let stale = slot.as_ref().is_some_and(|p| {
        !host.active(p.generation)
            || Instant::now() >= p.deadline
            || engine.server(&p.server.id).map_or(true, |s| {
                !s.selected
                    || s.cleanup.is_some()
                    || s.auth_epoch != p.server.auth_epoch
                    || s.profile != p.server.profile
                    || s.url != p.server.url
                    || s.user_id != p.server.user_id
            })
    });
    if stale && let Some(pending) = slot.take() {
        cancel_pending(pending);
    }
}

pub(crate) fn switch_pending(host: &Host, id: &str) {
    let mut slot = host.pending_auth.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|p| p.server.id != id)
        && let Some(pending) = slot.take()
    {
        cancel_pending(pending);
    }
}

pub(crate) fn clear_pending(host: &Host, id: Option<&str>) {
    let mut slot = host.pending_auth.lock().unwrap_or_else(|e| e.into_inner());
    if slot
        .as_ref()
        .is_some_and(|p| id.is_none_or(|id| p.server.id == id))
        && let Some(pending) = slot.take()
    {
        cancel_pending(pending);
    }
}

fn retain_pending(
    host: &Host,
    e: &Arc<Engine>,
    s: &Server,
    g: u64,
    remember: Remember,
) -> Result<(), String> {
    let deadline = Instant::now() + MFA_LIFETIME;
    let serial = uuid::Uuid::new_v4();
    let mut slot = host.pending_auth.lock().map_err(|_| "hostUnavailable")?;
    current(host, e, s, g)?;
    *slot = Some(PendingLogin {
        server: s.clone(),
        generation: g,
        deadline,
        serial,
        engine: e.clone(),
        remember,
    });
    drop(slot);
    let weak = Arc::downgrade(&host.pending_auth);
    std::thread::spawn(move || {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        if let Some(slot) = weak.upgrade() {
            let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
            if slot
                .as_ref()
                .is_some_and(|p| p.serial == serial && Instant::now() >= p.deadline)
                && let Some(expired) = slot.take()
            {
                cancel_pending(expired);
            }
        }
    });
    Ok(())
}
fn take_pending(host: &Host, s: &Server, g: u64) -> Result<Remember, String> {
    let pending = host
        .pending_auth
        .lock()
        .map_err(|_| "hostUnavailable")?
        .take();
    match pending {
        Some(p) if p.matches(s, g, Instant::now()) => Ok(p.remember),
        Some(p) => {
            let engine = p.engine.clone();
            let id = p.server.id.clone();
            let epoch = p.server.auth_epoch;
            drop(p);
            let _ = engine.cancel_auth(&id, epoch);
            Err("mfaExpired".into())
        }
        None => Err("mfaExpired".into()),
    }
}

pub(crate) fn current(host: &Host, engine: &Engine, s: &Server, g: u64) -> Result<(), String> {
    if !host.active(g) {
        return Err("deviceLocked".into());
    }
    // Registry-only snapshot: UI-STA checks must not wait on service proof locks.
    let v = engine.server(&s.id)?;
    if !v.selected
        || v.cleanup.is_some()
        || v.auth_epoch != s.auth_epoch
        || v.profile != s.profile
        || v.url != s.url
        || s.user_id
            .as_ref()
            .is_some_and(|id| v.user_id.as_ref() != Some(id))
    {
        return Err("staleSession".into());
    }
    Ok(())
}
fn io<T>(r: std::io::Result<T>) -> Result<T, String> {
    r.map_err(|_| "secureStoreUnavailable".to_owned())
}
fn status(code: i32) -> Reply {
    match code {
        0 => Ok(json!({"status":"verified"})),
        1 => Ok(json!({"status":"mfa"})),
        2 => Ok(json!({"status":"originalSite"})),
        -2 => Err("staleSession".into()),
        -4 => Err("credentialsRejected".into()),
        -5 => Err("tryLater".into()),
        -6 => Err("busy".into()),
        -7 => Err("identityChanged".into()),
        -8 => Err("unsupported".into()),
        _ => Err("authUnavailable".into()),
    }
}
struct Busy(Arc<std::sync::atomic::AtomicBool>);
impl Busy {
    fn take(host: &Host) -> Option<Self> {
        (!host.auth_busy.swap(true, Ordering::AcqRel)).then(|| Self(host.auth_busy.clone()))
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
fn changed(host: &Host, id: &str) {
    let _ = host.tx.send(Job::AccountChanged(id.to_owned()));
}
fn forget_rejected(host: &Host, e: &Engine, s: &Server, g: u64) -> Result<(), String> {
    let _guard = host.auth_gate.lock().map_err(|_| "hostUnavailable")?;
    current(host, e, s, g)?;
    io(os::forget_login(&s.profile))?;
    if e.credentials_saved(&s.id, s.auth_epoch, false, false, true) != 0 {
        return Err("credentialMetadataUnavailable".into());
    }
    Ok(())
}
fn save_verified(
    host: &Host,
    e: &Engine,
    s: &Server,
    g: u64,
    remember: Option<Remember>,
    live: impl Fn() -> bool,
    record_session: impl FnOnce(&[u8]),
) -> Reply {
    let _guard = host.auth_gate.lock().map_err(|_| "hostUnavailable")?;
    current(host, e, s, g)?;
    if !live() {
        return Err("staleSession".into());
    }
    if selected(e, &s.id)?.user_id.is_none() {
        return Err("identityUnverified".into());
    }
    let mut token = Zeroizing::new(vec![0u8; 16_384]);
    let len = e.session_copy(&s.id, s.auth_epoch, &mut token, true);
    if len <= 0 || len as usize > token.len() {
        return Err("sessionUnavailable".into());
    }
    record_session(&token[..len as usize]);
    let saved = io(os::save_verified(
        &s.profile,
        &token[..len as usize],
        remember
            .as_ref()
            .map(|p| (p.user.as_str(), p.password.as_str(), p.consent)),
    ))?;
    current(host, e, s, g)?;
    if !live() {
        return Err("staleSession".into());
    }
    if remember.as_ref().is_some_and(|r| r.publish)
        && e.credentials_saved(&s.id, s.auth_epoch, saved, saved, true) != 0
    {
        return Err("credentialMetadataUnavailable".into());
    }
    // A cache-key failure must not invent a failed sign-in or trigger another login.
    let cached = io(os::cache_key(&s.profile))
        .is_ok_and(|key| e.cache_key(&s.id, s.auth_epoch, &key, true) == 0);
    current(host, e, s, g)?;
    Ok(json!({"status":"verified","cacheKeyAvailable":cached}))
}

pub(crate) fn start(
    app: AppHandle,
    host: Host,
    e: Arc<Engine>,
    q: Value,
    // Never supplied by IPC. Notifications resume only their original lease.
    notice: Option<(crate::preload::Binding, u64, Instant)>,
    done: impl FnOnce(Reply) + Send + 'static,
) {
    let Some(busy) = Busy::take(&host) else {
        done(Err("busy".into()));
        return;
    };
    // Capture both native binding and the core's nonsecret fence before queuing IO.
    let admission = (|| -> Result<_, String> {
        let id = q["serverId"].as_str().ok_or("invalidServerId")?;
        let srv = selected(&e, id)?;
        let g = host.generation.load(Ordering::SeqCst);
        current(&host, &e, &srv, g)?;
        if notice
            .as_ref()
            .is_some_and(|(binding, generation, deadline)| {
                q["op"] != "nativeRestore"
                    || g != *generation
                    || Instant::now() >= *deadline
                    || binding.user_id.is_none()
                    || srv.web_binding().as_ref() != Some(binding)
                    || !os::notification_unlocked()
                    || !crate::app::notice_manager_focused(&app)
            })
        {
            return Err("staleSession".into());
        }
        // A notification restore is a new native attempt too. An old MFA timer
        // must finish revocation before this request captures its admission fence.
        if q["op"] == "nativeLogin" || q["op"] == "nativeRestore" {
            clear_pending(&host, None);
        }
        current(&host, &e, &srv, g)?;
        let fence = e.auth_fence(id, srv.auth_epoch);
        if fence == 0 {
            return Err("staleSession".into());
        }
        Ok((srv, g, fence))
    })();
    let (srv, g, fence) = match admission {
        Ok(admission) => admission,
        Err(error) => {
            drop(busy);
            done(Err(error));
            return;
        }
    };
    std::thread::spawn(move || {
        let result = (|| {
            let id = q["serverId"].as_str().ok_or("invalidServerId")?;
            let notice_current = || {
                notice
                    .as_ref()
                    .is_none_or(|(binding, generation, deadline)| {
                        q["op"] == "nativeRestore"
                            && g == *generation
                            && host.active(g)
                            && Instant::now() < *deadline
                            && binding.user_id.is_some()
                            && srv.web_binding().as_ref() == Some(binding)
                            && selected(&e, id)
                                .is_ok_and(|s| s.web_binding().as_ref() == Some(binding))
                            && os::notification_unlocked()
                            && crate::app::notice_manager_focused(&app)
                    })
            };
            if !notice_current() {
                return Err("staleSession".into());
            }
            current(&host, &e, &srv, g)?;
            if !url::Url::parse(&srv.url).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.has_host()
                    && u.port() != Some(0)
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
            }) {
                return Err("invalidEndpoint".into());
            }
            if !crate::app::notice_manager_focused(&app) {
                return Err("nativeGestureRequired".into());
            }
            let w = app
                .get_webview_window("manager")
                .ok_or("untrustedDocument")?;
            let hwnd = w.hwnd().map_err(|_| "nativeGestureRequired")?.0 as isize;
            let mut remember = None;
            let code = match q["op"].as_str() {
                Some("nativeLogin") => {
                    let Some((user, password, consent, reused)) = credential_input(hwnd, &srv)?
                    else {
                        return Ok(json!({"status":"cancelled"}));
                    };
                    current(&host, &e, &srv, g)?;
                    if !crate::app::notice_manager_focused(&app) {
                        return Err("nativeGestureRequired".into());
                    }
                    let r = e.authenticate_guarded(
                        id,
                        srv.auth_epoch,
                        fence,
                        user.as_bytes(),
                        password.as_bytes(),
                        true,
                    );
                    current(&host, &e, &srv, g)?;
                    if r == -4 && reused {
                        forget_rejected(&host, &e, &srv, g)?;
                    }
                    let pair = Remember {
                        user,
                        password,
                        consent,
                        publish: true,
                    };
                    if r == 1 {
                        retain_pending(&host, &e, &srv, g, pair)?;
                    } else if r == 0 {
                        remember = Some(pair);
                    }
                    r
                }
                Some("nativeMfa") => {
                    let backup = match q["method"].as_str() {
                        None | Some("totp") => false,
                        Some("backup") => true,
                        _ => return Err("invalidMethod".into()),
                    };
                    if !host
                        .pending_auth
                        .lock()
                        .map_err(|_| "hostUnavailable")?
                        .as_ref()
                        .is_some_and(|p| p.matches(&srv, g, Instant::now()))
                    {
                        clear_pending(&host, None);
                        return Err("mfaExpired".into());
                    }
                    // The expiring slot, not the modal dialog, owns the pair while the user types.
                    let Some(code) = io(os::prompt_code(hwnd, &srv.url, backup))? else {
                        clear_pending(&host, None);
                        return Ok(json!({"status":"cancelled"}));
                    };
                    current(&host, &e, &srv, g)?;
                    remember = Some(take_pending(&host, &srv, g)?);
                    let r = e.mfa(
                        id,
                        srv.auth_epoch,
                        if backup { 2 } else { 1 },
                        code.as_bytes(),
                        true,
                    );
                    if r != 0 {
                        remember = None;
                    }
                    r
                }
                Some("nativeRestore") => {
                    let token = {
                        let _guard = host.auth_gate.lock().map_err(|_| "hostUnavailable")?;
                        current(&host, &e, &srv, g)?;
                        io(os::read_session(&srv.profile))?.ok_or("sessionUnavailable")?
                    };
                    if !notice_current() {
                        return Err("staleSession".into());
                    }
                    if notice.is_some()
                        && core(&e, json!({"op":"service.status", "serverId":id}), false).is_ok_and(
                            |s| s["verified"] == true && s["authEpoch"] == srv.auth_epoch,
                        )
                    {
                        return status(0);
                    }
                    // Ordinary restore never falls back to a saved password, including on 401.
                    e.restore_guarded(id, srv.auth_epoch, fence, &token, true)
                }
                _ => return Err("nativeGestureRequired".into()),
            };
            current(&host, &e, &srv, g)?;
            if code != 0 {
                return status(code);
            }
            save_verified(&host, &e, &srv, g, remember, || notice_current(), |_| {})
        })();
        drop(busy);
        if let Some(id) = q["serverId"].as_str() {
            changed(&host, id);
        }
        done(result);
    });
}

/// Snapshot metadata at app start, including unselected servers. restoreSelected and
/// web-page preload are unrelated to this separately opted-in native opportunity.
pub(crate) fn startup_candidates(e: &Engine, rows: Vec<Server>) -> Vec<Server> {
    rows.into_iter()
        .filter(|s| {
            s.cleanup.is_none() && crate::partition::valid_id(&s.profile)
            && core(e, json!({"op":"account.get","serverId":s.id}), false).is_ok_and(|a| {
                a["serverId"] == s.id && a["authEpoch"] == s.auth_epoch && a["profile"] == s.profile
                    && a["credentialsSaved"] == true && a["startupAutoLogin"] == true
                    // Eligibility includes cold device facts, established later by lifecycle.
                    && a["startupAttempted"] == false
            })
        })
        .collect()
}
fn startup_current(
    app: &AppHandle,
    host: &Host,
    e: &Engine,
    s: &Server,
    g: u64,
) -> Result<(), String> {
    current(host, e, s, g)?;
    if !crate::app::notice_manager_focused(app) {
        return Err("nativeGestureRequired".into());
    }
    let a = core(e, json!({"op":"account.get","serverId":s.id}), false)?;
    if a["authEpoch"] != s.auth_epoch
        || a["profile"] != s.profile
        || a["startupAutoLogin"] != true
        || a["credentialsSaved"] != true
    {
        return Err("startupDisabled".into());
    }
    Ok(())
}

pub(crate) fn startup(app: AppHandle, host: Host, e: Arc<Engine>, rows: Vec<Server>) -> bool {
    let g = host.generation.load(Ordering::SeqCst);
    if !host.active(g)
        || host.pending_auth.lock().map_or(true, |p| p.is_some())
        || !crate::app::notice_manager_focused(&app)
    {
        return false;
    }
    // This runs only after lifecycle publishes foreground/unlocked/online facts.
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|s| {
            core(&e, json!({"op":"account.get","serverId":s.id}), false).is_ok_and(|a| {
                a["authEpoch"] == s.auth_epoch
                    && a["profile"] == s.profile
                    && a["startupEligible"] == true
            })
        })
        .collect();
    if rows.is_empty() || !host.active(g) {
        return false;
    }
    let Some(busy) = Busy::take(&host) else {
        return false;
    };
    if !host.active(g) {
        return false;
    }
    std::thread::spawn(move || {
        for snapshot in rows {
            if !host.active(g) || !crate::app::notice_manager_focused(&app) {
                break;
            }
            let result = (|| {
                // The core selects this server and burns one app-start grant before any IO.
                let before = e.server(&snapshot.id)?;
                if !host.active(g)
                    || !crate::app::notice_manager_focused(&app)
                    || before.auth_epoch != snapshot.auth_epoch
                    || before.profile != snapshot.profile
                    || before.url != snapshot.url
                    || before.user_id != snapshot.user_id
                    || before.cleanup.is_some()
                {
                    return Err("staleSession".into());
                }
                let grant = core(
                    &e,
                    json!({"op":"account.startup","serverId":snapshot.id,"authEpoch":snapshot.auth_epoch}),
                    true,
                )?;
                let attempt = grant["attempt"]
                    .as_u64()
                    .filter(|n| (1..(1u64 << 53)).contains(n))
                    .ok_or("invalidCoreReply")?;
                if grant["action"] != "restoreSession" {
                    return Err("invalidCoreReply".into());
                }
                let srv = selected(&e, &snapshot.id)?;
                if srv.auth_epoch != snapshot.auth_epoch
                    || srv.profile != snapshot.profile
                    || srv.url != snapshot.url
                {
                    return Err("staleSession".into());
                }
                startup_current(&app, &host, &e, &srv, g)?;
                let (pair, token) = {
                    let _guard = host.auth_gate.lock().map_err(|_| "hostUnavailable")?;
                    startup_current(&app, &host, &e, &srv, g)?;
                    // Missing/corrupt/inaccessible credentials never become empty session fallback.
                    (
                        io(os::read_login(&srv.profile))?,
                        io(os::read_session(&srv.profile))?,
                    )
                };
                let Some((user, password)) = pair else {
                    forget_rejected(&host, &e, &srv, g)?;
                    return Err("savedCredentialsUnavailable".into());
                };
                startup_current(&app, &host, &e, &srv, g)?;
                let mut rc = e.startup_restore(
                    &srv.id,
                    srv.auth_epoch,
                    attempt,
                    token.as_deref().map(Vec::as_slice).unwrap_or(&[]),
                );
                let mut remember = None;
                if rc == 3 {
                    startup_current(&app, &host, &e, &srv, g)?;
                    rc = e.startup_authenticate(
                        &srv.id,
                        srv.auth_epoch,
                        attempt,
                        user.as_bytes(),
                        password.as_bytes(),
                    );
                    startup_current(&app, &host, &e, &srv, g)?;
                    if rc == -4 {
                        forget_rejected(&host, &e, &srv, g)?;
                    }
                    let pair = Remember {
                        user,
                        password,
                        consent: true,
                        publish: false,
                    };
                    if rc == 1 {
                        retain_pending(&host, &e, &srv, g, pair)?;
                    } else if rc == 0 {
                        remember = Some(pair);
                    }
                }
                if rc != 0 {
                    return status(rc);
                }
                save_verified(
                    &host,
                    &e,
                    &srv,
                    g,
                    remember,
                    || crate::app::notice_manager_focused(&app),
                    |_| {},
                )
            })();
            changed(&host, &snapshot.id);
            // A single native MFA slot must not be replaced by a later automatic account.
            if result.as_ref().is_ok_and(|r| r["status"] == "mfa") {
                break;
            }
        }
        drop(busy);
        let _ = host.tx.send(Job::Visibility);
    });
    true
}

/// Retire only the session actually adopted by this WebView, not another native
/// mode/account or a newer token. The digest is metadata, not a transferable secret.
pub(crate) fn retire_web_session(
    host: &Host,
    e: &Engine,
    srv: &Server,
    input_digest: &[u8; 32],
    stored_digest: Option<[u8; 32]>,
    retired: &std::sync::atomic::AtomicBool,
) -> bool {
    // No Busy slot: a different server's network request cannot delay shrinkage.
    // Core retains the input -> renewed-token association for this proof, so a
    // late callback can retire its own input without copying a successor's token.
    let rc = e.retire_web_session(&srv.id, srv.auth_epoch, input_digest);
    if rc < 0 {
        return false;
    }
    if rc == 1 {
        retired.store(true, Ordering::Release);
    }
    if rc == 0 && !retired.load(Ordering::Acquire) {
        return true;
    }
    changed(host, &srv.id);
    let Some(digest) = stored_digest else {
        return true;
    };
    let Ok(_guard) = host.auth_gate.lock() else {
        return false;
    };
    let Ok(now) = e.server(&srv.id) else {
        return true;
    };
    if now.auth_epoch != srv.auth_epoch
        || now.profile != srv.profile
        || now.url != srv.url
        || now.credential_source.as_deref() != Some("webViewSession")
    {
        return true;
    }
    // A late new mode or token is never removed. The 'already' receipt is used
    // only by the still-busy worker whose exact proof was retired during its save.
    os::forget_session_matching(&srv.profile, &digest).is_ok()
}

/// The only caller is the host-owned native/session module, never management IPC.
pub(crate) fn adopt_candidate(
    host: Host,
    e: Arc<Engine>,
    srv: Server,
    g: u64,
    token: Zeroizing<Vec<u8>>,
    lease: Arc<crate::native::session::CandidateLease>,
) -> bool {
    let Some(busy) = Busy::take(&host) else {
        return false;
    };
    std::thread::spawn(move || {
        let result = (|| {
            current(&host, &e, &srv, g)?;
            if !lease.begin() {
                return Err("staleSession".into());
            }
            // This always independently verifies /me; a previous success is not authority
            // for a newly read token or another account from the same origin.
            let rc = e.webview_session_guarded(
                &srv.id,
                srv.auth_epoch,
                lease.fence(),
                srv.profile.as_bytes(),
                srv.url.as_bytes(),
                &token,
                true,
            );
            // A stale callback retires its original input only. The core owns
            // A -> renewed B association; never copy a possible successor to guess ownership.
            if !lease.current() {
                return Err("staleSession".into());
            }
            current(&host, &e, &srv, g)?;
            if rc != 0 {
                return status(rc);
            }
            // Independently sample the same controller/document/key again before saving.
            if !lease.recheck() {
                return Err("staleSession".into());
            }
            // A webpage token can save only a session, never synthesize username/password.
            let saved = save_verified(
                &host,
                &e,
                &srv,
                g,
                None,
                || lease.current(),
                |token| lease.record_session(token),
            )?;
            if !lease.recheck() || !lease.publish() {
                return Err("staleSession".into());
            }
            Ok(saved)
        })();
        if result.is_err() || (!lease.current() && !lease.was_published()) {
            let _ = retire_web_session(
                &host,
                &e,
                &srv,
                &lease.input_digest(),
                lease.stored_digest(),
                lease.retirement_receipt(),
            );
        }
        lease.finish();
        drop(token);
        drop(busy);
        let _ = result; // Status is projected from the core; no candidate is returned to a page.
        changed(&host, &srv.id);
    });
    true
}

pub(crate) fn consent_key(s: &Server) -> (String, u64, String, String) {
    (s.id.clone(), s.auth_epoch, s.profile.clone(), s.url.clone())
}
pub(crate) fn consent(host: &Host, e: &Engine, s: &Server) -> Option<bool> {
    let key = consent_key(s);
    if let Some(value) = host.web_consent.lock().ok()?.get(&key).copied() {
        return Some(value);
    }
    let a = core(e, json!({"op":"account.get","serverId":s.id}), false).ok()?;
    if a["authEpoch"] == s.auth_epoch
        && a["profile"] == s.profile
        && a["webSessionAuthorized"] == true
        && s.user_id.is_some()
    {
        host.web_consent.lock().ok()?.insert(key, true);
        Some(true)
    } else {
        None
    }
}
pub(crate) fn confirm_web_session(hwnd: isize, url: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    if hwnd == 0 {
        return false;
    }
    let text: Vec<u16> = format!(
        "允许连接器的原生功能复用此服务器网页中的登录会话吗？\n\n{url}\n\n连接器将独立核验同一账号，并在此设备安全保存会话；不会读取网页密码。以后同一服务器账号的会话更新不再重复询问。"
    ).encode_utf16().chain(Some(0)).collect();
    unsafe {
        MessageBoxW(
            hwnd as _,
            text.as_ptr(),
            windows_sys::core::w!("NarraFork Connector"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
        ) == IDYES
    }
}
fn ask_saved(hwnd: isize, url: &str) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let text: Vec<u16> = format!("Use the sign-in you saved for this server?\n\n{url}\n\nChoose No to enter a different sign-in.").encode_utf16().chain(Some(0)).collect();
    match unsafe {
        MessageBoxW(
            hwnd as _,
            text.as_ptr(),
            windows_sys::core::w!("NarraFork Connector"),
            MB_YESNOCANCEL | MB_DEFBUTTON2 | MB_ICONQUESTION,
        )
    } {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}
// This ordinary password path always requires a foreground native gesture.
fn credential_input(
    hwnd: isize,
    s: &Server,
) -> Result<Option<(Zeroizing<String>, Zeroizing<String>, bool, bool)>, String> {
    if let Some((u, p)) = io(os::read_login(&s.profile))? {
        match ask_saved(hwnd, &s.url) {
            Some(true) => return Ok(Some((u, p, true, true))),
            None => return Ok(None),
            Some(false) => (),
        }
    }
    Ok(io(os::prompt_login(hwnd, &s.url))?.map(|(u, p, consent)| (u, p, consent, false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_server() -> Server {
        serde_json::from_value(json!({
            "id":"a".repeat(32), "profile":"b".repeat(32), "name":"Fixture",
            "url":"http://127.0.0.1:1/mount/", "selected":true,
            "authEpoch":7, "userId":"fixture-user", "cleanup":null
        }))
        .unwrap()
    }
    #[test]
    fn pending_pair_is_bound_to_profile_epoch_account_generation_and_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Arc::new(Engine::open(dir.path()).unwrap());
        let server = fixture_server();
        let now = Instant::now();
        let pending = PendingLogin {
            server: server.clone(),
            generation: 9,
            deadline: now + MFA_LIFETIME,
            serial: uuid::Uuid::new_v4(),
            engine,
            remember: Remember {
                user: Zeroizing::new("fixture-user".into()),
                password: Zeroizing::new("fixture-password".into()),
                consent: true,
                publish: true,
            },
        };
        assert!(pending.matches(&server, 9, now));
        assert!(!pending.matches(&server, 10, now));
        assert!(!pending.matches(&server, 9, pending.deadline));
        for altered in [
            Server {
                auth_epoch: 8,
                ..server.clone()
            },
            Server {
                id: "c".repeat(32),
                ..server.clone()
            },
            Server {
                profile: "d".repeat(32),
                ..server.clone()
            },
            Server {
                url: "http://127.0.0.1:1/other/".into(),
                ..server.clone()
            },
            Server {
                user_id: Some("other-user".into()),
                ..server.clone()
            },
        ] {
            assert!(!pending.matches(&altered, 9, now));
        }
    }
    fn saved_fixture() -> (tempfile::TempDir, Engine, Server) {
        let dir = tempfile::tempdir().unwrap();
        let first = Engine::open(dir.path()).unwrap();
        let added = core(
            &first,
            json!({"op":"add", "url":"http://127.0.0.1:1/mount/", "name":"Fixture"}),
            false,
        )
        .unwrap();
        let id = added["id"].as_str().unwrap().to_owned();
        first.shutdown();
        drop(first);
        // Synthetic historical metadata only. This fixture never reads or writes WinCred.
        let db = rusqlite::Connection::open(dir.path().join("servers.sqlite3")).unwrap();
        db.execute("UPDATE servers SET user_id='fixture-user',login_mode='native',native_enabled=1,credential_source='nativePassword',credentials_saved=1,saved_credentials_source='nativePassword',verified_at=1700000000000 WHERE id=?1", [&id]).unwrap();
        drop(db);
        let engine = Engine::open(dir.path()).unwrap();
        let rows: Vec<Server> =
            serde_json::from_value(core(&engine, json!({"op":"list"}), false).unwrap()).unwrap();
        let server = rows.into_iter().find(|s| s.id == id).unwrap();
        (dir, engine, server)
    }
    #[test]
    fn cold_device_facts_do_not_erase_startup_snapshot_before_first_lifecycle() {
        let (_dir, engine, server) = saved_fixture();
        let cold = core(
            &engine,
            json!({"op":"account.get","serverId":server.id}),
            false,
        )
        .unwrap();
        assert_eq!(cold["startupEligible"], false);
        assert_eq!(cold["startupAttempted"], false);
        assert!(!server.selected);
        assert_eq!(startup_candidates(&engine, vec![server.clone()]).len(), 1);
        // Mirrors Worker.lifecycle, not a precondition of the snapshot above.
        core(&engine, json!({"op":"device.update","foreground":true,"locked":false,"online":true,"eligible":true}), true).unwrap();
        let grant = core(
            &engine,
            json!({"op":"account.startup","serverId":server.id,"authEpoch":server.auth_epoch}),
            true,
        )
        .unwrap();
        assert_eq!(grant["action"], "restoreSession");
        assert!(grant["attempt"].as_u64().is_some_and(|n| n > 0));
        assert!(
            core(
                &engine,
                json!({"op":"account.startup","serverId":server.id,"authEpoch":server.auth_epoch}),
                true
            )
            .is_err()
        );
        assert!(startup_candidates(&engine, vec![server]).is_empty());
        engine.shutdown();
    }
    #[test]
    fn disabled_startup_stays_disabled_across_native_host_reopen() {
        let (dir, engine, server) = saved_fixture();
        core(&engine, json!({"op":"account.configure","serverId":server.id,"authEpoch":server.auth_epoch,"startupAutoLogin":false}), false).unwrap();
        assert!(startup_candidates(&engine, vec![server.clone()]).is_empty());
        engine.shutdown();
        drop(engine);
        let reopened = Engine::open(dir.path()).unwrap();
        let rows: Vec<Server> =
            serde_json::from_value(core(&reopened, json!({"op":"list"}), false).unwrap()).unwrap();
        assert!(startup_candidates(&reopened, rows).is_empty());
        assert_eq!(
            core(
                &reopened,
                json!({"op":"account.get","serverId":server.id}),
                false
            )
            .unwrap()["startupAutoLogin"],
            false
        );
    }
}
