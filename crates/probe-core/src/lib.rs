//! Offline classifier for an already anonymized, single-pane protocol observation.
//! No URL, credentials, network transport, renderer or persistence are part of this API.
//! A positive result identifies a projected wire family, not live authorization,
//! complete history, activity support or readiness to hand a pane to the website.
#![forbid(unsafe_code)]

mod classify;
mod input;
mod shape;

use std::{fmt, io::Read};

use serde::Serialize;

/// Inclusive wire budget, including whitespace; streaming reads stop at this plus one.
pub const MAX_INPUT_BYTES: usize = 256 * 1024;
pub const MAX_EVENTS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    #[serde(rename = "a_tree")]
    ATree,
    #[serde(rename = "b_blocks")]
    BBlocks,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Classification {
    /// No recognized first-party authorized-window shape: use the original web page.
    #[default]
    Unknown,
    /// A recognized history page without a matching, family-specific catch-up.
    HistoryOnly,
    #[serde(rename = "a_tree")]
    ATree,
    #[serde(rename = "b_blocks")]
    BBlocks,
    RevalidateWindow,
    SubscriptionLimit,
    ServerUnsupported,
    ServiceUnavailable,
    RateLimited,
    AuthRequired,
    AccessDenied,
}

#[derive(Debug, Default, Eq, PartialEq, Serialize)]
pub struct Counts {
    pub events: usize,
    pub stale_scope: usize,
    pub history_pages: usize,
    pub requests: usize,
    pub correlated_replies: usize,
    pub unmatched_replies: usize,
    pub connection_limits: usize,
    pub unrecognized: usize,
}

/// All fields are closed enums or observation counts. No field copies input strings.
#[derive(Debug, Default, Eq, PartialEq, Serialize)]
pub struct Report {
    pub classification: Classification,
    pub history_family: Option<Family>,
    pub counts: Counts,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputError {
    InputTooLarge,
    TooManyEvents,
    InvalidOrNotAnonymous,
    UnsupportedOperation,
    Io,
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InputTooLarge => "input_too_large",
            Self::TooManyEvents => "too_many_events",
            Self::InvalidOrNotAnonymous => "invalid_or_not_anonymous",
            Self::UnsupportedOperation => "unsupported_operation",
            Self::Io => "io_error",
        })
    }
}

impl std::error::Error for InputError {}

/// Accept one complete connector-probe/1 JSON document (not HAR or raw server data).
pub fn analyze(bytes: &[u8]) -> Result<Report, InputError> {
    Ok(classify::trace(input::parse(bytes)?))
}

/// Bound the actual stream, even if its advertised size is absent or incorrect.
pub fn analyze_reader(reader: impl Read) -> Result<Report, InputError> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| InputError::Io)?;
    analyze(&bytes)
}

#[cfg(test)]
mod tests;
