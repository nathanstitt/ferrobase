//! The typed peer handles of Rust packages on a real binary (plan mail-1b, Task 7, ruling 14): the probe package
//! `fbitipprobe` takes the `ItipReceiver` that `fbtest` gives through `PackagePool::handle` on `ferrobase-test serve`.
//! An active package that started gives its handle; an inactive package and a package that is not installed give `None`.
//! The tests of the handle types are in `crates/ferrobase-packages/tests/rust_packages.rs`; the stop of a package on a
//! live uninstall is in `operation_live.rs`.
//!
//! Test rules: no sleep, no poll, no time bound but `HANG_GUARD` on a failure path, no random input.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::path::Path;

use common::{PUBLIC_URL, Server, example_copy, ferrobase_test, private_dir, start_command};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

/// The app of the example with `fbtest` and `fbitipprobe` installed.
fn app() -> tempfile::TempDir {
    let app = example_copy();
    let file = app.path().join("package.json");
    let mut package: Value = serde_json::from_str(&std::fs::read_to_string(&file).expect("package.json")).expect("JSON");
    package["ferrobase"]["packages"] = json!(["fbtest", "fbitipprobe"]);
    std::fs::write(file, package.to_string()).expect("package.json");
    app
}

/// `ferrobase-test serve` of `app`; `fbtest` is active when `token` is true (its required secret `token` has a value),
/// else inactive.
fn start(app: &Path, data: &Path, token: bool) -> Server {
    let (app, data) = (app.to_str().expect("a path"), data.to_str().expect("a path"));
    let mut command = ferrobase_test(&["serve", "--app", app, "--data", data, "--port", "0", "--public-url", PUBLIC_URL]);
    if token {
        command.env("FERROBASE_PKG_FBTEST_TOKEN", "t1");
    }
    start_command(&mut command)
}

/// The status and the JSON body of `GET <path>`; it fails the test when it hangs for `HANG_GUARD`.
fn get(server: &Server, path: &str) -> (u16, Value) {
    let agent = ureq::AgentBuilder::new().timeout(HANG_GUARD).build();
    let response = match agent.get(&format!("{}{path}", server.url)).call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("the request did not get an answer: {error}"),
    };
    let status = response.status();
    let text = response.into_string().expect("the body");
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// H2: an active package that started gives its handle. The probe hands its message to the receiver of `fbtest`, and
/// `fbtest` recorded it.
#[test]
fn an_active_package_gives_its_handle() {
    let (app, data) = (app(), private_dir());
    let server = start(app.path(), data.path(), true);
    assert_eq!(get(&server, "/api/fbtest/itip"), (200, json!([])), "no message before the probe");

    assert_eq!(get(&server, "/api/fbitipprobe/receive?package=fbtest"), (200, json!({ "handle": "received" })));

    let (status, taken) = get(&server, "/api/fbtest/itip");
    assert_eq!(status, 200, "{taken}");
    let expected = json!([{
        "user": "probe-user",
        "sender": "organizer@example.test",
        "verified": true,
        "method": "Request",
        "message": "<probe@example.test>",
    }]);
    assert_eq!(taken, expected, "the receiver of fbtest took the one message");
}

/// H3: an inactive package (its required secret has no value) has no entry: the probe gets `None`. The twin is H2.
#[test]
fn an_inactive_package_gives_none() {
    let (app, data) = (app(), private_dir());
    let server = start(app.path(), data.path(), false);
    let (status, _) = get(&server, "/api/fbtest/itip");
    assert_eq!(status, 503, "fbtest is inactive");

    assert_eq!(get(&server, "/api/fbitipprobe/receive?package=fbtest"), (200, json!({ "handle": "none" })));
}

/// H4: a package that is not installed gives `None`. The twin, in the same server: `fbtest` gives its handle.
#[test]
fn a_package_that_is_not_installed_gives_none() {
    let (app, data) = (app(), private_dir());
    let server = start(app.path(), data.path(), true);

    assert_eq!(get(&server, "/api/fbitipprobe/receive?package=dav"), (200, json!({ "handle": "none" })));
    assert_eq!(get(&server, "/api/fbitipprobe/receive?package=fbtest"), (200, json!({ "handle": "received" })), "the twin");
}
