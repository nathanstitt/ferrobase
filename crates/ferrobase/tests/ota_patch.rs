//! `ferrobase ota patch`, `ferrobase ota embed` and the patch check of `ferrobase fingerprint` (spec sections 6, 9, 10
//! and 12; plan Task 16): the real binary on the example app (One as published), on the native e2e fixture (One with
//! the patch), and on stand-in apps that the test writes.
use crate::common;
use crate::ota_support;

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::{EXAMPLE, ferrobase};
use ferrobase::ota::patch::{LAUNCHERS, LOCK, MARKER, ONE_VERSION, PATCH, PATCH_FILE};
use ferrobase_build::IosLinkSet;
use ferrobase_build::fixture_lock::{NativeFixture, native_fixture};
use ota_support::{plain_bundle, write_manifest};
use serde_json::Value;
use sha2::{Digest, Sha256};

const FINGERPRINT: &str = "5e9a21c0075632d98638";

/// The native e2e fixture: its `node_modules/one` has the patch. It holds the lock of that tree while it lives.
fn fixture() -> NativeFixture {
    native_fixture()
}

/// The example app: its `node_modules/one` is One as published.
fn example() -> PathBuf {
    let dir = PathBuf::from(EXAMPLE);
    installed(&dir);
    dir
}

/// Fails with the command to run when `dir` has no installed One.
fn installed(dir: &Path) {
    assert!(
        dir.join("node_modules/one/package.json").is_file(),
        "{} has no node_modules/one: run pnpm install --frozen-lockfile in {}",
        dir.display(),
        dir.display()
    );
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn run(args: &[&str]) -> Output {
    ferrobase(args).output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

/// The one JSON object of stdout.
fn json(output: &Output) -> Value {
    let out = stdout(output);
    assert_eq!(out.lines().count(), 1, "one line: {out:?} (stderr {})", stderr(output));
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out:?}"))
}

/// The error code of a failed `--json` command (exit 1).
fn error_code(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1), "stdout {} stderr {}", stdout(output), stderr(output));
    json(output)["error"]["code"].as_str().unwrap().to_string()
}

fn sha256(path: &Path) -> String {
    Sha256::digest(std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).iter().map(|b| format!("{b:02x}")).collect()
}

/// The lines of the lock after its first: (path, published SHA-256, patched SHA-256).
fn lock_entries() -> Vec<(&'static str, &'static str, &'static str)> {
    let entries: Vec<_> = LOCK
        .lines()
        .skip(1)
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 3, "{line:?}");
            (fields[0], fields[1], fields[2])
        })
        .collect();
    assert_eq!(entries.len(), 11, "the lock has the eleven files of the patch");
    entries
}

/// A stand-in app in `dir` whose packages are the files `packages` (name, version), each with only a `package.json`.
fn stand_in_app(dir: &Path, packages: &[(&str, &str)]) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("package.json"), r#"{"name":"stand-in"}"#).unwrap();
    for (name, version) in packages {
        let package = dir.join("node_modules").join(name);
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("package.json"), format!(r#"{{"name":"{name}","version":"{version}"}}"#)).unwrap();
        if *name == "react-native" {
            // The Hermes version, which the fingerprint of a binary reads.
            let hermes = package.join("sdks/hermes-engine");
            std::fs::create_dir_all(&hermes).unwrap();
            std::fs::write(hermes.join("version.properties"), "HERMES_VERSION_NAME=260318099.0.4\n").unwrap();
        }
    }
}

/// An app in `dir` with the fixture's `package.json` and its `node_modules` (One with the patch), and no `ios/` files:
/// the test writes them. The result holds the lock of the fixture's `node_modules`: keep it while the app is used.
fn patched_app(dir: &Path) -> NativeFixture {
    let fixture = fixture();
    std::fs::create_dir_all(dir).unwrap();
    std::fs::copy(fixture.join("package.json"), dir.join("package.json")).unwrap();
    std::os::unix::fs::symlink(fixture.join("node_modules").canonicalize().unwrap(), dir.join("node_modules")).unwrap();
    fixture
}

/// A plain JavaScript bundle of `platform` in `<work>/<label>`.
fn bundle(work: &Path, label: &str, platform: &str, fingerprint: Option<&str>) -> (PathBuf, ferrobase_build::NativeManifest) {
    let dir = work.join(label);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = plain_bundle(&dir, platform, fingerprint, label);
    (dir, manifest)
}

/// The fingerprint of the app's binary (`ferrobase fingerprint`): release, or debug.
fn binary_value(app: &Path, platform: ferrobase_build::Platform, debug: bool) -> String {
    let version = ferrobase_build::BYTECODE_VERSION;
    let found = if debug {
        ferrobase_build::debug_fingerprint(app, platform, version)
    } else {
        ferrobase_build::fingerprint(app, platform, version)
    };
    found.unwrap_or_else(|e| panic!("the fingerprint of {}: {e}", app.display())).value
}

/// An iOS bundle of `fingerprint` whose `iosLinkSet` has `groups` and `frameworks`.
fn ios_bundle(work: &Path, label: &str, fingerprint: &str, groups: &[&str], frameworks: &[&str]) -> PathBuf {
    let (dir, mut manifest) = bundle(work, label, "ios", Some(fingerprint));
    manifest.ios_link_set = Some(IosLinkSet::new(groups.iter().map(ToString::to_string), frameworks.iter().map(ToString::to_string)));
    write_manifest(&dir, &manifest);
    dir
}

/// The compiled output of `pod install` in the app: One's release xcconfig with the flags of `groups` (and one flag of
/// a group that the catalog does not have, which One's `compiledGroups` leaves out), and the SDK bindings' xcconfig
/// with `frameworks` (none: no such file).
fn pods(app: &Path, groups: &[&str], frameworks: Option<&[&str]>) {
    let support = app.join("ios/Pods/Target Support Files");
    std::fs::create_dir_all(support.join("One")).unwrap();
    let flags: Vec<String> = groups.iter().map(|g| format!("ONE_GROUP_{}", g.to_uppercase())).collect();
    std::fs::write(
        support.join("One/One.release.xcconfig"),
        format!(
            "CONFIGURATION_BUILD_DIR = ${{PODS_CONFIGURATION_BUILD_DIR}}/One\nSWIFT_ACTIVE_COMPILATION_CONDITIONS = $(inherited) {} ONE_GROUP_NOT_A_GROUP\nSWIFT_VERSION = 5.0\n",
            flags.join(" ")
        ),
    )
    .unwrap();
    // A debug xcconfig with every group: a release record must not read it.
    std::fs::write(
        support.join("One/One.debug.xcconfig"),
        "SWIFT_ACTIVE_COMPILATION_CONDITIONS = $(inherited) ONE_GROUP_MEDIA ONE_GROUP_MAPS ONE_GROUP_WALLET\n",
    )
    .unwrap();
    if let Some(frameworks) = frameworks {
        std::fs::create_dir_all(support.join("OneSDKBindings")).unwrap();
        std::fs::write(
            support.join("OneSDKBindings/OneSDKBindings.release.xcconfig"),
            format!("OTHER_LDFLAGS = $(inherited)\nONE_IOS_SDK_FRAMEWORKS = {}\n", frameworks.join(" ")),
        )
        .unwrap();
    }
}

/// The app's `ios/one-link-set.json`, as `one prebuild` writes it.
fn link_set_file(app: &Path, groups: &[&str], frameworks: &[&str]) {
    std::fs::create_dir_all(app.join("ios")).unwrap();
    std::fs::write(app.join("ios/one-link-set.json"), serde_json::json!({"groups": groups, "frameworks": frameworks}).to_string()).unwrap();
}

#[test]
fn the_lock_holds_the_hashes_of_the_published_files() {
    let one = example().join("node_modules/one");
    assert_eq!(LOCK.lines().next(), Some(format!("one {ONE_VERSION}").as_str()));
    assert_eq!(ONE_VERSION, "2.24.0");
    let package: Value = serde_json::from_slice(&std::fs::read(one.join("package.json")).unwrap()).unwrap();
    assert_eq!(package["version"], ONE_VERSION);
    for (path, published, _) in lock_entries() {
        assert_eq!(sha256(&one.join(path)), published, "{path} of the published one");
    }
}

#[test]
fn the_fixture_has_the_embedded_patch() {
    let fixture = fixture();
    assert!(std::fs::read(fixture.join(PATCH_FILE)).unwrap() == PATCH.as_bytes(), "{PATCH_FILE} of the fixture is not the embedded patch");
    let one = fixture.join("node_modules/one");
    for (path, _, patched) in lock_entries() {
        assert_eq!(sha256(&one.join(path)), patched, "{path} of the fixture's one");
    }
    assert_eq!(LAUNCHERS.len(), 2);
    for launcher in LAUNCHERS {
        let code = std::fs::read_to_string(one.join(launcher)).unwrap();
        assert!(code.lines().any(|line| line.trim() == MARKER), "{launcher} has no line {MARKER}");
    }
}

/// The patch changes the files of the lock and no other (spec section 10: the two launcher files, and the three copies
/// each of One's link-set analysis, its plugin and its member rewrite). Each launcher is one of them.
#[test]
fn the_patch_changes_the_files_of_the_lock_only() {
    let changed: Vec<&str> = PATCH
        .lines()
        .filter_map(|line| line.strip_prefix("diff --git "))
        .map(|rest| {
            let (a, b) = rest.split_once(' ').unwrap();
            let path = a.strip_prefix("a/").unwrap();
            assert_eq!(b.strip_prefix("b/"), Some(path), "{rest}");
            path
        })
        .collect();
    let mut locked: Vec<&str> = lock_entries().iter().map(|(path, _, _)| *path).collect();
    let mut sorted = changed.clone();
    sorted.sort_unstable();
    locked.sort_unstable();
    assert_eq!(sorted, locked);
    for launcher in LAUNCHERS {
        assert!(changed.contains(&launcher), "the patch does not change {launcher}");
    }
}

#[test]
fn ota_patch_writes_the_file_and_prints_the_lines() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    let output = run(&["ota", "patch", "--app", text(&app)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "patchedDependencies:\n    one@2.24.0: patches/one@2.24.0.patch\nadd these lines to pnpm-workspace.yaml and run pnpm install\n"
    );
    let file = app.join("patches/one@2.24.0.patch");
    assert!(std::fs::read(&file).unwrap() == PATCH.as_bytes(), "the written patch is not the embedded one");
    let inode = std::fs::metadata(&file).unwrap().ino();

    let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        json(&output),
        serde_json::json!({"patch": "patches/one@2.24.0.patch", "patchedDependencies": {"one@2.24.0": "patches/one@2.24.0.patch"}})
    );
    assert_eq!(std::fs::metadata(&file).unwrap().ino(), inode, "a second run wrote the file again");

    // A file with other bytes is written again.
    std::fs::write(&file, old_owned_section(ANDROID_LAUNCHER)).unwrap();
    assert_eq!(run(&["ota", "patch", "--app", text(&app)]).status.code(), Some(0));
    assert!(std::fs::read(&file).unwrap() == PATCH.as_bytes());
}

/// The path of the Android launcher, the first file of the embedded patch.
const ANDROID_LAUNCHER: &str = "android/src/main/java/com/margelo/nitro/one/OneUpdatesLauncher.kt";

/// The section (`diff --git a/<path> b/<path>` to the next one) of `path` in the embedded patch.
fn embedded_section(path: &str) -> String {
    let head = format!("diff --git a/{path} b/{path}\n");
    let start = PATCH.find(&head).unwrap_or_else(|| panic!("the patch has no section for {path}"));
    let body = start + head.len();
    let end = PATCH[body..].find("\ndiff --git ").map_or(PATCH.len(), |at| body + at + 1);
    PATCH[start..end].to_string()
}

/// The section of `path` as an older ferrobase wrote it: one more added line.
fn old_owned_section(path: &str) -> String {
    let section = embedded_section(path);
    assert!(section.contains("\n+"), "{path}");
    section.replacen("\n+", "\n+// an older ferrobase\n+", 1)
}

/// A section of the app for a file of One that the ferrobase patch does not change.
fn app_section(path: &str) -> String {
    format!(
        "diff --git a/{path} b/{path}\nindex 1111111..2222222 100644\n--- a/{path}\n+++ b/{path}\n@@ -1,1 +1,2 @@\n export const foo = 1\n+export const bar = 2\n"
    )
}

/// The paths of the lines `warning: replaced <path> ...` of stderr.
fn replaced_paths(output: &Output) -> std::collections::BTreeSet<String> {
    stderr(output)
        .lines()
        .filter_map(|line| line.strip_prefix("warning: replaced "))
        .map(|rest| rest.split(' ').next().unwrap_or_default().to_string())
        .collect()
}

/// Task 26: the README part "Do not edit the files of the ferrobase patch" names each file of the embedded patch.
#[test]
fn the_readme_lists_each_file_of_the_patch() {
    let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md")).unwrap();
    let start = readme.find("**Do not edit the files of the ferrobase patch.**").expect("the README has the part");
    let part = &readme[start..start + readme[start..].find("\n\n").unwrap_or(readme.len() - start)];
    for line in PATCH.lines().filter_map(|line| line.strip_prefix("diff --git a/")) {
        let path = line.split(' ').next().unwrap();
        assert!(part.contains(&format!("`{path}`")), "the README part does not name {path}");
    }
}

/// Task 26: `ota patch` keeps the sections of the files that the ferrobase patch does not change, byte for byte and
/// in path order after the embedded sections, and names each kept path.
#[test]
fn ota_patch_keeps_the_apps_own_hunks() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    std::fs::create_dir_all(app.join("patches")).unwrap();
    let file = app.join(PATCH_FILE);
    let (esm, cjs) = (app_section("dist/esm/router/foo.mjs"), app_section("dist/cjs/router/foo.cjs"));
    // The last section of the old file (the one that sorts first) has no final line end: the new file gives it one.
    let cjs_bare = cjs.strip_suffix('\n').unwrap();
    std::fs::write(&file, format!("{}{esm}{cjs_bare}", old_owned_section(ANDROID_LAUNCHER))).unwrap();
    let output = run(&["ota", "patch", "--app", text(&app)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{PATCH}{cjs}{esm}"), "the embedded patch, then the app's sections");
    for path in ["dist/esm/router/foo.mjs", "dist/cjs/router/foo.cjs"] {
        let line = format!("kept {path} (not a file of the ferrobase patch)");
        assert!(stderr(&output).lines().any(|l| l == line), "no line {line:?}: {}", stderr(&output));
    }
    assert!(stdout(&output).starts_with("patchedDependencies:\n"), "{}", stdout(&output));

    // A second run keeps them again and writes nothing.
    let inode = std::fs::metadata(&file).unwrap().ino();
    let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(std::fs::metadata(&file).unwrap().ino(), inode, "a second run wrote the file again");
    assert!(stderr(&output).contains("kept dist/esm/router/foo.mjs"), "{}", stderr(&output));
    assert!(replaced_paths(&output).is_empty(), "{}", stderr(&output));
}

/// Task 26 (owner add): nothing is replaced silently. An owned section that differs from the embedded text gives one
/// line `warning: replaced <path> ...`; an identical section gives none.
#[test]
fn ota_patch_warns_for_each_replaced_owned_section() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    std::fs::create_dir_all(app.join("patches")).unwrap();
    let file = app.join(PATCH_FILE);
    std::fs::write(&file, format!("{}{}", old_owned_section(ANDROID_LAUNCHER), embedded_section(LAUNCHERS[0]))).unwrap();
    let output = run(&["ota", "patch", "--app", text(&app)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(replaced_paths(&output), std::collections::BTreeSet::from([ANDROID_LAUNCHER.to_string()]), "{}", stderr(&output));
    assert!(std::fs::read(&file).unwrap() == PATCH.as_bytes());
}

/// Task 26: a patch file that cannot be split into file sections is refused (`patch_unreadable`) and is not changed.
#[test]
fn ota_patch_refuses_an_unreadable_patch_file() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    std::fs::create_dir_all(app.join("patches")).unwrap();
    let file = app.join(PATCH_FILE);
    let router = app_section("dist/esm/router/foo.mjs");
    let cases: [Vec<u8>; 4] = [
        [b"\xff\xfe".as_slice(), router.as_bytes()].concat(),
        format!("old\n{router}").into_bytes(),
        b"mine".to_vec(),
        router.replacen("b/dist/esm/router/foo.mjs", "b/dist/esm/router/bar.mjs", 1).into_bytes(),
    ];
    for bytes in cases {
        std::fs::write(&file, &bytes).unwrap();
        let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
        assert_eq!(error_code(&output), "patch_unreadable", "{:?}", String::from_utf8_lossy(&bytes));
        assert!(stderr(&output).contains(PATCH_FILE), "{}", stderr(&output));
        assert!(std::fs::read(&file).unwrap() == bytes, "a refused file was changed");
        assert_eq!(std::fs::read_dir(app.join("patches")).unwrap().count(), 1, "no temporary file is left");
    }
    // A file with CRLF line ends names that cause.
    let crlf = router.replace('\n', "\r\n").into_bytes();
    std::fs::write(&file, &crlf).unwrap();
    let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
    assert_eq!(error_code(&output), "patch_unreadable");
    assert!(stderr(&output).contains("the file has CRLF line ends"), "{}", stderr(&output));
    assert!(std::fs::read(&file).unwrap() == crlf, "a refused file was changed");
}

/// Task 26: the mail header of `git format-patch` before the first section is a header, not an unreadable file.
#[test]
fn ota_patch_reads_a_git_mail_header() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    std::fs::create_dir_all(app.join("patches")).unwrap();
    let file = app.join(PATCH_FILE);
    let router = app_section("dist/esm/router/foo.mjs");
    let header = "From 0123456789abcdef0123456789abcdef01234567 Mon Sep 17 00:00:00 2001\nFrom: A Person <a@example.com>\nDate: Thu, 24 Dec 2026 09:00:00 -0600\nSubject: [PATCH] the router\n of the app\n\n---\n dist/esm/router/foo.mjs | 1 +\n 1 file changed, 1 insertion(+)\n\n";
    std::fs::write(&file, format!("{header}{router}")).unwrap();
    let output = run(&["ota", "patch", "--app", text(&app)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{PATCH}{router}"));
}

/// Review of Task 16, item 4: in a pnpm workspace the lines name the patch file relative to the workspace root (the
/// directory of `pnpm-workspace.yaml`), as pnpm reads `patchedDependencies` there; the patch file is still in the app.
#[test]
fn in_a_workspace_the_path_is_relative_to_the_workspace_root() {
    let work = ferrobase_testlog::private_tempdir();
    let root = work.path().join("ws");
    stand_in_app(&root, &[("one", "2.24.0")]);
    std::fs::write(root.join("pnpm-workspace.yaml"), "packages:\n  - apps/*\n").unwrap();
    let member = root.join("apps/mobile");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(member.join("package.json"), r#"{"name":"mobile"}"#).unwrap();
    let output = run(&["ota", "patch", "--app", text(&member)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "patchedDependencies:\n    one@2.24.0: apps/mobile/patches/one@2.24.0.patch\nadd these lines to pnpm-workspace.yaml and run pnpm install\n"
    );
    assert!(std::fs::read(member.join(PATCH_FILE)).unwrap() == PATCH.as_bytes());
    let output = run(&["ota", "patch", "--app", text(&member), "--json"]);
    let path = "apps/mobile/patches/one@2.24.0.patch";
    assert_eq!(json(&output), serde_json::json!({"patch": path, "patchedDependencies": {"one@2.24.0": path}}));
    // The entry of this patch is no conflict.
    std::fs::write(root.join("pnpm-workspace.yaml"), format!("packages:\n  - apps/*\npatchedDependencies:\n  one@2.24.0: {path}\n"))
        .unwrap();
    assert_eq!(run(&["ota", "patch", "--app", text(&member)]).status.code(), Some(0));
}

/// Review 17, item 5 (P16a): an entry that names the same file in another form (`./`, `..`, an absolute path, a link)
/// is no conflict: entries are compared by the file that they resolve to.
#[test]
fn an_entry_of_the_same_file_in_another_form_is_no_conflict() {
    let work = ferrobase_testlog::private_tempdir();
    let root = work.path().join("ws");
    stand_in_app(&root, &[("one", "2.24.0")]);
    let member = root.join("apps/mobile");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(member.join("package.json"), r#"{"name":"mobile"}"#).unwrap();
    std::os::unix::fs::symlink("apps/mobile", root.join("mobile-link")).unwrap();
    let absolute = format!("{}/apps/mobile/patches/one@2.24.0.patch", root.display());
    for entry in [
        "./apps/mobile/patches/one@2.24.0.patch",
        "apps/other/../mobile/patches/one@2.24.0.patch",
        "apps//mobile/./patches/one@2.24.0.patch",
        absolute.as_str(),
        "mobile-link/patches/one@2.24.0.patch",
    ] {
        std::fs::write(root.join("pnpm-workspace.yaml"), format!("packages:\n  - apps/*\npatchedDependencies:\n  one@2.24.0: '{entry}'\n"))
            .unwrap();
        let output = run(&["ota", "patch", "--app", text(&member), "--json"]);
        assert_eq!(output.status.code(), Some(0), "{entry}: {}", stdout(&output));
    }
}

/// Review 17, item 6 (P16c): the workspace root is found from the app path as given, not from its canonical path, as
/// pnpm finds it: a member that is a link to a directory out of the workspace gets the entry of the link.
#[test]
fn a_member_that_is_a_link_gets_the_entry_of_its_path_in_the_workspace() {
    let work = ferrobase_testlog::private_tempdir();
    let root = work.path().join("ws");
    std::fs::create_dir_all(root.join("apps")).unwrap();
    std::fs::write(root.join("pnpm-workspace.yaml"), "packages: [apps/*]\n").unwrap();
    let real = work.path().join("real/mobile");
    stand_in_app(&real, &[("one", "2.24.0")]);
    let member = root.join("apps/mobile");
    std::os::unix::fs::symlink(&real, &member).unwrap();
    let output = run(&["ota", "patch", "--app", text(&member), "--json"]);
    let path = "apps/mobile/patches/one@2.24.0.patch";
    assert_eq!(json(&output), serde_json::json!({"patch": path, "patchedDependencies": {"one@2.24.0": path}}));
    assert!(std::fs::read(real.join(PATCH_FILE)).unwrap() == PATCH.as_bytes());
}

/// Review of Task 16, item 4: a workspace whose `patchedDependencies` has another patch for `one@2.24.0` is refused
/// with `patch_conflict` (pnpm applies one patch for each version): nothing is written.
#[test]
fn another_patch_of_the_same_one_is_patch_conflict() {
    for entry in ["one@2.24.0: patches/mine.patch", "\"one@2.24.0\": 'patches/mine.patch'", "one: patches/mine.patch"] {
        let work = ferrobase_testlog::private_tempdir();
        let app = work.path().join("app");
        stand_in_app(&app, &[("one", "2.24.0")]);
        std::fs::write(
            app.join("pnpm-workspace.yaml"),
            format!("nodeLinker: hoisted\npatchedDependencies:\n  other@1.0.0: x.patch\n  {entry}\n"),
        )
        .unwrap();
        let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
        assert_eq!(error_code(&output), "patch_conflict", "{entry}");
        let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains("patches/mine.patch") && message.contains("pnpm-workspace.yaml"), "{message}");
        assert!(!app.join("patches").exists(), "{entry}: a refused patch wrote a file");
    }
}

/// Ruling after Task 17: `patchedDependencies` is read with a YAML parser, so each form that pnpm reads is seen: a flow
/// map (on one line or on more lines), a quoted top-level key, a comment after the key.
#[test]
fn another_patch_of_the_same_one_in_each_yaml_form_is_patch_conflict() {
    for workspace in [
        "patchedDependencies: { one@2.24.0: patches/mine.patch }\n",
        "patchedDependencies: {\"one\": \"patches/mine.patch\", other@1.0.0: x.patch}\n",
        "patchedDependencies: {\n  other@1.0.0: x.patch,\n  'one@2.24.0': patches/mine.patch\n}\n",
        "\"patchedDependencies\":\n  one@2.24.0: patches/mine.patch\n",
        "patchedDependencies: # the patches\n    one@2.24.0: patches/mine.patch # ours\n",
    ] {
        let work = ferrobase_testlog::private_tempdir();
        let app = work.path().join("app");
        stand_in_app(&app, &[("one", "2.24.0")]);
        std::fs::write(app.join("pnpm-workspace.yaml"), workspace).unwrap();
        let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
        assert_eq!(error_code(&output), "patch_conflict", "{workspace}");
        let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains("patches/mine.patch"), "{message}");
        assert!(!app.join("patches").exists(), "{workspace}: a refused patch wrote a file");
    }
}

/// Ruling after Task 18: a key with a version range (npm's range grammar, as pnpm reads it) that includes the installed
/// One is a patch of this One (`patch_conflict`); a range that does not include it is a patch of another One. A key whose
/// version part is no range cannot be read (`workspace_invalid`).
#[test]
fn a_patch_key_with_a_range_that_includes_this_one_is_patch_conflict() {
    let including = [
        "one@^2",
        "one@^2.24.0",
        "one@~2.24.0",
        "one@~2.24",
        "one@2.x",
        "one@2.24.X",
        "one@2",
        "one@*",
        "one@>=2.0.0 <3",
        "one@>= 2.24.0",
        "one@=2.24.0",
        "one@v2.24.0",
        "one@1.0.0 - 2.24.0",
        "one@2.24 - 3",
        "one@^1 || ^2",
        "one@<3.0.0-0",
        "one@>2.24.0-rc.1",
        "one@",
    ];
    let excluding =
        ["one@^3", "one@~2.23.0", "one@<2.24.0", "one@2.23.0", "one@>2.24.0", "one@1.0.0 - 2.23.9", "one@^1 || ^3", "one@^0.2.24"];
    let write_entry = |app: &Path, key: &str| {
        std::fs::write(app.join("pnpm-workspace.yaml"), format!("patchedDependencies:\n  '{key}': patches/mine.patch\n")).unwrap();
    };
    for key in including {
        let work = ferrobase_testlog::private_tempdir();
        let app = work.path().join("app");
        stand_in_app(&app, &[("one", "2.24.0")]);
        write_entry(&app, key);
        let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
        assert_eq!(error_code(&output), "patch_conflict", "{key}");
        assert!(!app.join("patches").exists(), "{key}: a refused patch wrote a file");
    }
    for key in excluding {
        let work = ferrobase_testlog::private_tempdir();
        let app = work.path().join("app");
        stand_in_app(&app, &[("one", "2.24.0")]);
        write_entry(&app, key);
        let output = run(&["ota", "patch", "--app", text(&app)]);
        assert_eq!(output.status.code(), Some(0), "{key}: {}", stderr(&output));
    }
    for key in ["one@not-a-range", "one@^2.24.0.1", "one@2 ||| 3", "one@>=2 <"] {
        let work = ferrobase_testlog::private_tempdir();
        let app = work.path().join("app");
        stand_in_app(&app, &[("one", "2.24.0")]);
        write_entry(&app, key);
        let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
        assert_eq!(error_code(&output), "workspace_invalid", "{key}");
        let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains(key), "{message}");
    }
}

/// Ruling after Task 17: `pnpm.patchedDependencies` of the root `package.json` (the workspace root, else the app) is
/// read too: another patch of this One there is `patch_conflict`; the entry of this patch is no conflict.
#[test]
fn another_patch_of_the_same_one_in_package_json_is_patch_conflict() {
    for workspace in [None, Some("packages:\n  - '.'\n")] {
        for key in ["one@2.24.0", "one"] {
            let work = ferrobase_testlog::private_tempdir();
            let app = work.path().join("app");
            stand_in_app(&app, &[("one", "2.24.0")]);
            if let Some(yaml) = workspace {
                std::fs::write(app.join("pnpm-workspace.yaml"), yaml).unwrap();
            }
            let package = serde_json::json!({"name": "stand-in", "pnpm": {"patchedDependencies": {key: "patches/mine.patch"}}});
            std::fs::write(app.join("package.json"), package.to_string()).unwrap();
            let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
            assert_eq!(error_code(&output), "patch_conflict", "{key} {workspace:?}");
            let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
            assert!(message.contains("patches/mine.patch") && message.contains("package.json"), "{message}");
            assert!(!app.join("patches").exists(), "{key}: a refused patch wrote a file");

            let package = serde_json::json!({"name": "stand-in", "pnpm": {"patchedDependencies": {key: PATCH_FILE}}});
            std::fs::write(app.join("package.json"), package.to_string()).unwrap();
            let output = run(&["ota", "patch", "--app", text(&app)]);
            assert_eq!(output.status.code(), Some(0), "{key} {workspace:?}: {}", stderr(&output));
        }
    }
}

/// Ruling after Task 17: a `pnpm-workspace.yaml` that is not YAML, or whose `patchedDependencies` is not a map of
/// texts, and a root `package.json` that is not JSON, are refused (`workspace_invalid`): the command cannot know if
/// they have another patch of this One. Nothing is written.
#[test]
fn a_workspace_file_that_cannot_be_read_is_workspace_invalid() {
    for (file, content) in [
        ("pnpm-workspace.yaml", "patchedDependencies: { one@2.24.0: patches/mine.patch\n"),
        ("pnpm-workspace.yaml", "patchedDependencies:\n  - one@2.24.0\n"),
        ("pnpm-workspace.yaml", "patchedDependencies:\n  one@2.24.0: [a, b]\n"),
        ("package.json", "{\"name\": "),
        ("package.json", r#"{"pnpm":{"patchedDependencies":["one"]}}"#),
    ] {
        let work = ferrobase_testlog::private_tempdir();
        let app = work.path().join("app");
        stand_in_app(&app, &[("one", "2.24.0")]);
        std::fs::write(app.join(file), content).unwrap();
        let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
        assert_eq!(error_code(&output), "workspace_invalid", "{file}: {content}");
        let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains(file), "{message}");
        assert!(!app.join("patches").exists(), "{content}: a refused patch wrote a file");
    }
}

/// Review of Task 16, item 6: a read-only patch file of other bytes is not replaced (`io_error`).
#[test]
fn a_read_only_patch_file_of_other_bytes_is_io_error() {
    use std::os::unix::fs::PermissionsExt;
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    std::fs::create_dir_all(app.join("patches")).unwrap();
    let file = app.join(PATCH_FILE);
    let mine = old_owned_section(ANDROID_LAUNCHER);
    std::fs::write(&file, &mine).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
    let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
    assert_eq!(error_code(&output), "io_error");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
    assert_eq!(std::fs::read_dir(app.join("patches")).unwrap().count(), 1, "no temporary file is left");
}

/// Review of Task 16, item 6: `patches` that is a link to a directory out of the app is not followed.
#[test]
fn a_patches_link_out_of_the_app_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    let outside = work.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, app.join("patches")).unwrap();
    let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
    assert_eq!(error_code(&output), "patch_outside_app");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "a file was written out of the app");
    // A link to a directory in the app is followed.
    std::fs::remove_file(app.join("patches")).unwrap();
    std::fs::create_dir_all(app.join("vendor/patches")).unwrap();
    std::os::unix::fs::symlink("vendor/patches", app.join("patches")).unwrap();
    assert_eq!(run(&["ota", "patch", "--app", text(&app)]).status.code(), Some(0));
    assert!(std::fs::read(app.join("vendor").join(PATCH_FILE)).unwrap() == PATCH.as_bytes());
}

/// Review of Task 16, item 5: when the write of the temporary file fails (here: a file size limit of 0 bytes), the
/// temporary file is deleted.
#[test]
fn a_failed_write_leaves_no_temporary_file() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    std::fs::create_dir_all(app.join("patches")).unwrap();
    // `ulimit -f 0`: each write to a file fails with EFBIG (the signal SIGXFSZ is ignored, so the write returns it).
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$0\" ota patch --app \"$1\" --json", env!("CARGO_BIN_EXE_ferrobase"), text(&app)])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(error_code(&output), "io_error");
    assert_eq!(std::fs::read_dir(app.join("patches")).unwrap().count(), 0, "a temporary file is left");
}

/// Task 26 review, M1: the warning `replaced <path>` comes before the write, so a write that fails (here: a file size
/// limit of 0 bytes) still gives it.
#[test]
fn the_replaced_warning_comes_before_the_write() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.24.0")]);
    std::fs::create_dir_all(app.join("patches")).unwrap();
    let old = old_owned_section(ANDROID_LAUNCHER);
    std::fs::write(app.join(PATCH_FILE), &old).unwrap();
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$0\" ota patch --app \"$1\" --json", env!("CARGO_BIN_EXE_ferrobase"), text(&app)])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(error_code(&output), "io_error");
    assert_eq!(replaced_paths(&output), std::collections::BTreeSet::from([ANDROID_LAUNCHER.to_string()]), "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(app.join(PATCH_FILE)).unwrap(), old, "a failed write changed the file");
}

#[test]
fn ota_patch_refuses_another_one_version() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("one", "2.25.0")]);
    let output = run(&["ota", "patch", "--app", text(&app), "--json"]);
    assert_eq!(error_code(&output), "unsupported_version");
    assert!(stderr(&output).contains("2.25.0"), "{}", stderr(&output));
    assert!(!app.join("patches").exists(), "a refused patch wrote a file");
}

#[test]
fn ota_patch_check_reads_the_marker() {
    let output = run(&["ota", "patch", "--app", text(&fixture()), "--check"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "ok\n");

    let output = run(&["ota", "patch", "--app", text(&example()), "--check", "--json"]);
    assert_eq!(error_code(&output), "ota_patch_missing");
    let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
    assert!(message.contains("OneUpdatesLauncher.swift"), "{message}");
    assert!(message.contains("ferrobase ota patch --app"), "{message}");
    let output = run(&["ota", "patch", "--app", text(&example()), "--check"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).starts_with("error: "), "{}", stderr(&output));
}

#[test]
fn fingerprint_refuses_an_app_whose_one_has_no_patch() {
    for platform in ["ios", "android"] {
        let output = run(&["fingerprint", "--app", text(&example()), "--platform", platform, "--json"]);
        assert_eq!(error_code(&output), "ota_patch_missing", "{platform}");
    }
    let output = run(&["fingerprint", "--app", text(&fixture()), "--platform", "android"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output).trim().len(), 20, "{}", stdout(&output));
}

#[test]
fn ota_embed_prints_the_embedded_manifest() {
    let work = ferrobase_testlog::private_tempdir();
    let fixture = fixture();
    let binary = binary_value(&fixture, ferrobase_build::Platform::Android, false);
    let (dir, manifest) = bundle(work.path(), "a", "android", Some(&binary));
    let id = ferrobase_build::update_id(&manifest).unwrap();
    let expected = format!("{{\"id\":\"{id}\",\"createdAt\":\"1970-01-01T00:00:00.000Z\",\"runtimeVersion\":\"{binary}\"}}\n");
    for more in [&[][..], &["--json"][..]] {
        let mut args = vec!["ota", "embed", "--app", text(&fixture), "--bundle", text(&dir)];
        args.extend_from_slice(more);
        let output = run(&args);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(stdout(&output), expected);
        let value = json(&output);
        assert_eq!((value["id"].as_str(), value["runtimeVersion"].as_str()), (Some(id.as_str()), Some(binary.as_str())));
        assert_eq!(value["createdAt"], ferrobase_build::UPDATE_CREATED_AT);
    }
    // An Android binary has no link-set record.
    let output = run(&["ota", "embed", "--app", text(&fixture), "--bundle", text(&dir), "--record-out", text(&work.path().join("r"))]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(!work.path().join("r").exists());
}

#[test]
fn ota_embed_refuses_a_bundle_with_no_fingerprint() {
    let work = ferrobase_testlog::private_tempdir();
    let (dir, _) = bundle(work.path(), "a", "android", None);
    let output = run(&["ota", "embed", "--app", text(&fixture()), "--bundle", text(&dir), "--json"]);
    assert_eq!(error_code(&output), "ota_no_fingerprint");
    assert_eq!(
        error_code(&run(&["ota", "embed", "--app", text(&fixture()), "--bundle", text(&work.path().join("none")), "--json"])),
        "ota_bundle_invalid"
    );
}

#[test]
fn ota_embed_refuses_an_app_with_no_patch() {
    let work = ferrobase_testlog::private_tempdir();
    let (dir, _) = bundle(work.path(), "a", "android", Some(FINGERPRINT));
    let output = run(&["ota", "embed", "--app", text(&example()), "--bundle", text(&dir), "--json"]);
    assert_eq!(error_code(&output), "ota_patch_missing");
    let output = run(&["ota", "embed", "--app", text(&example()), "--bundle", text(&dir)]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty(), "{}", stdout(&output));
}

#[test]
fn ota_embed_warns_for_worklets_0_13() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    stand_in_app(&app, &[("react-native", "0.88.0"), ("react-native-worklets", "0.13.1")]);
    let binary = binary_value(&app, ferrobase_build::Platform::Android, false);
    let (dir, _) = bundle(work.path(), "a", "android", Some(&binary));
    let warns = |output: &Output| {
        assert_eq!(output.status.code(), Some(0), "{}", stderr(output));
        let lines: Vec<String> = stderr(output).lines().filter(|line| line.contains("worklets_reload_crash")).map(String::from).collect();
        assert_eq!(lines.len(), 1, "{}", stderr(output));
        let line = &lines[0];
        assert!(line.starts_with("warning: "), "{line}");
        assert!(line.contains("0.13.1"), "{line}");
        assert!(line.contains("update react-native-worklets to 0.14 or later (and react-native-reanimated to 4.8 or later)"), "{line}");
    };
    warns(&run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir)]));
    warns(&run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--json"]));
    // `ota patch` warns too (also with --check); the app has no One, so the check passes and the write is refused.
    warns(&run(&["ota", "patch", "--app", text(&app), "--check"]));
    let output = run(&["ota", "patch", "--app", text(&app)]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("worklets_reload_crash"), "{}", stderr(&output));
}

#[test]
fn ota_embed_does_not_warn_for_worklets_0_14() {
    let work = ferrobase_testlog::private_tempdir();
    // Each stand-in app has react-native: the fingerprint of its binary needs it.
    let react_native = ("react-native", "0.88.0");
    for (name, packages) in [("new", &[react_native, ("react-native-worklets", "0.14.1")][..]), ("none", &[react_native][..])] {
        let app = work.path().join(name);
        stand_in_app(&app, packages);
        let binary = binary_value(&app, ferrobase_build::Platform::Android, false);
        let (dir, _) = bundle(work.path(), &format!("bundle-{name}"), "android", Some(&binary));
        for args in
            [vec!["ota", "embed", "--app", text(&app), "--bundle", text(&dir)], vec!["ota", "patch", "--app", text(&app), "--check"]]
        {
            let output = run(&args);
            assert_eq!(output.status.code(), Some(0), "{name}: {}", stderr(&output));
            assert!(stderr(&output).is_empty(), "{name}: {}", stderr(&output));
        }
    }
}

#[test]
fn ota_embed_writes_the_compiled_record() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    let _fixture = patched_app(&app);
    pods(&app, &["media", "maps"], Some(&["ARKit", "AVFAudio"]));
    link_set_file(&app, &["media", "maps"], &["AVFAudio", "ARKit"]);
    let binary = binary_value(&app, ferrobase_build::Platform::Ios, false);
    let dir = ios_bundle(work.path(), "b", &binary, &["maps", "media"], &["ARKit", "AVFAudio"]);
    let record = work.path().join("ferrobase-link-set.json");
    let args = ["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--record-out", text(&record)];
    let output = run(&args);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(json(&output)["runtimeVersion"], binary.as_str());
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "{\"groups\":[\"maps\",\"media\"],\"frameworks\":[\"ARKit\",\"AVFAudio\"]}\n");
    // The store takes the record as it is (`ota register`).
    let data = work.path().join("data");
    let output = run(&["ota", "register", "--data", text(&data), "--fingerprint", &binary, "--record", text(&record), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    // With no SDK bindings xcconfig the record has no framework.
    std::fs::remove_dir_all(app.join("ios/Pods/Target Support Files/OneSDKBindings")).unwrap();
    link_set_file(&app, &["media", "maps"], &[]);
    let binary = binary_value(&app, ferrobase_build::Platform::Ios, false);
    let dir = ios_bundle(work.path(), "c", &binary, &["maps", "media"], &[]);
    let output = run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--record-out", text(&record)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "{\"groups\":[\"maps\",\"media\"],\"frameworks\":[]}\n");

    // An iOS bundle needs --record-out: a usage error.
    let output = run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir)]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
}

#[test]
fn ota_embed_writes_all_for_a_debug_binary() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    let _fixture = patched_app(&app);
    // No compiled xcconfig and no ios/one-link-set.json: a debug binary compares no file.
    let debug = binary_value(&app, ferrobase_build::Platform::Ios, true);
    let dir = ios_bundle(work.path(), "b", &debug, &["media"], &["ARKit"]);
    let record = work.path().join("record.json");
    let output = run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--debug", "--record-out", text(&record)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "\"all\"\n");
    assert_eq!(json(&output)["runtimeVersion"], debug.as_str());
}

/// Review of Task 16, item 1: the embedded bundle must have the fingerprint of the binary that `ota embed` writes for
/// (release, or debug with `--debug`): else the launcher of that binary refuses the bundle that it embeds.
/// `runtimeVersion` is the binary's value.
#[test]
fn ota_embed_refuses_a_bundle_of_another_fingerprint() {
    let work = ferrobase_testlog::private_tempdir();
    let fixture = fixture();
    let android = binary_value(&fixture, ferrobase_build::Platform::Android, false);
    let (dir, _) = bundle(work.path(), "a", "android", Some(FINGERPRINT));
    let output = run(&["ota", "embed", "--app", text(&fixture), "--bundle", text(&dir), "--json"]);
    assert_eq!(error_code(&output), "ota_fingerprint_mismatch");
    let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
    assert!(message.contains(FINGERPRINT) && message.contains(&android), "{message}");
    let output = run(&["ota", "embed", "--app", text(&fixture), "--bundle", text(&dir)]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty(), "{}", stdout(&output));

    // iOS: a bundle of the release value is refused for a debug binary, and the reverse; no record is written.
    let app = work.path().join("app");
    let _fixture = patched_app(&app);
    pods(&app, &["maps"], None);
    link_set_file(&app, &["maps"], &[]);
    let release = binary_value(&app, ferrobase_build::Platform::Ios, false);
    let debug = binary_value(&app, ferrobase_build::Platform::Ios, true);
    assert_ne!(release, debug);
    let record = work.path().join("record.json");
    for (label, value, more, binary) in [("r", &release, &["--debug"][..], &debug), ("d", &debug, &[][..], &release)] {
        let dir = ios_bundle(work.path(), label, value, &["maps"], &[]);
        let mut args = vec!["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--record-out", text(&record), "--json"];
        args.extend_from_slice(more);
        let output = run(&args);
        assert_eq!(error_code(&output), "ota_fingerprint_mismatch", "{label}");
        let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains(value.as_str()) && message.contains(binary.as_str()), "{message}");
        assert!(!record.exists(), "a refused embed wrote a record");
    }
}

#[test]
fn ota_embed_with_no_compiled_xcconfig_is_refused() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    let _fixture = patched_app(&app);
    link_set_file(&app, &["maps"], &[]);
    let dir = ios_bundle(work.path(), "b", FINGERPRINT, &["maps"], &[]);
    let record = work.path().join("record.json");
    let output = run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--record-out", text(&record), "--json"]);
    assert_eq!(error_code(&output), "ios_link_set_missing");
    let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
    assert!(message.contains("pod install"), "{message}");
    assert!(message.contains("One.release.xcconfig"), "{message}");
    assert!(!record.exists(), "a refused embed wrote a record");
}

#[test]
fn ota_embed_refuses_a_link_set_file_that_is_not_the_compiled_set() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    let _fixture = patched_app(&app);
    pods(&app, &["maps", "media"], None);
    link_set_file(&app, &["maps"], &[]);
    let dir = ios_bundle(work.path(), "b", FINGERPRINT, &["maps", "media"], &[]);
    let record = work.path().join("record.json");
    let output = run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--record-out", text(&record), "--json"]);
    assert_eq!(error_code(&output), "ios_link_set_mismatch");
    let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
    assert!(message.contains("ios/one-link-set.json"), "{message}");
    assert!(message.contains(r#"["maps","media"]"#) && message.contains(r#"["maps"]"#), "{message}");
    assert!(message.contains("pod install"), "{message}");
    assert!(!record.exists(), "a refused embed wrote a record");
    // A framework of the file that the pod did not compile is a mismatch too.
    link_set_file(&app, &["maps", "media"], &["ARKit"]);
    let output = run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--record-out", text(&record), "--json"]);
    assert_eq!(error_code(&output), "ios_link_set_mismatch");
}

#[test]
fn ota_embed_refuses_a_bundle_that_is_not_the_compiled_set() {
    let work = ferrobase_testlog::private_tempdir();
    let app = work.path().join("app");
    let _fixture = patched_app(&app);
    pods(&app, &["maps", "media"], None);
    link_set_file(&app, &["maps", "media"], &[]);
    let record = work.path().join("record.json");
    // A bundle that uses less than the binary links is refused too: its fingerprint is not the binary's.
    for (label, groups) in [("less", &["maps"][..]), ("more", &["maps", "media", "wallet"][..])] {
        let dir = ios_bundle(work.path(), label, FINGERPRINT, groups, &[]);
        let output = run(&["ota", "embed", "--app", text(&app), "--bundle", text(&dir), "--record-out", text(&record), "--json"]);
        assert_eq!(error_code(&output), "ios_link_set_mismatch", "{label}");
        let message = json(&output)["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains("bundle"), "{message}");
        assert!(!record.exists(), "a refused embed wrote a record");
    }
}
