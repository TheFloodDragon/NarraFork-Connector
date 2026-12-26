use super::*;
use connector_net::ResourceId;
use connector_sync::{store::Limits, Identity};

fn field<'a>(r: &'a Value, k: &str) -> Result<&'a str> {
    r[k].as_str().ok_or_else(|| "invalidRequest".into())
}
fn server_id(r: &Value) -> Result<&str> {
    field(r, "serverId").and_then(|id| {
        if valid_id(id) {
            Ok(id)
        } else {
            Err("invalidServerId".into())
        }
    })
}
fn keys(r: &Value, allowed: &[&str]) -> Result<()> {
    if r.as_object()
        .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
    {
        Ok(())
    } else {
        Err("invalidRequestFields".into())
    }
}
fn hidden(status: &str) -> Value {
    json!({"status":status,"rows":[],"confirmedAt":null,"expiresAt":null,"beforeSeq":null,"anchorLost":false,"gap":true,"readOnly":true,"onlineShares":[]})
}
impl Core {
    pub(super) fn policy_proof(&self, s: &Scope, st: &State) -> bool {
        st.proven(s, s.epoch)
            && st.bound.as_deref().is_some_and(|u| {
                self.policy
                    .lock()
                    .is_ok_and(|p| p.verified_scope(&s.id, s.epoch, u))
            })
    }
    fn retained_binding(&self, s: &Scope, st: &State) -> bool {
        st.bound.as_deref().is_some_and(|subject| {
            self.policy
                .lock()
                .is_ok_and(|p| p.retained_scope_binding(&s.id, s.epoch, subject))
        })
    }
    fn settings(&self, id: &str) -> Result<Value> {
        let mut p = self.policy.lock().map_err(policy_err)?;
        let v = p.dispatch(&json!({"op":"policy.get","scope":"server","serverId":id}))?;
        Ok(v["settings"].clone())
    }
    pub(super) fn configure_reader(
        &self,
        s: &Scope,
        reader: &Arc<Reader>,
        ws: bool,
        f: Facts,
    ) -> Result<()> {
        let v = self.settings(&s.id)?;
        let hot = v["hotLimit"]["value"].as_u64().unwrap_or(0).min(50) as usize;
        let total = v["activityLimit"]["value"].as_u64().unwrap_or(0).min(99) as usize;
        reader.set_budget(hot, total.max(hot))?;
        let work = f.reader_foreground || f.messages;
        let follow = reader::Follow {
            active: work && v["autoFollowActive"]["value"] == true,
            unread: work && v["autoFollowUnread"]["value"] == true,
            // Status consent grants metadata scans only, never a document or a socket.
            notify_done: v["notifyDone"]["value"] == true
                && self
                    .policy
                    .lock()
                    .map_err(policy_err)?
                    .allowed(&s.id, "status"),
        };
        let _runtime = self.handle.enter();
        reader.configure_work(follow, ws && work);
        Ok(())
    }
    pub(super) fn deny_object(
        weak: &Weak<Self>,
        scope: &Weak<Scope>,
        generation: u64,
        target: &str,
    ) {
        if let (Some(c), Some(s)) = (weak.upgrade(), scope.upgrade()) {
            let mut st = lock(&s.state);
            if st.generation == generation && !st.dead {
                st.view_generation = st.view_generation.saturating_add(1);
                if let Some(b) = &st.private {
                    b.feed.deny_target(target);
                }
            }
            drop(c);
        }
    }
    fn limits(&self, id: &str) -> Result<Limits> {
        let v = self.settings(id)?;
        let n = |k: &str| v[k]["value"].as_u64().unwrap_or(0);
        Ok(Limits {
            per_identity_bytes: if v["cacheMessages"]["value"] == true {
                n("messageBudgetMiB") * 1_048_576
            } else {
                0
            },
            global_bytes: n("privateBudgetMiB") * 1_048_576,
            retention_secs: n("retentionDays") * 86400,
            lease_secs: n("offlineLeaseMinutes") * 60,
        })
    }
}
impl Services {
    pub fn native(&self, r: &Value) -> Result<Value> {
        let id = server_id(r)?;
        let op = field(r, "op")?;
        let epoch = r["authEpoch"]
            .as_u64()
            .filter(|n| epoch_ok(*n))
            .ok_or("invalidEpoch")?;
        match op {
            "service.actions" => keys(r, &["op", "serverId", "authEpoch"])?,
            "service.notice" | "service.decide" => {
                keys(r, &["op", "serverId", "authEpoch", "actionId"])?
            }
            "service.decision" => keys(r, &["op", "serverId", "authEpoch", "actionId", "verb"])?,
            "service.streaming" => keys(r, &["op", "serverId", "authEpoch", "allow"])?,
            _ => return Err("unsupportedNativeOperation".into()),
        }
        let s = self.core.scope(id)?;
        let mut st = lock(&s.state);
        let f = self.core.facts(id)?;
        if s.epoch != epoch {
            return Err("notVerified".into());
        }
        if op == "service.actions" {
            let Some(private) = &st.private else {
                return Ok(json!({"actionIds":[],"notifications":[],"withdrawnActionIds":[]}));
            };
            let feed = &private.feed;
            let notices = if self.core.policy_proof(&s, &st) && !f.locked && f.online {
                feed.system_notifications()
            } else {
                feed.suppress_notifications();
                vec![]
            };
            return Ok(
                json!({"actionIds":notices.iter().map(|n| &n.action_id).collect::<Vec<_>>(),
                "notifications":notices,"withdrawnActionIds":feed.withdrawn_actions()}),
            );
        }
        if s.epoch != epoch || !self.core.policy_proof(&s, &st) || f.locked || !f.online {
            return Err("notVerified".into());
        }
        if op == "service.decide" {
            let aid = field(r, "actionId")?.to_owned();
            if !valid_id(&aid) {
                return Err("invalidActionId".into());
            }
            let feed = st.private.as_ref().ok_or("notVerified")?.feed.clone();
            let generation = st.generation;
            drop(st);
            let response = self
                .driver
                .run(async move { feed.conditional_decide(&aid).await })
                .unwrap_or_else(|_| json!({"status":"unknown"}));
            let st = lock(&s.state);
            if st.generation != generation || !self.core.policy_proof(&s, &st) {
                return Ok(json!({"status":"unknown"}));
            }
            return Ok(response);
        }
        if matches!(op, "service.notice" | "service.decision") {
            let decision = if op == "service.decision" {
                Some(match field(r, "verb")? {
                    "approve" => connector_net::PermissionDecision::Approve,
                    "deny" => connector_net::PermissionDecision::Deny,
                    _ => return Err("invalidVerb".into()),
                })
            } else {
                None
            };
            let fallback = || {
                if decision.is_some() {
                    json!({"status":"unavailable","fallback":"inbox","retry":false})
                } else {
                    json!({"status":"unavailable","fallback":"inbox"})
                }
            };
            let aid = field(r, "actionId")?;
            if !valid_id(aid) {
                return Err("invalidActionId".into());
            }
            if !f.foreground {
                return Ok(fallback());
            }
            let feed = st.private.as_ref().ok_or("notVerified")?.feed.clone();
            let generation = st.generation;
            drop(st);
            let aid = aid.to_owned();
            let response = self
                .driver
                .run(async move {
                    match decision {
                        Some(verb) => feed.decide(&aid, verb).await,
                        None => feed.activate(&aid).await,
                    }
                })
                .unwrap_or_else(|_| fallback());
            let st = lock(&s.state);
            if st.generation != generation
                || !self.core.policy_proof(&s, &st)
                || !self.core.facts(id)?.interactive()
            {
                return Ok(fallback());
            }
            if decision.is_some() {
                return Ok(match response["status"].as_str() {
                    Some("success") => json!({"status":"success","retry":false}),
                    Some("unknown") => json!({"status":"unknown","fallback":"inbox","retry":false}),
                    _ => fallback(),
                });
            }
            if response["status"] == "open"
                && response["targetKind"] == "outline"
                && ["targetId", "spaceId", "pendingId"].iter().all(|key| {
                    response[*key]
                        .as_str()
                        .is_some_and(|id| ResourceId::parse(id).is_ok())
                })
            {
                return Ok(
                    json!({"status":"open","targetKind":"outline","targetId":response["targetId"],
                    "spaceId":response["spaceId"],"pendingId":response["pendingId"]}),
                );
            }
            if response["status"] == "open"
                && matches!(response["targetKind"].as_str(), Some("narrator" | "room"))
                && response["targetId"]
                    .as_str()
                    .is_some_and(|v| ResourceId::parse(v).is_ok())
            {
                return Ok(
                    json!({"status":"open","targetKind":response["targetKind"],"targetId":response["targetId"]}),
                );
            }
            return Ok(fallback());
        }
        let allow = r["allow"].as_bool().ok_or("invalidRequest")?;
        if allow && !f.interactive() {
            return Err("foregroundConsentRequired".into());
        }
        st.ws_opt_in = allow;
        self.core.configure_reader(
            &s,
            &st.private.as_ref().ok_or("notVerified")?.reader,
            allow,
            f,
        )?;
        Ok(json!({"allowed":allow,"requiresAuthorizedTail":true}))
    }
    fn scope_fields(&self, r: &Value, s: Option<(&Scope, &State)>) -> Result<Value> {
        keys(
            r,
            &[
                "op",
                "serverId",
                "selected",
                "visiblePanes",
                "authEpoch",
                "userId",
                "verified",
            ],
        )?;
        if field(r, "op")? != "device.scope" {
            return Err("invalidRequest".into());
        }
        let id = server_id(r)?;
        let selected = r["selected"].as_bool().ok_or("invalidSelection")?;
        let visible = r["visiblePanes"]
            .as_u64()
            .filter(|n| *n <= 64 && (selected || *n == 0))
            .ok_or("invalidPaneCount")?;
        let mut out = json!({"op":"device.scope","serverId":id,"selected":selected,"visiblePanes":visible,"verified":false});
        if selected {
            let (s, st) = s.ok_or("notSelected")?;
            if st.dead {
                return Err("notSelected".into());
            }
            let f = self.core.facts(id)?;
            if let Some(u) = &st.bound {
                out["userId"] = json!(u);
                out["authEpoch"] = json!(s.epoch);
            }
            out["verified"] = json!(!f.locked && f.online && self.core.policy_proof(s, st));
        }
        Ok(out)
    }
    pub fn trusted_scope(&self, r: &Value) -> Result<Value> {
        let s = self.core.scope(server_id(r)?).ok();
        match s {
            Some(s) => self.scope_fields(r, Some((&s, &lock(&s.state)))),
            None => self.scope_fields(r, None),
        }
    }
    /// Keep generation/transport and the policy write together. Never accept a host-supplied proof.
    pub fn apply_scope(&self, r: &Value) -> Result<Value> {
        let s = self.core.scope(server_id(r)?).ok();
        match s {
            Some(s) => {
                let st = lock(&s.state);
                let out = self.scope_fields(r, Some((&s, &st)))?;
                self.core
                    .policy
                    .lock()
                    .map_err(policy_err)?
                    .dispatch_native(&out)
            }
            None => {
                let out = self.scope_fields(r, None)?;
                self.core
                    .policy
                    .lock()
                    .map_err(policy_err)?
                    .dispatch_native(&out)
            }
        }
    }
    /// Called after committing device facts/settings and releasing the policy lock.
    pub fn reconcile(&self, r: &Value) -> Result<()> {
        let op = field(r, "op")?;
        let target = r.get("serverId").and_then(Value::as_str);
        let scopes: Vec<_> = lock(&self.core.scopes)
            .values()
            .filter(|s| target.is_none_or(|id| id == s.id))
            .cloned()
            .collect();
        for s in scopes {
            let mut st = lock(&s.state);
            if st.dead {
                continue;
            }
            let f = self.core.facts(&s.id)?;
            let foreground_return = op == "device.update" && f.foreground && !st.was_foreground;
            st.was_foreground = f.foreground;
            let has_resources =
                st.net.is_some() || st.private.is_some() || st.auth_busy || st.challenge.is_some();
            let unselected =
                op == "device.revoke" || op == "device.scope" && r["selected"] == false;
            if f.locked || unselected {
                if has_resources {
                    self.core.stop(&s, &mut st, false, !unselected);
                }
                continue;
            }
            if let Some(b) = &st.private {
                if st.cache_mounted && matches!(op, "policy.set" | "policy.reset") {
                    let l = self.core.limits(&s.id)?;
                    if b.reader
                        .apply_cache_limits(key_store::partition(l))
                        .is_err()
                    {
                        self.core.stop(&s, &mut st, false, true);
                        continue;
                    }
                }
                if !f.foreground {
                    b.reader.hide_views();
                }
            }
            if matches!(op, "policy.set" | "policy.reset") {
                self.core.reap_suspended_cache(&s, &mut st);
            }
            if !f.online {
                if st.verified || st.net.is_some() || st.auth_busy {
                    self.core.stop(&s, &mut st, true, true);
                }
                continue;
            }
            if st.verified && !self.core.policy_proof(&s, &st) {
                let retain = foreground_return
                    && self.core.retained_binding(&s, &st)
                    && st.bound.as_deref().is_some_and(|subject| {
                        st.net
                            .as_ref()
                            .is_some_and(|n| n.is_verified_subject(subject))
                    });
                self.core.stop(&s, &mut st, retain, true);
                continue;
            }
            if !f.foreground && !f.background {
                if st.verified || st.net.is_some() || st.auth_busy || st.challenge.is_some() {
                    // Non-revoking suspension: invalidate network / publication generations, but
                    // keep only this binding's eligible sealed snapshots and in-memory MRU.
                    self.core.stop(&s, &mut st, true, true);
                }
                continue;
            }
            if let Some(b) = &st.private {
                self.core.configure_reader(&s, &b.reader, st.ws_opt_in, f)?;
            }
            let deferred = matches!(st.probe, ProbePhase::Deferred) && !st.auth_busy;
            drop(st);
            if deferred && f.foreground && f.visible {
                self.core.probe(&s)?;
            }
        }
        Ok(())
    }
    /// No cache content or bearer is returned by this native key operation.
    pub fn cache_key(&self, id: &str, epoch: u64, key: &[u8], consent: bool) -> i32 {
        if !consent || key.len() != 32 || !valid_id(id) || !epoch_ok(epoch) {
            return -1;
        }
        let Ok(s) = self.core.scope(id) else {
            return -2;
        };
        let mut st = lock(&s.state);
        if epoch != s.epoch
            || !self.core.policy_proof(&s, &st)
            || !self
                .core
                .facts(id)
                .is_ok_and(|f| f.interactive() || f.messages)
        {
            return -2;
        }
        let Ok(who) = Identity::new(id, st.bound.as_deref().unwrap_or(""), epoch) else {
            return -2;
        };
        if st.cache_mounted {
            if key_store::verify(&self.core.root, &who, key).is_ok() {
                return 0;
            }
            st.view_generation = st.view_generation.saturating_add(1);
            if let Some(b) = &st.private {
                let _ = b.reader.clear_cache();
            }
            st.cache_mounted = false;
            return -4;
        }
        let Ok(l) = self.core.limits(id) else {
            return -3;
        };
        if l.per_identity_bytes == 0
            || l.global_bytes == 0
            || l.retention_secs == 0
            || l.lease_secs == 0
        {
            return -2;
        }
        let Some(b) = st.private.as_ref() else {
            return -2;
        };
        let Ok(store) = key_store::open(&self.core.root, &who, key, l) else {
            return -3;
        };
        if b.reader.install_store(store).is_err() {
            return -3;
        }
        st.view_generation = st.view_generation.saturating_add(1);
        st.cache_mounted = true;
        0
    }
    /// Read local authority only. Listing or viewing status never starts a /me request.
    pub fn login_snapshot(&self, id: &str, epoch: u64) -> Result<LoginSnapshot> {
        let s = self.core.scope(id)?;
        if s.epoch != epoch {
            return Err("staleIdentity".into());
        }
        let st = lock(&s.state);
        let f = self.core.facts(id)?;
        Ok(self.core.login_snapshot(&s, &st, f))
    }
    pub fn is_verified(&self, id: &str, epoch: u64) -> bool {
        self.core
            .scope(id)
            .is_ok_and(|s| s.epoch == epoch && self.core.policy_proof(&s, &lock(&s.state)))
    }

    pub fn request(&self, r: &Value) -> Result<Value> {
        let id = server_id(r)?;
        let op = field(r, "op")?;
        match op {
            "service.status" | "reader.clear" | "reader.recent" => keys(r, &["op", "serverId"])?,
            "reader.open" => keys(r, &["op", "serverId", "narratorId", "manual"])?,
            "reader.view" | "reader.page" | "reader.preview" => keys(
                r,
                &["op", "serverId", "narratorId", "beforeSeq", "paneHandle"],
            )?,
            "reader.release" => keys(r, &["op", "serverId", "narratorId", "paneHandle"])?,
            "reader.forget" => keys(r, &["op", "serverId", "narratorId"])?,
            _ => return Err("unsupportedServiceOperation".into()),
        }
        if op == "reader.clear" {
            let scope = self.core.scope(id).ok();
            let mut state = scope.as_ref().map(|s| lock(&s.state));
            if let Some(st) = &mut state {
                st.view_generation = st.view_generation.saturating_add(1);
                if let Some(b) = &st.private {
                    b.reader.clear_cache()?;
                }
                st.cache_mounted = false;
            }
            key_store::clear(&self.core.root, id)?;
            return Ok(json!({"cleared":true}));
        }
        let masked = || match op {
            "reader.open" => json!({"paneHandle":null,"preview":hidden("locked")}),
            "reader.recent" => json!({"items":[],"preparedUnread":[]}),
            "reader.forget" => json!({"forgotten":false}),
            "reader.release" => json!({"released":true}),
            _ => hidden("locked"),
        };
        let s = match self.core.scope(id) {
            Ok(s) => s,
            Err(_) if op.starts_with("reader.") => return Ok(masked()),
            Err(e) => return Err(e),
        };
        let mut st = lock(&s.state);
        let f = self.core.facts(id)?;
        if op == "service.status" {
            let (probe, code) = match st.probe {
                ProbePhase::Deferred => ("deferred", 0),
                ProbePhase::Running => ("probing", 0),
                ProbePhase::Confirmed => ("confirmed", 0),
                ProbePhase::Failed(c) => ("unavailable", c),
            };
            let snapshot = self.core.login_snapshot(&s, &st, f);
            let verified = snapshot.login_state == LoginState::Verified;
            return Ok(
                json!({"probe":probe,"errorCode":code,"authEpoch":s.epoch,"loginState":snapshot.login_state,"verifiedAt":snapshot.verified_at,"verified":verified,"cacheKeyMounted":st.cache_mounted,"offlinePreview":"requiresOwnedOrdinaryEvidence","legacySocketConsent":st.ws_opt_in,"tracking":if verified {st.private.as_ref().map(|b|b.reader.tracking_status())} else {None},"feed":if verified{st.private.as_ref().map(|b|b.feed.status())}else{None}}),
            );
        }
        let handle = r
            .get("paneHandle")
            .map(|v| {
                v.as_u64()
                    .filter(|&n| epoch_ok(n))
                    .ok_or("invalidReaderPane")
            })
            .transpose()?;
        let target = || {
            let n = field(r, "narratorId")?;
            ResourceId::parse(n).map_err(|_| "invalidNarrator".to_owned())?;
            Ok::<_, String>(n)
        };
        if op == "reader.release" {
            let n = target()?;
            if handle.is_none() {
                st.view_generation = st.view_generation.saturating_add(1);
            }
            if let Some(b) = &st.private {
                b.reader.release(n, handle);
            }
            return Ok(json!({"released":true}));
        }
        if st.dead || f.locked || !f.foreground {
            return Ok(masked());
        }
        if !f.online && st.verified {
            self.core.stop(&s, &mut st, true, true);
        }
        let online = f.online && self.core.policy_proof(&s, &st);
        let Some(reader) = st.private.as_ref().map(|b| b.reader.clone()) else {
            return Ok(masked());
        };
        if !online && (st.auth_busy || !self.core.retained_binding(&s, &st) || !reader.is_paused())
        {
            return Ok(masked());
        }
        match op {
            "reader.recent" => return Ok(reader.recent(online)),
            "reader.forget" => {
                let n = r.get("narratorId").map(|_| target()).transpose()?;
                reader.forget_recent(n);
                return Ok(json!({"forgotten":true}));
            }
            "reader.open" => {
                let manual = r["manual"].as_bool().ok_or("invalidRequest")?;
                return reader.open_view(target()?, manual, online);
            }
            _ => {}
        }
        let n = target()?;
        let before = match r.get("beforeSeq") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_i64()
                    .filter(|i| *i > 0 && *i <= MAX_EPOCH as i64)
                    .ok_or("invalidReaderEdge")?,
            ),
        };
        if op == "reader.page" && before.is_none() {
            return Err("invalidReaderEdge".into());
        }
        if op == "reader.preview" {
            return reader.preview(n, handle.ok_or("invalidReaderPane")?, before, online);
        }
        if handle.is_none() && !f.visible {
            return Ok(masked());
        }
        if !online {
            return match handle {
                Some(h) => reader.preview(n, h, before, false),
                None => reader.snapshot(n, before),
            };
        }
        let (net, generation, view_generation) = (
            st.net.clone().ok_or("notVerified")?,
            st.generation,
            st.view_generation,
        );
        drop(st);
        let topic = n.to_owned();
        let worker = reader.clone();
        let result = self
            .driver
            .run(async move { worker.read_scoped(&net, &topic, before, handle).await })
            .map_err(|c| {
                if c == -6 {
                    "readerBusy"
                } else {
                    "readerUnavailable"
                }
            })?;
        let st = lock(&s.state);
        let f = self.core.facts(id)?;
        if st.generation != generation
            || !self.core.policy_proof(&s, &st)
            || !f.interactive()
            || handle.is_none() && !f.visible
        {
            return Ok(hidden("locked"));
        }
        if st.view_generation != view_generation {
            return Ok(hidden(
                if result.as_ref().is_ok_and(|v| v["status"] == "lostAccess") {
                    "lostAccess"
                } else {
                    "locked"
                },
            ));
        }
        match (handle, result) {
            (Some(h), Ok(value)) => reader.finish_view(n, h, before, value),
            (_, result) => result,
        }
    }
}
