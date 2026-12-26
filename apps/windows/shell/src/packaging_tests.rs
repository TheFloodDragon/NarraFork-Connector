#[test]
fn release_origin_contains_only_known_manager_assets() {
    let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let mut files = std::collections::BTreeSet::new();
    let mut icons = 0;
    for (key, _) in context.assets().iter() {
        let path = key.strip_prefix('/').unwrap_or(&key);
        if let Some(icon) = path.strip_prefix("icons/") {
            assert!(!icon.contains('/') && icon.ends_with(".svg"));
            icons += 1;
        } else {
            files.insert(path.to_owned());
        }
    }
    let allowed: std::collections::BTreeSet<String> = [
        "index.html",
        "mobile-host.js",
        "model.js",
        "account.js",
        "network.js",
        "panes.js",
        "policy.js",
        "settings.css",
        "reader.js",
        "hosted.js",
        "workbench.js",
        "workbench.css",
        "desktop-tabs.js",
        "desktop-tabs.css",
        "downloads.js",
        "downloads.css",
        "shortcuts.js",
        "shortcuts.css",
        "LICENSE",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(files, allowed);
    assert!(icons > 0);
}

#[test]
fn baseline_uses_a_separate_offline_hook_and_shared_current_user_identity() {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let windows = &config["bundle"]["windows"];
    assert_eq!(windows["webviewInstallMode"]["type"], "skip");
    assert!(windows.get("minimumWebview2Version").is_none());
    assert_eq!(windows["nsis"]["installMode"], "currentUser");
    assert_eq!(windows["nsis"]["installerHooks"], "installer/hooks.nsh");
    let gate = include_str!("../installer/baseline.nsh");
    assert!(gate.contains("!define NF_BASELINE"));
    let hooks = include_str!("../installer/hooks.nsh");
    let offline = hooks
        .split("!ifdef NF_BASELINE")
        .nth(2)
        .unwrap()
        .split("!else")
        .next()
        .unwrap();
    assert!(offline.contains("/silent /install"));
    assert!(offline.contains("!insertmacro NF_CheckEngine"));
    assert!(!offline.to_ascii_lowercase().contains("bootstrapper"));
    assert!(hooks.contains("${IsNativeAMD64}") && hooks.contains("${IsNativeARM64}"));
    assert!(hooks.contains("\"132.0.0.0\"") && hooks.contains("/oname=WebView2Loader.dll"));
}
