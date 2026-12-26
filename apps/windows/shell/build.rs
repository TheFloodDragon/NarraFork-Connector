use std::{env, fs, path::Path};

fn stage_ui() -> Result<(), Box<dyn std::error::Error>> {
    let source = Path::new("../../ui");
    let output = std::path::PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR unavailable")?)
        .join("local-manager-ui-v1");
    // The shared source directory also contains test fixtures. Never bundle them or let
    // accidental additions become executable resources of the privileged local origin.
    if output.exists() {
        fs::remove_dir_all(&output)?;
    }
    fs::create_dir_all(output.join("icons"))?;
    let copy = |relative: &Path| -> std::io::Result<()> {
        let from = source.join(relative);
        if !fs::symlink_metadata(&from)?.file_type().is_file() {
            return Err(std::io::Error::other("management asset is not a file"));
        }
        fs::copy(&from, output.join(relative))?;
        println!("cargo:rerun-if-changed={}", from.display());
        Ok(())
    };
    for name in [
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
    ] {
        copy(Path::new(name))?;
    }
    let icons = source.join("icons");
    println!("cargo:rerun-if-changed={}", icons.display());
    if !fs::symlink_metadata(&icons)?.file_type().is_dir() {
        return Err("invalid UI icon directory".into());
    }
    for entry in fs::read_dir(&icons)? {
        let e = entry?;
        if e.path().extension().is_some_and(|s| s == "svg") {
            copy(&Path::new("icons").join(e.file_name()))?;
        }
    }
    let mut overlay: serde_json::Value =
        serde_json::from_str(&env::var("TAURI_CONFIG").unwrap_or_else(|_| "{}".into()))?;
    let standalone = env::var_os("CARGO_FEATURE_STANDALONE").is_some();
    if standalone != (overlay["identifier"] == "app.narrafork.connector.standalone") {
        return Err(
            "the standalone feature and Standalone Tauri configuration must be used together"
                .into(),
        );
    }
    // A bare Windows drive path also parses as a c: URL and Tauri then embeds nothing.
    // The Files variant is unambiguous; codegen walks its one directory using that directory as prefix.
    overlay["build"]["frontendDist"] =
        serde_json::json!([output.to_str().ok_or("non UTF-8 asset path")?]);
    println!("cargo:rustc-env=TAURI_CONFIG={overlay}");
    Ok(())
}
fn gnu_loader() -> Result<(), Box<dyn std::error::Error>> {
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        return Ok(());
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH")?.as_str() {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return Err("unsupported Windows architecture".into()),
    };
    let (dll_hash, lib_hash) = if arch == "x64" {
        (
            "86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5",
            "bfc8ccaaa056be95243a5b66a827e5849d2bb39676fca4dcc2053796d8e15c6d",
        )
    } else {
        (
            "a0de1844933a10c898f833771a85f0ab9a0e3c745d4715f63d2d9730f9416025",
            "d70271daa44507865ca0696cd1c1ede5e58e694eec74cb2d06e17dbbe205e9a2",
        )
    };
    use sha2::{Digest, Sha256};
    let root = std::path::PathBuf::from(
        env::var_os("CARGO_HOME")
            .or_else(|| {
                env::var_os("USERPROFILE").map(|p| Path::new(&p).join(".cargo").into_os_string())
            })
            .ok_or("Cargo registry path missing")?,
    );
    let out = std::path::PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR unavailable")?);
    let supplied = env::var_os("CONNECTOR_WEBVIEW2_LIB_DIR").map(std::path::PathBuf::from);
    let dirs = if let Some(p) = supplied {
        vec![p]
    } else {
        fs::read_dir(root.join("registry/src"))?
            .flatten()
            .map(|d| d.path().join("webview2-com-sys-0.39.1").join(arch))
            .collect()
    };
    for d in dirs {
        let (Ok(dll), Ok(lib)) = (
            fs::read(d.join("WebView2Loader.dll")),
            fs::read(d.join("WebView2Loader.dll.lib")),
        ) else {
            continue;
        };
        let hex = |data: &[u8]| {
            Sha256::digest(data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        if hex(&dll) != dll_hash || hex(&lib) != lib_hash {
            continue;
        }
        let import = out.join("libWebView2Loader.dll.a");
        if fs::read(&import).ok().as_deref() != Some(lib.as_slice()) {
            fs::write(import, lib)?;
        }
        println!("cargo:rustc-link-search=native={}", out.display());
        let target = out.join("WebView2Loader.dll");
        if fs::read(&target).ok().as_deref() != Some(dll.as_slice()) {
            fs::write(target, dll)?;
        }
        println!("cargo:rerun-if-env-changed=CONNECTOR_WEBVIEW2_LIB_DIR");
        return Ok(());
    }
    Err("verified GNU WebView2 loader unavailable; specify its locked architecture directory with CONNECTOR_WEBVIEW2_LIB_DIR".into())
}
fn main() {
    gnu_loader().expect("verified GNU development loader");
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(&["connector"])),
    )
    .expect("Windows application manifest and local-only capability");
    stage_ui().expect("bundled management asset allowlist");
}
