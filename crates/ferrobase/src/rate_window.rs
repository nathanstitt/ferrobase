//! The fixed window of a rate limit of server code (`mail.sendsPerMinute`, `push.sendsPerMinute`), on the clock of the
//! database.

/// The length of the window, in milliseconds.
const RATE_WINDOW_MS: i64 = 60_000;

/// A fixed window of 60 s from its first count, on the clock of the database (1e-3 ruling 19; 1e-7 ruling 15).
#[derive(Default)]
pub struct RateWindow {
    /// The clock time of the first count of the window; none before the first count.
    start: Option<i64>,
    used: u32,
}

impl RateWindow {
    /// Counts `count` at `now` (milliseconds). False, with nothing counted, when they do not fit in `limit`. A clock that
    /// went back starts a window: the old start is in the future of `now`, and a window never lasts longer than 60 s.
    pub fn take(&mut self, now: i64, count: u32, limit: u32) -> bool {
        let open = self.start.is_some_and(|start| now >= start && now - start < RATE_WINDOW_MS);
        if !open {
            self.start = Some(now);
            self.used = 0;
        }
        match self.used.checked_add(count) {
            Some(used) if used <= limit => {
                self.used = used;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RateWindow;

    /// The window is fixed: it starts at the first send, ends 60 000 ms later, and a clock that went back starts one.
    #[test]
    fn the_window_is_fixed_and_a_clock_that_went_back_starts_one() {
        let mut window = RateWindow::default();
        assert!(window.take(1_000, 1, 2));
        assert!(window.take(30_000, 1, 2));
        assert!(!window.take(60_999, 1, 2), "the window of 1 000 ends at 61 000");
        assert!(window.take(61_000, 1, 2), "a new window");
        assert!(window.take(61_001, 1, 2));
        assert!(!window.take(61_002, 1, 2));
        assert!(window.take(500, 1, 2), "a clock that went back starts a window");
        assert!(window.take(501, 1, 2));
        assert!(!window.take(502, 1, 2));
    }

    /// A count that does not fit is refused and counts nothing: after 2 of 4, a count of 3 is refused and 2 still fits.
    #[test]
    fn a_count_that_does_not_fit_counts_nothing() {
        let mut window = RateWindow::default();
        assert!(window.take(1_000, 2, 4));
        assert!(!window.take(1_001, 3, 4), "2 and 3 are 5 of 4");
        assert!(window.take(1_002, 2, 4), "the refused count was not kept");
        assert!(!window.take(1_003, 1, 4), "the window is full");
    }

    /// A limit of `u32::MAX` that is full refuses one more count and does not overflow.
    #[test]
    fn a_full_window_at_the_largest_limit_does_not_overflow() {
        let mut window = RateWindow::default();
        assert!(window.take(1_000, u32::MAX, u32::MAX));
        assert!(!window.take(1_001, 1, u32::MAX), "the window is full");
        assert!(!window.take(1_002, u32::MAX, u32::MAX), "a count that overflows is refused");
    }
}
