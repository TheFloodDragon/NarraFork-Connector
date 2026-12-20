//! Management JS can request a native gesture, never carry the resulting secret.
use crate::{
    app::{Host, Reply, Server, selected},
    os,
};
use connector_app::Engine;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};
use tauri::{AppHandle, Manager};
use zeroize::Zeroizing;

fn current(host: &Host, engine: &Engine, s: &Server, g: u64) -> Result<(), String> {
    if !host.active(g) {
        return Err("deviceLocked".into());
    }
    let v = selected(engine, &s.id)?;
    if v.auth_epoch != s.auth_epoch || v.profile != s.profile || v.url != s.url {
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
pub(crate) fn start(
    app: AppHandle,
    host: Host,
    e: Arc<Engine>,
    q: Value,
    // Never supplied by IPC. A notification can only resume its original binding,
    // even if the worker starts after a logout, lock or change of account.
    notice: Option<(crate::preload::Binding, u64, Instant)>,
    done: impl FnOnce(Reply) + Send + 'static,
) {
    let gate = host.auth_gate.clone();
    let busy = host.auth_busy.clone();
    if busy.swap(true, Ordering::AcqRel) {
        done(Err("busy".into()));
        return;
    }
    std::thread::spawn(move || {
        let result = (|| {
            let id = q["serverId"].as_str().ok_or("invalidServerId")?;
            let srv = selected(&e, id)?;
            let g = host.generation.load(Ordering::SeqCst);
            let notice_current = || {
                notice.as_ref().is_none_or(|(binding, generation, deadline)| {
                    q["op"] == "nativeRestore"
                        && g == *generation
                        && host.active(g)
                        && Instant::now() < *deadline
                        && binding.user_id.is_some()
                        && srv.web_binding().as_ref() == Some(binding)
                        && selected(&e, id).is_ok_and(|s| s.web_binding().as_ref() == Some(binding))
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
            let w = app
                .get_webview_window("manager")
                .ok_or("untrustedDocument")?;
            if !w.is_visible().unwrap_or(false) || !w.is_focused().unwrap_or(false) {
                return Err("nativeGestureRequired".into());
            }
            let hwnd = w.hwnd().map_err(|_| "nativeGestureRequired")?.0 as isize;
            let mut remember = None;
            let code = match q["op"].as_str() {
                Some("nativeLogin") => {
                    let Some((user, pass, consent, reused)) = credential_input(hwnd, &srv)? else {
                        return Ok(json!({"status":"cancelled"}));
                    };
                    current(&host, &e, &srv, g)?;
                    let r =
                        e.authenticate(id, srv.auth_epoch, user.as_bytes(), pass.as_bytes(), true);
                    if r == -4 && reused {
                        let _guard = gate.lock().map_err(|_| "hostUnavailable")?;
                        current(&host, &e, &srv, g)?;
                        io(os::forget_login(&srv.profile))?;
                    }
                    if r == 0 {
                        remember = Some((user, pass, consent));
                    }
                    r
                }
                Some("nativeMfa") => {
                    let backup = match q["method"].as_str() {
                        None | Some("totp") => false,
                        Some("backup") => true,
                        _ => return Err("invalidMethod".into()),
                    };
                    let Some(code) = io(os::prompt_code(hwnd, &srv.url, backup))? else {
                        return Ok(json!({"status":"cancelled"}));
                    };
                    current(&host, &e, &srv, g)?;
                    e.mfa(
                        id,
                        srv.auth_epoch,
                        if backup { 2 } else { 1 },
                        code.as_bytes(),
                        true,
                    )
                }
                Some("nativeRestore") => {
                    let token = {
                        let _guard = gate.lock().map_err(|_| "hostUnavailable")?;
                        current(&host, &e, &srv, g)?;
                        io(os::read_session(&srv.profile))?.ok_or("sessionUnavailable")?
                    };
                    if !notice_current() {
                        return Err("staleSession".into());
                    }
                    // Another foreground consumer may have completed between the
                    // original status read and acquiring the shared auth slot.
                    if notice.is_some() && crate::app::core(&e,
                        json!({"op":"service.status", "serverId":id}), false
                    ).is_ok_and(|s| s["verified"] == true && s["authEpoch"] == srv.auth_epoch) {
                        return status(0);
                    }
                    e.restore(id, srv.auth_epoch, &token, true)
                }
                _ => return Err("nativeGestureRequired".into()),
            };
            current(&host, &e, &srv, g)?;
            if code != 0 {
                return status(code);
            }
            // Re-check the binding again under the same gate used for logout/remove. No password is
            // retained across an MFA challenge and no vault failure triggers a second login request.
            let _guard = gate.lock().map_err(|_| "hostUnavailable")?;
            current(&host, &e, &srv, g)?;
            let verified = selected(&e, id)?;
            if verified.user_id.is_none() {
                return Err("identityUnverified".into());
            }
            let mut token = Zeroizing::new(vec![0u8; 16384]);
            let len = e.session_copy(id, srv.auth_epoch, &mut token, true);
            if len <= 0 || len as usize > token.len() {
                return Err("sessionUnavailable".into());
            }
            io(os::write_session(&srv.profile, &token[..len as usize]))?;
            if let Some((u, p, save)) = remember {
                if save {
                    io(os::write_login(&srv.profile, &u, &p, true))?
                } else {
                    io(os::forget_login(&srv.profile))?
                }
            }
            let key = io(os::cache_key(&srv.profile))?;
            let cached = e.cache_key(id, srv.auth_epoch, &key, true) == 0;
            current(&host, &e, &srv, g)?;
            Ok(json!({"status":"verified","cacheKeyAvailable":cached}))
        })();
        busy.store(false, Ordering::Release);
        done(result);
    });
}

fn ask_saved(hwnd: isize, url: &str) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let text:Vec<u16>=format!("Use the sign-in you saved for this server?\n\n{url}\n\nChoose No to enter a different sign-in.").encode_utf16().chain(Some(0)).collect();
    let title: Vec<u16> = "NarraFork Connector\0".encode_utf16().collect();
    match unsafe {
        MessageBoxW(
            hwnd as _,
            text.as_ptr(),
            title.as_ptr(),
            MB_YESNOCANCEL | MB_DEFBUTTON2 | MB_ICONQUESTION,
        )
    } {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}

// Never replay a password on a timer or an ordinary 401. This path requires a native foreground gesture.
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
