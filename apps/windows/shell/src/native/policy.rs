use url::Url;

// Reviewed panel descriptors are up to 32 KiB before URL escaping.
const MAX_BROWSER_URL: usize = 128 * 1024;

#[derive(Clone)]
pub(super) struct Mount(Url);

impl Mount {
    /// The host supplies the canonical server entry, never a route from web content.
    pub(super) fn new(url: &Url) -> Option<Self> {
        let path = url.path();
        (matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.port() != Some(0)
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

    /// Candidates for a user-initiated OS handoff. Private and unclassified links stay blocked;
    /// the directory of all configured mounts is checked again immediately before launching.
    pub(super) fn external(&self, raw: &str) -> Option<Url> {
        if raw.len() > 4096
            || raw.chars().any(|c| c.is_control() || c.is_whitespace())
            || raw.contains(char::from(92))
        {
            return None;
        }
        let (_, authority_path) = raw.split_once("://")?;
        let authority_path = authority_path.split(['?', '#']).next()?;
        let (authority, path) = authority_path
            .split_once('/')
            .unwrap_or((authority_path, ""));
        if authority.is_empty()
            || authority.contains(['@', '%'])
            || authority.ends_with(':')
            || !unambiguous_path(path)
        {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        let url::Host::Domain(host) = url.host()? else {
            return None;
        };
        let labels: Vec<_> = host.split('.').collect();
        let suffix = *labels.last()?;
        if !matches!(url.scheme(), "http" | "https")
            || url.port() == Some(0)
            || labels.len() < 2
            || !url.username().is_empty()
            || url.password().is_some()
            || host.trim_end_matches('.') == self.0.host_str()?.trim_end_matches('.')
            || !(2..=63).contains(&suffix.len())
            || !(suffix.bytes().all(|b| b.is_ascii_alphabetic()) || suffix.starts_with("xn--"))
            || matches!(
                suffix,
                "localhost"
                    | "local"
                    | "internal"
                    | "intranet"
                    | "private"
                    | "home"
                    | "lan"
                    | "corp"
                    | "test"
                    | "invalid"
                    | "example"
                    | "onion"
                    | "arpa"
            )
            || labels.iter().any(|s| {
                s.is_empty()
                    || s.starts_with('-')
                    || s.ends_with('-')
                    || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    || matches!(
                        *s,
                        "localhost"
                            | "intranet"
                            | "internal"
                            | "auth"
                            | "sso"
                            | "oauth"
                            | "api"
                            | "admin"
                    )
            })
        {
            return None;
        }
        for part in url.path_segments()? {
            let name = decoded(part)?;
            if !legible(&name)
                || sensitive(&name)
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-._~ ".contains(c))
            {
                return None;
            }
        }
        if let Some(fragment) = url.fragment() {
            let anchor = decoded(fragment)?;
            if !legible(&anchor)
                || sensitive(&anchor)
                || !anchor
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-._~ ".contains(c))
            {
                return None;
            }
        }
        if let Some(query) = url.query() {
            if query.len() > 512 || query.split('&').count() > 12 {
                return None;
            }
            for (k, v) in url.query_pairs() {
                if k.is_empty()
                    || !k
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
                    || sensitive(&k)
                    || matches!(
                        k.to_ascii_lowercase().as_str(),
                        "code"
                            | "state"
                            | "next"
                            | "target"
                            | "dest"
                            | "destination"
                            | "continue"
                            | "access"
                            | "credential"
                    )
                    || !legible(&v)
                    || sensitive(&v)
                    || !v
                        .chars()
                        .all(|c| c.is_alphanumeric() || "-._~ ".contains(c))
                {
                    return None;
                }
            }
        }
        Some(url)
    }

    /// Frame documents inherit the site's own CSP and sandbox. They never get host objects
    /// or web-message IPC. Top-level navigation continues to use the stricter route table.
    pub(super) fn frame_document(&self, raw: &str) -> bool {
        raw.len() <= MAX_BROWSER_URL
            && !raw.chars().any(char::is_control)
            && (matches!(raw.split('#').next(), Some("about:blank" | "about:srcdoc"))
                || self.resource(raw, false)
                || self.blob(raw))
    }

    pub(super) fn resource(&self, raw: &str, socket: bool) -> bool {
        self.matches(raw, socket).is_some()
    }

    /// Match read acknowledgements at the configured mount, independent of query,
    /// trailing slash, identifier encoding and optional reverse proxy prefix.
    pub(super) fn marks_read(&self, raw: &str) -> bool {
        self.matches(raw, false).is_some_and(|url| {
            let path = &url.path()[self.0.path().len()..];
            let path = path.trim_end_matches('/').to_ascii_lowercase();
            path.starts_with("api/")
                && matches!(
                    path.rsplit('/').next(),
                    Some("mark-read" | "read" | "mark-all-read" | "read-receipt" | "seen")
                )
        })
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
        if raw.len() > MAX_BROWSER_URL || raw.bytes().any(|b| b.is_ascii_control() || b == b' ') {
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
        let websocket_scheme = match self.0.scheme() {
            "http" => "ws",
            "https" => "wss",
            _ => return None,
        };
        let scheme_ok =
            url.scheme() == self.0.scheme() || (socket && url.scheme() == websocket_scheme);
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

fn decoded(raw: &str) -> Option<String> {
    let mut chars = raw.bytes();
    let mut result = Vec::with_capacity(raw.len());
    while let Some(b) = chars.next() {
        result.push(if b == b'%' {
            hex(chars.next()?)? * 16 + hex(chars.next()?)?
        } else {
            b
        });
    }
    String::from_utf8(result).ok()
}

fn legible(s: &str) -> bool {
    !s.chars()
        .any(|c| c.is_control() || matches!(c as u32,0x202a..=0x202e|0x2066..=0x2069))
        && s.chars().count() <= 200
        && !s.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| {
            w.len() >= 24
                && (w.bytes().any(|b| b.is_ascii_digit())
                    || w.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        && !(s.len() == 36
            && s.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            }))
}

fn sensitive(s: &str) -> bool {
    const WORDS: &[&str] = &[
        "auth",
        "oauth",
        "oauth2",
        "sso",
        "login",
        "signin",
        "logout",
        "password",
        "passwd",
        "credential",
        "secret",
        "token",
        "ticket",
        "key",
        "signature",
        "signed",
        "sig",
        "bearer",
        "jwt",
        "session",
        "csrf",
        "xsrf",
        "nonce",
        "redirect",
        "return",
        "callback",
        "url",
        "invite",
        "share",
        "shared",
        "shares",
        "private",
        "download",
        "api",
        "ipc",
        "admin",
        "narrators",
        "chapters",
        "panels",
        "workspaces",
    ];
    let lower = s.to_ascii_lowercase();
    lower
        .split(['-', '_', '.', ' '])
        .any(|w| WORDS.contains(&w))
        || [
            "accesstoken",
            "refreshtoken",
            "apikey",
            "clientsecret",
            "redirecturi",
            "redirecturl",
            "returnto",
            "sessionid",
            "samlresponse",
        ]
        .contains(&lower.as_str())
}

pub(super) fn confirm_external(url: &Url) -> bool {
    url.port().is_some()
        || url
            .host_str()
            .is_some_and(|h| h.split('.').any(|s| s.starts_with("xn--")))
        || url.query_pairs().any(|(k, _)| {
            !matches!(
                k.as_ref(),
                "q" | "query"
                    | "page"
                    | "lang"
                    | "locale"
                    | "version"
                    | "sort"
                    | "order"
                    | "filter"
                    | "view"
                    | "tab"
            )
        })
}

pub(super) fn outside_directory(target: &Url, mounts: &[String]) -> bool {
    let Some(target) = target.host_str() else {
        return false;
    };
    !mounts.is_empty()
        && mounts.iter().all(|s| {
            Url::parse(s).ok().is_some_and(|u| {
                u.host_str().is_some_and(|h| {
                    let h = h.trim_end_matches('.');
                    // Never send an NF host (even on another port, scheme, or outside its mount),
                    // or its subdomains, to the default browser. A malformed directory fails closed.
                    !h.is_empty()
                        && target != h
                        && !target.strip_suffix(h).is_some_and(|s| s.ends_with('.'))
                })
            })
        })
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
            | "licenses" | "changelog" | "outline" | "artifacts",
        ] => true,
        [
            "narrators" | "chapters" | "knowledge" | "projects" | "scheduled-tasks" | "tutorial"
            | "outline",
            _,
        ] => true,
        ["routines", "tool-permissions"] | ["windows", "panel"] | ["oauth", "authorize"] => true,
        ["narrators", "workspace", _] | ["windows", "workspaces", _] | ["outline", _, _] => true,
        ["projects", _, "teams", _] | ["projects", _, "settings" | "knowledge"] => true,
        [
            "settings",
            "users" | "usage" | "terminals" | "storage" | "server" | "security" | "search"
            | "runtime" | "proxy" | "providers" | "profile" | "plugins" | "oauth-apps"
            | "notifications" | "models" | "integrations" | "grammars" | "gateway"
            | "execution-log" | "devices" | "connected-apps" | "chapters" | "authentication"
            | "appearance" | "agent" | "about" | "outline-import" | "remote-access" | "workspace"
            | "account" | "address" | "conversation" | "data" | "environment" | "general"
            | "maintenance",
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
    fn all_reviewed_private_routes_allow_direct_navigation_at_root_and_submount() {
        let inventories = [
            include_str!("../../../../../evidence/routes/inventory-A.json"),
            include_str!("../../../../../evidence/routes/inventory-B.json"),
        ];
        for inventory in inventories {
            let value: serde_json::Value = serde_json::from_str(inventory).unwrap();
            for base in [
                "http://fixture.invalid/",
                "http://fixture.invalid/work/",
                "https://fixture.invalid/",
                "https://fixture.invalid/work/",
            ] {
                let mount = Mount::new(&Url::parse(base).unwrap()).unwrap();
                for route in value["routes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|r| r["kind"] == "route")
                {
                    let template = route["template"].as_str().unwrap();
                    let relative = template
                        .trim_start_matches('/')
                        .replace(":param", "fixture-id");
                    let url = format!("{base}{relative}");
                    let allowed =
                        !template.starts_with("/shared/") && template != "/dev-vlist-harness";
                    assert_eq!(mount.document(&url), allowed, "{template} at {base}");
                }
            }
        }
    }

    #[test]
    fn nf_0_11_private_routes_survive_desktop_settings_redirects_and_submounts() {
        // v0.11.0 (bdc1daaa): the desktop index replaces /settings with /settings/account.
        // The two locked inventories predate the split of the settings and project pages.
        for base in [
            "http://fixture.invalid/",
            "http://fixture.invalid:7778/team/",
            "https://fixture.invalid/",
            "https://fixture.invalid/team/",
        ] {
            let mount = Mount::new(&Url::parse(base).unwrap()).unwrap();
            for path in [
                "settings",
                "settings/account",
                "settings/account/#connected-apps",
                "settings/address",
                "settings/conversation",
                "settings/data",
                "settings/environment",
                "settings/general",
                "settings/maintenance#request-evidence",
                "projects/p/settings",
                "projects/p/knowledge?path=a%2Fb&view=map",
                "artifacts?open=fixture",
            ] {
                assert!(mount.document(&format!("{base}{path}")), "{base}{path}");
            }
            for path in [
                "settings/account/extra",
                "settings/not-reviewed",
                "settings%2Faccount",
                "projects/p/other",
                "projects/p/knowledge/extra",
                "artifacts/fixture",
                "shared/artifacts/fixture",
                "shared/narrators/fixture",
                "api/settings",
            ] {
                assert!(!mount.document(&format!("{base}{path}")), "{base}{path}");
            }
        }
    }

    #[test]
    fn escaped_panel_descriptors_are_bounded_without_clipping_reviewed_inputs() {
        let mount = Mount::new(&Url::parse("https://fixture.invalid/work/").unwrap()).unwrap();
        assert!(mount.document(&format!(
            "https://fixture.invalid/work/windows/panel?d={}",
            "%E4%B8%AD".repeat(10000)
        )));
        assert!(!mount.document(&format!(
            "https://fixture.invalid/work/windows/panel?d={}",
            "x".repeat(MAX_BROWSER_URL)
        )));
        assert!(!mount.frame_document(&format!("about:srcdoc#{}", "x".repeat(MAX_BROWSER_URL))));
    }

    #[test]
    fn handoff_only_accepts_ordinary_public_http_documents_outside_the_directory() {
        let m = Mount::new(&Url::parse("https://nf.example.org/office/").unwrap()).unwrap();
        let mounts = vec![m.entry().into(), "http://lab.example.net:8070/home/".into()];
        for good in [
            "https://www.example.com/",
            "http://docs.example.com/docs/install",
            "https://learn.microsoft.com/en-us/microsoft-edge/webview2/",
            "https://github.com/owner/repo",
            "https://example.org/products/widget",
            "https://example.org/文档/入门#安装",
            "https://example.org/products/widget#details",
            "https://example.org/search?q=普通示例&page=2",
        ] {
            let u = m.external(good).unwrap();
            assert!(outside_directory(&u, &mounts));
            assert!(!confirm_external(&u));
            assert!(!m.document(good));
        }
        for bad in [
            "https://nf.example.org/other/",
            "http://nf.example.org/docs",
            "https://nf.example.org:8000/docs",
            "https://tauri.localhost/",
            "http://127.0.0.1/",
            "http://[::1]/docs",
            "http://intranet/",
            "http://app.local/",
            "https://user:pass@site.com/",
            "https://site.com/docs?token=test",
            "https://site.com/docs#token",
            "https://site.com/new-private-route",
            "https://site.com/docs/auth",
            "https://site.com/docs/../about",
            "https://site.com/docs/%73hare",
            "https://site.com/docs/%2f",
            "https://site.com/nf/api/fs/download?ticket=private",
            "file:///C:/test",
            "javascript:alert(1)",
            "mailto:sample@site.com",
            "blob:https://site.com/x",
            "about:blank",
        ] {
            assert!(m.external(bad).is_none(), "{bad}");
        }
        for bad in ["http://lab.example.net/docs", "https://a.lab.example.net/"] {
            assert!(
                !outside_directory(&m.external(bad).unwrap(), &mounts),
                "{bad}"
            );
        }
        let url = m.external("https://www.example.com/docs").unwrap();
        assert!(confirm_external(
            &m.external("https://example.org/products/widget?color=blue")
                .unwrap()
        ));
        assert!(confirm_external(
            &m.external("https://example.org:8443/docs").unwrap()
        ));
        for sensitive in [
            "https://example.org/p?%74oken=abc",
            "https://example.org/entry?code=secret",
            "https://example.org/entry?state=proof",
            "https://example.org/entry?next=https%3A%2F%2Fnf.example.org",
            "https://example.org/p#access_token=secret",
            "https://example.org/sso/callback",
            "https://example.org/docs/%252Ftoken",
            "https://nf.example.org/unknown-private-path",
        ] {
            assert!(m.external(sensitive).is_none());
        }
        assert!(!outside_directory(&url, &[]));
        assert!(!outside_directory(&url, &["unparseable mount".into()]));
    }

    #[test]
    fn local_sandbox_documents_and_same_mount_frames_have_no_top_level_privilege() {
        let mount = Mount::new(&Url::parse("https://fixture.invalid/work/").unwrap()).unwrap();
        for url in [
            "about:blank",
            "about:srcdoc",
            "about:srcdoc#local",
            "https://fixture.invalid/work/api/plugins/test.html",
            "blob:https://fixture.invalid/11111111-2222-3333-4444-555555555555",
        ] {
            assert!(mount.frame_document(url), "{url}");
            assert!(!mount.document(url), "must remain subdocument-only: {url}");
        }
        for url in [
            "about:config",
            "about:blank?url=outside",
            "blob:null/11111111-2222-3333-4444-555555555555",
            "data:text/html,test",
            "https://fixture.invalid/other/api/plugins/test.html",
            "https://fixture.invalid/work/shared/narrators/x",
            "https://tauri.localhost/",
            "file:///C:/test.html",
            "https://other.invalid/work/",
        ] {
            assert!(!mount.frame_document(url), "{url}");
        }
    }

    #[test]
    fn http_remains_isolated_from_https_and_uses_only_its_matching_socket_scheme() {
        for (scheme, other, socket, wrong_socket) in [
            ("http", "https", "ws", "wss"),
            ("https", "http", "wss", "ws"),
        ] {
            let base = format!("{scheme}://fixture.invalid:8080/nf/");
            let m = Mount::new(&Url::parse(&base).unwrap()).unwrap();
            assert!(m.document(&format!("{base}narrators/fixture")));
            assert!(m.frame_document(&format!("{base}api/plugins/test.html")));
            assert!(m.resource(&format!("{socket}://fixture.invalid:8080/nf/api/ws"), true));
            assert!(!m.resource(
                &format!("{wrong_socket}://fixture.invalid:8080/nf/api/ws"),
                true
            ));
            assert!(!m.document(&format!("{other}://fixture.invalid:8080/nf/")));
            assert!(!m.resource(
                &format!("{other}://fixture.invalid:8080/nf/api/info"),
                false
            ));
            assert!(!m.document(&format!("{scheme}://fixture.invalid:8081/nf/")));
            assert!(!m.document(&format!("{scheme}://other.invalid:8080/nf/")));
            assert!(!m.document(&format!(
                "{scheme}://fixture.invalid:8080/nf/shared/fixture"
            )));
            assert!(!m.document(&format!("{scheme}://fixture.invalid:8080/other/")));
            assert!(
                Mount::new(&Url::parse(&format!("{scheme}://tauri.localhost/")).unwrap()).is_none()
            );
            assert!(m.blob(&format!(
                "blob:{scheme}://fixture.invalid:8080/ab342e61-5395-47b3-84c9-ef1234567890"
            )));
            assert!(!m.blob(&format!(
                "blob:{other}://fixture.invalid:8080/ab342e61-5395-47b3-84c9-ef1234567890"
            )));
        }
    }

    #[test]
    fn read_acknowledgements_are_classified_only_for_the_exact_mount() {
        let mount = Mount::new(&Url::parse("https://fixture.invalid/nf/").unwrap()).unwrap();
        for resource in ["api/narrators/story/mark-read", "api/narrators/story/mark-read/?x=1",
            "api/narrators/story/MARK-READ", "api/chat/room/read", "api/activities/mark-all-read"] {
            assert!(mount.marks_read(&format!("https://fixture.invalid/nf/{resource}")), "{resource}");
        }
        for resource in ["https://fixture.invalid/nf/api/narrators/story/messages?request=mark-read",
            "https://fixture.invalid/nf/api/narrators/story/edit", "https://other.invalid/nf/api/narrators/n/mark-read",
            "https://fixture.invalid/api/narrators/n/mark-read"] {
            assert!(!mount.marks_read(resource), "{resource}");
        }
    }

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
