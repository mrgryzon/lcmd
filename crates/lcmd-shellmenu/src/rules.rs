//! The decisions of the helper, apart from the calls that carry them out.

use std::time::Duration;

/// How often the helper looks at its menu while that is open.
pub const LOOK_EVERY: Duration = Duration::from_millis(100);
/// How often it looks whether it may end after a command.
pub const WAIT_STEP: Duration = Duration::from_millis(100);

/// What to do about the menu that is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreground {
    Keep,
    /// Ask Windows for the foreground (again).
    Ask,
    /// Close the menu: the user went to another window.
    Leave,
    /// Close the menu: it never got the foreground. Such a menu has no keyboard
    /// and a click elsewhere does not close it.
    GiveUp,
}

/// Whether the helper has the foreground while its menu is open.
#[derive(Debug, Default)]
pub struct ForegroundWatch {
    had_it: bool,
    asked: u32,
}

impl ForegroundWatch {
    /// How often the foreground is asked for before the menu is closed.
    const TRIES: u32 = 5;

    /// `ours`: a window of the helper is in the foreground now.
    pub fn look(&mut self, ours: bool) -> Foreground {
        if ours {
            self.had_it = true;
            return Foreground::Keep;
        }
        if self.had_it {
            return Foreground::Leave;
        }
        if self.asked < Self::TRIES {
            self.asked += 1;
            return Foreground::Ask;
        }
        Foreground::GiveUp
    }
}

/// When the helper may end after a command. The command returns before its work
/// begins: a dialog comes about a second later, and ends with the process, as
/// does a copy. There is no reliable sign of "finished", so the helper stays
/// until it has had no window, and has read or written next to nothing, for
/// [`Quiet::LONG_ENOUGH`].
#[derive(Debug, Default)]
pub struct Quiet {
    since: Option<(Duration, u64)>,
}

impl Quiet {
    pub const LONG_ENOUGH: Duration = Duration::from_secs(5);
    /// Libraries read and write a little all the time; a copy does more.
    const WORK_BYTES: u64 = 1024 * 1024;

    /// `now` since any fixed moment, whether the process has a visible window,
    /// and the bytes it has read and written so far. True when it may end.
    pub fn look(&mut self, now: Duration, has_window: bool, transferred: u64) -> bool {
        if has_window {
            self.since = None;
            return false;
        }
        match self.since {
            Some((since, before)) if transferred.saturating_sub(before) < Self::WORK_BYTES => {
                now.saturating_sub(since) >= Self::LONG_ENOUGH
            }
            _ => {
                self.since = Some((now, transferred));
                false
            }
        }
    }
}

/// When lcmd gets the keyboard back after a command. The invisible owner of the
/// menu keeps it, for a dialog that may still come: without it, that would open
/// behind other windows. If none comes, keys must not be lost for as long as the
/// helper stays.
#[derive(Debug, Default)]
pub struct Keyboard {
    since: Option<Duration>,
}

impl Keyboard {
    /// A dialog takes about a second to come.
    pub const DIALOG_LIMIT: Duration = Duration::from_secs(2);

    /// `now` since any fixed moment, whether the process has a visible window,
    /// and whether the command has put something on the clipboard: then that was
    /// all of it.
    pub fn is_over(&mut self, now: Duration, has_window: bool, copied: bool) -> bool {
        if has_window {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        copied || now.saturating_sub(since) >= Self::DIALOG_LIMIT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_that_has_the_foreground_closes_when_it_goes() {
        let mut watch = ForegroundWatch::default();
        assert_eq!(watch.look(false), Foreground::Ask);
        for _ in 0..50 {
            assert_eq!(watch.look(true), Foreground::Keep);
        }
        assert_eq!(watch.look(false), Foreground::Leave);
    }

    #[test]
    fn a_menu_that_never_gets_the_foreground_closes_after_some_tries() {
        let mut watch = ForegroundWatch::default();
        for _ in 0..ForegroundWatch::TRIES {
            assert_eq!(watch.look(false), Foreground::Ask);
        }
        assert_eq!(watch.look(false), Foreground::GiveUp);
        // It may still arrive with the last request.
        assert_eq!(watch.look(true), Foreground::Keep);
    }

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn the_helper_ends_after_five_seconds_without_a_window() {
        let mut quiet = Quiet::default();
        assert!(!quiet.look(seconds(10), false, 0));
        assert!(!quiet.look(seconds(14), false, 0));
        assert!(quiet.look(seconds(15), false, 0));
    }

    #[test]
    fn a_window_that_comes_late_or_goes_starts_the_wait_again() {
        let mut quiet = Quiet::default();
        assert!(!quiet.look(seconds(0), false, 0));
        assert!(!quiet.look(seconds(2), true, 0));
        assert!(!quiet.look(seconds(600), true, 0));
        assert!(!quiet.look(seconds(601), false, 0));
        assert!(!quiet.look(seconds(605), false, 0));
        assert!(quiet.look(seconds(606), false, 0));
    }

    #[test]
    fn a_copy_without_a_window_is_waited_for() {
        let mut quiet = Quiet::default();
        let copied = |second: u64| second.min(20) * 50 * 1024 * 1024;
        let end = (0..60).find(|second| quiet.look(seconds(*second), false, copied(*second)));
        assert_eq!(end, Some(25));
        // A trickle is no work.
        let mut quiet = Quiet::default();
        let end = (0..60).find(|second| quiet.look(seconds(*second), false, second * 1000));
        assert_eq!(end, Some(5));
    }

    #[test]
    fn the_keyboard_goes_back_when_no_dialog_comes() {
        let mut keyboard = Keyboard::default();
        assert!(!keyboard.is_over(seconds(0), false, false));
        assert!(!keyboard.is_over(seconds(1), false, false));
        assert!(keyboard.is_over(seconds(2), false, false));
        // A dialog keeps it, and the time starts again after it.
        assert!(!keyboard.is_over(seconds(3), true, false));
        assert!(!keyboard.is_over(seconds(9), true, false));
        assert!(!keyboard.is_over(seconds(10), false, false));
        assert!(keyboard.is_over(seconds(12), false, false));
    }

    #[test]
    fn the_keyboard_goes_back_at_once_after_a_copy() {
        let mut keyboard = Keyboard::default();
        assert!(keyboard.is_over(seconds(0), false, true));
        assert!(!keyboard.is_over(seconds(1), true, true));
    }
}
