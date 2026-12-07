//! Bounded, per-profile ownership of web notification sounds. No OS or WebView handles.
use std::collections::BTreeMap;

const LIMIT: usize = 64;
pub(super) struct Pages {
    items: BTreeMap<u128, (Option<String>, u8)>,
    // Keep a transition after close: previously staged claims may arrive after a page played.
    changed: BTreeMap<String, u64>,
    sequence: u64,
    floor: u64,
    overflow: bool,
}
impl Pages {
    pub(super) const fn new() -> Self {
        Self {
            items: BTreeMap::new(),
            changed: BTreeMap::new(),
            sequence: 0,
            floor: 0,
            overflow: false,
        }
    }
    fn change(&mut self, profile: Option<&str>) {
        self.sequence = self.sequence.saturating_add(1);
        self.overflow |= self.sequence == u64::MAX;
        if self.changed.len() >= 256 || profile.is_none() {
            self.changed.clear();
            self.floor = self.sequence;
        }
        if let Some(profile) = profile {
            self.changed.insert(profile.to_owned(), self.sequence);
        }
    }
    pub(super) fn stamp(&self, profile: &str) -> u64 {
        self.changed.get(profile).copied().unwrap_or(self.floor)
    }
    pub(super) fn add(&mut self, id: u128, profile: Option<String>) {
        self.change(profile.as_deref());
        if self.items.len() < LIMIT {
            self.items.insert(id, (profile, 0));
        } else {
            self.overflow = true;
        }
    }
    pub(super) fn mask(&mut self, id: u128, mask: u8) {
        if let Some(p) = self.items.get_mut(&id)
            && p.1 != mask
        {
            p.1 = mask;
            let profile = p.0.clone();
            self.change(profile.as_deref());
        }
    }
    pub(super) fn remove(&mut self, id: u128) {
        if let Some((profile, _)) = self.items.remove(&id) {
            self.change(profile.as_deref());
        }
    }
    pub(super) fn allows(&self, profile: &str, bit: u8) -> bool {
        !self.overflow
            && bit != 0
            && self.items.values().all(|(key, mask)| match key {
                Some(key) if key != profile => true,
                Some(_) => *mask & bit != 0,
                None => false,
            })
    }
}
pub(super) fn ack(result: &str) -> u8 {
    match result.parse::<u8>() {
        Ok(value) if value <= 15 && value.to_string() == result => value,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_documents_must_yield_and_old_claims_do_not_gain_authority_after_close() {
        let mut pages = Pages::new();
        assert!(pages.allows("a", 1));
        pages.add(1, Some("a".into()));
        pages.add(2, Some("a".into()));
        pages.add(3, Some("b".into()));
        assert!(!pages.allows("a", 2));
        pages.mask(1, 3);
        assert!(!pages.allows("a", 2));
        pages.mask(2, 2);
        assert!(pages.allows("a", 2));
        assert!(!pages.allows("a", 1));
        assert!(!pages.allows("b", 2));
        pages.mask(2, 0);
        assert!(!pages.allows("a", 2));
        let before = pages.stamp("a");
        let other = pages.stamp("b");
        pages.remove(2);
        assert!(pages.allows("a", 2));
        assert_ne!(before, pages.stamp("a"));
        assert_eq!(other, pages.stamp("b"));
        pages.add(4, None);
        assert!(!pages.allows("a", 2));
        assert!(!pages.allows("other", 2));
    }
    #[test]
    fn accept_only_canonical_host_offers_and_fail_closed_on_ledger_limits() {
        for r in [
            "true",
            "null",
            "-1",
            "16",
            "02",
            "2.0",
            "\"2\"",
            "{\"mask\":15}",
        ] {
            assert_eq!(ack(r), 0);
        }
        for i in 0..=15 {
            assert_eq!(ack(&i.to_string()), i);
        }
        let mut pages = Pages::new();
        for i in 0..=LIMIT as u128 {
            pages.add(i, Some("one".into()));
            pages.mask(i, 15);
        }
        assert!(!pages.allows("one", 1));
        assert!(!pages.allows("other", 1));
        let mut pages = Pages::new();
        for i in 0..300 {
            pages.add(1, Some(i.to_string()));
            pages.remove(1);
        }
        assert!(pages.changed.len() <= 256);
        assert_ne!(pages.stamp("never-seen"), 0);
    }
}
