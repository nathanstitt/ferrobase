//! Tests of the module tree (plan 4g, Task 9; ruling 16 with pre-flight F25, F31).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use ferrobase_data::PackageName;
use ferrobase_data::package_lock::{GitIdentity, LockRow};
use ferrobase_packages::npm::git::Sha40;
use ferrobase_packages::npm::rawtar::{RawEntry, git_archive_tgz, raw_tgz};
use ferrobase_packages::npm::store::make_writable_for_tests;
use ferrobase_packages::npm::{
    Edge, EdgeTarget, GitUnpack, Integrity, MODULE_TREE_MARKER, MaterializeReport, Modules, ModulesError, NpmName, NpmVersion, Store,
    UnpackLimits, edges_json, entry_dir_name, parse_edges,
};

const LIMITS: UnpackLimits = UnpackLimits { max_bytes: 256 * 1024 * 1024, max_entries: 100_000 };

/// A data directory and an app directory below one private parent. The store entries are made writable before the
/// tempdir drops.
struct Case {
    parent: tempfile::TempDir,
}

impl Case {
    fn new() -> Case {
        let case = Case { parent: ferrobase_testlog::private_tempdir() };
        for dir in [case.data(), case.app()] {
            fs::create_dir(&dir).expect("dir");
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("dir mode");
        }
        case
    }

    fn data(&self) -> PathBuf {
        self.parent.path().join("data")
    }

    fn app(&self) -> PathBuf {
        self.parent.path().join("app")
    }

    fn store(&self) -> Store {
        Store::open(&self.data()).expect("open the store")
    }

    fn modules(&self) -> Modules {
        Modules::open(&self.data()).expect("open the module tree")
    }

    fn modules_dir(&self) -> PathBuf {
        self.data().join("packages/modules")
    }

    /// The app's `node_modules/react` at 19.1.0 (a framework pin).
    fn pin_react(&self) {
        let dir = self.app().join("node_modules/react");
        fs::create_dir_all(&dir).expect("react dir");
        fs::write(dir.join("package.json"), "{\"name\":\"react\",\"version\":\"19.1.0\"}").expect("react package.json");
    }

    fn materialize(&self, rows: &[LockRow]) -> Result<MaterializeReport, ModulesError> {
        self.modules().materialize(&self.store(), rows, &self.app())
    }

    fn made(&self, rows: &[LockRow]) -> MaterializeReport {
        match self.materialize(rows) {
            Ok(report) => report,
            Err(error) => panic!("materialize failed: {error}"),
        }
    }

    /// The entry directory of `name@version` in the module tree.
    fn entry(&self, name: &str, version: &str) -> PathBuf {
        self.modules_dir().join(format!("{}@{version}", NpmName::parse(name).expect("name").dir_part()))
    }

    fn package_dir(&self, name: &str, version: &str) -> PathBuf {
        self.modules().package_dir(&NpmName::parse(name).expect("name"), &NpmVersion::parse(version).expect("version"), None)
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        // A failure here leaves a tempdir that cannot drop; the test has its own result.
        let _ = make_writable_for_tests(&self.data());
    }
}

fn b(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

/// The tarball of `name@version`: `package.json`, `index.js` and the extra entries.
fn tarball(name: &str, version: &str, extra: &[RawEntry]) -> Vec<u8> {
    let mut entries = vec![
        RawEntry::File(b("package/package.json"), format!("{{\"name\":\"{name}\",\"version\":\"{version}\"}}").into_bytes()),
        RawEntry::File(b("package/index.js"), format!("export const name = '{name}@{version}'\n").into_bytes()),
    ];
    entries.extend_from_slice(extra);
    raw_tgz(&entries)
}

/// A lock row whose tarball is put in the store of `case`.
fn stored(case: &Case, name: &str, version: &str, dependencies: &str, peers: &str) -> LockRow {
    stored_with(case, name, version, dependencies, peers, &[])
}

fn stored_with(case: &Case, name: &str, version: &str, dependencies: &str, peers: &str, extra: &[RawEntry]) -> LockRow {
    let tgz = tarball(name, version, extra);
    let integrity = Integrity::of_bytes(&tgz);
    case.store().put(&integrity, &tgz, &LIMITS).expect("put the tarball");
    row(name, version, &integrity.to_sri(), dependencies, peers)
}

fn row(name: &str, version: &str, integrity: &str, dependencies: &str, peers: &str) -> LockRow {
    LockRow {
        name: name.to_owned(),
        version: version.to_owned(),
        integrity: integrity.to_owned(),
        resolved: format!("http://127.0.0.1:1/{name}/-/{version}.tgz"),
        package: None,
        dependencies: dependencies.to_owned(),
        peers: peers.to_owned(),
        optional: false,
        os: Vec::new(),
        cpu: Vec::new(),
        libc: Vec::new(),
        git: None,
    }
}

/// The rows of MD1: `@acme/crm 1.0.0` → `debug 4.0.0` → `ms 2.0.0`; `crm` has the peer `react` → app, and a link of
/// its own (`lib/link.js -> a.js`).
fn first_rows(case: &Case) -> Vec<LockRow> {
    vec![
        stored_with(
            case,
            "@acme/crm",
            "1.0.0",
            r#"{"debug":{"range":"^4","to":"4.0.0"}}"#,
            r#"{"react":{"range":"^19","to":"app"}}"#,
            &[RawEntry::File(b("package/lib/a.js"), b("export const a = 1\n")), RawEntry::Symlink(b("package/lib/link.js"), b("a.js"))],
        ),
        stored(case, "debug", "4.0.0", r#"{"ms":{"range":"^2","to":"2.0.0"}}"#, "{}"),
        stored(case, "ms", "2.0.0", "{}", "{}"),
    ]
}

fn link_of(path: &Path) -> PathBuf {
    let metadata = fs::symlink_metadata(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert!(metadata.file_type().is_symlink(), "{} is a symbolic link", path.display());
    fs::read_link(path).expect("read link")
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(dir).expect("read dir").map(|item| item.expect("item").file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// The entries of `modules/` (not `tmp`).
fn entries(case: &Case) -> Vec<String> {
    if !case.modules_dir().exists() {
        return Vec::new();
    }
    names_in(&case.modules_dir()).into_iter().filter(|name| name != "tmp" && name != MODULE_TREE_MARKER).collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// The store entry directory of a row.
fn store_entry(case: &Case, row: &LockRow) -> PathBuf {
    case.store().entry_dir(&Integrity::parse(&row.integrity).expect("integrity"))
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path).expect("metadata").permissions().mode() & 0o7777
}

/// MD1: the package files are hard links of the store files; each edge is a link; a store link is a link again.
#[test]
fn the_tree_has_links_and_hard_links() {
    let case = Case::new();
    case.pin_react();
    let rows = first_rows(&case);
    let report = case.made(&rows);
    assert_eq!(report.made, strings(&["@acme/crm@1.0.0", "debug@4.0.0", "ms@2.0.0"]));
    assert!(report.kept.is_empty(), "{report:?}");

    let crm = case.package_dir("@acme/crm", "1.0.0");
    assert_eq!(crm, case.modules_dir().join("@acme+crm@1.0.0/node_modules/@acme/crm"));
    let store = store_entry(&case, &rows[0]);
    for file in ["package.json", "index.js", "lib/a.js"] {
        let tree = fs::symlink_metadata(crm.join(file)).expect("tree file");
        let held = fs::symlink_metadata(store.join(file)).expect("store file");
        assert!(tree.file_type().is_file(), "{file} is a file");
        assert_eq!((tree.dev(), tree.ino()), (held.dev(), held.ino()), "{file} is a hard link of the store file");
    }
    assert_eq!(link_of(&crm.join("lib/link.js")), PathBuf::from("a.js"), "the link of the store entry is a link again (F31)");
    assert_eq!(fs::read_to_string(crm.join("lib/link.js")).expect("read through the link"), "export const a = 1\n");

    let crm_modules = case.entry("@acme/crm", "1.0.0").join("node_modules");
    assert_eq!(link_of(&crm_modules.join("debug")), PathBuf::from("../../debug@4.0.0/node_modules/debug"));
    let react = case.app().join("node_modules/react").canonicalize().expect("canonical react");
    assert_eq!(link_of(&crm_modules.join("react")), react, "an app edge is the canonical path of the app's copy");
    assert_eq!(link_of(&case.entry("debug", "4.0.0").join("node_modules/ms")), PathBuf::from("../../ms@2.0.0/node_modules/ms"));
    assert_eq!(
        fs::read_to_string(crm_modules.join("debug/node_modules/ms/index.js")).ok(),
        None,
        "a dependency of a dependency is not under it"
    );
    assert_eq!(
        fs::read_to_string(crm_modules.join("debug/index.js")).expect("debug through the link"),
        "export const name = 'debug@4.0.0'\n"
    );
    assert_eq!(
        fs::read_to_string(case.entry("debug", "4.0.0").join("node_modules/ms/index.js")).expect("ms through the link"),
        "export const name = 'ms@2.0.0'\n"
    );

    // The same rows again: each entry equals its row.
    let again = case.made(&rows);
    assert!(again.made.is_empty(), "{again:?}");
    assert_eq!(again.kept, strings(&["@acme/crm@1.0.0", "debug@4.0.0", "ms@2.0.0"]));
}

/// MD2: an entry whose edges differ from its row is made again, both ways; an incomplete entry is made again.
#[test]
fn a_changed_edge_is_made_again() {
    let case = Case::new();
    case.pin_react();
    let first = first_rows(&case);
    case.made(&first);

    let mut second = first.clone();
    second[1] = stored(&case, "debug", "4.0.0", r#"{"ms":{"range":"^2","to":"2.1.0"}}"#, "{}");
    second.push(stored(&case, "ms", "2.1.0", "{}", "{}"));
    let report = case.made(&second);
    assert_eq!(report.made, strings(&["debug@4.0.0", "ms@2.1.0"]));
    assert_eq!(report.kept, strings(&["@acme/crm@1.0.0", "ms@2.0.0"]));
    let ms_link = case.entry("debug", "4.0.0").join("node_modules/ms");
    assert_eq!(link_of(&ms_link), PathBuf::from("../../ms@2.1.0/node_modules/ms"));
    assert_eq!(names_in(&case.modules_dir().join("tmp")), Vec::<String>::new(), "the old entry is removed from tmp");

    // The first rows again give the first tree back (F25).
    let report = case.made(&first);
    assert_eq!(report.made, strings(&["debug@4.0.0"]));
    assert_eq!(link_of(&ms_link), PathBuf::from("../../ms@2.0.0/node_modules/ms"));

    // An edge that the row no longer has is an entry that differs.
    let mut fewer = first.clone();
    fewer[1] = stored(&case, "debug", "4.0.0", "{}", "{}");
    let report = case.made(&fewer);
    assert_eq!(report.made, strings(&["debug@4.0.0"]));
    assert!(fs::symlink_metadata(&ms_link).is_err(), "the link of the removed edge is gone");

    // An entry with no package.json is incomplete.
    fs::remove_file(case.package_dir("ms", "2.0.0").join("package.json")).expect("remove package.json");
    let report = case.made(&fewer);
    assert_eq!(report.made, strings(&["ms@2.0.0"]));
    assert!(case.package_dir("ms", "2.0.0").join("package.json").is_file());
}

/// MD3: a row with no store entry, an app edge with no pin, and two names that differ only in case are refused, and
/// nothing is written.
#[test]
fn refusals() {
    let case = Case::new();
    case.pin_react();
    let missing = row("lost", "1.0.0", &Integrity::of_bytes(b"never put").to_sri(), "{}", "{}");
    match case.materialize(&[missing]) {
        Err(ModulesError::StoreMissing(label)) => assert_eq!(label, "lost@1.0.0"),
        other => panic!("expected StoreMissing, got {other:?}"),
    }
    assert!(entries(&case).is_empty(), "{:?}", entries(&case));

    let unpinned = Case::new();
    let rows = first_rows(&unpinned);
    match unpinned.materialize(&rows) {
        Err(ModulesError::PinMissing(name)) => assert_eq!(name, "react"),
        other => panic!("expected PinMissing, got {other:?}"),
    }
    assert!(entries(&unpinned).is_empty(), "{:?}", entries(&unpinned));
    // The twin: with the pin, the same rows pass.
    unpinned.pin_react();
    unpinned.made(&rows);

    let rows = [stored(&case, "JSONStream", "1.0.0", "{}", "{}"), stored(&case, "jsonstream", "1.0.0", "{}", "{}")];
    assert!(matches!(case.materialize(&rows), Err(ModulesError::Case(..))), "two names that differ only in case");

    // An edge to a version that no row has would be a link to nothing.
    let ms = stored(&case, "ms", "2.0.0", "{}", "{}");
    let dangling = stored(&case, "debug", "4.0.0", r#"{"ms":{"range":"^2","to":"2.1.0"}}"#, "{}");
    match case.materialize(&[dangling, ms.clone()]) {
        Err(error @ ModulesError::EdgeMissing(..)) => {
            assert_eq!(error.to_string(), "npm_lock_edge: an edge of debug@4.0.0 goes to ms@2.1.0, which is not in the lockfile");
        }
        other => panic!("expected npm_lock_edge, got {other:?}"),
    }
    // An alias edge reaches the row of its target name.
    let alias = stored(&case, "debug", "4.0.0", r#"{"tiny":{"range":"npm:ms@^2","name":"ms","to":"2.1.0"}}"#, "{}");
    assert!(matches!(case.materialize(&[alias, ms.clone()]), Err(ModulesError::EdgeMissing(..))));
    assert!(entries(&case).is_empty(), "{:?}", entries(&case));

    // Two rows with one name and version.
    match case.materialize(&[ms.clone(), ms.clone()]) {
        Err(error @ ModulesError::Duplicate(..)) => assert!(error.to_string().starts_with("npm_lock_duplicate: "), "{error}"),
        other => panic!("expected npm_lock_duplicate, got {other:?}"),
    }
    assert!(entries(&case).is_empty(), "{:?}", entries(&case));

    // A package.json that is a link: the entry could never equal its row.
    let tgz = raw_tgz(&[
        RawEntry::File(b("package/real.json"), b("{\"name\":\"linked\",\"version\":\"1.0.0\"}")),
        RawEntry::Symlink(b("package/package.json"), b("real.json")),
    ]);
    let integrity = Integrity::of_bytes(&tgz);
    case.store().put(&integrity, &tgz, &LIMITS).expect("put the tarball");
    match case.materialize(&[row("linked", "1.0.0", &integrity.to_sri(), "{}", "{}")]) {
        Err(error @ ModulesError::NotAPackage(_)) => {
            // The text of npm before git.
            assert_eq!(error.to_string(), "npm_not_a_package: the tarball of linked@1.0.0 has no package.json that is a file");
        }
        other => panic!("expected npm_not_a_package, got {other:?}"),
    }
    assert!(entries(&case).is_empty(), "{:?}", entries(&case));
    // The twin: each row alone, with its edges in the set, passes.
    assert_eq!(case.made(&[ms]).made, strings(&["ms@2.0.0"]));
}

/// MD8: a hard link that fails with `EXDEV` gives a copy of mode 0444 and one `npm_module_copy` line; the copy is an
/// entry that equals its row.
#[test]
fn a_hard_link_that_fails_is_a_copy() {
    let case = Case::new();
    let rows = [stored(&case, "ms", "2.0.0", "{}", "{}")];
    let modules = Modules::open_with_link_for_tests(&case.data(), cross_device).expect("open");
    let (log, report) = ferrobase_testlog::capture(|| modules.materialize(&case.store(), &rows, &case.app()));
    assert_eq!(report.expect("materialize").made, strings(&["ms@2.0.0"]));
    let copies = log.events_named("npm_module_copy");
    assert_eq!(copies.len(), 1, "one line for the entry");
    assert_eq!(copies[0].field("name"), Some("ms"));
    let store = store_entry(&case, &rows[0]);
    let package = case.package_dir("ms", "2.0.0");
    for file in ["package.json", "index.js"] {
        let copy = fs::symlink_metadata(package.join(file)).expect("copy");
        let held = fs::symlink_metadata(store.join(file)).expect("store file");
        assert_ne!(copy.ino(), held.ino(), "{file} is a copy");
        assert_eq!(mode_of(&package.join(file)), 0o444, "{file} is read-only");
        assert_eq!(fs::read(package.join(file)).expect("copy bytes"), fs::read(store.join(file)).expect("store bytes"));
    }
    let again = modules.materialize(&case.store(), &rows, &case.app()).expect("materialize again");
    assert_eq!(again.kept, strings(&["ms@2.0.0"]), "a copy equals its row");
}

/// MD4: the trim deletes each entry and each source link that is not named; the store files stay read-only.
#[test]
fn the_trim_keeps_what_is_named() {
    let case = Case::new();
    case.pin_react();
    let rows = first_rows(&case);
    case.made(&rows);
    let modules = case.modules();
    let crm = PackageName::parse("crm").expect("package name");
    let cal = PackageName::parse("cal").expect("package name");
    let crm_dir = case.package_dir("@acme/crm", "1.0.0");
    let crm_link = modules.link_source(&crm, "1.0.0", &crm_dir).expect("link crm");
    assert_eq!(crm_link, case.data().join("packages/sources/crm/1.0.0"));
    assert_eq!(link_of(&crm_link), crm_dir);
    // A link that points elsewhere is replaced.
    let ms_dir = case.package_dir("ms", "2.0.0");
    let cal_link = modules.link_source(&cal, "2.0.0", &crm_dir).expect("link cal");
    assert_eq!(modules.link_source(&cal, "2.0.0", &ms_dir).expect("link cal again"), cal_link);
    assert_eq!(link_of(&cal_link), ms_dir);

    let ms_only: Vec<LockRow> = rows.iter().filter(|row| row.name == "ms").cloned().collect();
    let removed = modules.trim(&ms_only, &[("cal".to_owned(), "2.0.0".to_owned())]).expect("trim");
    assert_eq!(removed, strings(&["@acme+crm@1.0.0", "debug@4.0.0", "sources/crm/1.0.0"]));
    assert_eq!(entries(&case), strings(&["ms@2.0.0"]));
    assert!(case.package_dir("ms", "2.0.0").join("index.js").is_file(), "the named entry stays whole");
    assert!(fs::symlink_metadata(&crm_link).is_err(), "the source link that is not kept is gone");
    assert_eq!(link_of(&cal_link), ms_dir, "the kept source link stays");
    assert!(names_in(&case.modules_dir().join("tmp")).is_empty());
    for file in ["package.json", "index.js", "lib/a.js"] {
        assert_eq!(mode_of(&store_entry(&case, &rows[0]).join(file)), 0o444, "the store file {file} stays read-only");
    }
    assert!(case.modules_dir().join(MODULE_TREE_MARKER).is_file(), "the marker of the tree stays");

    // A source link goes only to a directory of the tree.
    for outside in [case.app(), case.modules_dir().join("../x"), PathBuf::from("relative/ms")] {
        let error = modules.link_source(&cal, "3.0.0", &outside).expect_err("a link out of the tree");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{}: {error}", outside.display());
    }
    assert!(fs::symlink_metadata(case.data().join("packages/sources/cal/3.0.0")).is_err(), "no link is made");
}

fn npm_name_error(result: Result<MaterializeReport, ModulesError>) -> String {
    match result {
        Err(ModulesError::Name(error)) => {
            assert_eq!(error.code, "npm_name", "{error}");
            error.message
        }
        other => panic!("expected an npm_name refusal, got {other:?}"),
    }
}

/// MD5: a row name, an edge key or an alias name that is a path is refused before any write.
#[test]
fn a_row_with_a_path_name_is_refused() {
    let case = Case::new();
    let good = stored(&case, "x", "1.0.0", "{}", "{}");
    let mut by_name = good.clone();
    by_name.name = "../x".to_owned();
    npm_name_error(case.materialize(&[by_name]));
    let by_key = stored(&case, "y", "1.0.0", r#"{"../x":{"range":"1","to":"1.0.0"}}"#, "{}");
    npm_name_error(case.materialize(&[good.clone(), by_key]));
    let by_peer_key = stored(&case, "y", "1.0.0", "{}", r#"{"../x":{"range":"1","to":"1.0.0"}}"#);
    npm_name_error(case.materialize(&[good.clone(), by_peer_key]));
    let by_alias = stored(&case, "y", "1.0.0", r#"{"z":{"range":"npm:../x@1","name":"../x","to":"1.0.0"}}"#, "{}");
    npm_name_error(case.materialize(&[good.clone(), by_alias]));
    assert!(entries(&case).is_empty(), "{:?}", entries(&case));
    for outside in ["packages/x@1.0.0", "x@1.0.0", "packages/modules/y@1.0.0/x"] {
        assert!(fs::symlink_metadata(case.data().join(outside)).is_err(), "{outside} is not written");
    }
    // The twin: the good row alone passes.
    assert_eq!(case.made(&[good]).made, strings(&["x@1.0.0"]));
}

/// MD6: an alias is a link under the alias name to the entry of its target; no entry of the alias name exists.
#[test]
fn an_alias_is_a_directory_of_its_target() {
    let case = Case::new();
    let rows = [
        stored(
            &case,
            "@isaacs/cliui",
            "8.0.2",
            concat!(
                r#"{"@x/sw":{"range":"npm:string-width@^4","name":"string-width","to":"4.2.3"},"#,
                r#""string-width":{"range":"^5.1.2","to":"5.1.2"},"#,
                r#""string-width-cjs":{"range":"npm:string-width@^4","name":"string-width","to":"4.2.3"}}"#
            ),
            "{}",
        ),
        stored(&case, "string-width", "4.2.3", "{}", "{}"),
        stored(&case, "string-width", "5.1.2", "{}", "{}"),
    ];
    case.made(&rows);
    let modules = case.entry("@isaacs/cliui", "8.0.2").join("node_modules");
    assert_eq!(link_of(&modules.join("string-width-cjs")), PathBuf::from("../../string-width@4.2.3/node_modules/string-width"));
    assert_eq!(link_of(&modules.join("string-width")), PathBuf::from("../../string-width@5.1.2/node_modules/string-width"));
    assert_eq!(link_of(&modules.join("@x/sw")), PathBuf::from("../../../string-width@4.2.3/node_modules/string-width"));
    assert_eq!(
        modules.join("@x/sw").canonicalize().expect("canonical scoped alias"),
        modules.join("string-width-cjs").canonicalize().expect("canonical alias"),
        "the scoped alias reaches the same entry"
    );
    assert_eq!(
        fs::read_to_string(modules.join("string-width-cjs/index.js")).expect("the alias reads the target"),
        "export const name = 'string-width@4.2.3'\n"
    );
    assert_eq!(entries(&case), strings(&["@isaacs+cliui@8.0.2", "string-width@4.2.3", "string-width@5.1.2"]));
}

/// MD7: two names that differ only in case are refused before any write; one name with two versions passes.
#[test]
fn names_that_differ_only_in_case_are_refused() {
    let case = Case::new();
    let rows = [stored(&case, "JSONStream", "1.0.0", "{}", "{}"), stored(&case, "jsonstream", "1.0.0", "{}", "{}")];
    match case.materialize(&rows) {
        Err(error @ ModulesError::Case(..)) => {
            let text = error.to_string();
            assert!(text.starts_with("npm_case_conflict: "), "{text}");
            assert!(text.contains("JSONStream") && text.contains("jsonstream"), "{text}");
        }
        other => panic!("expected npm_case_conflict, got {other:?}"),
    }
    assert!(entries(&case).is_empty(), "nothing is written: {:?}", entries(&case));

    let twin = [stored(&case, "JSONStream", "1.0.0", "{}", "{}"), stored(&case, "JSONStream", "2.0.0", "{}", "{}")];
    assert_eq!(case.made(&twin).made, strings(&["JSONStream@1.0.0", "JSONStream@2.0.0"]));
}

fn case_refused(case: &Case, rows: &[LockRow], parts: &[&str]) {
    match case.materialize(rows) {
        Err(error @ ModulesError::Case(..)) => {
            let text = error.to_string();
            assert!(parts.iter().all(|part| text.contains(part)), "{text}");
        }
        other => panic!("expected npm_case_conflict naming {parts:?}, got {other:?}"),
    }
}

/// MD9: the case rule of the layout (the resolver calls the same rule, `npm_deps.rs`
/// `the_case_rule_is_the_layout_of_the_tree`): two names conflict only when they are siblings in one directory.
#[test]
fn the_case_rule_is_the_layout_of_the_tree() {
    let case = Case::new();
    // Two names of one case key at other versions are other directories of `modules/`: accepted.
    let apart = [stored(&case, "JSONStream", "1.0.0", "{}", "{}"), stored(&case, "jsonstream", "2.0.0", "{}", "{}")];
    assert_eq!(case.made(&apart).made, strings(&["JSONStream@1.0.0", "jsonstream@2.0.0"]));

    // The same pair as two links of one entry: siblings in its `node_modules/`.
    let siblings =
        stored(&case, "a", "1.0.0", r#"{"JSONStream":{"range":"^1","to":"1.0.0"},"jsonstream":{"range":"^2","to":"2.0.0"}}"#, "{}");
    case_refused(&case, &[siblings, apart[0].clone(), apart[1].clone()], &["a@1.0.0", "JSONStream", "jsonstream"]);

    // A dependency key `Foo` of the package `foo`: the link and the package itself are siblings.
    let foo_one = stored(&case, "foo", "1.0.0", "{}", "{}");
    let foo_key = stored(&case, "foo", "2.0.0", r#"{"Foo":{"range":"npm:foo@^1","name":"foo","to":"1.0.0"}}"#, "{}");
    case_refused(&case, &[foo_key, foo_one.clone()], &["foo@2.0.0", "Foo"]);

    // A package that depends on another version of itself: the link would be the package's own directory.
    let foo_self = stored(&case, "foo", "2.0.0", r#"{"foo":{"range":"^1","to":"1.0.0"}}"#, "{}");
    case_refused(&case, &[foo_self, foo_one.clone()], &["foo@2.0.0/node_modules/foo"]);

    // The twin: `foo` with another dependency key passes.
    let foo_bar = stored(&case, "foo", "2.0.0", r#"{"bar":{"range":"npm:foo@^1","name":"foo","to":"1.0.0"}}"#, "{}");
    assert_eq!(case.made(&[foo_bar, foo_one]).made, strings(&["foo@1.0.0", "foo@2.0.0"]));
}

/// MD10: an entry records the integrity of its row; one whose row has another integrity at the same name and version is
/// made again, also when its `package.json` bytes are equal (copies have no shared inode to tell them apart).
#[test]
fn an_entry_of_another_integrity_is_made_again() {
    let case = Case::new();
    let modules = Modules::open_with_link_for_tests(&case.data(), cross_device).expect("open");
    let first = [stored_with(&case, "ms", "2.0.0", "{}", "{}", &[RawEntry::File(b("package/lib.js"), b("first\n"))])];
    let second = [stored_with(&case, "ms", "2.0.0", "{}", "{}", &[RawEntry::File(b("package/lib.js"), b("second\n"))])];
    assert_ne!(first[0].integrity, second[0].integrity);
    assert_eq!(modules.materialize(&case.store(), &first, &case.app()).expect("first").made, strings(&["ms@2.0.0"]));
    assert_eq!(modules.materialize(&case.store(), &first, &case.app()).expect("again").kept, strings(&["ms@2.0.0"]));
    let report = modules.materialize(&case.store(), &second, &case.app()).expect("second");
    assert_eq!(report.made, strings(&["ms@2.0.0"]), "{report:?}");
    assert_eq!(fs::read_to_string(case.package_dir("ms", "2.0.0").join("lib.js")).expect("lib.js"), "second\n");
}

fn cross_device(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::CrossesDevices))
}

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn git_identity(sha: &str) -> GitIdentity {
    GitIdentity::parse(&format!("github.com/acme/lib#{sha}")).expect("identity")
}

/// The git archive of `lib 1.0.0` at the commit `sha` (the file `sha.txt` holds it), with the files `extra` below
/// its top.
fn git_archive(sha: &str, extra: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut files = vec![("package.json".to_owned(), b("{\"name\":\"lib\",\"version\":\"1.0.0\"}")), ("sha.txt".to_owned(), b(sha))];
    files.extend_from_slice(extra);
    git_archive_tgz(&format!("lib-{sha}"), &files, Some(sha))
}

/// A git row of `lib 1.0.0` from the commit `sha`, whose tree is put in the store of `case`.
fn git_row(case: &Case, sha: &str) -> LockRow {
    let commit = Sha40::parse(sha).expect("sha");
    let git = GitUnpack { subdir: None, sha: &commit, comment_required: true };
    let (_, tree) = case.store().put_tree(None, &git_archive(sha, &[]), &LIMITS, &git).expect("put the tree");
    let mut row = row("lib", "1.0.0", &tree.to_text(), "{}", "{}");
    row.git = Some(git_identity(sha));
    row.resolved = format!("git+https://{}", git_identity(sha).text());
    row
}

/// A git row reads its tree from the git namespace of the store: a missing tree names the row with its identity, a
/// tarball value on a git row is refused, and a tree entry stamps its entry with the namespace.
#[test]
fn a_git_row_reads_its_tree() {
    let case = Case::new();
    let git_a = git_row(&case, SHA_A);
    case.made(std::slice::from_ref(&git_a));
    let lib = NpmName::parse("lib").expect("name");
    let entry = case.modules().package_dir(&lib, &NpmVersion::parse("1.0.0").expect("version"), git_a.git.as_ref());
    assert_eq!(fs::read_to_string(entry.join("sha.txt")).expect("sha.txt"), SHA_A);
    assert!(git_a.integrity.starts_with("ftree-sha512-"), "{}", git_a.integrity);
    let stamp = fs::read_to_string(entry.parent().and_then(Path::parent).expect("entry").join(".integrity")).expect("stamp");
    assert!(stamp.starts_with("ftree-sha512/") && stamp.len() == "ftree-sha512/".len() + 128, "{stamp}");
    assert!(case.modules().has_files_of(&case.store(), &git_a));

    // The tree of another commit was never put.
    let commit = Sha40::parse(SHA_B).expect("sha");
    let git = GitUnpack { subdir: None, sha: &commit, comment_required: true };
    let other = Case::new();
    let (_, tree_b) = other.store().put_tree(None, &git_archive(SHA_B, &[]), &LIMITS, &git).expect("put elsewhere");
    let mut lost = row("lib", "1.0.0", &tree_b.to_text(), "{}", "{}");
    lost.git = Some(git_identity(SHA_B));
    match case.materialize(&[lost.clone()]) {
        Err(ModulesError::StoreMissing(label)) => assert_eq!(label, format!("lib@1.0.0 from {}", git_identity(SHA_B).text())),
        other => panic!("expected StoreMissing, got {other:?}"),
    }
    assert!(!case.modules().has_files_of(&case.store(), &lost));

    // A git row with a tarball value, and a registry row with a tree value, are refused.
    let mut tarball_on_git = stored(&case, "lib", "1.0.0", "{}", "{}");
    tarball_on_git.git = Some(git_identity(SHA_B));
    let mut tree_on_registry = git_a.clone();
    tree_on_registry.git = None;
    for refused in [tarball_on_git, tree_on_registry] {
        match case.materialize(std::slice::from_ref(&refused)) {
            Err(ModulesError::Name(error)) => assert_eq!(error.code, "npm_metadata"),
            other => panic!("expected npm_metadata, got {other:?}"),
        }
        assert!(!case.modules().has_files_of(&case.store(), &refused));
    }
}

/// A git row has an entry directory of its own: not the registry one, not one of another commit. An edge with `git`
/// links to the git entry; the trim keeps all three.
#[test]
fn a_git_row_has_its_own_entry_directory() {
    let lib = NpmName::parse("lib").expect("name");
    let (a, b_identity) = (git_identity(SHA_A), git_identity(SHA_B));
    let registry_dir = entry_dir_name(&lib, "1.0.0", None);
    let a_dir = entry_dir_name(&lib, "1.0.0", Some(&a));
    let b_dir = entry_dir_name(&lib, "1.0.0", Some(&b_identity));
    assert_eq!(registry_dir, "lib@1.0.0");
    assert_eq!(BTreeSet::from([&registry_dir, &a_dir, &b_dir]).len(), 3, "{registry_dir} {a_dir} {b_dir}");
    for dir in [&a_dir, &b_dir] {
        let hex = dir.strip_prefix("lib@1.0.0_git_").expect("the git form");
        assert!(hex.len() == 16 && hex.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)), "{dir}");
        // A registry version cannot copy the suffix: `_` is in no npm version, and a pre-release with `-git-` is
        // another directory (security NOTE 5).
        let suffix = dir.strip_prefix("lib@").expect("the name part");
        assert!(NpmVersion::parse(suffix).is_err(), "{suffix}");
        let crafted = format!("1.0.0-git-{hex}");
        assert!(NpmVersion::parse(&crafted).is_ok(), "{crafted}");
        assert_ne!(&entry_dir_name(&lib, &crafted, None), dir);
        let link = ferrobase_packages::npm::source_link_name;
        assert_ne!(link(&crafted, None), link("1.0.0", Some(SHA_A)));
    }
    let link = ferrobase_packages::npm::source_link_name("1.0.0", Some(SHA_A));
    assert!(link.starts_with("1.0.0_git_") && ferrobase_packages::npm::is_source_link_name(&link), "{link}");
    assert!(!ferrobase_packages::npm::is_source_link_name("1.0.0_git_0123"), "a short hex");

    let case = Case::new();
    let registry = stored(&case, "lib", "1.0.0", "{}", "{}");
    let (git_a, git_b) = (git_row(&case, SHA_A), git_row(&case, SHA_B));
    let edges = format!(r#"{{"lib":{{"range":"github:acme/lib","to":"1.0.0","git":"{}"}}}}"#, a.text());
    let crm = stored(&case, "@acme/crm", "1.0.0", &edges, "{}");
    let rows = vec![registry.clone(), git_a.clone(), git_b, crm];
    case.made(&rows);
    let expected = BTreeSet::from(["@acme+crm@1.0.0".to_owned(), registry_dir.clone(), a_dir.clone(), b_dir.clone()]);
    assert_eq!(entries(&case).into_iter().collect::<BTreeSet<_>>(), expected);
    let link = link_of(&case.entry("@acme/crm", "1.0.0").join("node_modules/lib"));
    assert_eq!(link, PathBuf::from(format!("../../{a_dir}/node_modules/lib")));
    let git_package = case.modules().package_dir(&lib, &NpmVersion::parse("1.0.0").expect("version"), Some(&a));
    assert_eq!(fs::read_to_string(git_package.join("sha.txt")).expect("sha.txt"), SHA_A);
    assert!(case.modules().has_files_of(&case.store(), &git_a));

    let removed = case.modules().trim(&rows, &[]).expect("trim");
    assert!(removed.is_empty(), "{removed:?}");
    assert_eq!(entries(&case).into_iter().collect::<BTreeSet<_>>(), expected);
    let removed = case.modules().trim(&[registry], &[]).expect("trim");
    assert_eq!(removed.into_iter().collect::<BTreeSet<_>>(), BTreeSet::from(["@acme+crm@1.0.0".to_owned(), a_dir, b_dir]));
}

/// Two rows of one `(name, version, git)` are one entry twice; an edge whose `git` names no row goes to nothing.
#[test]
fn the_lock_checks_key_by_git() {
    let case = Case::new();
    let git_a = git_row(&case, SHA_A);
    assert!(matches!(case.materialize(&[git_a.clone(), git_a.clone()]), Err(ModulesError::Duplicate(_))));
    let edges = format!(r#"{{"lib":{{"range":"github:acme/lib","to":"1.0.0","git":"{}"}}}}"#, git_identity(SHA_B).text());
    let crm = stored(&case, "@acme/crm", "1.0.0", &edges, "{}");
    let registry = stored(&case, "lib", "1.0.0", "{}", "{}");
    assert!(matches!(case.materialize(&[crm, git_a, registry]), Err(ModulesError::EdgeMissing(_, _))));

    // The edge names the identity of a row and another version: its link would go to a directory that no row makes.
    let mut git_a_two = git_row(&case, SHA_A);
    git_a_two.version = "2.0.0".to_owned();
    let edges = format!(r#"{{"lib":{{"range":"github:acme/lib","to":"1.0.0","git":"{}"}}}}"#, git_identity(SHA_A).text());
    let crm = stored(&case, "@acme/crm", "1.0.0", &edges, "{}");
    let refused = case.materialize(&[crm, git_a_two]);
    assert!(matches!(&refused, Err(ModulesError::EdgeMissing(_, to)) if to.starts_with("lib@1.0.0 from ")), "{refused:?}");
}

/// The `git` field of an edge goes through the JSON; it never goes with `name`, nor to the app.
#[test]
fn an_edge_json_with_git_round_trips() {
    let identity = git_identity(SHA_A);
    let mut edges = BTreeMap::new();
    let edge =
        Edge { range: "github:acme/lib".to_owned(), name: None, to: EdgeTarget::Version("1.0.0".to_owned()), git: Some(identity.clone()) };
    edges.insert("lib".to_owned(), edge);
    let text = edges_json(&edges);
    assert_eq!(text, format!(r#"{{"lib":{{"range":"github:acme/lib","to":"1.0.0","git":"{}"}}}}"#, identity.text()));
    assert_eq!(parse_edges(&text).expect("parse"), edges);
    for bad in [
        format!(r#"{{"lib":{{"range":"github:acme/lib","name":"lib","to":"1.0.0","git":"{}"}}}}"#, identity.text()),
        r#"{"lib":{"range":"github:acme/lib","to":"1.0.0","git":"not an identity"}}"#.to_owned(),
        r#"{"lib":{"range":"github:acme/lib","to":"1.0.0","git":1}}"#.to_owned(),
        format!(r#"{{"lib":{{"range":"github:acme/lib","to":"app","git":"{}"}}}}"#, identity.text()),
    ] {
        assert_eq!(parse_edges(&bad).expect_err(&bad).code, "npm_metadata", "{bad}");
    }
}
