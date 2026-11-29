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
    json!({"status":status,"rows":[],"confirmedAt":null,"expiresAt":null,"beforeSeq":null,"anchorLost":false,"gap":true,"readOnly":true})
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
    fn settings(&self, id: &str) -> Result<Value> {
        let mut p = self.policy.lock().map_err(policy_err)?;
        let v = p.dispatch(&json!({"op":"policy.get","scope":"server","serverId":id}))?;
        Ok(v["settings"].clone())
    }
    pub(super) fn configure_reader(
        &self,
        s: &Scope,
        reader: &Reader,
        ws: bool,
        f: Facts,
    ) -> Result<()> {
        let v = self.settings(&s.id)?;
        let hot = v["hotLimit"]["value"].as_u64().unwrap_or(0).min(50) as usize;
        let total = v["activityLimit"]["value"].as_u64().unwrap_or(0).min(99) as usize;
        reader.set_budget(hot, total.max(hot))?;
        reader.set_discovery(f.messages);
        reader.allow_streaming(ws && (f.interactive() && f.visible || f.messages));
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
            "service.notice" => keys(r, &["op", "serverId", "authEpoch", "actionId"])?,
            "service.streaming" => keys(r, &["op", "serverId", "authEpoch", "allow"])?,
            _ => return Err("unsupportedNativeOperation".into()),
        }
        let s = self.core.scope(id)?;
        let mut st = lock(&s.state);
        let f = self.core.facts(id)?;
        if s.epoch != epoch || !self.core.policy_proof(&s, &st) || f.locked || !f.online {
            return Err("notVerified".into());
        }
        if op == "service.notice" {
            let fallback = || json!({"status":"unavailable","fallback":"inbox"});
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
                .run(async move { feed.activate(&aid).await })
                .unwrap_or_else(|_| fallback());
            let st = lock(&s.state);
            if st.generation != generation
                || !self.core.policy_proof(&s, &st)
                || !self.core.facts(id)?.interactive()
            {
                return Ok(fallback());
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
        if op == "service.actions" {
            let feed = &st.private.as_ref().ok_or("notVerified")?.feed;
            let notices = feed.system_notifications();
            return Ok(
                json!({"actionIds":notices.iter().map(|(id,_)|id).collect::<Vec<_>>(),"notifications":notices.iter().map(|(id,sound)|json!({"actionId":id,"sound":sound})).collect::<Vec<_>>(),"withdrawnActionIds":feed.withdrawn_actions()}),
            );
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
            if !f.online {
                if st.verified || st.net.is_some() || st.auth_busy {
                    self.core.stop(&s, &mut st, true, true);
                    self.offline_timeout(&s, &mut st);
                }
                continue;
            }
            let requires_verify = st.verified && !self.core.policy_proof(&s, &st);
            // Initial selection from the local management UI has no Web pane yet. This must
            // not cancel its credential-free probe. A true visible-to-hidden transition does.
            let closed_last = op == "device.scope" && st.was_visible && !f.visible;
            if op == "device.scope" {
                st.was_visible = f.visible;
            }
            let no_demand = !f.background && (!f.foreground || closed_last);
            if requires_verify || no_demand {
                if has_resources {
                    self.core.stop(&s, &mut st, false, true);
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
    fn offline_timeout(&self, s: &Arc<Scope>, st: &mut State) {
        if st.private.is_none() {
            return;
        }
        let c = Arc::downgrade(&self.core);
        let w = Arc::downgrade(s);
        let generation = st.generation;
        let task = self.driver.handle.spawn(async move {
            tokio::time::sleep(Duration::from_secs(15 * 60)).await;
            Core::freeze(&c, &w, generation);
        });
        st.timer = Some(task.abort_handle());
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
            || !self.core.facts(id).is_ok_and(|f| f.interactive())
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
    pub fn is_verified(&self, id: &str, epoch: u64) -> bool {
        self.core
            .scope(id)
            .is_ok_and(|s| s.epoch == epoch && self.core.policy_proof(&s, &lock(&s.state)))
    }

    pub fn request(&self, r: &Value) -> Result<Value> {
        let id = server_id(r)?;
        let op = field(r, "op")?;
        match op {
            "service.status" | "reader.clear" => keys(r, &["op", "serverId"])?,
            "reader.view" | "reader.page" => {
                keys(r, &["op", "serverId", "narratorId", "beforeSeq"])?
            }
            "reader.release" => keys(r, &["op", "serverId", "narratorId"])?,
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
        let s = match self.core.scope(id) {
            Ok(s) => s,
            Err(_) if op.starts_with("reader.") => return Ok(hidden("locked")),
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
            let verified = self.core.policy_proof(&s, &st) && !f.locked && f.online;
            return Ok(
                json!({"probe":probe,"errorCode":code,"authEpoch":s.epoch,"verified":verified,"cacheKeyMounted":st.cache_mounted,"offlinePreview":"requiresOwnedOrdinaryEvidence","legacySocketConsent":st.ws_opt_in,"feed":if verified{st.private.as_ref().map(|b|b.feed.status())}else{None}}),
            );
        }
        let n = field(r, "narratorId")?;
        ResourceId::parse(n).map_err(|_| "invalidNarrator".to_owned())?;
        if op == "reader.release" {
            st.view_generation = st.view_generation.saturating_add(1);
            if let Some(b) = &st.private {
                b.reader.release(n);
            }
            return Ok(json!({"released":true}));
        }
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
        if st.dead || f.locked || !f.foreground || !f.visible {
            return Ok(hidden("locked"));
        }
        if !f.online {
            if st.verified {
                self.core.stop(&s, &mut st, true, true);
                self.offline_timeout(&s, &mut st);
            }
            return match &st.private {
                Some(b) => b.reader.snapshot(n, before),
                None => Ok(hidden("locked")),
            };
        }
        if !self.core.policy_proof(&s, &st) {
            return Ok(hidden("locked"));
        }
        let (net, reader, generation, view_generation) = (
            st.net.clone().ok_or("notVerified")?,
            st.private.as_ref().ok_or("notVerified")?.reader.clone(),
            st.generation,
            st.view_generation,
        );
        drop(st);
        let n = n.to_owned();
        let result = self
            .driver
            .run(async move { reader.read(&net, &n, before).await })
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
            || !f.visible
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
        result
    }
}
