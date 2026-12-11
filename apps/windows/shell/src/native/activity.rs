//! Best-effort renderer activity for an already opened pane, independent of HWND visibility.
use super::{NativePane, State};
use std::{cell::Cell, rc::Rc};
use webview2_com::{Microsoft::Web::WebView2::Win32::ICoreWebView2_3, TrySuspendCompletedHandler};
use windows::core::{BOOL, Interface};

#[derive(Default)]
pub(super) struct Background {
    want_suspended: Cell<bool>,
    revision: Cell<u64>,
    pending: Cell<Option<u64>>,
}
impl Background {
    pub(super) fn set_running(&self, keep: bool) -> bool {
        if self.want_suspended.replace(!keep) == !keep {
            return false;
        }
        self.revision.set(self.revision.get().wrapping_add(1));
        true
    }
    pub(super) fn wants_suspend(&self) -> bool {
        self.want_suspended.get()
    }
    fn begin_suspend(&self) -> Option<u64> {
        if !self.wants_suspend() || self.pending.get().is_some() {
            return None;
        }
        let stamp = self.revision.get();
        self.pending.set(Some(stamp));
        Some(stamp)
    }
    fn finish_suspend(&self, stamp: u64) -> bool {
        if self.pending.get() != Some(stamp) {
            return false;
        }
        self.pending.set(None);
        // Do not loop if the runtime declines a best-effort suspend. A change of intent
        // since the request (including run -> suspend again) must be reconciled, though.
        self.revision.get() != stamp
    }
}

impl NativePane {
    /// Call after hiding an opened pane. Keeping it running neither reveals it nor grants input.
    pub(crate) fn set_background_running(&self, keep: bool) {
        if !self.0.closed.get() && !self.0.is_warm() {
            self.0.activity.set_running(keep || self.0.visible_bounds());
            self.0.refresh_background();
        }
    }
}

impl State {
    pub(super) fn refresh_background(self: &Rc<Self>) {
        self.sync_background(false);
    }
    fn sync_background(self: &Rc<Self>, after_suspend: bool) {
        if self.closed.get() || self.is_warm() || !self.secured.get() || !self.navigated.get() {
            return;
        }
        let Some(controller) = self.current() else {
            return;
        };
        let Ok(view) =
            (unsafe { controller.CoreWebView2() }).and_then(|core| core.cast::<ICoreWebView2_3>())
        else {
            return;
        };
        let mut suspended = BOOL::default();
        if !self.activity.wants_suspend() {
            // Resume both now and after a stale TrySuspend completion: visibility does not
            // automatically resume an opened background pane that is still hidden.
            if after_suspend
                || self.activity.pending.get().is_some()
                || unsafe { view.IsSuspended(&mut suspended) }.is_err()
                || suspended.as_bool()
            {
                let _ = unsafe { view.Resume() };
            }
            return;
        }
        let mut visible = BOOL::default();
        if self.activity.pending.get().is_some()
            || unsafe { controller.IsVisible(&mut visible) }.is_err()
            || visible.as_bool()
            || unsafe { view.IsSuspended(&mut suspended) }.is_err()
            || suspended.as_bool()
        {
            return;
        }
        let Some(stamp) = self.activity.begin_suspend() else {
            return;
        };
        let weak = Rc::downgrade(self);
        let done = TrySuspendCompletedHandler::create(Box::new(move |_, _| {
            if let Some(t) = weak.upgrade()
                && t.activity.finish_suspend(stamp)
            {
                t.sync_background(true);
            }
            Ok(())
        }));
        if unsafe { view.TrySuspend(&done) }.is_err() {
            self.activity.finish_suspend(stamp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_suspend_completion_reconciles_latest_running_intent() {
        let activity = Background::default();
        assert!(activity.begin_suspend().is_none());
        activity.set_running(false);
        let first = activity.begin_suspend().unwrap();
        activity.set_running(true);
        assert!(activity.begin_suspend().is_none());
        assert!(activity.finish_suspend(first));
        assert!(activity.begin_suspend().is_none());
    }

    #[test]
    fn reruns_suspend_only_for_a_new_intent_not_a_runtime_refusal() {
        let activity = Background::default();
        activity.set_running(false);
        let first = activity.begin_suspend().unwrap();
        activity.set_running(true);
        activity.set_running(false);
        assert!(activity.begin_suspend().is_none());
        assert!(activity.finish_suspend(first));
        let second = activity.begin_suspend().unwrap();
        assert_ne!(first, second);
        activity.set_running(false);
        assert!(!activity.finish_suspend(second));
    }
}
