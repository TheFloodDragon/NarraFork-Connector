impl Engine {
    /// A saved route takes effect only when all native and web transports restart together.
    pub(crate) fn network_settings(&self, request: &Value) -> Result<Value> {
        let op = text(request, "op")?;
        let fields = request.as_object().ok_or("invalidRequest")?;
        if self.single_server {
            if op != "network.get" || fields.len() != 1 {
                return Err("managedProxyFixed".into());
            }
            return Ok(
                json!({"restartRequired":false,"proxy":{"mode":"direct"},"activeProxy":{"mode":"direct"}}),
            );
        }
        let set = op == "network.set";
        if (set
            && (!fields.contains_key("proxy")
                || fields
                    .keys()
                    .any(|key| !matches!(key.as_str(), "op" | "proxy" | "credentials"))))
            || (!set && fields.len() != 1)
        {
            return Err("invalidRequestFields".into());
        }
        let mut registry = lock(&self.registry)?;
        let saved = if set {
            let (route, credentials) = crate::proxy_settings::parse_proxy_update(request)?;
            registry.update_proxy(|old| {
                let mut new = ProxySetting {
                    route,
                    sealed: None,
                };
                if let Some(Some(pair)) = &credentials {
                    if new.route == self.active_proxy.route
                        && self
                            .active_proxy_credentials()
                            .is_ok_and(|active| active == Some(pair))
                    {
                        new.sealed = self.active_proxy.sealed.clone();
                    } else if new.route == old.route
                        && old
                            .credentials(self.proxy_key.as_ref())
                            .is_ok_and(|saved| saved.as_ref() == Some(pair))
                    {
                        new.sealed = old.sealed.clone();
                    } else {
                        new.seal(self.proxy_key.as_ref(), pair)?;
                    }
                } else if credentials.is_none() && new.route == old.route {
                    new.sealed = old.sealed.clone();
                }
                Ok(new)
            })?
        } else {
            registry.proxy()?
        };
        Ok(json!({
            "restartRequired": saved != self.active_proxy,
            "proxy": saved.public(),
            "activeProxy": self.active_proxy.public(),
        }))
    }
    /// Fixed local schema. Never report endpoints, names, subjects, profile IDs or page content.
    pub(crate) fn diagnostic_counts(&self, request: &Value) -> Result<Value> {
        if !request.as_object().is_some_and(|obj| obj.len() == 1) {
            return Err("invalidRequestFields".into());
        }
        let rows = lock(&self.registry)?.list()?;
        let captured = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "clockUnavailable")?
            .as_secs();
        Ok(json!({
            "schema": 1, "version": env!("CARGO_PKG_VERSION"),
            "platform": if cfg!(target_env="ohos") {"harmony"} else {std::env::consts::OS},
            "architecture": std::env::consts::ARCH, "capturedAt": captured,
            "counts": {"servers": rows.len(), "selected": rows.iter().filter(|r|r.selected).count(),
                       "pendingCleanup": rows.iter().filter(|r|r.cleanup.is_some()).count()},
            "signedReleaseVerified": Value::Null
        }))
    }
}

use crate::{lock, number, text, Engine, LoginState, ProxySetting, Result, Server};
use connector_assets::AssetStore;
use connector_layout::{LayoutError, LayoutRequest, LayoutStore, VerifiedServer};
use serde_json::{json, Value};

impl Engine {
    fn project_login(
        &self,
        s: &Server,
        snapshot: Option<connector_service::LoginSnapshot>,
        locked: bool,
        online: bool,
    ) -> (LoginState, Option<u64>) {
        let current = snapshot.filter(|v| v.auth_epoch == s.auth_epoch);
        let state = if locked {
            LoginState::Locked
        } else if s.cleanup.is_some() {
            LoginState::Cleanup
        } else if !s.selected {
            LoginState::Disconnected
        } else if current.is_some_and(|v| v.login_state == LoginState::Mismatch) {
            LoginState::Mismatch
        } else if !online {
            LoginState::Offline
        } else if s.native_enabled
            || s.login_mode.as_deref() == Some("native")
            || current.is_some_and(|v| {
                matches!(
                    v.login_state,
                    LoginState::Checking | LoginState::Mfa | LoginState::Verified
                )
            })
        {
            // A web entry and a same-account native proof may coexist. Only the current
            // service proof is authority; neither entry preference nor saved provenance is.
            match current.map(|v| v.login_state) {
                Some(LoginState::Verified) if s.user_id.is_none() => LoginState::Unverified,
                Some(state) => state,
                None => LoginState::Unavailable,
            }
        } else if s.web_enabled || s.login_mode.as_deref() == Some("web") {
            LoginState::WebUnknown
        } else {
            match current.map(|v| v.login_state) {
                Some(state @ (LoginState::Checking | LoginState::Unavailable)) => state,
                _ => LoginState::SignedOut,
            }
        };
        let verified_at = if matches!(
            state,
            LoginState::Locked | LoginState::Cleanup | LoginState::Mismatch
        ) {
            None
        } else {
            current.and_then(|v| v.verified_at).or(s.verified_at)
        };
        (state, verified_at)
    }
    pub(crate) fn list_servers(&self) -> Result<Value> {
        let _gate = lock(&self.mutations)?;
        let rows = lock(&self.registry)?.list()?;
        let (_, locked, online) = lock(&self.policy)?.device_state();
        let mut result = Vec::with_capacity(rows.len());
        for row in rows {
            // Never hold the registry across the service lock: /me binds in the reverse direction.
            let snapshot = self.services.login_snapshot(&row.id, row.auth_epoch).ok();
            let current = lock(&self.registry)?.get(&row.id)?;
            let (state, verified_at) = self.project_login(&current, snapshot, locked, online);
            let mut data = json!(current);
            data["loginState"] = json!(state);
            data["verifiedAt"] = json!(verified_at);
            if matches!(
                state,
                LoginState::Locked | LoginState::Cleanup | LoginState::Mismatch
            ) {
                data["userId"] = Value::Null;
            }
            result.push(data);
        }
        Ok(json!(result))
    }
    pub(crate) fn login_status(&self, request: &Value) -> Result<Value> {
        if !request
            .as_object()
            .is_some_and(|r| r.len() == 2 && r.contains_key("serverId"))
        {
            return Err("invalidRequestFields".into());
        }
        let _gate = lock(&self.mutations)?;
        let id = text(request, "serverId")?;
        let before = lock(&self.registry)?.get(id)?;
        let mut data = match self.services.request(request) {
            Ok(value) => value,
            Err(e) if e == "notSelected" => {
                json!({"authEpoch":before.auth_epoch,"probe":"deferred","errorCode":0,
                "verified":false,"cacheKeyMounted":false,"legacySocketConsent":false,"tracking":null,"feed":null})
            }
            Err(e) => return Err(e),
        };
        let snapshot =
            serde_json::from_value::<connector_service::LoginSnapshot>(data.clone()).ok();
        let current = lock(&self.registry)?.get(id)?;
        let (_, locked, online) = lock(&self.policy)?.device_state();
        let (state, verified_at) = self.project_login(&current, snapshot, locked, online);
        data["authEpoch"] = json!(current.auth_epoch);
        data["loginMode"] = json!(current.login_mode);
        data["credentialSource"] = json!(current.credential_source);
        data["webEnabled"] = json!(current.web_enabled);
        data["nativeEnabled"] = json!(current.native_enabled);
        data["loginState"] = json!(state);
        data["verifiedAt"] = json!(verified_at);
        data["verified"] = json!(state == LoginState::Verified);
        if state != LoginState::Verified {
            data["tracking"] = Value::Null;
            data["feed"] = Value::Null;
        }
        Ok(data)
    }
    pub(crate) fn reserve_native_login(&self, id: &str, epoch: u64) -> Result<()> {
        let _gate = lock(&self.mutations)?;
        lock(&self.registry)?
            .reserve(id, epoch, "native")
            .map(|_| ())
    }
    pub(crate) fn restore_selected(&self) -> Result<()> {
        let settings =
            lock(&self.policy)?.dispatch(&json!({"op":"policy.get","scope":"global"}))?;
        if settings["settings"]["restoreSelected"]["value"] == true {
            let ids = lock(&self.registry)?.restore_candidates()?;
            for id in ids {
                self.select_server(&id, true)?;
            }
        }
        Ok(())
    }
    pub(crate) fn select_server(&self, id: &str, select: bool) -> Result<Value> {
        let _gate = lock(&self.mutations)?;
        if !select {
            self.account_retire(id)?;
        }
        let s = lock(&self.registry)?.select(id, select)?;
        if select {
            self.service_selected(id)?;
        } else {
            self.service_disconnect(id, false)?;
        }
        let scope = json!({"op":"device.scope","serverId":id,"selected":select,"visiblePanes":if select{lock(&self.policy)?.visible_panes(id)}else{0}});
        self.services.apply_scope(&scope)?;
        self.service_reconcile(&scope)?;
        Ok(json!(s))
    }
    pub(crate) fn begin_cleanup(&self, id: &str, remove: bool) -> Result<Value> {
        let _gate = lock(&self.mutations)?;
        let pending = lock(&self.registry)?.begin_cleanup(id, remove)?;
        let _ = self.account_retire(id);
        // Even if a file is temporarily busy, deliver the tombstone so hosts still destroy windows.
        // finish_cleanup must retry every operation successfully before the old partition is retired.
        let _ = self.service_disconnect(id, true);
        let _ = self.revoke_old(&pending);
        Ok(json!(pending))
    }
    fn revoke_old(&self, s: &Server) -> Result<Value> {
        let epoch = s
            .auth_epoch
            .checked_sub(1)
            .filter(|v| *v > 0)
            .ok_or("staleIdentity")?;
        lock(&self.policy)?
            .dispatch_native(&json!({"op":"device.revoke","serverId":s.id,"authEpoch":epoch}))
    }
    pub(crate) fn finish_cleanup(&self, r: &Value) -> Result<Value> {
        let _gate = lock(&self.mutations)?;
        let id = text(r, "serverId")?;
        let epoch = number(r, "authEpoch")?;
        let profile = text(r, "profile")?;
        let s = self.server(id)?;
        if s.cleanup.is_none() || s.auth_epoch != epoch || s.profile != profile {
            return Err("staleCleanup".into());
        }
        self.service_disconnect(id, true)?;
        self.revoke_old(&s)?;
        if self
            .root
            .join("layout.sqlite3")
            .try_exists()
            .map_err(|_| "layout_storage_error")?
        {
            self.with_layout(|l| l.discard_server(id))?;
        }
        if s.cleanup.as_deref() == Some("remove") {
            if self
                .root
                .join("public/public-assets.sqlite3")
                .try_exists()
                .map_err(|_| "publicStoreUnavailable")?
            {
                self.with_assets(|a| {
                    a.forget_server(id)
                        .map_err(|_| "publicStoreUnavailable".into())
                })?;
            }
            lock(&self.policy)?.forget_server(id)?;
        }
        Ok(json!(
            lock(&self.registry)?.finish_cleanup(id, epoch, profile)?
        ))
    }
    pub(crate) fn native_device(&self, input: &Value) -> Result<Value> {
        let _gate = lock(&self.mutations)?;
        let op = text(input, "op")?;
        if op == "device.revoke" {
            let s = self.server(text(input, "serverId")?)?;
            let epoch = number(input, "authEpoch")?;
            if s.cleanup.is_none()
                || !(epoch == s.auth_epoch || epoch.checked_add(1) == Some(s.auth_epoch))
            {
                return Err("staleIdentity".into());
            }
            return self.revoke_old(&s);
        }
        let mut r = input.clone();
        let result = if op == "device.scope" {
            let s = self.server(text(input, "serverId")?)?;
            if input
                .get("authEpoch")
                .is_some_and(|v| v.as_u64() != Some(s.auth_epoch))
                || input
                    .get("selected")
                    .is_some_and(|v| v.as_bool() != Some(s.selected))
            {
                return Err("staleIdentity".into());
            }
            r["selected"] = json!(s.selected);
            if !s.selected {
                r["visiblePanes"] = json!(0);
            }
            let obj = r.as_object_mut().ok_or("invalidRequest")?;
            obj.remove("userId");
            obj.remove("verified");
            self.services.apply_scope(&r)?
        } else {
            lock(&self.policy)?.dispatch_native(&r)?
        };
        if op != "device.state" {
            self.account_reconcile()?;
            self.service_reconcile(&r)?;
        }
        Ok(result)
    }
    pub(crate) fn manage_policy(&self, r: &Value) -> Result<Value> {
        let op = text(r, "op")?;
        if let Some(id) = r.get("serverId").and_then(Value::as_str) {
            self.server(id)?;
        }
        let mut result = lock(&self.policy)?.dispatch(r)?;
        if matches!(op, "policy.set" | "policy.reset" | "policy.interest") {
            self.service_reconcile(r)?;
        }
        if op == "inbox.view" {
            if let Some(obj) = result.as_object_mut() {
                obj.retain(|k, _| {
                    matches!(
                        k.as_str(),
                        "status" | "serverId" | "authEpoch" | "kind" | "actionId"
                    )
                });
            }
        }
        Ok(result)
    }
    fn with_assets<T>(&self, f: impl FnOnce(&mut AssetStore) -> Result<T>) -> Result<T> {
        let mut guard = lock(&self.assets)?;
        if guard.is_none() {
            *guard = Some(
                AssetStore::open(&self.root.join("public"))
                    .map_err(|_| "publicStoreUnavailable")?,
            );
        }
        f(guard.as_mut().ok_or("publicStoreUnavailable")?)
    }
    pub(crate) fn manage_assets(&self, r: &Value) -> Result<Value> {
        let _gate = lock(&self.mutations)?;
        let id = text(r, "serverId")?;
        let s = self.server(id)?;
        if s.cleanup.is_some() {
            return Err("cleanupPending".into());
        }
        let cmd = text(r, "op")?
            .strip_prefix("assets.")
            .ok_or("invalidRequest")?;
        let settings = lock(&self.policy)?
            .dispatch(&json!({"op":"policy.get","scope":"server","serverId":id}))?;
        let enabled = settings["settings"]["accelerate"]["value"] == true;
        if cmd == "rebuild" && !enabled {
            return Err("publicIndexDisabled".into());
        }
        let mut v = self.with_assets(|a| {
            a.command(id, cmd)
                .map_err(|_| "publicStoreUnavailable".into())
        })?;
        if v.get("enabled").is_some() {
            v["enabled"] = json!(enabled);
        }
        Ok(v)
    }
    fn with_layout<T>(
        &self,
        f: impl FnOnce(&mut LayoutStore) -> std::result::Result<T, LayoutError>,
    ) -> Result<T> {
        let mut guard = lock(&self.layout)?;
        if guard.is_none() {
            *guard =
                Some(LayoutStore::open(self.root.join("layout.sqlite3")).map_err(|e| e.code())?);
        }
        f(guard.as_mut().ok_or("layout_storage_error")?).map_err(|e| e.code().to_owned())
    }
    pub(crate) fn manage_layout(&self, r: &Value) -> Result<Value> {
        let _gate = lock(&self.mutations)?;
        let servers = lock(&self.registry)?.list()?;
        let (fg, locked, online) = lock(&self.policy)?.device_state();
        let context: Vec<_> = servers
            .into_iter()
            .filter_map(|s| {
                let user = s.user_id?;
                let verified = fg
                    && !locked
                    && online
                    && s.selected
                    && s.cleanup.is_none()
                    && self.services.is_verified(&s.id, s.auth_epoch);
                Some(VerifiedServer {
                    server_id: s.id,
                    user_id: user,
                    auth_epoch: s.auth_epoch,
                    selected: s.selected,
                    online_verified: verified,
                })
            })
            .collect();
        let op = text(r, "op")?;
        let doc = if matches!(
            op,
            "layout.savePreset" | "layout.restorePreset" | "layout.removePreset"
        ) {
            let slot = u8::try_from(number(r, "slot")?).map_err(|_| "invalidRequest")?;
            let rev = number(r, "revision")?;
            self.with_layout(|l| match op {
                "layout.savePreset" => l.save_preset(slot, rev, &context),
                "layout.restorePreset" => l.restore_preset(slot, rev, &context),
                _ => l.remove_preset(slot, rev, &context),
            })?
        } else {
            let req = LayoutRequest::parse(&r.to_string()).map_err(|e| e.code())?;
            self.with_layout(|l| l.dispatch(req, &context))?
        };
        Ok(json!(doc))
    }
}

impl Engine {
    /// The caller has independently proved the managed process, socket and private server HOME.
    /// This typed native API is deliberately absent from the renderer's string dispatcher.
    pub fn ensure_managed_endpoint(&self, url: &str) -> Result<Server> {
        if !self.single_server || self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("managedModeRequired".into());
        }
        let url = crate::registry::managed_endpoint(url)?;
        let _gate = lock(&self.mutations)?;
        let old = lock(&self.registry)?.list()?;
        if old.len() > 1 {
            return Err("managedServerConflict".into());
        }
        if let Some(previous) = old.first() {
            if previous.cleanup.is_some() {
                return Err("cleanupPending".into());
            }
            if previous.url == url && previous.selected {
                return Ok(previous.clone());
            }
            if previous.url != url {
                self.service_disconnect(&previous.id, false)?;
                lock(&self.policy)?.dispatch_native(&json!({"op":"device.revoke","serverId":previous.id,"authEpoch":previous.auth_epoch}))?;
            }
        }
        let server = lock(&self.registry)?.managed_at(&url)?;
        let server = lock(&self.registry)?.select(&server.id, true)?;
        self.service_selected(&server.id)?;
        let scope = json!({"op":"device.scope","serverId":server.id,"selected":true,"visiblePanes":lock(&self.policy)?.visible_panes(&server.id)});
        self.services.apply_scope(&scope)?;
        self.service_reconcile(&scope)?;
        Ok(server)
    }
}
