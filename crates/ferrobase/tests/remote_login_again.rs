//! Spec test 12 (plan remote-cli-1, Task 8, L3): a new `login` of a context first gets the new credential, then revokes
//! the old one that `login` made, so 60 sign-ins in one context (more than the limit of 50 live tokens) leave one.

use std::{collections::BTreeSet, os::unix::fs::PermissionsExt as _, path::Path};

use ferrobase_testlog::private_tempdir;

use crate::remote_support::{RemoteApp, credential_file, document};

/// Sets the mode of the directory `dir`.
fn set_mode(dir: &Path, mode: u32) {
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// I1 (a) (fix round 1): the second login stores its token over the copy of the first, then cannot save the contexts
/// file (the configuration directory is read-only; the credentials directory below it is not). Neither token stays
/// valid: the new one has no entry, and the copy of the old one is gone.
#[test]
fn a_failed_save_leaves_no_login_token() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    let output = app.login(home.path(), "s", "ann", &[]);
    assert_eq!(output.status.code(), Some(0), "login: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(app.live_token_ids("ann").len(), 1, "the first login made one token");
    let credentials = credential_file(home.path(), "s");
    let config = credentials.parent().and_then(Path::parent).expect("the configuration directory").to_owned();

    set_mode(&config, 0o500);
    let output = app.login(home.path(), "s", "ann", &["--json"]);
    set_mode(&config, 0o700);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "login with a read-only configuration directory: {stderr}");
    assert_eq!(document(&output)["error"]["code"], "token_store", "the save failed: {stderr}");
    assert_eq!(app.live_token_ids("ann"), BTreeSet::new(), "no token of a login stays valid: {stderr}");
    assert!(!credentials.exists(), "no copy of a revoked token stays");
}

/// L3.
#[test]
fn sixty_logins_leave_one_token() {
    let app = RemoteApp::start();
    let home = private_tempdir();
    for round in 0..60 {
        let output = app.login(home.path(), "again", "ann", &[]);
        assert_eq!(output.status.code(), Some(0), "login {round}: {}", String::from_utf8_lossy(&output.stderr));
    }
    let token = RemoteApp::stored_token(home.path(), "again");
    let (status, current) = app.token_current(&token);
    assert_eq!(status, 200, "the last token works: {}", current["error"]);
    let id = current["token"]["id"].as_str().expect("an id").to_owned();
    assert_eq!(app.live_token_ids("ann"), BTreeSet::from([id]), "one live token: the token of the last login");
}
