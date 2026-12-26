//! The settings of the router, its root directory and its uid checks (plan 9-2, Task 1: Z3, Z4, Z5).
use std::{
    collections::BTreeSet,
    io,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use ferrobase_router::{
    keys::{KEYS, refused},
    root::{EntryKind, Holder, MAX_ROOT, Root, RootError, Uids, layout},
    settings::{DEFAULT_IDLE_MINUTES, PrivMode, RouterSettings, SettingsError, SystemView},
};

use crate::common::{MINIMAL, mode_of, private_dir, private_dir_in};

fn parse(extra: &str) -> Result<RouterSettings, SettingsError> {
    RouterSettings::parse(PathBuf::from("/srv/router"), &format!("{MINIMAL}\n{extra}"))
}

fn error_text(extra: &str) -> String {
    parse(extra).unwrap_err().to_string()
}

/// A plan `p` that sets `key` to `1`.
fn plan_with(key: &str) -> String {
    format!("[plans.p.set]\n\"{key}\" = \"1\"\n")
}

/// The keys of the fixture of the core, read at run time from its columns (key, place, level).
fn fixture() -> Vec<(String, String, String)> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../ferrobase/tests/fixtures/keys.txt");
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| {
            let columns: Vec<&str> = line.split_whitespace().collect();
            (columns[0].to_string(), columns[1].to_string(), columns[2].to_string())
        })
        .collect()
}

#[test]
fn the_settings_parse_and_check() {
    // A plan with no `idleMinutes` gets the default; a set value of another TOML type is its text.
    let settings = parse("[plans.free]\nshared = true\n[plans.free.set]\n\"files.maxUploadMb\" = 10\n").unwrap();
    let plan = &settings.plans["free"];
    assert_eq!(plan.idle_minutes, DEFAULT_IDLE_MINUTES);
    assert_eq!(DEFAULT_IDLE_MINUTES, 30);
    assert!(plan.shared);
    assert_eq!(plan.set["files.maxUploadMb"], "10");
    assert_eq!(parse("[plans.free]\nidleMinutes = 0\n").unwrap().plans["free"].idle_minutes, 0);

    // The refuse list (ruling 7) equals, as a set, each key of level Shard except `fetch.allowCidr`, each key of place
    // Secret, and the keys of level Org of the families of ruling 7 (`http.*`).
    let fixture = fixture();
    assert_eq!(fixture.len(), KEYS.iter().count(), "the router reads each line of the fixture");
    let mut expected: BTreeSet<String> = fixture
        .iter()
        .filter(|(key, place, level)| (level == "Shard" && key != "fetch.allowCidr") || place == "Secret")
        .map(|(key, _, _)| key.clone())
        .collect();
    expected.extend(["http.allowOrigin", "http.csp", "http.sourceMaps"].map(String::from));
    let refuse_list: BTreeSet<String> = KEYS.iter().filter(|key| refused(key.name)).map(|key| key.name.to_string()).collect();
    assert_eq!(refuse_list, expected);
    assert!(expected.contains("http.publicUrl") && expected.contains("log.sentry.dsn") && expected.contains("backup.s3.secretAccessKey"));

    // Each refused key in a plan is a start error; each other key of the core passes (the twins).
    for key in KEYS.iter() {
        let result = parse(&plan_with(key.name));
        if expected.contains(key.name) {
            assert!(
                matches!(&result, Err(SettingsError::RefusedKey { plan, key: found }) if plan == "p" && found == key.name),
                "{}: {result:?}",
                key.name
            );
        } else {
            assert!(result.is_ok(), "{}: {result:?}", key.name);
        }
    }
    assert!(parse(&plan_with("fetch.allowCidr")).is_ok());
    // Owner ruling (G16 PR 2): a plan may set the two keys of the operator functions, or leave them to the org.
    let operator = "[plans.p.set]\n\"operator.permissions\" = '{\"owner\": [\"backups\"]}'\n\"api.tokenStepUp\" = \"off\"\n";
    let plan = &parse(operator).unwrap().plans["p"];
    assert_eq!(plan.set["operator.permissions"], r#"{"owner": ["backups"]}"#);
    assert_eq!(plan.set["api.tokenStepUp"], "off");
    assert_eq!(parse(&plan_with("files.maxUploadMb")).unwrap().plans["p"].set["files.maxUploadMb"], "1");

    // A key that the core does not have is a start error.
    assert!(matches!(parse(&plan_with("files.noSuchKey")), Err(SettingsError::UnknownKey { key, .. }) if key == "files.noSuchKey"));
    // A key that the file format does not have is a start error, and the error does not show the text of its line.
    let unknown = error_text("[shards]\ncolour = \"hunter2\"\n");
    assert!(unknown.contains("colour") && !unknown.contains("hunter2"), "{unknown}");
    assert!(error_text("[router2]\n").contains("router2"));
    assert!(error_text("[plans.p]\nidle = 3\n").contains("idle"));

    // `shards.cap` above `floor(shard.memoryMb / org memory)` is a start error that names the cap, the MiB of one org and
    // the largest cap that fits (ruling 17). An org counts what the core counts (g105): 2 × 64 MiB of write runtimes and
    // 2 call places of 16 MiB, one for each idle runtime of the default (the router's pin), so 160 MiB, and the default
    // 8192 MiB fits 51 orgs. The old count (144 MiB, 56 orgs) let caps 52 to 56 pass.
    let refused = |extra: &str, cap: &str, org: &str, most: &str| {
        let result = parse(extra);
        assert!(result.is_err(), "shards.cap {cap} must not fit: {extra}");
        let text = result.err().map_or_default(|error| error.to_string());
        for number in [cap, org, most] {
            assert!(text.contains(number), "{number} is not in: {text}");
        }
        assert!(text.contains(&format!("{org} MiB for each org")) && text.contains(&format!("at most {most} orgs")), "{text}");
    };
    for cap in ["52", "56", "57"] {
        refused(&format!("[shards]\ncap = {cap}\n"), cap, "160", "51");
    }
    assert_eq!(parse("[shards]\ncap = 51\n").unwrap().shards.cap, 51);
    // With no `shards.cap`, the cap is the largest that fits (fix round 1 of g105): 51 orgs of 160 MiB in the default
    // 8192 MiB, 46 in 90% of a `shards.memoryMb` of 8192, 85 with smaller write runtimes. A cap that is given is checked.
    assert_eq!(parse("").unwrap().shards.cap, 51);
    assert_eq!(parse("[shards]\nmemoryMb = 8192\n").unwrap().shards.cap, 46);
    assert_eq!(parse("[shards.set]\n\"shard.org.runtimeMemoryMb\" = 32\n").unwrap().shards.cap, 85);
    // The pids of the cgroup bound it too: 64 + 12 × 16 = 256.
    assert_eq!(parse("[shards]\nmemoryMb = 8192\npids = 256\ncpu = 50\n").unwrap().shards.cap, 16);
    // No org fits: a start error that names the MiB of one org.
    let none = error_text("[shards]\nmemoryMb = 100\n");
    assert!(none.contains("shards.cap") && none.contains("160"), "{none}");
    // 90% of a `shards.memoryMb` of 8192 is 7372 MiB: 46 orgs.
    refused("[shards]\ncap = 47\nmemoryMb = 8192\n", "47", "160", "46");
    assert!(parse("[shards]\ncap = 46\nmemoryMb = 8192\n").is_ok());
    // Smaller sizes of an org hold more orgs: 2 × 32 + 2 × 16 = 96 MiB, so 8192 MiB holds 85.
    assert!(parse("[shards]\ncap = 85\n[shards.set]\n\"shard.org.runtimeMemoryMb\" = 32\n").is_ok());
    refused("[shards]\ncap = 86\n[shards.set]\n\"shard.org.runtimeMemoryMb\" = 32\n", "86", "96", "85");
    // A thread of one place keeps at most one runtime: 2 × 64 + 16 = 144 MiB, so 8192 MiB holds 56.
    assert!(parse("[shards]\ncap = 56\n[shards.set]\n\"shard.org.sharedThreadMemoryMb\" = 16\n").is_ok());
    refused("[shards]\ncap = 57\n[shards.set]\n\"shard.org.sharedThreadMemoryMb\" = 16\n", "57", "144", "56");

    // `shards.pids` below `64 + 12 × cap` is a start error.
    let pids = error_text("[shards]\ncap = 50\npids = 663\n");
    assert!(pids.contains("663") && pids.contains("664"), "{pids}");
    assert_eq!(parse("[shards]\ncap = 50\npids = 664\n").unwrap().shards.pids, Some(664));

    // `shards.set` takes only the keys of the shard command, and not the two that the router sets itself.
    assert!(parse("[shards.set]\n\"convert.workers\" = 2\n\"log.sentry.environment\" = \"prod\"\n").is_ok());
    for key in ["files.maxUploadMb", "shard.maxOrgs", "log.sentry.dsn", "shard.nothing"] {
        assert!(matches!(parse(&format!("[shards.set]\n\"{key}\" = 1\n")), Err(SettingsError::ShardKey { .. })), "{key}");
    }
    assert!(matches!(parse("[shards]\nmemoryMb = 8192\n[shards.set]\n\"shard.memoryMb\" = 100\n"), Err(SettingsError::ShardKey { .. })));

    // A trusted range that holds each address is a start error (ruling 13).
    let proxies = "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"/bin/f\"\n[router.http]\nbind = \"127.0.0.1:0\"\n";
    let with = |range: &str| RouterSettings::parse(PathBuf::from("/r"), &format!("{proxies}trustedProxy = [\"{range}\"]\n"));
    assert!(with("::/0").is_err() && with("0.0.0.0/0").is_err());
    assert_eq!(with("10.0.0.0/8").unwrap().trusted_proxy.len(), 1);

    // The Sentry DSN of the shards is not in `Debug`.
    let with_dsn = |dsn: &str| {
        RouterSettings::parse(PathBuf::from("/r"), &MINIMAL.replace("[router.http]", &format!("shardSentryDsn = \"{dsn}\"\n[router.http]")))
    };
    let dsn = with_dsn("https://key@sentry.test/1").unwrap();
    assert_eq!(dsn.shard_sentry_dsn.as_ref().unwrap().expose(), "https://key@sentry.test/1");
    assert!(!format!("{dsn:?}").contains("key@sentry"));
    // A DSN that is not https is refused, and the error does not show it.
    let plain = with_dsn("http://key@sentry.test/1").unwrap_err().to_string();
    assert!(plain.contains("shardSentryDsn") && !plain.contains("key@sentry"), "{plain}");
}

/// A view of the system with the answers of a test.
struct FakeSystem {
    euid: u32,
    linux: bool,
    passwd: BTreeSet<u32>,
    passwd_fails: bool,
    hardlinks: Option<&'static str>,
}

impl Default for FakeSystem {
    /// The answers of a host where each check passes.
    fn default() -> Self {
        FakeSystem { euid: 1000, linux: true, passwd: BTreeSet::new(), passwd_fails: false, hardlinks: Some("1\n") }
    }
}

impl SystemView for FakeSystem {
    fn euid(&self) -> u32 {
        self.euid
    }

    fn is_linux(&self) -> bool {
        self.linux
    }

    fn has_passwd_entry(&self, uid: u32) -> io::Result<bool> {
        if self.passwd_fails { Err(io::Error::other("lookup failed")) } else { Ok(self.passwd.contains(&uid)) }
    }

    fn protected_hardlinks(&self) -> io::Result<String> {
        self.hardlinks.map(String::from).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

/// The numbers of the memory count parse as the core parses a setting: the text with no space at its ends (g105 fix
/// wave, item 2). The default sizes: an org counts 2 × 64 + 1 × 2 × 16 = 160 MiB.
#[test]
fn the_numbers_of_the_memory_count_parse_as_the_core_parses_them() {
    let settings = parse("[plans.p.set]\n\"serverCode.sharedIdleRuntimes\" = \" 4\"\n").unwrap();
    assert_eq!(settings.shards.plan_org_memory_mb(&settings.plans["p"]), 2 * 64 + 4 * 16, "the plan's 4 idle runtimes count");
    let settings = with_shards("set = { \"shard.org.sharedThreads\" = \" 2\" }");
    assert_eq!(settings.shards.org_memory_mb(), 2 * 64 + 2 * 2 * 16, "the 2 shared threads count");
}

/// A plan whose org needs more than `shard.memoryMb` is a start error that names the plan, its org MiB and the
/// `shard.memoryMb` (g105 fix wave, item 3). An org of the default sizes has 4 places on its one shared thread (64 MiB
/// of 16 MiB places). With `shard.memoryMb` 180, 4 idle runtimes count 2 × 64 + 4 × 16 = 192 MiB; the twin with 1 idle
/// runtime (144 MiB) starts, and the default org (160 MiB) fits too.
#[test]
fn a_plan_whose_org_does_not_fit_a_shard_is_a_start_error() {
    let shards = "[shards]\nset = { \"shard.memoryMb\" = \"180\" }\n";
    let plan = |idle: u64| format!("[plans.big.set]\n\"serverCode.sharedIdleRuntimes\" = \"{idle}\"\n{shards}");
    assert!(parse(&plan(1)).is_ok(), "an org of 144 MiB fits a shard of 180 MiB");
    let error = parse(&plan(4)).unwrap_err();
    assert!(matches!(error, SettingsError::PlanAboveShardMemory { .. }), "{error:?}");
    let text = error.to_string();
    for part in ["plans.big", "192 MiB", "shard.memoryMb 180 MiB"] {
        assert!(text.contains(part), "the error names {part}: {text}");
    }
}

/// The settings with `[shards]` lines `shards`.
fn with_shards(shards: &str) -> RouterSettings {
    parse(&format!("[shards]\n{shards}\n")).unwrap()
}

/// The text of the uid check error of `settings` on `system`.
fn uid_error(settings: &RouterSettings, system: &FakeSystem) -> String {
    settings.check_uids(system).unwrap_err().to_string()
}

#[test]
fn the_uid_settings_fail_closed() {
    // 16 shards and 2 jobs need 18 uids.
    let uids = with_shards("uidBase = 100000\nuidRange = 18");
    let none = parse("").unwrap();
    assert_eq!(uids.check_uids(&FakeSystem::default()).unwrap(), PrivMode::Helper);

    // Root does not start, with and without `uidBase`.
    let root = FakeSystem { euid: 0, ..FakeSystem::default() };
    assert!(matches!(uids.check_uids(&root), Err(SettingsError::RunsAsRoot)));
    assert!(matches!(none.check_uids(&root), Err(SettingsError::RunsAsRoot)));

    // No `uidBase` and not root: `Direct`, with one `warn`.
    let (captured, mode) = ferrobase_testlog::capture(|| none.check_uids(&FakeSystem { linux: false, ..FakeSystem::default() }));
    assert_eq!(mode.unwrap(), PrivMode::Direct);
    let warns: Vec<_> = captured.events.iter().filter(|event| event.level == tracing::Level::WARN).collect();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert!(warns[0].is("per_shard_uids_off"), "{warns:?}");
    // The checks that pass with `uidBase` give no `warn`.
    let (captured, _) = ferrobase_testlog::capture(|| uids.check_uids(&FakeSystem::default()));
    assert!(captured.events.is_empty(), "{:?}", captured.events);

    // Each start error of the uid checks, with its twin.
    assert!(uid_error(&uids, &FakeSystem { linux: false, ..FakeSystem::default() }).contains("Linux"));
    assert!(uid_error(&with_shards("uidBase = 0\nuidRange = 18"), &FakeSystem::default()).contains("uid 0"));
    assert!(uid_error(&with_shards("uidBase = 100000"), &FakeSystem::default()).contains("uidRange is not set"));
    assert!(uid_error(&with_shards("uidRange = 18"), &FakeSystem::default()).contains("no shards.uidBase"));
    let small = uid_error(&with_shards("uidBase = 100000\nuidRange = 17"), &FakeSystem::default());
    assert!(small.contains("17") && small.contains("18"), "{small}");
    // A4: at most 65536 uids; the twin, 65536, passes.
    let large = uid_error(&with_shards("uidBase = 100000\nuidRange = 65537"), &FakeSystem::default());
    assert!(large.contains("65536"), "{large}");
    assert_eq!(with_shards("uidBase = 100000\nuidRange = 65536").check_uids(&FakeSystem::default()).unwrap(), PrivMode::Helper);
    // The range stops below 4294967295 (-1 for `chown`) and does not pass the largest uid.
    for base in [u32::MAX - 16, u32::MAX - 17] {
        let largest = uid_error(&with_shards(&format!("uidBase = {base}\nuidRange = 18")), &FakeSystem::default());
        assert!(largest.contains("largest uid"), "{largest}");
    }
    assert_eq!(
        with_shards(&format!("uidBase = {}\nuidRange = 18", u32::MAX - 18)).check_uids(&FakeSystem::default()).unwrap(),
        PrivMode::Helper
    );
    for router_uid in [100_000, 100_017] {
        let holds = uid_error(&uids, &FakeSystem { euid: router_uid, ..FakeSystem::default() });
        assert!(holds.contains(&router_uid.to_string()), "{holds}");
    }
    assert_eq!(uids.check_uids(&FakeSystem { euid: 100_018, ..FakeSystem::default() }).unwrap(), PrivMode::Helper);
    for listed in [100_000, 100_017] {
        let passwd = uid_error(&uids, &FakeSystem { passwd: BTreeSet::from([listed]), ..FakeSystem::default() });
        assert!(passwd.contains(&listed.to_string()) && passwd.contains("passwd entry"), "{passwd}");
    }
    assert_eq!(
        uids.check_uids(&FakeSystem { passwd: BTreeSet::from([99_999, 100_018]), ..FakeSystem::default() }).unwrap(),
        PrivMode::Helper
    );
    assert!(uid_error(&uids, &FakeSystem { passwd_fails: true, ..FakeSystem::default() }).contains("lookup"));
    assert!(uid_error(&uids, &FakeSystem { hardlinks: Some("0\n"), ..FakeSystem::default() }).contains("protected_hardlinks is 0"));
    assert!(uid_error(&uids, &FakeSystem { hardlinks: None, ..FakeSystem::default() }).contains("protected_hardlinks"));

    // `builds.pids` and `builds.cpu` take the values of the shards when absent (ruling 49); set values win.
    let inherit = with_shards("pids = 1000\ncpu = 200");
    assert_eq!((inherit.builds.pids, inherit.builds.cpu), (Some(1000), Some(200)));
    let own = parse("[shards]\npids = 1000\ncpu = 200\n[builds]\npids = 300\ncpu = 50\n").unwrap();
    assert_eq!((own.builds.pids, own.builds.cpu), (Some(300), Some(50)));
}

/// A root directory with its `router.toml` (0600).
fn new_root(parent: &tempfile::TempDir) -> PathBuf {
    let root = parent.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("router.toml"), MINIMAL).unwrap();
    std::fs::set_permissions(root.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    root
}

/// The uid of the test.
fn own_uid() -> u32 {
    let probe = private_dir();
    std::fs::metadata(probe.path()).unwrap().uid()
}

fn entry_path(root: &Path, path: &str) -> PathBuf {
    if path.is_empty() { root.to_path_buf() } else { root.join(path) }
}

/// B8: `<root>/operator.env` of mode 0400 passes the check of the root, as the rule of an env source accepts it (0400
/// is stricter than 0600). The twins: 0440 is refused, and `router.toml` of 0400 is refused (its rule is 0600 only).
#[test]
fn z4_operator_env_of_mode_0400_passes_the_root_check() {
    let parent = private_dir();
    let root = new_root(&parent);
    let env = root.join("operator.env");
    std::fs::write(&env, "A=1\n").unwrap();
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o400)).unwrap();
    let checked = Root::check(&root, PrivMode::Direct);
    assert!(checked.is_ok(), "{checked:?}");
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o440)).unwrap();
    assert!(matches!(Root::check(&root, PrivMode::Direct), Err(RootError::Mode { found: 0o440, .. })));
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(root.join("router.toml"), std::fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(Root::check(&root, PrivMode::Direct), Err(RootError::Mode { found: 0o400, .. })));
}

#[test]
fn the_root_has_its_modes_and_owner() {
    let me = own_uid();
    let direct = Uids { root: 0, router: me };

    // `Direct` mode: the check makes each missing directory of ruling 3, 0700 of the router's uid; files are 0600.
    let expected_dirs = ["", "control", "control/orgs", "control/deploy", "orgs", "builds", "run", "shards"];
    let expected_files = ["router.toml", "operator.env"];
    let paths: BTreeSet<&str> = layout(PrivMode::Direct).iter().map(|entry| entry.path).collect();
    assert_eq!(paths, expected_dirs.iter().chain(&expected_files).copied().collect());
    for entry in layout(PrivMode::Direct) {
        assert_eq!(entry.holder, Holder::Router, "{}", entry.path);
        let want = if matches!(entry.kind, EntryKind::Dir) { 0o700 } else { 0o600 };
        assert_eq!(entry.mode, want, "{}", entry.path);
    }
    let parent = private_dir();
    let root = new_root(&parent);
    Root::check(&root, PrivMode::Direct).unwrap();
    for dir in expected_dirs {
        let path = entry_path(&root, dir);
        assert!(path.is_dir(), "{dir}");
        assert_eq!(mode_of(&path), 0o700, "{dir}");
        assert_eq!(std::fs::metadata(&path).unwrap().uid(), me, "{dir}");
    }
    assert_eq!(Root::check(&root, PrivMode::Direct).unwrap().path(), root);

    // Each entry with another mode is refused; the twin above passed.
    for entry in layout(PrivMode::Direct) {
        let parent = private_dir();
        let root = new_root(&parent);
        std::fs::write(root.join("operator.env"), "A=1\n").unwrap();
        std::fs::set_permissions(root.join("operator.env"), std::fs::Permissions::from_mode(0o600)).unwrap();
        Root::check(&root, PrivMode::Direct).unwrap();
        let path = entry_path(&root, entry.path);
        let wrong = if matches!(entry.kind, EntryKind::Dir) { 0o750 } else { 0o640 };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(wrong)).unwrap();
        let error = Root::check(&root, PrivMode::Direct).unwrap_err();
        assert!(matches!(&error, RootError::Mode { path: found, found: 0o750 | 0o640, .. } if *found == path), "{}: {error}", entry.path);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(entry.mode)).unwrap();
        Root::check(&root, PrivMode::Direct).unwrap();
    }

    // A link is refused: the root, a directory and a file.
    let parent = private_dir();
    let root = new_root(&parent);
    let elsewhere = parent.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join("orgs")).unwrap();
    assert!(matches!(Root::check(&root, PrivMode::Direct), Err(RootError::Link(path)) if path == root.join("orgs")));
    std::fs::remove_file(root.join("orgs")).unwrap();
    Root::check(&root, PrivMode::Direct).unwrap();
    let linked_root = parent.path().join("linked");
    std::os::unix::fs::symlink(&root, &linked_root).unwrap();
    assert!(matches!(Root::check(&linked_root, PrivMode::Direct), Err(RootError::Link(path)) if path == linked_root));
    // `lstat` of `<link>/` and `<link>/.` follows the link: a root that is not in normal form is refused, also when
    // it is no link; the plain normal path passes.
    let text = linked_root.to_str().unwrap();
    let real = root.to_str().unwrap();
    for form in [format!("{text}/"), format!("{text}/."), format!("{real}/"), format!("{real}/."), format!("{real}/../root")] {
        let form = PathBuf::from(form);
        assert!(matches!(Root::check(&form, PrivMode::Direct), Err(RootError::NotNormal(path)) if path == form), "{}", form.display());
    }
    let doubled = PathBuf::from(real.replacen("/root", "//root", 1));
    assert!(matches!(Root::check(&doubled, PrivMode::Direct), Err(RootError::NotNormal(_))), "{}", doubled.display());
    Root::check(&root, PrivMode::Direct).unwrap();
    std::fs::rename(root.join("router.toml"), parent.path().join("router.toml")).unwrap();
    std::os::unix::fs::symlink(parent.path().join("router.toml"), root.join("router.toml")).unwrap();
    assert!(matches!(Root::check(&root, PrivMode::Direct), Err(RootError::Link(_))));
    std::fs::remove_file(root.join("router.toml")).unwrap();
    assert!(matches!(Root::check(&root, PrivMode::Direct), Err(RootError::Missing(path)) if path == root.join("router.toml")));
    std::fs::rename(parent.path().join("router.toml"), root.join("router.toml")).unwrap();
    std::fs::remove_dir(root.join("run")).unwrap();
    std::fs::write(root.join("run"), "").unwrap();
    assert!(matches!(Root::check(&root, PrivMode::Direct), Err(RootError::Kind { .. })));

    // Another owner is refused (the router's uid of the check is another uid).
    let other = Uids { router: me + 1, ..direct };
    assert!(matches!(Root::check_as(&parent.path().join("x"), PrivMode::Direct, other), Err(RootError::Missing(_))));
    let fresh = private_dir();
    let fresh_root = new_root(&fresh);
    assert!(
        matches!(Root::check_as(&fresh_root, PrivMode::Direct, other), Err(RootError::Owner { found, want, .. }) if found == me && want == me + 1)
    );

    // A long root is refused: its longest socket path (ruling 3) would not fit; the twin at the limit passes.
    let short = private_dir_in(Path::new("/tmp"));
    let base_len = short.path().as_os_str().len();
    assert!(base_len + 2 <= MAX_ROOT, "the temporary directory {} is too long for the test", short.path().display());
    let at_limit = short.path().join("r".repeat(MAX_ROOT - base_len - 1));
    assert_eq!(at_limit.as_os_str().len(), MAX_ROOT);
    std::fs::create_dir(&at_limit).unwrap();
    std::fs::set_permissions(&at_limit, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(at_limit.join("router.toml"), MINIMAL).unwrap();
    std::fs::set_permissions(at_limit.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    Root::check(&at_limit, PrivMode::Direct).unwrap();
    let longer = short.path().join("r".repeat(MAX_ROOT - base_len));
    assert!(matches!(Root::check(&longer, PrivMode::Direct), Err(RootError::TooLong { len, .. }) if len == MAX_ROOT + 1));
    assert_eq!(
        MAX_ROOT + "/run/".len() + "shard-0123456789ab-123456".len() + 1 + 20 + "/config.sock".len(),
        ferrobase_router::root::MAX_SOCKET_PATH
    );

    // `Helper` mode, as a plan: the helper's entries are 0711 of root, `control/` 0700 and `orgs/`, `run/`, `shards/`
    // 0711 of the router's uid; the router makes only the directories below `control/`.
    let plan: BTreeSet<(&str, Holder, u32, bool)> =
        layout(PrivMode::Helper).iter().map(|entry| (entry.path, entry.holder, entry.mode, entry.make)).collect();
    let expected: BTreeSet<(&str, Holder, u32, bool)> = BTreeSet::from([
        ("", Holder::Root, 0o711, false),
        ("helper", Holder::Root, 0o711, false),
        ("builds", Holder::Root, 0o711, false),
        ("control", Holder::Router, 0o700, false),
        ("control/orgs", Holder::Router, 0o700, true),
        ("control/deploy", Holder::Router, 0o700, true),
        ("orgs", Holder::Router, 0o711, false),
        ("run", Holder::Router, 0o711, false),
        ("shards", Holder::Router, 0o711, false),
        ("router.toml", Holder::Router, 0o600, false),
        ("operator.env", Holder::Router, 0o600, false),
    ]);
    assert_eq!(plan, expected);
    // The same plan on a disk, with the test's uid as root: it passes; a directory that the helper makes and is
    // absent is not made; another mode is refused.
    let parent = private_dir();
    let root = new_root(&parent);
    let as_helper = Uids { root: me, router: me };
    assert!(matches!(Root::check_as(&root, PrivMode::Helper, as_helper), Err(RootError::Mode { found: 0o700, want: 0o711, .. })));
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o711)).unwrap();
    assert!(matches!(Root::check_as(&root, PrivMode::Helper, as_helper), Err(RootError::Missing(path)) if path == root.join("helper")));
    assert!(!root.join("helper").exists());
    for (dir, mode) in [("helper", 0o711), ("builds", 0o711), ("control", 0o700), ("orgs", 0o711), ("run", 0o711), ("shards", 0o711)] {
        std::fs::create_dir(root.join(dir)).unwrap();
        std::fs::set_permissions(root.join(dir), std::fs::Permissions::from_mode(mode)).unwrap();
    }
    Root::check_as(&root, PrivMode::Helper, as_helper).unwrap();
    assert_eq!(mode_of(&root.join("control/orgs")), 0o700);
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(Root::check_as(&root, PrivMode::Helper, as_helper), Err(RootError::Mode { path, .. }) if path == root.join("run")));
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o711)).unwrap();
    // A helper entry of another owner than root is refused.
    assert!(matches!(Root::check_as(&root, PrivMode::Helper, Uids { root: me + 1, router: me }), Err(RootError::Owner { .. })));
}

/// A root below a symbolic link (`/tmp` of macOS is a link to `/private/tmp`) is refused at the start, with an error
/// that names the link: the store opens with no follow of a link, and gives only `CANTOPEN` for it. The twin: the
/// same root by its path with no link passes.
#[test]
fn a_root_below_a_symbolic_link_is_refused_with_the_name_of_the_link() {
    // A plain directory, not a second temporary directory: the root must stay below `MAX_ROOT` bytes on macOS too.
    let parent = private_dir();
    let real = parent.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = real.join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("router.toml"), MINIMAL).unwrap();
    std::fs::set_permissions(root.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = parent.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let error = Root::check(&link.join("root"), PrivMode::Direct).expect_err("a root below a link").to_string();
    assert!(error.contains(&format!("the symbolic link {}", link.display())), "{error}");
    assert!(error.contains("refuses a symbolic link"), "{error}");
    let checked = Root::check(&root, PrivMode::Direct);
    assert!(checked.is_ok(), "the twin: the path with no link: {checked:?}");
}
