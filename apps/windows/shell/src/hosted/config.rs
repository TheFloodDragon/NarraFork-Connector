//! Bounded native-owned settings. No service tokens, arbitrary launch command or renderer path.
use super::runtime::Artifact;
use crate::profile::StandalonePaths;
pub(super) use crate::profile::storage::{read_file, write_file};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{net::IpAddr, path::Path};

const MAX_CONFIG: u64 = 16 * 1024;
const MAX_SETTINGS: u64 = 4 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Config {
    pub schema_version: u32,
    pub source: String,
    pub host: String,
    pub port: u16,
    pub artifact: Option<Artifact>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: 1,
            source: "github".into(),
            host: "127.0.0.1".into(),
            port: 7778,
            artifact: None,
        }
    }
}
impl Config {
    pub fn load(paths: &StandalonePaths) -> Result<Self, String> {
        let Some(bytes) = read_file(&paths.root.join("hosted.json"), MAX_CONFIG)? else {
            return Ok(Self::default());
        };
        let mut config: Self =
            serde_json::from_slice(&bytes).map_err(|_| "hostedSettingsInvalid".to_owned())?;
        if config.schema_version != 1 || !matches!(config.source.as_str(), "github" | "official") {
            return Err("hostedSettingsInvalid".into());
        }
        config.host = listen_host(&config.host)?;
        listen_port(config.port)?;
        if let Some(artifact) = &config.artifact {
            artifact.validate()?;
        }
        Ok(config)
    }
    pub fn save(&self, paths: &StandalonePaths) -> Result<(), String> {
        // Enforce the same constraints for a live rebind as for a Manager edit and a cold load.
        listen_port(self.port)?;
        listen_host(&self.host)?;
        let bytes = serde_json::to_vec(self).map_err(|_| "hostedSettingsInvalid".to_owned())?;
        if bytes.len() as u64 > MAX_CONFIG {
            return Err("hostedSettingsInvalid".into());
        }
        write_file(&paths.root.join("hosted.json"), &bytes)
    }
    pub fn set_listener(&mut self, bind: std::net::SocketAddr) -> Result<(), String> {
        let port = listen_port(bind.port())?;
        self.host = listen_host(&bind.ip().to_string())?;
        self.port = port;
        Ok(())
    }
}

pub(super) fn listen_port(port: u16) -> Result<u16, String> {
    (port >= 1024)
        .then_some(port)
        .ok_or_else(|| "invalidHostedConfiguration".to_owned())
}

/// A wildcard is an explicit LAN opt-in. A specific remote/DNS host cannot be a managed server.
pub(crate) fn listen_host(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("localhost") {
        return Ok("127.0.0.1".into());
    }
    let ip: IpAddr = raw
        .parse()
        .map_err(|_| "invalidHostedConfiguration".to_owned())?;
    if !(ip.is_loopback() || ip.is_unspecified()) {
        return Err("invalidHostedConfiguration".into());
    }
    // The browser's stable loopback alias and the native controller use these exact addresses.
    Ok(match ip {
        IpAddr::V4(ip) if ip.is_loopback() => "127.0.0.1".into(),
        IpAddr::V6(ip) if ip.is_loopback() => "::1".into(),
        other => other.to_string(),
    })
}

/// Preserve NarraFork's schema and all user business settings; initialize only our own defaults.
/// Browser auto-opening belongs to Connector. TLS is not silently downgraded if a user enables it.
pub(super) fn prepare_server_settings(
    paths: &StandalonePaths,
    config: &Config,
) -> Result<(), String> {
    check_foreign_instance(&paths.server_home)?;
    let path = paths.server_home.join("settings.json");
    let previous = read_file(&path, MAX_SETTINGS)?;
    let first_run = previous.is_none();
    let mut settings = match previous {
        Some(bytes) => crate::profile::settings::parse_server(bytes)
            .ok_or_else(|| "hostedServerSettingsInvalid".to_owned())?,
        None => json!({}),
    };
    let root = settings
        .as_object_mut()
        .ok_or_else(|| "hostedServerSettingsInvalid".to_owned())?;
    let server = root
        .entry("server")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "hostedServerSettingsInvalid".to_owned())?;
    if server
        .get("tls")
        .and_then(|v| v.get("enabled"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Err("hostedTlsUnsupported".into());
    }
    server.insert("host".into(), json!(config.host));
    server.insert("port".into(), json!(config.port));
    server.insert("openBrowser".into(), json!("off"));
    let defaults = root
        .entry("paths")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "hostedServerSettingsInvalid".to_owned())?;
    if defaults
        .get("defaultProjectDir")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        defaults.insert("defaultProjectDir".into(), json!(paths.workspaces));
    }
    if first_run {
        root.insert("update".into(), json!({"source": if config.source == "official" { "update-server" } else { "github" },
            "githubRepository":"NarraFork/NarraFork", "serverUrl":"https://narrafork-update.b.domexie.cn", "product":"narrafork", "channel": if config.artifact.as_ref().is_some_and(|a| a.prerelease) { "beta" } else { "stable" }}));
    }
    let bytes =
        serde_json::to_vec(&settings).map_err(|_| "hostedServerSettingsInvalid".to_owned())?;
    if bytes.len() as u64 > MAX_SETTINGS {
        return Err("hostedServerSettingsInvalid".into());
    }
    write_file(&path, &bytes)
}

/// Do not edit settings underneath a manually started server using this private HOME.
fn check_foreign_instance(home: &Path) -> Result<(), String> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0},
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        },
    };
    let Some(bytes) = read_file(&home.join("narrafork.lock"), 32 * 1024)? else {
        return Ok(());
    };
    let lock: Value =
        serde_json::from_slice(&bytes).map_err(|_| "hostedInstanceConflict".to_owned())?;
    let pid = lock
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p != 0)
        .ok_or_else(|| "hostedInstanceConflict".to_owned())?;
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if process.is_null() {
        return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
            Ok(())
        } else {
            Err("hostedInstanceConflict".into())
        };
    }
    let exited = unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0;
    unsafe {
        CloseHandle(process);
    }
    if exited {
        Ok(())
    } else {
        Err("hostedInstanceConflict".into())
    }
}
