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
    io::{Read as _, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use ferrobase_router::{
    binaries::{BinaryHash, MAX_BINARIES},
    child::RunEvent,
    forms::{Layout, SpawnForm, child_spec},
    lifecycle::{MoveOutcome, RouteState, Target},
    privileged::{Direct, Privileged, sha256_file},
    rollout::{RolloutStart, Rollouts},
    store::{OrgStatus, RolloutOrgState, RolloutState},
    uids::{UidMap, UidRange},
};
use ferrobase_sync::{test_support::TestClock, time::Timer};
use serde_json::{Value, json};
use sha2::Digest as _;
use tokio::sync::Semaphore;

use crate::{
    common::{copy_bin, fake_bin, mode_of, private_dir},
    helper::{Running, SHARD, code, shard_form},
    moves::{FAKE, FAKE_ID, World, guarded as moves_guarded, joined, op, until},
    org_ops::{Mode as OrgOpsMode, runtime, wait_stopped_children},
};

/// The position of `line` in `lines`.
fn at(lines: &[String], line: &str) -> usize {
    lines.iter().position(|one| one == line).unwrap_or_else(|| panic!("no step {line:?} in {lines:?}"))
}

// ---------------------------------------------------------------------------------------------------------------------
// The binaries of `bin/` (U1-U3).

/// A script with the body `body` in the directory `stage` (outside `bin/`), and its hash.
pub(crate) fn staged(stage: &Path, body: &str) -> (PathBuf, BinaryHash) {
    // A short name from the bytes of the body: a long body (a whole fake) is no file name.
    let digest: String = sha2::Sha256::digest(body.as_bytes()).iter().take(8).map(|byte| format!("{byte:02x}")).collect();
    let name = format!("stage-{digest}");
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

    // A set-user-id or set-group-id bit (M-4), and the twin with no such bit.
    for mode in [0o4755, 0o2755] {
        let text = format!("setid-{mode:o}");
        let setid = put_binary(&bin, stage.path(), &format!("echo {text}"), "755");
        let path = bin.join(setid.file_name());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777, mode, "the test set the bit");
        assert_eq!(run_binary(&running, session, &setid).await, Err("bad_path".to_string()), "the mode {mode:o}");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(run_binary(&running, session, &setid).await, Ok(vec![text]), "the twin of {mode:o}: the mode 0755");
    }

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

/// U1, the spawn (checklist 14): on Linux the child of a binary of `bin/` starts from the open file that passed its
/// check, not from a new look-up of its name. The kernel gives a script the name of the `exec` as `$0`: the descriptor
/// path `/proc/self/fd/<n>`, never the path in `bin/`. macOS cannot `exec` an open file: there `$0` is the path in
/// `bin/`. The twin: a form with no binary starts `--ferrobase-bin` by its path.
#[tokio::test]
async fn u1_the_child_starts_from_the_checked_file() {
    let (running, stage, _control, session) = helper_with_bin(|config, _| config).await;
    let bin = running.root.join("bin");
    let hash = put_binary(&bin, stage.path(), "echo \"$0\"", "755");
    let lines = run_binary(&running, session, &hash).await.unwrap();
    let [line] = lines.as_slice() else { panic!("one line: {lines:?}") };
    if cfg!(target_os = "linux") {
        let number = line.strip_prefix("/proc/self/fd/").unwrap_or_else(|| panic!("the exec was of the descriptor: {line}"));
        assert!(number.parse::<u32>().is_ok(), "{line}");
    } else {
        assert_eq!(Path::new(line), bin.join(hash.file_name()), "the exec was of the path");
    }
    let (mut conn, answer) = running.spawn(session, &shard_form(SHARD, Some(1))).await;
    assert_eq!(answer["answer"], "spawned", "{answer}");
    let (_, exit) = conn.until_exit().await;
    assert_eq!(exit["code"], 0, "{exit}");
}

/// N-1 (ruling 40): the session ends while a spawn hashes its binary. The child does not start after the end: the
/// spawn is `not_owned`. The twin: the spawn of the next session starts.
#[tokio::test]
async fn u1_a_spawn_whose_session_ended_during_the_check_starts_nothing() {
    let gate = Arc::new(Semaphore::new(0));
    let seam = Arc::clone(&gate);
    let (mut running, stage, control, session) = helper_with_bin(move |config, _| config.with_check_gate(seam)).await;
    let hash = put_binary(&running.root.join("bin"), stage.path(), "echo late-1", "755");
    let form = shard_form(SHARD, Some(1)).with_binary(Some(hash.clone()));
    let mut conn = running.connect().await;
    conn.send(&json!({"op": "spawn", "session": session, "form": form})).await;
    running.event(|event| *event == RunEvent::CheckWaits).await;
    drop(control);
    running.session_ended(session).await;
    gate.add_permits(1);
    let answer = conn.recv().await;
    assert_eq!(code(&answer), "not_owned", "the session ended during the check: {answer}");

    let (_control, next) = running.session().await;
    gate.add_permits(1);
    assert_eq!(run_binary(&running, next, &hash).await, Ok(vec!["late-1".to_string()]), "the twin: a live session");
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

// ---------------------------------------------------------------------------------------------------------------------
// The rollouts (U4-U9): the world of `tests/moves.rs` (`Direct` mode, fake shards on a `TestClock`).

/// The first line of a new binary that fails the start of each shard (its builds pass).
const FAILS_AT_START: &str = "if [ \"$1\" = shard ]; then exit 3; fi\n";

/// A world of `tests/moves.rs` with its rollouts.
struct Rolling {
    world: World,
    rollouts: Rollouts,
}

impl Rolling {
    /// The world with the lines `moves` of `[router.moves]`; `cap = 3`.
    async fn start(moves: &str) -> Rolling {
        Rolling::of(World::start("cap = 3\n", moves).await)
    }

    /// The rollouts of `world`.
    fn of(world: World) -> Rolling {
        let rollouts = Rollouts::new(
            world.store.clone(),
            world.lifecycle.clone(),
            Arc::clone(&world.privileged),
            Arc::clone(&world.settings),
            Arc::clone(&world.timer),
        );
        Rolling { world, rollouts }
    }

    /// Puts a fake `ferrobase` with the first lines `head` and the label `label` into `bin/` (mode 0700, `Direct`
    /// mode), and gives its hash.
    fn binary(&self, head: &str, label: &str) -> BinaryHash {
        put_fake_binary(&self.world.root, head, label)
    }

    /// Starts a rollout of `binary` over `orgs` with `parallel`.
    async fn start_rollout(&self, binary: &BinaryHash, parallel: u32, orgs: &[&str]) -> Result<i64, String> {
        let start = RolloutStart {
            binary: binary.as_str().to_string(),
            parallel: Some(parallel),
            orgs: Some(orgs.iter().map(|slug| (*slug).to_string()).collect()),
        };
        self.rollouts.start(start).await.map_err(|error| error.code().to_string())
    }

    /// The binary of the org `slug`.
    async fn binary_of(&self, slug: &str) -> Option<String> {
        self.world.store.org_by_slug(slug).await.unwrap().unwrap().binary
    }

    /// The state of each org of the rollout `id`, by slug.
    async fn org_states(&self, id: i64) -> BTreeMap<String, RolloutOrgState> {
        let mut states = BTreeMap::new();
        for row in self.world.store.rollout_orgs(id).await.unwrap() {
            let slug = self.world.store.orgs().await.unwrap().into_iter().find(|org| org.id == row.org).unwrap().slug;
            states.insert(slug, row.state);
        }
        states
    }

    /// The run of the rollout on its own task.
    fn spawn_run(&self) -> tokio::task::JoinHandle<()> {
        let rollouts = self.rollouts.clone();
        ferrobase_spawn::spawn(async move { rollouts.run_until_idle().await })
    }
}

/// Puts a fake `ferrobase` (the `FAKE` of `tests/moves.rs`) with the first lines `head` and the label `label` into
/// `<root>/bin/` with the name of its hash and the mode 0700.
fn put_fake_binary(root: &Path, head: &str, label: &str) -> BinaryHash {
    let stage = root.parent().unwrap().join(format!("stage-{label}"));
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o700)).unwrap();
    let body = format!("# {label}\n{head}{}", FAKE.replace("FAKE_ID", FAKE_ID));
    put_binary(&root.join("bin"), &stage, &body, "700")
}

/// The pairs `(slug, route is Moving)`: no org of a halted rollout stays `Moving`.
fn moving(world: &World, slugs: &[&str]) -> Vec<String> {
    slugs.iter().filter(|slug| matches!(world.lifecycle.route_state(slug), RouteState::Moving)).map(|slug| (*slug).to_string()).collect()
}

/// U4 (ruling 30, checklist 6): two open orgs with `parallel` 1: one move at a time, each to a shard of the new key;
/// `orgs.binary` of an org changes after its move is done and before the next move begins. The refusals of the start
/// (an empty org list, a parallel above `router.moves.concurrency`) write no row; their twins start.
#[tokio::test]
async fn u4_rollout_moves_open_orgs() {
    let rolling = Rolling::start("concurrency = 1").await;
    let world = &rolling.world;
    for (n, slug) in ["a", "b"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.open(slug).await;
    }
    let s0 = world.shard(0).await;
    let new = rolling.binary("", "new");
    assert_eq!(rolling.start_rollout(&new, 1, &[]).await, Err("empty_orgs".to_string()), "an empty org list");
    assert_eq!(rolling.start_rollout(&new, 2, &["a", "b"]).await, Err("invalid_parallel".to_string()), "parallel above concurrency");
    assert!(world.store.rollouts().await.unwrap().is_empty(), "the refused starts wrote no row");

    let gate = Arc::new(Semaphore::new(0));
    s0.fake.state().read_only_gate = Some(Arc::clone(&gate));
    let id = rolling.start_rollout(&new, 1, &["a", "b"]).await.unwrap();
    let mut task = rolling.spawn_run();
    assert!(until(&mut task, s0.fake.read_only_came(1)).await.is_some(), "the first move begins");
    assert_eq!(moving(world, &["a", "b"]), ["a"], "one move at a time");
    gate.add_permits(1);
    assert!(until(&mut task, s0.fake.read_only_came(2)).await.is_some(), "the second move begins");
    assert_eq!(rolling.binary_of("a").await.as_deref(), Some(new.as_str()), "the binary of a changed after its move");
    assert_eq!(rolling.binary_of("b").await, None, "the binary of b changes only after its move");
    gate.add_permits(1);
    joined(task).await;

    assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Done);
    let passed = BTreeMap::from([("a".to_string(), RolloutOrgState::Passed), ("b".to_string(), RolloutOrgState::Passed)]);
    assert_eq!(rolling.org_states(id).await, passed);
    for slug in ["a", "b"] {
        assert_eq!(rolling.binary_of(slug).await.as_deref(), Some(new.as_str()));
        assert_eq!(world.operations(slug).await, [op("move", "done", true)], "{slug}");
        let generation = world.open_in(slug).unwrap_or_else(|| panic!("{slug} is open"));
        assert_ne!(generation, s0.handle.generation, "{slug} is in a shard of the new key");
    }
    let journal: Vec<String> = world.journal.lock().unwrap().clone();
    assert!(at(&journal, "s0 closed a") < at(&journal, "s0 read_only_on b"), "the move of b began after the move of a: {journal:?}");
    assert_eq!(world.violations(), Vec::<String>::new());
}

/// U5 (ruling 30, Review Focus 5): the first move reverts (the new binary fails the start of each shard): the rollout
/// is `halted` with the slug, the next org is not touched, no org stays `Moving`, and no `orgs.binary` changes. A
/// binary that was listed at the start and has the mode 0775 at its spawn is refused (`bad_path`) the same way.
#[tokio::test]
async fn u5_halt_on_first_failure() {
    for case in ["fails at start", "mode 0775 after the start"] {
        let rolling = Rolling::start("").await;
        let world = &rolling.world;
        for (n, slug) in ["a", "b"].into_iter().enumerate() {
            world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
            world.open(slug).await;
        }
        let s0 = world.shard(0).await;
        let files = world.root.join("orgs/a/data/files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("x.txt"), "a file").unwrap();
        let new = match case {
            "fails at start" => rolling.binary(FAILS_AT_START, "fails"),
            _ => rolling.binary("", "loose"),
        };
        let id = rolling.start_rollout(&new, 1, &["a", "b"]).await.unwrap();
        if case != "fails at start" {
            std::fs::set_permissions(world.root.join("bin").join(new.file_name()), std::fs::Permissions::from_mode(0o775)).unwrap();
        }
        rolling.rollouts.run_until_idle().await;
        let row = world.store.rollout(id).await.unwrap().unwrap();
        assert_eq!(row.state, RolloutState::Halted, "{case}");
        assert!(row.detail.as_deref().is_some_and(|detail| detail.contains("org a")), "{case}: the detail names the org: {row:?}");
        let states = BTreeMap::from([("a".to_string(), RolloutOrgState::Reverted), ("b".to_string(), RolloutOrgState::Pending)]);
        assert_eq!(rolling.org_states(id).await, states, "{case}");
        assert_eq!(moving(world, &["a", "b"]), Vec::<String>::new(), "{case}: no org stays Moving");
        for slug in ["a", "b"] {
            assert_eq!(rolling.binary_of(slug).await, None, "{case}: {slug} keeps its binary");
        }
        assert_eq!(world.operations("a").await, [op("move", "reverted", true)], "{case}");
        assert_eq!(world.operations("b").await, Vec::<(String, String, bool)>::new(), "{case}: b is not touched");
        assert_eq!(world.open_in("b"), Some(s0.handle.generation), "{case}: b stays in its shard");
        assert!(world.open_in("a").is_some(), "{case}: a is open again with its old binary");
        // Ruling 28 (b): the move copied files/ before the open in T, and the restore put that copy back.
        assert_eq!(std::fs::read_to_string(files.join("x.txt")).ok().as_deref(), Some("a file"), "{case}: files/ came back");
        let move_id = {
            let row = world.store.org_by_slug("a").await.unwrap().unwrap();
            world.store.operations(&row.id).await.unwrap()[0].id
        };
        let kept = world.root.join("control/deploy/a").join(format!("move-{move_id}-files")).join("x.txt");
        assert_eq!(std::fs::read_to_string(&kept).ok().as_deref(), Some("a file"), "{case}: the copy of files/ stays with the snapshot");
    }
}

/// U6 (checklist 24): a router that stops during an `active` rollout (read-only of the first move is on) resolves the
/// move row first at its next start (`kept_old`: the data did not change), and then the rollout goes on: each org is
/// closed now, so each gets the pre-open copy and the new binary. The first open of an org with a good new binary
/// opens it in a shard of the new key, and its copy goes.
#[test]
fn u6_restart_resumes() {
    let parent = Arc::new(private_dir());
    let first = runtime();
    let (id, new) = first.block_on(async {
        let rolling = Rolling::of(World::start_in(Arc::clone(&parent), true, "cap = 3\n", "").await);
        let world = &rolling.world;
        for (n, slug) in ["a", "b"].into_iter().enumerate() {
            world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
            world.open(slug).await;
        }
        let s0 = world.shard(0).await;
        s0.fake.state().read_only_gate = Some(Arc::new(Semaphore::new(0)));
        let new = rolling.binary("", "new");
        let id = rolling.start_rollout(&new, 1, &["a", "b"]).await.unwrap();
        let mut task = rolling.spawn_run();
        assert!(until(&mut task, s0.fake.read_only_came(1)).await.is_some(), "the first move began");
        assert_eq!(rolling.org_states(id).await["a"], RolloutOrgState::Running);
        (id, new)
    });
    first.shutdown_background();
    wait_stopped_children(parent.path());
    let second = runtime();
    second.block_on(async {
        let rolling = Rolling::of(World::start_in(Arc::clone(&parent), false, "cap = 3\n", "").await);
        let world = &rolling.world;
        assert_eq!(world.operations("a").await, [op("move", "kept_old", true)], "the start resolved the move row");
        assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Active, "the rollout survives the stop");
        rolling.rollouts.resume_after_start().await;
        rolling.rollouts.run_until_idle().await;
        assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Done);
        let passed = BTreeMap::from([("a".to_string(), RolloutOrgState::Passed), ("b".to_string(), RolloutOrgState::Passed)]);
        assert_eq!(rolling.org_states(id).await, passed);
        for slug in ["a", "b"] {
            assert_eq!(rolling.binary_of(slug).await.as_deref(), Some(new.as_str()), "{slug}");
        }
        let copies = |slug: &str| -> Vec<String> {
            let dir = world.root.join("control/deploy").join(slug);
            std::fs::read_dir(&dir).map_or_else(
                |_| Vec::new(),
                |entries| entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect(),
            )
        };
        assert!(copies("b").iter().any(|name| name.starts_with("upgrade-")), "b has its pre-open copy: {:?}", copies("b"));
        world.open("b").await;
        assert!(copies("b").iter().all(|name| !name.starts_with("upgrade-")), "the copy goes after the first open: {:?}", copies("b"));
        let b_ops: Vec<(String, String, bool)> = world.operations("b").await;
        assert_eq!(b_ops.last(), Some(&op("upgrade_copy", "opened", true)), "{b_ops:?}");
    });
}

/// Writes a small SQLite database with the `_meta` row of a data directory and one note at `db`.
fn small_database(db: &Path, note: &str) {
    std::fs::create_dir_all(db).unwrap();
    let conn = ferrobase_data::connection::open(db.join("data.sqlite")).unwrap();
    conn.execute_batch("CREATE TABLE _meta (key TEXT PRIMARY KEY, value INTEGER); INSERT INTO _meta VALUES ('database_id', 42); CREATE TABLE notes (text TEXT);")
        .unwrap();
    conn.execute("INSERT INTO notes VALUES (?1)", [note]).unwrap();
}

/// U7 (ruling 31): a closed org gets the pre-open copy of its databases and of `files/` in
/// `control/deploy/<slug>/upgrade-<n>/` (mode 0700), and then its new binary. Its first open with a new binary that
/// fails restores the copy, sets `orgs.binary` back and halts the rollout (an open org of the same rollout still
/// moves); the next open opens the org with its old binary.
#[tokio::test]
async fn u7_closed_org_pre_open_copy() {
    let rolling = Rolling::start("").await;
    let world = &rolling.world;
    world.ready("a", "shared", 1).await;
    world.ready("b", "shared", 2).await;
    world.open("b").await;
    let s0 = world.shard(0).await;
    small_database(&world.db("a"), "before the upgrade");
    let files = world.root.join("orgs/a/data/files");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("x.txt"), "a file").unwrap();
    let gate = Arc::new(Semaphore::new(0));
    s0.fake.state().read_only_gate = Some(Arc::clone(&gate));
    let new = rolling.binary(FAILS_AT_START, "fails");
    let id = rolling.start_rollout(&new, 1, &["a", "b"]).await.unwrap();
    let mut task = rolling.spawn_run();
    assert!(until(&mut task, s0.fake.read_only_came(1)).await.is_some(), "b moves after the copy of a");

    // The copy of a, and its new binary.
    assert_eq!(rolling.binary_of("a").await.as_deref(), Some(new.as_str()));
    let a_ops = world.operations("a").await;
    assert_eq!(a_ops, [op("upgrade_copy", "copied", true)]);
    let copy_id = {
        let row = world.store.org_by_slug("a").await.unwrap().unwrap();
        world.store.operations(&row.id).await.unwrap()[0].id
    };
    let copy = world.root.join("control/deploy/a").join(format!("upgrade-{copy_id}"));
    assert!(copy.is_dir(), "the pre-open copy is there: {}", copy.display());
    assert_eq!(mode_of(&copy), 0o700, "the copy is private");
    let copied = std::fs::read(copy.join("db/data.sqlite")).unwrap();
    let note: String = ferrobase_data::connection::open(copy.join("db/data.sqlite"))
        .unwrap()
        .query_row("SELECT text FROM notes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(note, "before the upgrade");

    // The first open fails: the copy comes back, the binary goes back, the rollout halts.
    std::fs::write(world.db("a").join("data.sqlite"), "changed after the copy").unwrap();
    std::fs::write(files.join("x.txt"), "changed").unwrap();
    assert!(world.get("a").await.is_err(), "the new binary fails the open");
    assert_eq!(std::fs::read(world.db("a").join("data.sqlite")).unwrap(), copied, "the copy came back");
    assert_eq!(std::fs::read_to_string(files.join("x.txt")).unwrap(), "a file", "files/ came back");
    assert_eq!(rolling.binary_of("a").await, None, "the binary went back");
    let row = world.store.rollout(id).await.unwrap().unwrap();
    assert_eq!(row.state, RolloutState::Halted);
    assert!(row.detail.as_deref().is_some_and(|detail| detail.contains("org a")), "{row:?}");
    assert_eq!(rolling.org_states(id).await["a"], RolloutOrgState::Reverted);
    assert_eq!(world.operations("a").await, [op("upgrade_copy", "reverted", true)]);
    assert!(copy.is_dir(), "the copy of a revert stays");

    // The twin: the next open has the old binary and opens.
    world.open("a").await;
    gate.add_permits(1);
    joined(task).await;
    assert_eq!(moving(world, &["a", "b"]), Vec::<String>::new());
}

/// U8 (ruling 32): a rollout of a binary that the helper does not list is `unknown_binary` and writes no row: a hash
/// with no file, and a file with the mode 0775. The twin: a binary that passes starts.
#[tokio::test]
async fn u8_unknown_binary_refused() {
    let rolling = Rolling::start("").await;
    let world = &rolling.world;
    world.ready("a", "shared", 1).await;
    let absent = BinaryHash::parse(&"cd".repeat(32)).unwrap();
    assert_eq!(rolling.start_rollout(&absent, 1, &["a"]).await, Err("unknown_binary".to_string()), "no file");
    let loose = rolling.binary("", "loose");
    std::fs::set_permissions(world.root.join("bin").join(loose.file_name()), std::fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(rolling.start_rollout(&loose, 1, &["a"]).await, Err("unknown_binary".to_string()), "the mode 0775");
    assert!(world.store.rollouts().await.unwrap().is_empty(), "no row");
    let good = rolling.binary("", "good");
    assert!(rolling.start_rollout(&good, 1, &["a"]).await.is_ok(), "the twin starts");
}

/// U9 (ruling 30): `revert <slug>` moves an org back to the binary that it had at the start of the rollout
/// (`from_binary`): the default binary for one org, an earlier binary of `bin/` for the other.
#[tokio::test]
async fn u9_revert() {
    let rolling = Rolling::start("").await;
    let world = &rolling.world;
    let earlier = rolling.binary("", "earlier");
    for (n, slug) in ["a", "b"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    world.store.set_binary("b", Some(earlier.as_str())).await.unwrap();
    for slug in ["a", "b"] {
        world.open(slug).await;
    }
    let new = rolling.binary("", "new");
    let id = rolling.start_rollout(&new, 1, &["a", "b"]).await.unwrap();
    rolling.rollouts.run_until_idle().await;
    assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Done);
    let before = BTreeMap::from([("a", world.open_in("a").unwrap()), ("b", world.open_in("b").unwrap())]);
    for (slug, back) in [("a", None), ("b", Some(earlier.as_str().to_string()))] {
        let answer = rolling.rollouts.revert(slug).await.unwrap();
        assert_eq!(answer["outcome"], "done", "{slug}: {answer}");
        assert_eq!(rolling.binary_of(slug).await, back, "{slug} has its binary of the start again");
        assert_ne!(world.open_in(slug), Some(before[slug]), "{slug} left the shard of the new key");
        let moves: Vec<(String, String, bool)> = world.operations(slug).await;
        assert_eq!(moves, [op("move", "done", true), op("move", "done", true)], "{slug}");
    }
    assert!(rolling.rollouts.revert("nobody").await.is_err(), "an org that is in no rollout");
}

/// The names of the entries of `dir`.
fn entries(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
}

/// I-2, M-6 and M-7 (ruling 31): the shard of the new binary starts, but it refuses the first open after a pre-open
/// copy (`open_failed`, and another code: `shard_refused`). The copy comes back, a database that the copy did not hold
/// goes (with its WAL), `orgs.binary` goes back, and the org has the event `upgrade_reverted`; the rollout is done
/// already, so it does not change. The twin: the next open has the old binary and opens.
#[tokio::test]
async fn u7_the_new_shard_refuses_the_first_open() {
    for code in ["open_failed", "migration_failed"] {
        let rolling = Rolling::start("").await;
        let world = &rolling.world;
        world.ready("a", "shared", 1).await;
        small_database(&world.db("a"), "before the upgrade");
        let new = rolling.binary("", "new");
        let id = rolling.start_rollout(&new, 1, &["a"]).await.unwrap();
        rolling.rollouts.run_until_idle().await;
        assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Done, "{code}");
        assert_eq!(world.operations("a").await, [op("upgrade_copy", "copied", true)], "{code}");
        let copy_id = {
            let row = world.store.org_by_slug("a").await.unwrap().unwrap();
            world.store.operations(&row.id).await.unwrap()[0].id
        };
        let copy = world.root.join("control/deploy/a").join(format!("upgrade-{copy_id}"));
        let copied = std::fs::read(copy.join("db/data.sqlite")).unwrap();

        // The new binary writes to the data, and makes a database that the copy does not hold.
        std::fs::write(world.db("a").join("data.sqlite"), "changed after the copy").unwrap();
        std::fs::write(world.db("a").join("logs.sqlite"), "made by the new binary").unwrap();
        std::fs::write(world.db("a").join("logs.sqlite-wal"), "a WAL of the new binary").unwrap();
        world.refuse_next_open(500, code);
        assert!(world.get("a").await.is_err(), "{code}: the shard of the new binary refuses the open");
        assert_eq!(std::fs::read(world.db("a").join("data.sqlite")).unwrap(), copied, "{code}: the copy came back");
        assert_eq!(entries(&world.db("a")), BTreeSet::from(["data.sqlite".to_string()]), "{code}: only the copied database");
        assert_eq!(rolling.binary_of("a").await, None, "{code}: the binary went back");
        assert_eq!(world.operations("a").await, [op("upgrade_copy", "reverted", true)], "{code}");
        let row = world.store.org_by_slug("a").await.unwrap().unwrap();
        let reverted = world.store.last_event(&row.id, "upgrade_reverted").await.unwrap();
        assert!(reverted.is_some_and(|event| event.detail.is_some()), "{code}: the org has the event of the revert");
        assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Done, "{code}: a done rollout stays done");

        // The twin: the old binary opens.
        world.open("a").await;
    }
}

/// I-1: a halt and a resume during a batch start a second run while the first run waits on its step. The second run
/// waits for the first one: the rollout takes one batch at a time (one org moves at a time with `parallel` 1), and
/// each org has one step.
#[tokio::test]
async fn u10_one_run_at_a_time() {
    let rolling = Rolling::start("concurrency = 2").await;
    let world = &rolling.world;
    let slugs = ["a", "b", "c"];
    for (n, slug) in slugs.into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
        world.open(slug).await;
    }
    let s0 = world.shard(0).await;
    let gate = Arc::new(Semaphore::new(0));
    s0.fake.state().read_only_gate = Some(Arc::clone(&gate));
    let new = rolling.binary("", "new");
    let id = rolling.start_rollout(&new, 1, &slugs).await.unwrap();
    let mut first = rolling.spawn_run();
    assert!(until(&mut first, s0.fake.read_only_came(1)).await.is_some(), "the move of a begins");
    rolling.rollouts.halt().await.unwrap();
    rolling.rollouts.resume().await.unwrap();
    let mut waits = rolling.rollouts.run_waits();
    let second = rolling.spawn_run();
    let raced = moves_guarded(async {
        tokio::select! {
            _ = waits.wait_for(|count| *count >= 1) => false,
            () = s0.fake.read_only_came(2) => true,
        }
    })
    .await;
    assert!(!raced, "the second run took an org while the first run moved a");
    gate.add_permits(slugs.len());
    joined(first).await;
    joined(second).await;

    assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Done);
    let passed: BTreeMap<String, RolloutOrgState> = slugs.iter().map(|slug| ((*slug).to_string(), RolloutOrgState::Passed)).collect();
    assert_eq!(rolling.org_states(id).await, passed);
    for slug in slugs {
        assert_eq!(world.operations(slug).await, [op("move", "done", true)], "{slug} has one step");
    }
    let journal: Vec<String> = world.journal.lock().unwrap().clone();
    assert!(at(&journal, "s0 closed a") < at(&journal, "s0 read_only_on b"), "b moved after a: {journal:?}");
    assert!(at(&journal, "s0 closed b") < at(&journal, "s0 read_only_on c"), "c moved after b: {journal:?}");
}

/// M-10 and M-11: an explicit org list with an org that is not `active` is refused (`org_not_active`) and writes no
/// row; its twin starts. An org that has the binary already passes with no step. An org that is archived during the
/// rollout is `failed` with no step, and the rollout goes on. An org that is suspended during the rollout still gets
/// its step (N-4) and passes.
#[tokio::test]
async fn u11_the_orgs_of_a_rollout() {
    let rolling = Rolling::start("").await;
    let world = &rolling.world;
    for (n, slug) in ["a", "b", "c", "d"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    let new = rolling.binary("", "new");
    world.store.set_status("c", OrgStatus::Suspended).await.unwrap();
    assert_eq!(rolling.start_rollout(&new, 1, &["a", "c"]).await, Err("org_not_active".to_string()), "a suspended org");
    assert!(world.store.rollouts().await.unwrap().is_empty(), "the refused start wrote no row");
    world.store.set_status("c", OrgStatus::Active).await.unwrap();
    world.store.set_binary("b", Some(new.as_str())).await.unwrap();
    let id = rolling.start_rollout(&new, 1, &["a", "b", "c", "d"]).await.unwrap();
    world.store.set_status("c", OrgStatus::Archived).await.unwrap();
    world.store.set_status("d", OrgStatus::Suspended).await.unwrap();
    rolling.rollouts.run_until_idle().await;

    assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Done);
    let states = BTreeMap::from([
        ("a".to_string(), RolloutOrgState::Passed),
        ("b".to_string(), RolloutOrgState::Passed),
        ("c".to_string(), RolloutOrgState::Failed),
        ("d".to_string(), RolloutOrgState::Passed),
    ]);
    assert_eq!(rolling.org_states(id).await, states);
    assert_eq!(world.operations("a").await, [op("upgrade_copy", "copied", true)], "a has its step");
    assert_eq!(world.operations("b").await, Vec::<(String, String, bool)>::new(), "b has the binary: no step");
    assert_eq!(world.operations("c").await, Vec::<(String, String, bool)>::new(), "c is archived: no step");
    assert_eq!(rolling.binary_of("c").await, None, "c keeps its binary");
    assert_eq!(world.operations("d").await, [op("upgrade_copy", "copied", true)], "d is suspended: it has its step");
    assert_eq!(rolling.binary_of("d").await.as_deref(), Some(new.as_str()), "d has the new binary");
}

/// N-3 (I-1): in a batch of two, the write of `running` for the second org fails (a trigger of the store file, with no
/// seam in the router). The step of the first org started already: the run waits for it and writes its state, and then
/// ends. The second org stays `pending`, and the rollout stays `active` (no halt). The twin: with no trigger, the next
/// run takes the second org.
#[tokio::test]
async fn u13_a_failed_write_of_running_waits_for_the_started_steps() {
    let rolling = Rolling::start("concurrency = 2").await;
    let world = &rolling.world;
    for (n, slug) in ["a", "b"].into_iter().enumerate() {
        world.ready(slug, "shared", u8::try_from(n).unwrap() + 1).await;
    }
    let new = rolling.binary("", "new");
    let id = rolling.start_rollout(&new, 2, &["a", "b"]).await.unwrap();
    let conn = ferrobase_data::connection::open(world.parent.path().join("router.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER test_fail_running BEFORE UPDATE OF state ON rollout_orgs
         WHEN NEW.state = 'running' AND EXISTS (SELECT 1 FROM rollout_orgs WHERE state = 'running')
         BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
    )
    .unwrap();
    rolling.rollouts.run_until_idle().await;
    let states = BTreeMap::from([("a".to_string(), RolloutOrgState::Passed), ("b".to_string(), RolloutOrgState::Pending)]);
    assert_eq!(rolling.org_states(id).await, states, "the started step of a ended and has its state");
    assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Active, "no halt");
    assert_eq!(world.operations("a").await, [op("upgrade_copy", "copied", true)]);
    assert_eq!(world.operations("b").await, Vec::<(String, String, bool)>::new(), "b has no step");

    conn.execute_batch("DROP TRIGGER test_fail_running").unwrap();
    rolling.rollouts.run_until_idle().await;
    assert_eq!(world.store.rollout(id).await.unwrap().unwrap().state, RolloutState::Done, "the twin");
    assert_eq!(rolling.org_states(id).await["b"], RolloutOrgState::Passed);
}

/// I-3 (ruling 31): after a pre-open copy, the first open is an open of an operation (an op open, and the open of the
/// org's own package operation). That open checks the new binary: the copy ends `opened`, so a later failed open does
/// not put the copy over the writes after the first open.
#[tokio::test]
async fn u12_an_open_of_an_operation_ends_the_copy() {
    for case in ["op", "own operation"] {
        let rolling = Rolling::start("").await;
        let world = &rolling.world;
        world.ready("a", "shared", 1).await;
        small_database(&world.db("a"), "before the upgrade");
        let new = rolling.binary("", "new");
        rolling.start_rollout(&new, 1, &["a"]).await.unwrap();
        rolling.rollouts.run_until_idle().await;
        assert_eq!(world.operations("a").await, [op("upgrade_copy", "copied", true)], "{case}");
        {
            let hold = world.lifecycle.hold("a").await;
            if case == "op" {
                hold.open().await.unwrap();
            } else {
                let row = world.store.org_by_slug("a").await.unwrap().unwrap();
                let id = world.store.start_operation(&row.id, "package", world.timer.now_ms()).await.unwrap();
                hold.open_in_operation().await.unwrap();
                world.store.end_operation(id, "done", world.timer.now_ms(), None).await.unwrap();
            }
            std::fs::write(world.db("a").join("data.sqlite"), "written after the first open").unwrap();
            hold.close().await.unwrap();
        }
        let ops = world.operations("a").await;
        assert_eq!(ops.first(), Some(&op("upgrade_copy", "opened", true)), "{case}: the open of the operation ended the copy: {ops:?}");

        // A later open that fails keeps the writes.
        world.refuse_next_open(500, "open_failed");
        if let Some(index) = world.started().checked_sub(1) {
            world.shard(index).await.fake.state().refuse_open.insert("a".to_string(), (500, "open_failed".to_string()));
        }
        assert!(world.get("a").await.is_err(), "{case}: the open fails");
        let data = std::fs::read_to_string(world.db("a").join("data.sqlite")).unwrap();
        assert_eq!(data, "written after the first open", "{case}: the writes stay");
        assert_eq!(rolling.binary_of("a").await.as_deref(), Some(new.as_str()), "{case}: the org keeps the new binary");
    }
}

/// N-2 (the ruling of I-3): after a pre-open copy, the open of the org's own package operation fails (here the shard
/// refuses it, as a failed migration of a new package does). That is a verdict on the binary too: the copy comes back,
/// the org has its old binary, the rollout halts, and the org has the event `upgrade_reverted`.
#[tokio::test]
async fn u12_a_failed_open_of_an_operation_reverts_the_copy() {
    let rolling = Rolling::start("").await;
    let world = &rolling.world;
    world.ready("a", "shared", 1).await;
    small_database(&world.db("a"), "before the upgrade");
    let new = rolling.binary("", "new");
    let id = rolling.start_rollout(&new, 1, &["a"]).await.unwrap();
    // The step of the rollout for a, with no run: the rollout stays active until the first open.
    world.lifecycle.upgrade_org("a", Some(new.clone()), Some(id)).await.unwrap();
    assert_eq!(world.operations("a").await, [op("upgrade_copy", "copied", true)]);
    let row = world.store.org_by_slug("a").await.unwrap().unwrap();
    let hold = world.lifecycle.hold("a").await;
    let package = world.store.start_operation(&row.id, "package", world.timer.now_ms()).await.unwrap();
    std::fs::write(world.db("a").join("data.sqlite"), "written by the package command").unwrap();
    world.refuse_next_open(500, "migration_failed");
    assert!(hold.open_in_operation().await.is_err(), "the shard refuses the open of the operation");
    world.store.end_operation(package, "restored", world.timer.now_ms(), None).await.unwrap();
    drop(hold);

    let copy_id = world.store.operations(&row.id).await.unwrap()[0].id;
    let copied = std::fs::read(world.root.join("control/deploy/a").join(format!("upgrade-{copy_id}")).join("db/data.sqlite")).unwrap();
    assert!(std::fs::read(world.db("a").join("data.sqlite")).unwrap() == copied, "the copy came back");
    assert_eq!(rolling.binary_of("a").await, None, "the org has its old binary");
    assert_eq!(world.operations("a").await.first(), Some(&op("upgrade_copy", "reverted", true)));
    assert!(world.store.last_event(&row.id, "upgrade_reverted").await.unwrap().is_some(), "the event of the revert");
    let rollout = world.store.rollout(id).await.unwrap().unwrap();
    assert_eq!(rollout.state, RolloutState::Halted, "the rollout halts at a");
    assert!(rollout.detail.as_deref().is_some_and(|detail| detail.contains("org a")), "{rollout:?}");
}

/// V-E1 of Task 10 (ruling 28 (b)): a move of a real org between the shards of two keys (two binaries: the
/// `ferrobase` binary and a copy of it with other bytes at its end). A row written before the move is readable after
/// it, a write after it passes, and `orgs.binary` names the new binary.
#[tokio::test]
async fn u_e1_real_move_to_another_binary() {
    // The `warn` and `error` lines of the router name the cause when the move does not end `done`.
    let capture = ferrobase_testlog::Capturing::start();
    let scene = crate::end_to_end::scene(OrgOpsMode::Direct).await;
    let world = &scene.world;
    let row = crate::end_to_end::write_note(world, "a1", "before-bin").await;
    let source = crate::end_to_end::handle_of(world, "a1");
    // The copy goes by the disk, not by the memory of the test process: the binary is large.
    let staged = world.root.parent().unwrap().join("another-ferrobase");
    std::fs::copy(crate::common::ferrobase_bin(), &staged).unwrap();
    std::fs::OpenOptions::new().append(true).open(&staged).unwrap().write_all(b"\n# another binary of the rollout test\n").unwrap();
    let (mut digest, mut reader, mut chunk) = (sha2::Sha256::new(), std::fs::File::open(&staged).unwrap(), vec![0u8; 1 << 20]);
    loop {
        let read = reader.read(&mut chunk).unwrap();
        if read == 0 {
            break;
        }
        digest.update(&chunk[..read]);
    }
    let hash = BinaryHash::of_bytes(&<[u8; 32]>::try_from(digest.finalize().as_slice()).unwrap());
    let file = world.root.join("bin").join(hash.file_name());
    std::fs::rename(&staged, &file).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
    let moved = moves_guarded(world.lifecycle.move_org("a1", Target::Binary(Some(hash.clone())))).await;
    let lines: Vec<String> = capture
        .all()
        .into_iter()
        .filter(|event| event.level <= tracing::Level::WARN)
        .map(|event| format!("{} {} {:?}", event.level, event.message, event.fields))
        .collect();
    assert_eq!(moved, Ok(MoveOutcome::Done), "the warn and error lines: {lines:#?}");
    let target = crate::end_to_end::handle_of(world, "a1");
    assert_ne!(target.name, source.name, "a shard of another key");
    assert_eq!(world.store.org_by_slug("a1").await.unwrap().unwrap().binary.as_deref(), Some(hash.as_str()));
    let (_, rows) = crate::end_to_end::watch(&scene, "a1").await;
    assert_eq!(rows, BTreeSet::from([row]), "the new binary reads the row of the old one");
    crate::end_to_end::write_note(world, "a1", "after-bin").await;
}
