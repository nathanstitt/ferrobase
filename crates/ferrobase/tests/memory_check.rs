//! The memory check of an operation (plan 4c, task 10). The texts are fixed; no test reads the real memory.

use std::path::Path;

use ferrobase::memory::{cgroup_free, check_memory, free_of, free_with_cgroup, pool_need_bytes};
use ferrobase_js::{PoolSettings, RuntimeSettings};

const MIB: u64 = 1024 * 1024;

/// One level of a fake cgroup tree: `memory.max`, `memory.current` and an `inactive_file` line of `memory.stat`.
fn level(root: &Path, path: &str, max: &str, current: &str, inactive_file: u64) {
    let dir = root.join(path);
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(dir.join("memory.max"), format!("{max}\n")).expect("max");
    std::fs::write(dir.join("memory.current"), format!("{current}\n")).expect("current");
    std::fs::write(dir.join("memory.stat"), format!("anon 1\ninactive_file {inactive_file}\nactive_file 7\n")).expect("stat");
}

#[test]
fn the_tightest_cgroup_of_the_path_counts() {
    let root = ferrobase_testlog::private_tempdir();
    level(root.path(), "app.slice", "600", "100", 0);
    level(root.path(), "app.slice/svc.service", "1000", "100", 0);
    // The service has 900 left, its slice has 500 left.
    assert_eq!(cgroup_free(root.path(), "0::/app.slice/svc.service\n"), Some(500));
    // A parent with no limit leaves the limit of the child.
    level(root.path(), "app.slice", "max", "100", 0);
    assert_eq!(cgroup_free(root.path(), "0::/app.slice/svc.service\n"), Some(900));
    // No limit anywhere: no cgroup value.
    level(root.path(), "app.slice/svc.service", "max", "100", 0);
    assert_eq!(cgroup_free(root.path(), "0::/app.slice/svc.service\n"), None);
    // A path with `..` does not leave the root.
    level(root.path(), "app.slice/svc.service", "1000", "100", 0);
    assert_eq!(cgroup_free(root.path(), "0::/../app.slice/svc.service\n"), Some(900));
    // A cgroup v1 line gives nothing.
    assert_eq!(cgroup_free(root.path(), "4:memory:/app.slice\n"), None);
}

#[test]
fn the_page_cache_is_not_used_memory() {
    let root = ferrobase_testlog::private_tempdir();
    level(root.path(), "svc", "1000", "900", 800);
    assert_eq!(cgroup_free(root.path(), "0::/svc\n"), Some(900));
    level(root.path(), "svc", "1000", "900", 0);
    assert_eq!(cgroup_free(root.path(), "0::/svc\n"), Some(100));
}

#[test]
fn the_cgroup_lowers_the_meminfo_value() {
    let root = ferrobase_testlog::private_tempdir();
    level(root.path(), "svc", "1073741824", "536870912", 0);
    let text = meminfo(2_048_000);
    assert_eq!(free_with_cgroup(&text, root.path(), "0::/svc\n"), Some(536_870_912));
    assert_eq!(free_with_cgroup(&text, root.path(), "0::/missing\n"), Some(2_097_152_000));
    assert_eq!(free_with_cgroup("", root.path(), "0::/svc\n"), None);
}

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
    // The library default keeps 2 idle runtimes on each shared thread (`DEFAULT_IDLE_RUNTIMES`), and each holds one place.
    assert_eq!(settings.idle_runtimes, 2);
    // Each runtime also counts the growth cap, a quarter of its call memory (G125). No runtime loaded yet.
    assert_eq!(pool_need_bytes(&settings), 6 * 167_772_160 + 2 * 2 * 20_971_520);
    assert_eq!(pool_need_bytes(&settings), 6 * 160 * MIB + 2 * 2 * 20 * MIB);
}

/// G105 fix round 1: each shared thread keeps its idle runtimes (`PoolSettings::kept_runtimes`), and each holds one call
/// place, so the need counts the kept runtimes of each thread: at least one place (a call), at most the places of a
/// thread.
#[test]
fn the_need_of_a_pool_counts_the_kept_runtimes_of_each_thread() {
    let base = PoolSettings {
        write_runtimes: 6,
        shared_threads: 2,
        runtime: RuntimeSettings { memory_bytes: 128 * 1024 * 1024, ..RuntimeSettings::default() },
        shared_call_memory_bytes: 16 * 1024 * 1024,
        // 3 places on each thread.
        shared_thread_memory_bytes: 60 * 1024 * 1024,
        ..PoolSettings::default()
    };
    let writes = 6 * 160 * MIB;
    let need =
        |idle: usize, always: bool| pool_need_bytes(&PoolSettings { idle_runtimes: idle, always_reuse_runtimes: always, ..base.clone() });
    assert_eq!(need(2, false), writes + 2 * 2 * 20 * MIB, "the default: 2 kept runtimes on each thread");
    assert_eq!(need(0, false), writes + 2 * 20 * MIB, "no kept runtime: still one call place on each thread");
    assert_eq!(need(1, false), writes + 2 * 20 * MIB, "one kept runtime is the place of one call");
    assert_eq!(need(9, false), writes + 2 * 3 * 20 * MIB, "no more than the 3 places of a thread");
    assert_eq!(need(0, true), writes + 2 * 3 * 20 * MIB, "--always-reuse-runtimes keeps every place");
}

#[test]
fn a_need_above_the_free_is_refused() {
    let refused = check_memory(10, Some(9)).expect_err("refused");
    assert!(refused.starts_with("not_enough_memory"), "{refused}");
    assert!(refused.contains("10") && refused.contains('9'), "{refused}");
    assert!(check_memory(9, Some(9)).is_ok());
    assert!(check_memory(10, None).is_ok());
}
