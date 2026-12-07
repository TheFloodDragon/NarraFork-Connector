//! Zero backlog: bursts drop rather than playing late. This worker never touches a WebView.
use super::{
    NoticePump, Owner, Shared, SoundKind,
    audio::{Cue, Interval},
    core, os, valid_id,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

const FRESH: Duration = Duration::from_secs(1);
enum Source {
    Preview(Option<String>),
    Pane(String, u64),
    Claimed(Owner, u64),
}
impl Source {
    fn server(&self) -> Option<&str> {
        match self {
            Self::Preview(id) => id.as_deref(),
            Self::Pane(id, _) => Some(id),
            Self::Claimed(o, _) => Some(&o.server),
        }
    }
    fn current(&self, s: &Shared, generation: u64) -> bool {
        if !s.active(generation) {
            return false;
        }
        match self {
            Self::Preview(None) => true,
            Self::Preview(Some(id)) => {
                core(&s.engine, json!({"op":"list"}), false).is_ok_and(|v| {
                    v.as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["id"].as_str() == Some(id.as_str()) && row["cleanup"].is_null()
                        })
                    })
                })
            }
            // Local downloads don't attest a web identity. Require the same selected pane binding.
            Self::Pane(id, epoch) => {
                crate::app::selected(&s.engine, id).is_ok_and(|row| row.auth_epoch == *epoch)
            }
            Self::Claimed(o, _) => s.current(o, generation),
        }
    }
    fn owns(&self, kind: SoundKind) -> bool {
        match self {
            Self::Claimed(o, epoch) => crate::native::sound_owner::owns(&o.profile, kind, *epoch),
            _ => true,
        }
    }
}
struct Request {
    source: Source,
    lifecycle: u64,
    kind: SoundKind,
    created: Instant,
    reply: Option<mpsc::SyncSender<&'static str>>,
}
#[derive(Clone)]
pub(super) struct Sender(Option<mpsc::SyncSender<Request>>);
impl Sender {
    pub(super) fn claimed(&self, owner: &Owner, lifecycle: u64, kind: SoundKind, epoch: u64) {
        self.event(Source::Claimed(owner.clone(), epoch), lifecycle, kind);
    }
    fn event(&self, source: Source, lifecycle: u64, kind: SoundKind) {
        if let Some(tx) = &self.0 {
            let _ = tx.try_send(Request {
                source,
                lifecycle,
                kind,
                created: Instant::now(),
                reply: None,
            });
        }
    }
}
pub(super) struct Player {
    tx: Sender,
    worker: Option<thread::JoinHandle<()>>,
}
impl Player {
    pub(super) fn start(shared: Arc<Shared>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Request>(0);
        let worker = thread::Builder::new()
            .name("nf-notice-audio".into())
            .spawn(move || {
                let mut interval = Interval::default();
                while let Ok(r) = rx.recv() {
                    let status = play(&shared, &r, &mut interval);
                    if let Some(reply) = r.reply {
                        let _ = reply.try_send(status);
                    }
                }
            })
            .ok();
        Self {
            tx: Sender(worker.as_ref().map(|_| tx)),
            worker,
        }
    }
    pub(super) fn sender(&self) -> Sender {
        self.tx.clone()
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.tx.0.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn configured(policy: &Value, kind: SoundKind, server: Option<&str>) -> Result<Option<Cue>, ()> {
    if policy.get("serverId").ok_or(())? != &json!(server)
        || policy["scope"].as_str() != Some(if server.is_some() { "server" } else { "global" })
    {
        return Err(());
    }
    let settings = &policy["settings"];
    let sound = &settings["sound"];
    let (level, tone) = kind.keys();
    let enabled = sound["value"].as_bool().ok_or(())?;
    let master = settings["soundMasterVolume"]["value"]
        .as_u64()
        .filter(|n| *n <= 100)
        .ok_or(())?;
    let level = settings[level]["value"]
        .as_u64()
        .filter(|n| *n <= 100)
        .ok_or(())?;
    let muted = settings["soundMasterMuted"]["value"].as_bool().ok_or(())?;
    if !enabled || muted || master == 0 || level == 0 {
        return Ok(None);
    }
    if sound["active"] != true {
        return Err(());
    }
    let tone = settings[tone]["value"].as_str().ok_or(())?;
    Cue::configured(enabled, muted, master, level, tone)
        .map(Some)
        .ok_or(())
}

fn play(s: &Shared, r: &Request, interval: &mut Interval) -> &'static str {
    let live = || r.created.elapsed() < FRESH && r.source.current(s, r.lifecycle);
    if !live() {
        return "unavailable";
    }
    if !r.source.owns(r.kind) {
        return "muted";
    }
    let server = r.source.server();
    let query = match server {
        Some(id) => json!({"op":"policy.get","scope":"server","serverId":id}),
        None => json!({"op":"policy.get","scope":"global"}),
    };
    let Ok(policy) = core(&s.engine, query, false) else {
        return "unavailable";
    };
    let cue = match configured(&policy, r.kind, server) {
        Ok(Some(cue)) => cue,
        Ok(None) => return "muted",
        Err(()) => return "unavailable",
    };
    if !os::notification_audio_allowed() {
        return "unavailable";
    }
    if !live() || !r.source.owns(r.kind) {
        return "unavailable";
    }
    if !interval.reserve(Instant::now()) {
        return "busy";
    }
    if os::play_notification_cue(cue) {
        "played"
    } else {
        "unavailable"
    }
}

impl NoticePump {
    /// Only a trusted, origin-checked manager click reaches this. Never accepts a sound source.
    pub fn preview(&self, server_id: Option<&str>, kind: SoundKind) -> Result<Value, String> {
        let lifecycle = self.shared.host.generation.load(Ordering::SeqCst);
        if !self.shared.active(lifecycle) {
            return Err("deviceLocked".into());
        }
        if server_id.is_some_and(|id| !valid_id(id)) {
            return Err("invalidId".into());
        }
        let (reply, rx) = mpsc::sync_channel(1);
        let status = match &self.player.tx.0 {
            None => "unavailable",
            Some(tx) => match tx.try_send(Request {
                source: Source::Preview(server_id.map(str::to_owned)),
                lifecycle,
                kind,
                created: Instant::now(),
                reply: Some(reply),
            }) {
                Ok(()) => rx
                    .recv_timeout(FRESH + Duration::from_secs(1))
                    .unwrap_or("unavailable"),
                Err(mpsc::TrySendError::Full(_)) => "busy",
                Err(mpsc::TrySendError::Disconnected(_)) => "unavailable",
            },
        };
        Ok(json!({"status":status}))
    }
    /// Called only for the native pane's first terminal event. Not an IPC command or history drain.
    pub fn local_event(&self, server_id: &str, auth_epoch: u64, kind: SoundKind) {
        let lifecycle = self.shared.host.generation.load(Ordering::SeqCst);
        if !kind.host_event() || !valid_id(server_id) || !self.shared.active(lifecycle) {
            return;
        }
        self.player
            .tx
            .event(Source::Pane(server_id.into(), auth_epoch), lifecycle, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quiet_denials_old_settings_and_mismatched_scope_never_request_sound() {
        let mut policy = json!({"scope":"server","serverId":"a","settings":{"sound":{"value":true,"active":true},
            "soundMasterMuted":{"value":false},"soundMasterVolume":{"value":40},"soundVolumeChat":{"value":50},"soundToneChat":{"value":"pulse"}}});
        assert!(matches!(
            configured(&policy, SoundKind::Chat, Some("a")),
            Ok(Some(_))
        ));
        assert!(configured(&policy, SoundKind::Download, Some("a")).is_err());
        assert!(configured(&policy, SoundKind::Chat, Some("b")).is_err());
        assert!(configured(&policy, SoundKind::Chat, None).is_err());
        policy["settings"]["sound"]["active"] = json!(false);
        assert!(configured(&policy, SoundKind::Chat, Some("a")).is_err());
        policy["settings"]["sound"]["active"] = json!(true);
        policy["settings"]["soundMasterMuted"]["value"] = json!(true);
        assert_eq!(configured(&policy, SoundKind::Chat, Some("a")), Ok(None));
        policy["settings"]["soundMasterMuted"] = Value::Null;
        assert!(configured(&policy, SoundKind::Chat, Some("a")).is_err());
    }
}
