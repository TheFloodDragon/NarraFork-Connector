use url::Url;

#[derive(Clone)]
pub(super) struct Mount(Url);

impl Mount {
    /// The host supplies the canonical server entry, never a route from web content.
    pub(super) fn new(url: &Url) -> Option<Self> {
        let path = url.path();
        (url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && path.ends_with('/')
            && path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b))
            && unambiguous_path(path)
            && !public_path(path)
            && !management_host(url))
        .then(|| Self(url.clone()))
    }

    pub(super) fn entry(&self) -> &str {
        self.0.as_str()
    }

    pub(super) fn document(&self, raw: &str) -> bool {
        self.matches(raw, false).is_some_and(|url| {
            // Public documents must not see the ordinary server's origin storage.
            private_route(&url.path()[self.0.path().len()..])
        })
    }

    pub(super) fn resource(&self, raw: &str, socket: bool) -> bool {
        self.matches(raw, socket).is_some()
    }

    pub(super) fn blob(&self, raw: &str) -> bool {
        // Chromium object URLs use a UUID in the serialized creator origin. No networking.
        let Some(s) = raw.strip_prefix("blob:") else {
            return false;
        };
        let Some((origin, uuid)) = s.rsplit_once('/') else {
            return false;
        };
        origin == self.0.origin().ascii_serialization()
            && uuid.len() == 36
            && uuid.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
    }

    fn matches(&self, raw: &str, socket: bool) -> Option<Url> {
        if raw.bytes().any(|b| b.is_ascii_control() || b == b' ') {
            return None;
        }
        // Check the unparsed path as well: URL parsing removes dot segments and rewrites backslashes.
        let (_, after_scheme) = raw.split_once("://")?;
        let unqueried = after_scheme.split(['?', '#']).next()?;
        let (authority, path) = unqueried.split_once('/').unwrap_or((unqueried, ""));
        if authority.contains(['@', '\\']) || authority.ends_with(':') || !unambiguous_path(path) {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        let scheme_ok = url.scheme() == self.0.scheme() || (socket && url.scheme() == "wss");
        (scheme_ok
            && url.has_host()
            && url.host() == self.0.host()
            && url.port_or_known_default() == self.0.port_or_known_default()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path().starts_with(self.0.path())
            && unambiguous_path(url.path())
            && !public_path(url.path()))
        .then_some(url)
    }
}

fn management_host(url: &Url) -> bool {
    // Wry maps custom schemes to these pseudo-HTTPS hosts on Windows. They are never NF servers.
    url.host_str()
        .is_some_and(|h| h.trim_end_matches('.').ends_with(".localhost"))
}

fn public_path(path: &str) -> bool {
    path.split('/').any(|part| {
        ["share", "shared", "shares", "public"]
            .iter()
            .any(|name| part.eq_ignore_ascii_case(name))
    })
}

// Only known private document shapes. Unknown routes in other server releases require
// review. HTTP resources are not mistaken for trusted top-level documents.
fn private_route(path: &str) -> bool {
    let parts: Vec<_> = path.trim_end_matches('/').split('/').take(7).collect();
    match parts.as_slice() {
        [
            "" | "login" | "narrators" | "knowledge" | "projects" | "scheduled-tasks" | "routines"
            | "admin" | "messages" | "settings" | "windows" | "search" | "tutorial" | "learn"
            | "licenses" | "changelog",
        ] => true,
        [
            "narrators" | "chapters" | "knowledge" | "projects" | "scheduled-tasks" | "tutorial",
            _,
        ] => true,
        ["routines", "tool-permissions"] | ["windows", "panel"] | ["oauth", "authorize"] => true,
        ["narrators", "workspace", _] | ["windows", "workspaces", _] => true,
        [
            "settings",
            "users" | "usage" | "terminals" | "storage" | "server" | "security" | "search"
            | "runtime" | "proxy" | "providers" | "profile" | "plugins" | "oauth-apps"
            | "notifications" | "models" | "integrations" | "grammars" | "gateway"
            | "execution-log" | "devices" | "connected-apps" | "chapters" | "authentication"
            | "appearance" | "agent" | "about",
        ] => true,
        [
            "admin",
            "users" | "usage-history" | "terminals" | "storage" | "runtime" | "providers"
            | "oauth-apps" | "containers",
        ] => true,
        ["settings", "plugins", _]
        | ["settings", "providers", "add"]
        | ["settings", "providers", "tokendance", "callback"] => true,
        ["knowledge", "requests" | "personal" | "mine", _]
        | ["knowledge", "admin", "users" | "tags" | "levels"]
        | ["knowledge", _, "settings" | "history" | "edit"] => true,
        ["git", "narrators" | "chapters", _, "commits", _]
        | ["windows", "git", "narrators" | "chapters", _, "commits", _] => true,
        _ => false,
    }
}

fn unambiguous_path(path: &str) -> bool {
    if path.contains(['\\', ';'])
        || path.contains("//")
        || path.split('/').any(|s| matches!(s, "." | ".."))
    {
        return false;
    }
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let Some((a, b)) = bytes.next().and_then(hex).zip(bytes.next().and_then(hex)) else {
                return false;
            };
            // Do not let competing URL decoders reinterpret separators, dot segments, encoded
            // names (including public routes), double escaping or controls. UTF-8 names are OK.
            let value = a * 16 + b;
            if value.is_ascii() && value != b' ' {
                return false;
            }
        }
    }
    true
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|v| v as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_and_socket_are_compared_by_authority_and_directory() {
        let m = Mount::new(&Url::parse("https://example.invalid/nf/").unwrap()).unwrap();
        assert!(
            m.document("https://EXAMPLE.invalid:443/nf/narrators/%E6%B5%8B%E8%AF%95?q=a%2Fb#pane")
        );
        assert!(m.resource("wss://example.invalid/nf/api/ws?auth=fixture", true));
        for bad in [
            "https://example.invalid/next/",
            "https://example.invalid/nf-other/",
            "https://other.invalid/nf/",
            "https://example.invalid:8443/nf/",
            "https://me@example.invalid/nf/",
            "https://example.invalid/nf/../nf/",
            "https://example.invalid/nf/%2Fother",
            "https://example.invalid/nf/%252e/x",
            "https://example.invalid/nf/%73hared/x",
            "https://example.invalid/nf/shared/x",
            "file:///nf/",
            "about:blank",
            "javascript:void(0)",
            "tauri://localhost/nf/",
            "blob:https://example.invalid/file",
            "wss://example.invalid/nf/",
        ] {
            assert!(!m.document(bad));
        }
        assert!(!m.resource("ws://example.invalid/nf/api/ws", true));
        assert!(!m.resource("wss://example.invalid/other/api/ws", true));
        assert!(!m.document("https://example.invalid/nf/new-unknown-route/"));
        assert!(m.blob("blob:https://example.invalid/ab342e61-5395-47b3-84c9-ef1234567890"));
        assert!(!m.blob("blob:https://other.invalid/ab342e61-5395-47b3-84c9-ef1234567890"));
        assert!(!m.blob("blob:null/ab342e61-5395-47b3-84c9-ef1234567890"));
        assert!(Mount::new(&Url::parse("https://tauri.localhost/").unwrap()).is_none());
        assert!(
            Mount::new(&Url::parse("https://example.invalid/nf/SHARED/narrators/id/").unwrap())
                .is_none()
        );
        assert!(!m.document("https://example.invalid/nf/settings/unknown-version/"));
    }
}
