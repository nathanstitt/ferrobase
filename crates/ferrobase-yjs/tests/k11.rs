//! K11: a small update whose count is huge. A decode must not reserve memory for a count that the input cannot hold:
//! a few bytes must not make it touch a large block (a `HashMap` writes its control bytes) or reserve a very large one
//! (vendor/yrs/VENDORED.md, change 4). Each case runs in a child process (this binary again, with `K11_CASE` set on
//! the child command only), which prints its peak memory (`getrusage`) and its time; the child asserts that the decode
//! is `InvalidUpdate` and that the peak stays below 64 MiB. See `CASES` for which sites of change 4 the peak rule
//! can see.
//!
//! The update bytes come from the builders of `record_tests.rs` (`item_update`, `var_uint`, `var_string`), which use
//! no `yrs` type, so the same bytes can feed another engine (the spike `engines` subcommand runs them in y-octo).
use std::process::Command;
use std::time::Instant;

use ferrobase_yjs::{DocError, YDoc};
use yrs::sync::awareness::AwarenessUpdate;
use yrs::updates::decoder::Decode;

use crate::record_tests::{item_update, var_string, var_uint};

/// The variable that names the case that a child process runs. Only the command of a child sets it.
const K11_CASE: &str = "FERROBASE_YJS_K11_CASE";

/// The peak that a decode may reach, for the whole child process.
const PEAK_LIMIT_KIB: u64 = 64 * 1024;

/// The largest update that a caller passes to a decode (docs/specs/2026-12-17-sync-2d-design.md: 262,144 bytes).
const UPDATE_LIMIT: usize = 262_144;

/// The cases, by name: the bytes of each update.
fn case(name: &str) -> Vec<u8> {
    let mut any = Vec::new();
    match name {
        // A value: a map (tag 118) of 2^26 entries, with no entry.
        "any_map_2_26" => {
            any.push(118);
            var_uint(1 << 26, &mut any);
            item_update(5, 8, 1, &any)
        }
        // A value: an array (tag 117) of 2^31 entries, with no entry.
        "any_array_2_31" => {
            any.push(117);
            var_uint(1 << 31, &mut any);
            item_update(5, 8, 1, &any)
        }
        // Four nested maps of 2^26 entries, each with one entry: the next map.
        "any_nested_maps_4x2_26" => {
            for _ in 0..4 {
                any.push(118);
                var_uint(1 << 26, &mut any);
                var_string("a", &mut any);
            }
            any.push(126);
            item_update(5, 8, 1, &any)
        }
        // 128 nested maps of 2^26 entries (the depth limit of change 2), each with one entry, around a string that
        // fills the update to the size limit: each level may reserve for the bytes that remain, and all levels hold
        // their reservation at the same time.
        "any_nested_maps_128x2_26_at_size_limit" => {
            for _ in 0..128 {
                any.push(118);
                var_uint(1 << 26, &mut any);
                var_string("a", &mut any);
            }
            let frame = item_update(5, 8, 1, &any).len() + 4;
            any.push(119);
            var_string(&"x".repeat(UPDATE_LIMIT - frame), &mut any);
            let update = item_update(5, 8, 1, &any);
            assert!(update.len() <= UPDATE_LIMIT, "{} bytes", update.len());
            update
        }
        // The item content: a list of 2^31 `Any` values, with no value.
        "content_any_2_31" => item_update(5, 8, 1 << 31, &[]),
        // The item content: a list of 2^30 JSON strings, with no string.
        "content_json_2_30" => item_update(5, 2, 1 << 30, &[]),
        // The update: 2^26 clients, with no client.
        "update_clients_2_26" => {
            let mut out = Vec::new();
            var_uint(1 << 26, &mut out);
            out
        }
        // The update: one client with 2^31 blocks, with no block.
        "update_blocks_2_31" => {
            let mut out = Vec::new();
            var_uint(1, &mut out);
            var_uint(1 << 31, &mut out);
            var_uint(5, &mut out);
            var_uint(0, &mut out);
            out
        }
        // A state vector (the sync step 1 of a client, read by `YDoc::encode_diff`): 2^26 clients, with no client.
        "state_vector_clients_2_26" => {
            let mut out = Vec::new();
            var_uint(1 << 26, &mut out);
            out
        }
        // An awareness update: 2^26 clients, with no client.
        "awareness_clients_2_26" => {
            let mut out = Vec::new();
            var_uint(1 << 26, &mut out);
            out
        }
        // The twin: a map of 3 entries, with its 3 entries.
        "twin_map_3" => {
            any.push(118);
            var_uint(3, &mut any);
            for key in ["a", "b", "c"] {
                var_string(key, &mut any);
                any.push(126);
            }
            item_update(5, 8, 1, &any)
        }
        other => panic!("no case {other}"),
    }
}

/// The cases, with the site of change 4 (vendor/yrs/VENDORED.md) that each one reaches. The peak rule sees a site
/// whose reservation is a `HashMap` (sites 1, 3, 7, 8: the map writes its control bytes at the reservation). A `Vec`
/// reservation (sites 2, 4, 5, 6) is not written, so neither macOS nor Linux counts it in the resident memory: those
/// cases check the result only, and the mutation check of the Task 4b fix report shows that they stay green without
/// their cap: those four sites rest on code reading only, an open proof gap for the owner. Counting the requested
/// bytes needs a counting `#[global_allocator]`, which is `unsafe` code (an `unsafe impl GlobalAlloc`) and is
/// forbidden in this workspace without the owner's approval.
const CASES: [&str; 10] = [
    "update_clients_2_26",                    // site 1
    "update_blocks_2_31",                     // site 2
    "any_map_2_26",                           // site 3
    "any_nested_maps_4x2_26",                 // site 3, nested
    "any_nested_maps_128x2_26_at_size_limit", // site 3, at the depth and size limits
    "any_array_2_31",                         // site 4
    "content_json_2_30",                      // site 5
    "content_any_2_31",                       // site 6
    "state_vector_clients_2_26",              // site 7
    "awareness_clients_2_26",                 // site 8
];

/// The peak memory of this process in KiB (`ru_maxrss` is in bytes on macOS, in KiB on Linux).
fn peak_kib() -> u64 {
    let usage = nix::sys::resource::getrusage(nix::sys::resource::UsageWho::RUSAGE_SELF).unwrap_or_else(|e| panic!("getrusage: {e}"));
    let raw = u64::try_from(usage.max_rss()).unwrap_or_else(|e| panic!("{e}"));
    if cfg!(target_os = "macos") { raw / 1024 } else { raw }
}

/// Runs the test `test` of this file again in a child process for the case `name`, and gives whether the child ran
/// one test and passed, and its output. An exact filter that matches nothing also exits with success, so the output
/// must show one passed test.
fn in_child(test: &str, name: &str) -> (bool, String) {
    let binary = std::env::current_exe().unwrap_or_else(|e| panic!("current_exe: {e}"));
    let start = Instant::now();
    let output = Command::new(binary)
        .args(["--exact", &format!("k11::{test}"), "--nocapture", "--test-threads=1"])
        .env(K11_CASE, name)
        .output()
        .unwrap_or_else(|e| panic!("the child process: {e}"));
    let millis = start.elapsed().as_millis();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let passed = output.status.success() && text.contains("test result: ok. 1 passed");
    let line = text.lines().find_map(|l| l.find("k11 case=").map(|at| &l[at..])).unwrap_or("k11 (no line)");
    let failure = text.lines().find(|l| l.contains("peak ") || l.contains("assertion")).unwrap_or("");
    println!("{name}: {}, parent time {millis} ms, {line} {failure}", output.status);
    (passed, text)
}

/// The body of a child: decodes the case and prints its result, time and peak. A huge count must be `InvalidUpdate`,
/// the twin must apply, and the peak must stay below the limit.
fn child_body(name: &str) {
    let update = case(name);
    let before = peak_kib();
    let start = Instant::now();
    let doc = YDoc::new();
    let result = if name.starts_with("state_vector_") {
        doc.encode_diff(&update).map(|_| ())
    } else if name.starts_with("awareness_") {
        // `ferrobase-yjs` has no awareness function yet: the decode of `yrs` itself, mapped to the same error.
        AwarenessUpdate::decode_v1(&update).map(|_| ()).map_err(|_| DocError::InvalidUpdate)
    } else {
        doc.apply(&update)
    };
    let micros = start.elapsed().as_micros();
    let peak = peak_kib();
    println!("k11 case={name} bytes={} result={result:?} micros={micros} peak_kib_before={before} peak_kib={peak}", update.len());
    if name.starts_with("twin") {
        assert!(result.is_ok(), "{result:?}");
    } else {
        assert!(matches!(result, Err(DocError::InvalidUpdate)), "{result:?}");
    }
    assert!(peak < PEAK_LIMIT_KIB, "peak {peak} KiB");
}

/// K11: each huge count is `InvalidUpdate`, and the peak memory stays small.
#[test]
fn a_huge_count_is_invalid_update() {
    if let Ok(name) = std::env::var(K11_CASE) {
        child_body(&name);
        return;
    }
    let failed: Vec<String> = CASES
        .iter()
        .filter_map(|name| {
            let (passed, text) = in_child("a_huge_count_is_invalid_update", name);
            (!passed).then(|| format!("{name}:\n{text}"))
        })
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

/// The twin of K11: a map of 3 entries applies, with a small peak.
#[test]
fn a_normal_count_applies() {
    if let Ok(name) = std::env::var(K11_CASE) {
        child_body(&name);
        return;
    }
    let (passed, text) = in_child("a_normal_count_applies", "twin_map_3");
    assert!(passed, "{text}");
}
