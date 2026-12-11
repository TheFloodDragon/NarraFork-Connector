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

pub use credentials::{
    cache_key, cleanup, forget_login, forget_session, proxy_settings_key, read_login, read_session,
    write_login, write_session,
};
pub use desktop::{DesktopEvent, DesktopReason, DesktopState, OsMonitor};
pub use device::device_facts;
pub use notifications::{
    NotificationRuntime, ToastSubmission, notification_facts, notification_installer_mode,
    present_notification, withdraw_all_notifications, withdraw_notification,
};
pub use prompts::{prompt_code, prompt_login};
