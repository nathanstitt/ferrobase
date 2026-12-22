//! The panic hook (Task 5 of part 1e-4; plan 9-1, ruling 17). The hook and the global subscriber are process-wide, and
//! the other tests of this binary run in the same process, so the test runs its work in a child process of its own (the
//! test binary again, with only this test). The global subscriber is the routing layer of a shard ([`LogRoutes`]): a panic goes to the delivery of the
//! nearest `org` span of the thread that panics, else to the delivery of the process.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_log::LogRoutes;
use ferrobase_log::sentry::{SentryClient, SentryConfig, install_panic_hook};
use ferrobase_log::test_support::RecordingTransport;
use zeroize::Zeroizing;

/// The longest wait for a thread of a test; it ends a test that hangs, and a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);

static OLD_HOOK_CALLS: AtomicUsize = AtomicUsize::new(0);

fn panic_in_thread() {
    let outcome = ferrobase_log::spawn_thread(|| panic!("panic-marker-g4")).join();
    assert!(outcome.is_err(), "the thread panicked");
}

/// A client that sends to `transport`.
fn client_of(transport: &Arc<RecordingTransport>) -> SentryClient {
    let config = SentryConfig {
        dsn: Zeroizing::new("https://pubkey@o.example/1".to_owned()),
        environment: "test-env".to_owned(),
        sample_rate: 1.0,
        transport: Arc::new(Arc::clone(transport)),
    };
    SentryClient::new(config).expect("a client")
}

/// Returns when `transport` has `n` envelopes, within the hang guard.
fn reach(transport: &Arc<RecordingTransport>, n: usize) {
    let (done, wait) = mpsc::channel();
    let waiting = Arc::clone(transport);
    let thread = ferrobase_log::spawn_thread(move || {
        waiting.reach(n);
        let _ = done.send(());
    });
    wait.recv_timeout(HANG_GUARD).expect("the envelope came within the hang guard");
    thread.join().expect("the thread ended");
}

#[test]
fn g4_a_panic_is_an_event_and_the_old_hook_runs() {
    const CHILD: &str = "FERROBASE_PANIC_HOOK_CHILD";
    if std::env::var_os(CHILD).is_some() {
        panic_hook_in_this_process();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "panic_hook::g4_a_panic_is_an_event_and_the_old_hook_runs", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .expect("the child ran");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "the child failed: {stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "the child ran the test: {stdout}");
}

/// The work of the test; it changes the panic hook and the global subscriber of the process.
fn panic_hook_in_this_process() {
    std::panic::set_hook(Box::new(|_| {
        OLD_HOOK_CALLS.fetch_add(1, Ordering::SeqCst);
    }));
    ferrobase_testlog::keep_call_sites_open();
    let transport = RecordingTransport::new();
    // The delivery of the process: a thread that runs in no `org` span logs here (ruling 17).
    let routes = LogRoutes::new(false);
    tracing::dispatcher::set_global_default(routes.dispatch().clone()).expect("the global subscriber");
    routes.process().set_sentry(Some(client_of(&transport)));
    install_panic_hook();
    install_panic_hook();

    panic_in_thread();
    reach(&transport, 1);
    assert_eq!(transport.envelopes().len(), 1, "one envelope for one panic");

    let envelopes = transport.envelopes();
    let event = envelopes[0].event().expect("an event envelope");
    let exception = event.exception.values.first().expect("an exception");
    assert_eq!(exception.ty, "panic");
    // The panic text can hold data: only the fixed text and the location go (the controller's ruling).
    assert_eq!(exception.value.as_deref(), Some("panic"));
    let message = event.message.as_deref().expect("a message with the location");
    assert!(message.starts_with("panic ") && message.contains("panic_hook.rs:"), "the location: {message}");
    for bytes in transport.bytes() {
        assert!(!String::from_utf8_lossy(&bytes).contains("panic-marker-g4"), "the payload of the panic is in an envelope");
    }
    assert_eq!(OLD_HOOK_CALLS.load(Ordering::SeqCst), 1, "the old hook ran one time");

    // A panic on the thread of the transport is not sent (ruling 18: its consumer would wait on itself).
    let outcome = ferrobase_log::thread("sentry-transport").spawn(|| panic!("panic-marker-g4")).expect("a thread").join();
    assert!(outcome.is_err(), "the thread panicked");
    assert_eq!(transport.envelopes().len(), 1, "no envelope for a panic on the transport thread");
    assert_eq!(OLD_HOOK_CALLS.load(Ordering::SeqCst), 2, "the old hook still ran");

    // Ruling 17: a panic of a thread that runs the work of an org (in its `org` span) goes to the client of the org,
    // not to the process.
    let org = routes.org("acme");
    let org_delivery = org.delivery.clone();
    let org_transport = RecordingTransport::new();
    org_delivery.set_sentry(Some(client_of(&org_transport)));
    let worker = org.span.in_scope(|| ferrobase_log::thread("org-work").spawn(|| panic!("panic-marker-g4")).expect("a thread"));
    assert!(worker.join().is_err(), "the thread panicked");
    reach(&org_transport, 1);
    assert_eq!(org_transport.envelopes().len(), 1, "the panic of the work of the org is in its own Sentry");
    assert_eq!(org_transport.envelopes()[0].event().expect("an event").exception.values[0].ty, "panic");
    assert_eq!(transport.envelopes().len(), 1, "the panic of the org is not in the Sentry of the process");
    assert_eq!(OLD_HOOK_CALLS.load(Ordering::SeqCst), 3, "the old hook ran for the org too");
    org_delivery.set_sentry(None);

    routes.process().set_sentry(None);
    panic_in_thread();
    assert_eq!(transport.envelopes().len(), 1, "no client: no second envelope");
    assert_eq!(OLD_HOOK_CALLS.load(Ordering::SeqCst), 4, "the old hook ran again");
    // Leaves the process hook as the default again.
    drop(std::panic::take_hook());
}
