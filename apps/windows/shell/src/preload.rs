//! In-memory tickets for automatic web preloads. No window or controller is reserved here.
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RenderMode {
    #[default]
    Off,
    Current,
    All,
}

impl RenderMode {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("current") => Self::Current,
            Some("all") => Self::All,
            _ => Self::Off,
        }
    }

    pub fn keeps_hidden(self, is_current: bool) -> bool {
        match self {
            Self::Off => false,
            Self::Current => is_current,
            Self::All => true,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pub server_id: String,
    pub auth_epoch: u64,
    pub profile: String,
    pub url: String,
    pub user_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reservation {
    pub binding: Binding,
    pub generation: u64,
    serial: u64,
}

struct Entry {
    ticket: Reservation,
    taken: bool,
}

#[derive(Default)]
pub(crate) struct Reservations {
    entries: BTreeMap<String, Entry>,
    closed: BTreeSet<String>,
    serial: u64,
}

impl Reservations {
    pub fn can_reserve(&self, server_id: &str) -> bool {
        !self.closed.contains(server_id) && !self.entries.contains_key(server_id)
    }

    pub fn reserve(&mut self, binding: Binding, generation: u64) -> bool {
        if !self.can_reserve(&binding.server_id) {
            return false;
        }
        let Some(serial) = self.serial.checked_add(1) else {
            return false;
        };
        self.serial = serial;
        self.entries.insert(
            binding.server_id.clone(),
            Entry {
                ticket: Reservation {
                    binding,
                    generation,
                    serial,
                },
                taken: false,
            },
        );
        true
    }

    // Keep the taken ticket live for async rechecks, but never hand out work for it again.
    pub fn take(&mut self, generation: u64) -> Option<Reservation> {
        let entry = self
            .entries
            .values_mut()
            .find(|e| !e.taken && e.ticket.generation == generation)?;
        entry.taken = true;
        Some(entry.ticket.clone())
    }

    pub fn current(&self, ticket: &Reservation) -> bool {
        self.entries
            .get(&ticket.binding.server_id)
            .is_some_and(|e| &e.ticket == ticket)
    }

    pub fn discard(&mut self, ticket: &Reservation) {
        if self.current(ticket) {
            self.cancel(&ticket.binding.server_id);
        }
    }

    pub fn cancel(&mut self, server_id: &str) {
        self.entries.remove(server_id);
    }

    pub fn close(&mut self, server_id: &str) {
        self.cancel(server_id);
        self.closed.insert(server_id.into());
    }

    pub fn deselect(&mut self, server_id: &str) {
        self.cancel(server_id);
        self.closed.remove(server_id);
    }

    pub fn begin_round(&mut self) {
        self.clear();
        self.closed.clear();
    }
    pub fn clear(&mut self) {
        // A lock or a setting change invalidates work, not the user's explicit close.
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_rendering_defaults_off_and_only_keeps_the_chosen_opened_scope() {
        for raw in [None, Some("off"), Some("bad")] {
            assert_eq!(RenderMode::parse(raw), RenderMode::Off);
            assert!(!RenderMode::parse(raw).keeps_hidden(true));
        }
        let current = RenderMode::parse(Some("current"));
        assert!(current.keeps_hidden(true));
        assert!(!current.keeps_hidden(false));
        let all = RenderMode::parse(Some("all"));
        assert!(all.keeps_hidden(true));
        assert!(all.keeps_hidden(false));
    }
    fn binding(server_id: &str, auth_epoch: u64) -> Binding {
        Binding {
            server_id: server_id.into(),
            auth_epoch,
            profile: "fixture".into(),
            url: "https://example.invalid".into(),
            user_id: None,
        }
    }

    #[test]
    fn each_server_has_one_ticket_including_after_take() {
        let mut queue = Reservations::default();
        assert!(queue.reserve(binding("a", 7), 1));
        assert!(!queue.reserve(binding("a", 7), 1));
        assert!(queue.reserve(binding("b", 7), 1));
        let a = queue.take(1).unwrap();
        assert!(queue.current(&a));
        assert!(!queue.reserve(binding("a", 7), 1));
        assert_ne!(queue.take(1).unwrap(), a);
        assert!(queue.take(1).is_none());
    }

    #[test]
    fn an_explicit_close_survives_routine_clear_until_reconnect() {
        let mut queue = Reservations::default();
        assert!(queue.reserve(binding("a", 7), 1));
        let old = queue.take(1).unwrap();
        queue.close("a");
        queue.clear();
        assert!(!queue.current(&old));
        assert!(!queue.reserve(binding("a", 7), 2));
        queue.deselect("a");
        assert!(queue.reserve(binding("a", 7), 2));
        assert_ne!(queue.take(2).unwrap(), old);
    }

    #[test]
    fn explicit_enable_allows_a_fresh_round_without_reviving_old_tickets() {
        let mut queue = Reservations::default();
        assert!(queue.reserve(binding("a", 7), 1));
        let old = queue.take(1).unwrap();
        queue.close("a");
        queue.clear();
        assert!(!queue.reserve(binding("a", 7), 1));
        queue.begin_round();
        assert!(queue.reserve(binding("a", 7), 1));
        assert!(!queue.current(&old));
        assert_ne!(queue.take(1).unwrap(), old);
    }

    #[test]
    fn manual_open_disconnect_and_lock_revoke_pending_or_taken_tickets() {
        let mut queue = Reservations::default();
        assert!(queue.reserve(binding("a", 7), 1));
        queue.cancel("a");
        assert!(queue.take(1).is_none());
        assert!(queue.reserve(binding("a", 7), 1));
        let old = queue.take(1).unwrap();
        queue.deselect("a");
        assert!(!queue.current(&old));
        assert!(queue.reserve(binding("a", 7), 1));
        let new = queue.take(1).unwrap();
        queue.discard(&old); // a late callback cannot cancel the reconnected server's ticket
        assert!(queue.current(&new));
        assert!(queue.reserve(binding("b", 1), 1));
        assert!(queue.take(2).is_none());
        queue.clear();
        assert!(!queue.current(&new));
        assert!(queue.take(1).is_none());
    }
}
