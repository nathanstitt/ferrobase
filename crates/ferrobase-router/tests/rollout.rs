//! Upgrades by rollout (plan 9-3, Task 10: rulings 29-32; U1-U9).
//!
//! U1 and U2 run the helper of `HelperConfig::for_test` in the test's process (as `tests/helper.rs` does), and `Direct`
//! mode; the binaries of `bin/` are `/bin/sh` scripts with the name `ferrobase-<their SHA-256>`. The test helper has the
//! test's own uid as root, so the owner check compares with that uid; the wrong owner of U1 uses the seam
//! `with_binary_owner`, and RU9 (`tests/root_uid.rs`) checks the real owner as root.
//!
//! Test rules: no sleep, no poll, no fixed port; `HANG_GUARD` is a failure path only. Each refusal has a twin that
//! passes. Sets are compared as sets.
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use ferrobase_router::{
    binaries::{BinaryHash, MAX_BINARIES},
    forms::{Layout, SpawnForm, child_spec},
    privileged::{Direct, Privileged, sha256_file},
    uids::{UidMap, UidRange},
};
use ferrobase_sync::{test_support::TestClock, time::Timer};
use serde_json::{Value, json};

use crate::{
    common::{copy_bin, fake_bin, private_dir},
    helper::{Running, SHARD, code, shard_form},
};

// ---------------------------------------------------------------------------------------------------------------------
// The binaries of `bin/` (U1-U3).

/// A script with the body `body` in the directory `stage` (outside `bin/`), and its hash.
pub(crate) fn staged(stage: &Path, body: &str) -> (PathBuf, BinaryHash) {
    let name = format!("stage-{}", body.replace(|c: char| !c.is_ascii_alphanumeric(), "-"));
    let path = fake_bin(stage, &name, body);
    let hash = BinaryHash::parse(&sha256_file(&path).unwrap()).unwrap();
    (path, hash)
}

/// Puts a script with the body `body` into `bin` with the name of its hash and the mode `mode`; gives the hash.
pub(crate) fn put_binary(bin: &Path, stage: &Path, body: &str, mode: &str) -> BinaryHash {
    let (path, hash) = staged(stage, body);
    copy_bin(&path, &bin.join(hash.file_name()), mode);
    hash
}

/// The lines of the child of a spawn of the shard form with the binary `hash`, or the code of the refusal.
async fn run_binary(running: &Running, session: u64, hash: &BinaryHash) -> Result<Vec<String>, String> {
    let form = shard_form(SHARD, Some(1)).with_binary(Some(hash.clone()));
    let (mut conn, answer) = running.spawn(session, &form).await;
    if answer["answer"] == "error" {
        return Err(code(&answer).to_string());
    }
    assert_eq!(answer["answer"], "spawned", "{answer}");
    let (frames, exit) = conn.until_exit().await;
    assert_eq!(exit["code"], 0, "{exit}");
    Ok(frames.iter().filter_map(|frame| frame["text"].as_str().map(str::to_string)).collect())
}

/// A helper of the test with its `bin/` and a stage directory, and a live session.
async fn helper_with_bin(
    with: impl FnOnce(ferrobase_router::helper::HelperConfig, &Path) -> ferrobase_router::helper::HelperConfig,
) -> (Running, tempfile::TempDir, crate::helper::Conn, u64) {
    let running = Running::start(Some("exit 0"), with).await;
    running.shard_dirs(SHARD);
    let stage = private_dir();
    let (control, session) = running.session().await;
    (running, stage, control, session)
}

/// U1 (checklist 14): the helper checks the binary of a form at each spawn. A file of `bin/` whose name is not its
/// hash, with the mode 0775, with two links, a link, or another owner is `bad_path` and starts nothing; `bin/` with
/// a group write bit too. The good twin starts. A file that changed after its first hash (the same size, a new mtime)
/// is hashed again and refused when its bytes differ; with the same bytes it passes.
#[tokio::test]
async fn u1_helper_checks_the_binary() {
    let (running, stage, _control, session) = helper_with_bin(|config, _| config).await;
    let bin = running.root.join("bin");

    // The good twin starts, from the verified file.
    let good = put_binary(&bin, stage.path(), "echo good-1", "755");
    assert_eq!(run_binary(&running, session, &good).await, Ok(vec!["good-1".to_string()]), "the good binary starts");

    // A name that is not the hash of the bytes.
    let (path, _) = staged(stage.path(), "echo named-wrong");
    let wrong = BinaryHash::parse(&"ab".repeat(32)).unwrap();
    copy_bin(&path, &bin.join(wrong.file_name()), "755");
    assert_eq!(run_binary(&running, session, &wrong).await, Err("bad_path".to_string()), "a name that is not the hash");

    // An absent file.
    let absent = BinaryHash::parse(&"cd".repeat(32)).unwrap();
    assert_eq!(run_binary(&running, session, &absent).await, Err("bad_path".to_string()), "an absent binary");

    // The mode 0775, and its twin 0755.
    let loose = put_binary(&bin, stage.path(), "echo loose-1", "775");
    assert_eq!(run_binary(&running, session, &loose).await, Err("bad_path".to_string()), "the mode 0775");
    std::fs::set_permissions(bin.join(loose.file_name()), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(run_binary(&running, session, &loose).await, Ok(vec!["loose-1".to_string()]), "the twin: the mode 0755");

    // Two links, and its twin with one.
    let linked = put_binary(&bin, stage.path(), "echo linked-1", "755");
    let second = stage.path().join("second-name");
    std::fs::hard_link(bin.join(linked.file_name()), &second).unwrap();
    assert_eq!(run_binary(&running, session, &linked).await, Err("bad_path".to_string()), "two links");
    std::fs::remove_file(&second).unwrap();
    assert_eq!(run_binary(&running, session, &linked).await, Ok(vec!["linked-1".to_string()]), "the twin: one link");

    // A symbolic link to a good file.
    let (target, hash) = staged(stage.path(), "echo via-link");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&target, bin.join(hash.file_name())).unwrap();
    assert_eq!(run_binary(&running, session, &hash).await, Err("bad_path".to_string()), "a symbolic link");

    // `bin/` that group can write, and its twin.
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(run_binary(&running, session, &good).await, Err("bad_path".to_string()), "bin/ with a group write bit");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(run_binary(&running, session, &good).await, Ok(vec!["good-1".to_string()]), "the twin: bin/ 0755");

    // The file changes in place after its first hash: the same size and a new mtime.
    let changing = put_binary(&bin, stage.path(), "echo first-1", "755");
    assert_eq!(run_binary(&running, session, &changing).await, Ok(vec!["first-1".to_string()]), "the first hash");
    let (other, _) = staged(stage.path(), "echo other-1");
    copy_bin(&other, &bin.join(changing.file_name()), "755");
    assert_eq!(run_binary(&running, session, &changing).await, Err("bad_path".to_string()), "other bytes after the first hash");
    // The twin: the same bytes again (a new mtime) pass after a new hash.
    let (same, _) = staged(stage.path(), "echo first-1");
    copy_bin(&same, &bin.join(changing.file_name()), "755");
    assert_eq!(run_binary(&running, session, &changing).await, Ok(vec!["first-1".to_string()]), "the twin: the same bytes");

    // A file put in place of the name (a new inode) with other bytes.
    let renamed = stage.path().join("renamed");
    std::fs::copy(&other, &renamed).unwrap();
    std::fs::set_permissions(&renamed, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&renamed, bin.join(good.file_name())).unwrap();
    assert_eq!(run_binary(&running, session, &good).await, Err("bad_path".to_string()), "a new file with other bytes");
}

/// U1, the owner: a binary of another owner than the one that the helper wants is `bad_path`; the twin is the good
/// binary of `u1_helper_checks_the_binary`. Here `bin/` is of another owner too (a test with no root cannot make a
/// file of another uid), so the check of the owner of the file alone is in RU9 (`tests/root_uid.rs`), as root.
#[tokio::test]
async fn u1_a_binary_of_another_owner_is_bad_path() {
    let own = nix::unistd::geteuid().as_raw();
    let (running, stage, _control, session) = helper_with_bin(|config, _| config.with_binary_owner(own + 1)).await;
    let bin = running.root.join("bin");
    let hash = put_binary(&bin, stage.path(), "echo owner-1", "755");
    assert_eq!(run_binary(&running, session, &hash).await, Err("bad_path".to_string()), "another owner");
    // A form with no binary still starts `--ferrobase-bin`.
    let (mut conn, answer) = running.spawn(session, &shard_form(SHARD, Some(1))).await;
    assert_eq!(answer["answer"], "spawned", "{answer}");
    let (_, exit) = conn.until_exit().await;
    assert_eq!(exit["code"], 0, "{exit}");
}

/// U1, the spawn (checklist 14): the child of a binary of `bin/` starts from the open file that passed its check, not
/// from a new look-up of its name. The kernel gives a script the name of the `exec` as `$0`: the descriptor path
/// `/proc/self/fd/<n>`, never the path in `bin/`. The twin: a form with no binary starts `--ferrobase-bin` by its path.
#[tokio::test]
async fn u1_the_child_starts_from_the_checked_file() {
    let (running, stage, _control, session) = helper_with_bin(|config, _| config).await;
    let bin = running.root.join("bin");
    let hash = put_binary(&bin, stage.path(), "echo \"$0\"", "755");
    let lines = run_binary(&running, session, &hash).await.unwrap();
    let [line] = lines.as_slice() else { panic!("one line: {lines:?}") };
    let number = line.strip_prefix("/proc/self/fd/").unwrap_or_else(|| panic!("the exec was of the descriptor: {line}"));
    assert!(number.parse::<u32>().is_ok(), "{line}");
    let (mut conn, answer) = running.spawn(session, &shard_form(SHARD, Some(1))).await;
    assert_eq!(answer["answer"], "spawned", "{answer}");
    let (_, exit) = conn.until_exit().await;
    assert_eq!(exit["code"], 0, "{exit}");
}

/// The names of a `binaries` answer.
fn names(answer: &Value) -> BTreeSet<String> {
    assert_eq!(answer["answer"], "binaries", "{answer}");
    answer["names"].as_array().unwrap().iter().map(|name| name.as_str().unwrap().to_string()).collect()
}

/// U2 (ruling 32): `ListBinaries` gives only the binaries that pass their checks, at most 64.
#[tokio::test]
async fn u2_hello_lists_binaries() {
    let (running, stage, mut control, _session) = helper_with_bin(|config, _| config).await;
    let bin = running.root.join("bin");
    let mut good = BTreeSet::new();
    for n in 0..3 {
        good.insert(put_binary(&bin, stage.path(), &format!("echo few-{n}"), "755").as_str().to_string());
    }
    let mut bad = BTreeSet::new();
    bad.insert(put_binary(&bin, stage.path(), "echo bad-mode", "775").as_str().to_string());
    let linked = put_binary(&bin, stage.path(), "echo bad-links", "755");
    std::fs::hard_link(bin.join(linked.file_name()), stage.path().join("link-two")).unwrap();
    bad.insert(linked.as_str().to_string());
    let (path, _) = staged(stage.path(), "echo bad-name");
    copy_bin(&path, &bin.join(format!("ferrobase-{}", "ef".repeat(32))), "755");
    bad.insert("ef".repeat(32));
    std::fs::write(bin.join("README"), "not a binary").unwrap();

    let listed = names(&control.ask(json!({"op": "listBinaries"})).await);
    assert_eq!(listed, good, "only the binaries that pass");

    // `Direct` mode reads `bin/` with the same checks.
    let clock = TestClock::at(1_000_000);
    let timer: Arc<dyn Timer> = Arc::new(clock);
    let direct = Privileged::Direct(Direct::with(&running.root, Path::new("/bin/sh"), None, timer).unwrap());
    let listed: BTreeSet<String> = direct.list_binaries().await.unwrap().iter().map(|hash| hash.as_str().to_string()).collect();
    assert_eq!(listed, good, "Direct mode: only the binaries that pass");

    // At most 64.
    for n in 0..(MAX_BINARIES + 2) {
        good.insert(put_binary(&bin, stage.path(), &format!("echo many-{n}"), "755").as_str().to_string());
    }
    let listed = names(&control.ask(json!({"op": "listBinaries"})).await);
    assert_eq!(listed.len(), MAX_BINARIES, "at most 64");
    assert!(listed.is_subset(&good), "each listed binary passes: {:?}", listed.difference(&good).collect::<Vec<_>>());
    assert!(listed.is_disjoint(&bad), "no binary that fails a check");
}

/// U3 (ruling 29): the program of a form with a binary is `bin/ferrobase-<hex>` below the root; `None` is
/// `--ferrobase-bin`.
#[test]
fn u3_form_with_binary() {
    let layout = Layout { root: PathBuf::from("/srv/root"), ferrobase_bin: PathBuf::from("/usr/local/bin/ferrobase"), has_cgroup: false };
    let ids = UidMap { root_uid: 0, router_uid: 1000, router_gid: 1000, range: Some(UidRange { base: 3_999_100, count: 8 }), own: None };
    let hash = BinaryHash::parse(&"0a".repeat(32)).unwrap();
    let forms = [
        shard_form(SHARD, Some(1)),
        SpawnForm::Build {
            slug: "acme".into(),
            n: 3,
            slot: Some(2),
            app: PathBuf::from("/srv/apps/one"),
            set: BTreeMap::new(),
            memory_mb: 512,
            seconds: 60,
            limits: None,
            binary: None,
        },
    ];
    for form in forms {
        let plain = child_spec(&form, &layout, &ids).unwrap();
        assert_eq!(plain.program, layout.ferrobase_bin, "None is --ferrobase-bin: {}", form.kind());
        let with = child_spec(&form.clone().with_binary(Some(hash.clone())), &layout, &ids).unwrap();
        assert_eq!(with.program, PathBuf::from(format!("/srv/root/bin/ferrobase-{}", "0a".repeat(32))), "{}", form.kind());
        assert_eq!(with.args, plain.args, "the binary changes only the program");
        assert_eq!(with.env, plain.env, "the binary changes only the program");
    }
    // The form carries the binary on the wire, and a bad name does not parse.
    let form = shard_form(SHARD, Some(1)).with_binary(Some(hash.clone()));
    let text = serde_json::to_value(&form).unwrap();
    assert_eq!(text["binary"], hash.as_str());
    let mut bad = text.clone();
    bad["binary"] = json!("../../etc/passwd");
    assert!(serde_json::from_value::<SpawnForm>(bad).is_err(), "a binary that is no hash does not parse");
}
