#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod auth;
#[cfg(feature = "standalone")]
mod bootstrap;
#[cfg(feature = "standalone")]
mod hosted;
mod lifecycle;
#[cfg(feature = "standalone")]
mod managed_process;
mod native;
mod network;
mod notices;
mod os;
#[cfg(test)]
mod packaging_tests;
mod partition;
mod preload;
mod profile;
#[cfg(all(test, feature = "standalone"))]
mod standalone_tests;
mod workspace;
mod workspace_actions;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupStage {
    Host,
    Worker,
    RuntimeConfiguration,
    Runtime,
    ProfileRoot,
    Profiles,
    Core,
    Network,
    Desktop,
    ManagerCreate,
    ManagerVerify,
    ManagerEnvironment,
    ManagerUserData,
    ManagerReportedDirectory,
    ManagerExpectedDirectory,
    ManagerDirectory,
    ManagerSettings,
    ManagerZoom,
    ManagerNavigate,
    ManagerShow,
    Ui,
}

impl StartupStage {
    fn id(self) -> &'static str {
        match self {
            Self::Host => "HOST",
            Self::Worker => "WORKER",
            Self::RuntimeConfiguration => "RUNTIME_CONFIGURATION",
            Self::Runtime => "RUNTIME",
            Self::ProfileRoot => "PROFILE_ROOT",
            Self::Profiles => "PROFILES",
            Self::Core => "LOCAL_STATE",
            Self::Network => "NETWORK",
            Self::Desktop => "DESKTOP",
            Self::ManagerCreate => "MANAGER_CREATE",
            Self::ManagerVerify => "MANAGER_VERIFY",
            Self::ManagerEnvironment => "MANAGER_ENVIRONMENT",
            Self::ManagerUserData => "MANAGER_USER_DATA",
            Self::ManagerReportedDirectory => "MANAGER_REPORTED_DIRECTORY",
            Self::ManagerExpectedDirectory => "MANAGER_EXPECTED_DIRECTORY",
            Self::ManagerDirectory => "MANAGER_DIRECTORY",
            Self::ManagerSettings => "MANAGER_SETTINGS",
            Self::ManagerZoom => "MANAGER_ZOOM",
            Self::ManagerNavigate => "MANAGER_NAVIGATE",
            Self::ManagerShow => "MANAGER_SHOW",
            Self::Ui => "UI_DISPATCH",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupReason {
    Unavailable,
    UnsafeConfiguration,
    AlreadyRunning,
    Unverified,
    MissingRuntime,
    OutdatedRuntime,
    PermissionDenied,
    Unsupported,
    DirectoryMismatch,
}

impl StartupReason {
    fn id(self) -> &'static str {
        match self {
            Self::Unavailable => "UNAVAILABLE",
            Self::UnsafeConfiguration => "UNSAFE_CONFIGURATION",
            Self::AlreadyRunning => "ALREADY_RUNNING",
            Self::Unverified => "UNVERIFIED",
            Self::MissingRuntime => "MISSING_RUNTIME",
            Self::OutdatedRuntime => "OUTDATED_RUNTIME",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::Unsupported => "UNSUPPORTED",
            Self::DirectoryMismatch => "DIRECTORY_MISMATCH",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupCode {
    Win32(i32),
    HResult(i32),
}

impl std::fmt::Display for StartupCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Win32(code) => write!(f, "Win32: {code}"),
            Self::HResult(code) => write!(f, "HRESULT: 0x{:08X}", *code as u32),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupCheck {
    RelativePath,
    ReparsePoint,
    NotDirectory,
    ParentTraversal,
    InvalidComponent,
}

impl StartupCheck {
    fn id(self) -> &'static str {
        match self {
            Self::RelativePath => "NON_ABSOLUTE_PATH",
            Self::ReparsePoint => "REPARSE_POINT",
            Self::NotDirectory => "NOT_A_DIRECTORY",
            Self::ParentTraversal => "PARENT_TRAVERSAL",
            Self::InvalidComponent => "INVALID_PATH_COMPONENT",
        }
    }
}

impl std::fmt::Display for StartupCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id())
    }
}

impl std::error::Error for StartupCheck {}

/// Only fixed categories and numeric codes can cross the startup error boundary.
/// Never retain an exception's Display/Debug text, path, URL or credential.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StartupFailure {
    stage: StartupStage,
    reason: StartupReason,
    code: Option<StartupCode>,
    check: Option<StartupCheck>,
}

impl StartupFailure {
    pub(crate) fn new(stage: StartupStage, reason: StartupReason) -> Self {
        Self {
            stage,
            reason,
            code: None,
            check: None,
        }
    }

    pub(crate) fn with_code(mut self, code: StartupCode) -> Self {
        self.code = Some(code);
        self
    }

    pub(crate) fn with_check(mut self, check: StartupCheck) -> Self {
        self.check = Some(check);
        self
    }

    pub(crate) fn is_already_running(self) -> bool {
        self.stage == StartupStage::Profiles && self.reason == StartupReason::AlreadyRunning
    }

    pub(crate) fn local(stage: StartupStage, code: &str) -> Self {
        use StartupReason as Reason;
        use StartupStage as Stage;
        let (stage, reason) = match code {
            "unsafeWebViewConfiguration" | "WEBVIEW_RUNTIME_OVERRIDE" => {
                (Stage::RuntimeConfiguration, Reason::UnsafeConfiguration)
            }
            "profileRootUnavailable" => (Stage::ProfileRoot, Reason::Unavailable),
            "hostAlreadyRunning" => (Stage::Profiles, Reason::AlreadyRunning),
            "profileCleanupPending" | "PROFILE_DIRECTORY_UNAVAILABLE" => {
                (Stage::Profiles, Reason::Unavailable)
            }
            "PROFILE_DIRECTORY_UNSAFE" => (Stage::Profiles, Reason::UnsafeConfiguration),
            "desktopMonitorUnavailable" | "noRecoverySurface" => {
                (Stage::Desktop, Reason::Unavailable)
            }
            "managerUnavailable" => (Stage::ManagerCreate, Reason::Unavailable),
            "unverifiedManager" => (Stage::ManagerVerify, Reason::Unverified),
            "uiUnavailable" => (Stage::Ui, Reason::Unavailable),
            "hostUnavailable" => (Stage::Host, Reason::Unavailable),
            _ => (stage, Reason::Unavailable),
        };
        Self::new(stage, reason)
    }

    pub(crate) fn capture(
        stage: StartupStage,
        reason: StartupReason,
        error: &(dyn std::error::Error + 'static),
    ) -> Self {
        let mut failure = Self::new(stage, reason);
        let mut source = Some(error);
        // Bound traversal even if an error implementation has a cyclic source chain.
        for _ in 0..8 {
            let Some(error) = source else {
                break;
            };
            if let Some(typed) = error.downcast_ref::<Self>() {
                return *typed;
            }
            if failure.code.is_none() {
                if let Some(error) = error.downcast_ref::<std::io::Error>() {
                    failure.code = error.raw_os_error().map(StartupCode::Win32);
                } else if let Some(error) = error.downcast_ref::<windows::core::Error>() {
                    failure.code = Some(StartupCode::HResult(error.code().0));
                }
            }
            source = error.source();
        }
        failure
    }

    fn advice(self) -> (&'static str, &'static str) {
        use StartupReason as Reason;
        use StartupStage as Stage;
        if self.reason == Reason::AlreadyRunning {
            return (
                "已有实例占用本机配置。请从托盘打开已有实例，或完全退出后再试。",
                "Another instance holds the local profile. Open it from the tray, or fully exit it before retrying.",
            );
        }
        if self.stage == Stage::ProfileRoot && self.reason == Reason::DirectoryMismatch {
            return (
                "独立版数据目录与初始化记录不符。请确认原磁盘已连接，所选目录和身份标记已恢复。请勿删除已有数据。",
                "The Standalone data folder does not match the saved location. Reconnect the original drive and restore the selected folder and its identity marker. Keep existing data.",
            );
        }
        if let Some(check) = self.check {
            return match check {
                StartupCheck::ReparsePoint => (
                    "应用数据目录含链接或挂载点，已停止写入以保护数据。请核对目录设置，保留已有文件和数据库。",
                    "An application data directory is a link or mount point. Writes were blocked to protect data; check the directory configuration and keep existing files.",
                ),
                StartupCheck::NotDirectory => (
                    "应用数据路径中有一项不是目录。请核对目录设置，保留已有文件和数据库，不要删除或覆盖它们。",
                    "An item in the application data path is not a directory. Check the directory configuration; do not delete or overwrite existing files.",
                ),
                _ => (
                    "应用数据路径不是受支持的绝对路径，或含未解析的目录分量。请核对目录设置，不要清除已有数据。",
                    "The application data path is not a supported absolute path or contains unresolved components. Check the directory configuration; do not clear existing data.",
                ),
            };
        }
        match self.stage {
            Stage::RuntimeConfiguration => (
                "WebView2 配置被环境或系统策略覆盖。请核对相关配置；不要删除本机数据。",
                "An environment or system policy overrides WebView2 configuration. Check that configuration; do not delete local data.",
            ),
            Stage::Runtime => (
                "请安装或更新同架构的 Microsoft Edge WebView2 Runtime（132 或更高版本），或使用完整的 standard/baseline 安装器。",
                "Install or update the matching Microsoft Edge WebView2 Runtime (132 or later), or use the complete standard/baseline installer.",
            ),
            Stage::ProfileRoot | Stage::Profiles | Stage::Core => (
                "本机配置或状态存储不可用。请检查目录权限与磁盘空间，保留现有配置和数据库。",
                "Local profile or state storage is unavailable. Check directory permissions and free space; keep existing data.",
            ),
            Stage::Network => (
                "无法读取生效网络配置。请检查代理配置及系统凭据存储，保留现有设置。",
                "The active network configuration could not be read. Check proxy configuration and the system credential store; keep existing settings.",
            ),
            Stage::Desktop => (
                "无法确认交互桌面或恢复入口。请在已解锁的本机桌面重试，并记录下方错误码。",
                "The interactive desktop or recovery surface could not be verified. Retry on an unlocked local desktop and record the code below.",
            ),
            Stage::ManagerCreate
            | Stage::ManagerVerify
            | Stage::ManagerEnvironment
            | Stage::ManagerUserData
            | Stage::ManagerReportedDirectory
            | Stage::ManagerExpectedDirectory
            | Stage::ManagerDirectory
            | Stage::ManagerSettings
            | Stage::ManagerZoom
            | Stage::ManagerNavigate
            | Stage::ManagerShow => (
                "管理窗口创建或校验失败。请确认 WebView2 Runtime 可用，并记录下方阶段与错误码；不要清除配置目录。",
                "The manager window could not be created or verified. Check WebView2 Runtime and record the stage and code below; do not clear the profile.",
            ),
            _ => (
                "宿主初始化失败。请使用完整开发包重试，并提供下方阶段与错误码。",
                "Host initialization failed. Retry with the complete development package and report the stage and code below.",
            ),
        }
    }

    fn message(self) -> String {
        let (zh, en) = self.advice();
        let code = self
            .code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "未取得数值错误码 / No numeric code available".into());
        let check = self
            .check
            .map(|check| format!("\n目录校验 / Directory check: {check}"))
            .unwrap_or_default();
        format!(
            "NarraFork Connector 无法启动。\n{zh}\n\n启动阶段 / Stage: {}\n错误类别 / Category: {}\n{code}{check}\n\nConnector could not start.\n{en}",
            self.stage.id(),
            self.reason.id(),
        )
    }
}

impl From<&str> for StartupFailure {
    fn from(code: &str) -> Self {
        Self::local(StartupStage::Host, code)
    }
}

impl From<String> for StartupFailure {
    fn from(code: String) -> Self {
        Self::from(code.as_str())
    }
}

impl std::fmt::Display for StartupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.stage.id(), self.reason.id())?;
        if let Some(code) = self.code {
            write!(f, " ({code})")?;
        }
        if let Some(check) = self.check {
            write!(f, " [{check}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for StartupFailure {}

fn startup_error(failure: &StartupFailure) {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "NarraFork Connector startup failure: {failure}"
    );
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let text: Vec<u16> = failure.message().encode_utf16().chain(Some(0)).collect();
        let title: Vec<u16> = "NarraFork Connector\0".encode_utf16().collect();
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn main() {
    if let Some(code) = os::notification_installer_mode() {
        std::process::exit(code);
    }
    if let Err(failure) = app::run() {
        startup_error(&failure);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn hresult_is_displayed_as_a_fixed_width_hex_code() {
        let failure =
            StartupFailure::new(StartupStage::ManagerSettings, StartupReason::Unsupported)
                .with_code(StartupCode::HResult(0x8007_0005u32 as i32));
        assert!(failure.message().contains("MANAGER_SETTINGS"));
        assert!(failure.message().contains("HRESULT: 0x80070005"));
    }

    #[test]
    fn source_cycles_are_bounded_and_never_displayed() {
        #[derive(Debug)]
        struct Cycle;
        impl std::fmt::Display for Cycle {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "private cyclic exception")
            }
        }
        impl std::error::Error for Cycle {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(self)
            }
        }
        let failure =
            StartupFailure::capture(StartupStage::Host, StartupReason::Unavailable, &Cycle);
        assert_eq!(
            failure,
            StartupFailure::new(StartupStage::Host, StartupReason::Unavailable)
        );
        assert!(!failure.message().contains("private"));
    }

    #[test]
    fn only_a_profile_lock_failure_can_reopen_an_instance() {
        assert!(
            StartupFailure::new(StartupStage::Profiles, StartupReason::AlreadyRunning)
                .is_already_running()
        );
        assert!(
            !StartupFailure::new(StartupStage::Profiles, StartupReason::PermissionDenied)
                .is_already_running()
        );
        assert!(
            !StartupFailure::new(StartupStage::Host, StartupReason::AlreadyRunning)
                .is_already_running()
        );
    }

    #[test]
    fn unknown_error_text_never_reaches_the_dialog() {
        let secret = "https://private.invalid/?password=secret C:\\Users\\private\\profile";
        let failure = StartupFailure::local(StartupStage::Core, secret);
        let message = failure.message();
        assert!(message.contains("LOCAL_STATE"));
        for value in ["private.invalid", "password=secret", "C:\\Users"] {
            assert!(!message.contains(value));
            assert!(!failure.to_string().contains(value));
        }
    }

    #[test]
    fn os_error_preserves_only_the_numeric_code() {
        let failure = StartupFailure::capture(
            StartupStage::Profiles,
            StartupReason::PermissionDenied,
            &std::io::Error::from_raw_os_error(5),
        );
        assert_eq!(failure.code, Some(StartupCode::Win32(5)));
        assert!(failure.message().contains("Win32: 5"));
        assert!(!failure.message().contains("ALREADY_RUNNING"));
    }

    #[test]
    fn typed_error_keeps_its_phase_through_a_wrapper() {
        #[derive(Debug)]
        struct Wrapper(StartupFailure);
        impl std::fmt::Display for Wrapper {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "private wrapper details")
            }
        }
        impl std::error::Error for Wrapper {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let original = StartupFailure::new(StartupStage::Worker, StartupReason::Unavailable)
            .with_code(StartupCode::Win32(8));
        let failure = StartupFailure::capture(
            StartupStage::Host,
            StartupReason::Unavailable,
            &Wrapper(original),
        );
        assert_eq!(failure, original);
        assert!(!failure.message().contains("private wrapper details"));
    }
}
