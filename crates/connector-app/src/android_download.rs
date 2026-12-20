//! Native-only Android attachment sink. No dispatcher, WebView interface, user file path, or
//! independently supplied proxy. The JNI caller runs off the main thread and owns the scratch FD.
use crate::{ffi, Engine, Server};
use connector_service::download::{Ticket, TicketEvent};
use jni::{
    jni_sig, jni_str,
    objects::{JByteArray, JObject},
    sys::{jboolean, jbyteArray, jint, jlong, JNI_TRUE},
    Env, EnvUnowned, Outcome,
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::MetadataExt,
    ptr,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const LIMIT: u64 = 64 * 1024 * 1024;

struct Sink {
    file: File,
    remaining: u64,
}

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let n = self.file.write(bytes)?;
        self.remaining -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn binding(engine: &Engine, id: &str, epoch: u64, profile: &str, url: &str) -> Option<Server> {
    if engine.closed.load(Ordering::Acquire) {
        return None;
    }
    // Reuse the web reservation check, not a native login or a selected-but-unopened server.
    let mut registry = engine.registry.lock().ok()?;
    let server = registry.existing_web(id, epoch).ok()?;
    let records = registry.list().ok()?;
    if server.profile != profile
        || !url.starts_with(&server.url)
        || records.iter().any(|other| {
            other.id != id
                && other.url.len() >= server.url.len()
                && url.starts_with(other.url.trim_end_matches('/'))
                && matches!(
                    url.as_bytes().get(other.url.trim_end_matches('/').len()),
                    Some(b'/' | b'?') | None
                )
        })
    {
        return None;
    }
    Some(server)
}

fn read(env: &Env, array: JByteArray, max: usize) -> Option<Zeroizing<String>> {
    if !(1..=max).contains(&array.len(env).ok()?) {
        return None;
    }
    let bytes = Zeroizing::new(env.convert_byte_array(array).ok()?);
    Some(Zeroizing::new(std::str::from_utf8(&bytes).ok()?.to_owned()))
}

/// No Java object or local JNI reference crosses to the transport thread. A null result means
/// rejection/cancellation and never authorizes retry. A successful result is a filename hint only.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_narrafork_connector_CoreBindings_receiveAttachment<'local>(
    mut env: EnvUnowned<'local>,
    _receiver: JObject<'local>,
    handle: jlong,
    server: JByteArray<'local>,
    epoch: jlong,
    profile: JByteArray<'local>,
    target: JByteArray<'local>,
    ticket: jboolean,
    fd: jint,
    live: JObject<'local>,
) -> jbyteArray {
    if env.as_raw().is_null() || fd < 0 || handle <= 0 || epoch <= 0 || live.as_raw().is_null() {
        return ptr::null_mut();
    }
    match env
        .with_env(|env| -> jni::errors::Result<jbyteArray> {
            let result = (|| -> Option<jbyteArray> {
                let id = read(env, server, 32)?;
                let profile = read(env, profile, 32)?;
                let raw = read(env, target, 8192)?;
                let engine = ffi::lookup(handle as u64)?;
                let current = || binding(&engine, &id, epoch as u64, &profile, &raw);
                let server = current()?;
                let transfer = if ticket == JNI_TRUE {
                    Ticket::parse(&server.url, &raw)?
                } else {
                    Ticket::public_file(&server.url, &raw)?
                };
                // Re-open, don't consume, the caller's private, unlinked, empty regular file.
                // No truncation and no creation; a named or already populated file is never written.
                let file = OpenOptions::new()
                    .write(true)
                    .open(format!("/proc/self/fd/{fd}"))
                    .ok()?;
                let stat = file.metadata().ok()?;
                if !stat.is_file() || stat.nlink() != 0 || stat.len() != 0 {
                    return None;
                }
                let mut sink = Some(Sink {
                    file,
                    remaining: LIMIT,
                });
                let mut alive = || {
                    !engine.closed.load(Ordering::Acquire)
                        && env
                            .call_method(&live, jni_str!("get"), jni_sig!("()Z"), &[])
                            .and_then(|v| v.z())
                            .unwrap_or(false)
                };
                if !alive() {
                    return None;
                }
                let reader = transfer
                    .start_with_credentials(
                        engine.active_proxy().clone(),
                        engine.active_proxy_credentials().ok()?.cloned(),
                    )
                    .ok()?;
                let deadline = Instant::now() + Duration::from_secs(90);
                let mut filename = None;
                while alive() && Instant::now() < deadline {
                    match reader.wait(Duration::from_millis(50)).ok()? {
                        Some(TicketEvent::Headers(meta, gate)) => {
                            if meta.total.is_some_and(|size| size > LIMIT)
                                || !alive()
                                || current()? != server
                            {
                                return None;
                            }
                            filename = meta.filename;
                            gate.accept(sink.take()?).ok()?;
                        }
                        Some(TicketEvent::End(result)) => {
                            result.ok()?;
                            if sink.is_some() || !alive() || current()? != server {
                                return None;
                            }
                            let hint = filename.as_deref().unwrap_or("");
                            return Some(
                                env.byte_array_from_slice(hint.as_bytes()).ok()?.into_raw(),
                            );
                        }
                        None => (),
                    }
                }
                // TicketReader drops and cancels its transport on every exit path.
                None
            })();
            Ok(result.unwrap_or(ptr::null_mut()))
        })
        .into_outcome()
    {
        Outcome::Ok(value) => value,
        _ => ptr::null_mut(),
    }
}
