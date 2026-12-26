//! Trusted application entry point. Never expose this dispatcher to a remote document.
mod account;
#[cfg(target_os = "android")]
mod android_download;
mod download_ffi;
mod downloads;
mod exports;
mod ffi;
mod host;
mod proxy_settings;
mod registry;
mod secrets;
use connector_policy::PolicyStore;
pub use connector_profile_scope::warn_http;
pub use connector_service::download;
pub use connector_service::{LoginState, ProxyConfig, ProxyCredentials};
pub use downloads::{DownloadSnapshot, DownloadState, MAX_DOWNLOAD_BYTES};
pub use proxy_settings::validate_proxy_request;
use proxy_settings::{ProxyKey, ProxySetting};
pub use registry::Server;
use registry::{Registry, Result};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
};

pub(crate) const MAX_REQUEST: usize = 32 * 1024;
fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    mutex.lock().map_err(|_| "stateUnavailable".into())
}
fn text<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r.get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| "invalidRequest".into())
}
fn number(r: &Value, k: &str) -> Result<u64> {
    r.get(k)
        .and_then(Value::as_u64)
        .ok_or_else(|| "invalidRequest".into())
}
fn fail(code: &str) -> String {
    json!({"ok":false,"error":code}).to_string()
}
fn render(result: Result<Value>) -> String {
    match result {
        Ok(data) => json!({"ok":true,"data":data}).to_string(),
        Err(e) => fail(&e),
    }
}

pub struct Engine {
    registry: Mutex<Registry>,
    closed: AtomicBool,
    mutations: Mutex<()>,
    root: PathBuf,
    policy: Arc<Mutex<PolicyStore>>,
    assets: Mutex<Option<connector_assets::AssetStore>>,
    layout: Mutex<Option<connector_layout::LayoutStore>>,
    services: connector_service::Services,
    downloads: downloads::DownloadJobs,
    accounts: Mutex<account::Runtime>,
    active_proxy: ProxySetting,
    active_proxy_credentials: Result<Option<ProxyCredentials>>,
    proxy_key: Option<ProxyKey>,
    single_server: bool,
}

impl Engine {
    /// `dir` must be the OS-provided private app data directory, never input from a webpage.
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with_proxy_key(dir, None)
    }

    /// The optional key is kept in the platform credential store by the native host.
    pub fn open_with_proxy_key(dir: &Path, proxy_key: Option<&[u8; 32]>) -> Result<Self> {
        Self::open_with_mode(dir, proxy_key, false)
    }
    /// A native Standalone host must prove process ownership before selecting its only endpoint.
    pub fn open_single_server(dir: &Path, proxy_key: Option<&[u8; 32]>) -> Result<Self> {
        Self::open_with_mode(dir, proxy_key, true)
    }
    fn open_with_mode(
        dir: &Path,
        proxy_key: Option<&[u8; 32]>,
        single_server: bool,
    ) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(|_| "storeUnavailable".to_owned())?;
        let registry = Registry::open(dir)?;
        // Read before restoring selected servers so no request can use a stale or default route.
        let saved_proxy = registry.proxy()?;
        let active_proxy = if single_server {
            ProxySetting {
                route: ProxyConfig::default(),
                sealed: None,
            }
        } else {
            saved_proxy
        };
        let proxy_key = proxy_key.copied().map(ProxyKey::new);
        let active_proxy_credentials = active_proxy.credentials(proxy_key.as_ref());
        let mut policy = PolicyStore::open(&dir.join("policy"))?;
        if single_server {
            let records = registry.list()?;
            if records.len() > 1 {
                return Err("managedServerConflict".into());
            }
            policy.collapse_to_global(records.first().map(|s| s.id.as_str()))?;
            let settings = policy.dispatch(&json!({"op":"policy.get","scope":"global"}))?;
            if settings["revision"].as_u64() == Some(0) {
                policy.dispatch(&json!({"op":"policy.set","scope":"global","expectedRevision":0,"patch":{"keepRunningOnClose":true,"askOnClose":false}}))?;
            }
        }
        let policy = Arc::new(Mutex::new(policy));
        let services = match &active_proxy_credentials {
            Ok(credentials) => connector_service::Services::open_with_proxy_credentials(
                dir,
                policy.clone(),
                active_proxy.route.clone(),
                credentials.clone(),
            ),
            Err(_) => connector_service::Services::open_with_unavailable_proxy_credentials(
                dir,
                policy.clone(),
            ),
        }?;
        let accounts = account::Runtime::new(&registry.list()?);
        let engine = Self {
            root: dir.to_owned(),
            policy,
            services,
            downloads: downloads::DownloadJobs::default(),
            accounts: Mutex::new(accounts),
            active_proxy,
            active_proxy_credentials,
            proxy_key,
            single_server,
            assets: Mutex::new(None),
            layout: Mutex::new(None),
            registry: Mutex::new(registry),
            closed: AtomicBool::new(false),
            mutations: Mutex::new(()),
        };
        if !single_server {
            engine.restore_selected()?;
        }
        Ok(engine)
    }
    pub fn active_proxy(&self) -> &ProxyConfig {
        &self.active_proxy.route
    }
    /// Native browser adapters may borrow the active credentials. Settings replies are redacted.
    pub fn active_proxy_credentials(&self) -> Result<Option<&ProxyCredentials>> {
        self.active_proxy_credentials
            .as_ref()
            .map(Option::as_ref)
            .map_err(Clone::clone)
    }
    pub fn server(&self, id: &str) -> Result<Server> {
        lock(&self.registry)?.get(id)
    }
    /// Only the networking service may call this after a successful same-mount online `/me`.
    pub(crate) fn bind_verified(&self, id: &str, epoch: u64, subject: &str) -> Result<Server> {
        if self.closed.load(Ordering::Acquire) {
            return Err("closed".into());
        }
        lock(&self.registry)?.bind(id, epoch, subject)
    }
    pub fn call(&self, request: &str) -> String {
        render(self.decode(request, false))
    }
    /// Only a native lifecycle or cleanup adapter can report a trusted fact.
    pub fn call_native(&self, request: &str) -> String {
        render(self.decode(request, true))
    }
    fn decode(&self, request: &str, native: bool) -> Result<Value> {
        if self.closed.load(Ordering::Acquire) {
            return Err("closed".into());
        }
        if request.len() > MAX_REQUEST {
            return Err("requestTooLarge".into());
        }
        let r: Value = serde_json::from_str(request).map_err(|_| "invalidRequest".to_owned())?;
        let op = text(&r, "op")?;
        if self.single_server
            && !native
            && (matches!(op, "add" | "rename" | "remove")
                || matches!(op, "policy.set" | "policy.reset") && r["scope"] != "global")
        {
            return Err("managedServerOnly".into());
        }
        match (native, op) {
            (false, "list") => self.list_servers(),
            (false, "account.get" | "account.configure") => self.account_request(&r),
            (true, "account.startup") => self.account_native(&r),
            (false, "add") => Ok(json!(lock(&self.registry)?
                .add(text(&r, "url")?, r.get("name").and_then(Value::as_str))?)),
            (false, "diagnostics.export") => self.diagnostic_counts(&r),
            (false, "network.inspect") => {
                let url = text(&r, "url")?;
                if url.len() > 2048 || r.as_object().is_none_or(|o| o.len() != 2) {
                    return Err("invalidRequest".into());
                }
                Ok(json!({"warnHttp": warn_http(url)}))
            }
            (false, "network.get" | "network.set") => self.network_settings(&r),
            (false, "rename") => Ok(json!(
                lock(&self.registry)?.rename(text(&r, "serverId")?, text(&r, "name")?)?
            )),
            (false, "open") => {
                let _gate = lock(&self.mutations)?;
                let id = text(&r, "serverId")?;
                let mut registry = lock(&self.registry)?;
                let epoch = if r.get("authEpoch").is_some() {
                    number(&r, "authEpoch")?
                } else {
                    registry.get(id)?.auth_epoch
                };
                Ok(json!(registry.reserve(id, epoch, "web")?))
            }
            (false, "openExistingWeb") => {
                let _gate = lock(&self.mutations)?;
                let id = text(&r, "serverId")?;
                let epoch = number(&r, "authEpoch")?;
                Ok(json!(lock(&self.registry)?.existing_web(id, epoch)?))
            }
            (false, "connect" | "disconnect") => {
                self.select_server(text(&r, "serverId")?, op == "connect")
            }
            (false, "logout" | "remove") => {
                self.begin_cleanup(text(&r, "serverId")?, op == "remove")
            }
            (true, "cleaned") => self.finish_cleanup(&r),
            (
                false,
                "policy.get" | "policy.set" | "policy.reset" | "policy.interest" | "inbox.list"
                | "inbox.view",
            ) => self.manage_policy(&r),
            (false, "assets.usage" | "assets.clear" | "assets.gc" | "assets.rebuild") => {
                self.manage_assets(&r)
            }
            (
                false,
                "layout.get"
                | "layout.save"
                | "layout.reset"
                | "layout.savePreset"
                | "layout.restorePreset"
                | "layout.removePreset",
            ) => self.manage_layout(&r),
            (
                false,
                "reader.open" | "reader.preview" | "reader.view" | "reader.page" | "reader.release"
                | "reader.recent" | "reader.forget" | "reader.clear",
            ) => self.service_request(&r),
            (false, "service.status") => self.login_status(&r),
            (true, "device.update" | "device.state" | "device.scope" | "device.revoke") => {
                self.native_device(&r)
            }
            (
                true,
                "service.actions" | "service.streaming" | "service.notice" | "service.decide"
                | "service.decision",
            ) => self.service_native(&r),
            _ => Err("unknownOperation".into()),
        }
    }
    pub fn shutdown(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.downloads.cancel_all();
        self.account_shutdown();
        if let Ok(_gate) = lock(&self.mutations) {
            if let Ok(rows) = self.registry.lock().map(|r| r.list()) {
                for s in rows.unwrap_or_default() {
                    if s.selected {
                        let _ = self.service_disconnect(&s.id, false);
                    }
                }
            }
        }
    }
}
