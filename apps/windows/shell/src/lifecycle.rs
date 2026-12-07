//! Only an explicit close is destructive. A minimized window is still a recovery surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Close {
    Window,
    Background,
    Exit,
    Cancel,
}

#[derive(Clone, Copy)]
pub struct Choice {
    pub action: Close,
    pub remember: bool,
}
impl Choice {
    pub fn once(action: Close) -> Self {
        Self {
            action,
            remember: false,
        }
    }
    pub fn remembered_keep(self) -> Option<bool> {
        match (self.remember, self.action) {
            (true, Close::Background) => Some(true),
            (true, Close::Exit) => Some(false),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Apply(Close),
    Ask {
        background: bool,
        prefer_background: bool,
    },
}

pub fn close_request(other_window: bool, tray: bool, keep: bool, ask: bool) -> Request {
    if other_window {
        Request::Apply(Close::Window)
    } else if ask || keep && !tray {
        // Never silently substitute a complete exit for a requested background close.
        Request::Ask {
            background: tray,
            prefer_background: tray && keep,
        }
    } else if keep {
        Request::Apply(Close::Background)
    } else {
        Request::Apply(Close::Exit)
    }
}

pub fn has_surface(visible: bool, minimized: bool, width: u32, height: u32) -> bool {
    visible && !minimized && width > 0 && height > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_last_close_never_exits_or_hides_other_windows() {
        for tray in [false, true] {
            for keep in [false, true] {
                for ask in [false, true] {
                    assert_eq!(
                        close_request(true, tray, keep, ask),
                        Request::Apply(Close::Window)
                    );
                }
            }
        }
    }

    #[test]
    fn last_window_only_enters_background_with_a_verified_recovery_surface() {
        assert_eq!(
            close_request(false, true, true, false),
            Request::Apply(Close::Background)
        );
        assert_eq!(
            close_request(false, false, true, false),
            Request::Ask {
                background: false,
                prefer_background: false
            }
        );
        assert_eq!(
            close_request(false, true, false, false),
            Request::Apply(Close::Exit)
        );
        for keep in [true, false] {
            assert_eq!(
                close_request(false, true, keep, true),
                Request::Ask {
                    background: true,
                    prefer_background: keep
                }
            );
        }
    }

    #[test]
    fn minimized_or_zero_sized_is_neither_foreground_evidence_nor_a_close() {
        assert!(has_surface(true, false, 640, 360));
        for (v, m, w, h) in [
            (false, false, 640, 360),
            (true, true, 640, 360),
            (true, false, 0, 360),
            (true, false, 640, 0),
        ] {
            assert!(!has_surface(v, m, w, h));
        }
    }

    #[test]
    fn only_explicit_checked_final_choices_change_preferences() {
        for action in [Close::Background, Close::Exit, Close::Cancel, Close::Window] {
            assert_eq!(Choice::once(action).remembered_keep(), None);
            let keep = Choice {
                action,
                remember: true,
            }
            .remembered_keep();
            assert_eq!(
                keep,
                match action {
                    Close::Background => Some(true),
                    Close::Exit => Some(false),
                    _ => None,
                }
            );
        }
    }
}
