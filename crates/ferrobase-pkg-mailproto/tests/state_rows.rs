//! The measurement of state rows (plan mail-2, Task 15, ruling 35; spec 32, risk 9): a small run of
//! `test_support::state_rows::run` gives the right counts. The example `state_rows` prints the times; this test asserts
//! no time.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use ferrobase_pkg_mailproto::test_support::state_rows::run;

/// SR1: 3 members and 10 deliveries give 30 state rows; the backfill of one new member gives 10 more, in one page.
#[tokio::test]
async fn small_run_counts_rows() {
    let report = run(3, 10).await.expect("the run");
    assert_eq!((report.members, report.messages), (3, 10));
    assert_eq!(report.state_rows, 30, "one state row for each member and message");
    assert_eq!(report.state_rows_after_backfill, 40, "the new member gets one state row for each message");
    assert_eq!(report.backfill_ms_per_page.len(), 1, "10 messages are one page of the backfill");
    assert!(report.db_bytes > 0, "the database is on disk");
}
