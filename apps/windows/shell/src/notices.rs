//! Only the one-shot native outbox can submit a card. Only one of its two unguessable
//! button handles can request a decision; an action ID alone can only open a view.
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
use tauri::AppHandle;
use os::{ToastActivation, ToastButtons, ToastCard, ToastCategory};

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
    name: String,
    url: String,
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
                name: row.name,
                url: row.url,
            })
    }
    fn https(&self) -> bool {
        url::Url::parse(&self.url).is_ok_and(|u| {
            u.scheme() == "https" && u.has_host() && u.port() != Some(0) && u.username().is_empty()
                && u.password().is_none() && u.query().is_none() && u.fragment().is_none()
        })
    }
    fn binding(&self) -> crate::preload::Binding {
        crate::preload::Binding {
            server_id: self.server.clone(), auth_epoch: self.epoch, profile: self.profile.clone(),
            url: self.url.clone(), user_id: Some(self.subject.clone()),
        }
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

fn policy(engine: &Engine, owner: &Owner) -> Option<Value> {
    core(engine, json!({"op":"policy.get","scope":"server","serverId":owner.server}), false)
        .ok().filter(|p| p["scope"] == "server" && p["serverId"].as_str() == Some(&owner.server))
}

fn enabled(policy: &Value, name: &str) -> bool {
    let row = &policy["settings"][name];
    row["value"] == true && row["active"] == true
}

fn card<'a>(row: &'a Value, owner: &'a Owner, settings: &Value, issued: Instant) -> Option<ToastCard<'a>> {
    let kind = row["kind"].as_str()?;
    let detail = match row.get("detail") {
        Some(v) => v.as_str()?,
        None => kind, // An older, coarse-grained claim may only display a view button.
    };
    let category = ToastCategory::parse(kind, detail)?;
    if !enabled(settings, category.setting()) {
        return None;
    }
    let zh = os::notification_language(settings["settings"]["language"]["value"].as_str());
    let nonce = || uuid::Uuid::new_v4().simple().to_string();
    let mut card = ToastCard::new(row["actionId"].as_str()?, category, zh, nonce())?;
    card.server_name = &owner.name;
    if category == ToastCategory::Permission && owner.https() && enabled(settings, "allowApprove")
        && row["canDecide"] == true && let Some(label) = row["requestLabel"].as_str()
    {
        card.enable_buttons(label, issued, nonce);
    }
    Some(card)
}

struct Grant {
    owner: Owner,
    lifecycle: u64,
    view: String,
    buttons: Option<ToastButtons>,
}

#[derive(Debug, PartialEq, Eq)]
enum Gesture {
    View,
    Decide(&'static str),
}
#[derive(Default)]
struct Grants(BTreeMap<String, Grant>);
impl Grants {
    fn redeem(&mut self, click: &Click, owner: &Owner) -> Option<Gesture> {
        // Opening the body, either button or an invalid activation consumes both choices.
        let grant = self.0.remove(&click.action)?;
        if grant.owner != *owner || grant.lifecycle != click.lifecycle {
            return None;
        }
        let handle = click.handle.as_deref()?;
        if handle == grant.view {
            return Some(Gesture::View);
        }
        if !owner.https() {
            return None;
        }
        grant.buttons?.redeem(handle, Instant::now()).map(Gesture::Decide)
    }
}

#[derive(Default)]
struct Ledger {
    primed: BTreeMap<Owner, Option<u64>>,
    // Includes failed OS withdrawals so that a retry never has to clear another server.
    tags: BTreeMap<String, Tag>,
}
struct Tag {
    owner: Owner,
    category: Option<ToastCategory>,
    has_buttons: bool,
    retire: bool,
}

impl Ledger {
    fn reconcile(&mut self, live: &Owners) {
        let current = |o: &Owner| live.get(&o.server) == Some(o);
        self.primed.retain(|owner, _| current(owner));
        for tag in self.tags.values_mut() {
            tag.retire |= !current(&tag.owner);
        }
    }
    fn retire(&mut self, owner: &Owner, id: &str) {
        if !valid_id(id) {
            return;
        }
        if let Some(tag) = self.tags.get_mut(id) {
            if tag.owner == *owner {
                tag.retire = true;
            }
        } else if self.tags.len() < MAX_TRACKED {
            self.tags.insert(id.to_owned(), Tag {
                owner: owner.clone(), category: None, has_buttons: false, retire: true,
            });
        }
    }
    fn apply_policy(&mut self, owner: &Owner, settings: &Value) {
        for tag in self.tags.values_mut().filter(|tag| tag.owner == *owner) {
            tag.retire |= tag.category.is_none_or(|c| !enabled(settings, c.setting()))
                || (tag.has_buttons && !enabled(settings, "allowApprove"));
        }
    }
    fn retry(&mut self, mut remove: impl FnMut(&str) -> bool) {
        self.tags.retain(|id, tag| !tag.retire || !remove(id));
    }
    fn flush(&mut self, shared: &Shared) {
        // Revocation is immediate even when the operating system refuses a history removal.
        if let Ok(mut grants) = shared.grants.lock() {
            let now = Instant::now();
            grants.0.retain(|id, grant| {
                grant.buttons.as_ref().is_none_or(|b| b.fresh(now))
                    && self.tags.get(id).is_some_and(|tag| !tag.retire)
            });
            for (id, tag) in &mut self.tags {
                tag.retire |= !grants.0.contains_key(id);
            }
        }
        self.retry(|id| os::withdraw_notification(id).is_ok());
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
        if self.kind == "inbox" {
            return json!({"status":"inbox","serverId":self.owner.server,"authEpoch":self.owner.epoch});
        }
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
    grants: Mutex<Grants>,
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
    fn foreground(&self, require_online: bool) -> bool {
        core(&self.engine, json!({"op":"device.state"}), true).is_ok_and(|s| {
            let d = &s["device"];
            d["locked"] == false && d["foreground"] == true && (!require_online || d["online"] == true)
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
            self.book.flush(shared);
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
            self.book.flush(shared);
            return;
        }
        self.book.flush(shared);
        for owner in live.values() {
            if !drain && !self.book.tags.values().any(|tag| tag.owner == *owner) {
                continue;
            }
            if !shared.current(owner, lifecycle) {
                continue;
            }
            let settings = policy(&shared.engine, owner).unwrap_or_default();
            self.book.apply_policy(owner, &settings);
            self.book.flush(shared);
            if !drain {
                continue;
            }
            let audio_epoch = crate::native::sound_owner::epoch(&owner.profile);
            let issued = Instant::now();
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
                shared.prune(|h| h.kind != "inbox" && h.owner == *owner && h.action == *id);
            }
            self.book.flush(shared);
            // Never reconstruct OS notifications from inbox/history. Discard the initial local
            // backlog after boot, lock or a change of binding/permission, including its sound bits.
            let Some(previous) = self.book.primed.insert(owner.clone(), audio_epoch) else {
                continue;
            };
            // A page may have already sounded a newly drained claim before closing/yielding.
            // One silent batch at handoff; the toast still goes through normally.
            let stable_epoch = audio_epoch.filter(|e| previous == Some(*e));
            let Some(claims) = data["actionIds"].as_array().filter(|ids| ids.len() == notices.len()) else {
                continue;
            };
            let mut seen = BTreeSet::new();
            if !claims.iter().zip(notices).all(|(id, row)| {
                id == &row["actionId"] && id.as_str().is_some_and(|s| valid_id(s) && seen.insert(s))
            }) {
                continue;
            }
            for row in notices {
                let (Some(card), Some(sound)) = (card(row, owner, &settings, issued), row["sound"].as_bool()) else {
                    continue;
                };
                let id = card.action;
                if removed.contains(id)
                    || self.book.tags.contains_key(id)
                    || self.book.tags.len() >= MAX_TRACKED
                {
                    continue;
                }
                if !shared.current(owner, lifecycle) {
                    break;
                }
                if matches!(os::present_notification(&card), Ok(os::ToastSubmission::Submitted)) {
                    let stale = !shared.current(owner, lifecycle);
                    self.book.tags.insert(id.to_owned(), Tag {
                        owner: owner.clone(), category: Some(card.category),
                        has_buttons: card.buttons.is_some(), retire: stale,
                    });
                    // Do not issue authority on a suppressed/failed Show or a historical row.
                    if !stale && let Ok(mut grants) = shared.grants.lock() {
                        grants.0.insert(id.to_owned(), Grant {
                            owner: owner.clone(), lifecycle, view: card.view, buttons: card.buttons,
                        });
                    }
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
            self.book.flush(shared);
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
        "waiting" | "done" => "narrator",
        "chat" => "room",
        "review" => "inbox",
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
fn claimed_item<'a>(v: &'a Value, action: &str) -> Option<&'a Value> {
    if v["locked"] != false {
        return None;
    }
    let items = v["items"].as_array().filter(|rows| rows.len() <= 128)?;
    let mut found = items.iter().filter(|r| r["actionId"].as_str() == Some(action));
    let row = found.next()?;
    (found.next().is_none() && row["presentationClaimed"] == true).then_some(row)
}
fn local_item(v: &Value, h: &Hint) -> bool {
    claimed_item(v, &h.action).is_some_and(|row| {
        matches!((h.kind, row["kind"].as_str()),
            ("narrator", Some("done")) | ("narrator", Some("waiting")) | ("room", Some("chat")))
            && (row["resolved"] == false || row["kind"] == "done")
    })
}
fn can_decide(settings: &Value, item: &Value) -> bool {
    enabled(settings, "notifyWaiting") && enabled(settings, "allowApprove")
        && item["kind"] == "waiting" && item["detail"] == "permission"
        && item["presentationClaimed"] == true && item["resolved"] == false
        && item["read"] == false && item["writeState"] == ""
}
fn handled(v: &Value) -> bool {
    v["status"] == "success" && v["retry"] == false
}

struct Click {
    action: String,
    handle: Option<String>,
    lifecycle: u64,
    at: Instant,
}

// Going foreground deliberately invalidates the old /me proof. Only a live,
// locally minted toast gesture may resume this exact session; never a bare ID.
fn resume_notice(app: &AppHandle, shared: &Shared, owner: &Owner, click: &Click) -> bool {
    let verified = || core(&shared.engine, json!({"op":"service.status","serverId":owner.server}), false)
        .is_ok_and(|s| s["authEpoch"] == owner.epoch && s["verified"] == true);
    if verified() {
        return true;
    }
    let deadline = click.at + CLICK_TTL;
    let active = || Instant::now() < deadline && shared.current(owner, click.lifecycle)
        && shared.foreground(true) && os::notification_unlocked() && crate::app::notice_manager_focused(app);
    if !owner.https() || !active() {
        return false;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    crate::auth::start(
        app.clone(), shared.host.clone(), shared.engine.clone(),
        json!({"op":"nativeRestore","serverId":owner.server}),
        Some((owner.binding(), click.lifecycle, deadline)),
        move |result| { let _ = tx.try_send(result); },
    );
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(reply)) if reply["status"] == "verified" => (),
        // A simultaneous reader restore owns the shared native auth gate. Wait for
        // that bounded operation and check the exact scope, never restart it.
        Ok(Err(code)) if code == "busy" => {
            while shared.host.auth_busy.load(Ordering::Acquire) && active() {
                thread::sleep(Duration::from_millis(80));
            }
        }
        _ => return false,
    }
    active() && verified()
}

fn activate(app: &AppHandle, shared: &Arc<Shared>, click: Click) -> Option<()> {
    let lifecycle = click.lifecycle;
    if !shared.active(lifecycle) || click.at.elapsed() > CLICK_TTL || !permission() || !os::notification_unlocked() {
        return None;
    }
    // A valid card can still identify its owner while the foreground /me check is
    // pending. Legacy/cold clicks must instead resolve to a claimed local inbox row.
    let owner = shared.grants.lock().ok()?.0.get(&click.action)
        .filter(|g| g.lifecycle == lifecycle).map(|g| g.owner.clone());
    let owner = owner.or_else(|| {
        let request = core(&shared.engine, json!({"op":"inbox.view","actionId":click.action}), false).ok()?;
        let (server, epoch, _) = challenge(&request, &click.action)?;
        let local = core(&shared.engine, json!({"op":"inbox.list","serverId":server}), false).ok()?;
        claimed_item(&local, &click.action)?;
        selected(&shared.engine)?.remove(server).filter(|o| o.epoch == epoch)
    })?;
    let gesture = shared.grants.lock().ok()?.redeem(&click, &owner);
    if !shared.current(&owner, lifecycle) {
        return None;
    }
    shared.prune(|_| true);
    // Reveal the existing local manager. Do not navigate it, create a pane or pass it any data.
    let ui = app.clone();
    let s = shared.clone();
    let (shown, rx) = mpsc::sync_channel(1);
    let expires = click.at + CLICK_TTL;
    app.run_on_main_thread(move || {
        let ok = s.active(lifecycle)
            && Instant::now() < expires
            && crate::app::show_notice_manager(&ui, &s.host)
            && s.active(lifecycle);
        let _ = shown.try_send(ok);
    })
    .ok()?;
    if !rx.recv_timeout(Duration::from_secs(1)).ok()? {
        return None;
    }
    // Only the real focus event updates the Core's foreground evidence.
    let end = Instant::now() + Duration::from_secs(2);
    while !shared.foreground(false) || !crate::app::notice_manager_focused(app) {
        if !shared.active(lifecycle) || Instant::now() >= end {
            return None;
        }
        thread::sleep(Duration::from_millis(80));
    }
    // Offline activation can reveal an account's local inbox, not a target or a write.
    let live = |online| {
        click.at.elapsed() < CLICK_TTL && shared.current(&owner, lifecycle)
            && shared.foreground(online) && permission() && os::notification_unlocked()
            && crate::app::notice_manager_focused(app) && shared.active(lifecycle)
    };
    let revalidate = || {
        if gesture.is_none() || !live(true) || !resume_notice(app, shared, &owner, &click) || !live(true) {
            return None;
        }
        let request = core(&shared.engine, json!({"op":"inbox.view","actionId":click.action}), false).ok()?;
        let (server, epoch, kind) = challenge(&request, &click.action)?;
        if server != owner.server || epoch != owner.epoch {
            return None;
        }
        let local = core(&shared.engine, json!({"op":"inbox.list","serverId":owner.server}), false).ok()?;
        let item = claimed_item(&local, &click.action)?;
        (item["kind"] == request["kind"]).then(|| (kind, item.clone()))
    };
    let current = revalidate();
    let destination = match (gesture, current) {
        // An ambiguous reply must never restart a write or trigger a second read/ack.
        (Some(Gesture::Decide(verb)), Some(("narrator", item)))
            if policy(&shared.engine, &owner).is_some_and(|p| can_decide(&p, &item)) && live(true) =>
        {
            let response = core(&shared.engine, json!({"op":"service.decision",
                "serverId":owner.server,"authEpoch":owner.epoch,"actionId":click.action,"verb":verb}), true);
            if response.is_ok_and(|reply| handled(&reply)) {
                let _ = os::withdraw_notification(&click.action);
                return Some(());
            }
            None
        }
        (Some(Gesture::View), Some((kind, _))) if kind != "inbox" && live(true) => {
            core(&shared.engine, json!({"op":"service.notice","serverId":owner.server,
                "authEpoch":owner.epoch,"actionId":click.action}), true).ok()
                .and_then(|verified| target(&verified, kind)).map(|id| (kind, id))
        }
        _ => None,
    };
    if !live(destination.is_some()) {
        return None;
    }
    let (kind, target) = destination.unwrap_or(("inbox", String::new()));
    *shared.hint.lock().ok()? = Some(Hint {
        owner,
        lifecycle,
        action: click.action,
        kind,
        target,
        ready: Instant::now(),
    });
    if shared.active(lifecycle) {
        crate::app::notice_ready(app);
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
            || !os::notification_unlocked()
            || !self.shared.foreground(h.kind != "inbox")
        {
            return None;
        }
        if h.kind == "inbox" {
            return Some(h.value());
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
    activation: ToastActivation,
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
        grants: Mutex::new(Grants::default()),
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
                            action: incoming.activation.action,
                            handle: incoming.activation.handle,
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
            name: "Work".into(),
            url: "https://fixture.invalid/".into(),
        }
    }
    fn settings() -> Value {
        json!({"settings":{
            "language":{"value":"zh-CN"},
            "notifyWaiting":{"active":true,"value":true},
            "allowApprove":{"active":true,"value":true}
        }})
    }
    #[test]
    fn only_an_identifiable_https_permission_claim_may_have_buttons() {
        let mut o = owner('b');
        let now = Instant::now();
        let mut p = settings();
        let mut row = json!({"actionId":id('a'),"kind":"waiting","detail":"permission",
            "canDecide":true,"requestLabel":"Read #aaaaaaaa","sound":true});
        assert!(card(&row, &o, &p, now).unwrap().buttons.is_some());
        for key in ["canDecide", "requestLabel", "detail"] {
            let old = row.as_object_mut().unwrap().remove(key).unwrap();
            assert!(card(&row, &o, &p, now).unwrap().buttons.is_none());
            row[key] = old;
        }
        o.url = "http://fixture.invalid/".into();
        assert!(card(&row, &o, &p, now).unwrap().buttons.is_none());
        o.url = "https://fixture.invalid/".into();
        p["settings"]["allowApprove"]["value"] = json!(false);
        assert!(card(&row, &o, &p, now).unwrap().buttons.is_none());
        p["settings"]["notifyWaiting"]["active"] = json!(false);
        assert!(card(&row, &o, &p, now).is_none());
    }
    #[test]
    fn both_choices_are_consumed_even_if_revalidation_or_delivery_fails() {
        let o = owner('a');
        let action = id('b');
        let at = Instant::now();
        let fresh = || {
            let mut card = ToastCard::new(&action, ToastCategory::Permission, false, id('f')).unwrap();
            let mut tokens = [id('c'), id('d')].into_iter();
            card.enable_buttons("Read #bbbbbbbb", at, || tokens.next().unwrap());
            Grants([(action.clone(), Grant { owner: o.clone(), lifecycle: 1, view: card.view, buttons: card.buttons })].into())
        };
        let click = |handle, lifecycle| Click { action: action.clone(), handle, lifecycle, at };
        let approve = click(Some(id('c')), 1);
        let deny = click(Some(id('d')), 1);
        let mut grants = fresh();
        assert_eq!(grants.redeem(&approve, &o), Some(Gesture::Decide("approve")));
        assert_eq!(grants.redeem(&deny, &o), None);
        assert_eq!(fresh().redeem(&deny, &o), Some(Gesture::Decide("deny")));
        let mut opened = fresh();
        assert_eq!(opened.redeem(&click(Some(id('f')), 1), &o), Some(Gesture::View));
        assert_eq!(opened.redeem(&approve, &o), None);
        assert_eq!(fresh().redeem(&click(Some(id('c')), 2), &o), None);
        assert_eq!(fresh().redeem(&approve, &owner('d')), None);
        let mut switched = o.clone();
        switched.epoch += 1;
        assert_eq!(fresh().redeem(&approve, &switched), None);
        assert_eq!(Grants::default().redeem(&approve, &o), None); // cold start
        for button in [None, Some(id('e'))] {
            let mut grants = fresh();
            assert_eq!(grants.redeem(&click(button, 1), &o), None);
            assert_eq!(grants.redeem(&approve, &o), None);
        }
    }
    #[test]
    fn duplicate_unclaimed_stale_or_ambiguous_rows_never_authorize_a_write() {
        let action = id('d');
        let mut item = json!({"actionId":action,"kind":"waiting","detail":"permission",
            "read":false,"resolved":false,"writeState":"","presentationClaimed":true});
        assert!(can_decide(&settings(), &item));
        assert!(claimed_item(&json!({"locked":false,"items":[item,item]}), &action).is_none());
        assert!(claimed_item(&json!({"locked":true,"items":[item]}), &action).is_none());
        for key in ["resolved", "read", "writeState", "detail", "kind"] {
            let old = item[key].take();
            assert!(!can_decide(&settings(), &item));
            item[key] = old;
        }
        item["presentationClaimed"] = json!(false);
        assert!(claimed_item(&json!({"locked":false,"items":[item]}), &action).is_none());
        assert!(handled(&json!({"status":"success","retry":false})));
        for v in [json!({"status":"success"}), json!({"status":"success","retry":true}),
            json!({"status":"unknown","retry":false}), json!({"status":"unavailable"}), Value::Null] {
            assert!(!handled(&v));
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
            l.tags.insert(key.clone(), Tag {
                owner: o.clone(), category: Some(ToastCategory::Chat), has_buttons: false, retire: false,
            });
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
            target: "room_2".into(),
            ready: Instant::now(),
        };
        assert_eq!(
            h.value(),
            json!({"status":"open","serverId":b.server,"authEpoch":1,"targetKind":"room","targetId":"room_2"})
        );
        assert!(local_item(
            &json!({"locked":false,"items":[{"kind":"chat","resolved":false,"actionId":y,"presentationClaimed":true}]}),
            &h
        ));
        assert!(!local_item(&json!({"locked":true,"items":[]}), &h));
        let fallback = Hint { kind: "inbox", ..h };
        assert_eq!(fallback.value(), json!({"status":"inbox","serverId":b.server,"authEpoch":1}));
    }
    #[test]
    fn disabling_approvals_retires_only_actionable_cards_even_if_history_is_unavailable() {
        let o = owner('a');
        let mut ledger = Ledger::default();
        for (id, has_buttons) in [(id('b'), true), (id('c'), false)] {
            ledger.tags.insert(id, Tag {
                owner: o.clone(), category: Some(ToastCategory::Permission), has_buttons, retire: false,
            });
        }
        let mut p = settings();
        p["settings"]["allowApprove"]["value"] = json!(false);
        ledger.apply_policy(&o, &p);
        ledger.retry(|_| false);
        assert!(ledger.tags[&id('b')].retire);
        assert!(!ledger.tags[&id('c')].retire);
        p["settings"]["notifyWaiting"]["active"] = json!(false);
        ledger.apply_policy(&o, &p);
        assert!(ledger.tags[&id('c')].retire);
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
