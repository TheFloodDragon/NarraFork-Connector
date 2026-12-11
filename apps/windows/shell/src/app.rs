use crate::{
    auth,
    native::{self, NativeEvent},
    os::{self, DesktopState, OsMonitor},
    partition::{Partitions, valid_id},
    workspace::{self, Slot},
};
use connector_app::Engine;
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
}
#[derive(Clone)]
pub struct Host {
    pub tx: mpsc::Sender<Job>,
    pub generation: Arc<AtomicU64>,
    pub unlocked: Arc<AtomicBool>,
    manager_ready: Arc<AtomicBool>,
    inflight: Arc<AtomicUsize>,
}
impl Host {
    pub fn active(&self, n: u64) -> bool {
        self.unlocked.load(Ordering::SeqCst) && self.generation.load(Ordering::SeqCst) == n
    }
}
pub enum Job {
    Call(Value, mpsc::SyncSender<Value>),
    Native(String, NativeEvent),
    Device,
    Visibility,
    Pending,
    Quit,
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
fn validate(q: &Value) -> Result<&str, &'static str> {
    let obj = q.as_object().ok_or("invalidRequest")?;
    let op = q["op"].as_str().ok_or("invalidRequest")?;
    let fields: &[&str] = match op {
        "list" | "panes" | "paneGeometry" | "notificationFacts" | "takeNotice" | "layout.get"
        | "diagnostics.export" | "network.get" => &[],
        "network.set" => &["proxy", "credentials"],
        "layout.reset" | "restoreLayout" => &["revision"],
        "layout.save" => &["revision", "layout"],
        "layout.savePreset" | "layout.restorePreset" | "layout.removePreset" => {
            &["revision", "slot"]
        }
        "add" => &["url", "name"],
        "rename" => &["serverId", "name"],
        "connect" | "disconnect" | "logout" | "remove" | "nativeLogin" | "nativeRestore"
        | "assets.usage" | "assets.gc" | "assets.clear" | "assets.rebuild" | "inbox.list" => {
            &["serverId"]
        }
        "nativeMfa" => &["serverId", "method"],
        "open" => &["serverId", "slot"],
        "back" | "closePane" | "focusPane" | "detachPane" => &["paneId"],
        "movePane" => &["paneId", "slot"],
        "tile" => &["ratio"],
        "policy.get" => &["scope", "serverId"],
        "policy.set" => &["scope", "serverId", "expectedRevision", "patch"],
        "policy.reset" => &["scope", "serverId", "expectedRevision"],
        "inbox.view" => &["actionId"],
        "reader.view" | "reader.page" => &["serverId", "narratorId", "beforeSeq"],
        "reader.release" => &["serverId", "narratorId"],
        _ => return Err("operationNotAllowed"),
    };
    if obj
        .keys()
        .any(|k| k != "op" && !fields.contains(&k.as_str()))
    {
        return Err("invalidArguments");
    }
    for key in ["serverId", "paneId", "actionId"] {
        if let Some(v) = obj.get(key) {
            if !v.as_str().is_some_and(valid_id) {
                return Err("invalidId");
            }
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
    if let Err(e) = validate(&request) {
        return envelope(Err(e.into()));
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
            .send(Job::Call(request, tx))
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

struct Worker {
    app: AppHandle,
    host: Host,
    engine: Arc<Engine>,
    network: crate::network::BrowserProxy,
    parts: Partitions,
    notices: Option<crate::notices::NoticePump>,
    auth_gate: Arc<Mutex<()>>,
    auth_busy: Arc<AtomicBool>,
}
impl Worker {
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
    fn restore_layout(&self, revision: u64) -> Reply {
        let generation = self.host.generation.load(Ordering::SeqCst);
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
        let result = (|| -> Reply {
            for place in &plan.slots {
                if !self.host.active(generation) || latest()? != snapshot {
                    return Err("layout_withheld".into());
                }
                if selected(&self.engine, &place.server)?.user_id.is_none() {
                    return Err("unverified_layout_context".into());
                }
                self.dispatch(json!({"op":"open","serverId":place.server,"slot":place.slot}))?;
                let rows = ui(&self.app, workspace::list)?;
                let p = rows
                    .into_iter()
                    .find(|p| !created.contains(&p.pane_id) && p.server_id == place.server)
                    .ok_or("paneClosed")?;
                created.insert(p.pane_id.clone());
                if place.detached && !p.detached {
                    self.dispatch(json!({"op":"detachPane","paneId":p.pane_id}))?;
                }
                if plan.focus == Some(place.key) {
                    focus = Some(p.pane_id);
                }
            }
            if latest()? != snapshot || !self.host.active(generation) {
                return Err("layout_withheld".into());
            }
            self.dispatch(json!({"op":"tile","ratio":plan.ratio}))?;
            if let Some(p) = focus {
                let _ = self.dispatch(json!({"op":"focusPane","paneId":p}));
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
    fn dispatch(&self, q: Value) -> Reply {
        let op = validate(&q)?;
        let id = q["serverId"].as_str().unwrap_or("");
        let pane = q["paneId"].as_str().unwrap_or("").to_owned();
        match op {
            "panes" => Ok(json!(ui(&self.app, workspace::list)?)),
            "notificationFacts" => Ok(json!(os::notification_facts())),
            "takeNotice" => Ok(self
                .notices
                .as_ref()
                .and_then(|n| n.take())
                .unwrap_or(Value::Null)),
            "open" => {
                let epoch = self.host.generation.load(Ordering::SeqCst);
                if !self.host.active(epoch) {
                    return Err("deviceLocked".into());
                }
                self.network.credentials()?;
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
                let views = ui(&self.app, workspace::list)?;
                let settings = core(
                    &self.engine,
                    json!({"op":"policy.get","scope":"global"}),
                    false,
                )?;
                let limit = settings["settings"]["maxPanes"]["value"]
                    .as_u64()
                    .unwrap_or(6)
                    .clamp(1, 6) as usize;
                if views.len() >= limit {
                    return Err("paneLimit".into());
                }
                let slot = Slot::parse(q["slot"].as_str())?;
                let detached = views.iter().any(|p| !p.detached && p.slot == slot);
                let ticket = Uuid::new_v4().simple().to_string();
                let label = if detached {
                    format!("detached-{ticket}")
                } else {
                    workspace::WORK.to_owned()
                };
                let win = workspace::make_window(&self.app, &label)?;
                let path = self.parts.prepare(id, &s.profile, &ticket)?;
                let host = self.host.clone();
                let closing = ticket.clone();
                let proxy = self.network.clone();
                if let Err(e) = ui(&self.app, move || {
                    workspace::create(win, host, ticket, s, slot, &path, epoch, &proxy)
                })? {
                    let label_to_drop = label.clone();
                    let handle = self.app.clone();
                    let _ = ui(&self.app, move || {
                        workspace::drop_where(|p| p.pane_id == closing);
                        if !workspace::list().iter().any(|p| {
                            if label_to_drop == workspace::WORK {
                                !p.detached
                            } else {
                                p.pane_id == closing
                            }
                        }) {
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
                    workspace::drop_where(|p| p.pane_id == pane);
                    old
                })?
                .ok_or("paneClosed")?;
                self.scope(&closed.server_id);
                Ok(Value::Null)
            }
            "focusPane" | "back" => {
                let focus = op == "focusPane";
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
            "movePane" | "detachPane" => {
                let before = ui(&self.app, workspace::list)?
                    .into_iter()
                    .find(|p| p.pane_id == pane)
                    .ok_or("paneClosed")?;
                let (label, slot) = if op == "detachPane" {
                    if before.detached {
                        return Ok(Value::Null);
                    }
                    (format!("detached-{}", Uuid::new_v4().simple()), before.slot)
                } else {
                    (workspace::WORK.to_owned(), Slot::parse(q["slot"].as_str())?)
                };
                let w = workspace::make_window(&self.app, &label)?;
                let cleanup = w.clone();
                let result = ui(&self.app, move || workspace::move_to(&pane, w, slot))?;
                if result.is_err() && op == "detachPane" {
                    let _ = cleanup.destroy();
                }
                result?;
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
                let _guard = self.auth_gate.lock().map_err(|_| "hostUnavailable")?;
                let resp = core(&self.engine, q.clone(), false)?;
                let srv: Server =
                    serde_json::from_value(resp.clone()).map_err(|_| "invalidCoreReply")?;
                let sid = id.to_owned();
                ui(&self.app, move || {
                    workspace::drop_where(|p| p.server_id == sid)
                })?;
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
                let r = core(&self.engine, q.clone(), false)?;
                self.scope(id);
                Ok(r)
            }
            "paneGeometry" => ui(&self.app, workspace::geometry_state),
            "restoreLayout" => {
                self.restore_layout(q["revision"].as_u64().ok_or("invalidRevision")?)
            }
            "inbox.view" => crate::workspace_actions::view_challenge(core(&self.engine, q, false)?),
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
                let n = ui(&self.app, workspace::list)
                    .map(|l| {
                        l.into_iter()
                            .filter(|p| p.server_id == id && p.ready)
                            .count()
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
    fn lifecycle(&self) {
        let locked = !self.host.unlocked.load(Ordering::SeqCst);
        if let Some(n) = &self.notices {
            n.refresh();
        }
        let foreground = !locked
            && self
                .app
                .windows()
                .values()
                .any(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(true));
        let mut facts = os::device_facts();
        let notifications = os::notification_facts();
        facts["op"] = json!("device.update");
        facts["locked"] = json!(locked);
        facts["foreground"] = json!(foreground);
        facts["eligible"] = json!(!locked && notifications.elevated == Some(false));
        facts["notificationPermission"] = json!(
            !locked
                && notifications.native_delivery_enabled
                && notifications.app_permission == Some(true)
        );
        let _ = core(&self.engine, facts, true);
        if let Ok(ss) = servers(&self.engine) {
            for s in ss.into_iter().filter(|s| s.selected) {
                self.scope(&s.id)
            }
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
            let settings = core(
                &self.engine,
                json!({"op":"policy.get","scope":"global"}),
                false,
            )?;
            let limit = settings["settings"]["maxPanes"]["value"]
                .as_u64()
                .unwrap_or(6)
                .clamp(1, 6) as usize;
            if ui(&self.app, workspace::list)?.len() >= limit {
                return Err("paneLimit".into());
            }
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
                workspace::create_popup(win, host, opener, nonce, child, server, &path, epoch)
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
            NativeEvent::BrowserStarted(pid) => {
                let result = self.parts.started(&id, pid);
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
                let _ = ui(&self.app, move || workspace::fail(&id, why));
                self.lifecycle();
            }
            NativeEvent::DownloadFailed(why) => {
                let _ = ui(&self.app, move || workspace::download_failed(&id, why));
            }
            NativeEvent::DownloadCompleted => {
                let _ = ui(&self.app, move || workspace::download_completed(&id));
            }
            NativeEvent::CloseRequested => {
                let _ = ui(&self.app, move || {
                    workspace::drop_where(|p| p.pane_id == id)
                });
                self.lifecycle();
            }
            NativeEvent::BrowserExited => {
                let _ = self.parts.finished(&id);
                self.pending();
            }
        }
    }
    fn pump(&self, rx: mpsc::Receiver<Job>) {
        self.pending();
        self.lifecycle();
        for job in rx {
            match job {
                Job::Call(q, reply) => {
                    if matches!(
                        q["op"].as_str(),
                        Some("nativeLogin" | "nativeRestore" | "nativeMfa")
                    ) {
                        auth::start(
                            self.app.clone(),
                            self.host.clone(),
                            self.engine.clone(),
                            self.auth_gate.clone(),
                            self.auth_busy.clone(),
                            q,
                            move |r| {
                                let _ = reply.send(envelope(r));
                            },
                        );
                    } else {
                        let _ = reply.send(envelope(self.dispatch(q)));
                    }
                }
                Job::Native(id, e) => self.native(id, e),
                Job::Device | Job::Visibility => self.lifecycle(),
                Job::Pending => self.pending(),
                Job::Quit => {
                    self.engine.shutdown();
                    break;
                }
            }
        }
    }
}
fn prove_manager(view: tauri::webview::PlatformWebview, expected: &Path) -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment7;
    let Ok(env) = view.environment().cast::<ICoreWebView2Environment7>() else {
        return false;
    };
    let mut p = PWSTR::null();
    if unsafe { env.UserDataFolder(&mut p) }.is_err() || p.is_null() {
        return false;
    }
    let got = webview2_com::take_pwstr(p);
    let (Ok(a), Ok(b)) = (std::fs::canonicalize(got), std::fs::canonicalize(expected)) else {
        return false;
    };
    a == b
}
fn start(
    app: AppHandle,
    host: Host,
    rx: mpsc::Receiver<Job>,
    early: Option<crate::notices::Early>,
) -> Result<(), String> {
    if !native::runtime_allowed() {
        return Err("unsafeWebViewConfiguration".into());
    }
    let root = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "profileRootUnavailable")?;
    let parts = Partitions::open(&root)?;
    let engine = {
        let key = os::proxy_settings_key().ok();
        Arc::new(Engine::open_with_proxy_key(
            &root.join("core"),
            key.as_ref()
                .and_then(|bytes| bytes.as_slice().try_into().ok()),
        )?)
    };
    // WebView2 caches environment options per user-data folder. Capture active routing before
    // creating even the manager environment; network.set only changes the next app start.
    let network = crate::network::BrowserProxy::from_engine(&engine)?;
    let h = host.clone();
    let a = app.clone();
    let e = engine.clone();
    let monitor = OsMonitor::start(move |event| {
        if event.state != DesktopState::Unlocked {
            workspace::lock_visibility(&h);
            let local = a.clone();
            let _ = a.run_on_main_thread(move || {
                workspace::drop_where(|_| true);
                if let Some(w) = local.get_webview_window("manager") {
                    let _ = w.hide();
                    let _ = w.navigate(
                        url::Url::parse("https://tauri.localhost/index.html").expect("bundled URL"),
                    );
                }
            });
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
    .ok();
    // OsMonitor publishes its registered initial observation before returning. Don't overwrite a newer lock event.
    let visible = host.clone();
    let dir = parts.manager();
    let win = WebviewWindowBuilder::new(&app, "manager", WebviewUrl::App("index.html".into()))
        .title("NarraFork Connector")
        .inner_size(1120., 760.)
        .min_inner_size(480., 360.)
        .visible(false)
        .content_protected(true)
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
                && visible.unlocked.load(Ordering::SeqCst)
            {
                let _ = w.show();
            }
        })
        .build()
        .map_err(|_| "managerUnavailable")?;
    let (ok, checked) = mpsc::sync_channel(1);
    win.with_webview(move |v| {
        let _ = ok.send(prove_manager(v, &dir));
    })
    .map_err(|_| "unverifiedManager")?;
    if !checked.recv().unwrap_or(false) {
        return Err("unverifiedManager".into());
    }
    host.manager_ready.store(true, Ordering::Release);
    win.navigate(
        "https://tauri.localhost/index.html"
            .parse()
            .map_err(|_| "managerUnavailable")?,
    )
    .map_err(|_| "managerUnavailable")?;
    win.show().map_err(|_| "managerUnavailable")?;
    let notices = crate::notices::start(app.clone(), engine.clone(), host.clone(), early);
    let exit = app.clone();
    let worker = Worker {
        app,
        host,
        engine,
        network,
        parts,
        notices,
        auth_gate: Arc::new(Mutex::new(())),
        auth_busy: Arc::new(AtomicBool::new(false)),
    };
    worker.pump(rx);
    drop(worker);
    drop(monitor);
    exit.exit(0);
    Ok(())
}
pub fn run() -> Result<(), String> {
    let early = crate::notices::early();
    let (tx, rx) = mpsc::channel();
    let host = Host {
        tx,
        generation: Arc::new(AtomicU64::new(1)),
        unlocked: Arc::new(AtomicBool::new(false)),
        manager_ready: Arc::new(AtomicBool::new(false)),
        inflight: Arc::new(AtomicUsize::new(0)),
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
                    if start(handle, host, rx, early).is_err() {
                        crate::startup_error();
                        h.exit(1);
                    }
                })?;
            Ok(())
        })
        .on_window_event(|w, event| {
            let host = w.state::<Host>();
            let label = w.label();
            if let WindowEvent::CloseRequested { api, .. } = event {
                if label == "manager" {
                    api.prevent_close();
                    if !workspace::list().is_empty()
                        && !w
                            .hwnd()
                            .is_ok_and(|h| crate::workspace_actions::confirm(h.0, "exit", None))
                    {
                        return;
                    }
                    host.manager_ready.store(false, Ordering::SeqCst);
                    workspace::lock_visibility(&host);
                    workspace::drop_where(|_| true);
                    let _ = w.hide();
                    if host.tx.send(Job::Quit).is_err() {
                        w.app_handle().exit(1)
                    }
                    return;
                }
                if !w
                    .hwnd()
                    .is_ok_and(|h| crate::workspace_actions::confirm(h.0, "close", None))
                {
                    api.prevent_close();
                    return;
                }
            }
            if label != "manager" {
                match event {
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let owned = label.to_owned();
                        let app = w.app_handle().clone();
                        let tx = host.tx.clone();
                        let _ = app.run_on_main_thread(move || {
                            workspace::drop_window(&owned);
                            let _ = tx.send(Job::Visibility);
                        });
                    }
                    WindowEvent::Destroyed => {
                        let _ = host.tx.send(Job::Visibility);
                    }
                    WindowEvent::Resized(size)
                        if size.width == 0
                            || size.height == 0
                            || w.is_minimized().unwrap_or(true) =>
                    {
                        workspace::drop_window(label);
                        let _ = host.tx.send(Job::Visibility);
                    }
                    WindowEvent::Resized(_)
                    | WindowEvent::Moved(_)
                    | WindowEvent::ScaleFactorChanged { .. } => workspace::relayout(w),
                    _ => (),
                }
            }
            if matches!(event, WindowEvent::Focused(_) | WindowEvent::Resized(_)) {
                let _ = host.tx.send(Job::Visibility);
            }
        })
        .run(tauri::generate_context!())
        .map_err(|_| "hostUnavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn manager_network_commands_accept_only_shared_proxy_configuration() {
        assert_eq!(validate(&json!({"op":"network.get"})), Ok("network.get"));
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
    #[test]
    fn web_does_not_control_host_facts_or_secrets() {
        for q in [
            json!({"op":"cleaned"}),
            json!({"op":"device.update"}),
            json!({"op":"open","profile":"a"}),
            json!({"op":"nativeLogin","password":"example"}),
            json!({"op":"back","paneId":"../../"}),
        ] {
            assert!(validate(&q).is_err())
        }
    }
}
