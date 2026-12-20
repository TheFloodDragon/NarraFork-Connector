//! M0 identity and late-callback model. No credentials, IPC, networking or disk.
//! All inputs marked as host facts must come from the platform, never from page JS.
//! Passing these checks alone does not establish that a WebView isolates site data.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use url::{Host, Url};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    InvalidEndpoint,
    InvalidAccount,
    UnknownProfile,
    AccountChanged,
    NotSelected,
    UnverifiedPartition,
    StaleCallback,
    NotMainFrame,
    UnexpectedDocument,
    Exhausted,
}

type Check<T> = Result<T, Refusal>;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Endpoint(Url);

impl Endpoint {
    /// Deliberately narrow probe allowlist. A human-supplied config is not a URL join base
    /// until checked *before* WHATWG parsing (which normalizes dot segments and slashes).
    pub fn parse(input: &str) -> Check<Self> {
        if input.len() > 2048
            || input.chars().any(|c| c.is_control() || c.is_whitespace())
            || input.contains(['?', '#', '\\', '%'])
        {
            return Err(Refusal::InvalidEndpoint);
        }
        let (scheme, rest) = input.split_once("://").ok_or(Refusal::InvalidEndpoint)?;
        let (authority, raw_path) = rest.split_once('/').unwrap_or((rest, ""));
        if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            || authority.is_empty()
            || authority.contains('@')
            || authority.ends_with(':')
            || raw_path.starts_with('/')
            || raw_path.contains("//")
            || raw_path.split('/').any(|segment| {
                matches!(segment, "." | "..")
                    || !segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
            })
        {
            return Err(Refusal::InvalidEndpoint);
        }
        let mut url = Url::parse(input).map_err(|_| Refusal::InvalidEndpoint)?;
        if !url.has_host() || !matches!(url.scheme(), "http" | "https") || url.port() == Some(0) {
            return Err(Refusal::InvalidEndpoint);
        }
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        Ok(Self(url))
    }

    pub fn canonical(&self) -> &str {
        self.0.as_str()
    }

    /// Presentation only. Never use this as a trust, TLS, login or routing decision.
    pub fn warn_http(&self) -> bool {
        self.0.scheme() == "http"
            && !match self.0.host() {
                Some(Host::Domain("localhost")) => true,
                Some(Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
                Some(Host::Ipv6(ip)) => {
                    ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
                }
                _ => false,
            }
    }

    // M0 allows only the exact synthetic top-level entry, not arbitrary same-origin routes.
    fn allows_entry(&self, observed: &str) -> bool {
        !observed.ends_with("//")
            && Self::parse(observed).is_ok_and(|e| e == *self)
            && (observed.ends_with('/') || self.0.path() == "/")
    }
}

/// Local preview for an unsaved address. An invalid HTTP draft never earns an exemption.
pub fn warn_http(input: &str) -> bool {
    let input = input.trim();
    let Some((scheme, rest)) = input.split_once(':') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") {
        return false;
    }
    let Ok(endpoint) = Endpoint::parse(input) else {
        return true;
    };
    // WHATWG accepts e.g. 127.1, octal, hex and Unicode lookalikes. Only exempt
    // literal ASCII names and dotted decimal IPv4, before those normalizations.
    if !matches!(endpoint.0.host(), Some(Host::Ipv6(_))) {
        let host = rest[2..].split(['/', ':']).next().unwrap_or_default();
        if !host.eq_ignore_ascii_case(endpoint.0.host_str().unwrap_or_default()) {
            return true;
        }
    }
    endpoint.warn_http()
}

// In-process opaque handles only. Never use these as authentication tokens or durable IDs.
static NEXT: AtomicU64 = AtomicU64::new(1);
fn fresh() -> Check<u64> {
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| Refusal::Exhausted)
}

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq)]
pub struct ProfileId(u64);
#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq)]
pub struct PaneId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Partitions {
    VerifiedByHost,
    UnknownOrShared,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    Main,
    ChildOrUnknown,
}

#[derive(Debug, Clone, Copy)]
pub struct Ticket {
    profile: ProfileId,
    auth: u64,
    pane: PaneId,
    document: u64,
}
impl Ticket {
    pub fn pane(&self) -> PaneId {
        self.pane
    }
}

struct Profile {
    endpoint: Endpoint,
    subject: String,
    active_epoch: Option<u64>,
    panes: HashMap<PaneId, u64>,
}

#[derive(Default)]
pub struct Scopes {
    profiles: HashMap<ProfileId, Profile>,
}

impl Scopes {
    /// Register a synthetic, already bound subject. Registering never selects a profile.
    pub fn register(&mut self, endpoint: Endpoint, subject: &str) -> Check<ProfileId> {
        if subject.is_empty() || subject.len() > 256 || subject.chars().any(char::is_control) {
            return Err(Refusal::InvalidAccount);
        }
        let id = ProfileId(fresh()?);
        self.profiles.insert(
            id,
            Profile {
                endpoint,
                subject: subject.to_owned(),
                active_epoch: None,
                panes: HashMap::new(),
            },
        );
        Ok(id)
    }

    fn get_mut(&mut self, id: ProfileId) -> Check<&mut Profile> {
        self.profiles.get_mut(&id).ok_or(Refusal::UnknownProfile)
    }

    /// Only a native caller with independent identity/partition evidence may activate.
    pub fn activate(
        &mut self,
        id: ProfileId,
        verified_subject: &str,
        partitions: Partitions,
    ) -> Check<()> {
        let profile = self.get_mut(id)?;
        profile.active_epoch = None;
        profile.panes.clear();
        if profile.subject != verified_subject {
            return Err(Refusal::AccountChanged);
        }
        if partitions != Partitions::VerifiedByHost {
            return Err(Refusal::UnverifiedPartition);
        }
        profile.active_epoch = Some(fresh()?);
        Ok(())
    }

    /// Model the in-memory part of lock/logout/disconnect. Persistence is outside M0.
    pub fn stop(&mut self, id: ProfileId) -> Check<()> {
        let profile = self.get_mut(id)?;
        profile.active_epoch = None;
        profile.panes.clear();
        Ok(())
    }

    pub fn open(&mut self, id: ProfileId) -> Check<Ticket> {
        let profile = self.get_mut(id)?;
        let auth = profile.active_epoch.ok_or(Refusal::NotSelected)?;
        let (pane, document) = (PaneId(fresh()?), fresh()?);
        profile.panes.insert(pane, document);
        Ok(Ticket {
            profile: id,
            auth,
            pane,
            document,
        })
    }

    pub fn navigated(&mut self, id: ProfileId, pane: PaneId) -> Check<Ticket> {
        let profile = self.get_mut(id)?;
        let auth = profile.active_epoch.ok_or(Refusal::NotSelected)?;
        let document = profile.panes.get_mut(&pane).ok_or(Refusal::StaleCallback)?;
        *document = fresh()?;
        Ok(Ticket {
            profile: id,
            auth,
            pane,
            document: *document,
        })
    }

    pub fn close(&mut self, id: ProfileId, pane: PaneId) -> Check<()> {
        self.get_mut(id)?
            .panes
            .remove(&pane)
            .ok_or(Refusal::StaleCallback)?;
        Ok(())
    }

    pub fn accept(
        &self,
        receiver: ProfileId,
        receiver_pane: PaneId,
        ticket: &Ticket,
        host_frame: Frame,
        observed_url: &str,
    ) -> Check<()> {
        let profile = self
            .profiles
            .get(&receiver)
            .ok_or(Refusal::UnknownProfile)?;
        if receiver != ticket.profile
            || receiver_pane != ticket.pane
            || profile.active_epoch != Some(ticket.auth)
            || profile.panes.get(&receiver_pane) != Some(&ticket.document)
        {
            return Err(Refusal::StaleCallback);
        }
        if host_frame != Frame::Main {
            return Err(Refusal::NotMainFrame);
        }
        if !profile.endpoint.allows_entry(observed_url) {
            return Err(Refusal::UnexpectedDocument);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "https://probe.invalid/a/";
    const B: &str = "https://probe.invalid/b/";
    fn register(s: &mut Scopes, url: &str, subject: &str) -> ProfileId {
        s.register(Endpoint::parse(url).unwrap(), subject).unwrap()
    }
    fn open(s: &mut Scopes, url: &str, subject: &str) -> (ProfileId, Ticket) {
        let p = register(s, url, subject);
        s.activate(p, subject, Partitions::VerifiedByHost).unwrap();
        (p, s.open(p).unwrap())
    }
    fn check(s: &Scopes, p: ProfileId, t: &Ticket, url: &str) -> Check<()> {
        s.accept(p, t.pane(), t, Frame::Main, url)
    }
    #[test]
    fn endpoint_normalizes_host_default_port_and_mount() {
        assert_eq!(
            Endpoint::parse("https://PROBE.invalid:443/a")
                .unwrap()
                .canonical(),
            A
        );
        assert_eq!(
            Endpoint::parse("https://[::1]:443/site")
                .unwrap()
                .canonical(),
            "https://[::1]/site/"
        );
        for (input, canonical) in [
            ("HTTP://PROBE.invalid:80/a", "http://probe.invalid/a/"),
            ("http://[::1]:80/site", "http://[::1]/site/"),
            ("http://127.0.0.1:8080", "http://127.0.0.1:8080/"),
            ("https://probe.invalid:80/a", "https://probe.invalid:80/a/"),
            ("http://probe.invalid:443/a", "http://probe.invalid:443/a/"),
        ] {
            assert_eq!(Endpoint::parse(input).unwrap().canonical(), canonical);
        }
        assert_ne!(
            Endpoint::parse("http://probe.invalid/a").unwrap(),
            Endpoint::parse(A).unwrap()
        );
    }
    #[test]
    fn only_known_local_http_hosts_skip_the_warning() {
        for host in [
            "LOCALHOST",
            "127.0.0.1",
            "127.255.255.254",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.1",
            "169.254.1.2",
            "[::1]",
            "[0:0:0:0:0:0:0:1]",
            "[fc00::1]",
            "[FDFF:1::2]",
            "[fe80::1234]",
            "[febf::1]",
        ] {
            let draft = format!("HTTP://{host}:8080/mount");
            assert!(!warn_http(&format!(" {draft} ")), "{draft}");
            assert!(!Endpoint::parse(&draft).unwrap().warn_http(), "{draft}");
        }
        for host in [
            "localhost.example",
            "sub.localhost",
            "localhost.",
            "router.local",
            "lan",
            "192.168.0.1.example",
            "127.0.0.1@public.example",
            "user@localhost",
            "@localhost",
            "localhost:0",
            "[::1]:65536",
            "127.1",
            "127.000.0.1",
            "0177.0.0.1",
            "0x7f000001",
            "2130706433",
            "１２７.０.０.１",
            "localhoſt",
            "0.0.0.0",
            "100.64.0.1",
            "172.15.255.255",
            "172.32.0.0",
            "192.169.1.1",
            "8.8.8.8",
            "[::]",
            "[::ffff:127.0.0.1]",
            "[fe7f::1]",
            "[fec0::1]",
            "[2001:db8::1]",
            "[fe80::1%25eth0]",
            "[::1]suffix",
            "::1",
            "",
        ] {
            assert!(warn_http(&format!("http://{host}/")), "{host}");
        }
        for input in [
            "http:",
            "http://localhost?user",
            "http://localhost\\@evil.example/",
        ] {
            assert!(warn_http(input), "{input}");
        }
        for input in [
            "",
            "https://example.org/",
            "HTTPS://LOCALHOST/",
            "ftp://example.org/",
        ] {
            assert!(!warn_http(input), "{input}");
        }
    }
    #[test]
    fn endpoint_refuses_ambiguous_or_secret_input_before_url_normalization() {
        for url in [
            "ws://probe.invalid/a/",
            "ftp://probe.invalid/a/",
            "http://probe.invalid:0/",
            "http://probe.invalid:65536/",
            "http://[:::1]/",
            "https://p@probe.invalid/",
            "https://@probe.invalid/",
            "https://probe.invalid/a/../b",
            "https://probe.invalid/a/./",
            "https://probe.invalid/a/%2e%2e/",
            "https://probe.invalid/a%2fb/",
            "https://probe.invalid/a//b/",
            "https://probe.invalid//",
            "https://probe.invalid: /",
            "https://probe.invalid:/",
            "https://probe.invalid/a\\b",
            " https://probe.invalid/",
            "https://probe.invalid/?",
            "https://probe.invalid/#",
        ] {
            assert!(Endpoint::parse(url).is_err(), "{url}");
            assert!(
                Endpoint::parse(&url.replace("https://", "http://")).is_err(),
                "{url}"
            );
        }
    }
    #[test]
    fn saving_does_not_select_and_unverified_storage_cannot_activate() {
        let mut s = Scopes::default();
        let p = register(&mut s, A, "u1");
        assert!(matches!(s.open(p), Err(Refusal::NotSelected)));
        assert_eq!(
            s.activate(p, "u1", Partitions::UnknownOrShared),
            Err(Refusal::UnverifiedPartition)
        );
        assert!(matches!(s.open(p), Err(Refusal::NotSelected)));
    }
    #[test]
    fn wrong_account_freezes_existing_panes() {
        let mut s = Scopes::default();
        let (p, t) = open(&mut s, A, "u1");
        assert_eq!(
            s.activate(p, "u2", Partitions::VerifiedByHost),
            Err(Refusal::AccountChanged)
        );
        assert_eq!(check(&s, p, &t, A), Err(Refusal::StaleCallback));
    }
    #[test]
    fn same_origin_accounts_and_mounts_cannot_exchange_callbacks() {
        let mut s = Scopes::default();
        let (a, ta) = open(&mut s, A, "u1");
        for (url, who) in [(A, "u2"), (B, "u1")] {
            let (p, t) = open(&mut s, url, who);
            assert_ne!(p, a);
            assert!(check(&s, p, &t, url).is_ok());
            assert_eq!(
                s.accept(p, t.pane, &ta, Frame::Main, url),
                Err(Refusal::StaleCallback)
            );
        }
        assert!(check(&s, a, &ta, A).is_ok());
    }
    #[test]
    fn scope_is_exact_and_frame_is_a_native_fact() {
        let mut s = Scopes::default();
        let (p, t) = open(&mut s, A, "u");
        for url in [
            B,
            "https://probe.invalid/a",
            "https://probe.invalid/a/share/",
            "https://probe.invalid/a/?ticket=x",
            "https://probe.invalid/a/#share",
            "https://probe.invalid/ab/",
            "https://idp.invalid/a/",
            "https://probe.invalid:444/a/",
            "http://probe.invalid/a/",
            "https://probe.invalid/b/../a/",
            "about:srcdoc",
        ] {
            assert_eq!(check(&s, p, &t, url), Err(Refusal::UnexpectedDocument));
        }
        assert_eq!(
            s.accept(p, t.pane, &t, Frame::ChildOrUnknown, A),
            Err(Refusal::NotMainFrame)
        );
    }
    #[test]
    fn returning_to_same_url_does_not_restore_old_document() {
        let mut s = Scopes::default();
        let (p, old) = open(&mut s, A, "u");
        let sibling = s.open(p).unwrap();
        let new = s.navigated(p, old.pane).unwrap();
        assert_eq!(check(&s, p, &old, A), Err(Refusal::StaleCallback));
        assert!(check(&s, p, &new, A).is_ok());
        assert!(check(&s, p, &sibling, A).is_ok());
        assert_eq!(
            s.accept(p, sibling.pane, &new, Frame::Main, A),
            Err(Refusal::StaleCallback)
        );
    }
    #[test]
    fn stopped_or_closed_sessions_never_accept_late_work() {
        let mut s = Scopes::default();
        let (p, t) = open(&mut s, A, "u");
        let closed = s.open(p).unwrap();
        s.close(p, closed.pane).unwrap();
        assert!(check(&s, p, &closed, A).is_err());
        s.stop(p).unwrap();
        assert!(check(&s, p, &t, A).is_err());
        s.activate(p, "u", Partitions::VerifiedByHost).unwrap();
        assert!(check(&s, p, &t, A).is_err());
        assert!(matches!(
            s.navigated(p, t.pane),
            Err(Refusal::StaleCallback)
        ));
    }
    #[test]
    fn independent_registries_do_not_alias_profile_or_pane_handles() {
        let (mut s, mut other) = (Scopes::default(), Scopes::default());
        let (_, a) = open(&mut s, A, "u");
        let (p, b) = open(&mut other, A, "u");
        assert_eq!(
            other.accept(p, b.pane, &a, Frame::Main, A),
            Err(Refusal::StaleCallback)
        );
    }
}
