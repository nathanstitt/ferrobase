//! `ferrobase ota publish | rollback | retire | status | register` (spec section 9): the commands of the update store
//! of a data directory; and `ota patch` and `ota embed`, the commands of an app's binary build (sections 10 and 12).
//!
//! Each store command takes only the lock of the store (`<data>/ota/lock`), never the lock of the data directory, so it
//! works beside a running server. Each command never asks a question. Exit 0: one result line, or with `--json` one
//! JSON object. Exit 1: `error: <message>` on stderr, and with `--json` `{"error": {"code", "message"}}` on stdout.
use std::path::{Path, PathBuf};

use ferrobase_build::{LinkedSet, Platform};
use serde_json::json;

use crate::build_command::{json_line, printable_lines};
use crate::migrate::Outcome;
use crate::ota::embed::{Binary, EmbedError};
use crate::ota::patch::{ONE_VERSION, PatchError};
use crate::ota::{Channel, Damage, Index, OtaError, PlainJs, Released, Source, Store};

/// What `ota publish` releases.
#[derive(Debug, Clone)]
pub enum PublishFrom {
    /// A `build-native` output directory: it is imported first.
    Bundle(PathBuf),
    /// An update id that the store holds (in any channel).
    Id(String),
}

/// The store of `data`, with its file `generation` reconciled with the index (review of Task 14): each command that
/// changes the store closes the window of a change that stopped between its two renames, also when it fails. `ota
/// status` reads only (final review, S3).
fn open(data: &Path) -> Result<Store, OtaError> {
    let store = Store::open(data);
    store.reconcile_generation()?;
    Ok(store)
}

/// The time of a release: seconds since 1970.
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// Exit 0 with `value` as one JSON line, or `line` and a line end.
fn done(json: bool, value: &serde_json::Value, line: &str) -> Outcome {
    let stdout = if json { json_line(value) } else { format!("{}\n", printable_lines(line)) };
    Outcome { code: 0, stdout, stderr: String::new() }
}

/// Exit 1 with the error on stderr, and with `json` the error object on stdout.
fn failed(json: bool, error: &OtaError) -> Outcome {
    failed_with(json, error.code(), &error.to_string())
}

/// Exit 1 with the message on stderr, and with `json` the error object of `code` on stdout.
fn failed_with(json: bool, code: &str, message: &str) -> Outcome {
    let stdout = if json { json_line(&json!({"error": {"code": code, "message": message}})) } else { String::new() };
    Outcome { code: 1, stdout, stderr: format!("error: {}\n", printable_lines(message)) }
}

/// The outcome of `ota patch` and `ota embed` with the worklets warning of the app (if any) before its stderr.
fn with_worklets_warning(app: &Path, outcome: Outcome) -> Outcome {
    match crate::ota::patch::worklets_warning(app) {
        Some(warning) => Outcome { stderr: format!("{}\n{}", printable_lines(warning.trim_end()), outcome.stderr), ..outcome },
        None => outcome,
    }
}

/// `ota patch`: writes the patch of One into `<app>/patches/` and prints the `patchedDependencies` lines; with `check`,
/// checks that the installed One has the patch (spec section 10). Both print the worklets warning.
#[must_use]
pub fn patch(app: &Path, check: bool, json: bool) -> Outcome {
    let failed = |error: &PatchError| failed_with(json, error.code(), &error.to_string());
    let outcome = if check {
        match crate::ota::patch::check_installed(app) {
            Ok(()) => done(json, &json!({"ok": true}), "ok"),
            Err(error) => failed(&error),
        }
    } else {
        // The warnings go to stderr at once, before the write: a write that fails or stops still gives them.
        let mut warn = |replaced: &[String]| {
            let mut notes = String::new();
            for path in replaced {
                let line = format!(
                    "warning: replaced {path} (a file of the ferrobase patch: its old section had other text, and the embedded text replaces it)"
                );
                notes.push_str(&format!("{}\n", printable_lines(&line)));
            }
            // A stderr that cannot be written does not stop the command: the result is in its exit code and stdout.
            let _ = std::io::Write::write_all(&mut std::io::stderr().lock(), notes.as_bytes());
        };
        match crate::ota::patch::write_patch(app, &mut warn) {
            Ok(written) => {
                let (key, entry) = (format!("one@{ONE_VERSION}"), written.entry);
                let value = json!({"patch": entry, "patchedDependencies": {key.clone(): entry}});
                let lines =
                    format!("patchedDependencies:\n    {key}: {entry}\nadd these lines to pnpm-workspace.yaml and run pnpm install");
                let mut notes = String::new();
                for path in &written.kept {
                    notes.push_str(&format!("{}\n", printable_lines(&format!("kept {path} (not a file of the ferrobase patch)"))));
                }
                Outcome { stderr: notes, ..done(json, &value, &lines) }
            }
            Err(error) => failed(&error),
        }
    };
    with_worklets_warning(app, outcome)
}

/// `ota embed`: prints the embedded manifest of the bundle (the same bytes with and without `--json`; `--json` changes
/// only the form of an error), and for an iOS bundle writes the binary's link-set record to `record_out` (spec
/// sections 6 and 12). A usage error (an iOS bundle with no `--record-out`, an Android bundle with it or with
/// `--debug`) is exit 2.
#[must_use]
pub fn embed(app: &Path, bundle: &Path, binary: Binary, record_out: Option<&Path>, json: bool) -> Outcome {
    let outcome = match crate::ota::embed::embed(app, bundle, binary, record_out) {
        Ok(line) => Outcome { code: 0, stdout: line, stderr: String::new() },
        Err(EmbedError::Usage(message)) => Outcome { code: 2, stdout: String::new(), stderr: format!("error: {message}\n") },
        Err(error) => failed_with(json, error.code(), &error.to_string()),
    };
    with_worklets_warning(app, outcome)
}

/// The JSON of a release or a rollback, and its text line.
fn released(json: bool, released: &Released, copied: Option<bool>, verb: &str) -> Outcome {
    let mut value = json!({
        "channel": released.channel,
        "platform": released.platform.as_str(),
        "fingerprint": released.fingerprint,
        "updateId": released.current,
        "changed": released.changed,
    });
    if let Some(copied) = copied {
        value["copied"] = json!(copied);
        // Review of Task 16, item 2: a publish names the lines that it set inactive.
        value["retired"] = json!(released.retired);
    }
    let no_change = if released.changed { "" } else { " (no change)" };
    let (channel, platform, fingerprint) = (&released.channel, released.platform.as_str(), &released.fingerprint);
    let line = format!("{channel} {platform} {fingerprint}: {verb} {}{no_change}", released.current);
    let outcome = done(json, &value, &line);
    if json {
        return outcome;
    }
    // The text form says it on stderr also when RUST_LOG hides the log's warning.
    let stderr: String = released
        .retired
        .iter()
        .map(|other| {
            let text = format!(
                "warning: the publish of the new line {channel} {platform} {fingerprint} set {channel} {platform} {other} inactive (its binaries now get 426; publish to it to set it active again)"
            );
            format!("{}\n", printable_lines(&text))
        })
        .collect();
    Outcome { stderr, ..outcome }
}

/// `ota publish`: imports the bundle (or takes an update of the store) and releases it to `channel` (source `publish`).
#[must_use]
pub fn publish(data: &Path, from: &PublishFrom, channel: &Channel, plain_js: PlainJs, json: bool) -> Outcome {
    let store = match open(data) {
        Ok(store) => store,
        Err(error) => return failed(json, &error),
    };
    let result = match from {
        PublishFrom::Bundle(bundle) => {
            store.import_and_release(bundle, plain_js, channel, Source::Publish, now()).map(|(imported, done)| (done, imported.copied))
        }
        PublishFrom::Id(id) => store.release(channel, id, Source::Publish, now()).map(|done| (done, false)),
    };
    match result {
        Ok((done, copied)) => released(json, &done, Some(copied), "current is"),
        Err(error) => failed(json, &error),
    }
}

/// `ota rollback`: a release rollback (section 8).
#[must_use]
pub fn rollback(data: &Path, channel: &Channel, platform: Platform, fingerprint: Option<&str>, to: Option<&str>, json: bool) -> Outcome {
    match open(data).and_then(|store| store.rollback(channel, platform, fingerprint, to)) {
        Ok(done) => released(json, &done, None, "rolled back to"),
        Err(error) => failed(json, &error),
    }
}

/// `ota retire`: sets `active: false` on a line.
#[must_use]
pub fn retire(data: &Path, channel: &Channel, platform: Platform, fingerprint: &str, json: bool) -> Outcome {
    match open(data).and_then(|store| store.retire(channel, platform, fingerprint)) {
        Ok(()) => {
            let value = json!({"channel": channel.as_str(), "platform": platform.as_str(), "fingerprint": fingerprint, "active": false});
            done(json, &value, &format!("{} {} {fingerprint}: inactive", channel.as_str(), platform.as_str()))
        }
        Err(error) => failed(json, &error),
    }
}

/// `ota status`: the index, as its JSON or as text: one line for each line of the index, and one indented line for each
/// release, with `*` at the current one. A read command writes and deletes nothing (final review, S3): it does not
/// reconcile the file `generation`.
#[must_use]
pub fn status(data: &Path, json: bool) -> Outcome {
    let (index, damaged) = match Store::open(data).status() {
        Ok(read) => read,
        Err(error) => return failed(json, &error),
    };
    // A release whose update is damaged does not stop the status (review of Task 13): its line is marked, and each one
    // is a warning line.
    let warnings: String = damaged
        .iter()
        .map(|damage| {
            format!(
                "warning: {} {} {} is damaged: {}\n",
                damage.channel,
                damage.platform,
                damage.fingerprint,
                printable_lines(&damage.reason)
            )
        })
        .collect();
    if json {
        return match serde_json::to_value(&index) {
            Ok(value) => Outcome { stderr: warnings, ..done(true, &value, "") },
            Err(error) => failed(true, &OtaError::Io { action: "write", path: data.join("ota/index.json"), source: error.into() }),
        };
    }
    Outcome { code: 0, stdout: printable_lines(&status_text(&index, &damaged)), stderr: warnings }
}

/// The text of `ota status`; a line with a damaged release ends with `damaged`.
fn status_text(index: &Index, damaged: &[Damage]) -> String {
    let mut text = String::new();
    for (channel, platforms) in &index.channels {
        for (platform, lines) in platforms {
            for (fingerprint, line) in lines {
                let state = if line.active { "active" } else { "inactive" };
                let damage =
                    damaged.iter().any(|d| d.channel == *channel && d.platform.as_str() == platform && d.fingerprint == *fingerprint);
                let mark = if damage { " damaged" } else { "" };
                text.push_str(&format!("{channel} {platform} {fingerprint} {state}{mark}\n"));
                for release in &line.releases {
                    let mark = if release.update_id == line.current { "*" } else { " " };
                    let source = match release.source {
                        Source::Serve => "serve",
                        Source::Publish => "publish",
                    };
                    text.push_str(&format!("  {mark} {} {} {source}\n", release.update_id, release.released_at));
                }
            }
        }
    }
    if text.is_empty() { "no releases\n".to_string() } else { text }
}

/// `ota register`: keeps the link-set record of an iOS binary (the file that `ota embed` wrote for it) under its
/// fingerprint.
#[must_use]
pub fn register(data: &Path, fingerprint: &str, record: &Path, replace: bool, json: bool) -> Outcome {
    let invalid =
        |reason: String| OtaError::LinkSet(ferrobase_build::BuildError::IosLinkSetInvalid { file: record.display().to_string(), reason });
    let read = std::fs::read_to_string(record)
        .map_err(|source| OtaError::Io { action: "read", path: record.to_path_buf(), source })
        .and_then(|text| {
            ferrobase_build::no_duplicate_keys(&text).map_err(|error| invalid(error.to_string()))?;
            ferrobase_json::from_str::<serde_json::Value>(&text).map_err(|error| invalid(error.to_string()))
        })
        .and_then(|value| LinkedSet::from_json(&value).map_err(OtaError::LinkSet));
    let written = open(data).and_then(|store| Ok((store, read?))).and_then(|(store, set)| {
        let replaced = if replace {
            store.replace_ios_binary(fingerprint, &set)?
        } else {
            store.register_ios_binary(fingerprint, &set).map(|()| None)?
        };
        Ok((set, replaced))
    });
    match written {
        Ok((set, replaced)) => {
            let mut value = json!({"fingerprint": fingerprint, "record": set.to_json()});
            let line = format!("ios {fingerprint}: the record {}", set.to_json());
            let Some(old) = replaced else { return done(json, &value, &line) };
            // `--replace` of a record that the store had: a warning, and the audit file of the store has a line.
            value["replaced"] = json!(old);
            let stderr = format!(
                "warning: the record of {fingerprint} replaced {} (a line is in {})\n",
                printable_lines(&old),
                data.join("ota/audit.log").display()
            );
            Outcome { stderr, ..done(json, &value, &line) }
        }
        Err(error) => failed(json, &error),
    }
}
