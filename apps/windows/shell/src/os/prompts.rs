//! Secrets leave the Win32 prompt only in zeroizing Rust values. This is called
//! from a trusted manager gesture, never from an NF document or a generic IPC.
use super::desktop::{DesktopState, current_desktop};
use std::{io, mem::size_of, ptr::null};
use url::Url;
use windows_sys::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows_sys::Win32::Security::Credentials::*;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetWindowThreadProcessId, IsWindowVisible,
};
use windows_sys::core::w;
use zeroize::Zeroizing;

pub type LoginInput = (Zeroizing<String>, Zeroizing<String>, bool);

fn bad_target() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid native login destination",
    )
}
fn message(server: &str, instruction: &str) -> io::Result<Vec<u16>> {
    let url = Url::parse(server).map_err(|_| bad_target())?;
    // Only canonical ASCII serialization (including punycode), no secret-bearing components or ambiguity.
    if url.as_str() != server
        || !server.is_ascii()
        || !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || server.as_bytes().contains(&0x5c)
        || server.contains('@')
        || !url.path().ends_with('/')
    {
        return Err(bad_target());
    }
    let transport = if connector_app::warn_http(server) {
        "\n\nHTTP: unencrypted. Use only on trusted networks."
    } else {
        ""
    };
    let msg: Vec<_> = format!("{instruction}\n\n{server}{transport}\0")
        .encode_utf16()
        .collect();
    if msg.len() > CREDUI_MAX_MESSAGE_LENGTH as usize {
        return Err(bad_target());
    }
    Ok(msg)
}

fn check_owner(parent: HWND) -> io::Result<()> {
    let mut pid = 0;
    if parent.is_null()
        || unsafe { GetWindowThreadProcessId(parent, &mut pid) } == 0
        || pid != unsafe { GetCurrentProcessId() }
        || unsafe { GetAncestor(parent, GA_ROOT) } != parent
        || unsafe { IsWindowVisible(parent) } == 0
        || current_desktop() != DesktopState::Unlocked
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "native prompt needs the unlocked manager desktop",
        ));
    }
    Ok(())
}

fn secret_text(buf: &[u16]) -> io::Result<Zeroizing<String>> {
    let end = buf
        .iter()
        .position(|v| *v == 0)
        .filter(|n| *n != 0)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "empty or invalid native input")
        })?;
    // Reserve enough initially; decoded password bytes are never left in a reallocated buffer.
    let mut out = Zeroizing::new(String::with_capacity(3 * end));
    for c in std::char::decode_utf16(buf[..end].iter().copied()) {
        out.push(c.map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid native input encoding")
        })?);
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum Purpose {
    Login,
    Code,
    Backup,
}

fn prompt(parent: isize, server: &str, purpose: Purpose) -> io::Result<Option<LoginInput>> {
    let parent = parent as HWND;
    let instruction = match purpose {
        Purpose::Login => "Sign in to this NarraFork server. Remembering the password is optional.",
        Purpose::Code => {
            "Enter the current verification code in the password field. This code is not saved."
        }
        Purpose::Backup => "Enter one backup code in the password field. This code is not saved.",
    };
    let text = message(server, instruction)?;
    check_owner(parent)?;
    let ui = CREDUI_INFOW {
        cbSize: size_of::<CREDUI_INFOW>() as u32,
        hwndParent: parent,
        pszMessageText: text.as_ptr(),
        pszCaptionText: w!("NarraFork Connector"),
        ..Default::default()
    };
    let mut user = Zeroizing::new(vec![0u16; CREDUI_MAX_USERNAME_LENGTH as usize + 1]);
    // CREDUI_MAX_PASSWORD_LENGTH == CRED_MAX_CREDENTIAL_BLOB_SIZE / sizeof(WCHAR).
    let mut secret = Zeroizing::new(vec![0u16; CRED_MAX_CREDENTIAL_BLOB_SIZE as usize / 2 + 1]);
    let mut save = 0;
    let mut flags = CREDUI_FLAGS_GENERIC_CREDENTIALS
        | CREDUI_FLAGS_ALWAYS_SHOW_UI
        | CREDUI_FLAGS_DO_NOT_PERSIST
        | CREDUI_FLAGS_EXCLUDE_CERTIFICATES;
    if matches!(purpose, Purpose::Login) {
        flags |= CREDUI_FLAGS_SHOW_SAVE_CHECK_BOX;
    } else {
        // Locked, non-secret placeholder for the legacy generic username/password dialog.
        for (dst, src) in user.iter_mut().zip("Verification code".encode_utf16()) {
            *dst = src;
        }
        flags |= CREDUI_FLAGS_KEEP_USERNAME;
    }
    // Null target + both UI strings + DO_NOT_PERSIST is documented. In particular
    // do not pass the real host name or a vault target to CredUI for matching/pre-fill.
    let rc = unsafe {
        CredUIPromptForCredentialsW(
            &ui,
            null(),
            null(),
            0,
            user.as_mut_ptr(),
            user.len() as u32,
            secret.as_mut_ptr(),
            secret.len() as u32,
            &mut save,
            flags,
        )
    };
    if rc == ERROR_CANCELLED {
        return Ok(None);
    }
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    check_owner(parent)?;
    Ok(Some((
        secret_text(&user)?,
        secret_text(&secret)?,
        matches!(purpose, Purpose::Login) && save != 0,
    )))
}

pub fn prompt_login(parent_hwnd: isize, server_display: &str) -> io::Result<Option<LoginInput>> {
    prompt(parent_hwnd, server_display, Purpose::Login)
}
pub fn prompt_code(
    parent_hwnd: isize,
    server_url: &str,
    backup: bool,
) -> io::Result<Option<Zeroizing<String>>> {
    Ok(prompt(
        parent_hwnd,
        server_url,
        if backup {
            Purpose::Backup
        } else {
            Purpose::Code
        },
    )?
    .map(|(_, code, _)| code))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prompt_uses_only_a_canonical_secret_free_mount_and_labels_plaintext() {
        let secure = message("https://example.org/nf/", "test").unwrap();
        assert!(!String::from_utf16_lossy(&secure).contains("unencrypted"));
        let plaintext = message("http://example.org/nf/", "test").unwrap();
        assert!(String::from_utf16_lossy(&plaintext).contains("HTTP: unencrypted"));
        for server in ["http://10.0.0.1:8080/nf/", "http://[fd00::1]/"] {
            let local = message(server, "test").unwrap();
            assert!(!String::from_utf16_lossy(&local).contains("unencrypted"));
        }
        for input in [
            "ftp://example.org/",
            "http://user@example.org/",
            "http://example.org/?token=x",
            "https://user@example.org/",
            "https://example.org/?token=x",
            "https://example.org/#state",
            "https://example.org/../",
            "https://foo.example/@foo/",
            "https://EXAMPLE.org/",
            "Name\nHost",
        ] {
            assert!(message(input, "test").is_err());
        }
    }
    #[test]
    fn invalid_owner_never_opens_a_dialog() {
        assert!(prompt_login(0, "https://example.org/").is_err());
    }
    #[test]
    fn invalid_utf16_and_unterminated_inputs_are_not_replaced_or_truncated() {
        for s in [&[0u16][..], &[0xd800, 0], &[65]] {
            assert!(secret_text(s).is_err());
        }
        assert!(secret_text(&[65, 0, 66]).unwrap().as_str() == "A");
    }
}
