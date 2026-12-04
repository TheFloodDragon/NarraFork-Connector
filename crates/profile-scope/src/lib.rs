//! M0 identity and late-callback model. No credentials, IPC, networking or disk.
//! All inputs marked as host facts must come from the platform, never from page JS.
//! Passing these checks alone does not establish that a WebView isolates site data.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use url::Url;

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

    // M0 allows only the exact synthetic top-level entry, not arbitrary same-origin routes.
    fn allows_entry(&self, observed: &str) -> bool {
        !observed.ends_with("//")
            && Self::parse(observed).is_ok_and(|e| e == *self)
            && (observed.ends_with('/') || self.0.path() == "/")
    }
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
