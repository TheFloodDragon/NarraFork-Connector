//! Native-only Android adapter for the shared download job. No WebView interface or file path.
use crate::{ffi, DownloadState};
use jni::{
    jni_sig, jni_str,
    objects::{JByteArray, JObject},
    sys::{jboolean, jbyteArray, jint, jlong},
    Env, EnvUnowned, Outcome,
};
use std::{
    ptr,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const LIMIT: u64 = crate::MAX_DOWNLOAD_BYTES;

fn read(env: &Env, array: JByteArray, max: usize) -> Option<Zeroizing<String>> {
    if !(1..=max).contains(&array.len(env).ok()?) {
        return None;
    }
    let bytes = Zeroizing::new(env.convert_byte_array(array).ok()?);
    Some(Zeroizing::new(std::str::from_utf8(&bytes).ok()?.to_owned()))
}

/// Legacy routing boolean is kept for ABI compatibility. The shared parser determines the
/// actual closed download kind. The host owns the scratch FD and runs this call off the UI.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_narrafork_connector_CoreBindings_receiveAttachment<'local>(
    mut env: EnvUnowned<'local>,
    _receiver: JObject<'local>,
    handle: jlong,
    server: JByteArray<'local>,
    epoch: jlong,
    profile: JByteArray<'local>,
    target: JByteArray<'local>,
    _ticket: jboolean,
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
                let profile = read(env, profile, 41)?;
                let raw = read(env, target, 8192)?;
                let engine = ffi::lookup(handle as u64)?;
                let file = crate::downloads::scratch_file(fd).ok()?;
                let mut alive = || {
                    env.call_method(&live, jni_str!("get"), jni_sig!("()Z"), &[])
                        .and_then(|v| v.z())
                        .unwrap_or(false)
                };
                if !alive() {
                    return None;
                }
                let job = engine
                    .start_download(&id, epoch as u64, &profile, &raw, file, LIMIT)
                    .ok()?;
                struct Release<'a>(&'a crate::Engine, u64);
                impl Drop for Release<'_> {
                    fn drop(&mut self) {
                        let _ = self.0.release_download(self.1);
                    }
                }
                let _release = Release(&engine, job);
                let deadline = Instant::now() + Duration::from_secs(90);
                while alive() && Instant::now() < deadline {
                    let state = engine.wait_download(job, Duration::from_millis(50)).ok()?;
                    match state.state {
                        DownloadState::Ready => {
                            if !alive() {
                                return None;
                            }
                            return Some(
                                env.byte_array_from_slice(state.filename.as_bytes())
                                    .ok()?
                                    .into_raw(),
                            );
                        }
                        DownloadState::Failed
                        | DownloadState::Cancelled
                        | DownloadState::Completed => return None,
                        DownloadState::Queued | DownloadState::Receiving => (),
                    }
                }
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
