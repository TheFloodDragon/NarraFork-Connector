use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};

#[test]
fn cancelled_or_invalid_install_never_stages_or_opens_the_network() {
    let root = tempfile::tempdir().unwrap();
    let runtime = root.path().join("runtime");
    let downloads = root.path().join("downloads");
    for (source, cancelled, expected) in [
        ("github", true, "bootstrapCancelled"),
        ("official", true, "bootstrapCancelled"),
        ("other", false, "bootstrapInvalidSource"),
    ] {
        let result = install(
            &runtime,
            &downloads,
            source,
            &AtomicBool::new(cancelled),
            |_, _| unreachable!(),
        );
        assert_eq!(result.unwrap_err(), expected);
        assert!(!runtime.exists() && !downloads.exists());
    }
}

#[test]
fn cleanup_only_removes_interrupted_staging_and_obeys_the_exclusive_lease() {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join(".nf-bootstrap-other");
    fs::create_dir(&keep).unwrap();
    let interrupted = dir
        .path()
        .join(format!("{PARTIAL_PREFIX}{}", "a".repeat(32)));
    fs::create_dir(&interrupted).unwrap();
    fs::write(interrupted.join("payload.part"), "unfinished").unwrap();
    let lease = download_lease(dir.path()).unwrap();
    assert_eq!(download_lease(dir.path()).unwrap_err(), "bootstrapBusy");
    clean_interrupted(dir.path()).unwrap();
    assert!(keep.exists() && !interrupted.exists());
    let staged = Staged::new(dir.path()).unwrap();
    let staged_path = staged.path.clone();
    drop(staged);
    assert!(!staged_path.exists());
    drop(lease);
    assert!(download_lease(dir.path()).is_ok());
}

#[test]
fn cold_install_rechecks_both_digests_and_machine_before_eligibility() {
    let runtime = tempfile::tempdir().unwrap();
    let platform = platform().unwrap();
    let (suffix, machine) = if platform == "win-arm64" {
        ("arm64", 0xaa64u16)
    } else {
        ("x64-baseline", 0x8664u16)
    };
    // A header fixture only. No image is ever executed by the installer.
    let mut data = [0u8; 512];
    data[..2].copy_from_slice(b"MZ");
    data[60..64].copy_from_slice(&128u32.to_le_bytes());
    data[128..132].copy_from_slice(b"PE\0\0");
    data[132..134].copy_from_slice(&machine.to_le_bytes());
    data[148..150].copy_from_slice(&240u16.to_le_bytes());
    data[150] = 2;
    data[152..154].copy_from_slice(&0x20bu16.to_le_bytes());
    data[220] = 3;
    let release = InstalledRelease {
        schema_version: 1,
        version: MINIMUM_VERSION.into(),
        platform: platform.into(),
        filename: format!("narrafork-{MINIMUM_VERSION}-windows-{suffix}.exe"),
        size: data.len() as u64,
        sha256: Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        sha512: STANDARD.encode(Sha512::digest(data)),
        source: "github".into(),
        prerelease: true,
    };
    let dir = runtime
        .path()
        .join("versions")
        .join(directory_name(&release));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(&release.filename);
    fs::write(&file, data).unwrap();
    write_receipt(&dir, &release).unwrap();
    assert_eq!(installed(runtime.path()).unwrap(), Some(file.clone()));
    let other = if platform == "win-arm64" {
        "win-x64-baseline"
    } else {
        "win-arm64"
    };
    assert_eq!(
        verify_pe(&mut File::open(&file).unwrap(), other, release.size).unwrap_err(),
        "bootstrapArchitectureMismatch"
    );
    let hash = Sha256::digest(data);
    assert_eq!(
        compare_hashes(&release, &hash, &[0; 64]).unwrap_err(),
        "bootstrapChecksumMismatch"
    );
    data[511] = 1;
    fs::write(&file, data).unwrap();
    assert_eq!(
        installed(runtime.path()).unwrap_err(),
        "bootstrapChecksumMismatch"
    );
}
