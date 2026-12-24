//! The build identity: the env rules, the HEAD commit read from the files of `.git`, and the commit of each package.
//! The env is a parameter; no test changes the environment of the process.
#![cfg(unix)]
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
};

use ferrobase_build::{CommitSource, GIT_SMALL_CAP, IdentityEnv, IdentityPackage, PACKED_REFS_CAP, git_head, read_build_identity};
use ferrobase_data::PackageBuild;

const A: &str = "0123456789abcdef0123456789abcdef01234567";
const B64: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

/// Writes `text` to `<root>/<rel>`, with its parent directories.
fn file(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Writes `<root>/.git/HEAD`.
fn repo(root: &Path, head: &str) {
    file(root, ".git/HEAD", head);
}

fn pkg(name: &str, commit: CommitSource) -> IdentityPackage {
    IdentityPackage { name: name.into(), version: "1.0.0".into(), commit }
}

fn env_commit(value: impl Into<OsString>) -> IdentityEnv {
    IdentityEnv { build_commit: Some(value.into()), source_date_epoch: None }
}

fn env_epoch(value: impl Into<OsString>) -> IdentityEnv {
    IdentityEnv { build_commit: None, source_date_epoch: Some(value.into()) }
}

/// A repository at `root` whose HEAD is the branch `main`, a loose ref of `A`.
fn good_repo(root: &Path) {
    repo(root, "ref: refs/heads/main\n");
    file(root, ".git/refs/heads/main", &format!("{A}\n"));
}

#[test]
fn a_branch_head_is_its_loose_ref() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().join("r");
    good_repo(&root);
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    assert_eq!(git_head(&root), Some(A.into()));
    assert_eq!(git_head(&root.join("a/b")), Some(A.into()));
}

#[test]
fn a_packed_ref_is_read_when_no_loose_ref_exists() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().join("r");
    repo(&root, "ref: refs/heads/main\n");
    file(
        &root,
        ".git/packed-refs",
        &format!("# pack-refs with: peeled fully-peeled sorted\n{B64} refs/heads/other\n{A} refs/heads/main\n^{B64}\n"),
    );
    assert_eq!(git_head(&root), Some(A.into()));
    // An annotated tag and its peeled line before the ref: the `^` line is skipped.
    file(&root, ".git/packed-refs", &format!("{B64} refs/tags/v1\n^{B64}\n{A} refs/heads/main\n"));
    assert_eq!(git_head(&root), Some(A.into()));
}

#[test]
fn a_dir_with_no_git_has_the_commit_of_the_repository_above_or_none() {
    let dir = ferrobase_testlog::private_tempdir();
    let case = dir.path().join("case");
    std::fs::create_dir_all(&case).unwrap();
    repo(dir.path(), B64);
    assert_eq!(git_head(&case), Some(B64.into()));
    // A `.git` link above stops the walk, so no directory outside the tempdir is read.
    std::fs::rename(dir.path().join(".git"), dir.path().join("real-git")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("real-git"), dir.path().join(".git")).unwrap();
    assert_eq!(git_head(&case), None);
}

#[test]
fn a_detached_head_is_its_hex() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().join("r");
    repo(&root, &format!("{A}\n"));
    assert_eq!(git_head(&root), Some(A.into()));
    repo(&root, B64);
    assert_eq!(git_head(&root), Some(B64.into()));
}

#[test]
fn a_worktree_reads_its_head_and_the_common_refs() {
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path();
    good_repo(&root.join("main"));
    file(root, "main/.git/refs/heads/main", &format!("{B64}\n"));
    file(root, "main/.git/packed-refs", &format!("# pack-refs with: peeled fully-peeled sorted\n{A} refs/heads/feature\n^{B64}\n"));
    file(root, "main/.git/worktrees/wt/HEAD", "ref: refs/heads/feature\n");
    file(root, "main/.git/worktrees/wt/commondir", "../..\n");
    file(root, "wt/.git", "gitdir: ../main/.git/worktrees/wt\n");
    assert_eq!(git_head(&root.join("wt")), Some(A.into()));
    assert_eq!(git_head(&root.join("main")), Some(B64.into()));
}

#[test]
fn a_linked_package_has_the_commit_of_its_own_repository() {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    let sibling = dir.path().join("sibling");
    repo(&app, &format!("{A}\n"));
    repo(&sibling, &format!("{B64}\n"));
    std::fs::create_dir_all(sibling.join("notes")).unwrap();
    std::fs::create_dir_all(app.join("packages")).unwrap();
    std::os::unix::fs::symlink(sibling.join("notes"), app.join("packages/notes")).unwrap();
    let id =
        read_build_identity(&app, &[pkg("notes", CommitSource::Repository(app.join("packages/notes")))], &IdentityEnv::default(), "9.9.9")
            .unwrap();
    assert_eq!((id.app.commit.as_deref(), id.packages["notes"].commit.as_deref()), (Some(A), Some(B64)));
}

/// One way to break the good repository at the path given.
type Break = fn(&Path);

fn bad_cases() -> Vec<(&'static str, Break)> {
    fn head(case: &Path, text: &str) {
        file(case, ".git/HEAD", text);
    }
    fn main_ref(case: &Path, text: &str) {
        file(case, ".git/refs/heads/main", text);
    }
    vec![
        ("a .git that is a link", |case| {
            std::fs::rename(case.join(".git"), case.join("real-git")).unwrap();
            std::os::unix::fs::symlink(case.join("real-git"), case.join(".git")).unwrap();
        }),
        ("a HEAD that is a link", |case| {
            file(case, ".git/HEAD.real", "ref: refs/heads/main\n");
            std::fs::remove_file(case.join(".git/HEAD")).unwrap();
            std::os::unix::fs::symlink(case.join(".git/HEAD.real"), case.join(".git/HEAD")).unwrap();
        }),
        ("a HEAD that is a directory", |case| {
            std::fs::remove_file(case.join(".git/HEAD")).unwrap();
            std::fs::create_dir(case.join(".git/HEAD")).unwrap();
        }),
        ("a HEAD that is a FIFO", |case| {
            std::fs::remove_file(case.join(".git/HEAD")).unwrap();
            nix::unistd::mkfifo(&case.join(".git/HEAD"), nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR).unwrap();
        }),
        ("a HEAD over the cap", |case| {
            let pad = usize::try_from(GIT_SMALL_CAP).unwrap() + 1 - A.len();
            head(case, &format!("{A}{}", "\n".repeat(pad)));
        }),
        ("a ref that leaves refs/", |case| {
            file(case, "x", A);
            head(case, "ref: refs/../../x\n");
        }),
        ("a ref part that starts with a dot", |case| {
            file(case, ".git/refs/heads/.x", A);
            head(case, "ref: refs/heads/.x\n");
        }),
        ("a ref part that ends with .lock", |case| {
            file(case, ".git/refs/heads/x.lock", A);
            head(case, "ref: refs/heads/x.lock\n");
        }),
        ("a ref outside refs/", |case| {
            file(case, ".git/heads/main", A);
            head(case, "ref: heads/main\n");
        }),
        ("a loose ref that is a ref", |case| {
            file(case, ".git/refs/heads/other", A);
            main_ref(case, "ref: refs/heads/other\n");
        }),
        ("upper-case hex", |case| main_ref(case, &A.to_uppercase())),
        ("39 hex", |case| main_ref(case, &A[..39])),
        ("an unborn branch", |case| std::fs::remove_file(case.join(".git/refs/heads/main")).unwrap()),
        ("a packed-refs over the cap", |case| {
            std::fs::remove_file(case.join(".git/refs/heads/main")).unwrap();
            let line = "# pad\n";
            let lines = usize::try_from(PACKED_REFS_CAP).unwrap() / line.len() + 1;
            file(case, ".git/packed-refs", &format!("{}{A} refs/heads/main\n", line.repeat(lines)));
        }),
        ("a packed-refs line over 4 KiB", |case| {
            std::fs::remove_file(case.join(".git/refs/heads/main")).unwrap();
            file(case, ".git/packed-refs", &format!("#{}\n{A} refs/heads/main\n", "x".repeat(4096)));
        }),
        ("a .git file whose gitdir is missing", |case| {
            std::fs::remove_dir_all(case.join(".git")).unwrap();
            file(case, ".git", "gitdir: missing\n");
        }),
    ]
}

#[test]
fn a_bad_repository_gives_no_commit() {
    let names: BTreeSet<&str> = bad_cases().iter().map(|(name, _)| *name).collect();
    assert_eq!(names.len(), bad_cases().len(), "two cases share a name");
    for (name, break_it) in bad_cases() {
        let dir = ferrobase_testlog::private_tempdir();
        // A repository above the case: a bad `.git` of the case stops the walk, so its commit must never show.
        repo(dir.path(), B64);
        let case: PathBuf = dir.path().join("case");
        good_repo(&case);
        assert_eq!(git_head(&case), Some(A.into()), "{name}: the good repository");
        break_it(&case);
        assert_eq!(git_head(&case), None, "{name}");
    }
}

#[test]
fn the_env_wins_and_bad_env_values_are_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    repo(&app, B64);
    let id = read_build_identity(&app, &[], &env_commit(A), "1").unwrap();
    assert_eq!(id.app.commit.as_deref(), Some(A));
    for (value, built_at) in [("1700000000", 1_700_000_000_000_u64), ("0", 0), ("253402300799", 253_402_300_799_000)] {
        let id = read_build_identity(&app, &[], &env_epoch(value), "1").unwrap();
        assert_eq!(id.app.built_at, Some(built_at), "{value}");
        assert_eq!(id.app.commit.as_deref(), Some(B64), "{value}");
    }

    let non_hex = "z".repeat(40);
    let long = format!("{A}0");
    let upper = A.to_uppercase();
    let newline = format!("{A}\n");
    for bad in ["", "abc", &A[..39], &long, &upper, &newline, &non_hex] {
        let error = read_build_identity(&app, &[], &env_commit(bad), "1").unwrap_err();
        assert_eq!(error.code(), "invalid_build_commit", "{bad:?}");
        assert!(error.to_string().contains("FERROBASE_BUILD_COMMIT"), "{error}");
        assert!(bad.is_empty() || !error.to_string().contains(bad), "{error}");
    }
    for bad in ["", "-1", "+1", " 1", "1.5", "1e3", "253402300800", "9999999999999"] {
        let error = read_build_identity(&app, &[], &env_epoch(bad), "1").unwrap_err();
        assert_eq!(error.code(), "invalid_source_date_epoch", "{bad:?}");
        assert!(error.to_string().contains("SOURCE_DATE_EPOCH"), "{error}");
    }
    let not_utf8 = OsStr::from_bytes(b"\xff").to_os_string();
    let error = read_build_identity(&app, &[], &env_commit(not_utf8.clone()), "1").unwrap_err();
    assert_eq!(error.code(), "invalid_build_commit");
    let error = read_build_identity(&app, &[], &env_epoch(not_utf8), "1").unwrap_err();
    assert_eq!(error.code(), "invalid_source_date_epoch");
}

#[test]
fn each_package_gets_its_version_and_commit_and_no_wall_clock_is_read() {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    repo(&app, A);
    std::fs::create_dir_all(app.join("packages/local")).unwrap();
    file(&app, "node_modules/npm/package.json", &format!(r#"{{"name": "npm", "version": "2.0.0", "gitHead": "{B64}"}}"#));
    file(&app, "node_modules/npmbad/package.json", r#"{"name": "npmbad", "gitHead": "HEAD"}"#);
    file(&app, "node_modules/npmnone/package.json", r#"{"name": "npmnone"}"#);
    let packages = [
        pkg("local", CommitSource::Repository(app.join("packages/local"))),
        IdentityPackage { name: "npm".into(), version: "2.0.0".into(), commit: CommitSource::PackageJson(app.join("node_modules/npm")) },
        pkg("npmbad", CommitSource::PackageJson(app.join("node_modules/npmbad"))),
        pkg("npmnone", CommitSource::PackageJson(app.join("node_modules/npmnone"))),
        pkg("rust", CommitSource::None),
    ];
    let id = read_build_identity(&app, &packages, &IdentityEnv::default(), "9.9.9").unwrap();
    let keys: BTreeSet<&str> = id.packages.keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["local", "npm", "npmbad", "npmnone", "rust"]));
    assert_eq!(id.packages["local"], PackageBuild { commit: Some(A.into()), version: "1.0.0".into() });
    assert_eq!(id.packages["npm"], PackageBuild { commit: Some(B64.into()), version: "2.0.0".into() });
    assert_eq!(
        (id.packages["npmbad"].commit.clone(), id.packages["npmnone"].commit.clone(), id.packages["rust"].commit.clone()),
        (None, None, None)
    );
    assert_eq!(id.server.version, "9.9.9");
    assert_eq!(id.app.built_at, None);
    assert_eq!(id, read_build_identity(&app, &packages, &IdentityEnv::default(), "9.9.9").unwrap());
    assert_eq!(serde_json::to_value(&id).unwrap()["app"], serde_json::json!({"builtAt": null, "commit": A}));
}
