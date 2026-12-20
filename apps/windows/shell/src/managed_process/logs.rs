//! Bounded pipe decoding. Log assertions are hints; they never establish process/socket ownership.
use super::platform;
use serde_json::Value;
use std::{fs::File, path::PathBuf};

pub(super) enum Event {
    Listener {
        port: u16,
        host: Option<std::net::IpAddr>,
        tls: bool,
        startup: bool,
    },
    Lock(u32),
    Replacement {
        pid: u32,
        version: String,
        image: PathBuf,
    },
    OtherInstance,
}
pub(super) struct Pipe {
    file: File,
    pending: Vec<u8>,
    discarded: bool,
    ended: bool,
}
impl Pipe {
    pub(super) fn new(file: File) -> Self {
        Self {
            file,
            pending: Vec::new(),
            discarded: false,
            ended: false,
        }
    }
    pub(super) fn lines(&mut self) -> Result<Vec<String>, String> {
        if self.ended {
            return Ok(Vec::new());
        }
        let mut lines = Vec::new();
        let mut bytes = [0u8; 4096];
        for _ in 0..32 {
            match platform::read_pipe(&mut self.file, &mut bytes)? {
                Some(0) => break,
                Some(count) => {
                    for &byte in &bytes[..count] {
                        if byte == b'\n' {
                            if !self.discarded && !self.pending.is_empty() {
                                lines.push(
                                    String::from_utf8_lossy(&self.pending)
                                        .trim_end_matches('\r')
                                        .to_owned(),
                                );
                            }
                            self.pending.clear();
                            self.discarded = false;
                        } else if !self.discarded {
                            if self.pending.len() >= 16384 {
                                self.pending.clear();
                                self.discarded = true;
                            } else {
                                self.pending.push(byte);
                            }
                        }
                    }
                }
                None => {
                    self.ended = true;
                    if !self.discarded && !self.pending.is_empty() {
                        lines.push(String::from_utf8_lossy(&self.pending).to_string());
                    }
                    self.pending.clear();
                    break;
                }
            }
        }
        Ok(lines)
    }
}

pub(super) fn parse(line: &str) -> Option<Event> {
    let json = serde_json::from_str::<Value>(line).ok();
    let message = json
        .as_ref()
        .and_then(|v| v.get("msg"))
        .and_then(Value::as_str)
        .unwrap_or(line);
    if message.contains("Update replacement server spawned after scheduled drain") {
        let value = json.as_ref()?;
        let pid = u32::try_from(value.get("replacementPid")?.as_u64()?)
            .ok()
            .filter(|p| *p != 0)?;
        let version = value.get("targetVersion")?.as_str()?.to_owned();
        if version.len() > 128 {
            return None;
        }
        let image = PathBuf::from(value.get("newExecPath")?.as_str()?);
        return Some(Event::Replacement {
            pid,
            version,
            image,
        });
    }
    if message.contains("NarraFork is already running; opening it") {
        return Some(Event::OtherInstance);
    }
    if let Some((_, rest)) = message.split_once("Another NarraFork process (pid ") {
        if let Some((pid, rest)) = rest.split_once(')') {
            if rest.starts_with(" is already using") {
                return pid.parse::<u32>().ok().filter(|p| *p != 0).map(Event::Lock);
            }
        }
    }
    let (rest, startup) = if let Some((_, rest)) = message.split_once("running on ") {
        (rest, false)
    } else if let Some((_, rest)) = message.split_once("startup page on ") {
        (rest, true)
    } else {
        return None;
    };
    let (rest, tls) = if let Some(rest) = rest.strip_prefix("http://") {
        (rest, false)
    } else if let Some(rest) = rest.strip_prefix("https://") {
        (rest, true)
    } else {
        return None;
    };
    let authority = rest
        .split(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\\'))
        .next()?;
    let (_, port) = authority.rsplit_once(':')?;
    port.parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .map(|port| Event::Listener {
            port,
            host: json
                .as_ref()
                .and_then(|v| v.get("listenHost")?.as_str()?.parse().ok()),
            tls,
            startup,
        })
}
