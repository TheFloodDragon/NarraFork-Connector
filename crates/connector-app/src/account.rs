//! Credential provenance and one-use startup permission. No passwords or tokens are stored here.
//! The native vault owns secret storage; a historical source or saved-pair receipt is not proof.
use crate::{lock, number, registry::valid_id, text, Engine, Result, Server};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const MAX_ID: u64 = (1 << 53) - 1;
const GRANT_TTL: Duration = Duration::from_secs(120);
pub(crate) const PASSWORD_SOURCE: &str = "nativePassword";
pub(crate) const SAVED_PASSWORD_SOURCE: &str = "savedPassword";
pub(crate) const SESSION_SOURCE: &str = "savedSession";
pub(crate) const WEB_SOURCE: &str = "webViewSession";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    SessionReady,
    SessionRunning,
    PasswordReady,
    PasswordRunning,
}
impl Phase {
    fn running(self) -> bool {
        matches!(self, Self::SessionRunning | Self::PasswordRunning)
    }
}
struct Grant {
    id: u64,
    phase: Phase,
    until: Instant,
}
struct Startup {
    epoch: u64,
    profile: String,
    mount: String,
    attempted: bool,
    grant: Option<Grant>,
}
impl Startup {
    fn matches(&self, server: &Server) -> bool {
        self.epoch == server.auth_epoch
            && self.profile == server.profile
            && self.mount == server.url
            && server.cleanup.is_none()
    }
}
struct PendingMfa {
    epoch: u64,
    source: &'static str,
    fence: u64,
    until: Instant,
    used: bool,
}

pub(crate) struct Runtime {
    next: u64,
    closed: bool,
    startup: BTreeMap<String, Startup>,
    mfa: BTreeMap<String, PendingMfa>,
    fences: BTreeMap<String, u64>,
    background_restore: BTreeSet<String>,
}
impl Runtime {
    /// Snapshot once before restoring selections. Saving credentials later does not create
    /// another startup, nor does switching an explicitly disabled preference back on.
    pub(crate) fn new(rows: &[Server]) -> Self {
        let startup = rows
            .iter()
            .filter(|s| {
                s.cleanup.is_none()
                    && s.credentials_saved
                    && s.startup_auto_login
                    && s.saved_credentials_source.as_deref() == Some(PASSWORD_SOURCE)
                    && s.user_id.is_some()
            })
            .map(|s| {
                (
                    s.id.clone(),
                    Startup {
                        epoch: s.auth_epoch,
                        profile: s.profile.clone(),
                        mount: s.url.clone(),
                        attempted: false,
                        grant: None,
                    },
                )
            })
            .collect();
        Self {
            next: 0,
            closed: false,
            startup,
            mfa: BTreeMap::new(),
            fences: BTreeMap::new(),
            background_restore: BTreeSet::new(),
        }
    }
    fn bump(&mut self, id: &str) -> u64 {
        let fence = self.fences.entry(id.into()).or_default();
        if let Some(next) = fence.checked_add(1).filter(|n| *n <= MAX_ID) {
            *fence = next;
        } else {
            self.closed = true;
        }
        *fence
    }
    fn current(&self, id: &str, fence: u64) -> bool {
        !self.closed && self.fences.get(id) == Some(&fence)
    }
    fn eligible(&self, s: &Server) -> bool {
        !self.closed
            && s.credentials_saved
            && s.startup_auto_login
            && self
                .startup
                .get(&s.id)
                .is_some_and(|v| v.matches(s) && !v.attempted)
    }
    fn attempted(&self, id: &str) -> bool {
        self.startup.get(id).is_some_and(|v| v.attempted)
    }
    fn issue(&mut self, s: &Server) -> Result<u64> {
        if !self.eligible(s) {
            return Err("startupNotEligible".into());
        }
        let id = self
            .next
            .checked_add(1)
            .filter(|v| *v <= MAX_ID)
            .ok_or("startupExhausted")?;
        let slot = self.startup.get_mut(&s.id).ok_or("startupNotEligible")?;
        slot.attempted = true;
        slot.grant = Some(Grant {
            id,
            phase: Phase::SessionReady,
            until: Instant::now() + GRANT_TTL,
        });
        self.next = id;
        Ok(id)
    }
    fn permits(&self, s: &Server, id: u64, phase: Phase) -> bool {
        !self.closed
            && s.credentials_saved
            && s.startup_auto_login
            && self.startup.get(&s.id).is_some_and(|slot| {
                slot.matches(s)
                    && slot
                        .grant
                        .as_ref()
                        .is_some_and(|g| g.id == id && g.phase == phase && g.until > Instant::now())
            })
    }
    fn transition(&mut self, s: &Server, id: u64, from: Phase, to: Option<Phase>) -> Result<()> {
        if !self.permits(s, id, from) {
            return Err("staleStartup".into());
        }
        let slot = self.startup.get_mut(&s.id).ok_or("staleStartup")?;
        if let Some(next) = to {
            slot.grant.as_mut().ok_or("staleStartup")?.phase = next;
        } else {
            slot.grant = None;
        }
        Ok(())
    }
    /// Retire a startup without turning an unrelated explicit MFA challenge into one.
    fn stop_startup(&mut self, id: &str) -> bool {
        let mut running = false;
        if let Some(slot) = self.startup.get_mut(id) {
            slot.attempted = true;
            running = slot.grant.take().is_some_and(|g| g.phase.running());
        }
        if self
            .mfa
            .get(id)
            .is_some_and(|p| p.source == SAVED_PASSWORD_SOURCE)
        {
            self.mfa.remove(id);
            running = true;
        }
        if running {
            self.bump(id);
        }
        running
    }
    fn retire(&mut self, id: &str) -> bool {
        let running = self.stop_startup(id);
        self.bump(id);
        self.background_restore.remove(id);
        self.mfa.remove(id).is_some() || running
    }
    /// Losing interactive facts burns issued grants, not a startup that has not begun yet.
    fn suspend(&mut self, keep_background_restore: bool) -> Vec<(String, u64)> {
        for id in self.fences.keys().cloned().collect::<Vec<_>>() {
            if !keep_background_restore || !self.background_restore.contains(&id) {
                self.bump(&id);
            }
        }
        if !keep_background_restore {
            self.background_restore.clear();
        }
        let mut running = Vec::new();
        for (id, slot) in &mut self.startup {
            if slot.grant.take().is_some_and(|g| g.phase.running()) {
                running.push((id.clone(), slot.epoch));
            }
        }
        for (id, pending) in std::mem::take(&mut self.mfa) {
            if !running.iter().any(|(existing, _)| existing == &id) {
                running.push((id, pending.epoch));
            }
        }
        running
    }
}

fn scope(id: &str, epoch: u64) -> bool {
    valid_id(id) && (1..=MAX_ID).contains(&epoch)
}
fn inputs(value: &[u8], max: usize) -> bool {
    !value.is_empty() && value.len() <= max && std::str::from_utf8(value).is_ok()
}
fn error_code(error: String) -> i32 {
    match error.as_str() {
        "invalidRequest" | "invalidServerId" | "invalidEpoch" => -1,
        "stateUnavailable" | "registryUnavailable" => -3,
        _ => -2,
    }
}
fn fields(request: &Value, keys: &[&str]) -> Result<()> {
    if request
        .as_object()
        .is_some_and(|r| r.len() == keys.len() && keys.iter().all(|k| r.contains_key(*k)))
    {
        Ok(())
    } else {
        Err("invalidRequestFields".into())
    }
}

impl Engine {
    fn account_interactive(&self) -> Result<bool> {
        let (foreground, locked, online) = lock(&self.policy)?.device_state();
        Ok(foreground && !locked && online)
    }
    fn account_view(&self, server: &Server) -> Result<Value> {
        let interactive = self.account_interactive()?;
        let runtime = lock(&self.accounts)?;
        Ok(json!({
            "serverId": server.id, "authEpoch": server.auth_epoch, "profile": server.profile,
            "credentialSource": server.credential_source,
            "savedCredentialsSource": server.saved_credentials_source,
            "credentialsSaved": server.credentials_saved,
            "startupAutoLogin": server.startup_auto_login,
            "startupEligible": interactive && runtime.eligible(server),
            "startupAttempted": runtime.attempted(&server.id),
            "webEnabled": server.web_enabled, "nativeEnabled": server.native_enabled,
            "webSessionAuthorized": server.web_session_authorized,
        }))
    }
    pub(crate) fn account_request(&self, request: &Value) -> Result<Value> {
        let op = text(request, "op")?;
        fields(
            request,
            if op == "account.get" {
                &["op", "serverId"]
            } else {
                &["op", "serverId", "authEpoch", "startupAutoLogin"]
            },
        )?;
        let id = text(request, "serverId")?;
        let _gate = lock(&self.mutations)?;
        let server = if op == "account.get" {
            self.server(id)?
        } else if op == "account.configure" {
            let epoch = number(request, "authEpoch")?;
            let enabled = request["startupAutoLogin"]
                .as_bool()
                .ok_or("invalidRequest")?;
            let (server, cancel) = {
                // The same ordering is used by the /me binder, so a disabled preference
                // cannot be raced by a stale successful startup response.
                let mut runtime = lock(&self.accounts)?;
                let server = lock(&self.registry)?.set_startup_auto_login(id, epoch, enabled)?;
                let cancel = !enabled && runtime.stop_startup(id);
                (server, cancel)
            };
            if cancel {
                let _ = self.services.cancel_auth(id, epoch);
            }
            server
        } else {
            return Err("unknownOperation".into());
        };
        self.account_view(&server)
    }
    pub(crate) fn account_native(&self, request: &Value) -> Result<Value> {
        if text(request, "op")? != "account.startup" {
            return Err("unknownOperation".into());
        }
        fields(request, &["op", "serverId", "authEpoch"])?;
        let id = text(request, "serverId")?;
        let epoch = number(request, "authEpoch")?;
        if !scope(id, epoch) {
            return Err("invalidRequest".into());
        }
        let _gate = lock(&self.mutations)?;
        if self.closed.load(Ordering::Acquire) || !self.account_interactive()? {
            return Err("startupNotInteractive".into());
        }
        let server = self.server(id)?;
        if server.auth_epoch != epoch || server.cleanup.is_some() {
            return Err("staleIdentity".into());
        }
        let attempt = lock(&self.accounts)?.issue(&server)?;
        // Startup login is distinct from restoring the previous selection or preloading a page.
        // Selection creates no background/notification/cache consent and no authority.
        let selected = (|| {
            lock(&self.registry)?.select(id, true)?;
            self.service_selected(id)?;
            let panes = lock(&self.policy)?.visible_panes(id);
            let r = json!({"op":"device.scope","serverId":id,"selected":true,"visiblePanes":panes});
            self.services.apply_scope(&r)?;
            self.service_reconcile(&r)
        })();
        if let Err(error) = selected {
            lock(&self.accounts)?.stop_startup(id);
            return Err(error);
        }
        Ok(json!({"attempt":attempt,"action":"restoreSession"}))
    }
    /// Trusted native receipt after an atomic vault write/delete. No secret is serialized.
    pub fn credentials_saved(
        &self,
        id: &str,
        epoch: u64,
        has_username: bool,
        has_password: bool,
        consent: bool,
    ) -> i32 {
        if !consent {
            return -4;
        }
        if !scope(id, epoch) || has_username != has_password {
            return -1;
        }
        (|| -> Result<i32> {
            let _gate = lock(&self.mutations)?;
            if self.closed.load(Ordering::Acquire) {
                return Err("closed".into());
            }
            let receipt_fence = if has_username {
                let fence = self.auth_fence(id, epoch);
                if fence == 0
                    || !self.account_interactive()?
                    || !self.services.is_verified(id, epoch)
                {
                    return Err("notVerified".into());
                }
                Some(fence)
            } else {
                None
            };
            let cancel = {
                let mut runtime = lock(&self.accounts)?;
                if receipt_fence.is_some_and(|fence| !runtime.current(id, fence)) {
                    return Err("staleIdentity".into());
                }
                lock(&self.registry)?.set_credentials_saved(id, epoch, has_username)?;
                !has_username && runtime.retire(id)
            };
            if cancel {
                let _ = self.services.cancel_auth(id, epoch);
            }
            Ok(0)
        })()
        .unwrap_or_else(error_code)
    }
    pub(crate) fn bind_credential_source(
        &self,
        id: &str,
        epoch: u64,
        fence: u64,
        subject: &str,
        source: &str,
    ) -> Result<()> {
        let runtime = lock(&self.accounts)?;
        if self.closed.load(Ordering::Acquire) || !runtime.current(id, fence) {
            return Err("staleIdentity".into());
        }
        lock(&self.registry)?
            .bind_source(id, epoch, subject, Some(source))
            .map(|_| ())
    }
    /// Capture before queueing a native operation. This is an invalidation generation,
    /// not a credential, consent, or network authority; it never starts an authentication.
    pub fn auth_fence(&self, id: &str, epoch: u64) -> u64 {
        if self.secret_scope(id, epoch).is_err() {
            return 0;
        }
        match lock(&self.accounts) {
            Ok(mut runtime) if !runtime.closed => {
                if let Some(fence) = runtime.fences.get(id) {
                    *fence
                } else {
                    runtime.bump(id)
                }
            }
            _ => 0,
        }
    }
    /// An explicit login/candidate supersedes automatic login, never the other way round.
    pub(crate) fn account_manual_login(
        &self,
        id: &str,
        epoch: u64,
        background_restore: bool,
    ) -> Result<u64> {
        self.account_manual_login_at(id, epoch, background_restore, None)
    }
    pub(crate) fn account_manual_login_at(
        &self,
        id: &str,
        epoch: u64,
        background_restore: bool,
        expected: Option<u64>,
    ) -> Result<u64> {
        let is_background = background_restore && !lock(&self.policy)?.device_state().0;
        let (cancel, fence) = {
            let mut runtime = lock(&self.accounts)?;
            if runtime.closed || expected.is_some_and(|fence| !runtime.current(id, fence)) {
                return Err("staleIdentity".into());
            }
            let cancel = if is_background {
                // An OS-window restore (including an ineligible one) must not consume
                // the foreground startup that has not yet been issued.
                runtime.bump(id);
                runtime.mfa.remove(id).is_some()
            } else {
                runtime.retire(id)
            };
            if background_restore {
                runtime.background_restore.insert(id.into());
            }
            (cancel, *runtime.fences.get(id).ok_or("stateUnavailable")?)
        };
        if cancel {
            let _ = self.services.cancel_auth(id, epoch);
        }
        Ok(fence)
    }
    pub(crate) fn account_auth_result(
        &self,
        id: &str,
        epoch: u64,
        fence: u64,
        source: &'static str,
        rc: i32,
    ) -> i32 {
        if self.secret_scope(id, epoch).is_err() {
            return -2;
        }
        match lock(&self.accounts) {
            Ok(mut runtime) if runtime.current(id, fence) => {
                if rc == 1 {
                    if self.account_interactive() != Ok(true) {
                        return -2;
                    }
                    runtime.mfa.insert(
                        id.into(),
                        PendingMfa {
                            epoch,
                            source,
                            fence,
                            until: Instant::now() + GRANT_TTL,
                            used: false,
                        },
                    );
                } else if runtime
                    .mfa
                    .get(id)
                    .is_some_and(|pending| pending.fence == fence)
                {
                    runtime.mfa.remove(id);
                }
                rc
            }
            Ok(_) => -2,
            Err(_) => -3,
        }
    }
    pub(crate) fn account_mfa_source(&self, id: &str, epoch: u64) -> Result<(&'static str, u64)> {
        let mut runtime = lock(&self.accounts)?;
        let (source, fence) = runtime
            .mfa
            .get(id)
            .filter(|pending| {
                !pending.used
                    && pending.epoch == epoch
                    && pending.until > Instant::now()
                    && runtime.current(id, pending.fence)
            })
            .map(|pending| (pending.source, pending.fence))
            .ok_or("staleIdentity")?;
        // Keep the provenance until completion so disabling startup can revoke an in-flight MFA.
        runtime.mfa.get_mut(id).ok_or("staleIdentity")?.used = true;
        Ok((source, fence))
    }
    /// Purely narrowing native operation for document/MFA cancellation. It never forgets a binding.
    pub fn cancel_auth(&self, id: &str, epoch: u64) -> i32 {
        if let Err(rc) = self.secret_scope(id, epoch) {
            return rc;
        }
        if let Err(error) = self.account_retire(id) {
            return error_code(error);
        }
        self.services
            .cancel_auth(id, epoch)
            .map(|_| 0)
            .unwrap_or_else(error_code)
    }
    /// Pure native, exact-operation narrowing, accepting the original input across renewal.
    /// A stale document never cancels a later password/MFA proof or an unrelated restored
    /// operation. Digests are never put in JSON.
    pub fn retire_web_session(&self, id: &str, epoch: u64, digest: &[u8]) -> i32 {
        if !scope(id, epoch) || digest.len() != 32 {
            return -1;
        }
        if self.closed.load(Ordering::Acquire) {
            return -2;
        }
        let server = match self.server(id) {
            Ok(server) => server,
            Err(error) if error == "unknownServer" => return 0,
            Err(error) => return error_code(error),
        };
        if server.auth_epoch != epoch || !server.selected || server.cleanup.is_some() {
            return 0;
        }
        self.services.retire_web_session(id, epoch, digest, || {
            // Services holds this server's Scope lock. Keep the existing binder lock order;
            // do not take mutations or call back into Services while narrowing the account.
            let mut runtime = lock(&self.accounts)?;
            let current = lock(&self.registry)?.get(id)?;
            if self.closed.load(Ordering::Acquire)
                || runtime.closed
                || current.auth_epoch != epoch
                || !current.selected
                || current.cleanup.is_some()
            {
                return Ok(false);
            }
            runtime.retire(id);
            Ok(true)
        })
    }
    pub(crate) fn account_retire(&self, id: &str) -> Result<()> {
        lock(&self.accounts)?.retire(id);
        Ok(())
    }
    pub(crate) fn account_reconcile(&self) -> Result<()> {
        let (foreground, locked, online) = lock(&self.policy)?.device_state();
        if foreground && !locked && online {
            return Ok(());
        }
        // Only the pre-existing explicit OS-granted session restoration may survive
        // foreground loss; Services still applies its unchanged per-server background policy.
        let pending = lock(&self.accounts)?.suspend(!locked && online);
        for (id, epoch) in pending {
            let _ = self.services.cancel_auth(&id, epoch);
        }
        Ok(())
    }
    pub(crate) fn account_shutdown(&self) {
        if let Ok(mut runtime) = self.accounts.lock() {
            runtime.closed = true;
            runtime.suspend(false);
        }
    }
    fn startup_begin(&self, id: &str, epoch: u64, attempt: u64, password: bool) -> Result<Phase> {
        if !scope(id, epoch) || !(1..=MAX_ID).contains(&attempt) {
            return Err("invalidRequest".into());
        }
        let _gate = lock(&self.mutations)?;
        if self.closed.load(Ordering::Acquire) || !self.account_interactive()? {
            return Err("staleStartup".into());
        }
        let mut runtime = lock(&self.accounts)?;
        let server = self.server(id)?;
        if server.auth_epoch != epoch || !server.selected || server.cleanup.is_some() {
            return Err("staleIdentity".into());
        }
        let (from, to) = if password {
            (Phase::PasswordReady, Phase::PasswordRunning)
        } else {
            (Phase::SessionReady, Phase::SessionRunning)
        };
        runtime.transition(&server, attempt, from, Some(to))?;
        runtime.bump(id);
        lock(&self.registry)?.reserve(id, epoch, "native")?;
        Ok(to)
    }
    fn bind_startup(
        &self,
        id: &str,
        epoch: u64,
        attempt: u64,
        phase: Phase,
        subject: &str,
        source: &str,
    ) -> Result<()> {
        let runtime = lock(&self.accounts)?;
        if self.closed.load(Ordering::Acquire) || !self.account_interactive()? {
            return Err("staleStartup".into());
        }
        let mut registry = lock(&self.registry)?;
        let server = registry.get(id)?;
        if server.auth_epoch != epoch || !runtime.permits(&server, attempt, phase) {
            return Err("staleStartup".into());
        }
        registry
            .bind_source(id, epoch, subject, Some(source))
            .map(|_| ())
    }
    fn startup_finish(&self, id: &str, epoch: u64, attempt: u64, phase: Phase, rc: i32) -> i32 {
        let finish = (|| -> Result<()> {
            let mut runtime = lock(&self.accounts)?;
            let server = self.server(id)?;
            if self.closed.load(Ordering::Acquire)
                || server.auth_epoch != epoch
                || !server.selected
                || !self.account_interactive()?
            {
                runtime.stop_startup(id);
                return Err("staleStartup".into());
            }
            let next = (rc == 3 && phase == Phase::SessionRunning).then_some(Phase::PasswordReady);
            runtime.transition(&server, attempt, phase, next)?;
            if rc == 1 && phase == Phase::PasswordRunning {
                let fence = *runtime.fences.get(id).ok_or("staleStartup")?;
                runtime.mfa.insert(
                    id.into(),
                    PendingMfa {
                        epoch,
                        source: SAVED_PASSWORD_SOURCE,
                        fence,
                        until: Instant::now() + GRANT_TTL,
                        used: false,
                    },
                );
            }
            Ok(())
        })();
        if let Err(error) = finish {
            return error_code(error);
        }
        rc
    }
    /// A zero-length session is a trusted statement that the vault has no session, not a read failure.
    /// Only result 3 permits one password attempt. All other failures are terminal for this startup.
    pub fn startup_restore(&self, id: &str, epoch: u64, attempt: u64, token: &[u8]) -> i32 {
        let phase = match self.startup_begin(id, epoch, attempt, false) {
            Ok(phase) => phase,
            Err(e) => return error_code(e),
        };
        let rc = if token.is_empty() {
            3
        } else {
            self.services
                .startup_restore(id, epoch, token, true, |subject| {
                    self.bind_startup(id, epoch, attempt, phase, subject, SESSION_SOURCE)
                })
        };
        self.startup_finish(id, epoch, attempt, phase, rc)
    }
    /// The core grant is consumed before examining saved secrets; it is not replenished on errors.
    pub fn startup_authenticate(
        &self,
        id: &str,
        epoch: u64,
        attempt: u64,
        user: &[u8],
        pass: &[u8],
    ) -> i32 {
        let phase = match self.startup_begin(id, epoch, attempt, true) {
            Ok(phase) => phase,
            Err(e) => return error_code(e),
        };
        let rc = if !inputs(user, 128) || !inputs(pass, 4096) {
            -1
        } else {
            self.services
                .authenticate(id, epoch, user, pass, true, |subject| {
                    self.bind_startup(id, epoch, attempt, phase, subject, SAVED_PASSWORD_SOURCE)
                })
        };
        self.startup_finish(id, epoch, attempt, phase, rc)
    }
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;
