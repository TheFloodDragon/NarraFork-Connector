//! Trusted application entry point. Never expose this dispatcher to a remote document.
mod ffi;
mod registry;
pub use registry::Server;
use registry::{Registry, Result};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard,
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
}

impl Engine {
    /// `dir` must be the OS-provided private app data directory, never input from a webpage.
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(|_| "storeUnavailable".to_owned())?;
        Ok(Self {
            registry: Mutex::new(Registry::open(dir)?),
            closed: AtomicBool::new(false),
            mutations: Mutex::new(()),
        })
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
        match (native, op) {
            (false, "list") => Ok(json!(lock(&self.registry)?.list()?)),
            (false, "add") => Ok(json!(lock(&self.registry)?
                .add(text(&r, "url")?, r.get("name").and_then(Value::as_str))?)),
            (false, "rename") => Ok(json!(
                lock(&self.registry)?.rename(text(&r, "serverId")?, text(&r, "name")?)?
            )),
            (false, "open") => {
                let s = self.server(text(&r, "serverId")?)?;
                if s.cleanup.is_some() {
                    return Err("cleanupPending".into());
                }
                if !s.selected {
                    return Err("notSelected".into());
                }
                Ok(json!(s))
            }
            (false, "connect" | "disconnect") => {
                let _gate = lock(&self.mutations)?;
                Ok(json!(
                    lock(&self.registry)?.select(text(&r, "serverId")?, op == "connect")?
                ))
            }
            (false, "logout" | "remove") => {
                let _gate = lock(&self.mutations)?;
                Ok(json!(
                    lock(&self.registry)?.begin_cleanup(text(&r, "serverId")?, op == "remove")?
                ))
            }
            (true, "cleaned") => {
                let _gate = lock(&self.mutations)?;
                Ok(json!(lock(&self.registry)?.finish_cleanup(
                    text(&r, "serverId")?,
                    number(&r, "authEpoch")?,
                    text(&r, "profile")?
                )?))
            }
            _ => Err("unknownOperation".into()),
        }
    }
    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
    }
}
