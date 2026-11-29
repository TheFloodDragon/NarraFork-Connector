use crate::{store::Build, Error, Result};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
};

#[derive(Clone, Default, Debug)]
pub struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn check(&self) -> Result<()> {
        if self.0.load(Ordering::Acquire) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RequestOwner {
    #[default]
    Unknown,
    OriginalWeb,
    NativeExclusive,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct NetworkConditions {
    pub connected: bool,
    pub metered: bool,
    pub paused: bool,
}
impl NetworkConditions {
    fn allowed(self) -> bool {
        self.connected && !self.metered && !self.paused
    }
}
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Key {
    server: String,
    generation: i64,
    url: String,
    variant: String,
}
#[derive(Default)]
struct Shared {
    cancel: Cancellation,
    result: Mutex<Option<bool>>,
    ready: Condvar,
}
impl Shared {
    fn finish(&self, success: bool) {
        let mut r = self.result.lock().unwrap();
        if r.is_none() {
            *r = Some(success);
        }
        self.ready.notify_all();
    }
    fn stop(&self) {
        self.cancel.cancel();
        self.finish(false);
    }
}
#[derive(Default)]
struct State {
    network: NetworkConditions,
    active: HashMap<Key, Arc<Shared>>,
    candidates: HashMap<String, (i64, String)>,
}
/// Share one dispatcher across all panes/servers. Unobserved SW requests may
/// never create a second downloader. This gate does not replace web responses.
#[derive(Clone, Default)]
pub struct Prefetch(Arc<Mutex<State>>);
pub enum Turn {
    OriginalNetwork,
    AtCapacity,
    Leader(Flight),
    Joined(Follower),
}
pub struct Flight {
    gate: Prefetch,
    key: Key,
    shared: Arc<Shared>,
}
pub struct Follower(Arc<Shared>);
impl Prefetch {
    pub fn set_network(&self, network: NetworkConditions) {
        let mut s = self.0.lock().unwrap();
        s.network = network;
        if !network.allowed() {
            for (_, a) in s.active.drain() {
                a.stop();
            }
        }
    }
    pub fn disconnect(&self, server: &str) {
        let mut s = self.0.lock().unwrap();
        s.candidates.remove(server);
        s.active.retain(|k, v| {
            if k.server == server {
                v.stop();
                false
            } else {
                true
            }
        });
    }
    pub(crate) fn register(&self, b: &Build) {
        self.disconnect(&b.server);
        self.0
            .lock()
            .unwrap()
            .candidates
            .insert(b.server.clone(), (b.version, b.nonce.clone()));
    }
    pub(crate) fn retire(&self, b: &Build) {
        let mut s = self.0.lock().unwrap();
        if s.candidates
            .get(&b.server)
            .is_some_and(|(v, n)| *v == b.version && n == &b.nonce)
        {
            s.candidates.remove(&b.server);
            s.active.retain(|k, v| {
                if k.server == b.server && k.generation == b.version {
                    v.stop();
                    false
                } else {
                    true
                }
            });
        }
    }
    pub fn claim(&self, build: &Build, url: &str, owner: RequestOwner) -> Result<Turn> {
        let u = crate::policy::target(&build.mount, url)?;
        crate::policy::Kind::for_url(&build.mount, &u)?;
        let mut s = self.0.lock().unwrap();
        if owner != RequestOwner::NativeExclusive
            || !s.network.allowed()
            || !s
                .candidates
                .get(&build.server)
                .is_some_and(|(v, n)| *v == build.version && n == &build.nonce)
        {
            return Ok(Turn::OriginalNetwork);
        }
        let key = Key {
            server: build.server.clone(),
            generation: build.version,
            url: u.to_string(),
            variant: build.encoding.clone(),
        };
        if let Some(existing) = s.active.get(&key) {
            return Ok(Turn::Joined(Follower(existing.clone())));
        }
        if s.active.len() >= 4 || s.active.keys().filter(|k| k.server == key.server).count() >= 2 {
            return Ok(Turn::AtCapacity);
        }
        let shared = Arc::new(Shared::default());
        s.active.insert(key.clone(), shared.clone());
        Ok(Turn::Leader(Flight {
            gate: self.clone(),
            key,
            shared,
        }))
    }
}
impl Flight {
    pub fn cancellation(&self) -> Cancellation {
        self.shared.cancel.clone()
    }
    pub fn finish(self, success: bool) {
        self.shared
            .finish(success && self.shared.cancel.check().is_ok());
    }
}
impl Drop for Flight {
    fn drop(&mut self) {
        let mut s = self.gate.0.lock().unwrap();
        if s.active
            .get(&self.key)
            .is_some_and(|a| Arc::ptr_eq(a, &self.shared))
        {
            s.active.remove(&self.key);
        }
        self.shared.finish(false);
    }
}
impl Follower {
    /// No network request is made by a follower. The leader's cancellation,
    /// transport failure or drop wakes all waiters.
    pub fn wait(self) -> bool {
        let result = self.0.result.lock().unwrap();
        self.0
            .ready
            .wait_while(result, |v| v.is_none())
            .unwrap()
            .unwrap_or(false)
    }
}
