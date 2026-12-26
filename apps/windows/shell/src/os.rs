//! Native-only capabilities. Never export credential methods as Tauri commands.
//! The trusted host binds a selected profile/identity epoch before calling them.

#[path = "os/credentials.rs"]
mod credentials;
#[path = "os/desktop.rs"]
mod desktop;
#[path = "os/device.rs"]
mod device;
#[path = "os/notifications.rs"]
mod notifications;
#[path = "os/prompts.rs"]
mod prompts;
#[path = "os/tray.rs"]
pub(crate) mod tray;

pub use credentials::{
    cache_key, cleanup, forget_login, forget_session, forget_session_matching, proxy_settings_key,
    read_login, read_session, save_verified, write_login, write_session,
};
pub use desktop::{DesktopEvent, DesktopReason, DesktopState, OsMonitor};

/// Real interactive desktop observation, independent of a withdrawn WebView authorization lease.
/// Native exit confirmations need this even after lock_visibility has revoked every private page.
#[cfg(feature = "standalone")]
pub(crate) fn desktop_unlocked() -> bool {
    desktop::current_desktop() == DesktopState::Unlocked
}
pub use device::device_facts;
pub use notifications::{
    NotificationRuntime, ToastSubmission, notification_audio_allowed, notification_diagnostics,
    notification_facts, notification_installer_mode, open_notification_settings,
    play_notification_cue, withdraw_all_notifications, withdraw_notification,
};
pub(crate) use notifications::{
    ToastActivation, ToastButtons, ToastCard, ToastCategory, notification_language,
    notification_unlocked, present_conditional_notification, present_notification,
};
pub use prompts::{prompt_code, prompt_login};
