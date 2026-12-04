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
        "model.js",
        "network.js",
        "panes.js",
        "policy.js",
        "reader.js",
        "workbench.js",
        "workbench.css",
        "LICENSE",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(files, allowed);
    assert!(icons > 0);
}
