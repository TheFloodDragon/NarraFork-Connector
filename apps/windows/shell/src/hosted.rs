//! Native controller for the existing Connector Manager. Code delivery and process control are
//! asynchronous and separate from WebView lifetime; the only executable is an owned NarraFork
//! image under the fixed Standalone runtime root. Service updates keep using NarraFork's Web UI.
#[path = "hosted/addresses.rs"]
mod addresses;
#[path = "hosted/config.rs"]
mod config;
#[path = "hosted/runtime.rs"]
mod runtime;

use crate::{
    bootstrap,
    managed_process::{Activity, ManagedProcess, ProcessState},
    profile::StandalonePaths,
};
use config::Config;
use runtime::{Artifact, Prepared};
use serde::Serialize;
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub(crate) enum Event {
    Ready {
        pid: u32,
        url: String,
        version: String,
    },
    Unavailable,
    Stopped {
        clean: bool,
    },
    StopDelayed {
        activity: Activity,
        stop_token: u64,
    },
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct View {
    phase: &'static str,
    source: String,
    host: String,
    port: u16,
    received: u64,
    total: Option<u64>,
    pid: Option<u32>,
    version: Option<String>,
    url: Option<String>,
    lan_urls: Vec<String>,
    error: Option<String>,
    logs: Vec<String>,
    installed: bool,
    prerelease: bool,
    #[serde(skip)]
    stopped_clean: Option<bool>,
}
impl View {
    fn initial(config: &Config) -> Self {
        Self {
            phase: "verifying",
            source: config.source.clone(),
            host: config.host.clone(),
            port: config.port,
            received: 0,
            total: None,
            pid: None,
            version: config.artifact.as_ref().map(|a| a.version.clone()),
            url: None,
            lan_urls: Vec::new(),
            error: None,
            logs: Vec::new(),
            installed: config.artifact.is_some(),
            prerelease: config.artifact.as_ref().is_some_and(|a| a.prerelease),
            stopped_clean: None,
        }
    }
    fn log(&mut self, line: String) {
        if self.logs.len() >= 128 {
            self.logs.remove(0);
        }
        self.logs
            .push(line.chars().filter(|c| !c.is_control()).take(512).collect());
    }
}
struct Shared {
    view: Mutex<View>,
    closed: AtomicBool,
    epoch: AtomicU64,
    stop_token: AtomicU64,
}
impl Shared {
    fn update(&self, f: impl FnOnce(&mut View)) {
        if let Ok(mut view) = self.view.lock() {
            f(&mut view);
        }
    }
}
enum Command {
    Action(Value, SyncSender<Result<(), String>>),
    Prepared {
        epoch: u64,
        result: Result<Option<Prepared>, String>,
    },
    Confirmed {
        epoch: u64,
        pid: u32,
        port: u16,
        version: String,
        result: Result<Artifact, String>,
    },
    SignalDone(u64, u32, Result<(), String>),
    Shutdown,
    Force(u64, SyncSender<Result<(), String>>),
}
#[derive(Clone, Copy)]
enum Task {
    Recover,
    Install,
    Start,
    Confirm,
}
struct Pending {
    epoch: u64,
    task: Task,
    cancel: Arc<AtomicBool>,
}

pub(crate) struct Hosted {
    shared: Arc<Shared>,
    commands: SyncSender<Command>,
}
impl Hosted {
    pub(crate) fn open(
        paths: StandalonePaths,
        notify: impl Fn(Event) + Send + 'static,
    ) -> Result<Self, String> {
        // Invalid local settings are shown in the Manager, never overwritten with guessed defaults.
        let loaded = Config::load(&paths);
        let mut view = View::initial(loaded.as_ref().unwrap_or(&Config::default()));
        if let Err(error) = &loaded {
            view.phase = "error";
            view.error = Some(safe_code(error));
        }
        let shared = Arc::new(Shared {
            view: Mutex::new(view),
            closed: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            stop_token: AtomicU64::new(0),
        });
        let (commands, receiver) = mpsc::sync_channel(8);
        let worker = Worker {
            paths,
            config: loaded.clone().unwrap_or_default(),
            shared: shared.clone(),
            commands: commands.clone(),
            notify: Box::new(notify),
            process: None,
            pending: None,
            epoch: 0,
            confirmed_pid: None,
            failed_pid: None,
            last_handoff: None,
            announced: None,
            stop_since: None,
            stop_token: None,
            stop_notice: false,
            signal_pid: None,
            signal_pending: false,
            signal_accepted_at: None,
            signal_retry: false,
            signal_attempt_at: None,
            restart_requested: false,
            exit_requested: false,
            terminating: false,
            forced: false,
            last_exit_code: None,
            config_valid: loaded.is_ok(),
        };
        thread::Builder::new()
            .name("nf-hosted-controller".into())
            .spawn(move || worker.run(receiver))
            .map_err(|_| "hostedControllerUnavailable".to_owned())?;
        Ok(Self { shared, commands })
    }
    /// Memory-only projection: the privileged UI never receives tokens, paths or launch options.
    pub(crate) fn status(&self) -> Result<Value, String> {
        let view = self
            .shared
            .view
            .lock()
            .map_err(|_| "hostedControllerUnavailable".to_owned())?;
        serde_json::to_value(&*view).map_err(|_| "hostedControllerUnavailable".to_owned())
    }
    pub(crate) fn request(&self, request: Value) -> Result<Value, String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .try_send(Command::Action(request, reply))
            .map_err(|_| "hostedBusy".to_owned())?;
        result
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "hostedControllerUnavailable".to_owned())??;
        self.status()
    }
    pub(crate) fn settled_exit(&self) -> Option<bool> {
        let view = self.shared.view.lock().ok()?;
        if view.pid.is_none() && matches!(view.phase, "missing" | "stopped" | "error") {
            view.stopped_clean
        } else {
            None
        }
    }
    pub(crate) fn shutdown(&self) -> Result<(), String> {
        self.commands
            .send(Command::Shutdown)
            .map_err(|_| "hostedControllerUnavailable".into())
    }
    /// Only a second explicit native choice, or the approved no-client grace policy, calls this.
    pub(crate) fn stop_token(&self) -> Option<u64> {
        let token = self.shared.stop_token.load(Ordering::Acquire);
        (token != 0).then_some(token)
    }
    pub(crate) fn force_stop(&self, stop_token: u64) -> Result<(), String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .try_send(Command::Force(stop_token, reply))
            .map_err(|_| "hostedBusy".to_owned())?;
        result
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| "hostedControllerUnavailable".to_owned())?
    }
}
impl Drop for Hosted {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
    }
}

struct Worker {
    paths: StandalonePaths,
    config: Config,
    shared: Arc<Shared>,
    commands: SyncSender<Command>,
    notify: Box<dyn Fn(Event) + Send>,
    process: Option<Arc<ManagedProcess>>,
    pending: Option<Pending>,
    epoch: u64,
    confirmed_pid: Option<u32>,
    failed_pid: Option<u32>,
    last_handoff: Option<(u32, PathBuf)>,
    announced: Option<(u32, u16, String)>,
    stop_since: Option<Instant>,
    stop_token: Option<u64>,
    stop_notice: bool,
    signal_pid: Option<u32>,
    signal_pending: bool,
    signal_accepted_at: Option<Instant>,
    signal_retry: bool,
    signal_attempt_at: Option<Instant>,
    restart_requested: bool,
    exit_requested: bool,
    terminating: bool,
    forced: bool,
    last_exit_code: Option<u32>,
    config_valid: bool,
}
impl Worker {
    fn run(mut self, receiver: Receiver<Command>) {
        if self.config_valid {
            self.prepare(Task::Recover);
        }
        loop {
            if self.shared.closed.load(Ordering::Acquire) {
                self.cancel_pending();
                return;
            }
            match receiver.recv_timeout(Duration::from_millis(250)) {
                Ok(Command::Action(request, reply)) => {
                    let result = self.action(&request);
                    let _ = reply.send(result);
                }
                Ok(Command::Prepared { epoch, result }) => self.prepared(epoch, result),
                Ok(Command::Confirmed {
                    epoch,
                    pid,
                    port,
                    version,
                    result,
                }) => self.confirmed(epoch, pid, port, version, result),
                Ok(Command::SignalDone(epoch, pid, result)) => {
                    if self.epoch == epoch
                        && self.stop_since.is_some()
                        && self.signal_pid == Some(pid)
                    {
                        self.signal_pending = false;
                        match result {
                            Ok(()) => {
                                self.signal_accepted_at = Some(Instant::now());
                                self.signal_retry = false;
                                self.shared.update(|v| v.error = None);
                            }
                            Err(error) => {
                                self.signal_retry = matches!(
                                    error.as_str(),
                                    "managedSignalNotReady"
                                        | "managedSignalStateNotReady"
                                        | "managedSignalOwnershipUnconfirmed"
                                        | "managedSignalEndpointUnavailable"
                                        | "managedSignalServiceNotReady"
                                );
                                self.signal_accepted_at = None;
                                self.shared.update(|v| {
                                    v.error = Some(safe_code(&error));
                                    v.log("managedGracefulStopNotConfirmed".into());
                                });
                            }
                        }
                    }
                }
                Ok(Command::Shutdown) => {
                    self.exit_requested = true;
                    self.restart_requested = false;
                    self.stop();
                }
                Ok(Command::Force(token, reply)) => {
                    let result = if self.stop_token == Some(token) && self.stop_since.is_some() {
                        self.exit_requested = true;
                        self.restart_requested = false;
                        self.force();
                        Ok(())
                    } else {
                        Err("hostedStaleStop".to_owned())
                    };
                    let _ = reply.send(result);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.cancel_pending();
                    return;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            self.observe();
        }
    }
    fn action(&mut self, request: &Value) -> Result<(), String> {
        if self.exit_requested {
            return Err("hostedClosing".into());
        }
        let op = request
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| "invalidRequest".to_owned())?;
        match op {
            "hosted.cancel" => {
                if !self
                    .pending
                    .as_ref()
                    .is_some_and(|p| matches!(p.task, Task::Install | Task::Recover | Task::Start))
                {
                    return Err("hostedBusy".into());
                }
                self.cancel_pending();
                self.shared.update(|v| {
                    v.phase = if v.installed { "stopped" } else { "missing" };
                    v.error = None;
                });
                Ok(())
            }
            "hosted.install" => {
                if !self.config_valid
                    || self.process.is_some()
                    || self.pending.is_some()
                    || self.stop_since.is_some()
                {
                    return Err("hostedBusy".into());
                }
                let source = request
                    .get("source")
                    .and_then(Value::as_str)
                    .filter(|s| matches!(*s, "github" | "official"))
                    .ok_or_else(|| "bootstrapInvalidSource".to_owned())?;
                if self.config.artifact.is_some() {
                    return Err("hostedAlreadyInstalled".into());
                }
                let mut next = self.config.clone();
                next.source = source.to_owned();
                next.save(&self.paths)?;
                self.config = next;
                self.prepare(Task::Install);
                Ok(())
            }
            "hosted.configure" => {
                if !self.config_valid
                    || self.process.is_some()
                    || self.pending.is_some()
                    || self.stop_since.is_some()
                {
                    return Err("hostedBusy".into());
                }
                let host = config::listen_host(
                    request
                        .get("host")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "invalidHostedConfiguration".to_owned())?,
                )?;
                let port = request
                    .get("port")
                    .and_then(Value::as_u64)
                    .filter(|p| (1024..=65535).contains(p))
                    .ok_or_else(|| "invalidHostedConfiguration".to_owned())?
                    as u16;
                let mut next = self.config.clone();
                next.host = host;
                next.port = port;
                next.save(&self.paths)?;
                self.config = next;
                self.shared.update(|v| {
                    v.host = self.config.host.clone();
                    v.port = port;
                    v.url = None;
                    v.lan_urls.clear();
                    v.error = None;
                });
                Ok(())
            }
            "hosted.start" => {
                if self.process.is_some() || self.pending.is_some() || self.stop_since.is_some() {
                    return Err("hostedBusy".into());
                }
                if !self.config_valid || self.config.artifact.is_none() {
                    return Err("hostedNotInstalled".into());
                }
                self.prepare(Task::Start);
                Ok(())
            }
            "hosted.stop" => {
                self.restart_requested = false;
                self.stop();
                Ok(())
            }
            "hosted.restart" => {
                if !self.config_valid || self.config.artifact.is_none() {
                    return Err("hostedNotInstalled".into());
                }
                if self.stop_since.is_some() || self.pending.is_some() {
                    return Err("hostedBusy".into());
                }
                if self.process.is_none() {
                    self.prepare(Task::Start);
                } else {
                    self.restart_requested = true;
                    self.stop();
                }
                Ok(())
            }
            _ => Err("operationNotAllowed".into()),
        }
    }
    fn prepare(&mut self, task: Task) {
        self.epoch = self.epoch.wrapping_add(1);
        let epoch = self.epoch;
        self.shared.epoch.store(epoch, Ordering::Release);
        let cancel = Arc::new(AtomicBool::new(false));
        self.pending = Some(Pending {
            epoch,
            task,
            cancel: cancel.clone(),
        });
        let paths = self.paths.clone();
        let config = self.config.clone();
        let commands = self.commands.clone();
        let shared = self.shared.clone();
        self.shared.update(|v| {
            v.phase = if matches!(task, Task::Install) {
                "downloading"
            } else {
                "verifying"
            };
            v.error = None;
            v.stopped_clean = None;
            v.source = self.config.source.clone();
            v.received = 0;
            v.total = None;
        });
        if thread::Builder::new()
            .name("nf-hosted-prepare".into())
            .spawn(move || {
                let result = if matches!(task, Task::Install) {
                    bootstrap::install(
                        &paths.runtime,
                        &paths.downloads,
                        &config.source,
                        &cancel,
                        |received, total| {
                            shared.update(|v| {
                                if shared.epoch.load(Ordering::Acquire) == epoch
                                    && !cancel.load(Ordering::Acquire)
                                    && !shared.closed.load(Ordering::Acquire)
                                {
                                    v.received = received;
                                    v.total = total;
                                    if total.is_some_and(|n| n > 0 && received == n) {
                                        v.phase = "verifying";
                                    }
                                }
                            });
                        },
                    )
                    .map_err(str::to_owned)
                    .and_then(|path| runtime::prepare_install(&paths, &path, &cancel))
                    .map(Some)
                } else {
                    runtime::prepare(&paths, &config, &cancel)
                };
                let _ = commands.send(Command::Prepared { epoch, result });
            })
            .is_err()
        {
            self.cancel_pending();
            self.fail("hostedControllerUnavailable");
        }
    }
    fn prepared(&mut self, epoch: u64, result: Result<Option<Prepared>, String>) {
        let Some(pending) = self
            .pending
            .as_ref()
            .filter(|p| p.epoch == epoch && !matches!(p.task, Task::Confirm))
        else {
            return;
        };
        if pending.cancel.load(Ordering::Acquire) {
            return;
        }
        self.pending = None;
        match result {
            Ok(Some(prepared)) if !self.exit_requested && self.stop_since.is_none() => {
                let mut next = self.config.clone();
                next.artifact = Some(prepared.artifact.clone());
                if let Err(error) = next.save(&self.paths) {
                    self.fail(&error);
                    return;
                }
                self.config = next;
                self.shared.update(|v| {
                    v.installed = true;
                    v.prerelease = prepared.artifact.prerelease;
                    v.version = Some(prepared.artifact.version.clone());
                });
                self.start(prepared);
            }
            Ok(None) => self.shared.update(|v| {
                v.phase = "missing";
                v.installed = false;
                v.error = None;
            }),
            Ok(Some(_)) => {}
            Err(error) => self.fail(&error),
        }
    }
    fn start(&mut self, prepared: Prepared) {
        if let Err(error) = config::prepare_server_settings(&self.paths, &self.config) {
            self.fail(&error);
            return;
        }
        self.shared.update(|v| {
            v.phase = "starting";
            v.pid = None;
            v.url = None;
            v.lan_urls.clear();
            v.error = None;
            v.log("managedServiceStarting".into());
        });
        self.confirmed_pid = None;
        self.failed_pid = None;
        self.last_handoff = None;
        self.announced = None;
        self.terminating = false;
        self.forced = false;
        self.last_exit_code = None;
        match ManagedProcess::start(
            prepared.image,
            &prepared.artifact.version,
            &self.paths.server_home,
            &self.config.host,
            self.config.port,
        ) {
            Ok(process) => {
                // The initial image was hashed while locked before this atomic Job launch.
                // Only a different PID/image needs another adoption digest pass.
                if let ProcessState::Starting { pid } = process.poll() {
                    self.confirmed_pid = Some(pid);
                }
                self.process = Some(Arc::new(process));
            }
            Err(error) => self.fail(&error),
        }
    }
    fn observe(&mut self) {
        let Some(process) = self.process.clone() else {
            return;
        };
        if let Some(handoff) = process.handoff_image() {
            self.remember_handoff(handoff.pid, &handoff.image, &handoff.version);
        }
        let lines = process.take_logs();
        self.shared.update(|v| {
            for line in lines {
                v.log(line);
            }
        });
        if self.terminating {
            if process.tree_exited().is_ok_and(|done| done) {
                self.stopped();
            }
            return;
        }
        let (state, activity) = process.snapshot();
        if matches!(
            state,
            ProcessState::LockConflict { .. } | ProcessState::Fault(_)
        ) && process.tree_exited().is_ok_and(|done| done)
        {
            self.unavailable();
            self.last_exit_code = Some(1);
            self.stopped();
            return;
        }
        if self.stop_since.is_some() {
            if let ProcessState::Exited { code } = state {
                self.last_exit_code = code;
                self.terminating = true;
                process.force_stop();
                return;
            }
            let ready_pid = match state {
                ProcessState::Ready { pid, .. } => Some(pid),
                _ => None,
            };
            if let Some(pid) = ready_pid {
                if !self.signal_pending
                    && (self.signal_pid != Some(pid)
                        || self.signal_retry
                            && self
                                .signal_attempt_at
                                .is_some_and(|at| at.elapsed() >= Duration::from_secs(1)))
                {
                    self.request_signal(pid);
                }
            }
            let accepted_for_current = ready_pid.is_some()
                && self.signal_pid == ready_pid
                && self.signal_accepted_at.is_some();
            let grace_expired = accepted_for_current
                && self
                    .signal_accepted_at
                    .is_some_and(|at| at.elapsed() >= Duration::from_secs(15));
            if grace_expired && activity == Activity::Idle {
                // The native worker rechecks this PID and a fresh Idle snapshot atomically.
                if let Some(pid) = ready_pid {
                    if process.force_stop_if_idle(pid).is_ok_and(|stopped| stopped) {
                        self.cancel_pending();
                        self.unavailable();
                        self.forced = true;
                        self.terminating = true;
                        self.shared
                            .update(|v| v.log("managedIdleForcedStopRequested".into()));
                    }
                }
            } else if !self.stop_notice
                && (grace_expired
                    || !accepted_for_current
                        && self
                            .stop_since
                            .is_some_and(|at| at.elapsed() >= Duration::from_secs(15)))
            {
                self.stop_notice = true;
                self.shared.update(|v| {
                    v.error = Some("hostedStopWaiting".into());
                    v.log("managedStopWaitingForExplicitDecision".into());
                });
                if let Some(stop_token) = self.stop_token {
                    (self.notify)(Event::StopDelayed {
                        activity,
                        stop_token,
                    });
                }
            }
            return;
        }
        match state {
            ProcessState::Ready {
                pid, port, version, ..
            } => {
                if self.failed_pid == Some(pid) {
                    return;
                }
                if self.confirmed_pid == Some(pid) {
                    let key = (pid, port, version.clone());
                    if self.announced.as_ref() != Some(&key) {
                        self.publish_ready(pid, port, version);
                    }
                } else if self.pending.is_none() {
                    let image = match process.ready_image(pid) {
                        Ok(image) => image,
                        Err(_) => return,
                    };
                    self.remember_handoff(pid, &image, &version);
                    self.epoch = self.epoch.wrapping_add(1);
                    let epoch = self.epoch;
                    let cancel = Arc::new(AtomicBool::new(false));
                    self.pending = Some(Pending {
                        epoch,
                        task: Task::Confirm,
                        cancel: cancel.clone(),
                    });
                    let paths = self.paths.clone();
                    let previous = self.config.artifact.clone();
                    let commands = self.commands.clone();
                    let confirming_version = version.clone();
                    self.shared.update(|v| {
                        v.pid = Some(pid);
                        v.phase = "reconnecting";
                    });
                    if thread::Builder::new()
                        .name("nf-hosted-confirm".into())
                        .spawn(move || {
                            let result = runtime::confirm_update(
                                &paths,
                                &image,
                                &confirming_version,
                                previous.as_ref(),
                                &cancel,
                            );
                            let _ = commands.send(Command::Confirmed {
                                epoch,
                                pid,
                                port,
                                version: confirming_version,
                                result,
                            });
                        })
                        .is_err()
                    {
                        self.cancel_pending();
                        self.fail("hostedControllerUnavailable");
                    }
                }
            }
            ProcessState::Starting { pid } | ProcessState::Migrating { pid } => {
                self.unavailable();
                self.shared.update(|v| {
                    v.pid = Some(pid);
                    v.phase = "starting";
                    v.error = None;
                });
            }
            ProcessState::Handoff { previous_pid } => {
                self.unavailable();
                self.shared.update(|v| {
                    v.pid = Some(previous_pid);
                    v.phase = "reconnecting";
                    v.error = None;
                });
            }
            ProcessState::LockConflict { holder } => {
                self.unavailable();
                self.shared
                    .update(|v| v.log(format!("managedLockConflict holder={holder}")));
                self.fail("hostedInstanceConflict");
            }
            ProcessState::Exited { code } => {
                self.unavailable();
                self.last_exit_code = code;
                self.terminating = true;
                process.force_stop();
            }
            ProcessState::Fault(error) => {
                self.unavailable();
                self.fail(&error);
            }
        }
    }
    fn confirmed(
        &mut self,
        epoch: u64,
        pid: u32,
        port: u16,
        version: String,
        result: Result<Artifact, String>,
    ) {
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| p.epoch == epoch && matches!(p.task, Task::Confirm))
        {
            return;
        }
        self.pending = None;
        if !self.process.as_ref().is_some_and(|p| matches!(p.poll(), ProcessState::Ready { pid: now, port: current, version: ref observed, .. } if now == pid && current == port && observed == &version)) { return; }
        match result {
            Ok(artifact) => {
                let mut next = self.config.clone();
                next.artifact = Some(artifact);
                next.port = port;
                if let Err(error) = next.save(&self.paths) {
                    self.failed_pid = Some(pid);
                    self.fail(&error);
                    return;
                }
                self.config = next;
                self.confirmed_pid = Some(pid);
                self.publish_ready(pid, port, version);
            }
            Err(error) => {
                self.failed_pid = Some(pid);
                self.fail(&error);
            }
        }
    }
    fn publish_ready(&mut self, pid: u32, port: u16, version: String) {
        if self.config.port != port {
            let mut next = self.config.clone();
            next.port = port;
            if let Err(error) = next.save(&self.paths) {
                self.failed_pid = Some(pid);
                self.fail(&error);
                return;
            }
            self.config = next;
        }
        if let Some(artifact) = &self.config.artifact {
            if runtime::complete_handoff(&self.paths, artifact).is_err() {
                self.shared
                    .update(|v| v.log("hostedHandoffCleanupPending".into()));
            }
        }
        let url = self.config.url(port);
        let lan = addresses::lan_urls(&self.config.host, port);
        self.shared.update(|v| {
            v.phase = "running";
            v.pid = Some(pid);
            v.port = port;
            v.version = Some(version.clone());
            v.url = Some(url.clone());
            v.lan_urls = lan;
            v.error = None;
            v.installed = true;
            v.prerelease = self.config.artifact.as_ref().is_some_and(|a| a.prerelease);
        });
        self.announced = Some((pid, port, version.clone()));
        (self.notify)(Event::Ready { pid, url, version });
    }
    fn remember_handoff(
        &mut self,
        pid: u32,
        image: &crate::managed_process::LockedImage,
        version: &str,
    ) {
        let key = (pid, image.path().to_owned());
        if self.last_handoff.as_ref() == Some(&key) {
            return;
        }
        match runtime::record_handoff(&self.paths, image, version) {
            Ok(()) => self.last_handoff = Some(key),
            Err(_) => self
                .shared
                .update(|v| v.log("hostedHandoffPersistencePending".into())),
        }
    }
    fn unavailable(&mut self) {
        if self.announced.take().is_some() {
            (self.notify)(Event::Unavailable);
        }
    }
    fn stop(&mut self) {
        if self.stop_since.is_some() {
            return;
        }
        self.cancel_pending();
        self.unavailable();
        self.shared.update(|v| {
            v.phase = "stopping";
            v.error = None;
            v.log("managedGracefulStopRequested".into());
        });
        if self.process.is_none() {
            self.stopped();
            return;
        }
        self.stop_since = Some(Instant::now());
        self.stop_token = Some(self.epoch);
        self.shared.stop_token.store(self.epoch, Ordering::Release);
        self.stop_notice = false;
        self.signal_pid = None;
        self.signal_pending = false;
        self.signal_accepted_at = None;
        self.signal_retry = false;
        self.signal_attempt_at = None;
        if let Some(process) = &self.process {
            if let ProcessState::Ready { pid, .. } = process.poll() {
                self.request_signal(pid);
            }
        }
    }
    fn request_signal(&mut self, pid: u32) {
        let Some(process) = self.process.as_ref().cloned() else {
            return;
        };
        let commands = self.commands.clone();
        let epoch = self.epoch;
        self.signal_pid = Some(pid);
        self.signal_pending = true;
        self.signal_retry = false;
        self.signal_accepted_at = None;
        self.signal_attempt_at = Some(Instant::now());
        if thread::Builder::new()
            .name("nf-hosted-stop".into())
            .spawn(move || {
                let _ = commands.send(Command::SignalDone(epoch, pid, process.signal_for(pid)));
            })
            .is_err()
        {
            self.signal_pending = false;
            self.shared
                .update(|v| v.error = Some("hostedControllerUnavailable".into()));
        }
    }
    fn force(&mut self) {
        self.cancel_pending();
        self.unavailable();
        self.forced = true;
        self.shared.update(|v| {
            v.phase = "stopping";
            v.error = None;
            v.log("managedForcedStopRequested".into());
        });
        if let Some(process) = self.process.as_ref().cloned() {
            if let Some(handoff) = process.handoff_image() {
                self.remember_handoff(handoff.pid, &handoff.image, &handoff.version);
            }
            self.terminating = true;
            process.force_stop();
        } else {
            self.stopped();
        }
    }
    fn stopped(&mut self) {
        self.process = None;
        self.confirmed_pid = None;
        self.failed_pid = None;
        self.announced = None;
        self.stop_since = None;
        self.stop_token = None;
        self.shared.stop_token.store(0, Ordering::Release);
        self.signal_pid = None;
        self.signal_pending = false;
        self.signal_accepted_at = None;
        self.terminating = false;
        let clean = !self.forced && self.last_exit_code.is_none_or(|code| code == 0);
        self.shared.update(|v| {
            v.pid = None;
            v.url = None;
            v.lan_urls.clear();
            v.stopped_clean = Some(clean);
            v.phase = if !clean && !self.exit_requested && !self.restart_requested {
                "error"
            } else if v.installed {
                "stopped"
            } else {
                "missing"
            };
            v.error = if !clean {
                Some("hostedServiceExited".into())
            } else {
                None
            };
        });
        (self.notify)(Event::Stopped { clean });
        if self.restart_requested && !self.exit_requested {
            self.restart_requested = false;
            self.prepare(Task::Start);
        }
    }
    fn cancel_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel.store(true, Ordering::Release);
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.shared.epoch.store(self.epoch, Ordering::Release);
    }
    fn fail(&self, error: &str) {
        let code = safe_code(error);
        self.shared.update(|v| {
            v.phase = "error";
            v.error = Some(code.clone());
            v.log(code);
        });
    }
}
fn safe_code(error: &str) -> String {
    let candidate = error.split_ascii_whitespace().next().unwrap_or_default();
    if candidate.len() <= 64
        && !candidate.is_empty()
        && candidate
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        candidate.to_owned()
    } else {
        "hostedOperationFailed".into()
    }
}
