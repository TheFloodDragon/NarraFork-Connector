use crate::{
    StartupFailure, StartupReason, StartupStage, auth,
    lifecycle::{self, Choice, Close, Request},
    native::{self, NativeEvent},
    os::{self, DesktopState, OsMonitor},
    partition::{Partitions, valid_id},
    preload::{Binding, RenderMode, Reservation, Reservations},
    workspace::{self, Slot},
};
use connector_app::{Engine, LoginState};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tauri::{
    AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
    webview::NewWindowResponse,
};
use uuid::Uuid;
use windows::core::{Interface, PWSTR};

pub type Reply = Result<Value, String>;
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub id: String,
    pub name: String,
    pub url: String,
    pub profile: String,
    pub selected: bool,
    pub auth_epoch: u64,
    pub user_id: Option<String>,
    pub cleanup: Option<String>,
    #[serde(default)]
    pub login_mode: Option<String>,
    #[serde(default)]
    pub login_state: Option<LoginState>,
    #[serde(default)]
    pub verified_at: Option<u64>,
}
impl Server {
    pub(crate) fn web_binding(&self) -> Option<Binding> {
        (self.selected
            && self.cleanup.is_none()
            && valid_id(&self.id)
            && valid_id(&self.profile)
            && self.auth_epoch != 0)
            .then(|| Binding {
                server_id: self.id.clone(),
                auth_epoch: self.auth_epoch,
                profile: self.profile.clone(),
                url: self.url.clone(),
                user_id: self.user_id.clone(),
            })
    }
}
#[derive(Clone)]
pub struct Host {
    pub tx: mpsc::Sender<Job>,
    pub generation: Arc<AtomicU64>,
    pub unlocked: Arc<AtomicBool>,
    manager_ready: Arc<AtomicBool>,
    manager_wanted: Arc<AtomicBool>,
    resident: Arc<AtomicBool>,
    exiting: Arc<AtomicBool>,
    pending_close: Arc<Mutex<std::collections::BTreeSet<String>>>,
    visibility_queued: Arc<AtomicBool>,
    device_write: Arc<Mutex<()>>,
    pub(crate) auth_gate: Arc<Mutex<()>>,
    pub(crate) auth_busy: Arc<AtomicBool>,
    pub(crate) pending_auth: Arc<Mutex<Option<auth::PendingLogin>>>,
    pub(crate) web_consent: Arc<Mutex<auth::WebConsent>>,
    inflight: Arc<AtomicUsize>,
    preloads: Arc<Mutex<Reservations>>,
}
impl Host {
    pub fn active(&self, n: u64) -> bool {
        !self.exiting.load(Ordering::SeqCst)
            && self.unlocked.load(Ordering::SeqCst)
            && self.generation.load(Ordering::SeqCst) == n
    }
    fn manager_call_active(&self, generation: u64, release: bool) -> bool {
        // An unlocked, hidden manager may retire scoped handles, but not perform any other command.
        self.active(generation) && (release || self.manager_wanted.load(Ordering::SeqCst))
    }
    pub(crate) fn preload_current(&self, ticket: &Reservation) -> bool {
        self.preloads
            .lock()
            .is_ok_and(|p| p.current(ticket) && self.active(ticket.generation))
    }
    pub(crate) fn preload_closed(&self, id: &str) {
        if let Ok(mut p) = self.preloads.lock() {
            p.close(id);
        }
    }
    pub(crate) fn clear_preloads(&self) {
        if let Ok(mut p) = self.preloads.lock() {
            p.clear();
        }
    }
    fn visibility(&self) {
        if !self.visibility_queued.swap(true, Ordering::AcqRel) {
            let _ = self.tx.send(Job::Visibility);
        }
    }
    fn want_manager(&self) {
        self.manager_wanted.store(true, Ordering::SeqCst);
        self.resident.store(false, Ordering::SeqCst);
    }
}
pub enum Job {
    Call(Value, u64, mpsc::SyncSender<Value>),
    Native(String, NativeEvent),
    AccountChanged(String),
    CheckWebCandidate(u128, mpsc::SyncSender<bool>),
    Device,
    Visibility,
    CloseWindow {
        label: String,
        hwnd: isize,
        generation: u64,
    },
    Tray(os::tray::Action, u64),
    Pending,
    StopServices,
    Quit(i32),
    #[cfg(feature = "standalone")]
    Hosted(crate::hosted::Event),
}
impl Job {
    fn during_exit(&self) -> bool {
        match self {
            Self::StopServices | Self::Quit(_) => true,
            #[cfg(feature = "standalone")]
            Self::Hosted(_) | Self::Tray(os::tray::Action::Exit, _) => true,
            _ => false,
        }
    }
}
fn envelope(r: Reply) -> Value {
    match r {
        Ok(v) => json!({"ok":true,"data":v}),
        Err(e) => json!({"ok":false,"error":e}),
    }
}
pub fn core(e: &Engine, q: Value, native: bool) -> Reply {
    let raw = if native {
        e.call_native(&q.to_string())
    } else {
        e.call(&q.to_string())
    };
    let v: Value = serde_json::from_str(&raw).map_err(|_| "invalidCoreReply")?;
    if v["ok"] == true {
        Ok(v.get("data").cloned().unwrap_or(Value::Null))
    } else {
        Err(v["error"].as_str().unwrap_or("invalidCoreReply").to_owned())
    }
}
fn login_status_projection(server: &Server, data: &Value) -> Reply {
    if data["authEpoch"].as_u64() != Some(server.auth_epoch) {
        return Err("notVerified".into());
    }
    let verified = data["verified"].as_bool().ok_or("invalidCoreReply")?;
    let allowed = data["legacySocketConsent"]
        .as_bool()
        .ok_or("invalidCoreReply")?;
    let login_mode: Option<String> =
        serde_json::from_value(data["loginMode"].clone()).map_err(|_| "invalidCoreReply")?;
    let login_state: LoginState =
        serde_json::from_value(data["loginState"].clone()).map_err(|_| "invalidCoreReply")?;
    let verified_at: Option<u64> =
        serde_json::from_value(data["verifiedAt"].clone()).map_err(|_| "invalidCoreReply")?;
    if login_mode
        .as_deref()
        .is_some_and(|v| !matches!(v, "web" | "native"))
        || verified_at.is_some_and(|v| v == 0 || v > 253402300799999)
    {
        return Err("invalidCoreReply".into());
    }
    if login_mode != server.login_mode {
        return Err("notVerified".into());
    }
    let hidden = matches!(
        login_state,
        LoginState::Locked | LoginState::Cleanup | LoginState::Mismatch
    );
    let native_enabled = match data.get("nativeEnabled") {
        Some(value) => value.as_bool().ok_or("invalidCoreReply")?,
        None => login_mode.as_deref() == Some("native"),
    };
    Ok(
        json!({"authEpoch":server.auth_epoch,"loginMode":login_mode,"loginState":login_state,
        "nativeEnabled":native_enabled,
        "verifiedAt":if hidden {None} else {verified_at},
        "verified":verified && login_state == LoginState::Verified && native_enabled
            && server.selected && server.cleanup.is_none() && server.user_id.is_some(),
        "legacySocketConsent":allowed}),
    )
}
fn servers(e: &Engine) -> Result<Vec<Server>, String> {
    serde_json::from_value(core(e, json!({"op":"list"}), false)?)
        .map_err(|_| "invalidCoreReply".into())
}
pub fn selected(e: &Engine, id: &str) -> Result<Server, String> {
    servers(e)?
        .into_iter()
        .find(|s| s.id == id && s.selected && s.cleanup.is_none() && valid_id(&s.profile))
        .ok_or_else(|| "notSelected".into())
}
fn trusted(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("tauri.localhost")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.path(), "/" | "/index.html")
        && url.query().is_none()
        && url.fragment().is_none()
}
fn confirm_legacy_streaming(hwnd: windows_sys::Win32::Foundation::HWND, url: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MessageBoxW,
    };
    if hwnd.is_null() {
        return false;
    }
    let text: Vec<_> = format!(
        "Allow legacy WebSocket streaming for this server?\n\n{url}\n\n\
         The legacy connection sends a sign-in credential in the URL query. Server or proxy logs may record it even with HTTPS. HTTP is not encrypted."
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    unsafe {
        MessageBoxW(
            hwnd,
            text.as_ptr(),
            windows_sys::core::w!("NarraFork Connector"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDYES
    }
}
fn reader_number(value: &Value) -> bool {
    value
        .as_u64()
        .is_some_and(|n| (1..(1u64 << 53)).contains(&n))
}
fn narrator_id(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        (1..=128).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}
fn validate(q: &Value) -> Result<&str, &'static str> {
    let obj = q.as_object().ok_or("invalidRequest")?;
    let op = q["op"].as_str().ok_or("invalidRequest")?;
    let fields: &[&str] = match op {
        "edition" | "hosted.status" | "hosted.cancel" | "hosted.start" | "hosted.stop"
        | "hosted.restart" | "list" | "panes" | "paneGeometry" | "takeNotice" | "layout.get"
        | "diagnostics.export" | "network.get" | "focusManager" | "downloads.list"
        | "downloads.clear" => &[],
        "notificationFacts" | "openNotificationSettings" => &[],
        "hosted.install" => &["source"],
        "hosted.configure" => &["host", "port"],
        "downloads.cancel" | "downloads.reveal" => &["id"],
        "sound.preview" => &["kind", "serverId"],
        "network.inspect" if q["url"].as_str().is_some_and(|url| url.len() <= 2048) => &["url"],
        "network.set" => &["proxy", "credentials"],
        "layout.reset" | "restoreLayout" => &["revision"],
        "layout.save" => &["revision", "layout"],
        "layout.savePreset" | "layout.restorePreset" | "layout.removePreset" => {
            &["revision", "slot"]
        }
        "add" => &["url", "name"],
        "rename" => &["serverId", "name"],
        "connect" | "disconnect" | "logout" | "remove" | "nativeLogin" | "nativeRestore"
        | "nativeSyncWeb" | "account.get" | "assets.usage" | "assets.gc" | "assets.clear"
        | "assets.rebuild" | "inbox.list" => &["serverId"],
        "account.configure" => &["serverId", "authEpoch", "startupAutoLogin"],
        "nativeMfa" => &["serverId", "method"],
        "open" => &["serverId", "slot", "mode"],
        "back" | "closePane" | "focusPane" | "detachPane" | "attachTab" => &["paneId"],
        "movePane" => &["paneId", "slot"],
        "tile" => &["ratio"],
        "policy.get" => &["scope", "serverId"],
        "policy.set" => &["scope", "serverId", "expectedRevision", "patch"],
        "policy.reset" => &["scope", "serverId", "expectedRevision"],
        "inbox.view" => &["actionId"],
        "service.status" | "reader.recent" => &["serverId"],
        "reader.open" => &["serverId", "narratorId", "manual"],
        "reader.view" | "reader.page" | "reader.preview" => {
            &["serverId", "narratorId", "paneHandle", "beforeSeq"]
        }
        "reader.release" => &["serverId", "narratorId", "paneHandle"],
        "reader.forget" => &["serverId", "narratorId"],
        "reader.streaming" => &["serverId", "allow"],
        _ => return Err("operationNotAllowed"),
    };
    if obj
        .keys()
        .any(|k| k != "op" && !fields.contains(&k.as_str()))
    {
        return Err("invalidArguments");
    }
    if matches!(op, "account.get" | "account.configure" | "nativeSyncWeb")
        && !q["serverId"].as_str().is_some_and(valid_id)
    {
        return Err("invalidId");
    }
    if op == "account.configure"
        && (!reader_number(&q["authEpoch"]) || !q["startupAutoLogin"].is_boolean())
    {
        return Err("invalidArguments");
    }
    if op == "open"
        && (obj.contains_key("mode")
            && (!matches!(q["mode"].as_str(), Some("tab" | "window")) || obj.contains_key("slot")))
    {
        return Err("invalidArguments");
    }
    if matches!(op, "downloads.cancel" | "downloads.reveal") && !obj.contains_key("id") {
        return Err("invalidId");
    }
    if op == "sound.preview"
        && q["kind"]
            .as_str()
            .and_then(crate::notices::SoundKind::parse)
            .is_none()
    {
        return Err("invalidArguments");
    }
    for key in ["serverId", "paneId", "actionId", "id"] {
        if let Some(v) = obj.get(key) {
            if !v.as_str().is_some_and(valid_id) {
                return Err("invalidId");
            }
        }
    }
    if op.starts_with("reader.") || op == "service.status" {
        let pane = matches!(
            op,
            "reader.view" | "reader.page" | "reader.preview" | "reader.release"
        );
        if !obj.contains_key("serverId") {
            return Err("invalidId");
        }
        if (pane || op == "reader.open" || obj.contains_key("narratorId"))
            && !narrator_id(&q["narratorId"])
        {
            return Err("invalidNarrator");
        }
        if (pane && !reader_number(&q["paneHandle"]))
            || (op == "reader.open" && !q["manual"].is_boolean())
            || (op == "reader.streaming" && !q["allow"].is_boolean())
            || ((op == "reader.page" || obj.contains_key("beforeSeq"))
                && !reader_number(&q["beforeSeq"]))
        {
            return Err("invalidArguments");
        }
    }
    if matches!(
        op,
        "layout.savePreset" | "layout.restorePreset" | "layout.removePreset"
    ) {
        if !q["slot"].as_u64().is_some_and(|n| (1..=8).contains(&n)) {
            return Err("invalidSlot");
        }
    } else if obj.get("slot").is_some_and(|s| s.as_str().is_none()) {
        return Err("invalidSlot");
    }
    if op == "network.set" {
        connector_app::validate_proxy_request(q).map_err(|_| "invalidProxy")?;
    }
    if op == "hosted.install" && !matches!(q["source"].as_str(), Some("github" | "official")) {
        return Err("bootstrapInvalidSource");
    }
    if op == "hosted.configure"
        && (!q["host"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 64)
            || !q["port"]
                .as_u64()
                .is_some_and(|p| (1024..=65535).contains(&p)))
    {
        return Err("invalidHostedConfiguration");
    }
    if q.to_string().len() > 32 * 1024 {
        return Err("requestTooLarge");
    }
    Ok(op)
}
#[tauri::command]
async fn connector(window: WebviewWindow, request: Value) -> Value {
    let host = window.state::<Host>().inner().clone();
    if !host.manager_ready.load(Ordering::Acquire)
        || window.label() != "manager"
        || !window.url().is_ok_and(|u| trusted(&u))
    {
        return envelope(Err("untrustedDocument".into()));
    }
    let op = match validate(&request) {
        Ok(op) => op,
        Err(e) => return envelope(Err(e.into())),
    };
    let generation = host.generation.load(Ordering::SeqCst);
    if !host.manager_call_active(generation, op == "reader.release") {
        return envelope(Err("managerUnavailable".into()));
    }
    if host
        .inflight
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < 24).then_some(n + 1)
        })
        .is_err()
    {
        return envelope(Err("busy".into()));
    }
    let count = host.inflight.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (tx, rx) = mpsc::sync_channel(1);
        let result = host
            .tx
            .send(Job::Call(request, generation, tx))
            .is_ok()
            .then(|| rx.recv().ok())
            .flatten()
            .unwrap_or_else(|| envelope(Err("hostUnavailable".into())));
        count.fetch_sub(1, Ordering::AcqRel);
        result
    })
    .await
    .unwrap_or_else(|_| envelope(Err("hostUnavailable".into())))
}
// Only used by the coordinator thread. A UI event never waits on the coordinator.
fn ui<T: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = tx.send(f());
    })
    .map_err(|_| "uiUnavailable")?;
    rx.recv().map_err(|_| "uiUnavailable".into())
}

// These functions run on the UI thread so native visibility, pane ownership and tray state agree.
fn has_surface(w: &tauri::Window) -> bool {
    w.inner_size().is_ok_and(|s| {
        lifecycle::has_surface(
            w.is_visible().unwrap_or(false),
            w.is_minimized().unwrap_or(true),
            s.width,
            s.height,
        )
    })
}
fn conceal_manager_reader(app: &AppHandle) {
    if let Some(w) = app
        .get_webview_window("manager")
        .filter(|w| w.url().is_ok_and(|u| trusted(&u)))
    {
        let _ = w.eval("window.dispatchEvent(new Event('connector:reader-inactive'))");
    }
}
pub(crate) fn show_manager(app: &AppHandle, host: &Host, downloads: bool) -> bool {
    reveal_manager(app, host, downloads, false)
}
/// A toast must reveal the trusted manager, not a remote tab left selected on tray hide.
pub(crate) fn show_notice_manager(app: &AppHandle, host: &Host) -> bool {
    if !reveal_manager(app, host, false, true) {
        return false;
    }
    // Ask the lifecycle worker to remeasure the real windows. Focus and unminimize
    // can complete asynchronously; no synthetic foreground state is published.
    host.visibility();
    true
}
pub(crate) fn notice_manager_focused(app: &AppHandle) -> bool {
    app.get_webview_window("manager").is_some_and(|w| {
        w.url().is_ok_and(|url| trusted(&url))
            && w.is_visible().unwrap_or(false)
            && !w.is_minimized().unwrap_or(true)
            && w.is_focused().unwrap_or(false)
    })
}
pub(crate) fn notice_ready(app: &AppHandle) {
    if let Some(w) = app
        .get_webview_window("manager")
        .filter(|w| w.url().is_ok_and(|u| trusted(&u)))
    {
        // Focus may have arrived before the online verification finished. Never
        // inject an ID, target, decision result or any other data into the page.
        let _ = w.eval("window.dispatchEvent(new Event('connector:notice-ready'))");
    }
}
fn reveal_manager(app: &AppHandle, host: &Host, downloads: bool, notice: bool) -> bool {
    let generation = host.generation.load(Ordering::SeqCst);
    if !host.manager_ready.load(Ordering::Acquire) || !host.active(generation) {
        return false;
    }
    let Some(w) = app
        .get_webview_window("manager")
        .filter(|w| w.url().is_ok_and(|u| trusted(&u)))
    else {
        return false;
    };
    // Returning from the tray is a reveal, not a request to deselect the open page.
    let returning = host.resident.load(Ordering::Acquire);
    if ((downloads || notice || !returning) && workspace::focus_manager().is_err())
        || !host.active(generation)
    {
        return false;
    }
    host.want_manager();
    if w.show().is_err() || w.unminimize().is_err() {
        return false;
    }
    let _ = w.set_focus(); // Windows can deny a foreground steal; the taskbar window is still recoverable.
    if !host.active(generation) {
        let _ = w.hide();
        return false;
    }
    if let Some(window) = app.get_window(workspace::MANAGER) {
        workspace::relayout(&window);
    }
    if downloads {
        let _ = w.eval("window.dispatchEvent(new Event('connector:open-downloads'))");
    }
    true
}
fn begin_exit(app: &AppHandle, host: &Host) {
    if host.exiting.swap(true, Ordering::SeqCst) {
        return;
    }
    host.manager_ready.store(false, Ordering::Release);
    auth::clear_pending(host, None);
    host.web_consent
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    workspace::lock_visibility(host);
    let _ = host.tx.send(Job::StopServices);
    native::save::forget_all();
    workspace::drop_where(|_| true);
    if let Some(w) = app.get_window("manager") {
        let _ = w.hide();
    }
    let app = app.clone();
    let tx = host.tx.clone();
    native::save::after_cleanup(move |clean| {
        // Keep the recovery icon while a hosted service is completing its shutdown.
        if tx.send(Job::Quit(i32::from(!clean))).is_err() {
            app.exit(1);
        }
    });
}

struct Worker {
    app: AppHandle,
    host: Host,
    engine: Arc<Engine>,
    network: crate::network::BrowserProxy,
    parts: Partitions,
    notices: Option<crate::notices::NoticePump>,
    startup: Mutex<Option<Vec<Server>>>,
    #[cfg(feature = "standalone")]
    hosted: Option<crate::hosted::Hosted>,
    #[cfg(feature = "standalone")]
    auto_open_pid: Mutex<Option<u32>>,
}
fn preload_setting(policy: &Value) -> Option<bool> {
    policy["settings"]["preloadWebPage"]["value"].as_bool()
}
impl Worker {
    fn authorize_preload(&self, binding: &Binding) -> Option<Server> {
        // A retained standalone record is not permission to preload a stopped or replaced service.
        self.require_hosted_ready(&binding.server_id).ok()?;
        let data = core(
            &self.engine,
            json!({"op":"openExistingWeb", "serverId":binding.server_id, "authEpoch":binding.auth_epoch}),
            false,
        )
        .ok()?;
        let server: Server = serde_json::from_value(data).ok()?;
        (server.web_binding().as_ref() == Some(binding)).then_some(server)
    }
    fn preload_allowed(&self, generation: u64) -> bool {
        self.host.active(generation)
            && self.host.manager_ready.load(Ordering::Acquire)
            && self.host.manager_wanted.load(Ordering::Acquire)
            && !self.host.resident.load(Ordering::Acquire)
            && self.network.credentials().is_ok()
            && preload_setting(&self.global_policy()) == Some(true)
    }
    fn reserve_preloads(&self, rows: impl IntoIterator<Item = Server>, generation: u64) {
        if !self.preload_allowed(generation) {
            return;
        }
        let Ok(open) = ui(&self.app, workspace::list) else {
            return;
        };
        for row in rows {
            if !self.host.active(generation) {
                return;
            }
            let Some(binding) = row.web_binding() else {
                continue;
            };
            // All registered panes count, including inactive, loading and failed panes.
            if open.iter().any(|pane| pane.server_id == row.id)
                || !self
                    .host
                    .preloads
                    .lock()
                    .is_ok_and(|p| p.can_reserve(&row.id))
                || self.authorize_preload(&binding).is_none()
            {
                continue;
            }
            if let Ok(mut p) = self.host.preloads.lock() {
                if self.host.active(generation) {
                    p.reserve(binding, generation);
                }
            }
        }
    }
    fn reserve_selected_preloads(&self, generation: u64) {
        if let Ok(rows) = servers(&self.engine) {
            self.reserve_preloads(rows, generation);
        }
    }
    // Taking a reservation does not itself create or navigate a controller.
    fn take_preload(&self) -> Option<(Reservation, Server)> {
        let generation = self.host.generation.load(Ordering::SeqCst);
        while self.host.active(generation) {
            let ticket = self.host.preloads.lock().ok()?.take(generation)?;
            if let Some(server) = self.recheck_preload(&ticket) {
                return Some((ticket, server));
            }
            self.host.preloads.lock().ok()?.discard(&ticket);
        }
        None
    }
    // Recheck the same ticket before starting remote work, not a newly selected login mode.
    fn recheck_preload(&self, ticket: &Reservation) -> Option<Server> {
        if !self.host.preload_current(ticket) || !self.preload_allowed(ticket.generation) {
            return None;
        }
        let open = ui(&self.app, workspace::list).ok()?;
        if open
            .iter()
            .any(|pane| pane.server_id == ticket.binding.server_id)
        {
            return None;
        }
        let server = self.authorize_preload(&ticket.binding)?;
        self.host.preload_current(ticket).then_some(server)
    }
    fn discard_warm(&self, warm: workspace::WarmInfo) {
        if let Ok(mut p) = self.host.preloads.lock() {
            p.discard(&warm.reservation);
        }
        let _ = ui(&self.app, move || workspace::drop_warm(Some(&warm.pane_id)));
    }
    fn cancel_preload_for_open(&self, id: &str) {
        if let Ok(mut p) = self.host.preloads.lock() {
            p.cancel(id);
        }
        if let Ok(Some(warm)) = ui(&self.app, workspace::warm_info)
            && warm.reservation.binding.server_id == id
        {
            self.discard_warm(warm);
        }
    }
    fn keep_warm_within_limit(&self, opens_after: usize, max: usize) {
        if opens_after >= max
            && let Ok(Some(warm)) = ui(&self.app, workspace::warm_info)
        {
            self.discard_warm(warm);
        }
    }
    fn maintain_preload(&self) {
        let generation = self.host.generation.load(Ordering::SeqCst);
        let policy = self.global_policy();
        let limit = policy["settings"]["maxPanes"]["value"]
            .as_u64()
            .unwrap_or(6)
            .clamp(1, 6) as usize;
        let Ok((candidate, count)) = ui(&self.app, || {
            (workspace::warm_info(), workspace::list().len())
        }) else {
            return;
        };
        let allowed = count < limit && self.preload_allowed(generation);
        if let Some(warm) = candidate {
            if allowed && self.recheck_preload(&warm.reservation).is_some() {
                return;
            }
            self.discard_warm(warm);
        }
        if !allowed {
            return;
        }
        let Ok(win) = workspace::make_window(&self.app, workspace::MANAGER) else {
            return;
        };
        while let Some((reservation, server)) = self.take_preload() {
            let id = Uuid::new_v4().simple().to_string();
            let settings = match self.server_policy(&server.id) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let Ok(path) = self.parts.prepare(&server.id, &server.profile, &id) else {
                continue;
            };
            let host = self.host.clone();
            let proxy = self.network.clone();
            let pending_id = id.clone();
            let target = win.clone();
            let bindings = Self::bindings(&settings);
            match ui(&self.app, move || {
                workspace::create_warm(
                    target,
                    host,
                    pending_id,
                    server,
                    &path,
                    reservation,
                    &proxy,
                    bindings,
                )
            }) {
                Ok(Ok(())) => return,
                Ok(Err(_)) => {
                    let _ = self.parts.finished(&id);
                }
                Err(_) => return, // Do not release the partition without proof no controller was started.
            }
        }
    }
    fn update_render_mode(&self) {
        let settings = self.global_policy();
        let mode =
            RenderMode::parse(settings["settings"]["backgroundWebRendering"]["value"].as_str());
        let _ = ui(&self.app, move || workspace::set_render_mode(mode));
    }
    fn hosted_status(&self) -> Reply {
        #[cfg(feature = "standalone")]
        {
            self.hosted
                .as_ref()
                .ok_or("hostedControllerUnavailable")?
                .status()
        }
        #[cfg(not(feature = "standalone"))]
        {
            Err("operationNotAllowed".into())
        }
    }
    fn require_hosted_ready(&self, id: &str) -> Result<(), String> {
        #[cfg(feature = "standalone")]
        {
            let status = self.hosted_status()?;
            let server = self.engine.server(id)?;
            if status["phase"] != "running"
                || status["url"].as_str() != Some(server.url.as_str())
                || !server.selected
                || server.cleanup.is_some()
            {
                return Err("hostedNotReady".into());
            }
        }
        #[cfg(not(feature = "standalone"))]
        let _ = id;
        Ok(())
    }
    fn hosted_request(&self, request: Value) -> Reply {
        #[cfg(feature = "standalone")]
        {
            let stopping = matches!(
                request["op"].as_str(),
                Some("hosted.stop" | "hosted.restart")
            );
            if stopping && !ui(&self.app, workspace::list)?.is_empty() {
                self.confirm("close", None)?;
            }
            if stopping {
                ui(&self.app, || {
                    native::save::forget_all();
                    workspace::drop_where(|_| true);
                })?;
            }
            let reply = self
                .hosted
                .as_ref()
                .ok_or("hostedControllerUnavailable")?
                .request(request)?;
            if stopping {
                self.disconnect_hosted();
                *self
                    .auto_open_pid
                    .lock()
                    .map_err(|_| "hostedControllerUnavailable")? = None;
            }
            Ok(reply)
        }
        #[cfg(not(feature = "standalone"))]
        {
            let _ = request;
            Err("operationNotAllowed".into())
        }
    }
    #[cfg(feature = "standalone")]
    fn disconnect_hosted(&self) {
        // Silent preload is also a service client; retire it before graceful shutdown completes.
        self.host.clear_preloads();
        let _ = ui(&self.app, || workspace::drop_warm(None));
        if let Ok(records) = servers(&self.engine) {
            for record in records.into_iter().filter(|s| s.selected) {
                let _ = core(
                    &self.engine,
                    json!({"op":"disconnect","serverId":record.id}),
                    false,
                );
                self.scope(&record.id);
            }
        }
    }
    #[cfg(feature = "standalone")]
    fn hosted_ready(&self, pid: u32, url: String, version: String) {
        let Ok(status) = self.hosted_status() else {
            return;
        };
        if self.host.exiting.load(Ordering::Acquire)
            || status["phase"] != "running"
            || status["pid"].as_u64() != Some(pid as u64)
            || status["url"].as_str() != Some(url.as_str())
            || status["version"].as_str() != Some(version.as_str())
        {
            return;
        }
        let Ok(_auth) = self.host.auth_gate.lock() else {
            return;
        };
        if let Ok(records) = servers(&self.engine) {
            if let Some(old) = records.first().filter(|s| s.url != url) {
                // A live rebind may keep its PID while retiring every window at the old URL.
                if let Ok(mut opened) = self.auto_open_pid.lock() {
                    *opened = None;
                }
                self.cancel_preload_for_open(&old.id);
                let id = old.id.clone();
                let _ = ui(&self.app, move || {
                    native::save::forget_server(&id);
                    workspace::drop_where(|p| p.server_id == id);
                });
            }
        }
        if let Ok(server) = self.engine.ensure_managed_endpoint(&url) {
            self.scope(&server.id);
            drop(_auth);
            self.maybe_open_hosted();
        }
    }
    #[cfg(feature = "standalone")]
    fn maybe_open_hosted(&self) {
        if !self.host.manager_wanted.load(Ordering::Acquire)
            || !self.host.manager_ready.load(Ordering::Acquire)
            || !self
                .host
                .active(self.host.generation.load(Ordering::Acquire))
        {
            return;
        }
        let Ok(status) = self.hosted_status() else {
            return;
        };
        let Some(pid) = status["pid"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .filter(|_| status["phase"] == "running")
        else {
            return;
        };
        // Explicit logout cleanup may finish after the service's Ready event. Re-select only
        // under the still-current native ownership proof; never reconnect an old arbitrary URL.
        if let Ok(records) = servers(&self.engine) {
            if records.len() == 1
                && !records[0].selected
                && records[0].cleanup.is_none()
                && status["url"].as_str() == Some(records[0].url.as_str())
            {
                if let Some(url) = status["url"].as_str() {
                    if let Ok(server) = self.engine.ensure_managed_endpoint(url) {
                        self.scope(&server.id);
                    }
                }
            }
        }
        let Ok(mut opened) = self.auto_open_pid.lock() else {
            return;
        };
        if *opened == Some(pid) {
            return;
        }
        if !ui(&self.app, workspace::list)
            .unwrap_or_default()
            .is_empty()
        {
            *opened = Some(pid);
            return;
        }
        let Ok(records) = servers(&self.engine) else {
            return;
        };
        let Some(server) = records.into_iter().find(|s| {
            s.selected && s.cleanup.is_none() && status["url"].as_str() == Some(s.url.as_str())
        }) else {
            return;
        };
        if self
            .dispatch(
                json!({"op":"open","serverId":server.id,"mode":"tab"}),
                self.host.generation.load(Ordering::Acquire),
            )
            .is_ok()
        {
            *opened = Some(pid);
        }
    }
    #[cfg(feature = "standalone")]
    fn confirm_forced_hosted_exit(
        &self,
        activity: crate::managed_process::Activity,
        stop_token: u64,
    ) {
        if self.hosted.as_ref().and_then(|h| h.stop_token()) != Some(stop_token)
            || !os::desktop_unlocked()
        {
            return;
        }
        let app = self.app.clone();
        let confirmed = ui(&self.app, move || {
            if !os::desktop_unlocked() {
                return false;
            }
            let window = app
                .get_webview_window("manager")
                .filter(|w| w.url().is_ok_and(|u| trusted(&u)));
            let owner = if let Some(window) = window {
                let _ = window.set_title("NarraFork Connector Standalone · 正在关闭服务");
                let _ = window.show();
                let _ = window.unminimize();
                window.hwnd().map_or(std::ptr::null_mut(), |h| h.0)
            } else {
                std::ptr::null_mut()
            };
            let confirmed =
                os::tray::confirm_forced_service_exit(owner, activity) && os::desktop_unlocked();
            confirmed
        })
        .unwrap_or(false);
        if confirmed && let Some(hosted) = &self.hosted {
            if hosted.force_stop(stop_token).is_ok() {
                let app = self.app.clone();
                let host = self.host.clone();
                let _ = ui(&self.app, move || {
                    if !host.exiting.load(Ordering::Acquire) {
                        begin_exit(&app, &host);
                    }
                });
            }
        }
    }
    fn server_policy(&self, id: &str) -> Reply {
        core(
            &self.engine,
            json!({"op":"policy.get","scope":"server","serverId":id}),
            false,
        )
    }
    fn bindings(settings: &Value) -> native::shortcuts::Bindings {
        let rows = &settings["settings"];
        let keys = [
            "keySave",
            "keySearch",
            "keyNextTab",
            "keyPrevTab",
            "keyCloseTab",
            "keyDownloads",
        ];
        native::shortcuts::Bindings::new(
            rows["shortcutMode"]["value"] == "standard",
            keys.map(|k| rows[k]["value"].as_str().unwrap_or("").to_owned()),
        )
    }
    fn refresh_bindings(&self, only: Option<&str>) {
        let Ok(panes) = ui(&self.app, workspace::list) else {
            return;
        };
        let mut sets = std::collections::BTreeMap::new();
        for pane in panes {
            let id = pane.server_id;
            if !only.is_some_and(|one| one != id) && !sets.contains_key(&id) {
                if let Ok(s) = self.server_policy(&id) {
                    sets.insert(id, Self::bindings(&s));
                }
            }
        }
        let _ = ui(&self.app, move || {
            workspace::for_each_view(|id, view| {
                if let Some(b) = sets.get(id) {
                    view.set_shortcuts(b.clone());
                }
            })
        });
    }
    fn confirm(&self, op: &'static str, srv: Option<Server>) -> Result<(), String> {
        let app = self.app.clone();
        let allowed = ui(&self.app, move || {
            app.get_window("manager")
                .and_then(|w| w.hwnd().ok())
                .is_some_and(|h| crate::workspace_actions::confirm(h.0, op, srv.as_ref()))
        })?;
        if allowed {
            Ok(())
        } else {
            Err("cancelled".into())
        }
    }
    fn reader_status(&self, server: &Server) -> Reply {
        let data = core(
            &self.engine,
            json!({"op":"service.status","serverId":server.id}),
            false,
        )?;
        login_status_projection(server, &data)
    }
    fn reader_streaming(&self, server: Server, allow: bool, generation: u64) -> Reply {
        if self.reader_status(&server)?["verified"] != true {
            return Err("notVerified".into());
        }
        if allow {
            // The native confirmation is bound to this selected account epoch. JavaScript cannot
            // lend its previous confirmation to a new account after a sign-in or device change.
            let app = self.app.clone();
            let host = self.host.clone();
            let url = server.url.clone();
            let consent = ui(&self.app, move || {
                host.active(generation)
                    && app
                        .get_window("manager")
                        .filter(|w| w.is_visible().unwrap_or(false))
                        .and_then(|w| w.hwnd().ok())
                        .is_some_and(|h| confirm_legacy_streaming(h.0, &url))
            })?;
            if !consent {
                return Err("cancelled".into());
            }
        }
        if !self.host.active(generation) || !self.host.manager_wanted.load(Ordering::SeqCst) {
            return Err("managerUnavailable".into());
        }
        let current = selected(&self.engine, &server.id)?;
        if current.auth_epoch != server.auth_epoch || current.user_id != server.user_id {
            return Err("notVerified".into());
        }
        core(
            &self.engine,
            json!({"op":"service.streaming","serverId":server.id,"authEpoch":server.auth_epoch,"allow":allow}),
            true,
        )
    }
    fn restore_layout(&self, revision: u64, generation: u64) -> Reply {
        if !self.host.active(generation) {
            return Err("deviceLocked".into());
        }
        if !ui(&self.app, workspace::list)?.is_empty() {
            return Err("workspaceNotEmpty".into());
        }
        let latest = || core(&self.engine, json!({"op":"layout.get"}), false);
        let snapshot = latest()?;
        let plan = crate::workspace_actions::Restore::parse(&snapshot, revision)?;
        let mut created = std::collections::BTreeSet::<String>::new();
        let mut focus = None;
        let mut active_tab = None;
        let result = (|| -> Reply {
            for place in &plan.slots {
                if !self.host.active(generation) || latest()? != snapshot {
                    return Err("layout_withheld".into());
                }
                if selected(&self.engine, &place.server)?.user_id.is_none() {
                    return Err("unverified_layout_context".into());
                }
                let mut open = json!({"op":"open","serverId":place.server});
                if place.main_tab {
                    open["mode"] = json!("tab");
                } else {
                    open["slot"] = json!(place.slot);
                }
                self.dispatch(open, generation)?;
                let rows = ui(&self.app, workspace::list)?;
                let p = rows
                    .into_iter()
                    .find(|p| !created.contains(&p.pane_id) && p.server_id == place.server)
                    .ok_or("paneClosed")?;
                created.insert(p.pane_id.clone());
                if place.detached && !p.detached {
                    self.dispatch(json!({"op":"detachPane","paneId":p.pane_id}), generation)?;
                }
                if plan.active_tab == Some(place.key) {
                    active_tab = Some(p.pane_id.clone());
                }
                if plan.focus == Some(place.key) {
                    focus = Some(p.pane_id);
                }
            }
            if latest()? != snapshot || !self.host.active(generation) {
                return Err("layout_withheld".into());
            }
            if plan.slots.iter().any(|p| !p.main_tab && !p.detached) {
                self.dispatch(json!({"op":"tile","ratio":plan.ratio}), generation)?;
            }
            if let Some(active) = active_tab {
                self.dispatch(json!({"op":"focusPane","paneId":active}), generation)?;
            }
            if let Some(p) = focus {
                let _ = self.dispatch(json!({"op":"focusPane","paneId":p}), generation);
            } else if plan.active_tab.is_some() {
                self.dispatch(json!({"op":"focusManager"}), generation)?;
            }
            Ok(json!({"restored":created.len(),"revision":revision}))
        })();
        if result.is_err() {
            let _ = ui(&self.app, move || {
                workspace::drop_where(|p| created.contains(&p.pane_id))
            });
        }
        result
    }
    fn dispatch(&self, q: Value, generation: u64) -> Reply {
        let op = validate(&q)?;
        let id = q["serverId"].as_str().unwrap_or("");
        let pane = q["paneId"].as_str().unwrap_or("").to_owned();
        if cfg!(feature = "standalone")
            && matches!(op, "add" | "rename" | "remove" | "disconnect" | "connect")
        {
            return Err("managedServerOnly".into());
        }
        if cfg!(feature = "standalone")
            && matches!(op, "open" | "nativeLogin" | "nativeRestore" | "nativeMfa")
        {
            self.require_hosted_ready(id)?;
        }
        match op {
            "edition" => Ok(json!({"standalone":cfg!(feature = "standalone")})),
            "hosted.status" => self.hosted_status(),
            "hosted.install" | "hosted.cancel" | "hosted.configure" | "hosted.start"
            | "hosted.stop" | "hosted.restart" => self.hosted_request(q),
            "panes" => Ok(json!(ui(&self.app, workspace::list)?)),
            "downloads.list" | "downloads.clear" | "downloads.cancel" | "downloads.reveal" => {
                let host = self.host.clone();
                let generation = host.generation.load(Ordering::Acquire);
                let task = q["id"].as_str().map(str::to_owned);
                let clear = op == "downloads.clear";
                let reveal = op == "downloads.reveal";
                ui(&self.app, move || -> Reply {
                    if !host.active(generation) {
                        return Err("deviceLocked".into());
                    }
                    if let Some(task) = task {
                        if reveal {
                            native::save::reveal(&task)?
                        } else {
                            native::save::cancel_task(&task)?
                        };
                        Ok(Value::Null)
                    } else if clear {
                        native::save::clear();
                        Ok(Value::Null)
                    } else {
                        Ok(native::save::list())
                    }
                })?
            }
            "focusManager" => {
                ui(&self.app, workspace::focus_manager)??;
                Ok(Value::Null)
            }
            "notificationFacts" => Ok(json!(os::notification_diagnostics())),
            "openNotificationSettings" => {
                let host = self.host.clone();
                ui(&self.app, move || -> Reply {
                    if !host.manager_call_active(generation, false) || !os::notification_unlocked()
                    {
                        return Err("managerUnavailable".into());
                    }
                    os::open_notification_settings()
                        .map_err(|_| "notificationSettingsUnavailable")?;
                    Ok(Value::Null)
                })?
            }
            "sound.preview" => {
                let kind = q["kind"]
                    .as_str()
                    .and_then(crate::notices::SoundKind::parse)
                    .ok_or("invalidArguments")?;
                if let Some(pump) = &self.notices {
                    pump.preview(q["serverId"].as_str(), kind)
                } else {
                    Ok(json!({"status":"unavailable"}))
                }
            }
            "takeNotice" => Ok(self
                .notices
                .as_ref()
                .and_then(|n| n.take())
                .unwrap_or(Value::Null)),
            "open" => {
                if !self.host.active(generation) {
                    return Err("deviceLocked".into());
                }
                self.network.credentials()?;
                auth::switch_pending(&self.host, id);
                let resp = core(&self.engine, json!({"op":"open","serverId":id}), false)?;
                let s: Server =
                    serde_json::from_value(resp.clone()).map_err(|_| "invalidCoreReply")?;
                if s.id != id
                    || !s.selected
                    || s.cleanup.is_some()
                    || !valid_id(&s.profile)
                    || s.auth_epoch == 0
                {
                    return Err("notSelected".into());
                }
                let binding = s.web_binding().ok_or("notSelected")?;
                if q.get("mode").is_none() && q.get("slot").is_none() {
                    let wanted = binding.clone();
                    if let Some(pane) = ui(&self.app, move || {
                        workspace::existing_page(&wanted, generation)
                    })? {
                        ui(&self.app, move || workspace::focus(&pane))??;
                        self.cancel_preload_for_open(id);
                        self.scope(id);
                        return Ok(resp);
                    }
                }
                let views = ui(&self.app, workspace::list)?;
                let settings = self.server_policy(id)?;
                let bindings = Self::bindings(&settings);
                let limit = settings["settings"]["maxPanes"]["value"]
                    .as_u64()
                    .unwrap_or(6)
                    .clamp(1, 6) as usize;
                if views.len() >= limit {
                    return Err("paneLimit".into());
                }
                let slot = Slot::parse(q["slot"].as_str())?;
                let legacy = q.get("slot").is_some();
                let mode = if legacy {
                    "split".to_owned()
                } else if let Some(mode) = q["mode"].as_str() {
                    mode.to_owned()
                } else {
                    settings["settings"]["openMode"]["value"]
                        .as_str()
                        .filter(|v| matches!(*v, "tab" | "window"))
                        .ok_or("invalidCoreReply")?
                        .to_owned()
                };
                let detached = mode == "window"
                    || (legacy
                        && views
                            .iter()
                            .any(|p| !p.detached && !p.main_tab && p.slot == slot));
                let window_label = |ticket: &str| {
                    if detached {
                        format!("detached-{ticket}")
                    } else if !legacy {
                        workspace::MANAGER.to_owned()
                    } else {
                        workspace::WORK.to_owned()
                    }
                };
                if let Some(warm) = ui(&self.app, workspace::warm_info)?.filter(|w| {
                    w.reservation.generation == generation && binding == w.reservation.binding
                }) && self.recheck_preload(&warm.reservation).is_some()
                {
                    let label = window_label(&warm.pane_id);
                    let target = workspace::make_window(&self.app, &label)?;
                    let reservation = warm.reservation.clone();
                    let server = s.clone();
                    let warm_bindings = Self::bindings(&settings);
                    let adopted = ui(&self.app, move || {
                        workspace::adopt_warm(target, &reservation, server, slot, warm_bindings)
                    })?;
                    if adopted == Ok(true) {
                        self.cancel_preload_for_open(id);
                        self.scope(id);
                        return Ok(resp);
                    }
                    self.discard_warm(warm);
                    let handle = self.app.clone();
                    let _ = ui(&self.app, move || {
                        if label != workspace::MANAGER
                            && !workspace::has_panes(&label)
                            && let Some(w) = handle.get_window(&label)
                        {
                            let _ = w.destroy();
                        }
                    });
                    adopted?;
                }
                // An explicit open wins over queued or unrelated warm work at the pane limit.
                self.cancel_preload_for_open(id);
                self.keep_warm_within_limit(views.len() + 1, limit);
                let ticket = Uuid::new_v4().simple().to_string();
                let label = window_label(&ticket);
                let win = workspace::make_window(&self.app, &label)?;
                let path = self.parts.prepare(id, &s.profile, &ticket)?;
                let host = self.host.clone();
                let closing = ticket.clone();
                let proxy = self.network.clone();
                if let Err(e) = ui(&self.app, move || {
                    workspace::create(
                        win, host, ticket, s, slot, &path, generation, &proxy, bindings,
                    )
                })? {
                    let label_to_drop = label.clone();
                    let handle = self.app.clone();
                    let _ = ui(&self.app, move || {
                        workspace::drop_where(|p| p.pane_id == closing);
                        if label_to_drop != workspace::MANAGER
                            && !workspace::list().iter().any(|p| {
                                if label_to_drop == workspace::WORK {
                                    !p.detached && !p.main_tab
                                } else {
                                    p.pane_id == closing
                                }
                            })
                        {
                            if let Some(w) = handle.get_window(&label_to_drop) {
                                let _ = w.destroy();
                            }
                        }
                    });
                    return Err(e.into());
                }
                self.scope(id);
                Ok(resp)
            }
            "closePane" => {
                self.confirm("close", None)?;
                let closed = ui(&self.app, move || {
                    let old = workspace::list().into_iter().find(|p| p.pane_id == pane);
                    workspace::close_where(|p| p.pane_id == pane);
                    old
                })?
                .ok_or("paneClosed")?;
                self.scope(&closed.server_id);
                Ok(Value::Null)
            }
            "focusPane" | "back" => {
                let focus = op == "focusPane";
                if focus
                    && let Some(target) = ui(&self.app, workspace::list)?
                        .into_iter()
                        .find(|p| p.pane_id == pane)
                {
                    auth::switch_pending(&self.host, &target.server_id);
                }
                ui(&self.app, move || {
                    if focus {
                        workspace::focus(&pane)
                    } else {
                        workspace::back(&pane)
                    }
                })??;
                Ok(Value::Null)
            }
            "tile" => {
                let ratio = match q.get("ratio") {
                    None => 50,
                    Some(n) => n
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or("invalidRatio")?,
                };
                ui(&self.app, move || workspace::tile(ratio))??;
                Ok(Value::Null)
            }
            "movePane" | "detachPane" | "attachTab" => {
                let before = ui(&self.app, workspace::list)?
                    .into_iter()
                    .find(|p| p.pane_id == pane)
                    .ok_or("paneClosed")?;
                let (label, slot) = if op == "detachPane" {
                    if before.detached {
                        return Ok(Value::Null);
                    }
                    (format!("detached-{}", Uuid::new_v4().simple()), before.slot)
                } else if op == "attachTab" {
                    (workspace::MANAGER.to_owned(), before.slot)
                } else {
                    (workspace::WORK.to_owned(), Slot::parse(q["slot"].as_str())?)
                };
                let w = workspace::make_window(&self.app, &label)?;
                let detachable = op == "detachPane";
                ui(&self.app, move || {
                    let result = workspace::move_to(&pane, w.clone(), slot);
                    // A late focus or layout failure can follow a successful reparent.
                    // Only discard the new HWND when it does not own a controller.
                    if detachable && result.is_err() && !workspace::has_panes(w.label()) {
                        let _ = w.destroy();
                    }
                    result
                })??;
                Ok(Value::Null)
            }
            "disconnect" | "logout" | "remove" => {
                let srv = servers(&self.engine)?
                    .into_iter()
                    .find(|s| s.id == id)
                    .ok_or("unknownServer")?;
                let action = match op {
                    "disconnect" => "disconnect",
                    "remove" => "remove",
                    _ => "logout",
                };
                if op != "disconnect"
                    || ui(&self.app, workspace::list)?
                        .iter()
                        .any(|p| p.server_id == id)
                {
                    self.confirm(action, Some(srv))?;
                }
                let _guard = self.host.auth_gate.lock().map_err(|_| "hostUnavailable")?;
                // Revoke before mutating the binding, including if core fails after deselecting.
                if let Ok(mut p) = self.host.preloads.lock() {
                    p.cancel(id);
                }
                auth::clear_pending(&self.host, Some(id));
                self.host
                    .web_consent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|(server, _, _, _), _| server != id);
                // A disconnect may persist before service teardown fails. Retire the
                // native jobs and their launch surfaces even if the reply never arrives.
                let sid = id.to_owned();
                ui(&self.app, move || {
                    native::save::forget_server(&sid);
                    workspace::drop_where(|p| p.server_id == sid)
                })?;
                let resp = core(&self.engine, q.clone(), false)?;
                if let Ok(mut p) = self.host.preloads.lock() {
                    p.deselect(id);
                }
                let srv: Server =
                    serde_json::from_value(resp.clone()).map_err(|_| "invalidCoreReply")?;
                self.scope(id);
                if let Some(n) = &self.notices {
                    n.refresh();
                }
                if op != "disconnect" {
                    self.cleanup(&srv);
                    self.retry_pending();
                }
                Ok(resp)
            }
            "connect" => {
                let was_unselected = self.engine.server(id).is_ok_and(|s| !s.selected);
                let r = core(&self.engine, q.clone(), false)?;
                self.scope(id);
                if was_unselected
                    && let Ok(row) = serde_json::from_value::<Server>(r.clone())
                    && row.id == id
                {
                    self.reserve_preloads([row], generation);
                }
                Ok(r)
            }
            "paneGeometry" => ui(&self.app, workspace::geometry_state),
            "policy.set" | "policy.reset" => {
                let global = q["scope"] == "global";
                let before = if global && q["patch"].get("preloadWebPage").is_some() {
                    preload_setting(&self.global_policy())
                } else {
                    None
                };
                let saved = core(&self.engine, q.clone(), false);
                if let Some(notices) = &self.notices {
                    // Revocation must not wait for another outbox poll or device event.
                    notices.refresh();
                }
                if global {
                    // Core can report a reconcile error after persisting settings; only a successful
                    // enable arms work, but an already-persisted disable must still revoke work.
                    let after = saved
                        .as_ref()
                        .ok()
                        .and_then(preload_setting)
                        .or_else(|| preload_setting(&self.global_policy()));
                    match after {
                        Some(true) if before == Some(false) && saved.is_ok() => {
                            if let Ok(mut p) = self.host.preloads.lock() {
                                p.begin_round();
                            }
                            self.reserve_selected_preloads(generation);
                        }
                        Some(true) => (),
                        _ => self.host.clear_preloads(),
                    }
                }
                let saved = saved?;
                if op == "policy.reset"
                    || q["patch"].as_object().is_some_and(|p| {
                        p.keys()
                            .any(|k| k.starts_with("key") || k == "shortcutMode")
                    })
                {
                    self.refresh_bindings(q["serverId"].as_str());
                }
                Ok(saved)
            }
            "restoreLayout" => {
                self.restore_layout(q["revision"].as_u64().ok_or("invalidRevision")?, generation)
            }
            "inbox.view" => crate::workspace_actions::view_challenge(core(&self.engine, q, false)?),
            "service.status" => self.reader_status(&selected(&self.engine, id)?),
            "reader.streaming" => self.reader_streaming(
                selected(&self.engine, id)?,
                q["allow"].as_bool().ok_or("invalidArguments")?,
                generation,
            ),
            "nativeSyncWeb" => {
                let server = selected(&self.engine, id)?;
                self.require_hosted_ready(id)?;
                if !notice_manager_focused(&self.app) {
                    return Err("nativeGestureRequired".into());
                }
                let host = self.host.clone();
                let engine = self.engine.clone();
                ui(&self.app, move || -> Reply {
                    if !host.active(generation) {
                        return Err("deviceLocked".into());
                    }
                    let pane = workspace::list().into_iter().find(|p| {
                        p.server_id == server.id
                            && p.auth_epoch == server.auth_epoch
                            && p.error.is_none()
                    });
                    let Some(pane) = pane else {
                        return Ok(json!({"status":"originalSite"}));
                    };
                    workspace::focus(&pane.pane_id).map_err(str::to_owned)?;
                    let mut scheduled = false;
                    workspace::for_each_view(|id, view| {
                        if id == server.id {
                            view.bind_session(host.clone(), engine.clone(), &server);
                            scheduled |= view.retry_session();
                        }
                    });
                    Ok(json!({"status":if scheduled {"syncing"} else {"originalSite"}}))
                })?
            }
            "account.configure" => {
                let saved = core(&self.engine, q.clone(), false)?;
                if q["startupAutoLogin"] == false {
                    auth::clear_pending(&self.host, Some(id));
                }
                Ok(saved)
            }
            "nativeLogin" | "nativeMfa" | "nativeRestore" => Err("nativeGestureRequired".into()),
            _ => core(&self.engine, q, false),
        }
    }
    fn retry_pending(&self) {
        let tx = self.host.tx.clone();
        thread::spawn(move || {
            for t in [1200, 3000, 9000] {
                thread::sleep(Duration::from_millis(t));
                if tx.send(Job::Pending).is_err() {
                    break;
                }
            }
        });
    }
    fn scope(&self, id: &str) {
        if let Ok(v) = servers(&self.engine) {
            if let Some(s) = v.into_iter().find(|s| s.id == id) {
                let sid = s.id.clone();
                let server = s.clone();
                let host = self.host.clone();
                let engine = self.engine.clone();
                let n = ui(&self.app, move || {
                    workspace::for_each_view(|id, view| {
                        if id == server.id {
                            view.bind_session(host.clone(), engine.clone(), &server);
                        }
                    });
                    workspace::visible_panes_for(&sid)
                })
                .unwrap_or(0);
                let _ = core(
                    &self.engine,
                    json!({"op":"device.scope","serverId":s.id,"selected":s.selected,"visiblePanes":n,"authEpoch":s.auth_epoch}),
                    true,
                );
            }
        }
    }
    fn cleanup(&self, s: &Server) {
        if s.cleanup.is_none() || !valid_id(&s.id) || !valid_id(&s.profile) {
            return;
        }
        if os::cleanup(&s.profile).is_err() || self.parts.erase(&s.id, &s.profile).is_err() {
            return;
        }
        let _ = core(
            &self.engine,
            json!({"op":"cleaned","serverId":s.id,"profile":s.profile,"authEpoch":s.auth_epoch}),
            true,
        );
    }
    fn pending(&self) {
        if let Ok(ss) = servers(&self.engine) {
            for s in ss.iter().filter(|s| s.cleanup.is_some()) {
                self.cleanup(s);
            }
        }
    }
    fn maybe_startup_login(&self) {
        if !self.host.manager_ready.load(Ordering::Acquire)
            || !self.host.manager_wanted.load(Ordering::Acquire)
            || !self
                .host
                .active(self.host.generation.load(Ordering::SeqCst))
            || !notice_manager_focused(&self.app)
        {
            return;
        }
        let Ok(mut pending) = self.startup.lock() else {
            return;
        };
        let Some(rows) = pending.as_ref() else {
            return;
        };
        if rows.is_empty()
            || auth::startup(
                self.app.clone(),
                self.host.clone(),
                self.engine.clone(),
                rows.clone(),
            )
        {
            *pending = None;
        }
    }
    fn lifecycle(&self) {
        auth::prune_pending(&self.host, &self.engine);
        let locked = !self.host.unlocked.load(Ordering::SeqCst);
        if let Some(n) = &self.notices {
            n.refresh();
        }
        let rows = servers(&self.engine).unwrap_or_default();
        let ids: Vec<_> = rows
            .iter()
            .filter(|s| s.selected)
            .map(|s| s.id.clone())
            .collect();
        let app = self.app.clone();
        let host = self.host.clone();
        let (foreground, counts) = ui(&self.app, move || {
            // A source page may close itself or disappear during a move. Unless the user chose
            // residence, restore the local manager when the last recoverable taskbar window goes away.
            if !locked
                && !host.exiting.load(Ordering::Acquire)
                && !host.resident.load(Ordering::Acquire)
                && !host.manager_wanted.load(Ordering::Acquire)
                && !app
                    .windows()
                    .values()
                    .any(|w| w.is_visible().unwrap_or(false))
            {
                show_manager(&app, &host, false);
            }
            let fg = !locked && app.windows().values().any(has_surface);
            let counts: std::collections::BTreeMap<_, _> = ids
                .into_iter()
                .map(|id| {
                    let count = if fg {
                        workspace::visible_panes_for(&id)
                    } else {
                        0
                    };
                    (id, count)
                })
                .collect();
            (fg, counts)
        })
        .unwrap_or_default();
        let mut facts = os::device_facts();
        let notifications = os::notification_facts();
        let _gate = self
            .host
            .device_write
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let locked =
            !self.host.unlocked.load(Ordering::SeqCst) || self.host.exiting.load(Ordering::SeqCst);
        facts["op"] = json!("device.update");
        facts["locked"] = json!(locked);
        facts["foreground"] = json!(!locked && foreground);
        facts["eligible"] = json!(!locked && notifications.elevated == Some(false));
        facts["notificationPermission"] = json!(
            !locked
                && notifications.native_delivery_enabled
                && notifications.app_permission == Some(true)
        );
        let _ = core(&self.engine, facts, true);
        for s in rows.into_iter().filter(|s| s.selected) {
            let n = if locked {
                0
            } else {
                counts.get(&s.id).copied().unwrap_or(0)
            };
            let _ = core(
                &self.engine,
                json!({"op":"device.scope","serverId":s.id,"selected":true,"visiblePanes":n,"authEpoch":s.auth_epoch}),
                true,
            );
            let host = self.host.clone();
            let engine = self.engine.clone();
            let _ = ui(&self.app, move || {
                workspace::for_each_view(|id, view| {
                    if id == s.id {
                        view.bind_session(host.clone(), engine.clone(), &s);
                    }
                })
            });
        }
        drop(_gate);
        self.maybe_startup_login();
    }
    fn global_policy(&self) -> Value {
        core(
            &self.engine,
            json!({"op":"policy.get","scope":"global"}),
            false,
        )
        .unwrap_or_default()
    }
    fn sync_tray(&self) {
        let pause = self.global_policy()["settings"]["pauseAll"]["value"].as_bool();
        let _ = ui(&self.app, move || os::tray::set_paused(pause));
    }
    fn close_window(&self, label: String, hwnd: isize, generation: u64) {
        let app = self.app.clone();
        let host = self.host.clone();
        let settings = self.global_policy();
        let keep = settings["settings"]["keepRunningOnClose"]["value"]
            .as_bool()
            .unwrap_or(false);
        let ask = settings["settings"]["askOnClose"]["value"]
            .as_bool()
            .unwrap_or(true);
        let target = label.clone();
        let Ok(Some(choice)) = ui(&self.app, move || {
            let label = target;
            let w = app.get_window(&label)?;
            if !host.active(generation)
                || !w.is_visible().unwrap_or(false)
                || !w.hwnd().is_ok_and(|h| h.0 as isize == hwnd)
            {
                return None;
            }
            let other = app
                .windows()
                .values()
                .any(|win| win.label() != label && win.is_visible().unwrap_or(false));
            let tray = os::tray::ready();
            let active = native::save::has_active();
            let choice = match lifecycle::close_request(other, tray, keep, ask) {
                Request::Apply(action) => Choice::once(action),
                Request::Ask {
                    background,
                    prefer_background,
                } => os::tray::ask_close(hwnd as _, background, prefer_background, active),
            };
            (host.active(generation) && choice.action != Close::Cancel).then_some(choice)
        }) else {
            return;
        };
        if let Some(keep) = choice.remembered_keep() {
            // Use the revision the dialog was opened against. Never replay a stale affirmative
            // choice over preferences edited while the user was deciding, and save before exit.
            if !self.host.active(generation) {
                return;
            }
            let saved = settings["revision"].as_u64().is_some_and(|revision| core(&self.engine,
                json!({"op":"policy.set","scope":"global","expectedRevision":revision,"patch":{"keepRunningOnClose":keep,"askOnClose":false}}), false).is_ok());
            if !saved {
                let app = self.app.clone();
                let host = self.host.clone();
                let target = label.clone();
                let _ = ui(&self.app, move || {
                    if host.active(generation)
                        && app
                            .get_window(&target)
                            .and_then(|w| w.hwnd().ok())
                            .is_some_and(|h| h.0 as isize == hwnd)
                    {
                        os::tray::preference_not_saved(hwnd as _);
                    }
                });
                return;
            }
        }
        let app = self.app.clone();
        let host = self.host.clone();
        let _ = ui(&self.app, move || {
            let Some(w) = app.get_window(&label) else {
                return;
            };
            if !host.active(generation)
                || !w.is_visible().unwrap_or(false)
                || !w.hwnd().is_ok_and(|h| h.0 as isize == hwnd)
            {
                return;
            }
            let other = app
                .windows()
                .values()
                .any(|win| win.label() != label && win.is_visible().unwrap_or(false));
            if (choice.action == Close::Window) != other {
                return;
            }
            match choice.action {
                Close::Cancel => return,
                Close::Exit => begin_exit(&app, &host),
                Close::Background => {
                    if !os::tray::ready() || w.hide().is_err() {
                        return;
                    }
                    host.manager_wanted.store(false, Ordering::SeqCst);
                    conceal_manager_reader(&app);
                    host.resident.store(true, Ordering::SeqCst);
                    host.clear_preloads();
                    workspace::drop_warm(None);
                    workspace::relayout(&w);
                    host.visibility();
                }
                Close::Window => {
                    let tray = os::tray::ready();
                    if label == "manager" {
                        if !tray && other {
                            workspace::drop_window(&label);
                            let _ = w.minimize(); // no tray: preserve the local manager as a taskbar recovery surface
                            conceal_manager_reader(&app);
                            host.visibility();
                            return;
                        }
                        host.manager_wanted.store(false, Ordering::SeqCst);
                        if w.hide().is_err() {
                            host.want_manager();
                            return;
                        }
                        conceal_manager_reader(&app);
                    }
                    host.resident.store(false, Ordering::SeqCst);
                    workspace::drop_window(&label);
                    if label != "manager"
                        && app
                            .get_window(&label)
                            .is_some_and(|win| win.hwnd().is_ok_and(|h| h.0 as isize == hwnd))
                    {
                        let _ = w.destroy(); // Also close an empty or not-yet-populated workspace window.
                    }
                    host.visibility();
                }
            }
        });
    }
    fn tray(&self, action: os::tray::Action, generation: u64) {
        use os::tray::Action;
        if self.host.exiting.load(Ordering::Acquire) {
            #[cfg(feature = "standalone")]
            if action == Action::Exit {
                if let Some(token) = self.hosted.as_ref().and_then(|h| h.stop_token()) {
                    self.confirm_forced_hosted_exit(
                        crate::managed_process::Activity::Unknown,
                        token,
                    );
                }
            }
            return;
        }
        let host = self.host.clone();
        let app = self.app.clone();
        match action {
            Action::Lost => {
                host.want_manager(); // also persist this intent until unlock if Explorer restarted while locked
                let _ = ui(&self.app, move || {
                    if host.unlocked.load(Ordering::SeqCst) && !show_manager(&app, &host, false) {
                        begin_exit(&app, &host); // no recovery icon and no usable window
                    }
                });
            }
            Action::Manager | Action::Downloads if host.active(generation) => {
                let _ = ui(&self.app, move || {
                    if host.active(generation) {
                        show_manager(&app, &host, action == Action::Downloads);
                    }
                });
            }
            Action::SetPause(value) if host.active(generation) => {
                let settings = self.global_policy();
                if let Some(rev) = settings["revision"].as_u64() {
                    let _ = core(
                        &self.engine,
                        json!({"op":"policy.set","scope":"global","expectedRevision":rev,"patch":{"pauseAll":value}}),
                        false,
                    );
                }
                self.sync_tray();
            }
            Action::Exit => {
                let _ = ui(&self.app, move || {
                    let active = native::save::has_active();
                    let changes = !workspace::list().is_empty();
                    // Never parent a modal to the hidden manager: it must be reachable from the taskbar.
                    let owner = app
                        .windows()
                        .into_values()
                        .find(has_surface)
                        .and_then(|w| w.hwnd().ok())
                        .map_or(std::ptr::null_mut(), |h| h.0);
                    if (!active && !changes) || os::tray::confirm_exit(owner, active) {
                        begin_exit(&app, &host);
                    }
                });
            }
            _ => (),
        }
    }
    fn popup(&self, opener: String, nonce: u128) {
        let result = (|| -> Result<(), String> {
            let host = self.host.clone();
            let source = opener.clone();
            let (previous, epoch) = ui(&self.app, move || {
                workspace::popup_context(&host, &source, nonce)
            })??;
            let server = selected(&self.engine, &previous.id)?;
            if server.auth_epoch == 0
                || server.auth_epoch != previous.auth_epoch
                || server.profile != previous.profile
                || server.url != previous.url
            {
                return Err("popupExpired".into());
            }
            let settings = self.server_policy(&server.id)?;
            let bindings = Self::bindings(&settings);
            let limit = settings["settings"]["maxPanes"]["value"]
                .as_u64()
                .unwrap_or(6)
                .clamp(1, 6) as usize;
            let count = ui(&self.app, workspace::list)?.len();
            if count >= limit {
                return Err("paneLimit".into());
            }
            self.keep_warm_within_limit(count + 1, limit);
            let ticket = Uuid::new_v4().simple().to_string();
            let path = self.parts.prepare(&server.id, &server.profile, &ticket)?;
            let win = match workspace::make_window(&self.app, &format!("popup-{ticket}")) {
                Ok(win) => win,
                Err(error) => {
                    let _ = self.parts.finished(&ticket);
                    return Err(error.into());
                }
            };
            let cleanup = win.clone();
            let host = self.host.clone();
            let child = ticket.clone();
            match ui(&self.app, move || {
                workspace::create_popup(
                    win, host, opener, nonce, child, server, &path, epoch, bindings,
                )
            }) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => {
                    // create_popup guarantees this Err preceded asynchronous COM creation.
                    let _ = self.parts.finished(&ticket);
                    let _ = cleanup.destroy();
                    Err(error.into())
                }
                Err(error) => {
                    // An unavailable UI cannot prove whether the closure already ran.
                    let _ = cleanup.destroy();
                    Err(error)
                }
            }
        })();
        if result.is_err() {
            let _ = ui(&self.app, move || native::popup::reject(nonce));
        }
    }
    fn native(&self, id: String, event: NativeEvent) {
        match event {
            NativeEvent::PopupRequested(nonce) => self.popup(id, nonce),
            NativeEvent::Shortcut(action) => {
                use native::shortcuts::Action;
                let host = self.host.clone();
                let app = self.app.clone();
                let _ = ui(&self.app, move || {
                    if !workspace::source_visible(&host, &id) {
                        return;
                    }
                    match action {
                        Action::Save | Action::Search => {
                            let _ = workspace::page_shortcut(&id, action);
                        }
                        Action::NextTab | Action::PrevTab => {
                            let _ =
                                workspace::cycle_tab(Some(&id), matches!(action, Action::NextTab));
                        }
                        Action::Downloads => {
                            show_manager(&app, &host, true);
                        }
                        Action::CloseTab => {
                            let generation = host.generation.load(Ordering::Acquire);
                            let owner = app
                                .windows()
                                .into_values()
                                .find(|w| w.is_focused().unwrap_or(false));
                            if owner.and_then(|w| w.hwnd().ok()).is_some_and(|h| {
                                crate::workspace_actions::confirm(h.0, "close", None)
                            }) && host.active(generation)
                            {
                                workspace::close_where(|p| p.pane_id == id);
                                host.visibility();
                            }
                        }
                        Action::Unavailable => {
                            let _ = workspace::shortcut_unavailable(&id);
                        }
                    }
                });
            }
            NativeEvent::ZoomChanged(factor) => {
                let host = self.host.clone();
                let _ = ui(&self.app, move || {
                    if workspace::source_visible(&host, &id) {
                        let _ = workspace::zoom_changed(&id, factor);
                    }
                });
            }
            NativeEvent::ExternalRequested(nonce) => {
                if let Ok(all) = servers(&self.engine) {
                    let mounts = all.into_iter().map(|s| s.url).collect::<Vec<_>>();
                    let host = self.host.clone();
                    let _ = ui(&self.app, move || {
                        workspace::launch_external(&host, &id, nonce, &mounts)
                    });
                }
            }
            NativeEvent::BrowserStarted(pid) => {
                let result = self.parts.started(&id, pid);
                if let Ok(Some(warm)) = ui(&self.app, workspace::warm_info)
                    && warm.pane_id == id
                    && (result.is_err() || self.recheck_preload(&warm.reservation).is_none())
                {
                    self.discard_warm(warm);
                    self.maintain_preload();
                    return;
                }
                let host = self.host.clone();
                let _ = ui(&self.app, move || {
                    let r = result.and_then(|_| workspace::navigate(&host, &id));
                    if let Err(e) = r {
                        workspace::fail(&id, e)
                    }
                });
            }
            NativeEvent::Ready => {
                let sid = ui(&self.app, move || {
                    workspace::ready(&id);
                    workspace::list()
                        .into_iter()
                        .find(|p| p.pane_id == id)
                        .map(|p| p.server_id)
                })
                .ok()
                .flatten();
                if let Some(s) = sid {
                    self.scope(&s)
                }
            }
            NativeEvent::Failed(why) => {
                let host = self.host.clone();
                let _ = ui(&self.app, move || {
                    let owner = workspace::list().into_iter().find(|p| {
                        p.pane_id == id
                            && p.error.is_none()
                            && workspace::source_visible(&host, &id)
                    });
                    workspace::fail(&id, why);
                    owner
                })
                .map(|owner| {
                    if let (Some(p), Some(pump)) = (owner, &self.notices) {
                        pump.local_event(
                            &p.server_id,
                            p.auth_epoch,
                            crate::notices::SoundKind::Error,
                        );
                    }
                });
                self.lifecycle();
            }
            NativeEvent::DownloadFailed(why) => {
                let host = self.host.clone();
                let app = self.app.clone();
                let owner = ui(&self.app, move || {
                    workspace::download_failed(&id, why);
                    let owner = workspace::list()
                        .into_iter()
                        .find(|p| p.pane_id == id && workspace::source_visible(&host, &id));
                    if owner.is_some()
                        && show_manager(&app, &host, true)
                        && let Some(w) = app
                            .get_webview_window("manager")
                            .filter(|w| w.url().is_ok_and(|u| trusted(&u)))
                    {
                        // An enum-only reason is queried separately through downloads.list.
                        let _ =
                            w.eval("window.dispatchEvent(new Event('connector:download-failed'))");
                    }
                    owner
                })
                .ok()
                .flatten();
                if let (Some(p), Some(pump)) = (owner, &self.notices) {
                    pump.local_event(&p.server_id, p.auth_epoch, crate::notices::SoundKind::Error);
                }
            }
            NativeEvent::DownloadCompleted => {
                let host = self.host.clone();
                let owner = ui(&self.app, move || {
                    workspace::download_completed(&id);
                    workspace::list()
                        .into_iter()
                        .find(|p| p.pane_id == id && workspace::source_visible(&host, &id))
                })
                .ok()
                .flatten();
                if let (Some(p), Some(pump)) = (owner, &self.notices) {
                    pump.local_event(
                        &p.server_id,
                        p.auth_epoch,
                        crate::notices::SoundKind::Download,
                    );
                }
            }
            NativeEvent::DownloadStarted => {
                let host = self.host.clone();
                let app = self.app.clone();
                let generation = host.generation.load(Ordering::Acquire);
                let _ = ui(&self.app, move || {
                    if host.active(generation) && host.manager_ready.load(Ordering::Acquire) {
                        if let Some(w) = app
                            .get_webview_window("manager")
                            .filter(|w| w.url().is_ok_and(|u| trusted(&u)))
                        {
                            let _ = w.eval(
                                "window.dispatchEvent(new Event('connector:download-started'))",
                            );
                        }
                    }
                });
            }
            NativeEvent::CloseRequested => {
                let _ = ui(&self.app, move || {
                    workspace::close_where(|p| p.pane_id == id)
                });
                self.lifecycle();
            }
            NativeEvent::BrowserExited => {
                let _ = self.parts.finished(&id);
                if let Ok(Some(warm)) = ui(&self.app, workspace::warm_info)
                    && warm.pane_id == id
                {
                    self.discard_warm(warm);
                }
                self.pending();
            }
        }
    }
    fn pump(&self, rx: mpsc::Receiver<Job>, startup_generation: u64) -> i32 {
        self.pending();
        self.sync_tray();
        self.lifecycle();
        // Before processing calls, the engine's selected rows can only come from startup restore.
        self.reserve_selected_preloads(startup_generation);
        self.update_render_mode();
        self.maintain_preload();
        #[cfg(feature = "standalone")]
        let mut pending_exit: Option<i32> = None;
        for job in rx {
            if self.host.exiting.load(Ordering::Acquire) && !job.during_exit() {
                if let Job::Call(_, _, reply) = job {
                    let _ = reply.send(envelope(Err("hostUnavailable".into())));
                }
                continue;
            }
            match job {
                Job::Call(q, generation, reply) => {
                    if !self
                        .host
                        .manager_call_active(generation, q["op"] == "reader.release")
                    {
                        let _ = reply.send(envelope(Err("managerUnavailable".into())));
                        continue;
                    }
                    if matches!(
                        q["op"].as_str(),
                        Some("nativeLogin" | "nativeRestore" | "nativeMfa")
                    ) {
                        if cfg!(feature = "standalone") {
                            if let Err(error) =
                                self.require_hosted_ready(q["serverId"].as_str().unwrap_or(""))
                            {
                                let _ = reply.send(envelope(Err(error)));
                                continue;
                            }
                        }
                        auth::start(
                            self.app.clone(),
                            self.host.clone(),
                            self.engine.clone(),
                            q,
                            None,
                            move |r| {
                                let _ = reply.send(envelope(r));
                            },
                        );
                    } else {
                        let policy_changed =
                            matches!(q["op"].as_str(), Some("policy.set" | "policy.reset"))
                                && q["scope"] == "global";
                        let preload_changed = policy_changed
                            || matches!(
                                q["op"].as_str(),
                                Some(
                                    "connect"
                                        | "open"
                                        | "closePane"
                                        | "disconnect"
                                        | "logout"
                                        | "remove"
                                        | "restoreLayout"
                                )
                            );
                        let result = self.dispatch(q, generation);
                        if policy_changed {
                            // The core may commit preferences before reporting a later reconcile error.
                            self.update_render_mode();
                            if result.is_ok() {
                                self.sync_tray();
                            }
                        }
                        let _ = reply.send(envelope(result));
                        if preload_changed {
                            self.maintain_preload();
                        }
                    }
                }
                Job::Native(id, e) => {
                    self.native(id, e);
                    if matches!(
                        e,
                        NativeEvent::Failed(_)
                            | NativeEvent::BrowserExited
                            | NativeEvent::CloseRequested
                    ) {
                        self.maintain_preload();
                    }
                }
                Job::CheckWebCandidate(nonce, reply) => {
                    let fallback = reply.clone();
                    if ui(&self.app, move || native::session::recheck(nonce, reply)).is_err() {
                        let _ = fallback.send(false);
                    }
                }
                Job::AccountChanged(id) => {
                    self.scope(&id);
                    let app = self.app.clone();
                    let host = self.host.clone();
                    let generation = host.generation.load(Ordering::SeqCst);
                    let _ = ui(&self.app, move || {
                        if host.active(generation)
                            && host.manager_ready.load(Ordering::Acquire)
                            && let Some(w) = app
                                .get_webview_window("manager")
                                .filter(|w| w.url().is_ok_and(|u| trusted(&u)))
                        {
                            let _ = w.eval(
                                "window.dispatchEvent(new Event('connector:account-changed'))",
                            );
                        }
                    });
                    self.lifecycle();
                }
                Job::Device => {
                    self.lifecycle();
                    #[cfg(feature = "standalone")]
                    self.maybe_open_hosted();
                }
                Job::Visibility => {
                    self.host.visibility_queued.store(false, Ordering::Release);
                    self.lifecycle();
                }
                Job::CloseWindow {
                    label,
                    hwnd,
                    generation,
                } => {
                    self.close_window(label.clone(), hwnd, generation);
                    self.maintain_preload();
                    self.host
                        .pending_close
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&label);
                }
                Job::Tray(action, generation) => self.tray(action, generation),
                Job::Pending => {
                    self.pending();
                    #[cfg(feature = "standalone")]
                    self.maybe_open_hosted();
                }
                Job::StopServices => {
                    self.engine.shutdown();
                    #[cfg(feature = "standalone")]
                    if let Some(hosted) = &self.hosted {
                        let _ = hosted.shutdown();
                    }
                }
                Job::Quit(code) => {
                    self.engine.shutdown();
                    #[cfg(feature = "standalone")]
                    {
                        if let Some(hosted) = &self.hosted {
                            if let Some(clean) = hosted.settled_exit() {
                                return code.max(i32::from(!clean));
                            }
                            pending_exit = Some(code);
                            if hosted.shutdown().is_err() {
                                return 1;
                            }
                            continue;
                        }
                        return code;
                    }
                    #[cfg(not(feature = "standalone"))]
                    return code;
                }
                #[cfg(feature = "standalone")]
                Job::Hosted(event) => match event {
                    crate::hosted::Event::Ready { pid, url, version } => {
                        self.hosted_ready(pid, url, version);
                    }
                    crate::hosted::Event::Unavailable => {
                        if !self.hosted_status().is_ok_and(|s| s["phase"] == "running") {
                            self.disconnect_hosted();
                        }
                    }
                    crate::hosted::Event::Stopped { clean } => {
                        let _ = clean;
                        self.disconnect_hosted();
                        if let Some(code) = pending_exit {
                            if let Some(current_clean) =
                                self.hosted.as_ref().and_then(|h| h.settled_exit())
                            {
                                return code.max(i32::from(!current_clean));
                            }
                        }
                    }
                    crate::hosted::Event::StopDelayed {
                        activity,
                        stop_token,
                    } => self.confirm_forced_hosted_exit(activity, stop_token),
                },
            }
        }
        1
    }
}
fn prove_manager(
    view: tauri::webview::PlatformWebview,
    expected: &Path,
) -> Result<(), StartupFailure> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Environment7, ICoreWebView2Settings3,
    };
    let env = view
        .environment()
        .cast::<ICoreWebView2Environment7>()
        .map_err(|error| {
            StartupFailure::capture(
                StartupStage::ManagerEnvironment,
                StartupReason::Unsupported,
                &error,
            )
        })?;
    let mut p = PWSTR::null();
    let result = unsafe { env.UserDataFolder(&mut p) };
    // Own the allocation even when the COM call fails after setting its out pointer.
    let allocation = webview2_com::CoTaskMemPWSTR::from(p);
    result.map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerUserData,
            StartupReason::Unverified,
            &error,
        )
    })?;
    if p.is_null() {
        return Err(StartupFailure::new(
            StartupStage::ManagerUserData,
            StartupReason::Unverified,
        ));
    }
    let got = unsafe { windows::core::PCWSTR(p.0).to_string() }.map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerUserData,
            StartupReason::Unverified,
            &error,
        )
    })?;
    drop(allocation);
    verify_manager_directory(Path::new(&got), expected)?;
    let controller = view.controller();
    // The native content inset is expressed in DPI-aware logical pixels. Keep browser
    // zoom from changing only the local chrome; Windows display scaling still applies.
    let settings = unsafe { controller.CoreWebView2() }
        .and_then(|view| unsafe { view.Settings() })
        .map_err(|error| {
            StartupFailure::capture(
                StartupStage::ManagerSettings,
                StartupReason::Unavailable,
                &error,
            )
        })?;
    unsafe { settings.SetIsZoomControlEnabled(false) }.map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerSettings,
            StartupReason::Unavailable,
            &error,
        )
    })?;
    let settings = settings.cast::<ICoreWebView2Settings3>().map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerSettings,
            StartupReason::Unsupported,
            &error,
        )
    })?;
    unsafe { settings.SetAreBrowserAcceleratorKeysEnabled(false) }.map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerSettings,
            StartupReason::Unavailable,
            &error,
        )
    })?;
    unsafe { controller.SetZoomFactor(1.0) }.map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerZoom,
            StartupReason::Unavailable,
            &error,
        )
    })?;
    Ok(())
}

fn verify_manager_directory(actual: &Path, expected: &Path) -> Result<(), StartupFailure> {
    let actual = std::fs::canonicalize(actual).map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerReportedDirectory,
            StartupReason::Unavailable,
            &error,
        )
    })?;
    let expected = std::fs::canonicalize(expected).map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerExpectedDirectory,
            StartupReason::Unavailable,
            &error,
        )
    })?;
    if actual != expected {
        return Err(StartupFailure::new(
            StartupStage::ManagerDirectory,
            StartupReason::DirectoryMismatch,
        ));
    }
    Ok(())
}
fn start(app: AppHandle, host: Host, rx: mpsc::Receiver<Job>) -> Result<(), StartupFailure> {
    if !native::runtime_allowed() {
        return Err("unsafeWebViewConfiguration".into());
    }
    let mode = crate::profile::ProductMode::current();
    if mode.is_standalone() != (app.config().identifier == "app.narrafork.connector.standalone") {
        return Err("productProfileMismatch".into());
    }
    // Shell known-folder lookup belongs on the initialized UI apartment, not this worker.
    // Resolve only this product's root; Standalone must not depend on LocalAppData first.
    let path_app = app.clone();
    let raw_product_root = ui(&app, move || mode.data_root(&path_app))??;
    let product_root = crate::profile::resolve_product_root(&raw_product_root)?;
    #[cfg(feature = "standalone")]
    let Some(standalone_paths) = crate::profile::location::open(&product_root, || {
        let default = product_root.clone();
        ui(&app, move || crate::profile::location::choose(&default))?
    })?
    else {
        app.exit(0);
        return Ok(());
    };
    #[cfg(feature = "standalone")]
    let client_root = standalone_paths.client.clone();
    #[cfg(not(feature = "standalone"))]
    let client_root = product_root;
    let manager_dir = if mode.is_standalone() {
        "webview"
    } else {
        "manager"
    };
    let parts = match Partitions::open_with_manager_dir(&client_root, manager_dir) {
        Ok(parts) => parts,
        Err(error)
            if error.is_already_running()
                && std::env::args_os().len() == 1
                && os::tray::reopen_existing(&client_root) =>
        {
            app.exit(0);
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    // A secondary launch can still reopen the lock owner without creating a new Runtime.
    // Inspect loader options on the UI STA, just like the actual browser environment.
    ui(&app, native::check_startup_runtime)??;
    // Only the lock owner registers the COM factory and the activation window.
    let early = crate::notices::early();
    let tray_root = client_root.clone();
    let tray_host = host.clone();
    let tray_ready = ui(&app, move || {
        os::tray::install(&tray_root, move |action| {
            let generation = tray_host.generation.load(Ordering::SeqCst);
            let _ = tray_host.tx.send(Job::Tray(action, generation));
        })
    })?;
    let engine = {
        let key = os::proxy_settings_key().ok();
        let key = key
            .as_ref()
            .and_then(|bytes| bytes.as_slice().try_into().ok());
        let engine = if mode.is_standalone() {
            Engine::open_single_server(&client_root.join("core"), key)
        } else {
            Engine::open_with_proxy_key(&client_root.join("core"), key)
        }
        .map_err(|code| StartupFailure::local(StartupStage::Core, &code))?;
        Arc::new(engine)
    };
    #[cfg(feature = "standalone")]
    let hosted = {
        let hosted_host = host.clone();
        Some(
            crate::hosted::Hosted::open(standalone_paths, move |event| {
                let _ = hosted_host.tx.send(Job::Hosted(event));
            })
            .map_err(|code| StartupFailure::local(StartupStage::Core, &code))?,
        )
    };
    // WebView2 caches environment options per user-data folder. Capture active routing before
    // creating even the manager environment; network.set only changes the next app start.
    let network = crate::network::BrowserProxy::from_engine(&engine)
        .map_err(|code| StartupFailure::local(StartupStage::Network, &code))?;
    // An initially locked/unknown desktop or any intervening lock voids this startup opportunity.
    let startup_generation = host.generation.load(Ordering::SeqCst);
    let h = host.clone();
    let a = app.clone();
    let e = engine.clone();
    let monitor = OsMonitor::start(move |event| {
        if h.exiting.load(Ordering::Acquire) {
            return;
        }
        if event.state != DesktopState::Unlocked {
            auth::clear_pending(&h, None);
            h.web_consent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            workspace::lock_visibility(&h);
            let local = a.clone();
            let monitor_host = h.clone();
            let _ = a.run_on_main_thread(move || {
                if event.reason == os::DesktopReason::MonitorLost {
                    begin_exit(&local, &monitor_host);
                    return;
                }
                native::save::forget_all();
                workspace::drop_where(|_| true);
                if let Some(w) = local.get_webview_window("manager") {
                    let _ = w.hide();
                    conceal_manager_reader(&local);
                    let _ = w.navigate(
                        url::Url::parse("https://tauri.localhost/index.html").expect("bundled URL"),
                    );
                }
            });
            let _gate = h.device_write.lock().unwrap_or_else(|e| e.into_inner());
            let _ = core(
                &e,
                json!({"op":"device.update","locked":true,"foreground":false,"eligible":false}),
                true,
            );
        } else {
            h.unlocked.store(true, Ordering::SeqCst);
            if let Some(w) = a.get_webview_window("manager") {
                let _ = w.navigate(
                    url::Url::parse("https://tauri.localhost/index.html").expect("bundled URL"),
                );
            }
        }
        let _ = h.tx.send(Job::Device);
    })
    .map_err(|error| {
        StartupFailure::capture(StartupStage::Desktop, StartupReason::Unavailable, &error)
    })?;
    if monitor.state() == DesktopState::Unknown && !tray_ready {
        return Err("noRecoverySurface".into());
    }
    // OsMonitor publishes its registered initial observation before returning. Don't overwrite a newer lock event.
    let visible = host.clone();
    let dir = parts.manager();
    let win = WebviewWindowBuilder::new(&app, "manager", WebviewUrl::App("index.html".into()))
        .title(if cfg!(feature = "standalone") {
            "NarraFork Connector Standalone"
        } else {
            "NarraFork Connector"
        })
        .inner_size(1120., 760.)
        .min_inner_size(480., 360.)
        .visible(false)
        .data_directory(dir.clone())
        .use_https_scheme(true)
        .additional_browser_args(network.arguments())
        .disable_drag_drop_handler()
        .devtools(false)
        .on_navigation(trusted)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_page_load(move |w, p| {
            if p.event() == tauri::webview::PageLoadEvent::Finished
                && trusted(p.url())
                && visible.manager_ready.load(Ordering::Acquire)
                && visible.manager_wanted.load(Ordering::Acquire)
                && visible.unlocked.load(Ordering::SeqCst)
            {
                let _ = w.show();
            }
        })
        .build()
        .map_err(|error| {
            StartupFailure::capture(
                StartupStage::ManagerCreate,
                StartupReason::Unavailable,
                &error,
            )
        })?;
    let (ok, checked) = mpsc::sync_channel(1);
    win.with_webview(move |v| {
        let _ = ok.send(prove_manager(v, &dir));
    })
    .map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerVerify,
            StartupReason::Unverified,
            &error,
        )
    })?;
    checked.recv().map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerVerify,
            StartupReason::Unavailable,
            &error,
        )
    })??;
    host.manager_ready.store(true, Ordering::Release);
    win.navigate(
        "https://tauri.localhost/index.html"
            .parse()
            .map_err(|error| {
                StartupFailure::capture(
                    StartupStage::ManagerNavigate,
                    StartupReason::Unavailable,
                    &error,
                )
            })?,
    )
    .map_err(|error| {
        StartupFailure::capture(
            StartupStage::ManagerNavigate,
            StartupReason::Unavailable,
            &error,
        )
    })?;
    if host.unlocked.load(Ordering::SeqCst) {
        let manager = win.clone();
        let h = host.clone();
        ui(&app, move || {
            if h.unlocked.load(Ordering::SeqCst) && h.manager_wanted.load(Ordering::Acquire) {
                manager.show().map_err(|error| {
                    StartupFailure::capture(
                        StartupStage::ManagerShow,
                        StartupReason::Unavailable,
                        &error,
                    )
                })?;
            }
            Ok::<(), StartupFailure>(())
        })??;
    }
    let notices = crate::notices::start(app.clone(), engine.clone(), host.clone(), early);
    let exit = app.clone();
    let startup = auth::startup_candidates(&engine, servers(&engine).unwrap_or_default());
    let worker = Worker {
        app,
        host,
        engine,
        network,
        parts,
        notices,
        startup: Mutex::new(Some(startup)),
        #[cfg(feature = "standalone")]
        hosted,
        #[cfg(feature = "standalone")]
        auto_open_pid: Mutex::new(None),
    };
    let code = worker.pump(rx, startup_generation);
    drop(worker);
    drop(monitor);
    let _ = ui(&exit, os::tray::remove);
    exit.exit(code);
    Ok(())
}
pub fn run() -> Result<(), StartupFailure> {
    let (tx, rx) = mpsc::channel();
    let host = Host {
        tx,
        generation: Arc::new(AtomicU64::new(1)),
        unlocked: Arc::new(AtomicBool::new(false)),
        manager_ready: Arc::new(AtomicBool::new(false)),
        manager_wanted: Arc::new(AtomicBool::new(true)),
        resident: Arc::new(AtomicBool::new(false)),
        exiting: Arc::new(AtomicBool::new(false)),
        pending_close: Default::default(),
        visibility_queued: Default::default(),
        device_write: Default::default(),
        auth_gate: Default::default(),
        pending_auth: Default::default(),
        web_consent: Default::default(),
        auth_busy: Default::default(),
        inflight: Arc::new(AtomicUsize::new(0)),
        preloads: Default::default(),
    };
    tauri::Builder::default()
        .manage(host.clone())
        .invoke_handler(tauri::generate_handler![connector])
        .setup(move |app| {
            let handle = app.handle().clone();
            thread::Builder::new()
                .name("connector-host".into())
                .spawn(move || {
                    let h = handle.clone();
                    if let Err(failure) = start(handle, host, rx) {
                        crate::startup_error(&failure);
                        h.exit(1);
                    }
                })
                .map_err(|error| {
                    StartupFailure::capture(
                        StartupStage::Worker,
                        StartupReason::Unavailable,
                        &error,
                    )
                })?;
            Ok(())
        })
        .on_window_event(|w, event| {
            let host = w.state::<Host>();
            let label = w.label();
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let generation = host.generation.load(Ordering::SeqCst);
                    if let Ok(hwnd) = w.hwnd() {
                        if host.active(generation)
                            && host
                                .pending_close
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(label.into())
                            && host
                                .tx
                                .send(Job::CloseWindow {
                                    label: label.into(),
                                    hwnd: hwnd.0 as isize,
                                    generation,
                                })
                                .is_err()
                        {
                            w.app_handle().exit(1);
                        }
                    }
                }
                WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::Moved(_) => {
                    workspace::relayout(w);
                    if !matches!(event, WindowEvent::Moved(_)) {
                        host.visibility();
                    }
                }
                WindowEvent::Focused(focused) => {
                    if *focused && has_surface(w) {
                        workspace::note_window_focus(w);
                    } else {
                        workspace::relayout(w);
                    }
                    if label == "manager"
                        && *focused
                        && host.unlocked.load(Ordering::SeqCst)
                        && has_surface(w)
                    {
                        host.want_manager();
                    }
                    host.visibility();
                }
                WindowEvent::Destroyed if label == "manager" => begin_exit(w.app_handle(), &host),
                WindowEvent::Destroyed => host.visibility(),
                _ => (),
            }
        })
        .build(tauri::generate_context!())
        .map_err(|error| {
            StartupFailure::capture(StartupStage::Host, StartupReason::Unavailable, &error)
        })?
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                // An unexpectedly destroyed last HWND must not bypass cancellation / writer cleanup.
                // Our final app.exit(code), including a secondary-launch acknowledgement, has Some(code).
                api.prevent_exit();
                begin_exit(app, app.state::<Host>().inner());
            }
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_directory_mismatch_is_not_a_generic_startup_failure() {
        let expected = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        assert!(verify_manager_directory(expected.path(), expected.path()).is_ok());
        let failure = verify_manager_directory(other.path(), expected.path()).unwrap_err();
        assert_eq!(
            failure,
            StartupFailure::new(
                StartupStage::ManagerDirectory,
                StartupReason::DirectoryMismatch,
            ),
        );
        assert!(
            !failure
                .to_string()
                .contains(&expected.path().display().to_string())
        );
        assert!(
            !failure
                .to_string()
                .contains(&other.path().display().to_string())
        );
    }

    #[test]
    fn manager_directory_io_failure_keeps_the_failing_stage() {
        let root = tempfile::tempdir().unwrap();
        let absent = root.path().join("not-created");
        let expected = verify_manager_directory(root.path(), &absent).unwrap_err();
        let reported = verify_manager_directory(&absent, root.path()).unwrap_err();
        assert!(
            expected
                .to_string()
                .starts_with("MANAGER_EXPECTED_DIRECTORY:UNAVAILABLE")
        );
        assert!(
            reported
                .to_string()
                .starts_with("MANAGER_REPORTED_DIRECTORY:UNAVAILABLE")
        );
        assert!(!expected.to_string().contains("not-created"));
        assert!(!reported.to_string().contains("not-created"));
    }
    #[test]
    fn manager_is_only_fixed_bundled_document() {
        assert!(trusted(
            &url::Url::parse("https://tauri.localhost/index.html").unwrap()
        ));
        for u in [
            "http://tauri.localhost/",
            "https://tauri.localhost/file",
            "https://tauri.localhost/?a=1",
            "https://tauri.localhost:1234/",
            "https://localhost/",
            "https://name@tauri.localhost/",
        ] {
            assert!(!trusted(&url::Url::parse(u).unwrap()));
        }
    }
    #[test]
    fn standalone_data_location_is_not_a_renderer_option() {
        assert_eq!(
            validate(&json!({"op":"hosted.install", "source":"github"})),
            Ok("hosted.install")
        );
        for q in [
            json!({"op":"hosted.install","source":"official","path":"C:\\other"}),
            json!({"op":"hosted.configure","host":"127.0.0.1","port":7778,"dataRoot":"other"}),
            json!({"op":"hosted.start","home":"other"}),
            json!({"op":"edition","directory":"other"}),
        ] {
            assert_eq!(validate(&q), Err("invalidArguments"));
        }
    }
    #[test]
    fn manager_network_commands_accept_only_shared_proxy_configuration() {
        assert_eq!(validate(&json!({"op":"network.get"})), Ok("network.get"));
        assert_eq!(
            validate(&json!({"op":"network.inspect","url":"http://[::1]/nf/"})),
            Ok("network.inspect")
        );
        for q in [
            json!({"op":"network.inspect"}),
            json!({"op":"network.inspect","url":true}),
            json!({"op":"network.inspect","url":"x".repeat(2049)}),
            json!({"op":"network.inspect","url":"http://public.example/","warnHttp":false}),
        ] {
            assert!(validate(&q).is_err());
        }
        assert_eq!(
            validate(&json!({"op":"network.set","proxy":{"mode":"direct"}})),
            Ok("network.set")
        );
        assert_eq!(
            validate(
                &json!({"op":"network.set","proxy":{"mode":"socks5","host":"::1","port":1080}})
            ),
            Ok("network.set")
        );
        assert_eq!(
            validate(&json!({
                "op":"network.set","proxy":{"mode":"http","host":"proxy","port":80},
                "credentials":{"username":"fixture","password":"fixture"}
            })),
            Ok("network.set")
        );
        for q in [
            json!({"op":"network.set"}),
            json!({"op":"network.get","proxy":{"mode":"direct"}}),
            json!({"op":"network.set","proxy":{"mode":"direct"},"activeProxy":{"mode":"direct"}}),
            json!({"op":"network.set","proxy":{"mode":"direct","password":"hidden"}}),
            json!({"op":"network.set","proxy":{"mode":"direct"},"credentials":{"username":"fixture","password":"fixture"}}),
            json!({"op":"network.set","proxy":{"mode":"http","host":"proxy","port":80},"credentials":{"username":"fixture:name","password":"fixture"}}),
            json!({"op":"network.set","proxy":{"mode":"http","host":"proxy --no-proxy-server","port":80}}),
        ] {
            assert!(validate(&q).is_err());
        }
    }
    fn login_fixture() -> (Server, Value) {
        let server: Server = serde_json::from_value(json!({"id":"a".repeat(32),"profile":"b".repeat(32),
            "name":"Fixture","url":"https://fixture.invalid/mount/","selected":true,"authEpoch":7,
            "userId":"old-subject","cleanup":null,"loginMode":"native","loginState":"unverified","verifiedAt":1700000000000u64})).unwrap();
        let data = json!({"authEpoch":7,"loginMode":"native","loginState":"unverified","verifiedAt":1700000000000u64,
            "verified":false,"legacySocketConsent":false});
        (server, data)
    }
    #[test]
    fn login_list_preserves_the_snapshot_but_never_uses_user_id_as_current_proof() {
        let (server, data) = login_fixture();
        assert_eq!(server.login_state, Some(LoginState::Unverified));
        assert_eq!(server.verified_at, Some(1700000000000));
        let status = login_status_projection(&server, &data).unwrap();
        assert_eq!(status["loginState"], "unverified");
        assert_eq!(status["verified"], false);
        assert_eq!(status["verifiedAt"], data["verifiedAt"]);
        let mut verified = data;
        verified["loginState"] = json!("verified");
        verified["verified"] = json!(true);
        assert_eq!(
            login_status_projection(&server, &verified).unwrap()["verified"],
            true
        );
        let mut missing = server;
        missing.user_id = None;
        assert_eq!(
            login_status_projection(&missing, &verified).unwrap()["verified"],
            false
        );
    }
    #[test]
    fn login_status_hides_private_history_and_requires_the_current_mode_and_epoch() {
        let (server, original) = login_fixture();
        for state in ["locked", "cleanup", "mismatch"] {
            let mut data = original.clone();
            data["loginState"] = json!(state);
            data["verified"] = json!(true);
            let projected = login_status_projection(&server, &data).unwrap();
            assert_eq!(projected["verifiedAt"], Value::Null);
            assert_eq!(projected["verified"], false);
        }
        let mut data = original.clone();
        data["authEpoch"] = json!(8);
        assert_eq!(
            login_status_projection(&server, &data).unwrap_err(),
            "notVerified"
        );
        data = original.clone();
        data["loginMode"] = json!("web");
        assert_eq!(
            login_status_projection(&server, &data).unwrap_err(),
            "notVerified"
        );
        for patch in [
            json!({"loginMode":true}),
            json!({"loginState":"signedIn"}),
            json!({"verifiedAt":-1}),
            json!({"verifiedAt":0}),
            json!({"verifiedAt":253402300800000u64}),
        ] {
            let mut data = original.clone();
            for (key, value) in patch.as_object().unwrap() {
                data[key] = value.clone();
            }
            assert_eq!(
                login_status_projection(&server, &data).unwrap_err(),
                "invalidCoreReply"
            );
        }
        let mut web = server;
        web.login_mode = Some("web".into());
        let mut data = original;
        data["loginMode"] = json!("web");
        data["loginState"] = json!("webUnknown");
        data["verified"] = json!(true);
        assert_eq!(
            login_status_projection(&web, &data).unwrap()["verified"],
            false
        );
    }
    #[test]
    fn manager_reader_commands_keep_scope_and_consent_narrow() {
        let id = "0123456789abcdef0123456789abcdef";
        for (op, q) in [
            (
                "reader.open",
                json!({"op":"reader.open","serverId":id,"narratorId":"thread_1","manual":false}),
            ),
            (
                "reader.view",
                json!({"op":"reader.view","serverId":id,"narratorId":"thread_1","paneHandle":1}),
            ),
            (
                "reader.page",
                json!({"op":"reader.page","serverId":id,"narratorId":"thread_1","paneHandle":1,"beforeSeq":5}),
            ),
            (
                "reader.preview",
                json!({"op":"reader.preview","serverId":id,"narratorId":"thread_1","paneHandle":1,"beforeSeq":5}),
            ),
            (
                "reader.release",
                json!({"op":"reader.release","serverId":id,"narratorId":"thread_1","paneHandle":1}),
            ),
            ("reader.recent", json!({"op":"reader.recent","serverId":id})),
            (
                "reader.forget",
                json!({"op":"reader.forget","serverId":id,"narratorId":"thread_1"}),
            ),
            ("reader.forget", json!({"op":"reader.forget","serverId":id})),
            (
                "reader.streaming",
                json!({"op":"reader.streaming","serverId":id,"allow":true}),
            ),
            (
                "service.status",
                json!({"op":"service.status","serverId":id}),
            ),
        ] {
            assert_eq!(validate(&q), Ok(op), "{q}");
        }
        for q in [
            json!({"op":"reader.open","serverId":id,"narratorId":"thread_1"}),
            json!({"op":"reader.open","serverId":id,"narratorId":"https://example.invalid/","manual":true}),
            json!({"op":"reader.view","serverId":id,"narratorId":"thread_1"}),
            json!({"op":"reader.page","serverId":id,"narratorId":"thread_1","paneHandle":1}),
            json!({"op":"reader.page","serverId":id,"narratorId":"thread_1","paneHandle":1,"beforeSeq":0}),
            json!({"op":"reader.preview","serverId":id,"narratorId":"thread_1","paneHandle":1u64 << 53}),
            json!({"op":"reader.release","serverId":id,"narratorId":"thread_1","paneHandle":1,"beforeSeq":5}),
            json!({"op":"reader.recent"}),
            json!({"op":"reader.forget","serverId":id,"narratorId":null}),
            json!({"op":"service.status","serverId":id,"token":"fixture"}),
            json!({"op":"reader.streaming","serverId":id,"authEpoch":1,"allow":true}),
            json!({"op":"reader.streaming","serverId":id,"allow":"true"}),
            json!({"op":"service.streaming","serverId":id,"authEpoch":1,"allow":true}),
        ] {
            assert!(validate(&q).is_err(), "{q}");
        }
    }
    #[test]
    fn preload_requires_an_enabled_local_boolean() {
        for (v, enabled) in [
            (json!(true), Some(true)),
            (json!(false), Some(false)),
            (json!("true"), None),
        ] {
            assert_eq!(
                preload_setting(&json!({"settings":{"preloadWebPage":{"value":v}}})),
                enabled
            );
        }
        assert_eq!(preload_setting(&Value::Null), None);
    }
    #[test]
    fn web_does_not_control_host_facts_or_secrets() {
        for q in [
            json!({"op":"cleaned"}),
            json!({"op":"device.update"}),
            json!({"op":"service.actions","serverId":"a".repeat(32),"authEpoch":1}),
            json!({"op":"service.notice","serverId":"a".repeat(32),"authEpoch":1,"actionId":"b".repeat(32)}),
            json!({"op":"service.decision","serverId":"a".repeat(32),"authEpoch":1,"actionId":"b".repeat(32),"verb":"approve"}),
            json!({"op":"takeNotice","verb":"deny"}),
            json!({"op":"inbox.view","actionId":"a".repeat(32),"verb":"approve"}),
            json!({"op":"openExistingWeb","serverId":"0123456789abcdef0123456789abcdef","authEpoch":1}),
            json!({"op":"open","profile":"a"}),
            json!({"op":"nativeLogin","password":"example"}),
            json!({"op":"back","paneId":"../../"}),
        ] {
            assert!(validate(&q).is_err())
        }
    }
}
