//! A test that sets the global tracing subscriber runs its body in a child process of this test binary. Under
//! `cargo test` all the tests of the binary share one process, and the process has only one global subscriber: the log
//! capture of `ferrobase::test_log`, the log routes of the in-process shards (`common::in_process`) and the captures of
//! the mail tests each need their own.
use std::process::Command;

/// The environment variable of the child: its value is the name of the test that the child runs.
const CHILD: &str = "FERROBASE_TEST_OWN_PROCESS";

/// `true` in the child: the caller then runs its body. In the parent it runs the test `test` (its path in this binary,
/// for example `mail_serve::a_refusal_is_one_warning_and_mail_failed`) alone in a child process, asserts that the test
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
