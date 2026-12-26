//! Typed, explicit native export/share actions. Capability targets stay inside the core.
use crate::{lock, registry::valid_id, Engine, Result, Server};
use connector_service::exports::{ExportPassphrase, ExportSelection, StepUpInput, StepUpMethod};
use serde_json::Value;
use std::{
    io::Write,
    sync::{atomic::Ordering, Arc},
};

fn secret(bytes: &[u8], max: usize) -> Result<&str> {
    if bytes.is_empty() || bytes.len() > max {
        return Err("invalidExportInput".into());
    }
    std::str::from_utf8(bytes).map_err(|_| "invalidExportInput".into())
}
impl Engine {
    fn native_export_scope(&self, id: &str, epoch: u64, profile: &str) -> Result<Server> {
        if self.closed.load(Ordering::Acquire) || !valid_id(id) || !valid_id(profile) {
            return Err("exportScopeExpired".into());
        }
        let row = self.server(id)?;
        if !row.selected
            || row.cleanup.is_some()
            || row.auth_epoch != epoch
            || row.profile != profile
        {
            return Err("exportScopeExpired".into());
        }
        let (foreground, locked, online) = lock(&self.policy)?.device_state();
        if !foreground || locked || !online {
            return Err("exportUnavailable".into());
        }
        Ok(row)
    }

    /// Safe method metadata only. Never contains a grant, challenge credential or account password.
    pub fn export_methods(&self, id: &str, epoch: u64, profile: &str) -> Result<Value> {
        self.native_export_scope(id, epoch, profile)?;
        let methods = self.services.export_methods(id, epoch)?;
        self.native_export_scope(id, epoch, profile)?;
        serde_json::to_value(methods).map_err(|_| "exportUnavailable".into())
    }

    /// Explicit save action. Bit flags are requests=1, sessions=2, providers=4. With providers,
    /// method is TOTP=1 or backup-code=2; password, second factor and sealing passphrase are
    /// borrowed from the native form. They never enter the management dispatcher or download URL.
    #[allow(clippy::too_many_arguments)]
    pub fn start_export_download<W: Write + Send + 'static>(
        self: &Arc<Self>,
        id: &str,
        epoch: u64,
        profile: &str,
        selection: u8,
        method: u8,
        password: &[u8],
        code: &[u8],
        passphrase: &[u8],
        writer: W,
        limit: u64,
    ) -> Result<u64> {
        self.native_export_scope(id, epoch, profile)?;
        if selection == 0 || selection & !7 != 0 {
            return Err("invalidExportSelection".into());
        }
        let selection = ExportSelection {
            requests: selection & 1 != 0,
            sessions: selection & 2 != 0,
            providers: selection & 4 != 0,
        };
        let (step_up, sealing) = if selection.providers {
            let method = match method {
                1 => StepUpMethod::Totp,
                2 => StepUpMethod::BackupCode,
                _ => return Err("exportSecondFactorRequired".into()),
            };
            // Validate all borrowed fields before allocating any owned secret.
            let password = secret(password, 4096)?;
            let code = secret(code, 128)?;
            let passphrase = secret(passphrase, 4096)?;
            let step_up = StepUpInput::new(method, password.to_owned(), code.to_owned())
                .map_err(|_| "invalidExportInput")?;
            let sealing =
                ExportPassphrase::new(passphrase.to_owned()).map_err(|_| "invalidExportInput")?;
            (Some(step_up), Some(sealing))
        } else {
            if method != 0 || !password.is_empty() || !code.is_empty() || !passphrase.is_empty() {
                return Err("invalidExportInput".into());
            }
            (None, None)
        };
        self.services
            .prepare_export(id, epoch, selection, step_up, sealing)?;
        self.native_export_scope(id, epoch, profile)?;
        let target = self.services.take_export_target(id, epoch)?;
        self.start_download(
            id,
            epoch,
            profile,
            target.target_for_download(),
            writer,
            limit,
        )
    }

    /// One online reader handle, one fresh narrator authorization check, one attachment job.
    pub fn start_reader_share_download<W: Write + Send + 'static>(
        self: &Arc<Self>,
        id: &str,
        epoch: u64,
        profile: &str,
        narrator: &str,
        share_handle: u64,
        writer: W,
        limit: u64,
    ) -> Result<u64> {
        self.native_export_scope(id, epoch, profile)?;
        let target = self
            .services
            .take_reader_share(id, epoch, narrator, share_handle)?;
        self.start_download(
            id,
            epoch,
            profile,
            target.target_for_download(),
            writer,
            limit,
        )
    }
}
