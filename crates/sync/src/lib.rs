//! First-party, read-only narrator windows. Call on the native worker that owns the verified
//! identity. No network, WebView, credentials, raw-event persistence, or write commands here.
//! Each host must discard its previously rendered view on lock, lease expiry, scope change,
//! or access denial. Reacquire a view after resume; the projection is not an access token.
//!
//! ```no_run
//! use connector_sync::{AccessClass, HttpWindow, Identity, PageKey, ReaderView, Session, SyncError};
//!
//! // The native worker has already verified the chosen mount and `/me`. This example
//! // intentionally has no evidence of private ownership, so it never persists the body.
//! fn read_window(
//!     identity: Identity, narrator: &str, now: impl Fn() -> i64,
//!     get: impl FnOnce(&str, u8) -> Result<(Vec<u8>, Option<String>), SyncError>,
//! ) -> Result<ReaderView, SyncError> {
//!     let mut session = Session::memory(identity);
//!     let pane = session.open(narrator, AccessClass::OnlineOnly, now())?;
//!     let ticket = session.begin_read(&pane, PageKey::Tail, now())?;
//!     let request = ticket.request();
//!     let (body, cache_control) = get(&request.narrator_id, request.limit)?;
//!     session.finish_read(&ticket, HttpWindow::ok(&body, cache_control.as_deref()), now())?;
//!     session.view(&pane, PageKey::Tail, now(), true)
//! }
//! ```
#![forbid(unsafe_code)]
mod model;
pub mod online;
pub mod scheduler;
mod session;
pub mod store;
mod wire;
pub use model::{
    AccessClass, Identity, PageKey, Protocol, ReaderBlock, ReaderRow, ReaderStatus, ReaderView,
    Role,
};
pub use session::*;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum SyncError {
    Invalid,
    Stale,
    Locked,
    Denied,
    Offline,
    Busy,
    NoEarlierPage,
    Unsupported,
    NeedsRefresh,
    BackPressure,
    RateLimited,
    Storage,
    Expired,
    Exhausted,
}
impl core::fmt::Display for SyncError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:?}", self)
    }
}
impl std::error::Error for SyncError {}
