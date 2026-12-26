//! The `Claim` and `Release` events of the mail domains (plan 9-3, Task 11; ruling 34): after each reconcile run the
//! package sends the supervisor each `active` domain name that it did not send yet, and releases each name that it sent
//! and that is not `active` now.
//!
//! Test rules: no sleep, no poll, no random input. The one time bound is `HANG_GUARD`, on a failure path only.
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::{Row, Value, test_id};
use ferrobase_packages::{Supervisor, SupervisorEvent};
use ferrobase_pkg_mailproto::MailInstance;
use ferrobase_pkg_mailproto::reconcile::{ReconcileReason, reconcile};
use ferrobase_pkg_mailproto::test_support::MailHarness;

const HANG_GUARD: Duration = Duration::from_secs(60);

const DOMAINS: &str = "mailproto/domains";

/// A supervisor that keeps each event.
#[derive(Default)]
struct Recorder(Mutex<Vec<SupervisorEvent>>);

impl Recorder {
    /// The events since the last take, in order.
    fn take(&self) -> Vec<SupervisorEvent> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Supervisor for Recorder {
    fn send(&self, event: SupervisorEvent) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(event);
    }
}

fn claim(name: &str) -> SupervisorEvent {
    SupervisorEvent::Claim { kind: "mail-domain".to_string(), value: name.to_string() }
}

fn release(name: &str) -> SupervisorEvent {
    SupervisorEvent::Release { kind: "mail-domain".to_string(), value: name.to_string() }
}

fn row(fields: &[(&str, &str)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), Value::Text((*value).to_string()))).collect()
}

async fn harness() -> (MailHarness, Arc<Recorder>) {
    let recorder = Arc::new(Recorder::default());
    let h = MailHarness::start_with_supervisor(recorder.clone()).await;
    (h, recorder)
}

/// Inserts the domain `name` with `status` and the coverage `manual`; gives its id (`id` has 1 to 12 bytes).
fn domain(h: &MailHarness, id: &str, name: &str, status: &str) -> String {
    let id = test_id(id);
    let fields = [("id", id.as_str()), ("name", name), ("status", status), ("coverage", "manual")];
    h.system().insert(DOMAINS, row(&fields)).expect("the domain");
    id
}

fn set(h: &MailHarness, id: &str, field: &str, value: &str) {
    h.system().update(DOMAINS, id, row(&[(field, value)]), None).expect("the change of the domain");
}

fn instance(h: &MailHarness) -> Arc<MailInstance> {
    MailInstance::of_context(h.cx()).expect("an instance")
}

async fn run(inst: &Arc<MailInstance>) {
    reconcile(inst, ReconcileReason::Changes).await.expect("the reconcile run");
}

/// A domain that becomes `active` is claimed one time; a `pending` or `failing` domain is not claimed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_when_a_domain_becomes_active() {
    let (h, events) = harness().await;
    let id = domain(&h, "dom-a", "example.com", "pending");
    domain(&h, "dom-f", "failing.test", "failing");
    let inst = instance(&h);
    run(&inst).await;
    assert_eq!(events.take(), []);
    set(&h, &id, "status", "active");
    run(&inst).await;
    assert_eq!(events.take(), [claim("example.com")]);
    run(&inst).await;
    assert_eq!(events.take(), [], "a name is claimed one time");
}

/// The claim comes from the tasks of the package: a change of `domains` runs the reconciler, which sends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_of_a_domain_claims_through_the_follow() {
    let (h, events) = harness().await;
    let inst = instance(&h);
    let mut passes = inst.passes();
    let tasks = inst.start_tasks();
    tokio::time::timeout(HANG_GUARD, passes.wait_for(|count| *count >= 1)).await.expect("the start ends").expect("the watch");
    assert_eq!(events.take(), []);
    let mut counts = inst.follow_counts();
    let before = counts.borrow().reconcile.batches;
    domain(&h, "dom-a", "example.com", "active");
    tokio::time::timeout(HANG_GUARD, counts.wait_for(|counts| counts.reconcile.batches > before))
        .await
        .expect("the batch")
        .expect("the watch");
    assert_eq!(events.take(), [claim("example.com")]);
    inst.stop();
    for task in tasks {
        tokio::time::timeout(HANG_GUARD, task).await.expect("the task ends at the stop").expect("the task does not panic");
    }
}

/// A name that leaves `active` (a new status, a delete, a new name) is released one time; the release comes before the
/// claim of the same run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_when_it_leaves_active_or_is_removed() {
    let (h, events) = harness().await;
    let failing = domain(&h, "dom-a", "a.test", "active");
    let removed = domain(&h, "dom-b", "b.test", "active");
    let renamed = domain(&h, "dom-c", "c.test", "active");
    domain(&h, "dom-d", "d.test", "active");
    let inst = instance(&h);
    run(&inst).await;
    assert_eq!(events.take(), [claim("a.test"), claim("b.test"), claim("c.test"), claim("d.test")]);
    set(&h, &failing, "status", "failing");
    run(&inst).await;
    assert_eq!(events.take(), [release("a.test")]);
    h.system().delete(DOMAINS, &removed, None).expect("the delete");
    run(&inst).await;
    assert_eq!(events.take(), [release("b.test")]);
    set(&h, &renamed, "name", "e.test");
    run(&inst).await;
    assert_eq!(events.take(), [release("c.test"), claim("e.test")]);
    run(&inst).await;
    assert_eq!(events.take(), [], "a name is released one time");
}

/// A run whose read of the domains fails releases nothing: the names that were sent stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_releases_nothing() {
    let (h, events) = harness().await;
    domain(&h, "dom-a", "example.com", "active");
    let inst = instance(&h);
    run(&inst).await;
    assert_eq!(events.take(), [claim("example.com")]);
    h.break_reads();
    reconcile(&inst, ReconcileReason::Changes).await.expect_err("the reads fail");
    assert_eq!(events.take(), []);
    // The set was kept: when the reads pass again, the name is not claimed a second time.
    h.database().script_reads_for_tests(&[]);
    run(&inst).await;
    assert_eq!(events.take(), []);
}

/// A server with no supervisor (`serve`, the default context): the run with an `active` domain ends as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_event_with_no_supervisor() {
    let h = MailHarness::start(&[]).await;
    domain(&h, "dom-a", "example.com", "active");
    h.make_user_with("ann", "member", Some("ann@example.com"), None);
    let count = reconcile(&instance(&h), ReconcileReason::Changes).await.expect("the reconcile run");
    assert_eq!((count.profiles, count.mailboxes), (1, 1), "{count:?}");
}

/// Two rows that differ only in case or in a last dot are one name of the router: one claim, and no release while one of
/// the rows stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_that_differ_in_case_are_one_name() {
    let (h, events) = harness().await;
    let upper = domain(&h, "dom-a", "Example.com.", "active");
    domain(&h, "dom-b", "example.com", "active");
    let inst = instance(&h);
    run(&inst).await;
    assert_eq!(events.take(), [claim("example.com")]);
    h.system().delete(DOMAINS, &upper, None).expect("the delete");
    run(&inst).await;
    assert_eq!(events.take(), []);
}

/// A run of a stopped instance sends no event: its supervisor is closing the org.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_run_sends_no_event() {
    let (h, events) = harness().await;
    domain(&h, "dom-a", "example.com", "active");
    let inst = instance(&h);
    inst.stop();
    let stopped = reconcile(&inst, ReconcileReason::Changes).await;
    assert_eq!(stopped.map_err(|error| error.code), Err("mail_reconcile_stopped"));
    assert_eq!(events.take(), []);
}

/// The first run of an open (a new instance) claims each `active` name again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_again_after_an_open() {
    let (h, events) = harness().await;
    domain(&h, "dom-a", "a.test", "active");
    domain(&h, "dom-b", "b.test", "active");
    domain(&h, "dom-p", "p.test", "pending");
    run(&instance(&h)).await;
    assert_eq!(events.take(), [claim("a.test"), claim("b.test")]);
    run(&instance(&h)).await;
    assert_eq!(events.take(), [claim("a.test"), claim("b.test")]);
}
