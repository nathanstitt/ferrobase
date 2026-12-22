//! A test that must start in a process with no global tracing subscriber runs its body in a child process of this test
//! binary. Under `cargo test` all the tests of the binary share one process, and its global subscriber is the log of the
//! tests (`crate::log_lines`). Only a test of the first install of a global subscriber needs this
//! (`test_log_dispatch`); a test that reads its log lines uses `crate::log_lines`.
use std::process::Command;

/// The environment variable of the child: its value is the name of the test that the child runs.
const CHILD: &str = "FERROBASE_TEST_OWN_PROCESS";

/// `true` in the child: the caller then runs its body. In the parent it runs the test `test` (its path in this binary,
/// for example `test_log_dispatch::a_capture_that_starts_during_a_rolldown_build_does_not_break_its_spans`) alone in a child process, asserts that the test
/// ran and passed, and gives `false`: the caller then returns.
pub fn is_child(test: &str) -> bool {
    if std::env::var(CHILD).ok().as_deref() == Some(test) {
        return true;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads", "1"])
        .env(CHILD, test)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = format!("status {:?}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "the child process of {test}: {report}");
    assert!(stdout.contains("test result: ok. 1 passed"), "the child process ran no test {test}: {report}");
    false
}
