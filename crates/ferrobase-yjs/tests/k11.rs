//! K11 and K12: the decode memory of an input whose counts are huge or over a read limit.
//!
//! K11: a small update whose count is huge. A decode must not reserve memory for a count that the input cannot hold:
//! a few bytes must not make it touch a large block (a `HashMap` writes its control bytes) or reserve a very large one.
//! K12: an input of the transfer size (64 MiB, `yjs.maxTransferBytes`) whose count is over a limit of
//! `PRODUCTION_READ_LIMITS` is refused before y-octo allocates for it (docs/specs/2026-12-17-sync-2d-design.md, section
//! 26, "K11 at the transfer and state sizes").
//!
//! Each case runs in a child process (this binary again, with `FERROBASE_YJS_K11_CASE` set on the child command
//! only), which prints its peak memory (`getrusage`) and asserts the result and the memory rule.
//!
//! The update bytes come from the builders of `record_tests.rs` (`item_update`, `var_uint`, `var_string`), which use
//! no type of the engine.
use std::process::Command;
use std::time::Instant;

use ferrobase_yjs::{DocError, PRODUCTION_READ_LIMITS, YDoc};
use y_octo::Awareness;

use crate::record_tests::{SERVER_CLIENT_ID, item_update, item_update_head, var_string, var_uint, var_uint_len};

/// The variable that names the case that a child process runs. Only the command of a child sets it.
const K11_CASE: &str = "FERROBASE_YJS_K11_CASE";

/// The peak that a decode may reach (K11, the whole child process) or the growth that it may cause (K12).
const PEAK_LIMIT_KIB: u64 = 64 * 1024;

/// The largest update that a caller passes to a decode (docs/specs/2026-12-17-sync-2d-design.md: 262,144 bytes).
const UPDATE_LIMIT: usize = 262_144;

/// The largest first update of a client (spec 12.4, `yjs.maxTransferBytes`): 64 MiB.
const TRANSFER_BYTES: usize = 64 << 20;

/// The K11 cases, by name: the bytes of each update.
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
        // 128 nested maps of 2^26 entries (the depth limit), each with one entry, around a string that fills the
        // update to the size limit.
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

/// The K11 cases, each a count that the input cannot hold, at each place where a decode reads a count: the clients and
/// the blocks of an update, a map and an array of an `Any` (also nested, and at the depth and size limits), the
/// content of an item (`Any` values and JSON strings), a state vector and an awareness update.
const CASES: [&str; 10] = [
    "update_clients_2_26",
    "update_blocks_2_31",
    "any_map_2_26",
    "any_nested_maps_4x2_26",
    "any_nested_maps_128x2_26_at_size_limit",
    "any_array_2_31",
    "content_json_2_30",
    "content_any_2_31",
    "state_vector_clients_2_26",
    "awareness_clients_2_26",
];

/// The peak memory of this process in KiB.
///
/// On Linux, `ru_maxrss` keeps its value across `execve`, and a child that `Command` starts (with `vfork`, or a
/// `fork` that copies the memory map) begins with the peak of the parent test process: other tests of the parent can
/// make that peak larger than a case, so a case could stay under it and show no growth. `VmHWM` of
/// `/proc/self/status` is the peak of the memory map of this program only (made new by `execve`).
#[cfg(target_os = "linux")]
fn peak_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_else(|e| panic!("/proc/self/status: {e}"));
    let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:")).unwrap_or_else(|| panic!("no VmHWM:\n{status}"));
    let kib = line.trim().strip_suffix("kB").unwrap_or_else(|| panic!("VmHWM: {line}"));
    kib.trim().parse().unwrap_or_else(|e| panic!("VmHWM: {line}: {e}"))
}

/// The peak memory of this process in KiB (`ru_maxrss` is in bytes on macOS; a child of `posix_spawn` starts with
/// its own count there).
#[cfg(not(target_os = "linux"))]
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
    let line = text.lines().find(|l| l.contains(" case=")).unwrap_or("(no line)");
    let failure = text.lines().find(|l| l.contains("peak ") || l.contains("growth ") || l.contains("assertion")).unwrap_or("");
    println!("{name}: {}, parent time {millis} ms, {line} {failure}", output.status);
    (passed, text)
}

/// The body of a K11 child: decodes the case and prints its result, time and peak. A huge count must be
/// `InvalidUpdate`, the twin must apply, and the peak must stay below the limit.
fn child_body(name: &str) {
    let update = case(name);
    let before = peak_kib();
    let start = Instant::now();
    let doc = YDoc::new(SERVER_CLIENT_ID);
    let result = if name.starts_with("state_vector_") {
        doc.encode_diff(&update).map(|_| ())
    } else if name.starts_with("awareness_") {
        // `ferrobase-yjs` has no awareness function yet: the awareness decode of y-octo itself, mapped to the same
        // error.
        Awareness::new(1).apply_update_v1(&update).map(|_| ()).map_err(|_| DocError::InvalidUpdate)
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

fn usize_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or_else(|e| panic!("{e}"))
}

/// 8 nested `Any` maps that each declare `count` entries and hold one (the next map), around a string that fills the
/// update to exactly `size` bytes. Written into one buffer of that size, so that no copy raises the peak of the child
/// before its measure.
fn nested_maps_8(count: u64, size: usize) -> Vec<u8> {
    let mut maps = Vec::new();
    for _ in 0..8 {
        maps.push(118);
        var_uint(count, &mut maps);
        var_string("a", &mut maps);
    }
    maps.push(119);
    // The update with an empty string, less the 1 byte of its length.
    let frame = item_update(5, 8, 1, &[maps.as_slice(), &[0]].concat()).len() - 1;
    let mut chars = size - frame;
    while frame + var_uint_len(usize_u64(chars)) + chars > size {
        chars -= 1;
    }
    let mut out = Vec::with_capacity(size);
    item_update_head(5, 8, 1, &mut out);
    out.extend_from_slice(&maps);
    var_uint(usize_u64(chars), &mut out);
    out.resize(out.len() + chars, b'x');
    var_uint(0, &mut out); // the delete set: no client
    assert_eq!(out.len(), size);
    out
}

/// One item whose `Any` value is an array of `n` `null`s (1 byte each), in one buffer of its size.
fn any_array_nulls(n: usize) -> Vec<u8> {
    let mut head = Vec::new();
    item_update_head(5, 8, 1, &mut head);
    let size = head.len() + 1 + var_uint_len(usize_u64(n)) + n + 1;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&head);
    out.push(117);
    var_uint(usize_u64(n), &mut out);
    out.resize(out.len() + n, 126);
    var_uint(0, &mut out); // the delete set: no client
    assert_eq!(out.len(), size);
    out
}

/// One client with `n` items in the root array `a`: the first item a `null`, each next item a `null` with the left
/// origin (5, clock - 1), as in a text typed one character at a time. In one buffer that is large enough (at most 7
/// bytes for each item).
fn struct_chain(n: u64) -> Vec<u8> {
    let capacity = usize::try_from(n).unwrap_or_else(|e| panic!("{e}")) * 8 + 64;
    let mut out = Vec::with_capacity(capacity);
    var_uint(1, &mut out); // one client
    var_uint(n, &mut out);
    var_uint(5, &mut out);
    var_uint(0, &mut out); // clock
    out.push(8); // a list of `Any`, no origin, no parent key
    var_uint(1, &mut out); // the parent is a root, by name
    var_string("a", &mut out);
    var_uint(1, &mut out);
    out.push(126);
    for clock in 1..n {
        out.push(8 | 0x80); // a list of `Any`, a left origin
        var_uint(5, &mut out);
        var_uint(clock - 1, &mut out);
        var_uint(1, &mut out);
        out.push(126);
    }
    var_uint(0, &mut out); // the delete set: no client
    assert!(out.len() <= capacity, "{} bytes", out.len());
    out
}

/// The K12 cases, by name: each over one read limit, then the twin (the same 64 MiB content as the first case, with
/// honest counts).
fn k12_case(name: &str) -> Vec<u8> {
    match name {
        // 8 nested maps that declare 2^26 entries each (over `max_collection_entries`), in 64 MiB.
        "nested_maps_8_false_counts_64_mib" => nested_maps_8(1 << 26, TRANSFER_BYTES),
        // An `Any` array of `null`s, one entry over `max_collection_entries`. y-octo counts the entries of the whole
        // update: the struct count (1), the content count of the item (1) and the array's `null`s.
        "any_array_nulls_over_entries" => any_array_nulls(PRODUCTION_READ_LIMITS.max_collection_entries - 1),
        // A chain of items, one over `max_structs`.
        "struct_chain_over_structs" => struct_chain(usize_u64(PRODUCTION_READ_LIMITS.max_structs) + 1),
        // The twin: the honest content of 64 MiB (8 nested maps of 1 entry each, and the string).
        "twin_nested_maps_8_honest_64_mib" => nested_maps_8(1, TRANSFER_BYTES),
        // The twin at the limit: exactly `max_collection_entries` entries (the struct count, the content count and the
        // `null`s, as above).
        "twin_any_array_nulls_at_entries" => any_array_nulls(PRODUCTION_READ_LIMITS.max_collection_entries - 2),
        // The twin at the limit: a chain of exactly `max_structs` items.
        "twin_struct_chain_at_structs" => struct_chain(usize_u64(PRODUCTION_READ_LIMITS.max_structs)),
        other => panic!("no case {other}"),
    }
}

/// The K12 cases that must be refused.
const K12_CASES: [&str; 3] = ["nested_maps_8_false_counts_64_mib", "any_array_nulls_over_entries", "struct_chain_over_structs"];

/// The K12 twins that must apply.
const K12_TWINS: [&str; 3] = ["twin_nested_maps_8_honest_64_mib", "twin_any_array_nulls_at_entries", "twin_struct_chain_at_structs"];

/// The bound of the growth of a twin that applies.
///
/// - The honest 64 MiB twin: 3 × 64 MiB. It holds its 64 MiB string once in the document (measured on Linux,
///   2026-12-22: 65 MiB of growth); a copy more than twice of the content fails.
/// - The `null` array at the entries limit: 128 MiB (measured on Linux, 2026-12-22: 62 MiB, 63,364 KiB).
/// - The chain at the structs limit: 576 MiB, about 1.5 × the measure. Each struct is an item in the document: the
///   chain of 1,000,000 structs (7 MB of input) grew 378 MiB (387,364 KiB, measured on Linux, 2026-12-22), so
///   `max_structs` is also the bound of the memory of one apply.
///
/// Each is below the 2 GiB of a probe.
fn twin_growth_limit_kib(name: &str) -> u64 {
    match name {
        "twin_nested_maps_8_honest_64_mib" => 3 * PEAK_LIMIT_KIB,
        "twin_any_array_nulls_at_entries" => 128 * 1024,
        "twin_struct_chain_at_structs" => 576 * 1024,
        other => panic!("no twin {other}"),
    }
}

/// The body of a K12 child: applies the case and prints its result and the growth of the peak (the input is in memory
/// before the measure). A case over a limit must be `InvalidUpdate` with a growth below 64 MiB; a twin must apply with
/// a growth below [`twin_growth_limit_kib`].
fn k12_body(name: &str) {
    let update = k12_case(name);
    let doc = YDoc::new(SERVER_CLIENT_ID);
    let before = peak_kib();
    let result = doc.apply(&update);
    let peak = peak_kib();
    let growth = peak - before;
    println!("k12 case={name} bytes={} result={result:?} peak_kib_before={before} peak_kib={peak} growth_kib={growth}", update.len());
    if name.starts_with("twin") {
        assert!(result.is_ok(), "{result:?}");
        assert!(growth < twin_growth_limit_kib(name), "growth {growth} KiB");
    } else {
        assert!(matches!(result, Err(DocError::InvalidUpdate)), "{result:?}");
        assert!(growth < PEAK_LIMIT_KIB, "growth {growth} KiB");
    }
}

/// K12: an input over a read limit is `InvalidUpdate`, and the memory of the child grows less than 64 MiB; each twin
/// (the honest content, and an input at exactly each limit) applies with a bounded growth.
#[test]
fn an_input_over_a_read_limit_costs_no_memory() {
    if let Ok(name) = std::env::var(K11_CASE) {
        k12_body(&name);
        return;
    }
    let failed: Vec<String> = K12_CASES
        .iter()
        .chain(K12_TWINS.iter())
        .filter_map(|name| {
            let (passed, text) = in_child("an_input_over_a_read_limit_costs_no_memory", name);
            (!passed).then(|| format!("{name}:\n{text}"))
        })
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}
