use super::*;

fn no_prompt() -> Result<Option<PathBuf>, StartupFailure> {
    panic!("existing data must never be redirected by a new prompt")
}

#[test]
fn cancel_has_no_disk_side_effects_and_default_does_not_need_a_locator() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".narrafork");
    let root = home.join(".connector");
    assert_eq!(open(&root, || Ok(None)).unwrap(), None);
    assert!(!home.exists());
    let paths = open(&root, || Ok(Some(home.clone()))).unwrap().unwrap();
    assert_eq!(paths.root, root);
    assert!(!home.join(LOCATOR).exists());
    assert!(!home.join(".connector-init.lock").exists());
    assert_eq!(open(&root, no_prompt).unwrap(), Some(paths));
}

#[test]
fn existing_default_is_used_without_overwriting_legacy_data() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".narrafork/.connector");
    fs::create_dir_all(root.join("server-data")).unwrap();
    let canary = root.join("server-data/settings.json");
    fs::write(&canary, b"legacy").unwrap();
    assert_eq!(open(&root, no_prompt).unwrap().unwrap().root, root);
    assert_eq!(fs::read(canary).unwrap(), b"legacy");
}

#[test]
fn custom_folder_preserves_the_entire_layout_and_detects_a_missing_or_replaced_store() {
    let temp = tempfile::tempdir().unwrap();
    let default = temp.path().join(".narrafork/.connector");
    let parent = temp.path().join("本地 数据");
    fs::create_dir(&parent).unwrap();
    let paths = open(&default, || Ok(Some(parent.clone())))
        .unwrap()
        .unwrap();
    assert_eq!(paths.root, parent.join(".connector"));
    for child in [
        &paths.core,
        &paths.webview,
        &paths.server_home,
        &paths.workspaces,
        &paths.downloads,
        &paths.logs,
        &paths.updates,
        &paths.runtime.join("versions"),
    ] {
        assert!(child.starts_with(&paths.root) && child.is_dir());
    }
    assert_eq!(open(&default, no_prompt).unwrap(), Some(paths.clone()));
    fs::rename(&paths.root, parent.join("previous")).unwrap();
    assert!(open(&default, no_prompt).is_err());
    assert!(!paths.root.exists());
    fs::create_dir(&paths.root).unwrap();
    fs::write(paths.root.join(MARKER), "0".repeat(32)).unwrap();
    assert!(open(&default, no_prompt).is_err());
    assert!(!paths.client.exists() && !default.exists());
}

#[test]
fn never_adopts_unrelated_custom_data_or_falls_back_on_corrupt_locator() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".narrafork");
    let default = home.join(".connector");
    let parent = temp.path().join("other");
    fs::create_dir_all(parent.join(".connector")).unwrap();
    fs::write(parent.join(".connector/hosted.json"), "untouched").unwrap();
    assert!(open(&default, || Ok(Some(parent.clone()))).is_err());
    assert!(!home.join(LOCATOR).exists());
    assert!(!parent.join(".connector/client").exists());
    for bad in [
        "{}",
        "not json",
        r#"{"parent":"..","id":"0123456789abcdef0123456789abcdef"}"#,
    ] {
        fs::write(home.join(LOCATOR), bad).unwrap();
        assert!(open(&default, no_prompt).is_err());
        assert!(!default.exists());
    }
}

#[test]
fn rejects_ambiguous_paths_and_rechecks_after_the_picker_returns() {
    for path in [
        r"relative",
        r"C:\folder\..",
        r"\\server\share\folder",
        r"\\?\C:\folder",
        r"C:\invalid:stream",
        r"C:\folder. ",
    ] {
        assert_eq!(custom_root(Path::new(path)).unwrap_err(), invalid());
    }
    let temp = tempfile::tempdir().unwrap();
    let default = temp.path().join(".narrafork/.connector");
    let winner = temp.path().join("earlier");
    let second = temp.path().join("later");
    fs::create_dir(&winner).unwrap();
    fs::create_dir(&second).unwrap();
    let paths = open(&default, || {
        open(&default, || Ok(Some(winner.clone())))?;
        Ok(Some(second.clone()))
    })
    .unwrap()
    .unwrap();
    assert_eq!(paths.root, winner.join(".connector"));
    assert!(!second.join(".connector").exists());
}

#[test]
fn validating_a_picker_choice_leaves_no_probe_files_or_product_data() {
    let dir = tempfile::tempdir().unwrap();
    assert!(selectable(dir.path()).unwrap());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    let root = dir.path().join(".connector");
    fs::create_dir(&root).unwrap();
    assert!(selectable(dir.path()).unwrap());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    fs::write(root.join("other.txt"), "preserve").unwrap();
    assert!(!selectable(dir.path()).unwrap());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
}
