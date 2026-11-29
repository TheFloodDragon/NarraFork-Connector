#![forbid(unsafe_code)]

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, Write},
    process::ExitCode,
};

use connector_probe_core::{analyze_reader, InputError};

const HELP: &str = "Usage: connector-probe [FILE|-]\nReads one anonymized connector-probe/1 JSON file, or stdin if omitted or '-'.\nNo HTTP, WebSocket, credential or raw capture input. Maximum: 262144 bytes, 64 events.\nExit 0: classified (including unknown/denied); 1: I/O error; 2: invalid input or usage.";

// Never report a caller-supplied filename, argument, JSON key, or parser/I/O message.
fn fail(code: u8, reason: &str) -> ExitCode {
    let _ = writeln!(io::stderr().lock(), "{reason}");
    ExitCode::from(code)
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let arg = args.next();
    if args.next().is_some() {
        return fail(2, "usage_error");
    }
    let result = match arg.as_deref() {
        Some(s) if s == OsStr::new("--help") || s == OsStr::new("-h") => {
            return if writeln!(io::stdout().lock(), "{HELP}").is_ok() {
                ExitCode::SUCCESS
            } else {
                fail(1, "io_error")
            };
        }
        None => analyze_reader(io::stdin().lock()),
        Some(s) if s == OsStr::new("-") => analyze_reader(io::stdin().lock()),
        Some(path) => {
            let spelling = path.to_string_lossy();
            if spelling.starts_with('-')
                || spelling.contains("://")
                || spelling.starts_with("//")
                || spelling.starts_with(r"\\")
            {
                return fail(2, "usage_error");
            }
            // Avoid opening named pipes/devices in file mode. Pipes are supported on stdin.
            match fs::metadata(path) {
                Ok(meta) if meta.is_file() => (),
                _ => return fail(1, "io_error"),
            }
            fs::File::open(path)
                .map_err(|_| InputError::Io)
                .and_then(analyze_reader)
        }
    };
    match result {
        Ok(report) => {
            let mut out = io::stdout().lock();
            if serde_json::to_writer(&mut out, &report).is_err()
                || out.write_all(b"\n").is_err()
                || out.flush().is_err()
            {
                fail(1, "io_error")
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => fail(if e == InputError::Io { 1 } else { 2 }, &e.to_string()),
    }
}
