use super::*;
use connector_net::{AuthOutcome, MfaMethod, Password, SessionToken, VerificationCode};
use connector_sync::Identity;

type Code<T> = std::result::Result<T, i32>;
enum Proof {
    Password(String, Password),
    Mfa(MfaMethod, VerificationCode),
    Restore(SessionToken),
}
impl Core {
    pub(super) fn login_snapshot(&self, s: &Scope, st: &State, f: Facts) -> LoginSnapshot {
        let now = Instant::now();
        let login_state = if f.locked {
            LoginState::Locked
        } else if st.dead {
            LoginState::Disconnected
        } else if st.login_state == LoginState::Mismatch {
            LoginState::Mismatch
        } else if !f.online {
            LoginState::Offline
        } else if st.auth_busy {
            LoginState::Checking
        } else if st.auth_until.is_some_and(|t| t <= now)
            || st.challenge.as_ref().is_some_and(|(_, t)| *t <= now)
        {
            LoginState::Expired
        } else if self.policy_proof(s, st) {
            LoginState::Verified
        } else if st.challenge.is_some() {
            LoginState::Mfa
        } else if matches!(
            st.login_state,
            LoginState::SignedOut | LoginState::Expired | LoginState::Unavailable
        ) {
            st.login_state
        } else if matches!(st.probe, ProbePhase::Failed(_)) {
            LoginState::Unavailable
        } else if matches!(st.probe, ProbePhase::Running) {
            LoginState::Checking
        } else {
            LoginState::Unverified
        };
        LoginSnapshot {
            auth_epoch: s.epoch,
            login_state,
            verified_at: if matches!(login_state, LoginState::Locked | LoginState::Mismatch) {
                None
            } else {
                st.verified_at
            },
        }
    }
}
impl State {
    pub(super) fn proven(&self, s: &Scope, epoch: u64) -> bool {
        !self.dead
            && self.verified
            && s.epoch == epoch
            && self.auth_until.is_some_and(|t| t > Instant::now())
            && self
                .net
                .as_ref()
                .zip(self.bound.as_deref())
                .is_some_and(|(n, u)| n.is_verified_subject(u))
    }
}
fn text(bytes: &[u8], max: usize) -> Code<&str> {
    if bytes.is_empty() || bytes.len() > max {
        return Err(-1);
    }
    std::str::from_utf8(bytes).map_err(|_| -1)
}
fn finish(r: Code<i32>) -> i32 {
    r.unwrap_or_else(|e| e)
}

impl Services {
    fn expire(&self, s: &Arc<Scope>, st: &mut State, deadline: Instant, challenge: bool) {
        if let Some(task) = st.timer.take() {
            task.abort();
        }
        let generation = st.generation;
        let c = Arc::downgrade(&self.core);
        let weak = Arc::downgrade(s);
        let task = self.driver.handle.spawn(async move {
            tokio::time::sleep_until(deadline.into()).await;
            if let (Some(core), Some(s)) = (c.upgrade(), weak.upgrade()) {
                let mut st = lock(&s.state);
                if !st.dead
                    && st.generation == generation
                    && (if challenge {
                        st.challenge.as_ref().is_some_and(|(_, t)| *t == deadline)
                    } else {
                        st.auth_until == Some(deadline)
                    })
                {
                    core.stop(&s, &mut st, false, true);
                    // This is the local verification/challenge lease, not proof of remote token expiry.
                    st.login_state = LoginState::Expired;
                }
            }
        });
        st.timer = Some(task.abort_handle());
    }
    fn activate(&self, s: &Arc<Scope>, st: &mut State, net: &Server, subject: &str) -> Code<()> {
        let identity = Identity::new(&s.id, subject, s.epoch).map_err(|_| -7)?;
        let mut previous_feed = None;
        let resumed = if let Some(old) = st.private.take() {
            old.stop.send_replace(true);
            if old.reader.resume(net, &identity).is_ok() {
                previous_feed = Some(old.feed);
                Some(old.reader)
            } else {
                old.reader.cancel();
                None
            }
        } else {
            None
        };
        let reader = if let Some(reader) = resumed {
            reader
        } else {
            st.cache_mounted = false;
            let reader = Arc::new(Reader::new(identity));
            reader.bind_transport(net).map_err(|_| -2)?;
            reader
        };
        self.core.set_proof(s, st, true).map_err(|_| -2)?;
        let (stop, watch) = watch::channel(false);
        let _enter = self.driver.handle.enter();
        let feed = Arc::new(Feed::start(
            self.core.policy.clone(),
            s.id.clone(),
            s.epoch,
            subject.to_owned(),
            net.clone(),
            watch,
            previous_feed.as_deref(),
        ));
        reader.set_hint(feed.hint_handle());
        let viewing = Arc::downgrade(&reader);
        feed.set_viewing(Arc::new(move |target| {
            viewing
                .upgrade()
                .is_some_and(|reader| reader.is_viewing(target))
        }));
        reader.set_completed(feed.completed_handle());
        feed.set_owner_check(reader.owner_check());
        let weak = Arc::downgrade(&self.core);
        let scope = Arc::downgrade(s);
        let generation = st.generation;
        // A callback may fire during publication. Scheduling it avoids self-deadlock.
        let h = self.driver.handle.clone();
        let c = weak.clone();
        let w = scope.clone();
        feed.set_access_lost(Arc::new(move || {
            let (c, w) = (c.clone(), w.clone());
            h.spawn(async move { Core::freeze(&c, &w, generation) });
        }));
        // Reader releases its own lock before this callback. Invalidate the publication gate
        // synchronously, not on a later tick that could let a completed private page escape.
        reader.set_access_lost(Arc::new(move |object| match object {
            None => Core::freeze(&weak, &scope, generation),
            Some(id) => Core::deny_object(&weak, &scope, generation, id),
        }));
        let f = self.core.facts(&s.id).map_err(|_| -2)?;
        st.was_foreground = f.foreground;
        self.core
            .configure_reader(s, &reader, st.ws_opt_in, f)
            .map_err(|_| -3)?;
        let expires = Instant::now() + TOKEN_TTL;
        st.auth_until = Some(expires);
        st.verified = true;
        st.login_state = LoginState::Verified;
        st.verified_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|t| u64::try_from(t.as_millis()).ok())
            .filter(|t| *t > 0 && *t <= MAX_EPOCH);
        st.private = Some(BoundReader { reader, feed, stop });
        self.expire(s, st, expires, false);
        Ok(())
    }
    pub fn session_copy(&self, id: &str, epoch: u64, out: &mut [u8], consent: bool) -> i32 {
        out.fill(0);
        finish((|| {
            if !consent || out.len() != 16384 || !valid_id(id) {
                return Err(-1);
            }
            let s = self.core.scope(id).map_err(|_| -2)?;
            let st = lock(&s.state);
            if !self.core.facts(id).map_err(|_| -3)?.interactive()
                || epoch != s.epoch
                || !self.core.policy_proof(&s, &st)
            {
                return Err(-2);
            }
            st.net
                .as_ref()
                .ok_or(-2)?
                .with_verified_token(st.bound.as_deref().ok_or(-2)?, |b| {
                    if b.is_empty() || b.len() > out.len() {
                        return Err(-1);
                    }
                    out[..b.len()].copy_from_slice(b);
                    Ok(b.len() as i32)
                })
                .map_err(net_code)?
        })())
    }
    pub fn authenticate(
        &self,
        id: &str,
        epoch: u64,
        user: &[u8],
        pass: &[u8],
        consent: bool,
        bind: impl FnOnce(&str) -> Result<()>,
    ) -> i32 {
        finish((|| {
            if !consent {
                return Err(-1);
            }
            let proof = Proof::Password(
                text(user, 128)?.into(),
                Password::new(text(pass, 4096)?.into()).map_err(net_code)?,
            );
            self.authorize(id, epoch, proof, bind)
        })())
    }
    pub fn mfa(
        &self,
        id: &str,
        epoch: u64,
        method: u8,
        code: &[u8],
        consent: bool,
        bind: impl FnOnce(&str) -> Result<()>,
    ) -> i32 {
        finish((|| {
            if !consent {
                return Err(-1);
            }
            let method = match method {
                1 => MfaMethod::Totp,
                2 => MfaMethod::BackupCode,
                _ => return Err(-1),
            };
            let proof = Proof::Mfa(
                method,
                VerificationCode::new(text(code, 128)?.into()).map_err(net_code)?,
            );
            self.authorize(id, epoch, proof, bind)
        })())
    }
    pub fn restore(
        &self,
        id: &str,
        epoch: u64,
        token: &[u8],
        consent: bool,
        bind: impl FnOnce(&str) -> Result<()>,
    ) -> i32 {
        finish((|| {
            if !consent {
                return Err(-1);
            }
            self.authorize(
                id,
                epoch,
                Proof::Restore(SessionToken::new(text(token, 16384)?.into()).map_err(net_code)?),
                bind,
            )
        })())
    }
    // The foreground gate also protects password/MFA and session export.
    // Only a vault restoration can enter an OS-granted background window.
    fn can_restore(&self, s: &Scope, st: &State, background: bool) -> bool {
        if background {
            st.bound.as_deref().is_some_and(|user| {
                self.core
                    .policy
                    .lock()
                    .is_ok_and(|policy| policy.may_restore_background(&s.id, s.epoch, user))
            })
        } else {
            self.core
                .facts(&s.id)
                .is_ok_and(|facts| facts.interactive())
        }
    }
    fn authorize(
        &self,
        id: &str,
        epoch: u64,
        proof: Proof,
        bind: impl FnOnce(&str) -> Result<()>,
    ) -> Code<i32> {
        if !valid_id(id) || !epoch_ok(epoch) {
            return Err(-1);
        }
        let s = self.core.scope(id).map_err(|_| -2)?;
        let background = !self.core.facts(id).map_err(|_| -3)?.foreground;
        if background && !matches!(proof, Proof::Restore(_)) {
            return Err(-2);
        }
        let (net, challenge, generation) = {
            let mut st = lock(&s.state);
            if s.epoch != epoch || st.dead || !self.can_restore(&s, &st, background) {
                return Err(-2);
            }
            if st.auth_busy {
                return Err(-6);
            }
            if st.verified {
                if !matches!(proof, Proof::Restore(_)) {
                    return Err(-6);
                }
                self.core.stop(&s, &mut st, false, true);
            }
            let challenge = if matches!(proof, Proof::Mfa(..)) {
                let Some((h, expires)) = st.challenge.take() else {
                    return Err(-2);
                };
                if Instant::now() >= expires {
                    self.core.stop(&s, &mut st, false, true);
                    st.login_state = LoginState::Expired;
                    return Err(-2);
                }
                Some(h)
            } else {
                if st.challenge.is_some() {
                    self.core.stop(&s, &mut st, false, true);
                }
                None
            };
            let net = match self.core.transport(&s, &mut st) {
                Ok(net) => net,
                Err(e) => {
                    self.core.stop(&s, &mut st, false, true);
                    st.login_state = LoginState::Unavailable;
                    return Err(net_code(e));
                }
            };
            st.auth_busy = true;
            st.login_state = LoginState::Checking;
            (net, challenge, st.generation)
        };
        let n = net.clone();
        let reply = self.driver.run(async move {
            n.probe().await?;
            match proof {
                Proof::Password(user, p) => n.login(&user, p).await,
                Proof::Restore(t) => n.restore(t).await.map(AuthOutcome::Verified),
                Proof::Mfa(method, code) => n
                    .verify_mfa(challenge.ok_or(NetError::Cancelled)?, method, code)
                    .await
                    .map(AuthOutcome::Verified),
            }
        });
        let mut st = lock(&s.state);
        if st.generation != generation || st.dead {
            return Err(-2);
        }
        st.auth_busy = false;
        if !self.can_restore(&s, &st, background) {
            self.core.stop(&s, &mut st, false, true);
            return Err(-2);
        }
        let outcome = match reply {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                self.core.stop(&s, &mut st, false, true);
                st.login_state = match &e {
                    NetError::AccountMismatch => LoginState::Mismatch,
                    NetError::Unauthorized(_) => LoginState::SignedOut,
                    NetError::Cancelled
                    | NetError::NotVerified
                    | NetError::InvalidInput
                    | NetError::PolicyDenied => LoginState::Unverified,
                    _ => LoginState::Unavailable,
                };
                return Err(net_code(e));
            }
            Err(e) => {
                self.core.stop(&s, &mut st, false, true);
                st.login_state = LoginState::Unavailable;
                return Err(e);
            }
        };
        st.probe = ProbePhase::Confirmed;
        match outcome {
            AuthOutcome::Verified(v) => {
                if st.bound.as_deref().is_some_and(|u| u != v.subject()) {
                    self.core.stop(&s, &mut st, false, true);
                    st.login_state = LoginState::Mismatch;
                    return Err(-7);
                }
                // The binder is an epoch-checked local registry transaction, never a network callback.
                if let Err(e) = bind(v.subject()) {
                    self.core.stop(&s, &mut st, false, true);
                    st.login_state = if e == "identityChanged" {
                        LoginState::Mismatch
                    } else {
                        LoginState::Unverified
                    };
                    return Err(if e == "identityChanged" { -7 } else { -2 });
                }
                st.bound = Some(v.subject().to_owned());
                if let Err(e) = self.activate(&s, &mut st, &net, v.subject()) {
                    self.core.stop(&s, &mut st, false, true);
                    st.login_state = LoginState::Unavailable;
                    return Err(e);
                }
                Ok(0)
            }
            AuthOutcome::Mfa(ch) => {
                let expires = Instant::now() + MFA_TTL;
                st.login_state = LoginState::Mfa;
                st.challenge = Some((ch, expires));
                self.expire(&s, &mut st, expires, true);
                Ok(1)
            }
            AuthOutcome::OpenSite => Ok(2),
        }
    }
}
