//! The keys `yjs.*` (spec 2d section 19; plan 2d-3 Task 8, X11, rulings 25 and 32): each key from the file, the env and a
//! flag, both ends of its range, one step past them refused with `invalid_config`, and the decode limits that are not a
//! key. The env layer is a map (`EnvValues::new`): no test sets an env variable of its process. No sleep, no poll.
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _, time::Duration};

use crate::{common, server_code};

use ferrobase::{
    AuthStart,
    serve_settings::{self, ServeGiven},
    yjs_settings::{FLAGS, KEYS, YjsFlags, YjsSettings},
};
use ferrobase_config::{EnvValues, Layers};
use ferrobase_sync::limits::YjsLimits;

/// The layers of a start with `toml` as `ferrobase.toml` (no file when it is empty) and `env` as its env.
fn layers(toml: &str, env: &[(&str, &str)]) -> Layers {
    let dir = ferrobase_testlog::private_tempdir();
    if !toml.is_empty() {
        let path = dir.path().join("ferrobase.toml");
        std::fs::write(&path, toml).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let start = AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], ..AuthStart::default() };
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let map: BTreeMap<String, String> = env.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect();
    layers.env = EnvValues::new(map, BTreeMap::new());
    layers
}

/// The settings of `serve_settings::resolve` for the layers and the flags.
fn resolve(toml: &str, env: &[(&str, &str)], flags: YjsFlags) -> anyhow::Result<YjsSettings> {
    let registry = serve_settings::registry().unwrap();
    let layers = layers(toml, env);
    serve_settings::check(&layers, &registry)?;
    let given = ServeGiven { yjs: flags, ..ServeGiven::default() };
    Ok(serve_settings::resolve(&given, &layers, &registry)?.yjs)
}

/// The text of a refusal; it must be an `invalid_config` refusal that names `key` and `bound`.
fn refused(result: anyhow::Result<YjsSettings>, key: &str, bound: &str) {
    let error = result.err().unwrap_or_else(|| panic!("{key}: the value was taken"));
    let refusal = error.chain().find_map(|cause| cause.downcast_ref::<ferrobase::StartRefusal>());
    let text = format!("{error:#}");
    assert_eq!(refusal.map(|refusal| refusal.code), Some("invalid_config"), "{key}: {text}");
    assert!(text.contains(key) && text.contains(bound), "{key} and {bound} in: {text}");
}

/// One key: its name after `yjs.`, its range, and how to read it from the settings and set it as a flag.
struct Key {
    name: &'static str,
    min: u64,
    max: u64,
    default: u64,
    pick: fn(&YjsLimits) -> u64,
    flag: fn(u64) -> YjsFlags,
}

fn ms(value: Duration) -> u64 {
    u64::try_from(value.as_millis()).unwrap()
}

fn wide(value: usize) -> u64 {
    u64::try_from(value).unwrap()
}

/// Each whole key of spec 19, with the range of the plan: 1 to 10 times the default for a count or a size, 0 for the
/// least of the two delays, and the bounds of rulings 25 and 32 and of the frame.
fn whole_keys() -> Vec<Key> {
    macro_rules! key {
        ($name:literal, $min:expr, $max:expr, $default:expr, $field:ident, $pick:expr) => {
            Key {
                name: $name,
                min: $min,
                max: $max,
                default: $default,
                pick: $pick,
                flag: |value| YjsFlags { $field: Some(value), ..YjsFlags::default() },
            }
        };
    }
    vec![
        key!("appendDelayMs", 0, 300_000, 30_000, yjs_append_delay_ms, |l| ms(l.append_delay)),
        key!("applyBudgetBytes", 536_870_912, 68_719_476_736, 1_073_741_824, yjs_apply_budget_bytes, |l| l.apply_budget_bytes),
        key!("awarenessBytes", 1, 163_840, 16_384, yjs_awareness_bytes, |l| wide(l.awareness_bytes)),
        key!("awarenessPerSecond", 1, 200, 20, yjs_awareness_per_second, |l| u64::from(l.awareness_per_second)),
        key!("batchMaxBytes", 1, 10_485_760, 1_048_576, yjs_batch_max_bytes, |l| wide(l.batch_max_bytes)),
        key!("batchWindowMs", 1, 200, 20, yjs_batch_window_ms, |l| ms(l.batch_window)),
        key!("chunkBytes", 1, 1_048_530, 262_144, yjs_chunk_bytes, |l| wide(l.chunk_bytes)),
        key!("chunkWindow", 1, 80, 8, yjs_chunk_window, |l| wide(l.chunk_window)),
        key!("compactLogBytes", 1, 10_485_760, 1_048_576, yjs_compact_log_bytes, |l| l.compact_log_bytes),
        key!("compactMaxRows", 1, 20_000, 2_000, yjs_compact_max_rows, |l| l.compact_max_rows),
        key!("maxDocumentsPerConnection", 1, 320, 32, yjs_max_documents_per_connection, |l| wide(l.max_documents_per_connection)),
        key!("maxOpenDocuments", 1, 10_000, 1_000, yjs_max_open_documents, |l| wide(l.max_open_documents)),
        key!("maxStateBytes", 1, 134_217_728, 134_217_728, yjs_max_state_bytes, |l| l.max_state_bytes),
        key!("maxTransferBytes", 1, 134_217_728, 67_108_864, yjs_max_transfer_bytes, |l| l.max_transfer_bytes),
        key!("maxUpdateBytes", 1, 1_048_551, 262_144, yjs_max_update_bytes, |l| wide(l.max_update_bytes)),
        key!("parkAfterMs", 1, 18_000_000, 1_800_000, yjs_park_after_ms, |l| ms(l.park_after)),
        key!("rateBurst", 1, 4_000, 400, yjs_rate_burst, |l| u64::from(l.rate_burst)),
        key!("ratePerSecond", 1, 1_000, 100, yjs_rate_per_second, |l| u64::from(l.rate_per_second)),
        key!("reassemblyBytes", 1, 5_368_709_120, 536_870_912, yjs_reassembly_bytes, |l| l.reassembly_bytes),
        key!("textDelayMs", 0, 100_000, 10_000, yjs_text_delay_ms, |l| ms(l.text_delay)),
        key!("transferIdleMs", 1, 300_000, 30_000, yjs_transfer_idle_ms, |l| ms(l.transfer_idle)),
    ]
}

/// The env name of a key: `FERROBASE_` and the key in upper snake case (`yjs.maxStateBytes` is `FERROBASE_YJS_MAX_STATE_BYTES`).
fn env_name(key: &str) -> String {
    ferrobase_config::Registry::env_name(key)
}

/// X11: each key resolves from the file, the env and a flag (the flag wins), at both ends of its range; one step past an
/// end is `invalid_config` with the key and the bound, from each source. `yjs.maxStateBytes` and `yjs.maxTransferBytes`
/// stop at 134,217,728 (ruling 25); `read_limits` is no key and is `PRODUCTION_READ_LIMITS` (ruling 25).
#[test]
fn yjs_settings_resolve_and_bound() {
    let defaults = resolve("", &[], YjsFlags::default()).unwrap();
    assert_eq!(defaults, YjsSettings { limits: YjsLimits::default() }, "the defaults of spec 19");
    let keys = whole_keys();
    for key in &keys {
        let full = format!("yjs.{}", key.name);
        assert_eq!((key.pick)(&defaults.limits), key.default, "{full}: the default");
        // `reassemblyBytes` is at least `maxTransferBytes` (64 MiB by default; a check across the two keys): for the low
        // end of `reassemblyBytes`, the file sets `maxTransferBytes` at 1 in each case.
        let base = if key.name == "reassemblyBytes" { "maxTransferBytes = 1\n" } else { "" };
        for value in [key.min, key.max] {
            let from_file = resolve(&format!("[yjs]\n{base}{} = {value}\n", key.name), &[], YjsFlags::default())
                .unwrap_or_else(|error| panic!("{full} = {value} (file): {error:#}"));
            assert_eq!((key.pick)(&from_file.limits), value, "{full} = {value} in the file");
            let env_value = value.to_string();
            let from_env = resolve(&format!("[yjs]\n{base}"), &[(env_name(&full).as_str(), env_value.as_str())], YjsFlags::default())
                .unwrap_or_else(|error| panic!("{full} = {value} (env): {error:#}"));
            assert_eq!((key.pick)(&from_env.limits), value, "{full} = {value} in the env");
            let from_flag = resolve(&format!("[yjs]\n{base}{} = {}\n", key.name, key.default), &[], (key.flag)(value))
                .unwrap_or_else(|error| panic!("{full} = {value} (flag): {error:#}"));
            assert_eq!((key.pick)(&from_flag.limits), value, "{full} = {value}: the flag wins over the file");
        }
        let mut wrong = vec![(key.max + 1, key.max)];
        if key.min > 0 {
            wrong.push((key.min - 1, key.min));
        }
        for (value, bound) in wrong {
            let bound = bound.to_string();
            refused(resolve(&format!("[yjs]\n{base}{} = {value}\n", key.name), &[], YjsFlags::default()), &full, &bound);
            let env_value = value.to_string();
            refused(
                resolve(&format!("[yjs]\n{base}"), &[(env_name(&full).as_str(), env_value.as_str())], YjsFlags::default()),
                &full,
                &bound,
            );
            refused(resolve(&format!("[yjs]\n{base}"), &[], (key.flag)(value)), &full, &bound);
        }
        refused(resolve(&format!("[yjs]\n{} = \"ten\"\n", key.name), &[], YjsFlags::default()), &full, &key.max.to_string());
    }

    // The ruling-25 cases by name: 134,217,729 refuses, 134,217,728 is taken, and a lower value is taken.
    for (name, flag) in [
        ("maxStateBytes", (|value| YjsFlags { yjs_max_state_bytes: Some(value), ..YjsFlags::default() }) as fn(u64) -> YjsFlags),
        ("maxTransferBytes", |value| YjsFlags { yjs_max_transfer_bytes: Some(value), ..YjsFlags::default() }),
    ] {
        let full = format!("yjs.{name}");
        refused(resolve("", &[], flag(134_217_729)), &full, "134217728");
        refused(resolve(&format!("[yjs]\n{name} = 134217729\n"), &[], YjsFlags::default()), &full, "134217728");
        refused(resolve("", &[(env_name(&full).as_str(), "134217729")], YjsFlags::default()), &full, "134217728");
        let at = resolve("", &[], flag(134_217_728)).unwrap();
        let lower = resolve(&format!("[yjs]\n{name} = 1000\n"), &[], YjsFlags::default()).unwrap();
        let pick = |settings: &YjsSettings| {
            if name == "maxStateBytes" { settings.limits.max_state_bytes } else { settings.limits.max_transfer_bytes }
        };
        assert_eq!((pick(&at), pick(&lower)), (134_217_728, 1_000), "{full}");
    }

    // `yjs.compactRatio`: 0.01 to 1.0, from each source; one step past refuses.
    let ratio_flag = |value| YjsFlags { yjs_compact_ratio: Some(value), ..YjsFlags::default() };
    let ratio_env = env_name("yjs.compactRatio");
    let ratio_of = |toml: &str, env: Option<&str>, flags: YjsFlags| -> anyhow::Result<YjsSettings> {
        let env: Vec<(&str, &str)> = env.map(|value| (ratio_env.as_str(), value)).into_iter().collect();
        resolve(toml, &env, flags)
    };
    for value in [0.01, 0.5, 1.0] {
        let text = value.to_string();
        assert_eq!(ratio_of(&format!("[yjs]\ncompactRatio = {text}\n"), None, YjsFlags::default()).unwrap().limits.compact_ratio, value);
        assert_eq!(ratio_of("", Some(&text), YjsFlags::default()).unwrap().limits.compact_ratio, value);
        assert_eq!(ratio_of("[yjs]\ncompactRatio = 0.3\n", None, ratio_flag(value)).unwrap().limits.compact_ratio, value);
    }
    for (value, bound) in [(0.009, "0.01"), (1.01, "1"), (0.0, "0.01"), (f64::NAN, "0.01")] {
        refused(ratio_of("", None, ratio_flag(value)), "yjs.compactRatio", bound);
    }
    refused(ratio_of("[yjs]\ncompactRatio = 1.5\n", None, YjsFlags::default()), "yjs.compactRatio", "1");
    refused(ratio_of("", Some("0"), YjsFlags::default()), "yjs.compactRatio", "0.01");
    refused(ratio_of("", Some("a quarter"), YjsFlags::default()), "yjs.compactRatio", "0.01");

    // `yjs.reassemblyBytes` below `yjs.maxTransferBytes` cannot hold one transfer: refused; equal is taken.
    refused(
        resolve("[yjs]\nmaxTransferBytes = 2000\nreassemblyBytes = 1999\n", &[], YjsFlags::default()),
        "yjs.reassemblyBytes",
        "yjs.maxTransferBytes",
    );
    let equal = resolve("[yjs]\nmaxTransferBytes = 2000\nreassemblyBytes = 2000\n", &[], YjsFlags::default()).unwrap();
    assert_eq!((equal.limits.max_transfer_bytes, equal.limits.reassembly_bytes), (2_000, 2_000));

    // Ruling 25: the decode limits are no key and have no flag, and the resolved ones are those of production.
    for (key, flag) in FLAGS {
        assert!(!key.to_ascii_lowercase().contains("read") && !flag.contains("read"), "{key} {flag}");
    }
    let names: Vec<&str> = KEYS.iter().map(|spec| spec.key).collect();
    let mut expected: Vec<String> = keys.iter().map(|key| format!("yjs.{}", key.name)).collect();
    expected.push("yjs.compactRatio".to_string());
    expected.sort();
    assert_eq!(names, expected, "the keys are the ones of spec 19 and no other");
    let set = resolve("[yjs]\nmaxStateBytes = 1000\n", &[], YjsFlags { yjs_chunk_window: Some(7), ..YjsFlags::default() }).unwrap();
    let (got, production) = (&set.limits.read_limits, &ferrobase_yjs::PRODUCTION_READ_LIMITS);
    assert_eq!(
        (got.max_input_bytes, got.max_structs, got.max_clients, got.max_collection_entries, got.max_any_depth, got.max_content_bytes),
        (
            production.max_input_bytes,
            production.max_structs,
            production.max_clients,
            production.max_collection_entries,
            production.max_any_depth,
            production.max_content_bytes
        ),
    );
    assert_eq!(production.max_input_bytes, 134_217_728, "the bound of ruling 25 is the decode limit");
}

/// X11 on the binary: `serve` with `--yjs-max-state-bytes 134217729` stops with `invalid_config` and the key; with
/// 134,217,728 for both keys of ruling 25, it starts.
#[test]
fn a_start_past_the_decode_limit_is_refused() {
    let app = server_code::fixture_copy("rpc");
    let data = ferrobase_testlog::private_tempdir();
    for key in ["--yjs-max-state-bytes", "--yjs-max-transfer-bytes"] {
        let output = common::exit_output(common::serve_command(app.path(), data.path()).args([key, "134217729"]));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{key}: {stderr}");
        assert!(stderr.contains("invalid_config") && stderr.contains("134217728"), "{key}: {stderr}");
    }
    let _server =
        common::start_app_with(app.path(), data.path(), &["--yjs-max-state-bytes", "134217728", "--yjs-max-transfer-bytes", "134217728"]);
}
