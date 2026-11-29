//! Observed public frontend bytes only. This crate never registers a service
//! worker, starts a listener, serves a WebView response or opens a socket.
//! Native transports must supply actual, uncredentialed request/response facts.
mod discovery;
mod lifecycle;
mod policy;
mod prefetch;
mod store;
#[cfg(test)]
mod tests;
mod transfer;
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(&mut out, "{b:02x}").expect("String write");
    }
    out
}
pub use discovery::{Dependencies, Reference};
pub use policy::{Exchange, Headers};
pub use prefetch::{
    Cancellation, Flight, Follower, NetworkConditions, Prefetch, RequestOwner, Turn,
};
pub use store::{AssetStore, Build, GcReport, Lease, Limits, Published, Validation, VerifiedAsset};

use std::fmt;
#[derive(Debug)]
pub enum Error {
    Refused(&'static str),
    Budget,
    Cancelled,
    Missing,
    Storage(rusqlite::Error),
    Io(std::io::Error),
    Format(serde_json::Error),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(s) => f.write_str(s),
            Self::Budget => f.write_str("public asset budget exceeded"),
            Self::Cancelled => f.write_str("asset operation cancelled"),
            Self::Missing => f.write_str("missing or stale public asset; use original network"),
            Self::Storage(e) => write!(f, "asset storage: {e}"),
            Self::Io(e) => write!(f, "asset I/O: {e}"),
            Self::Format(_) => f.write_str("invalid asset metadata"),
        }
    }
}
impl std::error::Error for Error {}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Storage(e)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Format(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;
fn invalid(reason: &'static str) -> Error {
    Error::Refused(reason)
}
