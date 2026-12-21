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
    time::{SystemTimer, Timer, WallTimer, every, until},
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
    let sleeper = ferrobase_spawn::spawn(clock.sleep_until(START + 10_000));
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
    let sleepers: Vec<_> =
        [1_000, 2_000, 3_000].into_iter().map(|after| ferrobase_spawn::spawn(clock.sleep_until(START + after))).collect();
    guarded("three sleepers register", clock.sleeping(3)).await;
    clock.advance(ms(2_000));
    let mut sleepers = sleepers.into_iter();
    let (first, second, third) = (sleepers.next().expect("1 s"), sleepers.next().expect("2 s"), sleepers.next().expect("3 s"));
    guarded("the sleeper at 1 s ends", first).await.expect("a sleeper task");
    guarded("the sleeper at 2 s ends", second).await.expect("a sleeper task");
    assert!(!third.is_finished(), "the sleeper at 3 s ended at 2 s");
    // The positive control of the third: it ends at its own time.
    clock.advance(ms(1_000));
    guarded("the sleeper at 3 s ends", third).await.expect("a sleeper task");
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
    let task = every("count", Arc::new(clock.clone()), ms(60_000), counting_work(&count, sender)).expect("a period above 0");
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
    let waiting = ferrobase_spawn::spawn({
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
    let sleeper = ferrobase_spawn::spawn(clock.sleep_until(START + HOUR));
    let count = Arc::new(AtomicUsize::new(0));
    let (sender, mut runs) = mpsc::unbounded_channel();
    let task = every("count", Arc::new(clock.clone()), ms(HOUR), counting_work(&count, sender)).expect("a period above 0");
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
    guarded("a relative wait of 0 on the system timer", timer.sleep(Duration::ZERO)).await;
}

#[tokio::test]
async fn every_refuses_a_period_of_zero() {
    let clock = TestClock::at(START);
    let count = Arc::new(AtomicUsize::new(0));
    let (sender, _runs) = mpsc::unbounded_channel();
    let refused = every("the trim", Arc::new(clock.clone()), Duration::ZERO, counting_work(&count, sender.clone()));
    let message = refused.expect_err("a period of 0 was taken").to_string();
    assert!(message.contains("the trim") && message.contains('0'), "{message}");
    // The positive control: 1 ms is a period.
    let started = every("the trim", Arc::new(clock), ms(1), counting_work(&count, sender));
    assert!(started.is_ok());
}

#[tokio::test]
async fn every_counts_its_first_period_from_the_call() {
    let clock = TestClock::at(START);
    let count = Arc::new(AtomicUsize::new(0));
    let (sender, mut runs) = mpsc::unbounded_channel();
    let task = every("count", Arc::new(clock.clone()), ms(60_000), counting_work(&count, sender)).expect("a period above 0");
    // No await between the call and the move of the clock: the task has not run yet. A first period that the task
    // computed when it first ran would end at START + 120 s, and the work would not run here.
    clock.advance(ms(60_000));
    guarded("the first run, one period after the call", runs.recv()).await.expect("a run");
    drop(task);
}

#[tokio::test]
async fn every_goes_on_after_a_panic_of_its_work() {
    let clock = TestClock::at(START);
    let runs_so_far = Arc::new(AtomicUsize::new(0));
    let (sender, mut runs) = mpsc::unbounded_channel();
    let work = {
        let runs_so_far = runs_so_far.clone();
        move || -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let (runs_so_far, sender) = (runs_so_far.clone(), sender.clone());
            Box::pin(async move {
                if runs_so_far.fetch_add(1, Ordering::SeqCst) == 0 {
                    panic!("the first run of the work fails");
                }
                let _ = sender.send(());
            })
        }
    };
    let task = every("the flush", Arc::new(clock.clone()), ms(60_000), work).expect("a period above 0");
    guarded("the first wait", clock.sleeping(1)).await;
    clock.advance(ms(60_000));
    // The schedule goes on: the task sleeps again after the panic, and the next run sends.
    guarded("the wait after the panic", clock.sleeping(1)).await;
    assert_eq!(runs_so_far.load(Ordering::SeqCst), 1, "the first run did not run");
    clock.advance(ms(60_000));
    guarded("the run after the panic", runs.recv()).await.expect("a run");
    assert_eq!(runs_so_far.load(Ordering::SeqCst), 2);
    drop(task);
}

/// The time of the system clock in these tests: a wall clock that the test sets, beside tokio's paused clock.
fn wall() -> (TestClock, WallTimer<TestClock>) {
    let clock = TestClock::at(START);
    (clock.clone(), WallTimer(clock))
}

#[tokio::test(start_paused = true)]
async fn a_relative_wait_is_not_stretched_when_the_wall_clock_goes_back() {
    let (clock, timer) = wall();
    let waiting = ferrobase_spawn::spawn(timer.sleep(Duration::from_secs(10)));
    tokio::task::yield_now().await;
    clock.set(START - 2 * HOUR);
    tokio::time::advance(Duration::from_millis(9_999)).await;
    assert!(!waiting.is_finished(), "a relative wait of 10 s ended early");
    tokio::time::advance(Duration::from_millis(1)).await;
    // The guard is 60 s of tokio's time: a wait that the step back stretched to 2 h 10 s fails it.
    guarded("a relative wait of 10 s ends after 10 s", waiting).await.expect("the task");
}

#[tokio::test(start_paused = true)]
async fn a_jump_forward_ends_an_absolute_wait_at_the_next_step() {
    let (clock, timer) = wall();
    let waiting = ferrobase_spawn::spawn(timer.sleep_until(START + 10 * 60_000));
    tokio::task::yield_now().await;
    // The wall clock jumps past the time (a suspend, or a set of the clock): the wait ends at its next step,
    // which comes after at most 60 s of tokio's time.
    clock.set(START + 10 * 60_000);
    tokio::time::advance(Duration::from_secs(60)).await;
    guarded("an absolute wait ends at the step after the jump", waiting).await.expect("the task");
    // The positive control: with no jump, an absolute wait of 10 minutes does not end after 60 s.
    let (_clock, timer) = wall();
    let waiting = ferrobase_spawn::spawn(timer.sleep_until(START + 10 * 60_000));
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished(), "an absolute wait ended before its time");
    waiting.abort();
}
