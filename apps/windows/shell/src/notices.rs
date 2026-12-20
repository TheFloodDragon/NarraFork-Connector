//! The outbox is a local drain. Views and one-use native decisions use disjoint activations.
#[path = "notice_actions.rs"]
mod actions;
#[path = "notice_audio.rs"]
mod audio;
#[path = "notice_player.rs"]
mod player;
use crate::{
    app::{Host, Server, core},
    os,
    partition::valid_id,
};
pub(crate) use actions::{Activation, ToastContent};
use actions::{DecisionStatus, Detail, Grant, Grants, Quick};
pub(crate) use audio::Cue;
pub use audio::SoundKind;
use connector_app::{Engine, LoginState};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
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
const RESULT_TTL: Duration = Duration::from_secs(3600);
const MAX_TRACKED: usize = 2048;
const MAX_RESULTS: usize = 32;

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
            // A historical subject/timestamp is not current native identity proof.
            && row.login_mode.as_deref() == Some("native")
            && row.login_state == Some(LoginState::Verified)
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

struct Tracked {
    owner: Owner,
    retire: bool,
    quick: Option<String>,
}
#[derive(Default)]
struct Ledger {
    primed: BTreeMap<Owner, Option<u64>>,
    // Includes failed OS withdrawals so that a retry never has to clear another server.
    tags: BTreeMap<String, Tracked>,
}

impl Ledger {
    fn reconcile(&mut self, live: &Owners) {
        let current = |o: &Owner| live.get(&o.server) == Some(o);
        self.primed.retain(|owner, _| current(owner));
        for tracked in self.tags.values_mut() {
            tracked.retire |= !current(&tracked.owner);
        }
    }
    fn retire(&mut self, owner: &Owner, id: &str) {
        if !valid_id(id) {
            return;
        }
        let mut found = false;
        for (notice, tracked) in &mut self.tags {
            if notice == id || tracked.quick.as_deref() == Some(id) {
                found = true;
                if &tracked.owner == owner {
                    tracked.retire = true;
                }
            }
        }
        if !found && self.tags.len() < MAX_TRACKED {
            self.tags.insert(
                id.to_owned(),
                Tracked {
                    owner: owner.clone(),
                    retire: true,
                    quick: None,
                },
            );
        }
    }
    fn retry(&mut self, mut remove: impl FnMut(&str) -> bool) {
        self.tags
            .retain(|id, tracked| !tracked.retire || !remove(id));
    }
    fn allows_feedback(&self, owner: &Owner, notice: &str) -> bool {
        self.tags
            .get(notice)
            .is_some_and(|tracked| &tracked.owner == owner && !tracked.retire)
    }
}

struct Hint {
    owner: Owner,
    lifecycle: u64,
    action: String,
    kind: &'static str,
    waiting: bool,
    target: String,
    ready: Instant,
}
impl Hint {
    fn value(&self) -> Value {
        if self.kind == "inbox" {
            return json!({"status":"inbox","serverId":self.owner.server,"authEpoch":self.owner.epoch});
        }
        json!({"status":"open","serverId":self.owner.server,"authEpoch":self.owner.epoch,
            "targetKind":self.kind,"targetId":self.target})
    }
}
struct DecisionResult {
    owner: Owner,
    lifecycle: u64,
    status: DecisionStatus,
    at: Instant,
}
impl DecisionResult {
    fn value(&self) -> Value {
        json!({"status":"decision","serverId":self.owner.server,"authEpoch":self.owner.epoch,
            "decisionStatus":self.status.code()})
    }
}
struct Shared {
    engine: Arc<Engine>,
    host: Host,
    registered: Arc<AtomicBool>,
    stop: AtomicBool,
    hint: Mutex<Option<Hint>>,
    book: Mutex<Ledger>,
    grants: Mutex<Grants<Owner>>,
    results: Mutex<VecDeque<DecisionResult>>,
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
    fn can_decide(&self, owner: &Owner, lifecycle: u64) -> bool {
        // A native button is allowed with a hidden manager, but never on an unknown/locked
        // desktop. Do not fabricate foreground evidence or bring a window forward to approve.
        self.current(owner, lifecycle)
            && os::NotificationRuntime::decision_desktop_unlocked()
            && core(&self.engine, json!({"op":"device.state"}), true)
                .is_ok_and(|s| s["device"]["locked"] == false && s["device"]["online"] == true)
            && self.current(owner, lifecycle)
    }
    fn clear_private(&self) {
        self.prune(|_| true);
        if let Ok(mut grants) = self.grants.lock() {
            grants.clear();
        }
        if let Ok(mut results) = self.results.lock() {
            results.clear();
        }
    }
    fn reconcile_private(&self, live: &Owners, lifecycle: u64) {
        if let Ok(mut grants) = self.grants.lock() {
            grants.reconcile(lifecycle, |o| live.get(&o.server) == Some(o));
        }
        if let Ok(mut results) = self.results.lock() {
            results.retain(|r| {
                r.lifecycle == lifecycle
                    && live.get(&r.owner.server) == Some(&r.owner)
                    && r.at.elapsed() <= RESULT_TTL
            });
        }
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
    lifecycle: Option<u64>,
    lock_cleared: bool,
}
impl Delivery {
    fn update(&mut self, shared: &Shared, drain: bool, audio: &player::Sender) {
        // Serialize replacement toasts with withdrawals, including results arriving while
        // another device resolves the item. A retired tag must never be resurrected.
        let Ok(mut book) = shared.book.lock() else {
            return;
        };
        let lifecycle = shared.host.generation.load(Ordering::SeqCst);
        if self
            .lifecycle
            .replace(lifecycle)
            .is_some_and(|old| old != lifecycle)
        {
            book.reconcile(&Owners::new());
            shared.clear_private();
        }
        if !shared.active(lifecycle) {
            book.reconcile(&Owners::new());
            shared.clear_private();
            if !shared.host.unlocked.load(Ordering::SeqCst) && !self.lock_cleared {
                self.lock_cleared = os::withdraw_all_notifications().is_ok();
                if self.lock_cleared {
                    book.tags.clear();
                }
            }
            book.retry(|id| os::withdraw_notification(id).is_ok());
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
        book.reconcile(&live);
        shared.reconcile_private(&live, lifecycle);
        shared
            .prune(|h| live.get(&h.owner.server) != Some(&h.owner) || h.ready.elapsed() > HINT_TTL);
        if !permission() {
            book.reconcile(&Owners::new());
            shared.clear_private();
            book.retry(|id| os::withdraw_notification(id).is_ok());
            return;
        }
        book.retry(|id| os::withdraw_notification(id).is_ok());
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
                book.retire(owner, id);
                shared.prune(|h| h.owner == *owner && h.action == *id);
            }
            if let Ok(mut grants) = shared.grants.lock() {
                grants.withdraw(owner, &removed);
            }
            book.retry(|id| os::withdraw_notification(id).is_ok());
            // Never reconstruct OS notifications from inbox/history. Discard the initial local
            // backlog after boot, lock or a change of binding/permission, including its sound bits.
            let Some(previous) = book.primed.insert(owner.clone(), audio_epoch) else {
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
                    || book.tags.contains_key(id)
                    || book.tags.len() >= MAX_TRACKED
                {
                    continue;
                }
                if !shared.current(owner, lifecycle) {
                    break;
                }
                let quick = Quick::from_row(row).filter(|q| !removed.contains(q.action.as_str()));
                let nonce = quick.as_ref().and_then(|q| {
                    let nonce = uuid::Uuid::new_v4().simple().to_string();
                    shared
                        .grants
                        .lock()
                        .ok()?
                        .insert(
                            nonce.clone(),
                            Grant {
                                owner: owner.clone(),
                                lifecycle,
                                notice: id.into(),
                                quick: q.clone(),
                            },
                        )
                        .then_some(nonce)
                });
                let content = ToastContent::notification(
                    Detail::from_row(row),
                    quick.as_ref().zip(nonce.as_deref()),
                );
                if matches!(
                    os::present_notification(id, &content),
                    Ok(os::ToastSubmission::Submitted)
                ) {
                    let stale = !shared.current(owner, lifecycle);
                    book.tags.insert(
                        id.to_owned(),
                        Tracked {
                            owner: owner.clone(),
                            retire: stale,
                            quick: quick.as_ref().map(|q| q.action.clone()),
                        },
                    );
                    if stale {
                        if let (Some(nonce), Ok(mut grants)) = (&nonce, shared.grants.lock()) {
                            grants.remove(nonce);
                        }
                    } else if sound
                        && let Some(epoch) = stable_epoch
                        && let Some(kind) = row["kind"].as_str().and_then(SoundKind::parse)
                        && !kind.host_event()
                    {
                        audio.claimed(owner, lifecycle, kind, epoch);
                    }
                } else if let (Some(nonce), Ok(mut grants)) = (&nonce, shared.grants.lock()) {
                    grants.remove(nonce);
                }
            }
            book.retry(|id| os::withdraw_notification(id).is_ok());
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
                        && row["kind"].as_str() == Some(if h.waiting { "waiting" } else { "chat" })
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
    let verified = core(&shared.engine, json!({"op":"service.notice","serverId":owner.server,"authEpoch":epoch,"actionId":click.action}), true)
        .unwrap_or_else(|_| json!({"status":"unavailable","fallback":"inbox"}));
    let waiting = kind == "narrator";
    // An outline target is a blockId, not a narratorId or a URL. Until the desktop has a
    // scoped outline reader, keep all block/space/pending identifiers out of its route.
    let (kind, target) = match target(&verified, kind) {
        Some(target) => (kind, target),
        None => ("inbox", String::new()),
    };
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
            waiting,
            target,
            ready: Instant::now(),
        });
    }
    Some(())
}

fn retire_grant(shared: &Shared, grant: &Grant<Owner>) {
    if let Ok(mut book) = shared.book.lock() {
        book.retire(&grant.owner, &grant.notice);
        book.retry(|id| os::withdraw_notification(id).is_ok());
    }
}

fn feedback(shared: &Shared, grant: &Grant<Owner>, content: &ToastContent) -> bool {
    let Ok(mut book) = shared.book.lock() else {
        return false;
    };
    if !book.allows_feedback(&grant.owner, &grant.notice)
        || !shared.current(&grant.owner, grant.lifecycle)
    {
        return false;
    }
    let shown = matches!(
        os::present_notification(&grant.notice, content),
        Ok(os::ToastSubmission::Submitted)
    );
    if !shared.current(&grant.owner, grant.lifecycle) {
        book.retire(&grant.owner, &grant.notice);
        book.retry(|id| os::withdraw_notification(id).is_ok());
        return false;
    }
    shown
}

fn decide(
    app: &AppHandle,
    shared: &Arc<Shared>,
    notice: String,
    nonce: String,
    lifecycle: u64,
    at: Instant,
) -> Option<()> {
    if !shared.active(lifecycle) || at.elapsed() > CLICK_TTL || !permission() {
        return None;
    }
    // This token exists only for a toast actually emitted by this native process. The COM
    // callback has already authenticated the OS caller. Take before any I/O: no double send.
    let grant = shared.grants.lock().ok()?.claim(&nonce, &notice);
    let Some(grant) = grant else {
        // Old/cold notifications cannot regain a write capability. Only their view ID survives.
        return activate(
            app,
            shared,
            Click {
                action: notice,
                lifecycle,
                at,
            },
        );
    };
    if grant.lifecycle != lifecycle || !shared.current(&grant.owner, lifecycle) {
        retire_grant(shared, &grant);
        return None;
    }
    shared.prune(|h| h.owner == grant.owner && h.action == notice);
    let checking = feedback(shared, &grant, &ToastContent::checking());
    let status = if !checking
        || at.elapsed() > CLICK_TTL
        || !permission()
        || !shared.can_decide(&grant.owner, lifecycle)
    {
        DecisionStatus::Unavailable
    } else {
        let submitting = feedback(shared, &grant, &ToastContent::submitting());
        if !submitting || at.elapsed() > CLICK_TTL || !shared.can_decide(&grant.owner, lifecycle) {
            DecisionStatus::Unavailable
        } else {
            // Never send target IDs, URLs, verbs, summary text or caller-supplied parameters.
            // The Core binds this one-use action to the exact server-side version and policy.
            match core(
                &shared.engine,
                json!({"op":"service.decide", "serverId":grant.owner.server,
                "authEpoch":grant.owner.epoch,"actionId":grant.quick.action}),
                true,
            ) {
                Ok(reply) => DecisionStatus::from_reply(&reply),
                Err(error)
                    if matches!(error.as_str(), "unsupportedNativeOperation" | "notVerified") =>
                {
                    DecisionStatus::Unavailable
                }
                Err(_) => DecisionStatus::Unknown, // Possibly sent: never automatically retry.
            }
        }
    };
    if !shared.current(&grant.owner, lifecycle) {
        retire_grant(shared, &grant);
        return None;
    }
    if let Ok(mut results) = shared.results.lock() {
        if results.len() >= MAX_RESULTS {
            results.pop_front();
        }
        results.push_back(DecisionResult {
            owner: grant.owner.clone(),
            lifecycle,
            status,
            at: Instant::now(),
        });
    }
    // Same tag/group, silent, no new button. Do not open or focus the manager on a decision.
    let _ = feedback(shared, &grant, &ToastContent::result(status));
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
        let hint = self.shared.hint.lock().ok()?.take();
        let Some(h) = hint else {
            // Retain background decisions until the user returns. No navigation, service read
            // or additional decision is required to display this fixed, capability-free result.
            if !self.shared.interactive() {
                return None;
            }
            let mut results = self.shared.results.lock().ok()?;
            while let Some(result) = results.pop_front() {
                if result.at.elapsed() <= RESULT_TTL
                    && self.shared.current(&result.owner, result.lifecycle)
                {
                    return Some(result.value());
                }
            }
            return None;
        };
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
        self.shared.clear_private();
        self.refresh();
        drop(self.runtime.take());
        if let Some(t) = self.poller.take() {
            let _ = t.join();
        }
        let _ = os::withdraw_all_notifications(); // OS verifies this installed, non-elevated executable.
    }
}

struct Incoming {
    activation: Activation,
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
                os::NotificationRuntime::start(move |activation| {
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
                        activation,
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
        book: Mutex::new(Ledger::default()),
        grants: Mutex::new(Grants::default()),
        results: Mutex::new(VecDeque::new()),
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
                    match incoming.activation {
                        Activation::View(action) => {
                            let _ = activate(
                                &app,
                                &s,
                                Click {
                                    action,
                                    lifecycle,
                                    at: incoming.at,
                                },
                            );
                        }
                        Activation::Decide { notice, nonce } => {
                            let _ = decide(&app, &s, notice, nonce, lifecycle, incoming.at);
                        }
                    }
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
    fn verified_server() -> Server {
        serde_json::from_value(json!({
            "id":id('a'),"name":"fixture","url":"https://example.invalid",
            "profile":id('f'),"selected":true,"authEpoch":1,"userId":"historical-subject",
            "cleanup":null,"loginMode":"native","loginState":"verified","verifiedAt":42
        }))
        .unwrap()
    }
    #[test]
    fn nonverified_states_with_historical_identity_retire_notice_owners() {
        let row = verified_server();
        let current = Owner::from_row(row.clone()).unwrap();
        for state in [
            LoginState::Locked,
            LoginState::Cleanup,
            LoginState::Disconnected,
            LoginState::Offline,
            LoginState::Checking,
            LoginState::Unverified,
            LoginState::WebUnknown,
            LoginState::SignedOut,
            LoginState::Mfa,
            LoginState::Expired,
            LoginState::Unavailable,
            LoginState::Mismatch,
        ] {
            let mut stale = row.clone();
            stale.login_state = Some(state);
            assert!(stale.user_id.is_some() && stale.verified_at.is_some());
            assert!(Owner::from_row(stale.clone()).is_none(), "{state:?}");
            let live: Owners = [stale]
                .into_iter()
                .filter_map(Owner::from_row)
                .map(|owner| (owner.server.clone(), owner))
                .collect();
            let mut book = Ledger::default();
            book.tags.insert(
                id('b'),
                Tracked {
                    owner: current.clone(),
                    retire: false,
                    quick: None,
                },
            );
            book.reconcile(&live);
            assert!(book.tags[&id('b')].retire, "{state:?}");
        }
    }
    #[test]
    fn only_explicit_verified_native_login_can_become_a_notice_owner() {
        let row = verified_server();
        assert!(Owner::from_row(row.clone()).is_some());
        for mode in [None, Some("web"), Some("Native"), Some("unknown")] {
            let mut untrusted = row.clone();
            untrusted.login_mode = mode.map(str::to_owned);
            assert!(Owner::from_row(untrusted).is_none());
        }
        let mut legacy = row;
        legacy.login_state = None;
        assert!(Owner::from_row(legacy).is_none());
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
            l.tags.insert(
                key.clone(),
                Tracked {
                    owner: o.clone(),
                    retire: false,
                    quick: None,
                },
            );
            l.primed.insert(o.clone(), Some(1));
        }
        l.retire(&a, &y);
        assert!(!l.tags[&y].retire);
        let mut changed = a.clone();
        changed.epoch = 2;
        l.reconcile(
            &[(a.server.clone(), changed), (b.server.clone(), b.clone())]
                .into_iter()
                .collect(),
        );
        l.retry(|_| false);
        assert!(l.tags[&x].retire);
        assert!(!l.tags[&y].retire);
        assert!(!l.primed.contains_key(&a));
        l.retry(|id| id == x);
        assert!(!l.tags.contains_key(&x));
        assert!(l.tags.contains_key(&y));
        let h = Hint {
            owner: b.clone(),
            lifecycle: 2,
            action: y.clone(),
            kind: "room",
            waiting: false,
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
    fn quick_withdrawals_retire_the_owning_view_tag_only() {
        let (a, b) = (owner('a'), owner('b'));
        let (view, quick) = (id('c'), id('d'));
        let mut ledger = Ledger::default();
        ledger.tags.insert(
            view.clone(),
            Tracked {
                owner: a.clone(),
                retire: false,
                quick: Some(quick.clone()),
            },
        );
        ledger.retire(&b, &quick);
        assert!(!ledger.tags[&view].retire);
        ledger.retire(&a, &quick);
        assert!(ledger.tags[&view].retire);
        let mut removed = Vec::new();
        ledger.retry(|id| {
            removed.push(id.to_owned());
            true
        });
        assert_eq!(removed, vec![view]);
        assert!(ledger.tags.is_empty());
    }
    #[test]
    fn delayed_feedback_cannot_resurrect_a_withdrawn_or_rebound_notification() {
        let owner = owner('a');
        let notice = id('b');
        let quick = id('c');
        let mut ledger = Ledger::default();
        ledger.tags.insert(
            notice.clone(),
            Tracked {
                owner: owner.clone(),
                retire: false,
                quick: Some(quick.clone()),
            },
        );
        assert!(ledger.allows_feedback(&owner, &notice));
        ledger.retire(&owner, &quick);
        assert!(!ledger.allows_feedback(&owner, &notice));
        ledger.retry(|_| false); // An OS removal failure is not permission to replace the toast.
        assert!(!ledger.allows_feedback(&owner, &notice));
        ledger.retry(|_| true);
        assert!(!ledger.allows_feedback(&owner, &notice));
        let mut changed = owner.clone();
        changed.epoch += 1;
        ledger.tags.insert(
            notice.clone(),
            Tracked {
                owner: changed.clone(),
                retire: false,
                quick: None,
            },
        );
        assert!(!ledger.allows_feedback(&owner, &notice));
        assert!(ledger.allows_feedback(&changed, &notice));
        ledger.retire(&owner, &notice);
        assert!(ledger.allows_feedback(&changed, &notice));
    }
    #[test]
    fn outline_views_fall_back_without_projecting_block_or_pending_identifiers() {
        let value = json!({"status":"open","targetKind":"outline","targetId":"block_42",
            "spaceId":"private_space","pendingId":"pending_1"});
        assert!(target(&value, "narrator").is_none());
        assert!(target(&value, "room").is_none());
        let owner = owner('a');
        let hint = Hint {
            owner: owner.clone(),
            lifecycle: 1,
            action: id('c'),
            kind: "inbox",
            waiting: true,
            target: String::new(),
            ready: Instant::now(),
        };
        assert_eq!(
            hint.value(),
            json!({"status":"inbox","serverId":owner.server,"authEpoch":1})
        );
        assert!(local_item(
            &json!({"locked":false,"items":[{
            "kind":"waiting","resolved":false,"actionId":id('c')}]}),
            &hint
        ));
    }
    #[test]
    fn decision_results_are_capability_free_and_fixed() {
        let owner = owner('a');
        let result = DecisionResult {
            owner: owner.clone(),
            lifecycle: 1,
            status: DecisionStatus::Changed,
            at: Instant::now(),
        };
        assert_eq!(
            result.value(),
            json!({"status":"decision","serverId":owner.server,
            "authEpoch":1,"decisionStatus":"changed"})
        );
        for private in ["actionId", "nonce", "summary", "targetId", "pendingId"] {
            assert!(result.value().get(private).is_none());
        }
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
