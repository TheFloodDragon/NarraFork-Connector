//! Host-side cross-instance layout. No network, WebView, credentials or page contents.
//! The management request and the host-authenticated context are separate types.
//! A returned pane is a navigation *hint*, not a grant to navigate or reuse a WebView.
#![forbid(unsafe_code)]

mod budget;
mod geometry;
mod model;
mod ops;
mod store;

#[cfg(test)]
mod runtime_tests;
#[cfg(test)]
mod tests;

pub use budget::*;
pub use geometry::*;
pub use model::*;
pub use ops::*;
pub use store::*;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fmt;

pub const MAX_REQUEST_BYTES: usize = 48 * 1024;
pub(crate) const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    Invalid(&'static str),
    TooLarge,
    UnsupportedVersion,
    Unverified,
    Withheld,
    Conflict,
    NotFound,
    Storage,
}

impl LayoutError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid_layout",
            Self::TooLarge => "layout_too_large",
            Self::UnsupportedVersion => "unsupported_layout_version",
            Self::Unverified => "unverified_layout_context",
            Self::Withheld => "layout_withheld",
            Self::Conflict => "layout_revision_conflict",
            Self::NotFound => "layout_target_not_found",
            Self::Storage => "layout_storage_error",
        }
    }
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never put submitted JSON, routes, account identifiers or DB paths in diagnostics.
        match self {
            Self::Invalid(why) => write!(f, "{}: {}", self.code(), why),
            _ => f.write_str(self.code()),
        }
    }
}

impl std::error::Error for LayoutError {}
impl From<rusqlite::Error> for LayoutError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

pub(crate) type Result<T> = std::result::Result<T, LayoutError>;

// Bound nesting before internally tagged enum deserializers buffer any subtrees.
fn bounded_json<T: DeserializeOwned>(bytes: &[u8], max: usize) -> Result<T> {
    if bytes.len() > max {
        return Err(LayoutError::TooLarge);
    }
    let (mut depth, mut quoted, mut escaped) = (0_u8, false, false);
    for &b in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if b == 0x5c {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
            }
        } else {
            match b {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    if depth > 32 {
                        return Err(LayoutError::TooLarge);
                    }
                }
                b'}' | b']' => depth = depth.saturating_sub(1),
                _ => (),
            }
        }
    }
    serde_json::from_slice(bytes).map_err(|_| LayoutError::Invalid("invalid JSON or field"))
}

/// Never deserialize this from management IPC. The host supplies a fresh identity read
/// for each operation and serializes dispatch with its selection/logout/lock transitions.
/// `online_verified` is false on expiry, offline, lock, logout, or pending account checks.
#[derive(Clone)]
pub struct VerifiedServer {
    pub server_id: String,
    pub user_id: String,
    pub auth_epoch: u64,
    pub selected: bool,
    pub online_verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutRequest {
    Get,
    Save { revision: u64, layout: Layout },
    Reset { revision: u64 },
}

impl LayoutRequest {
    pub fn parse(input: &str) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(tag = "op", deny_unknown_fields)]
        enum Wire {
            #[serde(rename = "layout.get")]
            Get {},
            #[serde(rename = "layout.save")]
            Save { revision: u64, layout: Layout },
            #[serde(rename = "layout.reset")]
            Reset { revision: u64 },
        }
        match bounded_json(input.as_bytes(), MAX_REQUEST_BYTES)? {
            Wire::Get {} => Ok(Self::Get),
            Wire::Save { revision, layout } => {
                layout.validate()?;
                Ok(Self::Save { revision, layout })
            }
            Wire::Reset { revision } => Ok(Self::Reset { revision }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutSnapshot {
    pub revision: u64,
    pub layout: Layout,
    /// Some panes are temporarily not eligible. No identity, count or route leaks for them.
    pub withheld: bool,
}
