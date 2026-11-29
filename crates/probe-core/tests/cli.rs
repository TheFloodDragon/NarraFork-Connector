use std::{
    ffi::OsStr,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

use serde_json::Value;

fn cli(args: &[&OsStr], input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_connector-probe"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/protocol")
        .join(name)
}

#[test]
fn file_and_stdin_have_identical_one_line_reports() {
    let file = fixture("b-block.json");
    let file_result = cli(&[file.as_os_str()], b"");
    assert_eq!(file_result.status.code(), Some(0));
    assert!(file_result.stderr.is_empty());
    assert_eq!(file_result.stdout.split(|b| *b == b'\n').count(), 2);
    let value: Value = serde_json::from_slice(&file_result.stdout).unwrap();
    assert_eq!(value["classification"], "b_blocks");
    for args in [&[][..], &[OsStr::new("-")][..]] {
        let piped = cli(
            args,
            include_bytes!("../../../fixtures/protocol/b-block.json"),
        );
        assert_eq!(piped.status.code(), Some(0));
        assert!(piped.stderr.is_empty());
        assert_eq!(piped.stdout, file_result.stdout);
    }
    let denied = cli(&[fixture("subscribe-denied.json").as_os_str()], b"");
    assert_eq!(denied.status.code(), Some(0));
    assert_eq!(
        serde_json::from_slice::<Value>(&denied.stdout).unwrap()["classification"],
        "access_denied"
    );
}

#[test]
fn cli_errors_never_echo_paths_payloads_or_unknown_arguments() {
    for (args, input, code, message) in [
        (
            vec![],
            &b"secret-sentinel-a"[..],
            2,
            "invalid_or_not_anonymous",
        ),
        (
            vec![OsStr::new("--secret-sentinel-b")],
            &b""[..],
            2,
            "usage_error",
        ),
        (
            vec![OsStr::new("secret-sentinel-c"), OsStr::new("extra")],
            &b""[..],
            2,
            "usage_error",
        ),
        (
            vec![OsStr::new("https://example.invalid/?secret-sentinel-d")],
            &b""[..],
            2,
            "usage_error",
        ),
        (
            vec![OsStr::new(r"\\unreachable.invalid\secret-sentinel-e")],
            &b""[..],
            2,
            "usage_error",
        ),
        (
            vec![OsStr::new("absent/secret-sentinel-f")],
            &b""[..],
            1,
            "io_error",
        ),
    ] {
        let out = cli(&args, input);
        assert_eq!(out.status.code(), Some(code));
        assert!(out.stdout.is_empty());
        assert_eq!(
            std::str::from_utf8(&out.stderr).unwrap().trim_end(),
            message
        );
    }
}

#[test]
fn help_and_non_file_input_are_explicit() {
    let help = cli(&[OsStr::new("--help")], b"");
    assert_eq!(help.status.code(), Some(0));
    assert!(help.stderr.is_empty());
    assert!(std::str::from_utf8(&help.stdout)
        .unwrap()
        .contains("connector-probe [FILE|-]"));
    let dir = cli(&[OsStr::new(env!("CARGO_MANIFEST_DIR"))], b"");
    assert_eq!(dir.status.code(), Some(1));
    assert!(dir.stdout.is_empty());
}
