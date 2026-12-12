//! `ferrobase ota publish | rollback | retire | status | register` (spec section 9): the real binary on a data
//! directory, with plain JavaScript bundles that the test writes (`--allow-plain-js`).
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;
#[path = "common/ota.rs"]
#[allow(dead_code, reason = "the bundles of the store tests; this file uses the plain ones")]
mod ota_support;

use std::path::{Path, PathBuf};
use std::process::Output;

use common::{EXAMPLE, ferrobase, start_app};
use ferrobase::ota::Index;
use ota_support::{asset_path, plain_bundle};
use serde_json::Value;

const FINGERPRINT: &str = "5e9a21c0075632d98638";
const OTHER_FINGERPRINT: &str = "0123456789abcdef0123";

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// `ferrobase ota <args>`, to its end.
fn ota(args: &[&str]) -> Output {
    let mut all = vec!["ota"];
    all.extend_from_slice(args);
    ferrobase(&all).output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

/// The one JSON object of stdout.
fn json(output: &Output) -> Value {
    let out = stdout(output);
    assert_eq!(out.lines().count(), 1, "one line: {out:?} (stderr {})", stderr(output));
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out:?}"))
}

/// A plain JavaScript bundle with the text `label` in `<work>/<label>`.
fn bundle(work: &Path, label: &str, platform: &str, fingerprint: Option<&str>) -> PathBuf {
    let dir = work.join(label);
    std::fs::create_dir_all(&dir).unwrap();
    plain_bundle(&dir, platform, fingerprint, label);
    dir
}

/// `ota publish --bundle <dir> --allow-plain-js --json` on `data`, which must pass; gives its JSON.
fn publish(data: &Path, dir: &Path, more: &[&str]) -> Value {
    let mut args = vec!["publish", "--data", text(data), "--bundle", text(dir), "--allow-plain-js", "--json"];
    args.extend_from_slice(more);
    let output = ota(&args);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    json(&output)
}

/// The keys of an object, sorted.
fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

/// `ota status --json` as the index.
fn status(data: &Path) -> Index {
    let output = ota(&["status", "--data", text(data), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    serde_json::from_str(&stdout(&output)).unwrap()
}

#[test]
fn publish_status_rollback_and_retire_work_with_json() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let a = publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    assert_eq!(keys(&a), ["changed", "channel", "copied", "fingerprint", "platform", "retired", "updateId"]);
    assert_eq!(
        (a["channel"].as_str(), a["platform"].as_str(), a["fingerprint"].as_str()),
        (Some("production"), Some("android"), Some(FINGERPRINT))
    );
    assert_eq!((a["changed"].as_bool(), a["copied"].as_bool()), (Some(true), Some(true)));
    let b = publish(&data, &bundle(work.path(), "b", "android", Some(FINGERPRINT)), &[]);
    let (a_id, b_id) = (a["updateId"].as_str().unwrap(), b["updateId"].as_str().unwrap());
    assert_eq!(a_id.len(), 32);
    let index = status(&data);
    let line = &index.channels["production"]["android"][FINGERPRINT];
    assert_eq!(line.current, b_id);
    assert_eq!(line.releases.len(), 2);

    let output = ota(&["rollback", "--data", text(&data), "--platform", "android", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let rolled = json(&output);
    assert_eq!(keys(&rolled), ["changed", "channel", "fingerprint", "platform", "updateId"]);
    assert_eq!((rolled["updateId"].as_str(), rolled["changed"].as_bool()), (Some(a_id), Some(true)));
    assert_eq!(status(&data).channels["production"]["android"][FINGERPRINT].current, a_id);

    let output = ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", FINGERPRINT, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let retired = json(&output);
    assert_eq!(keys(&retired), ["active", "channel", "fingerprint", "platform"]);
    assert_eq!(retired["active"], false);
    assert!(!status(&data).channels["production"]["android"][FINGERPRINT].active);

    // iOS: the record of the binary first (`ota register`), then the bundle.
    let ios = bundle(work.path(), "ios", "ios", Some(OTHER_FINGERPRINT));
    let record = work.path().join("record.json");
    std::fs::write(&record, r#"{"groups": [], "frameworks": []}"#).unwrap();
    let output = ota(&["register", "--data", text(&data), "--fingerprint", OTHER_FINGERPRINT, "--record", text(&record), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let registered = json(&output);
    assert_eq!(registered["fingerprint"], OTHER_FINGERPRINT);
    assert_eq!(registered["record"], serde_json::json!({"groups": [], "frameworks": []}));
    assert_eq!(publish(&data, &ios, &[])["platform"], "ios");

    // Without --json: one result line, and nothing on stderr.
    let output = ota(&[
        "publish",
        "--data",
        text(&data),
        "--bundle",
        text(&bundle(work.path(), "c", "android", Some(FINGERPRINT))),
        "--allow-plain-js",
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output).lines().count(), 1, "{}", stdout(&output));
    assert!(stdout(&output).contains(FINGERPRINT), "{}", stdout(&output));
    assert_eq!(stderr(&output), "");
}

#[test]
fn publish_id_moves_an_update_from_staging_to_production() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let staged = publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &["--channel", "staging"]);
    let id = staged["updateId"].as_str().unwrap();
    assert_eq!(staged["channel"], "staging");
    let output = ota(&["publish", "--data", text(&data), "--id", id, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let moved = json(&output);
    assert_eq!(
        (moved["channel"].as_str(), moved["updateId"].as_str(), moved["copied"].as_bool()),
        (Some("production"), Some(id), Some(false))
    );
    let index = status(&data);
    assert_eq!(index.channels["staging"]["android"][FINGERPRINT].current, id);
    assert_eq!(index.channels["production"]["android"][FINGERPRINT].current, id);
}

#[test]
fn each_error_has_its_code_and_exit_1() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let fails = |args: &[&str], code: &str| {
        let mut all = args.to_vec();
        all.extend(["--data", text(&data), "--json"]);
        let output = ota(&all);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {}", stderr(&output));
        assert_eq!(json(&output)["error"]["code"], code, "{args:?}");
        assert!(json(&output)["error"]["message"].as_str().is_some_and(|m| !m.is_empty()), "{args:?}");
        assert!(stderr(&output).starts_with("error: "), "{args:?}: {}", stderr(&output));
    };
    let changed = bundle(work.path(), "changed", "android", Some(FINGERPRINT));
    std::fs::write(changed.join(asset_path("android")), "other bytes").unwrap();
    fails(&["publish", "--bundle", text(&changed), "--allow-plain-js"], "ota_bundle_invalid");
    let none = bundle(work.path(), "none", "android", None);
    fails(&["publish", "--bundle", text(&none), "--allow-plain-js"], "ota_no_fingerprint");
    let plain = bundle(work.path(), "plain", "android", Some(FINGERPRINT));
    fails(&["publish", "--bundle", text(&plain)], "plain_js_refused");
    fails(&["publish", "--id", "0123456789abcdef0123456789abcdef"], "ota_unknown_update");
    fails(&["rollback", "--platform", "android"], "no_earlier_release");
    let ios = bundle(work.path(), "ios", "ios", Some(FINGERPRINT));
    fails(&["publish", "--bundle", text(&ios), "--allow-plain-js"], "ios_link_set_missing");
    fails(&["retire", "--platform", "ios", "--fingerprint", FINGERPRINT], "ota_unknown_line");
    // A text error: exit 1 and the message on stderr only.
    let output = ota(&["rollback", "--data", text(&data), "--platform", "android"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert!(stderr(&output).starts_with("error: "), "{}", stderr(&output));
    // A damaged index: each command refuses it.
    publish(&data, &plain, &[]);
    std::fs::write(data.join("ota/index.json"), "{").unwrap();
    fails(&["status"], "ota_store_invalid");
    fails(&["rollback", "--platform", "android"], "ota_store_invalid");
}

/// Review of Task 14 (the reconcile): each `ota` command that changes the store writes the file `generation` again when
/// the index's own generation is newer (a change that stopped between its two renames), also when it fails. `ota
/// status` reads only and writes nothing (final review, S3).
#[test]
fn each_command_reconciles_a_stale_generation_file() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    let file = data.join("ota/generation");
    let index = status(&data);
    let good = format!("{} {}\n", index.generation, index.nonce);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), good);
    let stale = |file: &Path| std::fs::write(file, format!("{} {}\n", index.generation - 1, index.nonce)).unwrap();
    stale(&file);
    status(&data);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{} {}\n", index.generation - 1, index.nonce), "status");
    let output = ota(&["rollback", "--data", text(&data), "--platform", "android", "--json"]);
    assert_eq!(output.status.code(), Some(1), "a rollback with no earlier release fails: {}", stderr(&output));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), good, "a failed rollback");
    stale(&file);
    let output = ota(&["retire", "--data", text(&data), "--platform", "ios", "--fingerprint", FINGERPRINT, "--json"]);
    assert_eq!(output.status.code(), Some(1), "an unknown line: {}", stderr(&output));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), good, "a failed retire");
}

#[test]
fn a_bad_channel_is_exit_2() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let dir = bundle(work.path(), "a", "android", Some(FINGERPRINT));
    let usage = [
        vec!["publish", "--data", text(&data), "--bundle", text(&dir), "--channel", "A"],
        vec!["publish", "--data", text(&data), "--bundle", text(&dir), "--channel", "a_b"],
        vec!["rollback", "--data", text(&data), "--platform", "android", "--channel", ""],
        vec!["retire", "--data", text(&data), "--platform", "android", "--fingerprint", "5E9A21C0075632D98638"],
        vec!["publish", "--data", text(&data)],
        vec!["publish", "--data", text(&data), "--bundle", text(&dir), "--id", "0123456789abcdef0123456789abcdef"],
        vec!["rollback", "--data", text(&data), "--platform", "web"],
    ];
    for args in usage {
        let output = ota(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {}", stderr(&output));
    }
    assert!(!data.join("ota").exists(), "a usage error writes nothing");
}

#[test]
fn two_publishes_at_the_same_time_both_end_in_the_list() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let dirs = [bundle(work.path(), "a", "android", Some(FINGERPRINT)), bundle(work.path(), "b", "android", Some(FINGERPRINT))];
    let children: Vec<_> = dirs
        .iter()
        .map(|dir| {
            let all = ["ota", "publish", "--data", text(&data), "--bundle", text(dir), "--allow-plain-js", "--json"];
            ferrobase(&all).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
        })
        .collect();
    let outputs: Vec<Output> = children.into_iter().map(|child| child.wait_with_output().unwrap()).collect();
    let mut ids = Vec::new();
    for output in &outputs {
        assert_eq!(output.status.code(), Some(0), "{}", stderr(output));
        ids.push(json(output)["updateId"].as_str().unwrap().to_string());
    }
    let line = status(&data).channels["production"]["android"][FINGERPRINT].clone();
    let mut listed: Vec<String> = line.releases.iter().map(|r| r.update_id.clone()).collect();
    listed.sort();
    ids.sort();
    assert_eq!(listed, ids);
    assert!(ids.contains(&line.current), "{line:?}");
    // Both updates are in the store: no sweep of one process removed the other's import.
    for id in &ids {
        assert!(data.join("ota/updates").join(id).is_dir(), "{id}");
    }
}

#[test]
fn the_commands_work_beside_a_running_server() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let server = start_app(Path::new(EXAMPLE), &data);
    assert!(data.join("lock").exists(), "the server holds <data>/lock");
    let published = publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    assert_eq!(published["changed"], true);
    assert_eq!(status(&data).channels["production"]["android"][FINGERPRINT].current, published["updateId"].as_str().unwrap());
    drop(server);
}

#[test]
fn the_text_status_marks_the_current_release() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let output = ota(&["status", "--data", text(&data)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "no releases\n");
    let a = publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    let b = publish(&data, &bundle(work.path(), "b", "android", Some(FINGERPRINT)), &[]);
    let output = ota(&["rollback", "--data", text(&data), "--platform", "android"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let index = status(&data);
    let line = &index.channels["production"]["android"][FINGERPRINT];
    let (a_id, b_id) = (a["updateId"].as_str().unwrap(), b["updateId"].as_str().unwrap());
    let expected = format!(
        "production android {FINGERPRINT} active\n  * {a_id} {} publish\n    {b_id} {} publish\n",
        line.releases[0].released_at, line.releases[1].released_at
    );
    let output = ota(&["status", "--data", text(&data)]);
    assert_eq!(stdout(&output), expected);
}

/// Review of Task 13, finding 3: a line whose update lost its `native.json` shows as damaged; `status` and `retire`
/// still work, and a publish is refused.
#[test]
fn the_status_marks_a_damaged_line_and_retire_still_works() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let a = publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    publish(&data, &bundle(work.path(), "b", "android", Some(FINGERPRINT)), &[]);
    let a_id = a["updateId"].as_str().unwrap();
    std::fs::remove_file(data.join("ota/updates").join(a_id).join("native.json")).unwrap();
    let output = ota(&["status", "--data", text(&data)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let first = stdout(&output).lines().next().unwrap().to_string();
    assert_eq!(first, format!("production android {FINGERPRINT} active damaged"));
    assert!(stderr(&output).contains("warning:") && stderr(&output).contains(a_id), "{}", stderr(&output));
    let output = ota(&["status", "--data", text(&data), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    serde_json::from_str::<Index>(&stdout(&output)).unwrap();
    let output = ota(&["retire", "--data", text(&data), "--platform", "android", "--fingerprint", FINGERPRINT, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let output = ota(&[
        "publish",
        "--data",
        text(&data),
        "--bundle",
        text(&bundle(work.path(), "c", "android", Some(FINGERPRINT))),
        "--allow-plain-js",
        "--json",
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(json(&output)["error"]["code"], "ota_store_invalid");
}

/// Review of Task 13, finding 5: `register --replace` replaces a damaged record, with a warning and an audit line.
#[test]
fn register_replace_replaces_a_damaged_record() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let record = work.path().join("record.json");
    std::fs::write(&record, r#"{"groups": [], "frameworks": []}"#).unwrap();
    let stored = data.join(format!("ota/binaries/ios/{OTHER_FINGERPRINT}.json"));
    std::fs::create_dir_all(stored.parent().unwrap()).unwrap();
    std::fs::write(&stored, "{").unwrap();
    let args = ["register", "--data", text(&data), "--fingerprint", OTHER_FINGERPRINT, "--record", text(&record), "--json"];
    let output = ota(&args);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(json(&output)["error"]["code"], "ios_link_set_invalid");
    let mut replace = args.to_vec();
    replace.push("--replace");
    let output = ota(&replace);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(json(&output)["replaced"], "{");
    assert!(stderr(&output).contains("warning:") && stderr(&output).contains("replaced"), "{}", stderr(&output));
    let audit = std::fs::read_to_string(data.join("ota/audit.log")).unwrap();
    assert_eq!(audit.lines().count(), 1, "{audit}");
    assert_eq!(std::fs::read_to_string(&stored).unwrap(), "{\"groups\":[],\"frameworks\":[]}\n");
}

/// Review of Task 15, item 2: a publish that makes a new line of a channel and platform sets the other lines inactive,
/// and its stderr has one warning line that names each of them; a publish to an existing line warns nothing.
#[test]
fn a_publish_of_a_new_line_names_each_line_that_it_retires() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    const THIRD: &str = "fedcba9876543210fedc";
    let quiet = |dir: &Path| {
        let output = ota(&["publish", "--data", text(&data), "--bundle", text(dir), "--allow-plain-js"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        output
    };
    assert!(stderr(&quiet(&bundle(work.path(), "a", "android", Some(FINGERPRINT)))).is_empty());
    // OTHER is a new line: FINGERPRINT is set inactive, with a warning.
    // Review 17, item 8: one `warning:` line for each retired line, and no log line of it at the default level.
    let output = quiet(&bundle(work.path(), "b", "android", Some(OTHER_FINGERPRINT)));
    let warned: Vec<String> = stderr(&output).lines().map(String::from).collect();
    assert_eq!(warned.len(), 1, "{}", stderr(&output));
    assert!(
        warned[0].starts_with("warning: ") && warned[0].contains(&format!("set production android {FINGERPRINT} inactive")),
        "{warned:?}"
    );
    // A publish to FINGERPRINT again: an existing line, set active, no warning; then THIRD retires both others.
    assert!(stderr(&quiet(&bundle(work.path(), "c", "android", Some(FINGERPRINT)))).is_empty());
    let output = quiet(&bundle(work.path(), "d", "android", Some(THIRD)));
    let warned: Vec<String> = stderr(&output).lines().map(String::from).collect();
    assert_eq!(warned.len(), 2, "{}", stderr(&output));
    for fingerprint in [FINGERPRINT, OTHER_FINGERPRINT] {
        let named = format!("set production android {fingerprint} inactive");
        assert_eq!(warned.iter().filter(|line| line.starts_with("warning: ") && line.contains(&named)).count(), 1, "{warned:?}");
    }
    let line = |fingerprint: &str| status(&data).channels["production"]["android"][fingerprint].active;
    assert!(!line(FINGERPRINT) && !line(OTHER_FINGERPRINT) && line(THIRD));
}

/// Review of Task 16, item 2: the result of a publish names the lines that it retired. `--json` has the list
/// `retired` (fingerprints; empty when it retired none); the text form prints one stderr line for each, also when
/// `RUST_LOG=error` hides the log's warning.
#[test]
fn the_result_of_a_publish_names_the_lines_that_it_retired() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let first = publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    assert_eq!(first["retired"], serde_json::json!([]), "{first}");
    let second = publish(&data, &bundle(work.path(), "b", "android", Some(OTHER_FINGERPRINT)), &[]);
    assert_eq!(second["retired"], serde_json::json!([FINGERPRINT]), "{second}");

    const THIRD: &str = "fedcba9876543210fedc";
    let dir = bundle(work.path(), "c", "android", Some(THIRD));
    let output = ferrobase(&["ota", "publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js"])
        .env("RUST_LOG", "error")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let err = stderr(&output);
    assert!(!err.contains("WARN"), "RUST_LOG=error hides the log: {err}");
    let lines: Vec<&str> = err.lines().filter(|line| line.starts_with("warning: ")).collect();
    assert_eq!(lines.len(), 1, "{err}");
    assert!(lines[0].contains(&format!("production android {OTHER_FINGERPRINT}")) && lines[0].contains("inactive"), "{err}");
    assert!(stdout(&output).contains(THIRD), "{}", stdout(&output));

    // Review 17, item 8: at the default log level the retired line is said once (the warning line, not the log too).
    const FOURTH: &str = "0123401234012340abcd";
    let dir = bundle(work.path(), "d", "android", Some(FOURTH));
    let output = ferrobase(&["ota", "publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js"])
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let err = stderr(&output);
    let named: Vec<&str> = err.lines().filter(|line| line.contains(&format!("production android {THIRD}"))).collect();
    assert_eq!(named.len(), 1, "{err}");
    assert!(named[0].starts_with("warning: "), "{err}");
}

/// Review of Task 15, item 3: `register --replace` with the record `"all"` writes a warning line: only a debug binary
/// links every group, so an iOS update of any set then passes the record of that fingerprint.
#[test]
fn register_replace_with_all_warns() {
    let work = tempfile::tempdir().unwrap();
    let record = work.path().join("record.json");
    std::fs::write(&record, r#"{"groups": ["maps"], "frameworks": []}"#).unwrap();
    let all = work.path().join("all.json");
    std::fs::write(&all, "\"all\"").unwrap();
    let replaced = work.path().join("replaced");
    let args = ["register", "--data", text(&replaced), "--fingerprint", OTHER_FINGERPRINT, "--record", text(&record)];
    assert_eq!(ota(&args).status.code(), Some(0));
    for data in [replaced, work.path().join("fresh")] {
        let output = ota(&["register", "--data", text(&data), "--fingerprint", OTHER_FINGERPRINT, "--record", text(&all), "--replace"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let err = stderr(&output);
        let warned: Vec<&str> = err.lines().filter(|line| line.contains("every group")).collect();
        assert_eq!(warned.len(), 1, "{err}");
        assert!(warned[0].contains("WARN") && warned[0].contains(OTHER_FINGERPRINT), "{warned:?}");
    }
}

/// Final review, S8: `ota register` with the record `"all"` (no `--replace`) writes the same warning line as
/// `--replace` does.
#[test]
fn register_with_all_warns() {
    let work = tempfile::tempdir().unwrap();
    let all = work.path().join("all.json");
    std::fs::write(&all, "\"all\"").unwrap();
    let data = work.path().join("data");
    let output = ota(&["register", "--data", text(&data), "--fingerprint", OTHER_FINGERPRINT, "--record", text(&all)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let err = stderr(&output);
    let warned: Vec<&str> = err.lines().filter(|line| line.contains("every group")).collect();
    assert_eq!(warned.len(), 1, "{err}");
    assert!(warned[0].contains("WARN") && warned[0].contains(OTHER_FINGERPRINT), "{warned:?}");
}

/// Final review, S7: `ota register` of the record that the store holds moves the generation. A register that stopped
/// after the write of the record and before its commit is then committed by the next register of the same record, so
/// that a running server loads the record.
#[test]
fn register_again_moves_the_generation() {
    let work = tempfile::tempdir().unwrap();
    let record = work.path().join("record.json");
    std::fs::write(&record, r#"{"groups": ["maps"], "frameworks": []}"#).unwrap();
    let data = work.path().join("data");
    let args = ["register", "--data", text(&data), "--fingerprint", OTHER_FINGERPRINT, "--record", text(&record)];
    assert_eq!(ota(&args).status.code(), Some(0));
    let first = status(&data).generation;
    // What a register that stopped before its commit leaves: the record file of the same record, no new generation.
    let output = ota(&args);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(status(&data).generation, first + 1);
}

/// Each file and directory below `dir` (a link is not followed), with the bytes of each file: a snapshot that shows
/// any write or deletion.
fn tree(dir: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
        let Ok(read) = std::fs::read_dir(dir) else { return };
        for entry in read {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(base).unwrap().display().to_string();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                out.push((name, None));
                walk(&path, base, out);
            } else {
                out.push((name, Some(std::fs::read(&path).unwrap())));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Final review, S3: a store that had a change (its file `generation` is above 0) and has no `index.json` is a damaged
/// store, not an empty one. `ota status` says so and writes and deletes nothing; `ota publish` refuses and sweeps
/// nothing.
#[test]
fn a_missing_index_of_a_store_that_had_a_change_is_ota_store_invalid() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    let a = publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    let a_id = a["updateId"].as_str().unwrap().to_string();
    std::fs::remove_file(data.join("ota/index.json")).unwrap();
    let before = tree(&data.join("ota"));
    let output = ota(&["status", "--data", text(&data), "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    assert_eq!(json(&output)["error"]["code"], "ota_store_invalid");
    assert!(stderr(&output).contains("index.json"), "{}", stderr(&output));
    let output = ota(&["status", "--data", text(&data)]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    assert!(tree(&data.join("ota")) == before, "a read command writes and deletes nothing");
    let dir = bundle(work.path(), "b", "android", Some(FINGERPRINT));
    let output = ota(&["publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    assert_eq!(json(&output)["error"]["code"], "ota_store_invalid");
    let output = ota(&["publish", "--data", text(&data), "--id", &a_id, "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    assert_eq!(json(&output)["error"]["code"], "ota_store_invalid");
    assert!(tree(&data.join("ota")) == before, "a publish on a damaged store sweeps nothing");
}

/// Final review, S3: a store whose `updates/` holds an update and that has no `index.json` is damaged too (the index
/// is written before the first update enters `updates/`).
#[test]
fn a_missing_index_of_a_store_that_holds_updates_is_ota_store_invalid() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    std::fs::remove_file(data.join("ota/index.json")).unwrap();
    std::fs::remove_file(data.join("ota/generation")).unwrap();
    let before = tree(&data.join("ota"));
    let output = ota(&["status", "--data", text(&data), "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    assert_eq!(json(&output)["error"]["code"], "ota_store_invalid");
    let dir = bundle(work.path(), "b", "android", Some(FINGERPRINT));
    let output = ota(&["publish", "--data", text(&data), "--bundle", text(&dir), "--allow-plain-js", "--json"]);
    assert_eq!(json(&output)["error"]["code"], "ota_store_invalid");
    assert!(tree(&data.join("ota")) == before, "a publish on a damaged store writes nothing");
    // A new store (no change, no update) is the empty store, and `ota status` makes no store.
    let fresh = work.path().join("fresh");
    let output = ota(&["status", "--data", text(&fresh)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "no releases\n");
    assert!(!fresh.exists());
}

/// Final review, S3: `ota status` writes nothing, also when the file `generation` is not the pair of the index (a
/// read command does not reconcile it).
#[test]
fn status_does_not_reconcile_the_generation() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    publish(&data, &bundle(work.path(), "a", "android", Some(FINGERPRINT)), &[]);
    std::fs::write(data.join("ota/generation"), "7 0123456789abcdef\n").unwrap();
    let before = tree(&data.join("ota"));
    let output = ota(&["status", "--data", text(&data)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(tree(&data.join("ota")) == before, "ota status reconciled the generation");
}
