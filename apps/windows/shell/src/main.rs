#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod auth;
mod lifecycle;
mod native;
mod network;
mod notices;
mod os;
#[cfg(test)]
mod packaging_tests;
mod partition;
mod preload;
mod workspace;
mod workspace_actions;

fn startup_error() {
    // The error window does not include remote text, URLs, paths or secrets.
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let text: Vec<u16> = "Connector could not start. Close other copies and verify that WebView2 and the local profile directory are available.\0".encode_utf16().collect();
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
    if app::run().is_err() {
        startup_error();
        std::process::exit(1);
    }
}
