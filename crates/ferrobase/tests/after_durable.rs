//! The durable `after` runs in the binary (plan g88, Task 3): a commit stores one row of `_jobs` (kind `after`) for each
//! change with an `after` hook, and the after runner of the backend runs it. The fixture is `tests/fixtures/seed`. No
//! test sleeps or bounds a time; a process that does not end fails at the hang guard of `exit_output`.
use crate::common;

use std::path::Path;

use common::seed::{db_of, fixture_app, report_of, run, seed_command, stderr_of, table};

const DEMO_SERVER: &str = "packages/demo/server/index.ts";

/// A fresh seed run of the fixture `app` into `dir`.
fn fresh(app: &Path, dir: &Path) -> std::process::Output {
    run(&mut seed_command(app, dir, "test", &[]))
}

/// Ruling 11 of g88 (the answer to Q9) with ruling 9 of plan 4d: an `after` row that fails at its last attempt fails a
/// fresh seed run, as a failed job does, and the error names the row (`<package>/<collection>:<operation>:<ordinal>`).
/// The drain of the run moves its clock through each retry. Mutation: `failed_jobs` reads only the kind `job` → the run
/// is `done`.
#[test]
fn a_failed_after_row_fails_a_fresh_seed_run() {
    let app = fixture_app();
    let server = "import { hooks } from 'ferrobase:server'\n\
        hooks.after('demo/notes', 'create', () => { throw new Error('after broken') })\n";
    std::fs::write(app.path().join(DEMO_SERVER), server).unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let output = fresh(app.path(), dir.path());
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    let error = &stderr[stderr.find("seed_job_failed").unwrap_or_else(|| panic!("no seed_job_failed: {stderr}"))..];
    assert!(error.contains("demo/demo/notes:create:0 (after 5 attempts"), "{error}");
    assert!(error.contains("after broken"), "{error}");
    let failed: Vec<_> = table(&db_of(dir.path()), "_jobs").into_iter().filter(|row| row["kind"] == "after").collect();
    assert!(!failed.is_empty() && failed.iter().all(|row| row["state"] == "failed"), "{failed:?}");
}

/// The twin: an `after` hook that ends well leaves no row, and the run is `done`.
#[test]
fn a_fresh_seed_run_runs_each_after_row_to_its_end() {
    let app = fixture_app();
    let dir = ferrobase_testlog::private_tempdir();
    let report = report_of(&fresh(app.path(), dir.path()));
    assert_eq!(report["state"], "done", "{report}");
    assert!(table(&db_of(dir.path()), "_jobs").is_empty(), "each after row and each job ended");
    assert_eq!(table(&db_of(dir.path()), "demo_logs").len(), 3, "the job of each after run ran");
}
