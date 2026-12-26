//! Private, bounded reads from the host-owned top-level controller only.
//! No cookies, Manager IPC, web messages, host objects, storage snapshots or secret injection.
use super::{NativePane, State, platform::string};
use crate::{
    app::{Host, Job, Server},
    auth,
};
use connector_app::Engine;
use serde::{
    Deserialize,
    de::{self, Visitor},
};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fmt,
    rc::{Rc, Weak},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, DOMContentLoadedEventHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationStartingEventHandler, SourceChangedEventHandler,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND},
        UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetForegroundWindow, KillTimer, SetTimer},
    },
    core::{Interface, PCWSTR, Result, w},
};
use zeroize::Zeroizing;

const MAX_TOKEN: usize = 4096;
const MAX_REPLY: usize = MAX_TOKEN + 512;
const PROBE_INTERVAL: Duration = Duration::from_secs(2);
const PROOF_LIFETIME: Duration = Duration::from_secs(60);
const MAX_CANDIDATES: usize = 8;

#[derive(Clone)]
struct Context {
    host: Host,
    engine: Arc<Engine>,
    server: Server,
    generation: u64,
}
impl Context {
    fn current(&self) -> bool {
        auth::current(&self.host, &self.engine, &self.server, self.generation).is_ok()
    }
}
struct Prompt {
    context: Context,
    doc: u64,
    revision: u64,
    source: String,
    deadline: Instant,
}
#[derive(Default)]
pub(super) struct Capture {
    context: RefCell<Option<Context>>,
    revoked: Cell<bool>,
    ready: Cell<bool>,
    navigation: Cell<Option<u64>>,
    revision: Cell<u64>,
    reading: Cell<bool>,
    confirming: Cell<bool>,
    prompt: RefCell<Option<Prompt>>,
    timer: Cell<Option<usize>>,
    last_probe: Cell<Option<Instant>>,
    seen: RefCell<Vec<[u8; 32]>>,
    lease: RefCell<Option<Arc<CandidateLease>>>,
    // Hide/navigation revoke submission, not our ownership record for an adopted proof.
    published_owner: RefCell<Option<Arc<CandidateLease>>>,
}

/// Sticky revocation prevents A -> absent/B -> A from reviving an older /me reply.
struct TokenGuard {
    digest: [u8; 32],
    state: AtomicU8,
}
impl TokenGuard {
    fn new(digest: [u8; 32]) -> Self {
        Self {
            digest,
            state: AtomicU8::new(1),
        }
    }
    fn current(&self) -> bool {
        self.state.load(Ordering::Acquire) & 1 != 0
    }
    fn published(&self) -> bool {
        self.state.load(Ordering::Acquire) & 2 != 0
    }
    fn admit(&self) -> bool {
        // Host linearization point: cancel wins Queued => no core invocation;
        // admit wins => a started attempt, with sticky cancellation and exact retirement.
        self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & 5 == 1).then_some(state | 4)
            })
            .is_ok()
    }
    fn publish(&self) -> bool {
        self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & 5 == 5).then_some(state | 2)
            })
            .is_ok()
    }
    fn retired(&self) {
        self.state.fetch_and(!2, Ordering::AcqRel);
    }
    fn matches(&self, sample: &Snapshot) -> bool {
        self.current() && sample.digest() == Some(self.digest)
    }
    fn observe(&self, sample: &Snapshot) -> bool {
        if !self.matches(sample) {
            self.cancel();
        }
        self.current()
    }
    fn cancel(&self) {
        self.state.fetch_and(!1, Ordering::AcqRel);
    }
}

/// Cross-thread cancellation contains binding metadata and a digest, never the candidate.
pub(crate) struct CandidateLease {
    nonce: u128,
    fence: u64,
    context: Context,
    doc: u64,
    revision: u64,
    source: String,
    token: TokenGuard,
    in_flight: AtomicBool,
    verified_digest: Mutex<Option<[u8; 32]>>,
    exact_retired: AtomicBool,
    retiring: AtomicBool,
    deadline: Instant,
}
impl CandidateLease {
    pub(crate) fn current(&self) -> bool {
        self.token.current()
            && self.context.host.active(self.context.generation)
            && (self.token.published() || Instant::now() < self.deadline)
    }
    pub(crate) fn begin(&self) -> bool {
        if !self.current() || !self.token.admit() {
            return false;
        }
        self.in_flight.store(true, Ordering::Release);
        self.current()
    }
    pub(crate) fn finish(&self) {
        self.in_flight.store(false, Ordering::Release);
    }
    pub(crate) fn publish(&self) -> bool {
        self.current() && self.token.publish()
    }
    pub(crate) fn was_published(&self) -> bool {
        self.token.published()
    }
    pub(crate) fn record_session(&self, token: &[u8]) {
        *self
            .verified_digest
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Sha256::digest(token).into());
    }
    pub(crate) fn input_digest(&self) -> [u8; 32] {
        self.token.digest
    }
    pub(crate) fn stored_digest(&self) -> Option<[u8; 32]> {
        *self
            .verified_digest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn retirement_receipt(&self) -> &AtomicBool {
        &self.exact_retired
    }
    pub(crate) fn fence(&self) -> u64 {
        self.fence
    }
    /// Executed by the auth worker. This is a private native round-trip, not a JS bridge.
    pub(crate) fn recheck(&self) -> bool {
        if !self.current() {
            return false;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.context
            .host
            .tx
            .send(Job::CheckWebCandidate(self.nonce, tx))
            .is_ok()
            && rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
            && self.current()
    }
    fn cancel(&self) {
        self.token.cancel();
        if self.in_flight.load(Ordering::Acquire) && !self.token.published() {
            let rc = self.context.engine.retire_web_session(
                &self.context.server.id,
                self.context.server.auth_epoch,
                &self.input_digest(),
            );
            if rc == 1 {
                self.exact_retired.store(true, Ordering::Release);
            }
            // No match is a no-op: never expand a candidate cancellation into
            // unconditional cancellation of a Password/MFA or different-token proof.
        }
    }
    fn changed(self: &Arc<Self>) {
        self.cancel();
        // Navigation/hide alone may leave a useful native session. An observed storage
        // change also retires only this exact independently verified WebView proof.
        if self.token.published() && !self.retiring.swap(true, Ordering::AcqRel) {
            let lease = self.clone();
            std::thread::spawn(move || {
                if auth::retire_web_session(
                    &lease.context.host,
                    &lease.context.engine,
                    &lease.context.server,
                    &lease.input_digest(),
                    lease.stored_digest(),
                    &lease.exact_retired,
                ) {
                    lease.token.retired();
                }
                lease.retiring.store(false, Ordering::Release);
            });
        }
    }
}
thread_local! {
    static TIMERS: RefCell<BTreeMap<usize, Weak<State>>> = const { RefCell::new(BTreeMap::new()) };
    static CANDIDATES: RefCell<BTreeMap<u128, Weak<State>>> = const { RefCell::new(BTreeMap::new()) };
}
impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.get_mut().take() {
            lease.cancel();
            CANDIDATES.with(|items| {
                items.borrow_mut().remove(&lease.nonce);
            });
        }
        if let Some(timer) = self.timer.take() {
            unsafe {
                let _ = KillTimer(None, timer);
            }
            TIMERS.with(|timers| {
                timers.borrow_mut().remove(&timer);
            });
        }
    }
}

impl NativePane {
    /// The caller supplies a registry snapshot, never fields claimed by the webpage.
    pub(crate) fn bind_session(&self, host: Host, engine: Arc<Engine>, server: &Server) {
        let t = &self.0;
        let generation = host.generation.load(Ordering::SeqCst);
        if t.session.revoked.get()
            || !server.selected
            || server.cleanup.is_some()
            || !crate::partition::valid_id(&server.id)
            || !crate::partition::valid_id(&server.profile)
            || !host.active(generation)
            || t.mount.entry() != server.url
            || t.expected.file_name().and_then(|n| n.to_str()) != Some(server.profile.as_str())
        {
            invalidate(t);
            return;
        }
        let old = t.session.context.borrow().clone();
        if let Some(old) = &old {
            if old.generation != generation
                || old.server.id != server.id
                || old.server.auth_epoch != server.auth_epoch
                || old.server.profile != server.profile
                || old.server.url != server.url
                || old
                    .server
                    .user_id
                    .as_ref()
                    .is_some_and(|id| server.user_id.as_ref() != Some(id))
            {
                // A controller is never relabeled for a new account, partition or epoch.
                invalidate(t);
                t.session.revoked.set(true);
                return;
            }
        }
        *t.session.context.borrow_mut() = Some(Context {
            host,
            engine,
            server: server.clone(),
            generation,
        });
        visible(t);
    }
    pub(crate) fn retry_session(&self) -> bool {
        let t = &self.0;
        let Some(context) = t.session.context.borrow().clone() else {
            return false;
        };
        if !t.interactive() || !context.current() || t.session.revoked.get() {
            return false;
        }
        invalidate(t);
        t.session.seen.borrow_mut().clear();
        let key = auth::consent_key(&context.server);
        let mut consent = context
            .host
            .web_consent
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if consent.get(&key) == Some(&false) {
            consent.remove(&key);
        }
        drop(consent);
        visible(t);
        true
    }
}
fn foreground(t: &State) -> bool {
    unsafe {
        let root = GetAncestor(t.parent.get(), GA_ROOT);
        !root.is_invalid() && GetForegroundWindow() == root
    }
}
fn authorized(t: &State) -> Option<Context> {
    if !t.interactive() || !t.session.ready.get() || t.session.revoked.get() || !foreground(t) {
        return None;
    }
    let context = t.session.context.borrow().clone()?;
    (context.current()
        && t.mount.entry() == context.server.url
        && t.expected.file_name().and_then(|s| s.to_str()) == Some(context.server.profile.as_str()))
    .then_some(context)
}
fn current_source(t: &State, view: &ICoreWebView2, doc: u64, revision: u64, source: &str) -> bool {
    t.doc.get() == doc
        && t.session.revision.get() == revision
        && authorized(t).is_some()
        && (unsafe { string(|p| view.Source(p)) })
            .is_ok_and(|now| now == source && t.mount.document(&now))
}
pub(super) fn invalidate(t: &State) {
    t.session
        .revision
        .set(t.session.revision.get().saturating_add(1));
    t.session.reading.set(false);
    t.session.last_probe.set(None);
    t.session.prompt.borrow_mut().take();
    let lease = t.session.lease.borrow_mut().take();
    if let Some(lease) = lease {
        lease.cancel();
        if lease.was_published() {
            *t.session.published_owner.borrow_mut() = Some(lease.clone());
        }
        CANDIDATES.with(|items| {
            items.borrow_mut().remove(&lease.nonce);
        });
    }
    if let Some(timer) = t.session.timer.take() {
        unsafe {
            let _ = KillTimer(None, timer);
        }
        TIMERS.with(|timers| {
            timers.borrow_mut().remove(&timer);
        });
    }
}
pub(super) fn visible(t: &Rc<State>) {
    // Our own native modal temporarily owns foreground, never an account secret.
    if t.session.confirming.get() {
        if !t
            .session
            .context
            .borrow()
            .as_ref()
            .is_some_and(Context::current)
        {
            invalidate(t);
        }
        return;
    }
    if authorized(t).is_none() {
        invalidate(t);
        return;
    }
    if t.session.timer.get().is_none() {
        let timer = unsafe { SetTimer(None, 0, 1000, Some(tick)) };
        if timer == 0 {
            return;
        }
        t.session.timer.set(Some(timer));
        TIMERS.with(|timers| {
            timers.borrow_mut().insert(timer, Rc::downgrade(t));
        });
    }
    probe(t);
}
unsafe extern "system" fn tick(_: HWND, _: u32, timer: usize, _: u32) {
    let owner = TIMERS.with(|timers| timers.borrow().get(&timer).and_then(Weak::upgrade));
    if let Some(owner) = owner {
        // Never show a modal inside a WebView2 event/completion callback.
        show_pending_consent(&owner);
        visible(&owner);
    } else {
        unsafe {
            let _ = KillTimer(None, timer);
        }
        TIMERS.with(|timers| {
            timers.borrow_mut().remove(&timer);
        });
    }
}
fn show_pending_consent(t: &Rc<State>) {
    if t.session.confirming.get() {
        return;
    }
    let pending = t.session.prompt.borrow_mut().take();
    let Some(pending) = pending else {
        return;
    };
    let Some(view) = t.current().and_then(|c| unsafe { c.CoreWebView2() }.ok()) else {
        return;
    };
    if Instant::now() >= pending.deadline
        || !pending.context.current()
        || !current_source(t, &view, pending.doc, pending.revision, &pending.source)
    {
        return;
    }
    t.session.confirming.set(true);
    let accepted =
        auth::confirm_web_session(t.parent.get().0 as isize, &pending.context.server.url);
    t.session.confirming.set(false);
    if accepted
        && pending.context.current()
        && current_source(t, &view, pending.doc, pending.revision, &pending.source)
    {
        pending
            .context
            .host
            .web_consent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(auth::consent_key(&pending.context.server), true);
        t.session.last_probe.set(None);
    }
}

pub(super) fn install(owner: &Rc<State>, view: &ICoreWebView2) -> Result<()> {
    unsafe {
        let weak = Rc::downgrade(owner);
        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(owner) = weak.upgrade() {
                    let args = args.ok_or(E_POINTER)?;
                    let mut cancelled = windows::core::BOOL::default();
                    // guard ran first. Ticket/blob/external handoffs keep this document intact.
                    if args.Cancel(&mut cancelled).is_err()
                        || cancelled.as_bool()
                        || !string(|p| args.Uri(p)).is_ok_and(|uri| owner.mount.document(&uri))
                    {
                        return Ok(());
                    }
                    let mut navigation = 0;
                    owner
                        .session
                        .navigation
                        .set(args.NavigationId(&mut navigation).ok().map(|_| navigation));
                    owner.session.ready.set(false);
                    owner.session.seen.borrow_mut().clear();
                    invalidate(&owner);
                }
                Ok(())
            })),
            &mut 0,
        )?;
        let weak = Rc::downgrade(owner);
        view.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
            &DOMContentLoadedEventHandler::create(Box::new(move |_, args| {
                if let Some(owner) = weak.upgrade().filter(|t| !t.closed.get()) {
                    let args = args.ok_or(E_POINTER)?;
                    let mut navigation = 0;
                    if args.NavigationId(&mut navigation).is_ok()
                        && owner.session.navigation.get() == Some(navigation)
                    {
                        owner.session.ready.set(true);
                        visible(&owner);
                    }
                }
                Ok(())
            })),
            &mut 0,
        )?;
        let weak = Rc::downgrade(owner);
        view.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |_, _| {
                if let Some(owner) = weak.upgrade() {
                    // Same-document routes have no DOMContentLoaded, but revoke full-URL leases.
                    invalidate(&owner);
                    owner.session.seen.borrow_mut().clear();
                    visible(&owner);
                }
                Ok(())
            })),
            &mut 0,
        )?;
    }
    Ok(())
}

// Borrow the only secret-bearing JSON field directly from a Zeroizing<String>.
// The visitor never materializes arbitrary JSON or owns unzeroized token strings.
enum Payload<'a> {
    Text(&'a str),
    Number(i64),
    Null,
}
impl<'de: 'a, 'a> Deserialize<'de> for Payload<'a> {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct PayloadVisitor;
        impl<'de> Visitor<'de> for PayloadVisitor {
            type Value = Payload<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("bounded scalar")
            }
            fn visit_borrowed_str<E: de::Error>(
                self,
                value: &'de str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(Payload::Text(value))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> std::result::Result<Self::Value, E> {
                Ok(Payload::Number(value))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> std::result::Result<Self::Value, E> {
                i64::try_from(value)
                    .map(Payload::Number)
                    .map_err(|_| E::custom("invalid scalar"))
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(Payload::Null)
            }
        }
        deserializer.deserialize_any(PayloadVisitor)
    }
}
#[derive(Deserialize)]
struct CdpReply<'a> {
    #[serde(borrow)]
    result: CdpValue<'a>,
    #[serde(default, rename = "exceptionDetails")]
    exception: Option<serde::de::IgnoredAny>,
}
#[derive(Deserialize)]
struct CdpValue<'a> {
    #[serde(rename = "type", borrow)]
    kind: &'a str,
    #[serde(borrow)]
    value: Payload<'a>,
}
enum Snapshot {
    Failed,
    Absent,
    Present(Zeroizing<Vec<u8>>),
}
impl Snapshot {
    fn digest(&self) -> Option<[u8; 32]> {
        if let Self::Present(token) = self {
            Some(Sha256::digest(token.as_slice()).into())
        } else {
            None
        }
    }
}
fn snapshot(reply: &str) -> Snapshot {
    // The approved alphabet never needs JSON escapes. Reject before serde can
    // materialize an unzeroized scratch string while decoding an escaped token.
    if reply.len() > MAX_REPLY || reply.contains('\\') {
        return Snapshot::Failed;
    }
    let Ok(parsed) = serde_json::from_str::<CdpReply<'_>>(reply) else {
        return Snapshot::Failed;
    };
    if parsed.exception.is_some() {
        return Snapshot::Failed;
    }
    match (parsed.result.kind, parsed.result.value) {
        ("number", Payload::Number(0)) | ("object", Payload::Null) => Snapshot::Absent,
        ("string", Payload::Text(token)) => {
            let Some(suffix) = token.strip_prefix("nfs_") else {
                return Snapshot::Failed;
            };
            if token.len() > MAX_TOKEN
                || suffix.is_empty()
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Snapshot::Failed;
            }
            Snapshot::Present(Zeroizing::new(token.as_bytes().to_vec()))
        }
        _ => Snapshot::Failed,
    }
}
fn expression(source: &str) -> String {
    let source = serde_json::to_string(source).expect("string serialization");
    format!(
        r#"(()=>{{try{{if(window!==window.top||location.href!=={source})return -1;const v=localStorage.getItem("narrafork_token");return typeof v==="string"&&v.length<=4096&&/^nfs_[A-Za-z0-9_-]+$/.test(v)?v:0;}}catch{{return -1;}}}})()"#
    )
}
fn read_snapshot(
    view: &ICoreWebView2,
    source: &str,
    done: impl FnOnce(Snapshot) + 'static,
) -> Result<()> {
    let params = serde_json::json!({"expression":expression(source), "userGesture":false, "silent":true, "returnByValue":true, "awaitPromise":false});
    let params: Vec<u16> = params.to_string().encode_utf16().chain(Some(0)).collect();
    unsafe {
        view.CallDevToolsProtocolMethod(
            w!("Runtime.evaluate"),
            PCWSTR(params.as_ptr()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, reply| {
                let reply = Zeroizing::new(reply);
                done(if status.is_ok() {
                    snapshot(&reply)
                } else {
                    Snapshot::Failed
                });
                Ok(())
            })),
        )
    }
}

/// UI-STA endpoint of a one-use native proof check. Its result is only a boolean.
pub(crate) fn recheck(nonce: u128, done: mpsc::SyncSender<bool>) {
    let owner = CANDIDATES.with(|items| items.borrow().get(&nonce).and_then(Weak::upgrade));
    let Some(owner) = owner else {
        let _ = done.send(false);
        return;
    };
    let lease = owner
        .session
        .lease
        .borrow()
        .as_ref()
        .filter(|l| l.nonce == nonce)
        .cloned();
    let Some(lease) = lease else {
        let _ = done.send(false);
        return;
    };
    let Some(view) = owner
        .current()
        .and_then(|c| unsafe { c.CoreWebView2() }.ok())
    else {
        let _ = done.send(false);
        return;
    };
    if !lease.current() || !current_source(&owner, &view, lease.doc, lease.revision, &lease.source)
    {
        let _ = done.send(false);
        return;
    }
    let weak = Rc::downgrade(&owner);
    let source = lease.source.clone();
    let capture_view = view.clone();
    let completion = done.clone();
    if read_snapshot(&view, &source, move |sample| {
        let good = weak.upgrade().is_some_and(|owner| {
            lease.current()
                && current_source(
                    &owner,
                    &capture_view,
                    lease.doc,
                    lease.revision,
                    &lease.source,
                )
                && lease.token.observe(&sample)
        });
        if !good {
            lease.changed();
        }
        let _ = completion.send(good);
    })
    .is_err()
    {
        let _ = done.send(false);
    }
}

fn probe(t: &Rc<State>) {
    let Some(context) = authorized(t) else {
        return;
    };
    let observing =
        t.session.lease.borrow().is_some() || t.session.published_owner.borrow().is_some();
    // Even while /me is busy, keep observing the exact key for logout/replacement.
    if (context.host.auth_busy.load(Ordering::Acquire) && !observing)
        || (context
            .host
            .pending_auth
            .lock()
            .map_or(true, |p| p.is_some())
            && !observing)
        || t.session.confirming.get()
        || t.session.prompt.borrow().is_some()
        || t.session.reading.get()
        || t.session
            .last_probe
            .get()
            .is_some_and(|at| at.elapsed() < PROBE_INTERVAL)
        || (!observing && t.session.seen.borrow().len() >= MAX_CANDIDATES)
        || auth::consent(&context.host, &context.engine, &context.server) == Some(false)
    {
        return;
    }
    let Some(view) = t.current().and_then(|c| unsafe { c.CoreWebView2() }.ok()) else {
        return;
    };
    let Ok(source) = (unsafe { string(|p| view.Source(p)) }) else {
        return;
    };
    if !t.mount.document(&source) {
        return;
    }
    let revision = t.session.revision.get();
    let doc = t.doc.get();
    t.session.reading.set(true);
    t.session.last_probe.set(Some(Instant::now()));
    let weak = Rc::downgrade(t);
    let capture_view = view.clone();
    let captured_source = source.clone();
    if read_snapshot(&view, &source, move |sample| {
        let Some(t) = weak
            .upgrade()
            .filter(|t| t.session.revision.get() == revision && t.doc.get() == doc)
        else {
            return;
        };
        t.session.reading.set(false);
        if !current_source(&t, &capture_view, doc, revision, &captured_source) {
            return;
        }
        let previous = t.session.lease.borrow().clone();
        if let Some(previous) = previous {
            if !previous.token.observe(&sample) {
                previous.changed();
            }
        }
        let published = t.session.published_owner.borrow().clone();
        if let Some(published) = published {
            // Its submitting lease may be stale after hide/navigation; ownership survives.
            if sample.digest() != Some(published.token.digest) {
                published.changed();
            }
        }
        let Some(digest) = sample.digest() else {
            // A later explicit login may reuse a token, but must earn a fresh proof.
            t.session.seen.borrow_mut().clear();
            return;
        };
        let Snapshot::Present(token) = sample else {
            return;
        };
        if context.host.auth_busy.load(Ordering::Acquire)
            || t.session.seen.borrow().contains(&digest)
            || t.session.seen.borrow().len() >= MAX_CANDIDATES
        {
            return;
        }
        match auth::consent(&context.host, &context.engine, &context.server) {
            Some(false) => return,
            None => {
                // Neither the native prompt nor its queue retains the candidate.
                drop(token);
                context
                    .host
                    .web_consent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(auth::consent_key(&context.server), false);
                *t.session.prompt.borrow_mut() = Some(Prompt {
                    context,
                    doc,
                    revision,
                    source: captured_source,
                    deadline: Instant::now() + Duration::from_secs(30),
                });
                return;
            }
            Some(true) => (),
        }
        // Capture before enqueueing; cancel/lock before worker entry must reject stale work.
        let fence = context
            .engine
            .auth_fence(&context.server.id, context.server.auth_epoch);
        if fence == 0 {
            return;
        }
        let lease = Arc::new(CandidateLease {
            nonce: uuid::Uuid::new_v4().as_u128(),
            fence,
            context: context.clone(),
            doc,
            revision,
            source: captured_source,
            token: TokenGuard::new(digest),
            in_flight: AtomicBool::new(false),
            verified_digest: Mutex::new(None),
            exact_retired: AtomicBool::new(false),
            retiring: AtomicBool::new(false),
            deadline: Instant::now() + PROOF_LIFETIME,
        });
        if let Some(old) = t.session.lease.borrow_mut().replace(lease.clone()) {
            if old.was_published() {
                *t.session.published_owner.borrow_mut() = Some(old.clone());
            }
            old.cancel();
            CANDIDATES.with(|items| {
                items.borrow_mut().remove(&old.nonce);
            });
        }
        CANDIDATES.with(|items| {
            items.borrow_mut().insert(lease.nonce, Rc::downgrade(&t));
        });
        if auth::adopt_candidate(
            context.host.clone(),
            context.engine.clone(),
            context.server.clone(),
            context.generation,
            token,
            lease,
        ) {
            t.session.seen.borrow_mut().push(digest);
        }
    })
    .is_err()
    {
        t.session.reading.set(false);
        let previous = t.session.lease.borrow().clone();
        if let Some(previous) = previous {
            previous.changed();
        }
        let published = t.session.published_owner.borrow().clone();
        if let Some(published) = published {
            published.changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(token: &str) -> Snapshot {
        snapshot(&format!(
            r#"{{"result":{{"type":"string","value":"{token}"}}}}"#
        ))
    }
    #[test]
    fn bounded_first_party_parser_distinguishes_absence_failure_and_exact_token() {
        assert!(matches!(sample("nfs_fixture-123_"), Snapshot::Present(_)));
        assert!(matches!(
            snapshot(r#"{"result":{"type":"number","value":0}}"#),
            Snapshot::Absent
        ));
        assert!(matches!(
            snapshot(r#"{"result":{"type":"number","value":-1}}"#),
            Snapshot::Failed
        ));
        for raw in [
            r#"{"result":{"type":"string","value":"Bearer nfs_fixture"}}"#,
            r#"{"result":{"type":"string","value":"nfs_"}}"#,
            r#"{"result":{"type":"string","value":"other_token"}}"#,
            r#"{"result":{"type":"string","value":"nfs_bad\\token"}}"#,
            r#"{"result":{"type":"object","value":{"narrafork_token":"nfs_fixture"}}}"#,
            r#"{"result":{"type":"string","value":"nfs_fixture"},"exceptionDetails":{}}"#,
            r#"{"result":{"type":"string","value":"nfs_\u0061"}}"#,
        ] {
            assert!(matches!(snapshot(raw), Snapshot::Failed));
        }
        assert!(matches!(
            sample(&format!("nfs_{}", "x".repeat(MAX_TOKEN))),
            Snapshot::Failed
        ));
    }
    #[test]
    fn delayed_me_cannot_publish_after_same_document_logout_or_replacement() {
        for changed in [Snapshot::Absent, Snapshot::Failed, sample("nfs_account_b")] {
            let guard = Arc::new(TokenGuard::new(sample("nfs_account_a").digest().unwrap()));
            let (sent, arrived) = mpsc::sync_channel(1);
            let pending = guard.clone();
            let delayed_me = std::thread::spawn(move || {
                arrived.recv().unwrap();
                // Same gate is used for the post-/me and pre-vault native rechecks.
                pending.matches(&sample("nfs_account_a"))
            });
            assert!(!guard.observe(&changed));
            sent.send(()).unwrap();
            assert!(!delayed_me.join().unwrap());
            assert!(!guard.observe(&sample("nfs_account_a"))); // no A -> B -> A revival
        }
    }
    #[test]
    fn a_published_web_token_remains_observed_and_disappearing_it_revokes_only_its_guard() {
        let a = TokenGuard::new(sample("nfs_account_a").digest().unwrap());
        let b = TokenGuard::new(sample("nfs_account_b").digest().unwrap());
        assert!(a.observe(&sample("nfs_account_a")));
        assert!(!a.observe(&Snapshot::Absent));
        assert!(b.observe(&sample("nfs_account_b")));
    }
    #[test]
    fn publish_cancel_order_keeps_ownership_but_never_revives_a_cancelled_submission() {
        let a = TokenGuard::new(sample("nfs_account_a").digest().unwrap());
        assert!(a.admit());
        assert!(a.publish());
        a.cancel(); // hide/navigation invalidates submission, not ownership
        assert!(!a.current());
        assert!(a.published());
        assert_ne!(sample("nfs_account_b").digest(), Some(a.digest));
        assert_ne!(Snapshot::Absent.digest(), Some(a.digest));
        a.retired();
        assert!(!a.published());
        let cancelled = TokenGuard::new(sample("nfs_account_a").digest().unwrap());
        cancelled.cancel();
        assert!(!cancelled.publish());
    }

    #[test]
    fn queued_cancel_wins_before_host_admission_and_never_calls_core_for_a() {
        let a = Arc::new(TokenGuard::new(sample("nfs_a").digest().unwrap()));
        let (release, queued) = mpsc::sync_channel(1);
        let worker_a = a.clone();
        let worker = std::thread::spawn(move || {
            queued.recv().unwrap();
            usize::from(worker_a.admit()) // one guarded core call only after admission
        });
        a.cancel();
        release.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), 0);
        // Existing unrelated B was never an operand of this cancellation.
        let b = TokenGuard::new(sample("nfs_native_b").digest().unwrap());
        assert!(b.current());
    }
    #[test]
    fn admitted_cancel_stays_sticky_and_a_no_match_never_broadens_to_b() {
        // Controlled core/vault receipts exercise host ordering, not Windows IO.
        #[derive(Default)]
        struct CoreReceipt {
            proof: Option<([u8; 32], bool)>,
            restore_input: Option<[u8; 32]>,
            calls: usize,
            retired: usize,
        }
        impl CoreReceipt {
            fn retire(&mut self, digest: [u8; 32]) -> bool {
                if self.proof.is_some_and(|(token, restored)| {
                    restored && (token == digest || self.restore_input == Some(digest))
                }) {
                    self.proof = None;
                    self.restore_input = None;
                    self.retired += 1;
                    true
                } else {
                    false
                }
            }
        }
        let a_digest = sample("nfs_a").digest().unwrap();
        let b_digest = sample("nfs_native_b").digest().unwrap();
        let renewed = sample("nfs_a_renewed").digest().unwrap();
        let a = Arc::new(TokenGuard::new(a_digest));
        let core = Arc::new(Mutex::new(CoreReceipt {
            proof: Some((b_digest, false)),
            ..Default::default()
        }));
        let vault = Arc::new(Mutex::new((Some(b_digest), 0usize)));
        let (admitted, admission) = mpsc::sync_channel(1);
        let (enter, entry) = mpsc::sync_channel(1);
        let (entered, entry_seen) = mpsc::sync_channel(1);
        let (respond, response) = mpsc::sync_channel(1);
        let worker_a = a.clone();
        let worker_core = core.clone();
        let worker_vault = vault.clone();
        let worker = std::thread::spawn(move || {
            assert!(worker_a.admit());
            admitted.send(()).unwrap();
            entry.recv().unwrap(); // deterministic gap after host begin, before core entry
            {
                let mut core = worker_core.lock().unwrap();
                core.calls += 1;
                core.proof = Some((a_digest, true)); // the started attempt can pause old B
                core.restore_input = Some(a_digest);
            }
            entered.send(()).unwrap();
            response.recv().unwrap(); // hold /me until cancellation has definitely happened
            worker_core.lock().unwrap().proof = Some((renewed, true));
            if worker_a.current() && worker_a.publish() {
                // Only a live writer may copy and persist the actually verified token.
                let actual_verified_digest = worker_core.lock().unwrap().proof.unwrap().0;
                let mut vault = worker_vault.lock().unwrap();
                vault.0 = Some(actual_verified_digest);
                vault.1 += 1;
            } else {
                // Stale callbacks retire input A using the core's A -> B receipt,
                // and do not copy a current token or delete an unrelated old vault.
                assert!(worker_core.lock().unwrap().retire(a_digest));
            }
        });
        admission.recv().unwrap();
        a.cancel();
        // No pending A yet: exact no-match must preserve existing native B and its vault.
        assert!(!core.lock().unwrap().retire(a_digest));
        assert_eq!(core.lock().unwrap().proof, Some((b_digest, false)));
        assert_eq!(vault.lock().unwrap().0, Some(b_digest));
        enter.send(()).unwrap();
        entry_seen.recv().unwrap();
        respond.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(core.lock().unwrap().calls, 1); // host-Admitted does not promise zero HTTP
        assert_eq!(core.lock().unwrap().retired, 1);
        assert_eq!(core.lock().unwrap().proof, None);
        assert_eq!(*vault.lock().unwrap(), (Some(b_digest), 0));
        assert!(!a.published());
    }

    #[test]
    fn fixed_adapter_reads_one_key_and_never_injects_credentials_or_cookies() {
        let source = expression("https://fixture.invalid/mount/#thread");
        assert!(source.contains("window!==window.top"));
        assert!(source.contains("location.href!=="));
        assert_eq!(source.matches("getItem(").count(), 1);
        assert!(source.contains("getItem(\"narrafork_token\")"));
        for forbidden in [
            "document.cookie",
            "setItem",
            "postMessage",
            "fetch(",
            "XMLHttpRequest",
            "sessionStorage",
        ] {
            assert!(!source.contains(forbidden));
        }
    }
}
