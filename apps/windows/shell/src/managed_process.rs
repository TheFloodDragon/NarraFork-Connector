//! Standalone's private Windows service tree. All polling, pipe I/O and native HTTP run on a
//! dedicated worker. The UI can read snapshots, request a graceful signal on its controller
//! thread, or drop this object to end only this job. No startup/update timeout kills a migration.
#[path = "managed_process/http.rs"]
mod http;
#[path = "managed_process/logs.rs"]
mod logs;
#[path = "managed_process/platform.rs"]
mod platform;

pub(crate) use platform::LockedImage;
use platform::{Job, Process, TcpRow};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{File, OpenOptions},
    io::Read,
    net::{IpAddr, SocketAddr},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};
use zeroize::Zeroizing;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProcessState {
    Starting {
        pid: u32,
    },
    Migrating {
        pid: u32,
    },
    Ready {
        pid: u32,
        port: u16,
        version: String,
        image: PathBuf,
    },
    Handoff {
        previous_pid: u32,
    },
    LockConflict {
        holder: u32,
    },
    Exited {
        code: Option<u32>,
    },
    Fault(String),
}

/// TCP client activity, not a claim about background Bash/narrator work. Active and Unknown must
/// never be treated as permission to force-kill a service after a timeout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Activity {
    Idle,
    Active(u32),
    Unknown,
}

/// Native process/image proof of a launched update, not HTTP readiness or release-digest trust.
#[derive(Clone)]
pub(crate) struct HandoffImage {
    pub pid: u32,
    pub version: String,
    pub image: Arc<LockedImage>,
}

const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(2);
const IDLE_STOP_PENDING: u8 = 0;
const IDLE_STOP_CANCELLED: u8 = 1;
const IDLE_STOP_ACCEPTED: u8 = 2;
const IDLE_TERMINATION_REQUESTED: &str = "managedIdleTerminationRequested";

struct Snapshot {
    state: ProcessState,
    activity: Activity,
    observed: Instant,
    image: Option<Arc<LockedImage>>,
    handoff_image: Option<HandoffImage>,
}
struct Shared {
    snapshot: Mutex<Snapshot>,
    logs: Mutex<VecDeque<String>>,
    cancel: AtomicBool,
}
impl Shared {
    fn publish(&self, state: ProcessState, activity: Activity) {
        if let Ok(mut snapshot) = self.snapshot.lock() {
            snapshot.state = state;
            snapshot.activity = activity;
            snapshot.observed = Instant::now();
            snapshot.image = None;
            // A verified candidate may be migrating with no HTTP listener. Status updates must
            // not erase its early image proof before the controller can freeze its intent.
        }
    }
    fn ready(&self, process: &Process, endpoint: SocketAddr, version: String, activity: Activity) {
        if let Ok(mut snapshot) = self.snapshot.lock() {
            *snapshot = Snapshot {
                state: ProcessState::Ready {
                    pid: process.pid,
                    port: endpoint.port(),
                    version,
                    image: process.image.path().to_owned(),
                },
                activity,
                observed: Instant::now(),
                image: Some(process.image.clone()),
                handoff_image: None,
            };
        }
    }
    fn set_handoff(&self, image: Option<HandoffImage>) {
        if let Ok(mut snapshot) = self.snapshot.lock() {
            // Force-stop may race an in-progress native adoption. Do not resurrect a cancelled
            // proof after the controller has cleared it and terminated this job.
            snapshot.handoff_image = if self.cancel.load(Ordering::Acquire) {
                None
            } else {
                image
            };
        }
    }
    fn log(&self, line: String) {
        if let Ok(mut logs) = self.logs.lock() {
            while logs.len() >= 96 {
                logs.pop_front();
            }
            logs.push_back(line);
        }
    }
}
struct Signal {
    expected_pid: Option<u32>,
    reply: SyncSender<Result<(), String>>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
}
struct IdleStop {
    expected_pid: u32,
    reply: SyncSender<Result<bool, String>>,
    phase: Arc<AtomicU8>,
    deadline: Instant,
}
enum Command {
    Signal(Signal),
    StopIfIdle(IdleStop),
    Wake,
}

pub(crate) struct ManagedProcess {
    shared: Arc<Shared>,
    job: Arc<Job>,
    commands: SyncSender<Command>,
}
impl ManagedProcess {
    /// `image` must already have been verified while its deny-write/delete lease is held. `home`
    /// is the native controller's fixed `.connector/server-data`, never renderer-controlled.
    pub(crate) fn start(
        image: LockedImage,
        expected_version: &str,
        home: &Path,
        host: &str,
        port: u16,
    ) -> Result<Self, String> {
        let host_ip = host
            .parse::<IpAddr>()
            .map_err(|_| "managedListenHostInvalid".to_owned())?;
        if (!host_ip.is_loopback() && !host_ip.is_unspecified()) || port == 0 {
            return Err("managedListenTargetInvalid".into());
        }
        if expected_version.is_empty()
            || expected_version.len() > 128
            || !expected_version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        {
            return Err("managedVersionInvalid".into());
        }
        if !home.is_absolute() || !home.is_dir() {
            return Err("managedHomeInvalid".into());
        }
        let home = std::fs::canonicalize(home).map_err(|_| "managedHomeUnavailable".to_owned())?;
        let directory = image
            .path()
            .parent()
            .ok_or_else(|| "managedImageDirectoryInvalid".to_owned())?
            .to_owned();
        let job = Arc::new(Job::new()?);
        // Two independent random UUIDv4 values: 244 random bits, never written to disk, command
        // arguments, status, logs, GUI, or parent environment. The child captures it into memory.
        let token = Zeroizing::new(format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ));
        let spawned = platform::spawn(&job, Arc::new(image), &home, host, port, &token)?;
        let pid = spawned.process.pid;
        let shared = Arc::new(Shared {
            snapshot: Mutex::new(Snapshot {
                state: ProcessState::Starting { pid },
                activity: Activity::Unknown,
                observed: Instant::now(),
                image: None,
                handoff_image: None,
            }),
            logs: Mutex::new(VecDeque::new()),
            cancel: AtomicBool::new(false),
        });
        let (commands, receiver) = mpsc::sync_channel(4);
        let worker = Worker {
            shared: shared.clone(),
            job: job.clone(),
            current: spawned.process,
            stdout: logs::Pipe::new(spawned.stdout),
            stderr: logs::Pipe::new(spawned.stderr),
            directory,
            home,
            expected_version: expected_version.to_owned(),
            configured_port: port,
            listener_hint: None,
            tls_hint: None,
            endpoint: None,
            probes: VecDeque::new(),
            token,
            pending: None,
            candidate: None,
            accepted_signal_pid: None,
            rejected: HashMap::new(),
            terminal: false,
            exit_seen: None,
            probe_cursor: 0,
            last_probe: Instant::now() - Duration::from_secs(1),
            slow_hint: Instant::now(),
        };
        let failed = shared.clone();
        std::thread::Builder::new()
            .name("nf-managed-service".into())
            .spawn(move || {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run(receiver)))
                    .is_err()
                {
                    failed.set_handoff(None);
                    failed.publish(
                        ProcessState::Fault("managedSupervisorFailed".into()),
                        Activity::Unknown,
                    );
                }
            })
            .map_err(|_| {
                job.terminate();
                "managedSupervisorThreadUnavailable".to_owned()
            })?;
        Ok(Self {
            shared,
            job,
            commands,
        })
    }

    /// One lock and one freshness decision bind activity to the same Ready PID. No OS/network
    /// I/O is performed here; an old Ready snapshot can never supply a fresh Idle for another PID.
    pub(crate) fn snapshot(&self) -> (ProcessState, Activity) {
        self.shared
            .snapshot
            .lock()
            .map(|snapshot| {
                let activity = if !self.shared.cancel.load(Ordering::Acquire)
                    && matches!(snapshot.state, ProcessState::Ready { .. })
                    && snapshot.observed.elapsed() <= SNAPSHOT_MAX_AGE
                {
                    snapshot.activity
                } else {
                    Activity::Unknown
                };
                (snapshot.state.clone(), activity)
            })
            .unwrap_or_else(|_| {
                (
                    ProcessState::Fault("managedSupervisorStateUnavailable".into()),
                    Activity::Unknown,
                )
            })
    }
    pub(crate) fn poll(&self) -> ProcessState {
        self.snapshot().0
    }
    pub(crate) fn activity(&self) -> Activity {
        self.snapshot().1
    }
    /// Bounded blocking request: call from the native controller's worker, never a UI callback.
    /// Cancellation removes stale queued requests; an unknown result is not forced-stop permission.
    pub(crate) fn signal(&self) -> Result<(), String> {
        self.signal_common(None)
    }
    /// Bind the shutdown acknowledgement to the Ready PID observed by the native controller.
    /// A queued request for an old process must never signal its newly-ready replacement.
    pub(crate) fn signal_for(&self, pid: u32) -> Result<(), String> {
        self.signal_common(Some(pid))
    }
    fn signal_common(&self, expected_pid: Option<u32>) -> Result<(), String> {
        if self.shared.cancel.load(Ordering::Acquire) {
            return Err("managedProcessDisposed".into());
        }
        let (reply, response) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.commands
            .try_send(Command::Signal(Signal {
                expected_pid,
                reply,
                cancel: cancel.clone(),
                deadline: Instant::now() + Duration::from_secs(5),
            }))
            .map_err(|_| "managedSignalQueueUnavailable".to_owned())?;
        match response.recv_timeout(Duration::from_secs(7)) {
            Ok(result) => result,
            Err(_) => {
                cancel.store(true, Ordering::Release);
                Err("managedSignalOutcomeUnknown".into())
            }
        }
    }
    /// Native controller worker only, after a matching accepted signal and its grace period.
    /// true means conditional termination was accepted, never that the job is already empty.
    pub(crate) fn force_stop_if_idle(&self, expected_pid: u32) -> Result<bool, String> {
        if expected_pid == 0 || self.shared.cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let (reply, response) = mpsc::sync_channel(1);
        let phase = Arc::new(AtomicU8::new(IDLE_STOP_PENDING));
        self.commands
            .try_send(Command::StopIfIdle(IdleStop {
                expected_pid,
                reply,
                phase: phase.clone(),
                deadline: Instant::now() + Duration::from_secs(5),
            }))
            .map_err(|_| "managedIdleTerminationQueueUnavailable".to_owned())?;
        match response.recv_timeout(Duration::from_secs(7)) {
            Ok(result) => result,
            Err(_) => match phase.compare_exchange(
                IDLE_STOP_PENDING,
                IDLE_STOP_CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                // Cancellation wins against the worker's acceptance CAS. The queued/in-flight
                // validation can finish later, but this request can never terminate anything.
                Ok(_) => Err("managedIdleTerminationOutcomeUnknown".into()),
                // Already accepted at the native boundary: do not mislabel an authorized stop as
                // unknown if its reply was lost. Its fixed Fault marker is also visible to poll.
                Err(IDLE_STOP_ACCEPTED) => Ok(true),
                Err(_) => Ok(false),
            },
        }
    }
    /// Native-only explicit force-stop boundary. Holding another Arc during a signal must not
    /// retain the tree. A timeout/Unknown by itself is never authorization to call this method.
    pub(crate) fn force_stop(&self) {
        self.shared.cancel.store(true, Ordering::Release);
        self.shared.set_handoff(None);
        let _ = self.commands.try_send(Command::Wake);
        // A detached worker may be in a bounded HTTP read. Termination is independent of its Arc;
        // abnormal host exit is additionally covered by KILL_ON_JOB_CLOSE.
        self.job.terminate();
    }
    /// Query from the controller's background actor after signalling/force-stop. The root PID's
    /// exit is not proof that its descendants (including an update successor) have all exited.
    pub(crate) fn tree_exited(&self) -> Result<bool, String> {
        self.job.pids().map(|pids| pids.is_empty())
    }
    /// Clone a native-verified pending replacement's image lease without any OS/network I/O.
    /// Pure exit waiting and unannounced sibling processes are not update intent evidence.
    pub(crate) fn handoff_image(&self) -> Option<HandoffImage> {
        if self.shared.cancel.load(Ordering::Acquire) {
            return None;
        }
        self.shared
            .snapshot
            .lock()
            .ok()
            .and_then(|snapshot| snapshot.handoff_image.clone())
    }
    /// Pin the *same* executable associated with a Ready PID while the controller verifies its
    /// release digest. The lease remains valid even if a later update swaps the worker's image.
    pub(crate) fn ready_image(&self, pid: u32) -> Result<Arc<LockedImage>, String> {
        let snapshot = self
            .shared
            .snapshot
            .lock()
            .map_err(|_| "managedImageSnapshotUnavailable".to_owned())?;
        if !matches!(snapshot.state, ProcessState::Ready { pid: current, .. } if current == pid) {
            return Err("managedImageSnapshotChanged".into());
        }
        snapshot
            .image
            .clone()
            .ok_or_else(|| "managedImageSnapshotUnavailable".into())
    }
    /// Synthetic, bounded, secret-free lifecycle lines, not arbitrary untrusted service output.
    pub(crate) fn take_logs(&self) -> Vec<String> {
        self.shared
            .logs
            .lock()
            .map(|mut logs| logs.drain(..).collect())
            .unwrap_or_default()
    }
}
impl Drop for ManagedProcess {
    fn drop(&mut self) {
        self.force_stop();
    }
}

struct Replacement {
    pid: u32,
    version: String,
    image: PathBuf,
}
struct Rejected {
    error: String,
    _lease: platform::PidLease,
}
struct Worker {
    shared: Arc<Shared>,
    job: Arc<Job>,
    current: Process,
    stdout: logs::Pipe,
    stderr: logs::Pipe,
    directory: PathBuf,
    home: PathBuf,
    expected_version: String,
    configured_port: u16,
    listener_hint: Option<u16>,
    tls_hint: Option<u16>,
    endpoint: Option<SocketAddr>,
    probes: VecDeque<http::ProbeSocket>,
    token: Zeroizing<String>,
    pending: Option<Replacement>,
    candidate: Option<Process>,
    accepted_signal_pid: Option<u32>,
    rejected: HashMap<u32, Rejected>,
    terminal: bool,
    exit_seen: Option<Instant>,
    probe_cursor: usize,
    last_probe: Instant,
    slow_hint: Instant,
}
impl Worker {
    fn run(mut self, commands: Receiver<Command>) {
        loop {
            if self.shared.cancel.load(Ordering::Acquire) {
                return;
            }
            if !self.terminal {
                self.read_logs();
                if self.last_probe.elapsed() >= Duration::from_millis(500) {
                    self.last_probe = Instant::now();
                    if let Err(error) = self.observe() {
                        self.shared
                            .publish(ProcessState::Fault(error), Activity::Unknown);
                    }
                }
            }
            match commands.recv_timeout(Duration::from_millis(100)) {
                Ok(Command::Signal(signal)) => self.signal(signal),
                Ok(Command::StopIfIdle(stop)) => self.stop_if_idle(stop),
                Ok(Command::Wake) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
    fn idle_stop_endpoint(&self, stop: &IdleStop) -> Option<SocketAddr> {
        if stop.phase.load(Ordering::Acquire) != IDLE_STOP_PENDING
            || Instant::now() >= stop.deadline
            || self.shared.cancel.load(Ordering::Acquire)
            || self.terminal
            || self.pending.is_some()
            || self.candidate.is_some()
            || self.current.pid != stop.expected_pid
            || self.accepted_signal_pid != Some(stop.expected_pid)
        {
            return None;
        }
        let endpoint = self
            .endpoint
            .filter(|address| address.ip().is_loopback() && address.port() != 0)?;
        self.shared.snapshot.lock().ok().and_then(|snapshot| {
            (matches!(snapshot.state, ProcessState::Ready { pid, port, .. } if pid == stop.expected_pid && port == endpoint.port())
                && snapshot.observed.elapsed() <= SNAPSHOT_MAX_AGE && snapshot.activity == Activity::Idle)
                .then_some(endpoint)
        })
    }
    fn stop_if_idle(&mut self, stop: IdleStop) {
        let result = self.try_stop_if_idle(&stop);
        if !matches!(&result, Ok(true)) {
            let _ = stop.phase.compare_exchange(
                IDLE_STOP_PENDING,
                IDLE_STOP_CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        let _ = stop.reply.try_send(result);
    }
    fn try_stop_if_idle(&mut self, stop: &IdleStop) -> Result<bool, String> {
        let Some(endpoint) = self.idle_stop_endpoint(stop) else {
            return Ok(false);
        };
        if !self.current.running()?
            || !self.job.contains(&self.current)
            || !self.owns_instance(&self.current)
        {
            return Ok(false);
        }
        // The command runs on the sole worker: a Ready A snapshot can never be combined with
        // another worker iteration's Ready B activity. Re-read native sockets rather than trust
        // the controller's cache (or even our earlier cached Idle) at this destructive boundary.
        let rows = platform::tcp_rows()?;
        if !rows
            .iter()
            .any(|row| row.pid == stop.expected_pid && row.probe_address() == Some(endpoint))
            || http::activity(&rows, &self.current, endpoint, &self.probes) != Activity::Idle
        {
            return Ok(false);
        }
        if !self.current.running()?
            || !self.job.contains(&self.current)
            || !self.owns_instance(&self.current)
        {
            return Ok(false);
        }
        // Re-sample sockets after filesystem/ownership checks, then bind the final fresh Ready
        // decision and accepted marker under one short lock. Never hold that lock for OS I/O.
        let fresh = platform::tcp_rows()?;
        if !fresh
            .iter()
            .any(|row| row.pid == stop.expected_pid && row.probe_address() == Some(endpoint))
            || http::activity(&fresh, &self.current, endpoint, &self.probes) != Activity::Idle
            || !self.current.running()?
            || !self.job.contains(&self.current)
            || self.idle_stop_endpoint(stop) != Some(endpoint)
        {
            return Ok(false);
        }
        let marker = ProcessState::Fault(IDLE_TERMINATION_REQUESTED.into());
        let mut snapshot = self
            .shared
            .snapshot
            .lock()
            .map_err(|_| "managedSupervisorStateUnavailable".to_owned())?;
        if Instant::now() >= stop.deadline
            || self.shared.cancel.load(Ordering::Acquire)
            || !matches!(snapshot.state, ProcessState::Ready { pid, port, .. } if pid == stop.expected_pid && port == endpoint.port())
            || snapshot.observed.elapsed() > SNAPSHOT_MAX_AGE
            || snapshot.activity != Activity::Idle
            || stop
                .phase
                .compare_exchange(
                    IDLE_STOP_PENDING,
                    IDLE_STOP_ACCEPTED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
        {
            return Ok(false);
        }
        // Acceptance is now committed for this worker's current process. No later command can
        // switch it to a replacement before termination. A lost reply is recoverable from this
        // sticky marker; it deliberately does not claim that any process/tree has already exited.
        snapshot.state = marker;
        snapshot.activity = Activity::Unknown;
        snapshot.observed = Instant::now();
        snapshot.image = None;
        snapshot.handoff_image = None;
        self.shared.cancel.store(true, Ordering::Release);
        drop(snapshot);
        // No further locks or fallible/allocating work between acceptance and the native stop.
        self.job.terminate();
        Ok(true)
    }
    fn read_logs(&mut self) {
        for result in [self.stdout.lines(), self.stderr.lines()] {
            match result {
                Ok(lines) => {
                    for line in lines {
                        if let Some(event) = logs::parse(&line) {
                            self.event(event);
                        }
                    }
                }
                Err(_) => self.shared.log("managedLogPipeUnavailable".into()),
            }
        }
    }
    fn event(&mut self, event: logs::Event) {
        match event {
            logs::Event::Listener { port, tls, startup } => {
                self.shared.log(format!(
                    "managedListenerHint port={port} startup={startup} tls={tls}"
                ));
                self.tls_hint = tls.then_some(port);
                if !tls {
                    self.listener_hint = Some(port);
                }
            }
            logs::Event::Lock(holder) => {
                self.shared
                    .log(format!("managedLockConflict holder={holder}"));
                self.shared
                    .publish(ProcessState::LockConflict { holder }, Activity::Unknown);
                // Never signal/kill a foreign holder or silently take over its shared database.
                self.shared.set_handoff(None);
                self.terminal = true;
            }
            logs::Event::OtherInstance => {
                let holder = platform::tcp_rows().ok().and_then(|rows| {
                    rows.iter()
                        .find(|r| {
                            r.state == 2
                                && r.local.port() == self.configured_port
                                && r.pid != self.current.pid
                        })
                        .map(|r| r.pid)
                });
                self.shared.publish(
                    holder
                        .map(|holder| ProcessState::LockConflict { holder })
                        .unwrap_or_else(|| {
                            ProcessState::Fault("managedExternalInstanceAlreadyRunning".into())
                        }),
                    Activity::Unknown,
                );
                self.shared.set_handoff(None);
                self.terminal = true;
            }
            logs::Event::Replacement {
                pid,
                version,
                image,
            } => {
                self.shared.log(format!("managedReplacementHint pid={pid}"));
                self.rejected.remove(&pid);
                // A new announcement (even for the same PID) may change its claimed image or
                // version. Revoke the prior proof and re-run native qualification before exposing it.
                self.candidate = None;
                self.shared.set_handoff(None);
                self.pending = Some(Replacement {
                    pid,
                    version,
                    image,
                });
                self.shared.publish(
                    ProcessState::Handoff {
                        previous_pid: self.current.pid,
                    },
                    Activity::Unknown,
                );
            }
        }
    }
    fn observe(&mut self) -> Result<(), String> {
        if self.terminal {
            return Ok(());
        }
        let alive = self.current.running()?;
        let rows = platform::tcp_rows()?;
        if self.tls_hint.is_some_and(|port| {
            rows.iter()
                .any(|r| r.pid == self.current.pid && r.state == 2 && r.local.port() == port)
        }) {
            return Err("managedTlsListenerUnsupported".into());
        }
        if self.pending.is_some() || !alive {
            self.find_replacement(&rows)?;
            if self.candidate.is_some() {
                self.observe_candidate(&rows, alive)?;
                return Ok(());
            }
            if self.pending.is_some() {
                self.shared.publish(
                    ProcessState::Handoff {
                        previous_pid: self.current.pid,
                    },
                    Activity::Unknown,
                );
                return Ok(());
            }
            // Job membership is atomic at creation, but allow two snapshots for the exiting
            // process's final pipe line and the successor's first listener to become observable.
            let seen = self.exit_seen.get_or_insert_with(Instant::now);
            if seen.elapsed() < Duration::from_secs(2) {
                self.shared.publish(
                    ProcessState::Handoff {
                        previous_pid: self.current.pid,
                    },
                    Activity::Unknown,
                );
            } else {
                let code = self.current.exit_code();
                self.shared.log(format!(
                    "managedProcessExited pid={} code={code:?}",
                    self.current.pid
                ));
                self.shared
                    .publish(ProcessState::Exited { code }, Activity::Unknown);
                self.terminal = true;
            }
            return Ok(());
        }
        self.exit_seen = None;
        if !self.job.contains(&self.current) {
            return Err("managedProcessOwnershipLost".into());
        }
        let Some(endpoint) = self.choose_endpoint(&rows, self.current.pid) else {
            self.shared.publish(
                ProcessState::Starting {
                    pid: self.current.pid,
                },
                Activity::Unknown,
            );
            self.slow_start();
            return Ok(());
        };
        let reply = match http::request(
            &self.job,
            &self.current,
            endpoint,
            "GET",
            "/api/health",
            None,
            &mut self.probes,
            &self.shared.cancel,
        ) {
            Ok(reply) => reply,
            Err(_) => {
                self.shared.publish(
                    ProcessState::Starting {
                        pid: self.current.pid,
                    },
                    Activity::Unknown,
                );
                self.slow_start();
                return Ok(());
            }
        };
        let health = health(&reply, &self.expected_version)?;
        if health == Health::Ready {
            if !self.owns_instance(&self.current) {
                return Err("managedInstanceOwnershipUnconfirmed".into());
            }
            let fresh = platform::tcp_rows()?;
            if !fresh
                .iter()
                .any(|r| r.pid == self.current.pid && r.probe_address() == Some(endpoint))
            {
                return Err("managedListenerChangedDuringProbe".into());
            }
            self.endpoint = Some(endpoint);
            let activity = http::activity(&fresh, &self.current, endpoint, &self.probes);
            self.shared.ready(
                &self.current,
                endpoint,
                reply.json["version"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                activity,
            );
        } else {
            let migrating = health == Health::Migrating || self.migrating(endpoint);
            self.shared.publish(
                if migrating {
                    ProcessState::Migrating {
                        pid: self.current.pid,
                    }
                } else {
                    ProcessState::Starting {
                        pid: self.current.pid,
                    }
                },
                Activity::Unknown,
            );
            self.slow_start();
        }
        Ok(())
    }
    fn choose_endpoint(&mut self, rows: &[TcpRow], pid: u32) -> Option<SocketAddr> {
        let mut endpoints: Vec<_> = rows
            .iter()
            .filter(|r| r.pid == pid)
            .filter_map(TcpRow::probe_address)
            .collect();
        endpoints.sort();
        endpoints.dedup();
        if endpoints.is_empty() {
            return None;
        }
        endpoints.sort_by_key(|e| {
            (
                Some(e.port()) != self.listener_hint,
                Some(*e) != self.endpoint,
                e.port() != self.configured_port,
            )
        });
        // Prefer the observed/confirmed service port; round-robin only when none is confirmed so
        // the private graceful-handoff listener is not mistaken for the main HTTP service.
        let chosen = if self
            .listener_hint
            .is_some_and(|p| endpoints.iter().any(|e| e.port() == p))
            || self.endpoint.is_some_and(|e| endpoints.contains(&e))
        {
            0
        } else {
            self.probe_cursor % endpoints.len()
        };
        self.probe_cursor = self.probe_cursor.wrapping_add(1);
        Some(endpoints[chosen])
    }
    fn find_replacement(&mut self, rows: &[TcpRow]) -> Result<(), String> {
        if let Some(candidate) = &self.candidate {
            if candidate.running()? && self.job.contains(candidate) {
                return Ok(());
            }
            self.shared.log(format!(
                "managedReplacementExited pid={} code={:?}",
                candidate.pid,
                candidate.exit_code()
            ));
            self.candidate = None;
            self.shared.set_handoff(None);
            if self.pending.is_some() {
                return Err("managedReplacementExitedBeforeReady".into());
            }
        }
        let members: HashSet<u32> = self.job.pids()?.into_iter().collect();
        // At most one entry per bounded job member (8192). Do not repeatedly open/adopt a process
        // which already failed qualification; disappearance or a new explicit handoff releases it.
        self.rejected.retain(|pid, _| members.contains(pid));
        let mut candidates = Vec::new();
        if let Some(pending) = &self.pending {
            candidates.push(pending.pid);
        }
        candidates.extend(
            rows.iter()
                .filter(|r| r.state == 2 && r.pid != self.current.pid && members.contains(&r.pid))
                .map(|r| r.pid),
        );
        // A successor may be legitimately migrating with no listening socket yet. Query handles
        // only after the original exited; tool children are rejected by image/dir/job validation.
        if !self.current.running()? {
            candidates.extend(members.iter().copied().filter(|p| *p != self.current.pid));
        }
        candidates.sort();
        candidates.dedup();
        for pid in candidates {
            if !members.contains(&pid) {
                if self.pending.as_ref().is_some_and(|p| p.pid == pid) {
                    return Err("managedReplacementOutsideJob".into());
                }
                continue;
            }
            if let Some(rejected) = self.rejected.get(&pid) {
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.pid == pid)
                {
                    return Err(rejected.error.clone());
                }
                continue;
            }
            // Hold this identity before a second handle is opened by adopt, and retain it on
            // failure. A live process handle prevents Windows from reusing this PID in between.
            let lease = match platform::PidLease::open(&self.job, pid) {
                Ok(lease) => lease,
                Err(error) => {
                    if self
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.pid == pid)
                    {
                        return Err(error);
                    }
                    continue;
                }
            };
            let candidate = match Process::adopt(
                &self.job,
                pid,
                &self.directory,
                self.current.image.machine(),
            ) {
                Ok(process) => process,
                Err(error) => {
                    self.rejected.insert(
                        pid,
                        Rejected {
                            error: error.clone(),
                            _lease: lease,
                        },
                    );
                    if self.pending.as_ref().is_some_and(|p| p.pid == pid) {
                        return Err(error);
                    }
                    continue;
                }
            };
            if let Some(pending) = &self.pending {
                if pending.pid != candidate.pid {
                    continue;
                }
                let hint = match LockedImage::open(&pending.image) {
                    Ok(hint) => hint,
                    Err(error) => {
                        self.rejected.insert(
                            pid,
                            Rejected {
                                error: error.clone(),
                                _lease: lease,
                            },
                        );
                        return Err(error);
                    }
                };
                if !candidate.image.same_file(&hint)
                    || platform::release_version(candidate.image.path()).as_deref()
                        != Some(pending.version.as_str())
                {
                    self.rejected.insert(
                        pid,
                        Rejected {
                            error: "managedReplacementIdentityMismatch".into(),
                            _lease: lease,
                        },
                    );
                    return Err("managedReplacementIdentityMismatch".into());
                }
                // Publish before any candidate HTTP readiness request: this executable may be
                // migrating already, and a crash must not make cold startup choose the old binary.
                self.shared.set_handoff(Some(HandoffImage {
                    pid: candidate.pid,
                    version: pending.version.clone(),
                    image: candidate.image.clone(),
                }));
            }
            self.candidate = Some(candidate);
            return Ok(());
        }
        Ok(())
    }
    fn observe_candidate(&mut self, rows: &[TcpRow], old_alive: bool) -> Result<(), String> {
        let pid = self.candidate.as_ref().unwrap().pid;
        let Some(endpoint) = self.choose_endpoint(rows, pid) else {
            self.shared.publish(
                ProcessState::Handoff {
                    previous_pid: self.current.pid,
                },
                Activity::Unknown,
            );
            self.slow_start();
            return Ok(());
        };
        let candidate = self.candidate.as_ref().unwrap();
        let expected = self
            .pending
            .as_ref()
            .map(|p| p.version.clone())
            .or_else(|| platform::release_version(candidate.image.path()))
            .ok_or_else(|| "managedReplacementVersionUnavailable".to_owned())?;
        let reply = match http::request(
            &self.job,
            candidate,
            endpoint,
            "GET",
            "/api/health",
            None,
            &mut self.probes,
            &self.shared.cancel,
        ) {
            Ok(reply) => reply,
            Err(_) => {
                self.shared.publish(
                    ProcessState::Handoff {
                        previous_pid: self.current.pid,
                    },
                    Activity::Unknown,
                );
                self.slow_start();
                return Ok(());
            }
        };
        let state = match health(&reply, &expected) {
            Ok(state) => state,
            Err(error) => {
                if matches!(
                    error.as_str(),
                    "managedHealthVersionMismatch" | "managedHealthShapeInvalid"
                ) {
                    if let Ok(lease) = platform::PidLease::open(&self.job, pid) {
                        self.rejected.insert(
                            pid,
                            Rejected {
                                error: error.clone(),
                                _lease: lease,
                            },
                        );
                    }
                    self.candidate = None;
                    self.shared.set_handoff(None);
                }
                return Err(error);
            }
        };
        if state != Health::Ready || old_alive || !self.owns_instance(candidate) {
            self.shared.publish(
                if state == Health::Migrating {
                    ProcessState::Migrating { pid }
                } else {
                    ProcessState::Handoff {
                        previous_pid: self.current.pid,
                    }
                },
                Activity::Unknown,
            );
            self.slow_start();
            return Ok(());
        }
        let fresh = platform::tcp_rows()?;
        if !candidate.running()?
            || !self.job.contains(candidate)
            || !fresh
                .iter()
                .any(|r| r.pid == pid && r.probe_address() == Some(endpoint))
        {
            return Err("managedReplacementOwnershipChanged".into());
        }
        self.shared.log(format!(
            "managedReplacementConfirmed previousPid={} pid={pid} port={}",
            self.current.pid,
            endpoint.port()
        ));
        // Swap only after the new process, its actual locked executable, this HOME's instance lock,
        // its TCP listener and version-bearing ready JSON all agree. No blind restart of old exe.
        self.shared.set_handoff(None);
        self.current = self.candidate.take().unwrap();
        self.accepted_signal_pid = None;
        self.expected_version = expected;
        self.pending = None;
        self.exit_seen = None;
        self.endpoint = Some(endpoint);
        self.listener_hint = Some(endpoint.port());
        self.shared.ready(
            &self.current,
            endpoint,
            reply.json["version"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            http::activity(&fresh, &self.current, endpoint, &self.probes),
        );
        Ok(())
    }
    fn migrating(&mut self, endpoint: SocketAddr) -> bool {
        let Ok(reply) = http::request(
            &self.job,
            &self.current,
            endpoint,
            "GET",
            "/api/startup",
            None,
            &mut self.probes,
            &self.shared.cancel,
        ) else {
            return false;
        };
        reply.status == 200
            && reply
                .json
                .get("step")
                .and_then(|s| s.get("key"))
                .and_then(|k| k.as_str())
                == Some("migrating")
    }
    fn owns_instance(&self, process: &Process) -> bool {
        let path = self.home.join("narrafork.lock");
        let Ok(mut file) = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        else {
            return false;
        };
        let Ok(metadata) = file.metadata() else {
            return false;
        };
        if !metadata.is_file()
            || metadata.len() > 32768
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return false;
        }
        let mut bytes = Vec::new();
        if (&mut file).take(32769).read_to_end(&mut bytes).is_err() || bytes.len() > 32768 {
            return false;
        }
        let Ok(lock) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return false;
        };
        if lock.get("pid").and_then(|p| p.as_u64()) != Some(process.pid as u64) {
            return false;
        }
        let Some(path) = lock.get("execPath").and_then(|p| p.as_str()) else {
            return false;
        };
        let Ok(image) = LockedImage::open(Path::new(path)) else {
            return false;
        };
        if !process.image.same_file(&image) {
            return false;
        }
        let Some(path) = lock.get("dbPath").and_then(|p| p.as_str()) else {
            return false;
        };
        // File identity rather than guessed case/path equivalence, and no access to the database.
        let (Ok(actual), Ok(expected)) =
            (File::open(path), File::open(self.home.join("narrafork.db")))
        else {
            return false;
        };
        platform::same_file(&actual, &expected).unwrap_or(false)
    }
    fn slow_start(&mut self) {
        if self.slow_hint.elapsed() >= Duration::from_secs(30) {
            self.shared
                .log("managedSlowStartupStillAliveNoTimeoutKill".into());
            self.slow_hint = Instant::now();
        }
    }
    fn signal(&mut self, signal: Signal) {
        let result = (|| {
            let requested_pid = signal.expected_pid.unwrap_or(self.current.pid);
            let pid_bound = signal.expected_pid.is_some();
            let not_ready = |legacy: &str| {
                if pid_bound {
                    "managedSignalNotReady".to_owned()
                } else {
                    legacy.to_owned()
                }
            };
            // Reject a stale queued PID before any probe/connect, not merely before the POST.
            if requested_pid != self.current.pid {
                return Err("managedSignalNotReady".into());
            }
            if signal.cancel.load(Ordering::Acquire)
                || Instant::now() >= signal.deadline
                || self.shared.cancel.load(Ordering::Acquire)
            {
                return Err("managedSignalCancelled".into());
            }
            if self.terminal || self.pending.is_some() || self.candidate.is_some() {
                return Err(not_ready("managedSignalStateNotReady"));
            }
            let state_ready = self.shared.snapshot.lock().is_ok_and(
                |s| matches!(s.state, ProcessState::Ready { pid, port, .. } if pid == requested_pid
                    && self.endpoint.is_some_and(|endpoint| endpoint.ip().is_loopback() && endpoint.port() == port)),
            );
            if !state_ready || !self.owns_instance(&self.current) {
                return Err(not_ready("managedSignalOwnershipUnconfirmed"));
            }
            let endpoint = self
                .endpoint
                .ok_or_else(|| not_ready("managedSignalEndpointUnavailable"))?;
            if pid_bound {
                if !self.current.running().unwrap_or(false) || !self.job.contains(&self.current) {
                    return Err("managedSignalNotReady".into());
                }
                let rows = platform::tcp_rows().map_err(|_| "managedSignalNotReady".to_owned())?;
                if !rows
                    .iter()
                    .any(|row| row.pid == requested_pid && row.probe_address() == Some(endpoint))
                {
                    return Err("managedSignalNotReady".into());
                }
            }
            if Instant::now() >= signal.deadline || self.shared.cancel.load(Ordering::Acquire) {
                return Err("managedSignalCancelled".into());
            }
            // Re-check readiness immediately before signalling; a cached Ready must not interrupt
            // a migration or an already-started update continuation.
            let ready = http::request(
                &self.job,
                &self.current,
                endpoint,
                "GET",
                "/api/health",
                None,
                &mut self.probes,
                &signal.cancel,
            )
            .map_err(|error| {
                if pid_bound
                    && matches!(
                        error.as_str(),
                        "managedRequestProcessNotOwned"
                            | "managedRequestSocketNotOwned"
                            | "managedResponseOwnerExited"
                    )
                {
                    "managedSignalNotReady".to_owned()
                } else {
                    error
                }
            })?;
            if health(&ready, &self.expected_version)? != Health::Ready {
                return Err(not_ready("managedSignalServiceNotReady"));
            }
            if requested_pid != self.current.pid {
                return Err("managedSignalNotReady".into());
            }
            if Instant::now() >= signal.deadline || self.shared.cancel.load(Ordering::Acquire) {
                return Err("managedSignalCancelled".into());
            }
            let reply = http::request(
                &self.job,
                &self.current,
                endpoint,
                "POST",
                "/api/system/lifecycle/signal",
                Some(&self.token),
                &mut self.probes,
                &signal.cancel,
            )
            .map_err(|error| {
                if pid_bound
                    && matches!(
                        error.as_str(),
                        "managedRequestProcessNotOwned"
                            | "managedRequestSocketNotOwned"
                            | "managedResponseOwnerExited"
                    )
                {
                    "managedSignalNotReady".to_owned()
                } else {
                    error
                }
            })?;
            if (reply.status == 202 && reply.json["success"].as_bool() == Some(true))
                || (reply.status == 409 && reply.json["success"].as_bool() == Some(false))
            {
                self.accepted_signal_pid = Some(requested_pid);
                self.shared.log(format!(
                    "managedGracefulSignalAccepted pid={}",
                    self.current.pid
                ));
                Ok(())
            } else {
                Err("managedGracefulSignalRejected".into())
            }
        })();
        let _ = signal.reply.try_send(result);
    }
}

#[derive(PartialEq, Eq)]
enum Health {
    Ready,
    Starting,
    Migrating,
}
fn health(reply: &http::Reply, expected_version: &str) -> Result<Health, String> {
    let version = reply
        .json
        .get("version")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| "managedHealthVersionMissing".to_owned())?;
    let actual_base = version.split_once('+').map_or(version, |(base, _)| base);
    let expected_base = expected_version
        .split_once('+')
        .map_or(expected_version, |(base, _)| base);
    if actual_base != expected_base
        || (expected_version.contains('+') && expected_version != version)
    {
        return Err("managedHealthVersionMismatch".into());
    }
    let status = reply
        .json
        .get("status")
        .and_then(|s| s.as_str())
        .ok_or_else(|| "managedHealthStatusMissing".to_owned())?;
    let readiness = reply.json.get("readiness").and_then(|s| s.as_str());
    if reply.status == 503 && (status == "starting" || status == "migrating") {
        return Ok(if status == "migrating" {
            Health::Migrating
        } else {
            Health::Starting
        });
    }
    if reply.status != 200 {
        return Err("managedHealthHttpStatusInvalid".into());
    }
    if reply.json.get("platform").and_then(|s| s.as_str()) != Some("windows")
        || !reply
            .json
            .get("gitAvailable")
            .is_some_and(serde_json::Value::is_boolean)
        || !reply
            .json
            .get("runtimeEnvironment")
            .is_some_and(serde_json::Value::is_object)
    {
        return Err("managedHealthShapeInvalid".into());
    }
    if status == "failed" || readiness == Some("failed") {
        return Err("managedStartupRecoveryFailed".into());
    }
    if status == "recovering" || matches!(readiness, Some("starting" | "recovering")) {
        return Ok(Health::Migrating);
    }
    if status == "ok" && matches!(readiness, None | Some("ready")) {
        Ok(Health::Ready)
    } else {
        Err("managedHealthNotReady".into())
    }
}
