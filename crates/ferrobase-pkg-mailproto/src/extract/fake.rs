//! A fake [`Extractor`] for the tests of the extraction job (feature `test-support`): it starts no worker and parses
//! nothing. Each MIME type has an answer; a type with none is `NotSupported`. It keeps a log of its calls, can hold each
//! call until the test releases it, and has the `freed` counter that the test raises.
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use ferrobase_packages::rust_package::PackageFuture;
use tokio::sync::watch;

use crate::extract::adapter::{ExtractOutcome, Extractor};

/// The fake: see the module text.
#[derive(Debug)]
pub struct FakeExtractor {
    /// The answer of each type, after its one-time answers.
    answers: Mutex<BTreeMap<String, ExtractOutcome>>,
    /// The answers of each type that are given one time each, first.
    once: Mutex<BTreeMap<String, VecDeque<ExtractOutcome>>>,
    /// The type and the bytes of each call, in the order of the calls.
    calls: watch::Sender<Vec<(String, Vec<u8>)>>,
    /// While true, each call waits.
    held: watch::Sender<bool>,
    /// The counter of [`Extractor::freed`].
    freed: watch::Sender<u64>,
}

impl Default for FakeExtractor {
    fn default() -> FakeExtractor {
        FakeExtractor {
            answers: Mutex::default(),
            once: Mutex::default(),
            calls: watch::Sender::new(Vec::new()),
            held: watch::Sender::new(false),
            freed: watch::Sender::new(0),
        }
    }
}

impl FakeExtractor {
    /// A fake with no answer.
    #[must_use]
    pub fn new() -> FakeExtractor {
        FakeExtractor::default()
    }

    /// Each call for `mime` gives `outcome` (after the one-time answers).
    pub fn answer(&self, mime: &str, outcome: ExtractOutcome) {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner).insert(mime.to_string(), outcome);
    }

    /// The next call for `mime` gives `outcome`, one time.
    pub fn answer_once(&self, mime: &str, outcome: ExtractOutcome) {
        self.once.lock().unwrap_or_else(PoisonError::into_inner).entry(mime.to_string()).or_default().push_back(outcome);
    }

    /// The type and the bytes of each call so far.
    #[must_use]
    pub fn calls(&self) -> Vec<(String, Vec<u8>)> {
        self.calls.borrow().clone()
    }

    /// The log of the calls, for a test that waits for a count.
    #[must_use]
    pub fn watch_calls(&self) -> watch::Receiver<Vec<(String, Vec<u8>)>> {
        self.calls.subscribe()
    }

    /// Each later call waits until [`FakeExtractor::release`].
    pub fn hold(&self) {
        self.held.send_replace(true);
    }

    /// The calls that wait go on.
    pub fn release(&self) {
        self.held.send_replace(false);
    }

    /// Raises the `freed` counter, as the convert service does when a background place is freed.
    pub fn free(&self) {
        self.freed.send_modify(|count| *count = count.wrapping_add(1));
    }

    /// The answer of the next call for `mime`.
    fn next_answer(&self, mime: &str) -> ExtractOutcome {
        let once = self.once.lock().unwrap_or_else(PoisonError::into_inner).get_mut(mime).and_then(VecDeque::pop_front);
        once.or_else(|| self.answers.lock().unwrap_or_else(PoisonError::into_inner).get(mime).cloned())
            .unwrap_or(ExtractOutcome::NotSupported)
    }
}

impl Extractor for FakeExtractor {
    fn extract<'a>(&'a self, mime: &'a str, bytes: Vec<u8>) -> PackageFuture<'a, ExtractOutcome> {
        Box::pin(async move {
            self.calls.send_modify(|calls| calls.push((mime.to_string(), bytes)));
            let mut held = self.held.subscribe();
            // The sender is a field of `self`, so the watch cannot close here.
            let _ = held.wait_for(|held| !*held).await;
            self.next_answer(mime)
        })
    }

    fn freed(&self) -> watch::Receiver<u64> {
        self.freed.subscribe()
    }
}
