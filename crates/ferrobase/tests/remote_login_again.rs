//! Spec test 12 (plan remote-cli-1, Task 8, L3): a new `login` of a context first gets the new credential, then revokes
//! the old one that `login` made, so 60 sign-ins in one context (more than the limit of 50 live tokens) leave one.

use std::collections::BTreeSet;

use crate::{common::private_dir, remote_support::RemoteApp};

/// L3.
#[test]
fn sixty_logins_leave_one_token() {
    let app = RemoteApp::start();
    let home = private_dir();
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
