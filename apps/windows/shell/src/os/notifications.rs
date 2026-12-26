use super::desktop::{DesktopState, current_desktop};
use serde::Serialize;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::{
    io,
    sync::atomic::{AtomicU8, Ordering},
};
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{
    NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotificationMode,
    ToastNotifier,
};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::WinRT::{
    RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize,
};
use windows::Win32::UI::Shell::ShellExecuteW as shell_execute_uri;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, HSTRING};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::*;

#[path = "notifications/activation.rs"]
mod activation;
#[path = "notifications/audio_permission.rs"]
mod audio_permission;
#[path = "notifications/card.rs"]
mod card;
#[path = "notifications/identity.rs"]
mod identity;
pub use activation::NotificationRuntime;
pub(crate) use card::{
    Activation as ToastActivation, Buttons as ToastButtons, Card as ToastCard,
    Category as ToastCategory,
};
// Must match the Tauri overlays and installer/notification.nsh for each product.
#[cfg(not(feature = "standalone"))]
const AUMID: &str = "app.narrafork.connector";
#[cfg(feature = "standalone")]
const AUMID: &str = "app.narrafork.connector.standalone";
#[cfg(not(feature = "standalone"))]
const CLASS_TEXT: &str = "{6DAFD726-F00D-4025-8A44-C4D8C5FD7449}";
#[cfg(feature = "standalone")]
const CLASS_TEXT: &str = "{F8026E70-84F0-48C7-B5B8-01AE5E6F0C05}";
#[cfg(not(feature = "standalone"))]
const CLSID: GUID = GUID::from_u128(0x6dafd726_f00d_4025_8a44_c4d8c5fd7449);
#[cfg(feature = "standalone")]
const CLSID: GUID = GUID::from_u128(0xf8026e70_84f0_48c7_b5b8_01ae5e6f0c05);
#[cfg(not(feature = "standalone"))]
const PRODUCT_NAME: &str = "NarraFork Connector";
#[cfg(feature = "standalone")]
const PRODUCT_NAME: &str = "NarraFork Connector Standalone";
static READY: AtomicU8 = AtomicU8::new(0); // absent -> registering -> class registered

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "notification identity or platform unavailable",
    )
}
fn platform(e: windows::core::Error) -> io::Error {
    io::Error::other(format!(
        "Windows notification error 0x{:08x}",
        e.code().0 as u32
    ))
}

struct RtApartment(std::marker::PhantomData<std::rc::Rc<()>>);
impl RtApartment {
    fn enter() -> io::Result<Self> {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self(std::marker::PhantomData)),
            Err(e) if e.code() == RPC_E_CHANGED_MODE => {
                unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }
                    .map(|_| Self(std::marker::PhantomData))
                    .map_err(platform)
            }
            Err(e) => Err(platform(e)),
        }
    }
}
impl Drop for RtApartment {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

fn tags(v: &str) -> io::Result<(&str, &str)> {
    if !card::valid_action(v) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid local action",
        ));
    }
    Ok(v.split_at(16)) // Tag and Group are each limited to 16 characters on older Windows.
}
fn system_advice() -> Option<bool> {
    let mut state = 0;
    let hr = unsafe { SHQueryUserNotificationState(&mut state) };
    shell_advice(hr, state)
}

fn notifier() -> io::Result<ToastNotifier> {
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID)).map_err(platform)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationPermission {
    Enabled,
    DisabledForApplication,
    DisabledForUser,
    DisabledByGroupPolicy,
    DisabledByManifest,
}
impl NotificationPermission {
    fn allowed(self) -> bool {
        self == Self::Enabled
    }
}
fn permission(n: &ToastNotifier) -> Option<bool> {
    setting(n.Setting().ok()?)
}
fn permission_setting(value: NotificationSetting) -> Option<NotificationPermission> {
    match value {
        NotificationSetting::Enabled => Some(NotificationPermission::Enabled),
        NotificationSetting::DisabledForApplication => {
            Some(NotificationPermission::DisabledForApplication)
        }
        NotificationSetting::DisabledForUser => Some(NotificationPermission::DisabledForUser),
        NotificationSetting::DisabledByGroupPolicy => {
            Some(NotificationPermission::DisabledByGroupPolicy)
        }
        NotificationSetting::DisabledByManifest => Some(NotificationPermission::DisabledByManifest),
        _ => None,
    }
}
fn setting(value: NotificationSetting) -> Option<bool> {
    permission_setting(value).map(NotificationPermission::allowed)
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationFacts {
    pub elevated: Option<bool>,
    /// The installed Start menu shortcut, AUMID and COM activator match this executable.
    pub identity_valid: Option<bool>,
    /// Shell interruption advice, not the per-app notification permission or DND setting.
    pub system_interruptible: Option<bool>,
    pub app_permission: Option<bool>,
    /// Present only when the permission query ran; each disabled state retains its OS reason.
    pub permission_state: Option<NotificationPermission>,
    pub native_delivery_enabled: bool,
    /// The in-process COM activation runtime, distinct from the installed application identity.
    pub cold_activation_registered: bool,
}

fn elevated() -> Option<bool> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0
        || token.is_null()
    {
        return None;
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut end = 0;
    let len = size_of::<TOKEN_ELEVATION>() as u32;
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            len,
            &mut end,
        )
    };
    (ok != 0 && end == len).then_some(elevation.TokenIsElevated != 0)
}

fn shell_advice(hr: i32, state: QUERY_USER_NOTIFICATION_STATE) -> Option<bool> {
    if hr != 0 {
        return None;
    }
    match state {
        QUNS_ACCEPTS_NOTIFICATIONS => Some(true),
        QUNS_NOT_PRESENT
        | QUNS_BUSY
        | QUNS_RUNNING_D3D_FULL_SCREEN
        | QUNS_PRESENTATION_MODE
        | QUNS_QUIET_TIME
        | QUNS_APP => Some(false),
        _ => None,
    }
}

pub fn notification_facts() -> NotificationFacts {
    snapshot(false)
}

/// Check the installed identity even if activation failed, but only on an explicit diagnostic read.
pub fn notification_diagnostics() -> NotificationFacts {
    snapshot(true)
}

fn snapshot(inspect_install: bool) -> NotificationFacts {
    let elevated = elevated();
    let ready = READY.load(Ordering::Acquire) == 2;
    let mut identity_valid = None;
    let mut permission_state = None;
    if elevated == Some(false)
        && (ready || inspect_install)
        && let Ok(_rt) = RtApartment::enter()
    {
        identity_valid = Some(identity::verify(false).is_ok());
        if ready && identity_valid == Some(true) {
            permission_state = notifier()
                .ok()
                .and_then(|n| n.Setting().ok())
                .and_then(permission_setting);
        }
    }
    let registered = ready && identity_valid == Some(true);
    let app_permission = permission_state.map(NotificationPermission::allowed);
    NotificationFacts {
        elevated,
        identity_valid,
        system_interruptible: system_advice(),
        app_permission,
        permission_state,
        native_delivery_enabled: registered && app_permission == Some(true),
        cold_activation_registered: registered,
    }
}

/// Opens only Windows' built-in notification settings page. No caller-provided URI is accepted.
pub fn open_notification_settings() -> io::Result<()> {
    let opened = unsafe {
        shell_execute_uri(
            None,
            windows::core::w!("open"),
            windows::core::w!("ms-settings:notifications"),
            windows::core::PCWSTR::null(),
            windows::core::PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if opened.0 as usize <= 32 {
        return Err(io::Error::other(
            "Windows notification settings unavailable",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ToastSubmission {
    Submitted,
    Suppressed,
}

fn content(id: &str, projection: &crate::notices::ToastContent) -> io::Result<String> {
    tags(id)?;
    projection
        .xml(id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid local action"))
}
pub(crate) fn notification_unlocked() -> bool {
    current_desktop() == DesktopState::Unlocked
}

pub(crate) fn notification_language(preference: Option<&str>) -> bool {
    match preference {
        Some("zh-CN") => true,
        Some("en") => false,
        _ => {
            // The low ten bits are the primary language ID (LANG_CHINESE = 4).
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetUserDefaultUILanguage() -> u16;
            }
            unsafe { GetUserDefaultUILanguage() & 0x03ff == 4 }
        }
    }
}

/// A successful Show does not mean that the OS allows an audible interruption.
/// On systems without a readable DND mode, visual toasts still work; audio fails closed.
pub fn notification_audio_allowed() -> bool {
    let facts = notification_facts();
    facts.native_delivery_enabled
        && facts.system_interruptible == Some(true)
        && current_desktop() == DesktopState::Unlocked
        && audio_permission::user_allows_sound()
        && RtApartment::enter().is_ok_and(|_rt| {
            ToastNotificationManager::GetDefault()
                .and_then(|m| m.NotificationMode())
                .is_ok_and(|m| m == ToastNotificationMode::Unrestricted)
        })
}

/// Synchronous WinMM playback of host-generated PCM; used only on the audio worker.
pub fn play_notification_cue(cue: crate::notices::Cue) -> bool {
    use windows_sys::Win32::Media::Audio::{
        PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_NOSTOP, SND_SYNC, SND_SYSTEM,
    };
    // Never hand this length-less Windows API a buffer constructed by the caller.
    let wave = cue.wave();
    unsafe {
        PlaySoundW(
            wave.as_ptr().cast(),
            null_mut(),
            SND_MEMORY | SND_SYNC | SND_NODEFAULT | SND_NOSTOP | SND_SYSTEM,
        ) != 0
    }
}

/// Submitted only means Show returned success. Windows can still defer or suppress display.
pub(crate) fn present_notification(card: &ToastCard<'_>) -> io::Result<ToastSubmission> {
    submit_notification(card.action, &card.xml(), false)
}
pub(crate) fn present_conditional_notification(
    action: &str,
    projection: &crate::notices::ToastContent,
    view: Option<&str>,
) -> io::Result<ToastSubmission> {
    let mut xml = content(action, projection)?;
    if let Some(view) = view {
        if !card::valid_action(view) || view == action {
            return Err(denied());
        }
        xml = xml.replacen(
            &format!("launch=\"{action}\""),
            &format!("launch=\"{action}:{view}\""),
            1,
        );
    }
    submit_notification(action, &xml, projection.quiet)
}
fn submit_notification(action: &str, xml: &str, quiet: bool) -> io::Result<ToastSubmission> {
    let (tag, group) = tags(action)?;
    if READY.load(Ordering::Acquire) != 2 || elevated() != Some(false) {
        return Ok(ToastSubmission::Suppressed);
    }
    let _rt = RtApartment::enter()?;
    if identity::verify(false).is_err() {
        return Ok(ToastSubmission::Suppressed);
    }
    let notifier = notifier()?;
    if permission(&notifier) != Some(true)
        || (!quiet && system_advice() != Some(true))
        || current_desktop() != DesktopState::Unlocked
    {
        return Ok(ToastSubmission::Suppressed);
    }
    let doc = XmlDocument::new().map_err(platform)?;
    doc.LoadXml(&HSTRING::from(xml)).map_err(platform)?;
    let toast = ToastNotification::CreateToastNotification(&doc).map_err(platform)?;
    toast.SetTag(&HSTRING::from(tag)).map_err(platform)?;
    toast.SetGroup(&HSTRING::from(group)).map_err(platform)?;
    toast.SetSuppressPopup(quiet).map_err(platform)?;
    notifier.Show(&toast).map_err(platform)?;
    Ok(ToastSubmission::Submitted)
}
/// Withdrawal is not gated by permission, visibility, focus or desktop lock.
pub fn withdraw_notification(action_id: &str) -> io::Result<()> {
    let (tag, group) = tags(action_id)?;
    identity::registered_exe()?;
    let _rt = RtApartment::enter()?;
    ToastNotificationManager::History()
        .and_then(|h| {
            h.RemoveGroupedTagWithId(
                &HSTRING::from(tag),
                &HSTRING::from(group),
                &HSTRING::from(AUMID),
            )
        })
        .map_err(platform)
}
pub fn withdraw_all_notifications() -> io::Result<()> {
    identity::registered_exe()?;
    let _rt = RtApartment::enter()?;
    ToastNotificationManager::History()
        .and_then(|h| h.ClearWithId(&HSTRING::from(AUMID)))
        .map_err(platform)
}

/// Only two fixed installer modes. Never accepts a path, URL, activation ID or notice payload.
pub fn notification_installer_mode() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next()?;
    if mode != "--nf-prepare-toast" && mode != "--nf-clear-toasts" {
        return None;
    }
    if args.next().is_some() {
        return Some(2);
    }
    let result = if mode == "--nf-clear-toasts" {
        withdraw_all_notifications()
    } else {
        RtApartment::enter().and_then(|_rt| identity::verify(true))
    };
    Some(if result.is_ok() { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::notifications::card::valid_action;
    #[test]
    fn shell_and_token_facts_do_not_enable_delivery() {
        assert_eq!(shell_advice(0, QUNS_ACCEPTS_NOTIFICATIONS), Some(true));
        assert_eq!(shell_advice(0, QUNS_PRESENTATION_MODE), Some(false));
        assert_eq!(shell_advice(-1, QUNS_ACCEPTS_NOTIFICATIONS), None);
        assert_eq!(shell_advice(0, 999), None);
        let f = notification_facts();
        assert!(
            f.app_permission.is_none()
                && !f.native_delivery_enabled
                && !f.cold_activation_registered
        );
    }

    #[test]
    fn every_os_denial_and_unknown_setting_remains_blocked() {
        assert_eq!(setting(NotificationSetting::Enabled), Some(true));
        for setting_code in [
            NotificationSetting::DisabledForApplication,
            NotificationSetting::DisabledForUser,
            NotificationSetting::DisabledByGroupPolicy,
            NotificationSetting::DisabledByManifest,
        ] {
            assert_eq!(setting(setting_code), Some(false));
        }
        assert_eq!(setting(NotificationSetting(20)), None);
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            present_notification(
                &ToastCard::new(id, ToastCategory::Done, false, "b".repeat(32)).unwrap()
            )
            .unwrap(),
            ToastSubmission::Suppressed
        );
        assert!(
            ToastCard::new(
                "https://example.org",
                ToastCategory::Done,
                false,
                "b".repeat(32)
            )
            .is_none()
        );
    }

    #[test]
    fn local_actions_require_exactly_32_lowercase_hex_bytes() {
        let id = "0123456789abcdefedcba98765432100";
        assert!(valid_action(id));
        let (tag, group) = tags(id).unwrap();
        assert_eq!((tag.len(), group.len()), (16, 16));
        for bad in [
            id[..31].to_owned(),
            format!("{id}0"),
            id.to_ascii_uppercase(),
            "g".repeat(32),
            "é".repeat(16),
        ] {
            assert!(!valid_action(&bad));
            assert!(tags(&bad).is_err());
        }
    }

    #[test]
    fn real_winrt_toast_has_fixed_text_and_only_an_opaque_identifier() {
        let _rt = RtApartment::enter().unwrap();
        let id = "0123456789abcdefedcba98765432100";
        let (tag, group) = tags(id).unwrap();
        assert_eq!((tag.len(), group.len()), (16, 16));
        assert_eq!(format!("{tag}{group}"), id);
        let xml = content(id, &crate::notices::ToastContent::default()).unwrap();
        let doc = XmlDocument::new().unwrap();
        doc.LoadXml(&HSTRING::from(&xml)).unwrap();
        let toast = ToastNotification::CreateToastNotification(&doc).unwrap();
        toast.SetTag(&HSTRING::from(tag)).unwrap();
        toast.SetGroup(&HSTRING::from(group)).unwrap();
        assert_eq!(toast.Tag().unwrap().to_string(), tag);
        assert_eq!(toast.Group().unwrap().to_string(), group);
        assert!(xml.contains(r#"activationType="foreground""#) && xml.contains(r#"silent="true""#));
        assert!(!xml.contains("protocol") && !xml.contains("http") && !xml.contains("<actions"));
        assert_eq!(xml.matches("<audio").count(), 1);
        for bad in [
            "a",
            "0123456789ABCDEFedcba98765432100",
            "https://example.org/x",
            "<action/>",
            "0123456789abcdefedcba98765432100 extra",
        ] {
            assert!(content(bad, &crate::notices::ToastContent::default()).is_err());
        }
        let mut card = ToastCard::new(id, ToastCategory::Permission, true, "c".repeat(32)).unwrap();
        card.enable_buttons("Read #01234567", std::time::Instant::now(), || {
            uuid::Uuid::new_v4().simple().to_string()
        });
        let xml = card.xml();
        assert_eq!(xml.matches("<action ").count(), 2);
        doc.LoadXml(&HSTRING::from(xml)).unwrap();
        ToastNotification::CreateToastNotification(&doc).unwrap();
        // Deliberately do not call Show here: creating a toast is not delivery evidence.
    }
}
