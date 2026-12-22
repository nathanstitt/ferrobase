//! The helpers that more than one test module uses.

/// The environment variable that names the test that a child process of this test binary runs.
const ALONE_VARIABLE: &str = "FERROBASE_RC_ALONE";

/// The line that the child prints after `body` returns.
const BODY_DONE: &str = "the body of the test returned";

/// Runs `body` alone in a child process of this test binary: no compile of another test moves the compiler's
/// counters for the whole process between the reads of `body`. `module` is the `module_path!()` of the test's file
/// and `name` the name of its test function. In the child (the variable names the test), runs `body`. In the parent,
/// runs the test in the child and asserts that `body` returned and that the child ended with success.
pub fn alone(module: &str, name: &str, body: impl FnOnce()) {
    let test = test_path(module, name);
    if std::env::var(ALONE_VARIABLE).ok().as_deref() == Some(test.as_str()) {
        body();
        println!("{BODY_DONE}");
        return;
    }
    let exe = std::env::current_exe().unwrap_or_else(|e| panic!("the test program: {e}"));
    let output = std::process::Command::new(exe)
        .args(["--exact", &test, "--nocapture", "--test-threads", "1"])
        .env(ALONE_VARIABLE, &test)
        .output()
        .unwrap_or_else(|e| panic!("cannot start the child: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = format!("status {:?}\n{stdout}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{report}");
    assert!(stdout.contains(BODY_DONE), "the child did not run the test: {report}");
}

/// The name of a test for `--exact`: the module path without the name of the crate, then the function's name.
fn test_path(module: &str, name: &str) -> String {
    match module.split_once("::") {
        Some((_, path)) => format!("{path}::{name}"),
        None => name.to_string(),
    }
}
