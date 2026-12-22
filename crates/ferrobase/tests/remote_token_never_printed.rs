//! Spec test 8 (plan remote-cli-1, Task 8): `status`, a refused request (exit 5) and `--verbose` hold no part of the
//! secret on stdout or stderr.

use ferrobase_testlog::private_tempdir;

use crate::{
    common::token_for,
    remote_support::{RemoteApp, run, run_with_stdin, secret_parts_in},
};

/// stdout and stderr of `output` as one text.
fn shown(output: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// Spec test 8.
#[test]
fn no_part_of_the_token_is_printed() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    let output = app.login(home.path(), "s", "ann", &["--verbose"]);
    assert_eq!(output.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&output.stderr));
    let token = RemoteApp::stored_token(home.path(), "s");
    assert_eq!(secret_parts_in(&token, &shown(&output)), 0, "login --verbose shows parts of the token");

    for args in [&["status"][..], &["status", "--verbose"], &["status", "--json", "--verbose"]] {
        let output = run(&mut app.remote(home.path(), args));
        assert_eq!(output.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        assert!(shown(&output).contains("ann@example.test"), "{args:?} shows the user");
        assert_eq!(secret_parts_in(&token, &shown(&output)), 0, "{args:?} shows parts of the token");
    }
    let verbose = run(&mut app.remote(home.path(), &["status", "--verbose"]));
    assert!(String::from_utf8_lossy(&verbose.stderr).contains("GET /api/auth/tokens/current 200"), "the verbose line");

    // A session token is refused by `tokens/current` (403 `not_allowed`): the login fails with exit 5.
    let session = token_for(app.data.path(), "ann");
    let mut command = app.remote(home.path(), &["login", "--url", app.url(), "--context", "x", "--token-stdin", "--verbose"]);
    let output = run_with_stdin(&mut command, &format!("{session}\n"));
    assert_eq!(output.status.code(), Some(5), "a refused login: {}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stderr).contains("403"), "the verbose line of the refusal");
    assert_eq!(secret_parts_in(&session, &shown(&output)), 0, "the refusal shows parts of the token");
}
