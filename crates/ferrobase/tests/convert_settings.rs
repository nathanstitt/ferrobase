//! The convert settings on the binary (plan 2d-4, Task 5): a served app owns one convert service, made with the settings
//! that the start read.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time. The test waits for the ready line of the server.
#[path = "common/server_code.rs"]
#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod server_code;

#[allow(dead_code, reason = "each test binary uses a part of the helpers")]
mod common;

use serde_json::{Value, json};

/// The settings of the convert service of the served app (the test route of `test-support`).
fn convert_of(server: &common::Server) -> Value {
    let url = format!("{}/_test/convert", server.url);
    let response = ureq::get(&url).call().unwrap_or_else(|error| panic!("{url}: {error}"));
    serde_json::from_str(&response.into_string().unwrap()).unwrap()
}

/// S3: the app of a start with `--convert-workers 3` owns one service with 3 workers, and the other five settings of it
/// are the defaults; the file gives the five others when the flags are left out, and a flag wins over the file.
#[test]
fn the_app_object_owns_one_convert() {
    let app = server_code::fixture_copy("rpc");
    let data = common::private_dir();
    {
        let server = common::start_app_with(app.path(), data.path(), &["--convert-workers", "3"]);
        let shown = convert_of(&server);
        let expected =
            json!({ "workers": 3, "waitMs": 30_000, "memoryMb": 1024, "cpuMs": 60_000, "timeoutMs": 120_000, "requireLandlock": true });
        assert_eq!(shown, expected, "{shown}");
    }
    let file = data.path().join("ferrobase.toml");
    let text = "[convert]\nworkers = 9\nwaitMs = 5\nmemoryMb = 512\ncpuMs = 2000\ntimeoutMs = 4000\nrequireLandlock = false\n";
    std::fs::write(&file, text).unwrap();
    std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let server = common::start_app_with(app.path(), data.path(), &["--convert-workers", "3", "--convert-timeout-ms", "7000"]);
    let shown = convert_of(&server);
    let expected = json!({ "workers": 3, "waitMs": 5, "memoryMb": 512, "cpuMs": 2000, "timeoutMs": 7000, "requireLandlock": false });
    assert_eq!(shown, expected, "{shown}");
}
