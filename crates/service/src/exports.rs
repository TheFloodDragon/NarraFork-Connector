//! Privileged native data export and reader-share handoff. No JSON command accepts
//! passwords, passphrases, step-up tokens, tickets or download URLs here.
use super::*;
pub use connector_net::export::{
    ExportPassphrase, ExportSelection, ExportTarget, StepUpInput, StepUpMethod, StepUpMethods,
};
use connector_net::{export::ExportError, NetError};

const PREPARED_TTL: Duration = Duration::from_secs(60);

struct Prepared {
    target: ExportTarget,
    subject: String,
    generation: u64,
    at: Instant,
}
/// One account's pending native operation. Clearing the scope drops and zeroizes its ticket.
#[derive(Default)]
pub(crate) struct ExportState {
    active: Option<Arc<()>>,
    prepared: Option<Prepared>,
    expiry: Option<tokio::task::AbortHandle>,
}
impl ExportState {
    pub(crate) fn clear(&mut self) {
        self.active = None;
        self.prepared = None;
        if let Some(expiry) = self.expiry.take() {
            expiry.abort();
        }
    }
    fn prune(&mut self) {
        if self
            .prepared
            .as_ref()
            .is_some_and(|p| p.at.elapsed() >= PREPARED_TTL)
        {
            self.prepared = None;
            if let Some(expiry) = self.expiry.take() {
                expiry.abort();
            }
        }
    }
}

struct Operation {
    scope: Arc<Scope>,
    server: Server,
    generation: u64,
    subject: String,
    marker: Arc<()>,
}
impl Operation {
    fn current(&self, st: &State) -> bool {
        !st.dead
            && st.generation == self.generation
            && st.bound.as_deref() == Some(self.subject.as_str())
            && st
                .exports
                .active
                .as_ref()
                .is_some_and(|m| Arc::ptr_eq(m, &self.marker))
    }
    fn admission(&self, core: &Arc<Core>) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let core = Arc::downgrade(core);
        let scope = Arc::downgrade(&self.scope);
        let marker = self.marker.clone();
        let generation = self.generation;
        let subject = self.subject.clone();
        Arc::new(move || {
            let (Some(core), Some(scope)) = (core.upgrade(), scope.upgrade()) else {
                return false;
            };
            let st = lock(&scope.state);
            !st.dead
                && st.generation == generation
                && !st.auth_busy
                && st.bound.as_deref() == Some(subject.as_str())
                && st
                    .exports
                    .active
                    .as_ref()
                    .is_some_and(|m| Arc::ptr_eq(m, &marker))
                && core.policy_proof(&scope, &st)
                && core.facts(&scope.id).is_ok_and(Facts::interactive)
        })
    }
    fn finish<T>(
        &self,
        core: &Core,
        st: &mut State,
        result: std::result::Result<T, ExportError>,
    ) -> Result<T> {
        if !self.current(st) {
            return Err("exportScopeExpired".into());
        }
        if let Err(error) = result {
            if matches!(
                error,
                ExportError::Network(
                    NetError::Unauthorized(_)
                        | NetError::NotVerified
                        | NetError::AccountMismatch
                        | NetError::RequiresProbe
                        | NetError::Tls
                        | NetError::Redirect
                )
            ) {
                core.stop(&self.scope, st, false, true);
            }
            return Err(export_error(error));
        }
        if st.auth_busy
            || !core.policy_proof(&self.scope, st)
            || !core.facts(&self.scope.id)?.interactive()
        {
            return Err("exportScopeExpired".into());
        }
        result.map_err(export_error)
    }
}
impl Drop for Operation {
    fn drop(&mut self) {
        let mut st = lock(&self.scope.state);
        if st
            .exports
            .active
            .as_ref()
            .is_some_and(|m| Arc::ptr_eq(m, &self.marker))
        {
            st.exports.active = None;
        }
    }
}
fn export_error(error: ExportError) -> String {
    use ExportError::*;
    let code = match error {
        InvalidSelection => "exportInvalidSelection",
        StepUpRequired => "exportStepUpRequired",
        SecondFactorRequired => "exportSecondFactorRequired",
        NativeMethodUnavailable => "exportNativeMethodUnavailable",
        StepUpRejected => "exportStepUpRejected",
        GrantExpired => "exportGrantExpired",
        Network(NetError::InvalidInput) => "exportInvalidParameters",
        Network(NetError::Forbidden) => "exportForbidden",
        Network(NetError::Unauthorized(_) | NetError::NotVerified | NetError::RequiresProbe) => {
            "exportAuthenticationRequired"
        }
        Network(NetError::AccountMismatch | NetError::Cancelled | NetError::PolicyDenied) => {
            "exportScopeExpired"
        }
        Network(NetError::RateLimited { .. }) => "exportRateLimited",
        Network(NetError::Busy) => "exportBusy",
        Network(NetError::Limit) => "exportLimit",
        Network(NetError::Protocol | NetError::WrongContentType) => "exportProtocol",
        Network(NetError::NotFound | NetError::UnsupportedPlatform) => "exportUnsupported",
        Network(NetError::Conflict) => "exportConflict",
        Network(NetError::Timeout) => "exportTimeout",
        Network(_) => "exportUnavailable",
    };
    code.into()
}
fn driver_error(code: i32) -> String {
    if code == -6 {
        "exportBusy"
    } else {
        "exportUnavailable"
    }
    .into()
}

impl Services {
    fn begin_export(&self, id: &str, epoch: u64) -> Result<Operation> {
        if !valid_id(id) || !epoch_ok(epoch) {
            return Err("invalidExportScope".into());
        }
        let scope = self.core.scope(id)?;
        let mut st = lock(&scope.state);
        if scope.epoch != epoch
            || st.auth_busy
            || !self.core.policy_proof(&scope, &st)
            || !self.core.facts(id)?.interactive()
        {
            return Err("exportAuthenticationRequired".into());
        }
        st.exports.prune();
        if st.exports.active.is_some() {
            return Err("exportBusy".into());
        }
        if st.exports.prepared.is_some() {
            return Err("exportPending".into());
        }
        let subject = st.bound.clone().ok_or("exportAuthenticationRequired")?;
        let server = st.net.clone().ok_or("exportAuthenticationRequired")?;
        let generation = st.generation;
        let marker = Arc::new(());
        st.exports.active = Some(marker.clone());
        drop(st);
        Ok(Operation {
            scope,
            server,
            generation,
            subject,
            marker,
        })
    }

    /// Safe method metadata for a trusted native form, not a general page API.
    pub fn export_methods(&self, id: &str, epoch: u64) -> Result<StepUpMethods> {
        let operation = self.begin_export(id, epoch)?;
        let net = operation.server.clone();
        let admission = operation.admission(&self.core);
        let response = self
            .driver
            .run(async move { net.export_methods(admission).await })
            .map_err(driver_error)?;
        let mut st = lock(&operation.scope.state);
        operation.finish(&self.core, &mut st, response.map_err(ExportError::Network))
    }

    /// Explicit user action. The only ticket is kept in this verified account's memory,
    /// for an immediate typed Engine handoff. An ambiguous POST is never retried.
    pub fn prepare_export(
        &self,
        id: &str,
        epoch: u64,
        selection: ExportSelection,
        input: Option<StepUpInput>,
        passphrase: Option<ExportPassphrase>,
    ) -> Result<()> {
        selection
            .validate()
            .map_err(|_| "exportInvalidSelection".to_owned())?;
        if selection.providers != input.is_some() || selection.providers != passphrase.is_some() {
            return Err("exportStepUpRequired".into());
        }
        let operation = self.begin_export(id, epoch)?;
        let net = operation.server.clone();
        let admission = operation.admission(&self.core);
        let response = self
            .driver
            .run(async move {
                net.prepare_export(selection, input, passphrase, admission)
                    .await
            })
            .map_err(driver_error)?;
        let mut st = lock(&operation.scope.state);
        let target = operation.finish(&self.core, &mut st, response)?;
        let at = Instant::now();
        st.exports.prepared = Some(Prepared {
            target,
            subject: operation.subject.clone(),
            generation: operation.generation,
            at,
        });
        // Even an abandoned save dialog must not keep a capability until logout.
        let scope = Arc::downgrade(&operation.scope);
        st.exports.expiry = Some(
            self.core
                .handle
                .spawn(async move {
                    tokio::time::sleep(PREPARED_TTL).await;
                    if let Some(scope) = scope.upgrade() {
                        let mut st = lock(&scope.state);
                        if st.exports.prepared.as_ref().is_some_and(|p| p.at == at) {
                            st.exports.prepared = None;
                            st.exports.expiry = None;
                        }
                    }
                })
                .abort_handle(),
        );
        Ok(())
    }

    /// Consume once, on the native stack. Never serialize the result or return its accessor to UI.
    pub fn take_export_target(&self, id: &str, epoch: u64) -> Result<ExportTarget> {
        if !valid_id(id) || !epoch_ok(epoch) {
            return Err("invalidExportScope".into());
        }
        let scope = self.core.scope(id)?;
        let mut st = lock(&scope.state);
        if scope.epoch != epoch {
            return Err("exportScopeExpired".into());
        }
        if !self.core.policy_proof(&scope, &st) || !self.core.facts(id)?.interactive() {
            st.exports.clear();
            return Err("exportScopeExpired".into());
        }
        if st.auth_busy || st.exports.active.is_some() {
            return Err("exportBusy".into());
        }
        let prepared = st.exports.prepared.take().ok_or("exportNotPrepared")?;
        if let Some(expiry) = st.exports.expiry.take() {
            expiry.abort();
        }
        if prepared.at.elapsed() >= PREPARED_TTL {
            return Err("exportTicketExpired".into());
        }
        if prepared.generation != st.generation || st.bound.as_ref() != Some(&prepared.subject) {
            return Err("exportScopeExpired".into());
        }
        Ok(prepared.target)
    }

    /// A rendered handle is only a hint. The reader consumes it and re-reads the original
    /// narrator through the current first-party transport before yielding a closed byte route.
    pub fn take_reader_share(
        &self,
        id: &str,
        epoch: u64,
        narrator: &str,
        handle: u64,
    ) -> Result<ExportTarget> {
        if !valid_id(id)
            || !epoch_ok(epoch)
            || !epoch_ok(handle)
            || connector_net::ResourceId::parse(narrator).is_err()
        {
            return Err("invalidReaderShare".into());
        }
        let scope = self.core.scope(id)?;
        let st = lock(&scope.state);
        if scope.epoch != epoch
            || st.auth_busy
            || !self.core.policy_proof(&scope, &st)
            || !self.core.facts(id)?.interactive()
        {
            return Err("readerShareScopeExpired".into());
        }
        let net = st.net.clone().ok_or("readerShareScopeExpired")?;
        let reader = st
            .private
            .as_ref()
            .ok_or("readerShareScopeExpired")?
            .reader
            .clone();
        let identity = connector_sync::Identity::new(
            id,
            st.bound.as_deref().ok_or("readerShareScopeExpired")?,
            epoch,
        )
        .map_err(|_| "invalidReaderShare")?;
        let generation = st.generation;
        let view_generation = st.view_generation;
        drop(st);
        let narrator = narrator.to_owned();
        let share = self
            .driver
            .run(async move { reader.take_share(&net, &identity, &narrator, handle).await })
            .map_err(|_| "readerShareUnavailable")??;
        let st = lock(&scope.state);
        if st.generation != generation
            || st.view_generation != view_generation
            || st.auth_busy
            || !self.core.policy_proof(&scope, &st)
            || !self.core.facts(id)?.interactive()
        {
            return Err("readerShareScopeExpired".into());
        }
        ExportTarget::from_reader_share(&scope.endpoint, share.as_str())
            .map_err(|_| "invalidReaderShare".into())
    }
}
#[cfg(all(test, debug_assertions))]
mod tests;
