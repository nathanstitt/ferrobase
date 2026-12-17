//! The memory check of an operation (plan 4c, task 10). The texts are fixed; no test reads the real memory.

use ferrobase::memory::{check_memory, free_of, pool_need_bytes};
use ferrobase_js::{PoolSettings, RuntimeSettings};

const MIB: u64 = 1024 * 1024;

fn meminfo(kib: u64) -> String {
    format!("MemTotal:       4096000 kB\nMemFree:         100000 kB\nMemAvailable:  {kib} kB\nBuffers:           1000 kB\n")
}

#[test]
fn meminfo_gives_the_available_bytes() {
    assert_eq!(free_of(&meminfo(2_048_000), None, None), Some(2_097_152_000));
    assert_eq!(free_of("MemTotal:       4096000 kB\nMemFree:         100000 kB\n", None, None), None);
    assert_eq!(free_of("", None, None), None);
}

#[test]
fn the_cgroup_limit_is_the_lower() {
    let text = meminfo(2_048_000);
    assert_eq!(free_of(&text, Some("1073741824\n"), Some("536870912\n")), Some(536_870_912));
    // `max` means no limit: the meminfo value.
    assert_eq!(free_of(&text, Some("max\n"), Some("536870912\n")), Some(2_097_152_000));
    // A cgroup above the meminfo does not raise it.
    assert_eq!(free_of(&text, Some("8589934592"), Some("0")), Some(2_097_152_000));
    // A cgroup over its limit leaves nothing.
    assert_eq!(free_of(&text, Some("100"), Some("200")), Some(0));
    // No cgroup files: the meminfo value.
    assert_eq!(free_of(&text, None, None), Some(2_097_152_000));
}

#[test]
fn the_need_of_a_pool() {
    let settings = PoolSettings {
        write_runtimes: 6,
        shared_threads: 2,
        runtime: RuntimeSettings { memory_bytes: 128 * 1024 * 1024, ..RuntimeSettings::default() },
        shared_call_memory_bytes: 16 * 1024 * 1024,
        ..PoolSettings::default()
    };
    assert_eq!(pool_need_bytes(&settings), 6 * 134_217_728 + 2 * 16_777_216);
    assert_eq!(pool_need_bytes(&settings), 6 * 128 * MIB + 2 * 16 * MIB);
}

#[test]
fn a_need_above_the_free_is_refused() {
    let refused = check_memory(10, Some(9)).expect_err("refused");
    assert!(refused.starts_with("not_enough_memory"), "{refused}");
    assert!(refused.contains("10") && refused.contains('9'), "{refused}");
    assert!(check_memory(9, Some(9)).is_ok());
    assert!(check_memory(10, None).is_ok());
}
