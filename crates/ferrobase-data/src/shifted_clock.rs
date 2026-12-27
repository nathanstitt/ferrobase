//! The one shifted clock of the tests (ruling 27): the system time plus an offset that `advance` only grows and `set`
//! can also lower. `ferrobase test-server` and the binary `ferrobase-test` use it.
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use tokio::sync::watch;

use crate::database::{Clock, SystemClock};

/// A clock that is the system time plus an offset that only grows (ruling 27). `advance` ends each `sleep_until` whose
/// time it reaches; the system time ends the others.
#[derive(Debug, Clone)]
pub struct ShiftedClock(Arc<Shift>);

#[derive(Debug)]
struct Shift {
    /// The milliseconds that the clock is ahead of the system time.
    offset: AtomicI64,
    /// The time that the last move of the clock reached (at the start, the time of its making). A send at each move
    /// wakes the waiters.
    moved: watch::Sender<i64>,
}

impl Shift {
    fn now_ms(&self) -> i64 {
        SystemClock.now_ms().saturating_add(self.offset.load(Ordering::SeqCst))
    }
}

impl ShiftedClock {
    /// A clock with no offset.
    #[must_use]
    pub fn new() -> ShiftedClock {
        ShiftedClock(Arc::new(Shift { offset: AtomicI64::new(0), moved: watch::Sender::new(SystemClock.now_ms()) }))
    }

    /// Moves the clock forward by `by_ms` (a negative number moves nothing) and returns the time now, in milliseconds
    /// since the Unix epoch.
    ///
    /// `None` when the offset or the time now would overflow an `i64`: the clock does not move, so it never wraps back.
    pub fn advance(&self, by_ms: i64) -> Option<i64> {
        let by = by_ms.max(0);
        let system = SystemClock.now_ms();
        let moved = self.0.offset.try_update(Ordering::SeqCst, Ordering::SeqCst, |offset| {
            let next = offset.checked_add(by)?;
            system.checked_add(next)?;
            Some(next)
        });
        moved.ok()?;
        // An advance of 0 is a read of the time, not a move.
        if by > 0 {
            // The time is read under the lock of the channel, so two advances at once never send an older time last.
            self.0.moved.send_modify(|reached| *reached = self.0.now_ms());
        }
        Some(self.0.now_ms())
    }

    /// The time that the last move of the clock reached: [`ShiftedClock::advance`] by more than 0, or
    /// [`ShiftedClock::set`]. The time that passed since then is not in it.
    #[must_use]
    pub fn advanced_to(&self) -> i64 {
        *self.0.moved.borrow()
    }

    /// As [`Clock::sleep_until`], but only a move of the clock ends the wait: the time that passes does not.
    pub fn sleep_until_advance(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let shift = self.0.clone();
        let mut moves = shift.moved.subscribe();
        Box::pin(async move {
            // The sender lives in `shift`, which this future holds: the wait cannot fail.
            while *moves.borrow_and_update() < at_ms && moves.changed().await.is_ok() {}
        })
    }

    /// Sets the clock to `now_ms` (milliseconds since the Unix epoch), also to a time before now: the one move back.
    /// The tests of auth use it (the route `_test/clock` of the binary `ferrobase-test` moves the clock by a signed
    /// number); `advance` never goes back. Gives the time now.
    pub fn set(&self, now_ms: i64) -> i64 {
        let offset = now_ms.saturating_sub(SystemClock.now_ms());
        self.0.offset.store(offset, Ordering::SeqCst);
        // The move reaches the time that it was given, not the time of this line.
        self.0.moved.send_replace(now_ms);
        self.0.now_ms()
    }
}

impl Default for ShiftedClock {
    fn default() -> Self {
        ShiftedClock::new()
    }
}

impl Clock for ShiftedClock {
    fn now_ms(&self) -> i64 {
        self.0.now_ms()
    }

    fn drives_date(&self) -> bool {
        true
    }

    /// Waits for the earlier of the system time and an advance: the wait is computed from the shifted time, and an
    /// advance makes it again.
    fn sleep_until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let shift = self.0.clone();
        let mut advances = shift.moved.subscribe();
        Box::pin(async move {
            loop {
                // Read the time after the subscription: an advance between the two is seen in the time.
                let rest = at_ms.saturating_sub(shift.now_ms());
                let Ok(rest) = u64::try_from(rest) else { return };
                if rest == 0 {
                    return;
                }
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(rest)) => {}
                    // The sender lives in `shift`, which this future holds: the wait cannot fail.
                    _ = advances.changed() => {}
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        pin::Pin,
        task::{Context, Waker},
        time::Duration,
    };

    use super::ShiftedClock;
    use crate::database::{Clock, SystemClock};

    const HANG_GUARD: Duration = Duration::from_secs(60);

    fn pending<F: Future + ?Sized>(future: &mut Pin<Box<F>>) -> bool {
        future.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending()
    }

    /// X6: a sleep ends at an advance that reaches its time, and not at one that falls short of it; a time that has
    /// passed ends at once; the clock never moves back.
    #[tokio::test]
    async fn the_shifted_clock_ends_a_sleep_at_an_advance() {
        let clock = ShiftedClock::new();
        let start = clock.now_ms();
        assert!(start.abs_diff(SystemClock.now_ms()) < 60_000, "the clock starts at the system time");

        let mut near = clock.sleep_until(start + 60_000);
        let mut far = clock.sleep_until(start + 86_400_000);
        assert!(pending(&mut near), "a time in the future waits");
        assert!(pending(&mut far));

        let now = clock.advance(60_000).expect("a small advance fits");
        assert!(now >= start + 60_000, "advance gives the time now: {now} from {start}");
        assert!(clock.now_ms() >= start + 60_000);
        tokio::time::timeout(HANG_GUARD, near).await.expect("the advance ends the sleep that it reaches");
        assert!(pending(&mut far), "an advance short of the time of a sleep does not end it");

        let before = clock.now_ms();
        let after = clock.advance(-5_000).expect("nothing moves");
        assert!(after >= before, "the clock does not go back: {before} then {after}");
        let mut past = clock.sleep_until(start);
        assert!(!pending(&mut past), "a time that has passed ends at once");
    }

    /// An advance that would overflow the offset, or the time now, is refused and moves nothing: the clock only grows.
    #[test]
    fn an_advance_that_overflows_is_refused_and_does_not_move_the_clock() {
        let clock = ShiftedClock::new();
        assert_eq!(clock.advance(i64::MAX), None, "the time now would overflow");
        let day = 86_400_000;
        let first = clock.advance(day).expect("a day fits");
        assert_eq!(clock.advance(i64::MAX - day), None, "the offset and the system time together overflow");
        let before = clock.now_ms();
        assert!(before >= first, "the refused advance did not move the clock back: {first} then {before}");
        assert!(before - first < day, "the refused advance did not move the clock forward: {first} then {before}");
    }
}
