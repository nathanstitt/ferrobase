//! The log capture of the tests (`ferrobase::test_log`) and a Rolldown build in flight. Its own process: the global
//! subscriber of the capture is not installed when the test starts, as in a test binary whose first capture starts
//! while other tests run.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. Each step waits on an event.
use crate::own_process;

use std::{future::Future, path::Path, sync::mpsc, task::Poll, thread::JoinHandle};

const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

/// A thread that holds a scoped subscriber of the text format (`DEBUG` and up) until `release` gets a message, as a
/// test of `log_format` does while other tests run.
fn scoped_subscriber(ready: mpsc::Sender<()>, release: mpsc::Receiver<()>) -> JoinHandle<()> {
    ferrobase_log::spawn_thread(move || {
        let subscriber = tracing_subscriber::fmt().with_writer(std::io::sink).with_max_level(tracing::Level::DEBUG).finish();
        ferrobase::test_log::scoped(subscriber, || {
            ready.send(()).expect("the test waits");
            release.recv().expect("the test releases");
        });
    })
}

/// A Rolldown build makes its bundle span before it waits on its module tasks, and the spans of its later stages are
/// children of it. While scoped subscribers of other tests are live, a capture that another thread starts between
/// the two must not make the build panic: before the fix, the bundle span had the id that the no-op dispatcher gives
/// (`Id(57005)`, because the scoped subscribers made the interest of each call site "always"), and the global
/// subscriber of the capture panicked when it cloned that id for a child span ("tried to clone Id(57005), but no
/// span exists").
#[tokio::test(flavor = "current_thread")]
async fn a_capture_that_starts_during_a_rolldown_build_does_not_break_its_spans() {
    // Its own process: the test is about the first install of the global subscriber of `ferrobase::test_log`, and the
    // process of the other tests has the log of the tests (`crate::log_lines`) as its global subscriber.
    if !own_process::is_child("test_log_dispatch::a_capture_that_starts_during_a_rolldown_build_does_not_break_its_spans") {
        return;
    }
    let (ready, ready_rx) = mpsc::channel();
    let mut releases = Vec::new();
    let mut threads = Vec::new();
    // Two, as when two tests of `log_format` run at once: with one live dispatcher, `tracing` asks only the default of
    // the registering thread for the interest of a new call site.
    for _ in 0..2 {
        let (release, release_rx) = mpsc::channel();
        releases.push(release);
        threads.push(scoped_subscriber(ready.clone(), release_rx));
    }
    for _ in 0..2 {
        ready_rx.recv().expect("each scoped subscriber is live");
    }

    let mut build = std::pin::pin!(ferrobase_build::build_schema_bundle(Path::new(EXAMPLE), "notes"));
    // The first poll creates the bundle span and ends when the build waits on its module tasks: this current-thread
    // runtime runs them only after the poll.
    let first = std::future::poll_fn(|cx| Poll::Ready(build.as_mut().poll(cx))).await;
    assert!(first.is_pending(), "the build waits on its module tasks after its first poll");
    // Another test's capture starts now, on its own thread.
    ferrobase_log::spawn_thread(|| drop(ferrobase::test_log::Capture::start())).join().expect("the capture starts");
    let bundle = build.await.expect("the schema of the example bundles");
    assert!(!bundle.is_empty(), "the bundle has code");

    for release in releases {
        release.send(()).expect("the thread waits");
    }
    for thread in threads {
        thread.join().expect("the scoped subscriber ends");
    }
}
