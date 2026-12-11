//! Document-lifetime opt-in, not a bridge. An unmodified or hidden opened page may
//! play business sounds. Never add a native cue unless every opened page for that
//! profile relinquished the category. Warm controllers stay muted and unregistered.
use super::{State, platform::string};
use crate::{notices::SoundKind, partition::valid_id};
#[path = "sound_pages.rs"]
mod pages;
use pages::Pages;
use std::{cell::Cell, path::Path, rc::Rc, sync::Mutex};
use uuid::Uuid;
use webview2_com::{
    Microsoft::Web::WebView2::Win32::ICoreWebView2, NavigationCompletedEventHandler,
};
use windows::core::{BOOL, Result};

// The cooperative page cancels an offer only after disabling its own notification
// sound for that kind for the remaining life of THIS document. No URL, settings,
// IDs, host object, audio payload, persistent script or callable API is exposed.
const OFFER: &str = include_str!("sound_offer.js");
static PAGES: Mutex<Pages> = Mutex::new(Pages::new());
fn bit(k: SoundKind) -> u8 {
    match k {
        SoundKind::Done => 1,
        SoundKind::Waiting => 2,
        SoundKind::Chat => 4,
        SoundKind::Review => 8,
        _ => 0,
    }
}
pub(crate) fn epoch(profile: &str) -> Option<u64> {
    valid_id(profile)
        .then(|| PAGES.lock().ok().map(|p| p.stamp(profile)))
        .flatten()
}
pub(crate) fn owns(profile: &str, kind: SoundKind, epoch: u64) -> bool {
    valid_id(profile)
        && PAGES
            .lock()
            .is_ok_and(|p| p.stamp(profile) == epoch && p.allows(profile, bit(kind)))
}
#[cfg(test)]
pub(crate) fn may_play(profile: &str, kind: SoundKind) -> bool {
    epoch(profile).is_some_and(|e| owns(profile, kind, e))
}

pub(super) struct Lease {
    id: u128,
    registered: Cell<bool>,
    navigation: Cell<Option<u64>>,
    completed: Cell<Option<u64>>,
    offered: Cell<Option<u64>>,
    // Retain the conservative reservation if COM cannot prove the controller closed.
    may_be_live: Cell<bool>,
    close_failed: Cell<bool>,
}
impl Lease {
    pub(super) fn new(dir: &Path, open: bool) -> Self {
        let lease = Self {
            id: Uuid::new_v4().as_u128(),
            registered: Cell::new(false),
            navigation: Cell::new(None),
            completed: Cell::new(None),
            offered: Cell::new(None),
            may_be_live: Cell::new(false),
            close_failed: Cell::new(false),
        };
        if open {
            lease.register(dir);
        }
        lease
    }
    pub(super) fn register(&self, dir: &Path) {
        if self.registered.replace(true) {
            return;
        }
        let profile = dir
            .file_name()
            .and_then(|p| p.to_str())
            .filter(|s| valid_id(s))
            .map(str::to_owned);
        if let Ok(mut p) = PAGES.lock() {
            p.add(self.id, profile);
        }
    }
    pub(super) fn reset(&self, navigation: Option<u64>) {
        if navigation.is_some() {
            self.may_be_live.set(true);
        }
        self.navigation.set(navigation);
        self.completed.set(None);
        self.offered.set(None);
        if self.registered.get()
            && let Ok(mut p) = PAGES.lock()
        {
            p.mask(self.id, 0);
        }
    }
    pub(super) fn closed(&self) {
        self.navigation.set(None);
        if self.registered.get()
            && !self.close_failed.get()
            && let Ok(mut p) = PAGES.lock()
        {
            p.remove(self.id);
        }
    }
    pub(super) fn close_failed(&self) {
        self.close_failed.set(true);
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        // Synchronous environment creation can fail before any controller exists.
        if !self.may_be_live.get() {
            self.closed();
        }
    }
}
fn current(t: &State, core: &ICoreWebView2, id: u64) -> bool {
    !t.closed.get()
        && t.navigated.get()
        && t.sound.navigation.get() == Some(id)
        && string(|p| unsafe { core.Source(p) })
            .is_ok_and(|s| s.starts_with("https://") && t.mount.document(&s))
}
pub(super) fn offer_current(t: &Rc<State>, view: &ICoreWebView2) {
    let Some(id) = t.sound.completed.get() else {
        return;
    };
    if t.is_warm() || !current(t, view, id) || t.sound.offered.replace(Some(id)) == Some(id) {
        return;
    }
    let weak = Rc::downgrade(t);
    let current_view = view.clone();
    let _ = super::platform::evaluate_without_gesture(view, OFFER, move |mask| {
        if let Some(t) = weak.upgrade()
            && current(&t, &current_view, id)
            && let Ok(mut p) = PAGES.lock()
        {
            p.mask(t.sound.id, mask);
        }
    });
}
pub(super) fn install(t: &Rc<State>, core: &ICoreWebView2) -> Result<()> {
    let weak = Rc::downgrade(t);
    unsafe {
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                let (Some(t), Some(view), Some(args)) = (weak.upgrade(), sender, args) else {
                    return Ok(());
                };
                let (mut ok, mut id) = (BOOL::default(), 0);
                if args.IsSuccess(&mut ok).is_err()
                    || !ok.as_bool()
                    || args.NavigationId(&mut id).is_err()
                    || !current(&t, &view, id)
                {
                    return Ok(());
                }
                t.sound.completed.set(Some(id));
                offer_current(&t, &view);
                Ok(())
            })),
            &mut 0,
        )
    }
}

#[cfg(test)]
#[test]
fn warm_lease_stays_out_of_the_sound_ledger_until_claimed() {
    let profile = Uuid::new_v4().simple().to_string();
    let dir = Path::new(&profile);
    let before = epoch(&profile);
    let lease = Lease::new(dir, false);
    lease.reset(Some(1));
    assert_eq!(epoch(&profile), before);
    assert!(may_play(&profile, SoundKind::Waiting));
    lease.register(dir);
    assert_ne!(epoch(&profile), before);
    assert!(!may_play(&profile, SoundKind::Waiting));
    lease.closed();
    assert!(may_play(&profile, SoundKind::Waiting));
}
