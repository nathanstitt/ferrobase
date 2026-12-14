//! The panic hook (Task 5 of part 1e-4). The hook is process-wide, so this binary has exactly one test.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use ferrobase_data::TestClock;
use ferrobase_log::layer::Delivery;
use ferrobase_log::sentry::{SentryClient, SentryConfig, install_panic_hook};
use ferrobase_log::test_support::RecordingTransport;
use zeroize::Zeroizing;

/// The longest wait for a thread of a test; it ends a test that hangs, and a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);

static OLD_HOOK_CALLS: AtomicUsize = AtomicUsize::new(0);

fn panic_in_thread() {
    let outcome = std::thread::spawn(|| panic!("panic-marker-g4")).join();
    assert!(outcome.is_err(), "the thread panicked");
}

#[test]
fn g4_a_panic_is_an_event_and_the_old_hook_runs() {
    std::panic::set_hook(Box::new(|_| {
        OLD_HOOK_CALLS.fetch_add(1, Ordering::SeqCst);
    }));
    let transport = RecordingTransport::new();
    let (delivery, _parts) = Delivery::new(Arc::new(TestClock::at(1_800_000_000_000)));
    let config = SentryConfig {
        dsn: Zeroizing::new("https://pubkey@o.example/1".to_owned()),
        environment: "test-env".to_owned(),
        sample_rate: 1.0,
        transport: Arc::new(Arc::clone(&transport)),
    };
    delivery.set_sentry(Some(SentryClient::new(config).expect("a client")));
    install_panic_hook(&delivery);
    install_panic_hook(&delivery);

    panic_in_thread();
    // The hook flushes before the thread ends, so the envelope is here after the join.
    assert_eq!(transport.envelopes().len(), 1, "one envelope for one panic");
    let (done, wait) = mpsc::channel();
    let waiting = Arc::clone(&transport);
    let thread = std::thread::spawn(move || {
        waiting.reach(1);
        let _ = done.send(());
    });
    wait.recv_timeout(HANG_GUARD).expect("the envelope came within the hang guard");
    thread.join().expect("the thread ended");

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
    let outcome =
        std::thread::Builder::new().name("sentry-transport".to_owned()).spawn(|| panic!("panic-marker-g4")).expect("a thread").join();
    assert!(outcome.is_err(), "the thread panicked");
    assert_eq!(transport.envelopes().len(), 1, "no envelope for a panic on the transport thread");
    assert_eq!(OLD_HOOK_CALLS.load(Ordering::SeqCst), 2, "the old hook still ran");

    delivery.set_sentry(None);
    panic_in_thread();
    assert_eq!(transport.envelopes().len(), 1, "no client: no second envelope");
    assert_eq!(OLD_HOOK_CALLS.load(Ordering::SeqCst), 3, "the old hook ran again");
    // Leaves the process hook as the default again.
    drop(std::panic::take_hook());
}
