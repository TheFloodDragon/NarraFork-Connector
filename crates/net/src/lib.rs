//! Native, selected-instance transport. No generic dispatcher, URL fetcher, cookie jar or background login.
//! One `Network` belongs to the trusted host process. Persisted binding/epoch CAS and OS vault consent
//! belong to the host. Nothing here is evidence of platform or deployed-server conformance.
#![deny(unsafe_code)] // Only the checked, synchronous HarmonyOS verification FFI opts in.

mod auth;
#[cfg(any(windows, target_os = "android", test))]
pub mod download;
#[cfg(any(test, all(debug_assertions, feature = "test-fixtures")))]
pub mod fixtures;
mod http;
mod lifecycle;
#[cfg(any(target_env = "ohos", all(test, windows)))]
mod ohos;
mod pool;
mod proxy;
mod routes;
mod tls;
mod ws;

pub use auth::{
    AuthOutcome, MfaChallenge, MfaMethod, Password, Probe, SessionToken, VerificationCode, Verified,
};
pub use connector_profile_scope::Endpoint;
pub use http::ReadReply;
pub use lifecycle::{LegacyWsPolicy, Network, PermissionDecision, Server};
use lifecycle::{Lifetime, SocketSlot};
pub use proxy::{ProxyConfig, ProxyCredentials};
pub use routes::*;
#[cfg(target_os = "android")]
pub use tls::init_android_verifier;
pub use ws::*;

/// Loss is never proof of natural expiry. In particular TOKEN_EXPIRED also covers revocation on A/B.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFailure {
    Unknown,
    AmbiguousSessionExpiry,
    InvalidSession,
    CredentialsRejected,
    ChallengeRejected,
}

/// Closed, bounded diagnostics: never include response bodies, user input, TLS messages or request URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetError {
    InvalidInput,
    Cancelled,
    Timeout,
    Tls,
    Offline,
    Protocol,
    Limit,
    Busy,
    Redirect,
    Forbidden,
    NotFound,
    ProxyAuth,
    Conflict,
    ServiceUnavailable,
    WrongContentType,
    UnsupportedPlatform,
    PolicyDenied,
    AccountMismatch,
    NotVerified,
    RequiresProbe,
    PostgresUnsupported,
    Unauthorized(AuthFailure),
    RateLimited { retry_after_secs: u64 },
    HttpStatus(u16),
}
impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for NetError {}

#[cfg(test)]
mod network_tests;
#[cfg(test)]
mod tests;
