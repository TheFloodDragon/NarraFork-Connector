//! Product profile selection and durable per-variant data roots.
//!
//! Standalone is intentionally stored beside the user's NarraFork home, while the standard
//! Connector keeps using Tauri's app-local-data directory. Both paths are resolved by the host;
//! no renderer input participates in path selection.
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProductMode {
    Standard,
    Standalone,
}

impl ProductMode {
    pub fn current() -> Self {
        if cfg!(feature = "standalone") {
            Self::Standalone
        } else {
            Self::Standard
        }
    }

    pub fn is_standalone(self) -> bool {
        self == Self::Standalone
    }

    pub fn data_root(self, standard_root: &Path) -> Result<PathBuf, &'static str> {
        match self {
            Self::Standard => Ok(standard_root.to_owned()),
            Self::Standalone => standalone_root(),
        }
    }
}

/// `%USERPROFILE%\\.narrafork\\.connector`, with a HOME fallback for unusual Windows setups.
/// Canonicalization is deliberately deferred until after directory creation so a first launch can
/// resolve the path without permitting any renderer-provided path components.
pub fn standalone_root() -> Result<PathBuf, &'static str> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("profileRootUnavailable")?;
    Ok(home.join(".narrafork").join(".connector"))
}

/// Prepare the fixed subdirectory layout and return absolute, normalized locations.
pub fn ensure_layout(root: &Path) -> Result<StandalonePaths, &'static str> {
    if !root.is_absolute() {
        return Err("profileRootUnavailable");
    }
    for component in [
        "client",
        "client/webview",
        "client/core",
        "server-data",
        "server-data/tmp",
        "runtime",
        "runtime/versions",
        "workspaces",
        "downloads",
        "updates",
        "logs",
    ] {
        crate::partition::ensure_private_directory(&root.join(component))
            .map_err(|_| "profileRootUnavailable")?;
    }
    Ok(StandalonePaths {
        root: root.to_owned(),
        client: root.join("client"),
        webview: root.join("client/webview"),
        core: root.join("client/core"),
        server_home: root.join("server-data"),
        runtime: root.join("runtime"),
        workspaces: root.join("workspaces"),
        downloads: root.join("downloads"),
        updates: root.join("updates"),
        logs: root.join("logs"),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandalonePaths {
    pub root: PathBuf,
    pub client: PathBuf,
    pub webview: PathBuf,
    pub core: PathBuf,
    pub server_home: PathBuf,
    pub runtime: PathBuf,
    pub workspaces: PathBuf,
    pub downloads: PathBuf,
    pub updates: PathBuf,
    pub logs: PathBuf,
}
