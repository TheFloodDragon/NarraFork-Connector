//! The outbox is a local drain. Only a fresh OS activation can reach service.notice.
#[path = "notice_audio.rs"]
mod audio;
#[path = "notice_player.rs"]
mod player;
use crate::{
    app::{Host, Server, core},
    os,
    partition::valid_id,
};
pub(crate) use audio::Cue;
pub use audio::SoundKind;
use connector_app::Engine;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

const POLL: Duration = Duration::from_secs(5);
const CLICK_TTL: Duration = Duration::from_secs(12);
const HINT_TTL: Duration = Duration::from_secs(12);
const MAX_TRACKED: usize = 2048;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Owner {
    server: String,
    epoch: u64,
    profile: String,
    subject: String,
}

impl Owner {
    fn from_row(row: Server) -> Option<Self> {
        let subject = row.user_id?;
        (row.selected
            && row.cleanup.is_none()
            && valid_id(&row.id)
            && valid_id(&row.profile)
            && (1..(1u64 << 53)).contains(&row.auth_epoch)
            && !subject.is_empty()
            && subject.len() <= 512)
            .then_some(Self {
                server: row.id,
                epoch: row.auth_epoch,
                profile: row.profile,
                subject,
            })
    }
}

type Owners = BTreeMap<String, Owner>;
fn selected(engine: &Engine) -> Option<Owners> {
    let rows: Vec<Server> =
        serde_json::from_value(core(engine, json!({"op":"list"}), false).ok()?).ok()?;
    let mut out = Owners::new();
    for owner in rows.into_iter().filter_map(Owner::from_row) {
        if out.insert(owner.server.clone(), owner).is_some() {
            return None;
        }
    }
    Some(out)
}

#[derive(Default)]
struct Ledger {
    primed: BTreeMap<Owner, Option<u64>>,
    // Includes failed OS withdrawals so that a retry never has to clear another server.
    tags: BTreeMap<String, (Owner, bool)>,
}

impl Ledger {
    fn reconcile(&mut self, live: &Owners) {
        let current = |o: &Owner| live.get(&o.server) == Some(o);
        self.primed.retain(|owner, _| current(owner));
        for (o, retire) in self.tags.values_mut() {
            *retire |= !current(o);
        }
    }
    fn retire(&mut self, owner: &Owner, id: &str) {
        if !valid_id(id) {
            return;
        }
        if let Some((existing, retire)) = self.tags.get_mut(id) {
            if existing == owner {
                *retire = true;
            }
        } else if self.tags.len() < MAX_TRACKED {
            self.tags.insert(id.to_owned(), (owner.clone(), true));
        }
    }
    fn retry(&mut self, mut remove: impl FnMut(&str) -> bool) {
        self.tags.retain(|id, (_, retire)| !*retire || !remove(id));
    }
}

struct Hint {
    owner: Owner,
    lifecycle: u64,
    action: String,
    kind: &'static str,
    target: String,
    ready: Instant,
}
impl Hint {
    fn value(&self) -> Value {
        json!({"status":"open","serverId":self.owner.server,"authEpoch":self.owner.epoch,
            "targetKind":self.kind,"targetId":self.target})
    }
}
struct Shared {
    engine: Arc<Engine>,
    host: Host,
    registered: Arc<AtomicBool>,
    stop: AtomicBool,
    hint: Mutex<Option<Hint>>,
}
impl Shared {
    fn active(&self, lifecycle: u64) -> bool {
        !self.stop.load(Ordering::Acquire) && self.host.active(lifecycle)
    }
    fn current(&self, owner: &Owner, lifecycle: u64) -> bool {
        self.active(lifecycle)
            && selected(&self.engine).is_some_and(|ss| ss.get(&owner.server) == Some(owner))
            && self.active(lifecycle)
    }
    fn prune(&self, stale: impl FnOnce(&Hint) -> bool) {
        if let Ok(mut slot) = self.hint.lock() {
            if slot.as_ref().is_some_and(stale) {
                *slot = None;
            }
        }
    }
    fn interactive(&self) -> bool {
        core(&self.engine, json!({"op":"device.state"}), true).is_ok_and(|s| {
            let d = &s["device"];
            d["locked"] == false && d["foreground"] == true && d["online"] == true
        })
    }
}

fn permission() -> bool {
    let facts = os::notification_facts();
    facts.native_delivery_enabled
        && facts.app_permission == Some(true)
        && facts.elevated == Some(false)
}

#[derive(Default)]
struct Delivery {
    book: Ledger,
    lifecycle: Option<u64>,
    lock_cleared: bool,
}
impl Delivery {
    fn update(&mut self, shared: &Shared, drain: bool, audio: &player::Sender) {
        let lifecycle = shared.host.generation.load(Ordering::SeqCst);
        if self
            .lifecycle
            .replace(lifecycle)
            .is_some_and(|old| old != lifecycle)
        {
            self.book.reconcile(&Owners::new());
            shared.prune(|h| h.lifecycle != lifecycle);
        }
        if !shared.active(lifecycle) {
            self.book.reconcile(&Owners::new());
            shared.prune(|_| true);
            if !shared.host.unlocked.load(Ordering::SeqCst) && !self.lock_cleared {
                self.lock_cleared = os::withdraw_all_notifications().is_ok();
                if self.lock_cleared {
                    self.book.tags.clear();
                }
            }
            self.book.retry(|id| os::withdraw_notification(id).is_ok());
            return;
        }
        self.lock_cleared = false;
        // Registration is needed to show, not to withdraw prior history on lock/exit.
        if !shared.registered.load(Ordering::Acquire) {
            return;
        }
        let Some(live) = selected(&shared.engine) else {
            return;
        }; // unknown is not "all accounts disappeared"
        self.book.reconcile(&live);
        shared
            .prune(|h| live.get(&h.owner.server) != Some(&h.owner) || h.ready.elapsed() > HINT_TTL);
        if !permission() {
            self.book.reconcile(&Owners::new());
            shared.prune(|_| true);
            self.book.retry(|id| os::withdraw_notification(id).is_ok());
            return;
        }
        self.book.retry(|id| os::withdraw_notification(id).is_ok());
        if !drain {
            return;
        }
        for owner in live.values() {
            if !shared.current(owner, lifecycle) {
                continue;
            }
            let audio_epoch = crate::native::sound_owner::epoch(&owner.profile);
            let Ok(data) = core(
                &shared.engine,
                json!({"op":"service.actions","serverId":owner.server,"authEpoch":owner.epoch}),
                true,
            ) else {
                continue;
            };
            let (Some(withdrawn), Some(notices)) = (
                data["withdrawnActionIds"].as_array(),
                data["notifications"].as_array(),
            ) else {
                continue;
            };
            if withdrawn.len() > 256 || notices.len() > 128 {
                continue;
            }
            let removed: BTreeSet<_> = withdrawn
                .iter()
                .filter_map(Value::as_str)
                .filter(|id| valid_id(id))
                .collect();
            for id in &removed {
                self.book.retire(owner, id);
                shared.prune(|h| h.owner == *owner && h.action == *id);
            }
            self.book.retry(|id| os::withdraw_notification(id).is_ok());
            // Never reconstruct OS notifications from inbox/history. Discard the initial local
            // backlog after boot, lock or a change of binding/permission, including its sound bits.
            let Some(previous) = self.book.primed.insert(owner.clone(), audio_epoch) else {
                continue;
            };
            // A page may have already sounded a newly drained claim before closing/yielding.
            // One silent batch at handoff; the toast still goes through normally.
            let stable_epoch = audio_epoch.filter(|e| previous == Some(*e));
            for row in notices {
                let (Some(id), Some(sound)) = (
                    row["actionId"].as_str().filter(|s| valid_id(s)),
                    row["sound"].as_bool(),
                ) else {
                    continue;
                };
                if removed.contains(id)
                    || self.book.tags.contains_key(id)
                    || self.book.tags.len() >= MAX_TRACKED
                {
                    continue;
                }
                if !shared.current(owner, lifecycle) {
                    break;
                }
                if matches!(
                    os::present_notification(id),
                    Ok(os::ToastSubmission::Submitted)
                ) {
                    let stale = !shared.current(owner, lifecycle);
                    self.book.tags.insert(id.to_owned(), (owner.clone(), stale));
                    if !stale
                        && sound
                        && let Some(epoch) = stable_epoch
                        && let Some(kind) = row["kind"].as_str().and_then(SoundKind::parse)
                        && !kind.host_event()
                    {
                        audio.claimed(owner, lifecycle, kind, epoch);
                    }
                }
            }
            self.book.retry(|id| os::withdraw_notification(id).is_ok());
        }
    }
}

fn challenge<'a>(v: &'a Value, action: &str) -> Option<(&'a str, u64, &'static str)> {
    if !valid_id(action) || v["status"] != "revalidate" || v["actionId"].as_str()? != action {
        return None;
    }
    let server = v["serverId"].as_str().filter(|s| valid_id(s))?;
    let epoch = v["authEpoch"]
        .as_u64()
        .filter(|n| (1..(1u64 << 53)).contains(n))?;
    let kind = match v["kind"].as_str()? {
        "waiting" => "narrator",
        "chat" => "room",
        _ => return None,
    };
    Some((server, epoch, kind))
}
fn target(v: &Value, kind: &str) -> Option<String> {
    if v["status"] != "open" || v["targetKind"].as_str()? != kind {
        return None;
    }
    let s = v["targetId"].as_str()?;
    ((1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then(|| s.to_owned())
}
fn local_item(v: &Value, h: &Hint) -> bool {
    v["locked"] == false
        && v["items"].as_array().is_some_and(|items| {
            items.len() <= 128
                && items.iter().any(|row| {
                    row["actionId"].as_str() == Some(h.action.as_str())
                        && row["resolved"] == false
                        && row["kind"].as_str()
                            == Some(if h.kind == "narrator" {
                                "waiting"
                            } else {
                                "chat"
                            })
                })
        })
}

struct Click {
    action: String,
    lifecycle: u64,
    at: Instant,
}
fn activate(app: &AppHandle, shared: &Arc<Shared>, click: Click) -> Option<()> {
    let lifecycle = click.lifecycle;
    if !shared.active(lifecycle) || click.at.elapsed() > CLICK_TTL || !permission() {
        return None;
    }
    let request = core(
        &shared.engine,
        json!({"op":"inbox.view","actionId":click.action}),
        false,
    )
    .ok()?;
    let (server, epoch, kind) = challenge(&request, &click.action)?;
    let owner = selected(&shared.engine)?
        .remove(server)
        .filter(|o| o.epoch == epoch)?;
    if !shared.current(&owner, lifecycle) {
        return None;
    }
    // Reveal the existing local manager. Do not navigate it, create a pane or pass it any data.
    let ui = app.clone();
    let s = shared.clone();
    let (shown, rx) = mpsc::sync_channel(1);
    let expires = click.at + CLICK_TTL;
    app.run_on_main_thread(move || {
        let ok = s.active(lifecycle)
            && Instant::now() < expires
            && crate::app::show_manager(&ui, &s.host, false)
            && ui
                .get_webview_window("manager")
                .is_some_and(|w| w.is_focused().unwrap_or(false))
            && s.active(lifecycle);
        let _ = shown.try_send(ok);
    })
    .ok()?;
    if !rx.recv_timeout(Duration::from_secs(1)).ok()? {
        return None;
    }
    // Only the real focus event updates the Core's foreground evidence.
    let end = Instant::now() + Duration::from_secs(2);
    while !shared.interactive() {
        if !shared.active(lifecycle) || Instant::now() >= end {
            return None;
        }
        thread::sleep(Duration::from_millis(80));
    }
    if click.at.elapsed() > CLICK_TTL || !permission() || !shared.current(&owner, lifecycle) {
        return None;
    }
    let verified = core(&shared.engine, json!({"op":"service.notice","serverId":owner.server,"authEpoch":epoch,"actionId":click.action}), true).ok()?;
    let target = target(&verified, kind)?;
    if !shared.current(&owner, lifecycle) || !shared.interactive() || click.at.elapsed() > CLICK_TTL
    {
        return None;
    }
    let mut slot = shared.hint.lock().ok()?;
    if shared.active(lifecycle) {
        *slot = Some(Hint {
            owner,
            lifecycle,
            action: click.action,
            kind,
            target,
            ready: Instant::now(),
        });
    }
    Some(())
}

pub struct NoticePump {
    shared: Arc<Shared>,
    wake: mpsc::SyncSender<()>,
    player: player::Player,
    runtime: Option<Early>,
    poller: Option<thread::JoinHandle<()>>,
}
impl NoticePump {
    /// Optional lifecycle/logout wakeup. It never advances the five-second outbox clock.
    pub fn refresh(&self) {
        let _ = self.wake.try_send(());
    }
    /// Only the existing origin-checked management IPC can consume this single-use projection.
    pub fn take(&self) -> Option<Value> {
        let h = self.shared.hint.lock().ok()?.take()?;
        if h.ready.elapsed() > HINT_TTL
            || !self.shared.current(&h.owner, h.lifecycle)
            || !permission()
            || !self.shared.interactive()
        {
            return None;
        }
        let local = core(
            &self.shared.engine,
            json!({"op":"inbox.list","serverId":h.owner.server}),
            false,
        )
        .ok()?;
        (local_item(&local, &h) && self.shared.current(&h.owner, h.lifecycle)).then(|| h.value())
    }
}
impl Drop for NoticePump {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.prune(|_| true);
        self.refresh();
        drop(self.runtime.take());
        if let Some(t) = self.poller.take() {
            let _ = t.join();
        }
        let _ = os::withdraw_all_notifications(); // OS verifies this installed, non-elevated executable.
    }
}

struct Incoming {
    id: String,
    generation: Option<u64>,
    at: Instant,
}
pub struct Early {
    gate: Arc<Mutex<Option<std::sync::Weak<Shared>>>>,
    clicks: Option<mpsc::Receiver<Incoming>>,
    attached: Option<mpsc::SyncSender<()>>,
    registered: Arc<AtomicBool>,
    registration: Option<thread::JoinHandle<()>>,
}
impl Drop for Early {
    fn drop(&mut self) {
        self.attached.take();
        if let Some(t) = self.registration.take() {
            let _ = t.join();
        }
    }
}
/// Begin registering the factory before the Tauri builder, without blocking startup on COM.
pub fn early() -> Option<Early> {
    let (tx, clicks) = mpsc::sync_channel(16);
    let (attached, events) = mpsc::sync_channel(1);
    let gate = Arc::new(Mutex::new(None::<std::sync::Weak<Shared>>));
    let registered = Arc::new(AtomicBool::new(false));
    let g = gate.clone();
    let ready = registered.clone();
    let registration = thread::Builder::new()
        .name("nf-notice-register".into())
        .spawn(move || {
            let attempt = || {
                let tx = tx.clone();
                let g = g.clone();
                os::NotificationRuntime::start(move |id| {
                    if !valid_id(&id) {
                        return;
                    }
                    let Ok(binding) = g.try_lock() else {
                        return;
                    };
                    let generation = if let Some(weak) = &*binding {
                        let Some(s) = weak.upgrade() else {
                            return;
                        };
                        let lifecycle = s.host.generation.load(Ordering::SeqCst);
                        if !s.active(lifecycle) {
                            return;
                        }
                        Some(lifecycle)
                    } else {
                        None
                    };
                    let _ = tx.try_send(Incoming {
                        id,
                        generation,
                        at: Instant::now(),
                    });
                })
            };
            let mut rt = attempt();
            ready.store(rt.is_ok(), Ordering::Release);
            if events.recv().is_ok() {
                if rt.is_err() {
                    rt = attempt();
                    ready.store(rt.is_ok(), Ordering::Release);
                }
                while events.recv().is_ok() {}
            }
            ready.store(false, Ordering::Release);
            drop(rt);
        })
        .ok()?;
    Some(Early {
        gate,
        clicks: Some(clicks),
        attached: Some(attached),
        registered,
        registration: Some(registration),
    })
}

pub fn start(
    app: AppHandle,
    engine: Arc<Engine>,
    host: Host,
    early_registration: Option<Early>,
) -> Option<NoticePump> {
    let mut runtime = early_registration.or_else(early);
    let registered = runtime
        .as_ref()
        .map(|e| e.registered.clone())
        .unwrap_or_default();
    let shared = Arc::new(Shared {
        engine,
        host,
        registered,
        stop: AtomicBool::new(false),
        hint: Mutex::new(None),
    });
    if let Some(early) = runtime.as_mut() {
        let initial = shared.host.generation.load(Ordering::SeqCst);
        let allow_cold = initial == 1 && shared.active(initial);
        *early.gate.lock().ok()? = Some(Arc::downgrade(&shared));
        let _ = early.attached.as_ref()?.try_send(());
        let clicks = early.clicks.take()?;
        let s = shared.clone();
        thread::Builder::new()
            .name("nf-notice-click".into())
            .spawn(move || {
                let mut last: Option<Instant> = None;
                for incoming in clicks {
                    if s.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Some(lifecycle) = incoming.generation.or(allow_cold.then_some(initial))
                    else {
                        continue;
                    };
                    if !s.active(lifecycle)
                        || incoming.at.elapsed() > CLICK_TTL
                        || last.is_some_and(|t| t.elapsed() < Duration::from_millis(500))
                    {
                        continue;
                    }
                    last = Some(Instant::now());
                    let _ = activate(
                        &app,
                        &s,
                        Click {
                            action: incoming.id,
                            lifecycle,
                            at: incoming.at,
                        },
                    );
                }
            })
            .ok()?;
    }
    let player = player::Player::start(shared.clone());
    let audio = player.sender();
    let (wake, rx) = mpsc::sync_channel(1);
    let s = shared.clone();
    let poller = thread::Builder::new()
        .name("nf-notice-outbox".into())
        .spawn(move || {
            let mut delivery = Delivery::default();
            let mut next = Instant::now();
            while !s.stop.load(Ordering::Acquire) {
                let drain = Instant::now() >= next;
                delivery.update(&s, drain, &audio);
                if drain {
                    next = Instant::now() + POLL;
                }
                if rx.recv_timeout(next.saturating_duration_since(Instant::now()))
                    == Err(mpsc::RecvTimeoutError::Disconnected)
                {
                    break;
                }
            }
        })
        .ok()?;
    Some(NoticePump {
        shared,
        wake,
        player,
        runtime,
        poller: Some(poller),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn id(c: char) -> String {
        c.to_string().repeat(32)
    }
    fn owner(c: char) -> Owner {
        Owner {
            server: id(c),
            epoch: 1,
            profile: id('f'),
            subject: "fixture".into(),
        }
    }
    #[test]
    fn only_32_lower_hex_ids_and_exact_challenges() {
        let a = id('a');
        let b = id('b');
        let mut v =
            json!({"status":"revalidate","actionId":a,"serverId":b,"authEpoch":1,"kind":"chat"});
        assert_eq!(challenge(&v, &a), Some((b.as_str(), 1, "room")));
        for invalid in [a.to_uppercase(), a.repeat(2), format!("{a}/"), "".into()] {
            assert!(challenge(&v, &invalid).is_none());
        }
        for k in ["status", "actionId", "serverId", "authEpoch", "kind"] {
            let old = v[k].take();
            assert!(challenge(&v, &a).is_none());
            v[k] = old;
        }
    }
    #[test]
    fn account_isolation_retry_and_capability_free_projection() {
        let (a, b) = (owner('a'), owner('b'));
        let (x, y) = (id('c'), id('d'));
        let mut l = Ledger::default();
        for (key, o) in [(&x, &a), (&y, &b)] {
            l.tags.insert(key.clone(), (o.clone(), false));
            l.primed.insert(o.clone(), Some(1));
        }
        l.retire(&a, &y);
        assert!(!l.tags[&y].1);
        let mut changed = a.clone();
        changed.epoch = 2;
        l.reconcile(
            &[(a.server.clone(), changed), (b.server.clone(), b.clone())]
                .into_iter()
                .collect(),
        );
        l.retry(|_| false);
        assert!(l.tags[&x].1);
        assert!(!l.tags[&y].1);
        assert!(!l.primed.contains_key(&a));
        l.retry(|id| id == x);
        assert!(!l.tags.contains_key(&x));
        assert!(l.tags.contains_key(&y));
        let h = Hint {
            owner: b.clone(),
            lifecycle: 2,
            action: y.clone(),
            kind: "room",
            target: "room_2".into(),
            ready: Instant::now(),
        };
        assert_eq!(
            h.value(),
            json!({"status":"open","serverId":b.server,"authEpoch":1,"targetKind":"room","targetId":"room_2"})
        );
        assert!(local_item(
            &json!({"locked":false,"items":[{"kind":"chat","resolved":false,"actionId":y}]}),
            &h
        ));
        assert!(!local_item(&json!({"locked":true,"items":[]}), &h));
    }
    #[test]
    fn online_read_never_becomes_a_url_or_command() {
        let mut v = json!({"status":"open","targetKind":"narrator","targetId":"n_42","extra":"not projected"});
        assert_eq!(target(&v, "narrator").as_deref(), Some("n_42"));
        assert!(target(&v, "room").is_none());
        for bad in [
            "https://example.invalid/",
            "../x",
            "x?verb=write",
            "",
            "x/y",
        ] {
            v["targetId"] = json!(bad);
            assert!(target(&v, "narrator").is_none());
        }
        assert!(target(&json!({"status":"unavailable","fallback":"inbox"}), "room").is_none());
    }
}
