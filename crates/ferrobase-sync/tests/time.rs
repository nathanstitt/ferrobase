//! The clock-driven timer (`ferrobase_sync::time`): a wait on time ends when the clock passes it, also on the
//! `TestClock` that a test moves. No test here waits on real time; `HANG_GUARD` only turns a hang into a failure
//! with a name.
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ferrobase_data::Clock;
use ferrobase_sync::{
    test_support::{HANG_GUARD, TestClock},
    time::{SystemTimer, Timer, every, until},
};
use tokio::sync::mpsc;

/// The start of each test clock: a time in 2001, far from 0, so that "back 2 hours" stays positive.
const START: i64 = 1_000_000_000_000;
const HOUR: i64 = 3_600_000;

fn ms(ms: i64) -> Duration {
    Duration::from_millis(u64::try_from(ms).expect("a test duration is positive"))
}

/// Awaits `future`; a hang fails the test with `what`.
async fn guarded<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG_GUARD, future).await {
        Ok(value) => value,
        Err(_) => panic!("hang: {what}"),
    }
}

/// Gives the other tasks of the runtime turns, so that a task that could end has ended.
async fn let_tasks_run() {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn sleep_ends_when_the_clock_passes() {
    let clock = TestClock::at(START);
    let sleeper = tokio::spawn(clock.sleep_until(START + 10_000));
    guarded("the sleeper registers", clock.sleeping(1)).await;
    clock.advance(ms(9_999));
    let_tasks_run().await;
    assert!(!sleeper.is_finished(), "the sleeper ended 1 ms early");
    clock.advance(ms(1));
    guarded("the sleeper ends at its time", sleeper).await.expect("the sleeper task");
}

#[tokio::test]
async fn sleepers_wake_in_time_order() {
    let clock = TestClock::at(START);
    let sleepers: Vec<_> = [1_000, 2_000, 3_000].into_iter().map(|after| tokio::spawn(clock.sleep_until(START + after))).collect();
    guarded("three sleepers register", clock.sleeping(3)).await;
    clock.advance(ms(2_000));
    let_tasks_run().await;
    let ended: Vec<bool> = sleepers.iter().map(tokio::task::JoinHandle::is_finished).collect();
    assert_eq!(ended, [true, true, false]);
    // The positive control of the third: it ends at its own time.
    clock.advance(ms(1_000));
    for sleeper in sleepers {
        guarded("each sleeper ends", sleeper).await.expect("a sleeper task");
    }
}

#[tokio::test]
async fn a_time_that_has_passed_ends_at_once() {
    let clock = TestClock::at(START);
    guarded("a past time", clock.sleep_until(START - 1)).await;
    guarded("the time now", clock.sleep_until(START)).await;
}

/// A `work` for `every` that counts its runs and sends one message for each run.
fn counting_work(
    count: &Arc<AtomicUsize>,
    sender: mpsc::UnboundedSender<()>,
) -> impl Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static {
    let count = count.clone();
    move || {
        let (count, sender) = (count.clone(), sender.clone());
        Box::pin(async move {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = sender.send(());
        })
    }
}

#[tokio::test]
async fn every_runs_once_for_each_period() {
    let clock = TestClock::at(START);
    let count = Arc::new(AtomicUsize::new(0));
    let (sender, mut runs) = mpsc::unbounded_channel();
    let task = every(Arc::new(clock.clone()), 60_000, counting_work(&count, sender));
    for round in 1..=3 {
        guarded("the task of every sleeps", clock.sleeping(1)).await;
        clock.advance(ms(60_000));
        guarded("the work runs", runs.recv()).await.expect("a run");
        assert_eq!(count.load(Ordering::SeqCst), round);
    }
    // Before the next period the work does not run.
    guarded("the task of every sleeps again", clock.sleeping(1)).await;
    clock.advance(ms(59_999));
    let_tasks_run().await;
    assert_eq!(count.load(Ordering::SeqCst), 3);
    drop(task);
    // The task ends, and with it the work and its sender: the channel closes.
    assert!(guarded("the channel closes", runs.recv()).await.is_none(), "the task ran after the drop of Every");
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn until_gives_none_at_the_time() {
    let clock = TestClock::at(START);
    let waiting = tokio::spawn({
        let clock = clock.clone();
        async move { until(&clock, START + 10_000, std::future::pending::<()>()).await }
    });
    guarded("until sleeps", clock.sleeping(1)).await;
    clock.advance(ms(10_000));
    assert_eq!(guarded("until ends at the time", waiting).await.expect("the task"), None);
    // The positive control: a future that is ready gives its value.
    assert_eq!(guarded("a ready future", until(&clock, START + 20_000, async { 7 })).await, Some(7));
}

#[tokio::test]
async fn timer_clock_goes_back() {
    let clock = TestClock::at(START);
    let sleeper = tokio::spawn(clock.sleep_until(START + HOUR));
    let count = Arc::new(AtomicUsize::new(0));
    let (sender, mut runs) = mpsc::unbounded_channel();
    let task = every(Arc::new(clock.clone()), HOUR, counting_work(&count, sender));
    guarded("the sleeper and every sleep", clock.sleeping(2)).await;
    clock.set(START - 2 * HOUR);
    let_tasks_run().await;
    assert!(!sleeper.is_finished(), "the sleeper ended when the clock went back");
    assert_eq!(count.load(Ordering::SeqCst), 0, "every ran when the clock went back");
    // Back to the start and 1 ms before the hour: still nothing ends.
    clock.advance(ms(3 * HOUR - 1));
    let_tasks_run().await;
    assert!(!sleeper.is_finished(), "the sleeper ended before its time");
    assert_eq!(count.load(Ordering::SeqCst), 0);
    clock.advance(ms(1));
    guarded("the sleeper ends at its time", sleeper).await.expect("the sleeper task");
    guarded("every runs at its time", runs.recv()).await.expect("a run");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    drop(task);
}

#[tokio::test]
async fn system_timer_ends() {
    let timer = SystemTimer;
    guarded("a past time on the system timer", timer.sleep_until(timer.now_ms() - 1)).await;
}
