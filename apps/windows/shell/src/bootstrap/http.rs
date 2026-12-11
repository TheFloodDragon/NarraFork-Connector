//! Synchronous, fixed-purpose WinHTTP client. No shell/curl subprocess, credentials,
//! cookies, automatic redirects, TLS bypass or renderer-owned network request.
//! Blocking network operations have finite 5-second phase timeouts; cancellation
//! is checked before/after every operation and each 64-KiB body read.
use super::{CHUNK_BYTES, check_cancel};
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    sync::atomic::AtomicBool,
    time::Instant,
};
use url::Url;
use windows_sys::Win32::{Foundation::GetLastError, Networking::WinHttp::*};

#[derive(Clone, Copy)]
pub(super) enum Origin {
    GithubIndex,
    GithubAsset,
    Official,
}
struct Handle(*mut c_void);
impl Handle {
    fn new(value: *mut c_void) -> Result<Self, &'static str> {
        if value.is_null() {
            Err("bootstrapNetworkFailed")
        } else {
            Ok(Self(value))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

pub(super) struct Client<'a> {
    session: Handle,
    cancel: &'a AtomicBool,
    deadline: Instant,
}
impl<'a> Client<'a> {
    pub(super) fn new(cancel: &'a AtomicBool, deadline: Instant) -> Result<Self, &'static str> {
        check_cancel(cancel)?;
        let agent = wide("NarraFork-Connector-Standalone/0.1");
        let session = Handle::new(unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            )
        })?;
        let client = Self {
            session,
            cancel,
            deadline,
        };
        client
            .operation(unsafe { WinHttpSetTimeouts(client.session.0, 5000, 5000, 5000, 5000) })?;
        // Retain the Windows trust store and normal certificate-name/date checks.
        // No pre-TLS-1.2 downgrade. Windows 11 is the product's target baseline.
        client.option(
            client.session.0,
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        )?;
        Ok(client)
    }

    fn check(&self) -> Result<(), &'static str> {
        check_cancel(self.cancel)?;
        if Instant::now() >= self.deadline {
            Err("bootstrapNetworkTimeout")
        } else {
            Ok(())
        }
    }
    fn operation(&self, result: i32) -> Result<(), &'static str> {
        self.check()?;
        if result == 0 {
            Err("bootstrapNetworkFailed")
        } else {
            Ok(())
        }
    }
    fn option(&self, handle: *mut c_void, name: u32, value: u32) -> Result<(), &'static str> {
        self.operation(unsafe {
            WinHttpSetOption(
                handle,
                name,
                &value as *const u32 as *const c_void,
                size_of::<u32>() as u32,
            )
        })
    }

    pub(super) fn get(&self, raw: &str, origin: Origin) -> Result<Response<'_>, &'static str> {
        let mut url = Url::parse(raw).map_err(|_| "bootstrapUntrustedSource")?;
        trusted(&url, origin, true)?;
        for redirects in 0..=5 {
            self.check()?;
            let host = wide(url.host_str().ok_or("bootstrapUntrustedSource")?);
            let connection =
                Handle::new(unsafe { WinHttpConnect(self.session.0, host.as_ptr(), 443, 0) })?;
            let path = match url.query() {
                Some(query) => format!("{}?{query}", url.path()),
                None => url.path().to_owned(),
            };
            let path = wide(&path);
            let method = wide("GET");
            let request = Handle::new(unsafe {
                WinHttpOpenRequest(
                    connection.0,
                    method.as_ptr(),
                    path.as_ptr(),
                    null(),
                    null(),
                    null(),
                    WINHTTP_FLAG_SECURE,
                )
            })?;
            // Authentication is unnecessary for these public downloads. Disable
            // both cookie jars and challenge handling, including integrated auth.
            self.option(
                request.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_REDIRECTS
                    | WINHTTP_DISABLE_COOKIES
                    | WINHTTP_DISABLE_AUTHENTICATION,
            )?;
            self.option(
                request.0,
                WINHTTP_OPTION_AUTOLOGON_POLICY,
                WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
            )?;
            let headers = wide(
                "Accept: application/octet-stream, application/json\r\nAccept-Encoding: identity\r\n",
            );
            self.check()?;
            self.operation(unsafe {
                WinHttpSendRequest(
                    request.0,
                    headers.as_ptr(),
                    (headers.len() - 1) as u32,
                    null(),
                    0,
                    0,
                    0,
                )
            })?;
            self.check()?;
            self.operation(unsafe { WinHttpReceiveResponse(request.0, null_mut()) })?;
            let status = header(&request, WINHTTP_QUERY_STATUS_CODE)?
                .ok_or("bootstrapInvalidResponse")?
                .parse::<u16>()
                .map_err(|_| "bootstrapInvalidResponse")?;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if redirects == 5 {
                    return Err("bootstrapUntrustedSource");
                }
                let location =
                    header(&request, WINHTTP_QUERY_LOCATION)?.ok_or("bootstrapInvalidResponse")?;
                if location.len() > 8192 || location.contains(['\r', '\n', '\0']) {
                    return Err("bootstrapUntrustedSource");
                }
                url = url
                    .join(&location)
                    .map_err(|_| "bootstrapUntrustedSource")?;
                trusted(&url, origin, false)?;
                // Response/request/connection are dropped, without reading the
                // redirect body; neither cookies nor referrers cross the hop.
                continue;
            }
            match status {
                200 => {}
                429 => return Err("bootstrapRateLimited"),
                403 | 404 | 410 | 503 => return Err("bootstrapSourceUnavailable"),
                _ => return Err("bootstrapNetworkFailed"),
            }
            if header(&request, WINHTTP_QUERY_CONTENT_ENCODING)?
                .is_some_and(|encoding| !encoding.trim().eq_ignore_ascii_case("identity"))
            {
                return Err("bootstrapInvalidResponse");
            }
            let length = header(&request, WINHTTP_QUERY_CONTENT_LENGTH)?
                .map(|length| {
                    if length.is_empty() || !length.bytes().all(|byte| byte.is_ascii_digit()) {
                        return Err("bootstrapInvalidResponse");
                    }
                    length
                        .parse::<u64>()
                        .map_err(|_| "bootstrapInvalidResponse")
                })
                .transpose()?;
            self.check()?;
            return Ok(Response {
                request,
                _connection: connection,
                _session: &self.session,
                cancel: self.cancel,
                deadline: self.deadline,
                length,
            });
        }
        Err("bootstrapUntrustedSource")
    }

    pub(super) fn bytes(
        &self,
        raw: &str,
        origin: Origin,
        maximum: usize,
    ) -> Result<Vec<u8>, &'static str> {
        let mut response = self.get(raw, origin)?;
        if response
            .length
            .is_some_and(|length| length > maximum as u64)
        {
            return Err("bootstrapInvalidMetadata");
        }
        let mut output = Vec::new();
        let mut buffer = [0u8; CHUNK_BYTES];
        loop {
            let read = response.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            if output
                .len()
                .checked_add(read)
                .is_none_or(|length| length > maximum)
            {
                return Err("bootstrapInvalidMetadata");
            }
            output.extend_from_slice(&buffer[..read]);
        }
        if response
            .length
            .is_some_and(|length| length != output.len() as u64)
        {
            return Err("bootstrapInvalidMetadata");
        }
        Ok(output)
    }
}

pub(super) struct Response<'a> {
    // Declaration order ensures the request closes before its connection/session.
    request: Handle,
    _connection: Handle,
    _session: &'a Handle,
    cancel: &'a AtomicBool,
    deadline: Instant,
    length: Option<u64>,
}
impl Response<'_> {
    pub(super) fn expect_length(&self, expected: u64) -> Result<(), &'static str> {
        if self.length.is_some_and(|length| length != expected) {
            Err("bootstrapSizeMismatch")
        } else {
            Ok(())
        }
    }
    pub(super) fn read(&mut self, buffer: &mut [u8]) -> Result<usize, &'static str> {
        check_cancel(self.cancel)?;
        if Instant::now() >= self.deadline {
            return Err("bootstrapNetworkTimeout");
        }
        let length: u32 = buffer
            .len()
            .try_into()
            .map_err(|_| "bootstrapInvalidResponse")?;
        let mut read = 0u32;
        let result = unsafe {
            WinHttpReadData(
                self.request.0,
                buffer.as_mut_ptr().cast(),
                length,
                &mut read,
            )
        };
        check_cancel(self.cancel)?;
        if Instant::now() >= self.deadline {
            return Err("bootstrapNetworkTimeout");
        }
        if result == 0 || read > length {
            return Err("bootstrapNetworkFailed");
        }
        Ok(read as usize)
    }
}

fn header(handle: &Handle, name: u32) -> Result<Option<String>, &'static str> {
    let mut buffer = [0u16; 8192];
    let mut bytes = size_of_val(&buffer) as u32;
    let result = unsafe {
        WinHttpQueryHeaders(
            handle.0,
            name,
            null(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
            null_mut(),
        )
    };
    if result == 0 {
        return if unsafe { GetLastError() } == ERROR_WINHTTP_HEADER_NOT_FOUND {
            Ok(None)
        } else {
            Err("bootstrapInvalidResponse")
        };
    }
    if bytes as usize > size_of_val(&buffer) || bytes % 2 != 0 {
        return Err("bootstrapInvalidResponse");
    }
    let units = bytes as usize / 2;
    let units = buffer[..units]
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units);
    String::from_utf16(&buffer[..units])
        .map(Some)
        .map_err(|_| "bootstrapInvalidResponse")
}
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
fn trusted(url: &Url, origin: Origin, initial: bool) -> Result<(), &'static str> {
    if url.as_str().len() > 8192
        || url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("bootstrapUntrustedSource");
    }
    let host = url.host_str().ok_or("bootstrapUntrustedSource")?;
    let allowed = match origin {
        Origin::GithubIndex => {
            host == "raw.githubusercontent.com"
                && url.path() == "/NarraFork/NarraFork/narrafork-updates/update-index-v1.json"
                && url.query().is_none()
        }
        Origin::GithubAsset if initial || host == "github.com" => {
            host == "github.com"
                && url
                    .path()
                    .starts_with("/NarraFork/NarraFork/releases/download/v")
                && url.query().is_none()
        }
        Origin::GithubAsset => matches!(
            host,
            "release-assets.githubusercontent.com"
                | "objects.githubusercontent.com"
                | "github-releases.githubusercontent.com"
        ),
        Origin::Official => {
            host == "narrafork-update.b.domexie.cn"
                && url.path().starts_with("/api/v3/products/narrafork/mirror/")
                && url.query().is_none()
        }
    };
    if allowed {
        Ok(())
    } else {
        Err("bootstrapUntrustedSource")
    }
}
