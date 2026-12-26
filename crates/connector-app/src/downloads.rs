//! Host-owned file transfers. Admission is document-scoped in the platform adapter; after
//! handoff the job belongs to the selected account, not to the lifetime of a browser tab.
//! No URL, share capability, ticket, destination path or credential is returned in snapshots.
use crate::{lock, registry::valid_id, Engine, Result, Server};
use connector_service::download::{DownloadKind, Ticket, TicketError, TicketEvent};
use serde::Serialize;
use std::{
    collections::{hash_map::RandomState, HashMap, HashSet},
    hash::BuildHasher,
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, Weak,
    },
    time::Duration,
};

pub const MAX_DOWNLOAD_BYTES: u64 = 1 << 30;
const MAX_JOBS: usize = 128;
const MAX_ACTIVE: usize = 8;
const MAX_CLAIMS: usize = 8192;
const SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DownloadState {
    Queued,
    Receiving,
    /// The private staging file is complete. The host still has to publish it through its picker.
    Ready,
    Completed,
    Failed,
    Cancelled,
}
impl DownloadState {
    fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Receiving)
    }
    fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSnapshot {
    pub id: u64,
    pub server_id: String,
    pub auth_epoch: u64,
    pub profile: String,
    pub state: DownloadState,
    pub filename: String,
    pub received: u64,
    pub total: Option<u64>,
    pub error_code: Option<&'static str>,
}

struct Job {
    binding: Server,
    fingerprint: (u64, u64),
    cancelled: AtomicBool,
    state: Mutex<DownloadSnapshot>,
    changed: Condvar,
}
impl Job {
    fn update(&self, update: impl FnOnce(&mut DownloadSnapshot)) {
        if let Ok(mut state) = self.state.lock() {
            update(&mut state);
            self.changed.notify_all();
        }
    }
    fn stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.update(|s| {
            if !s.state.terminal() {
                s.state = DownloadState::Cancelled;
                s.error_code = Some("downloadCancelled");
            }
        });
    }
    fn fail(&self, code: &'static str) {
        self.update(|s| {
            if !s.state.terminal() {
                s.state = DownloadState::Failed;
                s.error_code = Some(code);
            }
        });
    }
}

#[derive(Default)]
struct Store {
    jobs: HashMap<u64, Arc<Job>>,
    // Process-keyed hashes, never the ticket. Releasing history does not make a ticket reusable.
    spent: HashSet<(u64, u64)>,
}
#[derive(Default)]
pub(crate) struct DownloadJobs {
    store: Mutex<Store>,
    first: RandomState,
    second: RandomState,
}
impl DownloadJobs {
    fn get(&self, id: u64) -> Result<Arc<Job>> {
        lock(&self.store)?
            .jobs
            .get(&id)
            .cloned()
            .ok_or_else(|| "unknownDownload".into())
    }
    pub(crate) fn cancel_all(&self) {
        if let Ok(store) = self.store.lock() {
            for job in store.jobs.values() {
                job.stop();
            }
        }
    }
    fn reserve(
        &self,
        binding: Server,
        source_profile: &str,
        raw: &str,
        kind: DownloadKind,
    ) -> Result<(u64, Arc<Job>)> {
        let key = (&binding.id, binding.auth_epoch, raw);
        let fingerprint = (self.first.hash_one(key), self.second.hash_one(key));
        let mut store = lock(&self.store)?;
        if store.jobs.len() >= MAX_JOBS
            || store
                .jobs
                .values()
                .filter(|j| j.state.lock().is_ok_and(|s| s.state.active()))
                .count()
                >= MAX_ACTIVE
        {
            return Err("downloadLimit".into());
        }
        let single_use = matches!(kind, DownloadKind::FsTicket | DownloadKind::ExportTicket);
        if single_use && (store.spent.len() >= MAX_CLAIMS || store.spent.contains(&fingerprint)) {
            return Err("downloadTicketUsed".into());
        }
        if store.jobs.values().any(|j| {
            j.fingerprint == fingerprint && j.state.lock().is_ok_and(|s| !s.state.terminal())
        }) {
            return Err("downloadBusy".into());
        }
        let id = (0..8)
            .find_map(|_| {
                let mut bytes = [0; 8];
                getrandom::getrandom(&mut bytes).ok()?;
                let id = u64::from_le_bytes(bytes) & SAFE_INTEGER;
                (id != 0 && !store.jobs.contains_key(&id)).then_some(id)
            })
            .ok_or("downloadUnavailable")?;
        let job = Arc::new(Job {
            state: Mutex::new(DownloadSnapshot {
                id,
                server_id: binding.id.clone(),
                auth_epoch: binding.auth_epoch,
                profile: source_profile.to_owned(),
                state: DownloadState::Queued,
                filename: if kind == DownloadKind::ExportTicket {
                    "narrafork-export.zip"
                } else {
                    "download.bin"
                }
                .into(),
                received: 0,
                total: None,
                error_code: None,
            }),
            binding,
            fingerprint,
            cancelled: AtomicBool::new(false),
            changed: Condvar::new(),
        });
        if single_use {
            store.spent.insert(fingerprint);
        }
        store.jobs.insert(id, job.clone());
        Ok((id, job))
    }
}

impl Engine {
    pub(crate) fn download_binding(
        &self,
        id: &str,
        epoch: u64,
        profile: &str,
        target: &str,
    ) -> Result<Server> {
        let public_profile = profile.strip_prefix("nf_share_").is_some_and(valid_id);
        if !valid_id(id)
            || (!valid_id(profile) && !public_profile)
            || epoch == 0
            || epoch > SAFE_INTEGER
            || target.len() > 8192
            || self.closed.load(Ordering::Acquire)
        {
            return Err("invalidDownload".into());
        }
        let registry = lock(&self.registry)?;
        let server = registry.get(id)?;
        if !server.selected
            || server.cleanup.is_some()
            || server.auth_epoch != epoch
            || (!public_profile && server.profile != profile)
            || !target.starts_with(&server.url)
        {
            return Err("downloadScopeExpired".into());
        }
        if public_profile
            && !matches!(
                DownloadKind::parse(&server.url, target),
                Some(DownloadKind::Share | DownloadKind::PublicFile)
            )
        {
            return Err("unsupportedDownload".into());
        }
        // A more specific registered mount owns its own files, even on the same origin.
        if registry.list()?.iter().any(|other| {
            other.id != id
                && other.url.len() >= server.url.len()
                && target.starts_with(other.url.trim_end_matches('/'))
                && matches!(
                    target.as_bytes().get(other.url.trim_end_matches('/').len()),
                    Some(b'/' | b'?') | None
                )
        }) {
            return Err("downloadScopeExpired".into());
        }
        drop(registry);
        // This is the native handoff, not a new web gesture. A system picker may have
        // temporarily backgrounded the app after the host admitted the user's click.
        let (_, locked, online) = lock(&self.policy)?.device_state();
        if locked || !online {
            return Err("downloadUnavailable".into());
        }
        Ok(server)
    }

    fn download_current(&self, binding: &Server) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let Ok(row) = self.server(&binding.id) else {
            return false;
        };
        let scope = row.selected
            && row.cleanup.is_none()
            && row.auth_epoch == binding.auth_epoch
            && row.profile == binding.profile
            && row.url == binding.url
            && binding
                .user_id
                .as_ref()
                .is_none_or(|user| row.user_id.as_ref() == Some(user));
        let available = self.policy.lock().is_ok_and(|p| {
            let (_, locked, _) = p.device_state();
            !locked
        });
        let identity_changed = binding.user_id.is_some()
            && self
                .services
                .login_snapshot(&binding.id, binding.auth_epoch)
                .ok()
                .is_some_and(|snapshot| {
                    matches!(
                        snapshot.login_state,
                        crate::LoginState::Mismatch | crate::LoginState::SignedOut
                    )
                });
        scope && available && !identity_changed
    }

    /// Native admission only. The caller owns a private scratch sink, never a page-supplied path.
    /// A failed start never authorizes a second request for the same ticket.
    pub fn start_download<W: Write + Send + 'static>(
        self: &Arc<Self>,
        id: &str,
        epoch: u64,
        profile: &str,
        target: &str,
        writer: W,
        limit: u64,
    ) -> Result<u64> {
        if limit == 0 || limit > MAX_DOWNLOAD_BYTES {
            return Err("downloadLimit".into());
        }
        let binding = self.download_binding(id, epoch, profile, target)?;
        let ticket = Ticket::parse_download(&binding.url, target).ok_or("unsupportedDownload")?;
        let proxy = self.active_proxy().clone();
        let credentials = self.active_proxy_credentials()?.cloned();
        let (id, job) = self
            .downloads
            .reserve(binding, profile, target, ticket.kind())?;
        let weak = Arc::downgrade(self);
        let worker = job.clone();
        let spawn = std::thread::Builder::new()
            .name("nf-download-job".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(&weak, &worker, ticket, proxy, credentials, writer, limit)
                }));
                if !matches!(result, Ok(Ok(()))) {
                    worker.fail(match result {
                        Ok(Err(code)) => code,
                        _ => "downloadUnavailable",
                    });
                }
            });
        if spawn.is_err() {
            job.fail("downloadUnavailable");
            self.downloads
                .store
                .lock()
                .map(|mut s| s.jobs.remove(&id))
                .ok();
            return Err("downloadUnavailable".into());
        }
        Ok(id)
    }

    pub fn download_snapshot(&self, id: u64) -> Result<DownloadSnapshot> {
        let job = self.downloads.get(id)?;
        if !self.download_current(&job.binding) {
            job.stop();
            return Err("downloadScopeExpired".into());
        }
        let snapshot = lock(&job.state)?.clone();
        Ok(snapshot)
    }

    /// Bounded worker wait, used by native synchronous adapters without a spin/sleep loop.
    pub fn wait_download(&self, id: u64, timeout: Duration) -> Result<DownloadSnapshot> {
        let job = self.downloads.get(id)?;
        let state = lock(&job.state)?;
        if state.state.active() {
            drop(
                job.changed
                    .wait_timeout(state, timeout.min(Duration::from_secs(1)))
                    .map_err(|_| "downloadUnavailable")?,
            );
        } else {
            drop(state);
        }
        self.download_snapshot(id)
    }

    /// Called only after the host has successfully published the private staging file.
    pub fn commit_download(&self, id: u64) -> Result<DownloadSnapshot> {
        let job = self.downloads.get(id)?;
        if !self.download_current(&job.binding) {
            job.stop();
            return Err("downloadScopeExpired".into());
        }
        let mut state = lock(&job.state)?;
        if state.state != DownloadState::Ready {
            return Err("downloadNotReady".into());
        }
        state.state = DownloadState::Completed;
        job.changed.notify_all();
        Ok(state.clone())
    }

    /// Cancellation and cleanup are also allowed while locked or disconnected.
    pub fn cancel_download(&self, id: u64) -> Result<()> {
        self.downloads.get(id)?.stop();
        Ok(())
    }
    pub fn release_download(&self, id: u64) -> Result<()> {
        let job = lock(&self.downloads.store)?
            .jobs
            .remove(&id)
            .ok_or("unknownDownload")?;
        job.stop();
        Ok(())
    }
}

struct Limited<W> {
    inner: W,
    left: u64,
}
impl<W: Write> Write for Limited<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.left {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let count = self.inner.write(bytes)?;
        self.left -= count as u64;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
fn live(engine: &Weak<Engine>, job: &Job) -> bool {
    !job.cancelled.load(Ordering::Acquire)
        && engine
            .upgrade()
            .is_some_and(|e| e.download_current(&job.binding))
}
fn error(error: TicketError) -> &'static str {
    match error {
        TicketError::Cancelled => "downloadCancelled",
        TicketError::Limit => "downloadLimit",
        TicketError::Redirect => "downloadRedirectRefused",
        TicketError::Tls => "downloadTlsError",
        TicketError::ProxyAuth => "downloadProxyError",
        TicketError::Timeout => "downloadTimeout",
        TicketError::Offline => "downloadOffline",
        TicketError::WrongContentType | TicketError::Protocol => "downloadInvalidResponse",
        TicketError::HttpStatus(_) => "downloadHttpError",
        _ => "downloadUnavailable",
    }
}
fn run<W: Write + Send + 'static>(
    engine: &Weak<Engine>,
    job: &Job,
    ticket: Ticket,
    proxy: crate::ProxyConfig,
    credentials: Option<crate::ProxyCredentials>,
    writer: W,
    limit: u64,
) -> std::result::Result<(), &'static str> {
    if !live(engine, job) {
        job.stop();
        return Ok(());
    }
    let reader = ticket
        .start_with_credentials(proxy, credentials)
        .map_err(error)?;
    let mut writer = Some(Limited {
        inner: writer,
        left: limit,
    });
    loop {
        if !live(engine, job) {
            reader.cancel();
            job.stop();
            return Ok(());
        }
        let event = reader.wait(Duration::from_millis(50)).map_err(error)?;
        job.update(|s| {
            if s.state.active() {
                s.received = reader.received();
            }
        });
        match event {
            Some(TicketEvent::Headers(meta, ready)) => {
                if meta.total.is_some_and(|total| total > limit) {
                    return Err("downloadLimit");
                }
                if !live(engine, job) {
                    job.stop();
                    return Ok(());
                }
                job.update(|s| {
                    if !s.state.terminal() {
                        s.state = DownloadState::Receiving;
                        s.total = meta.total;
                        if let Some(name) = meta.filename {
                            s.filename = name;
                        }
                    }
                });
                ready
                    .accept(writer.take().ok_or("downloadInvalidResponse")?)
                    .map_err(error)?;
            }
            Some(TicketEvent::End(result)) => {
                result.map_err(error)?;
                if writer.is_some() {
                    return Err("downloadInvalidResponse");
                }
                if !live(engine, job) {
                    job.stop();
                    return Ok(());
                }
                job.update(|s| {
                    if !s.state.terminal() {
                        s.state = DownloadState::Ready;
                        s.received = reader.received();
                    }
                });
                return Ok(());
            }
            None => (),
        }
    }
}

/// Duplicate a trusted host's empty, private unlinked staging file. Never create or truncate a path.
#[cfg(unix)]
pub(crate) fn scratch_file(fd: i32) -> Result<std::fs::File> {
    use std::os::unix::fs::MetadataExt;
    if fd < 0 {
        return Err("invalidDownloadSink".into());
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(format!("/proc/self/fd/{fd}"))
        .map_err(|_| "invalidDownloadSink")?;
    let meta = file.metadata().map_err(|_| "invalidDownloadSink")?;
    if !meta.is_file() || meta.len() != 0 || meta.nlink() != 0 || meta.mode() & 0o077 != 0 {
        return Err("invalidDownloadSink".into());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
    };

    #[derive(Clone, Default)]
    struct Bytes(Arc<Mutex<Vec<u8>>>);
    impl Write for Bytes {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    fn setup(mount: &str) -> (tempfile::TempDir, Arc<Engine>, Server) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Arc::new(Engine::open(dir.path()).unwrap());
        let call = |request: serde_json::Value| {
            serde_json::from_str::<serde_json::Value>(&engine.call(&request.to_string())).unwrap()
        };
        let row = call(json!({"op":"add","url":mount}))["data"].clone();
        let id = row["id"].as_str().unwrap();
        assert_eq!(call(json!({"op":"connect","serverId":id}))["ok"], true);
        let facts = json!({"op":"device.update","foreground":true,"locked":false,"online":true,"powerSaving":false});
        assert!(engine
            .call_native(&facts.to_string())
            .contains("\"ok\":true"));
        let row = engine.server(id).unwrap();
        (dir, engine, row)
    }
    #[test]
    fn scope_and_closed_routes_are_checked_before_transmission() {
        let (_dir, e, s) = setup("http://127.0.0.1:1/nf/");
        for raw in [
            "http://127.0.0.1:1/other/api/shares/file",
            "http://127.0.0.1:1/nf/api/shares/file/preview",
            "blob:http://127.0.0.1:1/a",
        ] {
            assert!(e
                .start_download(&s.id, s.auth_epoch, &s.profile, raw, Bytes::default(), 1024)
                .is_err());
        }
        assert!(e
            .start_download(
                &s.id,
                s.auth_epoch + 1,
                &s.profile,
                "http://127.0.0.1:1/nf/api/shares/file",
                Bytes::default(),
                1024
            )
            .is_err());
    }
    #[test]
    fn public_partition_cannot_borrow_private_tickets_or_other_mounts() {
        let (_dir, e, s) = setup("http://127.0.0.1:1/nf/");
        let public = "nf_share_0123456789abcdef0123456789abcdef";
        assert!(e
            .download_binding(
                &s.id,
                s.auth_epoch,
                public,
                "http://127.0.0.1:1/nf/api/shares/attachment_id"
            )
            .is_ok());
        for target in [
            "http://127.0.0.1:1/nf/api/fs/download?ticket=synthetic_12345678",
            "http://127.0.0.1:1/nf/api/storage/export/download?ticket=synthetic_12345678",
            "http://127.0.0.1:1/nf/api/shares/attachment_id/preview",
            "http://127.0.0.1:1/other/api/shares/attachment_id",
        ] {
            assert!(e
                .download_binding(&s.id, s.auth_epoch, public, target)
                .is_err());
        }
        assert!(e
            .download_binding(
                &s.id,
                s.auth_epoch,
                "nf_share_bad",
                "http://127.0.0.1:1/nf/api/shares/attachment_id"
            )
            .is_err());
    }
    #[test]
    fn a_ticket_is_once_only_and_handoff_survives_foreground_navigation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mount = format!("http://{}/nf/", listener.local_addr().unwrap());
        let (_dir, e, s) = setup(&mount);
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(
                line,
                "GET /nf/api/fs/download?ticket=synthetic_12345678 HTTP/1.1\r\n"
            );
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=test.bin\r\n\r\ndata").unwrap();
        });
        let raw = format!("{mount}api/fs/download?ticket=synthetic_12345678");
        let bytes = Bytes::default();
        let id = e
            .start_download(&s.id, s.auth_epoch, &s.profile, &raw, bytes.clone(), 1024)
            .unwrap();
        assert_eq!(
            e.start_download(
                &s.id,
                s.auth_epoch,
                &s.profile,
                &raw,
                Bytes::default(),
                1024
            )
            .unwrap_err(),
            "downloadTicketUsed"
        );
        let facts = json!({"op":"device.update","foreground":false,"locked":false,"online":true,"powerSaving":false});
        e.call_native(&facts.to_string());
        let mut ready = false;
        for _ in 0..100 {
            let state = e.wait_download(id, Duration::from_millis(100)).unwrap();
            if state.state == DownloadState::Ready {
                ready = true;
                break;
            }
            assert!(!state.state.terminal(), "{state:?}");
        }
        assert!(ready);
        assert_eq!(&*bytes.0.lock().unwrap(), b"data");
        assert_eq!(
            e.commit_download(id).unwrap().state,
            DownloadState::Completed
        );
        e.release_download(id).unwrap();
        e.call_native(&json!({"op":"device.update","foreground":true,"locked":false,"online":true,"powerSaving":false}).to_string());
        assert_eq!(
            e.start_download(
                &s.id,
                s.auth_epoch,
                &s.profile,
                &raw,
                Bytes::default(),
                1024
            )
            .unwrap_err(),
            "downloadTicketUsed"
        );
        peer.join().unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn staging_sink_must_be_private_empty_and_unlinked() {
        use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};
        let named = tempfile::NamedTempFile::new().unwrap();
        assert!(scratch_file(named.as_raw_fd()).is_err());
        let empty = tempfile::tempfile().unwrap();
        // Anonymous tempfile defaults still follow the process umask. Production hosts
        // explicitly create or secure a 0600 staging descriptor before handing it over.
        empty
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .unwrap();
        assert!(scratch_file(empty.as_raw_fd()).is_ok());
        empty
            .set_permissions(std::fs::Permissions::from_mode(0o644))
            .unwrap();
        assert!(scratch_file(empty.as_raw_fd()).is_err());
        assert!(scratch_file(-1).is_err());
    }
}
