//! The org files (plan 9-2, Task 5: O1-O4): `set.json` and `operator.env` of `orgs/<slug>/runtime/`.
//!
//! The tests write the files of an org row into a private root in `Direct` mode. O2 also reads the defaults of the
//! ceilings from the real `ferrobase config show`.
//!
//! Test rules: no sleep, no poll; each refusal has a twin that passes. Sets are compared as sets.
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use ferrobase_router::{
    keys::{KEYS, Level, refused},
    org_files::{
        BACKUP_PREFIX_KEY, CEILINGS, Ceiling, FILES_PREFIX_KEY, OrgFiles, OrgFilesError, VERIFY_NAME_KEY, WriteFault, ceiling_defaults,
        org_env_source, runtime_dir,
    },
    privileged::open_root,
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::{OrgRow, OrgStatus},
    uids::{self, GiveTarget, UidMap},
};
use serde_json::Value;

use crate::common::{ferrobase_bin, mode_of, private_dir};

/// The id of the org of the tests: a ULID.
const ORG_ID: &str = "01JFZ7Q4Y8V3K2M5N6P7R8S9TA";

/// A root in `Direct` mode with the `router.toml` of `extra` (more tables after `[router.http]`): its directory, the
/// path of the root and the settings.
fn world(router_extra: &str, extra: &str) -> (tempfile::TempDir, PathBuf, RouterSettings) {
    let parent = private_dir();
    let root = parent.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let text = format!(
        "[router]\nbaseDomain = \"example.test\"\nferrobaseBin = \"/usr/local/bin/ferrobase\"\n{router_extra}\n\n[router.http]\nbind = \"127.0.0.1:0\"\n\n{extra}\n"
    );
    private_file(&root.join("router.toml"), &text);
    Root::check(&root, PrivMode::Direct).unwrap();
    let settings = RouterSettings::parse(root.clone(), &text).unwrap();
    (parent, root, settings)
}

/// Writes `text` into `path` with mode 0600.
fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The org row `slug` of the plan `plan`.
fn row(slug: &str, plan: &str) -> OrgRow {
    OrgRow {
        id: ORG_ID.into(),
        slug: slug.into(),
        status: OrgStatus::Active,
        plan: plan.into(),
        app: "one".into(),
        hidden: false,
        build_key: None,
        inputs_hash: None,
        created_at: 1,
        purged: false,
        binary: None,
        primary_host: None,
    }
}

/// The names in the directory `dir`.
fn names(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

/// The `set.json` of the org `slug`.
fn set_file(root: &Path, slug: &str) -> BTreeMap<String, String> {
    serde_json::from_str(&std::fs::read_to_string(runtime_dir(root, slug).join("set.json")).unwrap()).unwrap()
}

/// The text of `operator.env` of the org `slug`.
fn env_file(root: &Path, slug: &str) -> String {
    std::fs::read_to_string(runtime_dir(root, slug).join("operator.env")).unwrap()
}

/// O1 (checklist 35): each file goes through a temp file in the same directory and a rename (a new inode, mode 0600);
/// a crash between the write and the rename (the fault hook) leaves the old file and no temp file.
#[test]
fn o1_the_files_are_written_through_a_temp_file_and_a_rename() {
    let (_parent, root, mut settings) = world("", "[plans.basic]\nset = { \"files.maxUploadMb\" = \"5\" }\n");
    private_file(&root.join("operator.env"), "FERROBASE_A=1\n");
    let acme = row("acme", "basic");
    let plan = settings.plans["basic"].clone();
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    let runtime = runtime_dir(&root, "acme");
    let set = runtime.join("set.json");
    let env = runtime.join("operator.env");
    assert_eq!(mode_of(&runtime), 0o700);
    assert_eq!(mode_of(&root.join("orgs/acme")), 0o700);
    assert_eq!(mode_of(&root.join("orgs/acme/tmp")), 0o700);
    assert_eq!(mode_of(&root.join("orgs/acme/data")), 0o700);
    assert_eq!((mode_of(&set), mode_of(&env)), (0o600, 0o600));
    let first = (std::fs::metadata(&set).unwrap().ino(), std::fs::metadata(&env).unwrap().ino());

    // A change of the plan: a new inode for each file (a rename), the new value, no file left beside them.
    settings.plans.get_mut("basic").unwrap().set.insert("files.maxUploadMb".into(), "6".into());
    let plan = settings.plans["basic"].clone();
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    let second = (std::fs::metadata(&set).unwrap().ino(), std::fs::metadata(&env).unwrap().ino());
    assert_ne!(first.0, second.0, "set.json is a new file, renamed over the old one");
    assert_ne!(first.1, second.1, "operator.env is a new file, renamed over the old one");
    assert_eq!(set_file(&root, "acme")["files.maxUploadMb"], "6");
    assert_eq!((mode_of(&set), mode_of(&env)), (0o600, 0o600));
    assert_eq!(names(&runtime), ["operator.env", "set.json"].into_iter().map(String::from).collect());

    // A crash between the write and the rename: the old file stays, with its inode, and no temp file stays.
    settings.plans.get_mut("basic").unwrap().set.insert("files.maxUploadMb".into(), "7".into());
    let plan = settings.plans["basic"].clone();
    let fault = OrgFiles::write_with_fault(&acme, &plan, &settings, WriteFault::BeforeRename);
    assert!(matches!(fault, Err(OrgFilesError::Write { .. })), "{fault:?}");
    assert_eq!(set_file(&root, "acme")["files.maxUploadMb"], "6", "the old file stays");
    assert_eq!(std::fs::metadata(&set).unwrap().ino(), second.0);
    assert_eq!(names(&runtime), ["operator.env", "set.json"].into_iter().map(String::from).collect());
    // The twin: the same write with no fault passes.
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    assert_eq!(set_file(&root, "acme")["files.maxUploadMb"], "7");
}

/// O2 (rulings 7 and 11, prep R-4, D4, D5, R-11-3): `set` holds the plan's keys, `http.publicUrl` of the slug, the S3
/// prefix that ends with the org id of the group that the plan names (here the backups; the files are not named, so no
/// files prefix), each process ceiling (the plan's value, else the default with the shard sizes), and no `shard.*` key
/// (the shard gives its size keys itself).
#[test]
fn o2_set_holds_the_public_url_the_prefixes_and_the_ceilings() {
    let plans = "[plans.basic]\nset = { \"files.maxUploadMb\" = \"5\", \"backup.s3.prefix\" = \"base/x/\", \"backup.s3.bucket\" = \"store-a\", \"mail.from\" = \"a@example.test\" }\n";
    let (_parent, root, settings) = world("publicScheme = \"http\"\npublicPort = 8443", plans);
    private_file(&root.join("operator.env"), "");
    let acme = row("acme", "basic");
    let plan = settings.plans["basic"].clone();
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    let set = set_file(&root, "acme");
    assert_eq!(set, OrgFiles::set_of(&acme, &plan, &settings, &BTreeMap::new()), "set.json holds the set");
    assert_eq!(set.get("http.publicUrl").map(String::as_str), Some("http://acme.example.test:8443"));
    assert_eq!(set.get(VERIFY_NAME_KEY).map(String::as_str), Some("acme.example.test"), "the slug host, with no scheme");
    assert_eq!(set[BACKUP_PREFIX_KEY], format!("base/x/{ORG_ID}"));
    assert!(set[BACKUP_PREFIX_KEY].ends_with(&format!("/{ORG_ID}")));
    assert_eq!(set.get(FILES_PREFIX_KEY), None, "no files key in the plan or the env: no files prefix");
    assert_eq!(set["files.maxUploadMb"], "5", "the plan's value of a ceiling wins");
    assert_eq!(set["mail.from"], "a@example.test");
    assert_eq!(set["sync.maxConnections"], "10000");
    assert_eq!(set["routes.calls"], "2", "half of the 4 places of one shared thread");
    assert_eq!(set["serverCode.jobConcurrency"], "4");
    assert_eq!(set.get("serverCode.sharedIdleRuntimes").map(String::as_str), Some("2"), "pinned to the core's default (g105)");
    assert!(set.keys().all(|key| !key.starts_with("shard.")), "no shard.* key: {set:?}");

    // The keys are those of the plan, the public URL, the prefixes and the ceilings: no more.
    let ceilings: BTreeSet<String> = CEILINGS.iter().map(|(key, _)| (*key).to_string()).collect();
    let mut want: BTreeSet<String> = plan.set.keys().cloned().collect();
    want.extend(ceilings.iter().cloned());
    want.extend(["http.publicUrl".to_string(), VERIFY_NAME_KEY.to_string(), BACKUP_PREFIX_KEY.to_string()]);
    assert_eq!(set.keys().cloned().collect::<BTreeSet<_>>(), want);

    // The list of ceilings (prep R-4, made from keys.txt and the README): keys of the org that a plan can set.
    for name in [
        "sync.maxConnections",
        "files.maxUploadMb",
        "routes.calls",
        "serverCode.jobConcurrency",
        "auth.argon2.memoryKiB",
        "serverCode.sharedIdleRuntimes",
    ] {
        assert!(ceilings.contains(name), "{name} is a ceiling");
    }
    for (name, _) in CEILINGS {
        let key = KEYS.get(name).unwrap_or_else(|| panic!("{name} is a key of the core"));
        assert_eq!(key.level, Level::Org, "{name}");
        assert!(!refused(name), "{name}: a plan can set it");
    }

    // The default scheme and port, and other shard sizes.
    // An org of two shared threads counts 2 × 140 + 2 × 2 × 80 = 600 MiB: 8192 MiB fits 13, below the default cap.
    let (_parent, root, settings) = world("", "[plans.basic]\n\n[shards]\ncap = 13\nset = { \"shard.org.sharedThreads\" = \"2\" }\n");
    private_file(&root.join("operator.env"), "");
    let plan = settings.plans["basic"].clone();
    let set = OrgFiles::set_of(&acme, &plan, &settings, &BTreeMap::new());
    assert_eq!(set.get("http.publicUrl").map(String::as_str), Some("https://acme.example.test"));
    assert_eq!(set.get(BACKUP_PREFIX_KEY), None, "a local store: no prefix");
    assert_eq!(set.get(FILES_PREFIX_KEY), None, "a local store: no prefix");
    assert_eq!(set["routes.calls"], "4", "half of the 8 places of two shared threads");
    assert_eq!(set["serverCode.jobConcurrency"], "8");
    assert_eq!(set["serverCode.afterHookConcurrency"], "4");

    // Two shared threads of 102 places: the route calls are half of the places, the `after` runs two for each thread
    // (the core's rule of g105, `AFTER_RUNS_PER_THREAD`).
    let sizes = "[plans.basic]\n\n[shards]\ncap = 13\nset = { \"shard.org.sharedThreads\" = \"2\",\"shard.org.sharedThreadMemoryMb\" = \"2048\" }\n";
    let (_parent, root, settings) = world("", sizes);
    private_file(&root.join("operator.env"), "");
    let plan = settings.plans["basic"].clone();
    let set = OrgFiles::set_of(&acme, &plan, &settings, &BTreeMap::new());
    assert_eq!(set["routes.calls"], "102", "half of the 204 places of two shared threads");
    assert_eq!(set["serverCode.afterHookConcurrency"], "4", "two for each shared thread");
    assert_eq!(set["serverCode.sharedIdleRuntimes"], "2");
}

/// The exit status and the JSON of `ferrobase config show` with the `serverCode.*` values of `set` in a configuration
/// file: the core's check of the settings of server code runs on them.
fn core_show_of(set: &BTreeMap<String, String>) -> (bool, Value) {
    let dir = private_dir();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut text = String::from("[serverCode]\n");
    for (key, value) in set {
        if let Some(name) = key.strip_prefix("serverCode.") {
            text.push_str(&format!("{name} = {value}\n"));
        }
    }
    let config = dir.path().join("set.toml");
    private_file(&config, &text);
    let output = std::process::Command::new(ferrobase_bin())
        .args(["config", "show", "--json", "--public-url", "http://a.example.test", "--data"])
        .arg(&data)
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    let shown = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    (output.status.success(), shown)
}

/// The value of `key` in the JSON of `ferrobase config show`, as text.
fn shown_value(shown: &Value, key: &str) -> Option<String> {
    let entry = shown["keys"].as_array()?.iter().find(|entry| entry["key"] == key)?;
    Some(match &entry["value"] {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    })
}

/// The plans of O2c and O2d: `slow` raises the limits and gives no backstop; `given` gives the backstops too.
const BACKSTOP_PLANS: &str = "[plans.slow]\nset = { \"serverCode.callLimitMs\" = \"60000\", \"serverCode.transactionHookLimitMs\" = \"8000\", \
                              \"serverCode.transactionLimitMs\" = \"5000\" }\n\n\
                              [plans.given]\nset = { \"serverCode.callLimitMs\" = \"60000\", \"serverCode.callWallLimitMs\" = \"70000\", \
                              \"serverCode.transactionHookLimitMs\" = \"8000\", \"serverCode.hookWallLimitMs\" = \"9000\", \
                              \"serverCode.transactionLimitMs\" = \"5000\", \"serverCode.transactionWallLimitMs\" = \"6000\" }\n";

/// The set of the org `acme` on the plan `plan` of [`BACKSTOP_PLANS`].
fn backstop_set(plan: &str) -> BTreeMap<String, String> {
    let (_parent, _root, settings) = world("", BACKSTOP_PLANS);
    OrgFiles::set_of(&row("acme", plan), &settings.plans[plan], &settings, &BTreeMap::new())
}

/// O2c (ruling 16 of g88): a `serverCode.callWallLimitMs` that the plan does not give is three times the effective
/// `serverCode.callLimitMs` (the core's own default rule), and the core takes the pair (the org starts). A backstop that
/// the plan gives wins. Mutation: a fixed ceiling of 30000 → 30000, and the core refuses the start.
#[test]
fn o2c_the_wall_limit_of_a_call_follows_the_call_limit_of_the_plan() {
    let key = "serverCode.callWallLimitMs";
    let set = backstop_set("slow");
    assert_eq!(set.get(key).map(String::as_str), Some("180000"), "three times the plan's call limit");
    let (started, shown) = core_show_of(&set);
    assert!(started, "the core refuses the set: {set:?}");
    assert_eq!(shown_value(&shown, key).as_deref(), Some("180000"), "{shown}");

    // The twin: the plan's own backstop wins.
    let set = backstop_set("given");
    assert_eq!(set.get(key).map(String::as_str), Some("70000"));
    assert!(core_show_of(&set).0, "the core refuses the set: {set:?}");
}

/// O2d (ruling 5 of lane hook-limit-cpu): a `serverCode.hookWallLimitMs` that the plan does not give is the effective
/// `serverCode.transactionHookLimitMs` (the core's own default rule), and the core takes the pair. A backstop that the
/// plan gives wins. Mutation: a fixed ceiling of 5000 → 5000, and the core refuses the start.
#[test]
fn o2d_the_wall_limit_for_hooks_follows_the_transaction_limit_of_the_plan() {
    let key = "serverCode.hookWallLimitMs";
    let set = backstop_set("slow");
    assert_eq!(set.get(key).map(String::as_str), Some("8000"), "the plan's transaction limit for hooks");
    let (started, shown) = core_show_of(&set);
    assert!(started, "the core refuses the set: {set:?}");
    assert_eq!(shown_value(&shown, key).as_deref(), Some("8000"), "{shown}");

    // The twin: the plan's own backstop wins.
    let set = backstop_set("given");
    assert_eq!(set.get(key).map(String::as_str), Some("9000"));
    assert!(core_show_of(&set).0, "the core refuses the set: {set:?}");
}

/// O2e (G112): a `serverCode.transactionWallLimitMs` that the plan does not give follows the effective
/// `serverCode.transactionLimitMs` (the core's own default rule), and the core takes the pair. A backstop that the plan
/// gives wins. Mutation: a fixed ceiling of 3000 → 3000, and the core refuses the start.
#[test]
fn o2e_the_wall_limit_of_a_transaction_follows_the_transaction_limit_of_the_plan() {
    let key = "serverCode.transactionWallLimitMs";
    let set = backstop_set("slow");
    assert_eq!(set.get(key).map(String::as_str), Some("5000"), "the plan's transaction limit");
    let (started, shown) = core_show_of(&set);
    assert!(started, "the core refuses the set: {set:?}");
    assert_eq!(shown_value(&shown, key).as_deref(), Some("5000"), "{shown}");

    // The twin: the plan's own backstop wins.
    let set = backstop_set("given");
    assert_eq!(set.get(key).map(String::as_str), Some("6000"));
    assert!(core_show_of(&set).0, "the core refuses the set: {set:?}");
}

/// O2b (R-11-3): each S3 group gets its prefix when the plan or the env sources select S3 for it or give a key of it,
/// and only then: the store value `s3`, a key of the group in the plan, a name of the group in the env. A store value
/// `local` gives no prefix. The env case goes through the written files too.
#[test]
fn o2b_an_s3_prefix_comes_only_with_a_key_of_its_group() {
    let plans = "[plans.local]\nset = { \"files.store\" = \"local\" }\n\n[plans.store]\nset = { \"files.store\" = \"s3\" }\n\n\
                 [plans.keyed]\nset = { \"backup.s3.bucket\" = \"store-a\" }\n";
    let (_parent, root, settings) = world("", plans);
    let acme = row("acme", "local");
    let prefixes = |plan: &str, env: &[(&str, &str)]| {
        let env: BTreeMap<String, String> = env.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect();
        let set = OrgFiles::set_of(&acme, &settings.plans[plan], &settings, &env);
        [BACKUP_PREFIX_KEY, FILES_PREFIX_KEY].into_iter().filter(|key| set.contains_key(*key)).collect::<BTreeSet<_>>()
    };
    assert_eq!(prefixes("local", &[]), BTreeSet::new(), "a local store: no prefix");
    assert_eq!(prefixes("local", &[("FERROBASE_FILES_STORE", "local"), ("FERROBASE_TEST_VALUE", "1")]), BTreeSet::new());
    assert_eq!(prefixes("store", &[]), [FILES_PREFIX_KEY].into_iter().collect(), "files.store = s3 in the plan");
    assert_eq!(prefixes("keyed", &[]), [BACKUP_PREFIX_KEY].into_iter().collect(), "a backup.s3 key in the plan");
    assert_eq!(prefixes("local", &[("FERROBASE_BACKUP_TARGET", "s3")]), [BACKUP_PREFIX_KEY].into_iter().collect());
    assert_eq!(prefixes("local", &[("FERROBASE_FILES_S3_SECRET_ACCESS_KEY", "x")]), [FILES_PREFIX_KEY].into_iter().collect());

    // Through the files: an env source with the operator's files key gives the files prefix in set.json.
    private_file(&root.join("operator.env"), "FERROBASE_FILES_S3_ACCESS_KEY_ID=operator\n");
    OrgFiles::write(&acme, &settings.plans["local"], &settings).unwrap();
    let set = set_file(&root, "acme");
    assert_eq!(set.get(FILES_PREFIX_KEY).map(String::as_str), Some(ORG_ID));
    assert_eq!(set.get(BACKUP_PREFIX_KEY), None);
}

/// O2 (prep R-4): the default of each ceiling is the value that the core gives with the default sizes of an org of a
/// shard (`ferrobase config show` of the real binary, with the five `serverCode` sizes that the shard sets).
#[test]
fn o2_the_ceiling_defaults_are_those_of_the_core() {
    let dir = private_dir();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = dir.path().join("sizes.toml");
    private_file(
        &config,
        "[serverCode]\nwriteRuntimes = 2\nsharedThreads = 1\nruntimeMemoryMb = 64\nsharedCallMemoryMb = 16\nsharedThreadMemoryMb = 80\nloadedMemoryMaxMb = 60\n",
    );
    let output = std::process::Command::new(ferrobase_bin())
        .args(["config", "show", "--json", "--public-url", "http://a.example.test", "--data"])
        .arg(&data)
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let shown: Value = serde_json::from_slice(&output.stdout).unwrap();
    let core: BTreeMap<String, String> = shown["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let value = match &entry["value"] {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            (entry["key"].as_str().unwrap().to_string(), value)
        })
        .collect();
    let (_parent, _root, settings) = world("", "");
    let defaults = ceiling_defaults(&settings.shards);
    assert_eq!(defaults.keys().copied().collect::<BTreeSet<_>>(), CEILINGS.iter().map(|(key, _)| *key).collect());
    let idle = CEILINGS.iter().filter(|(_, ceiling)| *ceiling == Ceiling::IdleRuntimes).map(|(key, _)| *key).collect::<Vec<_>>();
    assert_eq!(idle, vec!["serverCode.sharedIdleRuntimes"]);
    // Each default, the pinned idle runtimes too, is the core's (g105: the core's default is 2 with or without a listener).
    for (key, value) in &defaults {
        assert_eq!(Some(value), core.get(*key), "the default of {key}");
    }
    assert!(CEILINGS.iter().any(|(_, ceiling)| *ceiling == Ceiling::RouteCalls), "a derived default is checked too");
}

/// O3 (ruling 11, prep R-5): the master key in either source is refused, with no value in the error and no write; the
/// org source wins over the root source; only `FERROBASE_*` names are kept, as written.
#[test]
fn o3_a_master_key_is_refused_and_the_org_source_wins() {
    let (_parent, root, settings) = world("", "[plans.basic]\n");
    let acme = row("acme", "basic");
    let plan = settings.plans["basic"].clone();
    let root_source = root.join("operator.env");
    let org_source = org_env_source(&root, "acme");
    private_file(&root_source, "# all orgs\nFERROBASE_A=root\n\nFERROBASE_B=root\nOTHER=x\n");
    private_file(&org_source, "FERROBASE_B=\"org\"\n");
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    assert_eq!(env_file(&root, "acme"), "FERROBASE_A=root\nFERROBASE_B=\"org\"\n", "the org source wins");

    for (source, text) in [
        (&root_source, "FERROBASE_A=root\nFERROBASE_SECRET_KEY=secret-value-1\n"),
        (&org_source, "FERROBASE_SECRET_KEY = secret-value-1\n"),
    ] {
        let before = std::fs::read_to_string(source).unwrap();
        private_file(source, text);
        let refused = OrgFiles::write(&acme, &plan, &settings).unwrap_err();
        match &refused {
            OrgFilesError::MasterKey { path } => assert_eq!(path, source),
            other => panic!("{other:?}"),
        }
        assert!(!refused.to_string().contains("secret-value-1") && !format!("{refused:?}").contains("secret-value-1"));
        assert_eq!(env_file(&root, "acme"), "FERROBASE_A=root\nFERROBASE_B=\"org\"\n", "a refusal writes nothing");
        // The twin: the source as it was passes.
        private_file(source, &before);
        OrgFiles::write(&acme, &plan, &settings).unwrap();
    }

    // A source with another mode is refused; the twin with 0400 passes. No source at all is refused.
    std::fs::set_permissions(&org_source, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(OrgFiles::write(&acme, &plan, &settings), Err(OrgFilesError::Source { .. })));
    std::fs::set_permissions(&org_source, std::fs::Permissions::from_mode(0o400)).unwrap();
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    std::fs::remove_file(&org_source).unwrap();
    std::fs::remove_file(&root_source).unwrap();
    assert!(matches!(OrgFiles::write(&acme, &plan, &settings), Err(OrgFilesError::NoSource { .. })));
}

/// O4 (ruling 53, checklist 74): the per-org source is `<root>/control/orgs/<slug>.env`; a file
/// `orgs/<slug>/operator.env` or a changed `runtime/operator.env` (places that a shard owns) is never read. The plan of
/// `Give(Org(slug))` holds the entries of `orgs/<slug>/` only, never the control file.
#[test]
fn o4_the_org_source_is_read_from_control_only() {
    let (_parent, root, settings) = world("", "[plans.basic]\n");
    let acme = row("acme", "basic");
    let plan = settings.plans["basic"].clone();
    private_file(&root.join("operator.env"), "FERROBASE_A=1\n");
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    private_file(&root.join("orgs/acme/operator.env"), "FERROBASE_PLANTED=1\n");
    private_file(&runtime_dir(&root, "acme").join("operator.env"), "FERROBASE_PLANTED=2\n");
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    assert_eq!(env_file(&root, "acme"), "FERROBASE_A=1\n", "no planted name");

    // The twin: the control file is read.
    private_file(&org_env_source(&root, "acme"), "FERROBASE_C=1\n");
    OrgFiles::write(&acme, &plan, &settings).unwrap();
    assert_eq!(env_file(&root, "acme"), "FERROBASE_A=1\nFERROBASE_C=1\n");

    let (uid, gid) = (nix::unistd::geteuid().as_raw(), nix::unistd::getegid().as_raw());
    let ids = UidMap { root_uid: uid, router_uid: uid, router_gid: gid, range: None, own: Some((uid, gid)) };
    let entries: BTreeSet<String> = uids::plan(&open_root(&root).unwrap(), &GiveTarget::Org("acme".into()), &ids)
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    // `tmp/move` is the empty directory of the snapshot of a move (9-3 ruling 24 (b)): the give takes it to the slot.
    let want: BTreeSet<String> = ["data", "operator.env", "runtime", "runtime/operator.env", "runtime/set.json", "tmp", "tmp/move"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(entries, want, "the walk of Give(Org) holds no control file");
}
