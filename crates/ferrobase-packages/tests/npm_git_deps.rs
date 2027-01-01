//! Tests of git edges in the npm dependency resolver (lane git, Task 7): the rows and edges of git dependencies, the
//! trust of their fetches (R6), the reuse of a locked commit (P4), the identity of one repo in two cases (R16), and the
//! rule that a peer and a pin never take a git row (R3, RL8).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{GitIdentity, LockRow, PackageName};
use ferrobase_packages::npm::git::fake::{FakeComment, FakeCommit, FakeForge, FakeKind, FakeRepo, git_archive_tgz};
use ferrobase_packages::npm::git::{Forge, GIT_BUDGET, GitRepo, GitSettings, GitSpec, GitTree, GitWork, HttpForge, Sha40, Trust};
use ferrobase_packages::npm::store::make_writable_for_tests;
use ferrobase_packages::npm::{
    AppPin, DepsInput, DepsRefusal, DepsRoot, FetchError, Metadata, NpmName, NpmVersion, Packument, Platform, Resolved, Store,
    UnpackLimits, resolve_deps,
};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

const LIMITS: UnpackLimits = UnpackLimits { max_bytes: 64 * 1024 * 1024, max_entries: 100_000 };
const HANG_GUARD: Duration = Duration::from_secs(60);
const INTEGRITY: &str = "sha512-z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP+DGNKHfuwvY7kxvUdBeoGlODJ6+SfaPg==";
const TOKEN: &str = "deps-forge-token";
/// The commit of `main` of acme/lib.
const MAIN: &str = "1111111111111111111111111111111111111111";
/// The commit of the tag `v2` of acme/lib, and the head of `main` after it moved: the same version, other files.
const MOVED: &str = "2222222222222222222222222222222222222222";
/// The one commit of acme/mid.
const MID: &str = "3333333333333333333333333333333333333333";
/// The one commit of acme/crm.
const CRM: &str = "4444444444444444444444444444444444444444";
/// The one commit of acme/zed (`zed@1.0.0`, which depends on acme/mid).
const ZED: &str = "5555555555555555555555555555555555555555";
/// The one commit of acme/top (`top@1.0.0`, which depends on acme/zed).
const TOP: &str = "6666666666666666666666666666666666666666";
/// The commit of `main` of acme/mid after it moved (same `package.json`).
const MID_MOVED: &str = "7777777777777777777777777777777777777777";
/// The commit of acme/zed whose `package.json` also needs a repo that is gone.
const ZED_GONE: &str = "8888888888888888888888888888888888888888";
/// The commit of acme/crm whose `package.json` names `zed` at `ZED_GONE` as an optional dependency.
const CRM_OPTIONAL: &str = "9999999999999999999999999999999999999999";

/// A data directory below a private parent; its store entries are made writable before the tempdir drops.
struct Data {
    parent: tempfile::TempDir,
}

impl Data {
    fn new() -> Data {
        let data = Data { parent: ferrobase_testlog::private_tempdir() };
        fs::create_dir(data.path()).expect("data dir");
        fs::set_permissions(data.path(), fs::Permissions::from_mode(0o700)).expect("data mode");
        data
    }

    fn path(&self) -> PathBuf {
        self.parent.path().join("data")
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        // A failure here leaves a tempdir that cannot drop; the test has its own result.
        let _ = make_writable_for_tests(&self.path());
    }
}

fn name(text: &str) -> NpmName {
    NpmName::parse(text).expect("name")
}

fn linux() -> Platform {
    Platform { os: "linux".to_owned(), cpu: "x64".to_owned(), libc: Some("glibc".to_owned()) }
}

type Files = Vec<(String, Vec<u8>)>;

fn files(list: &[(&str, &str)]) -> Files {
    list.iter().map(|(path, data)| ((*path).to_owned(), data.as_bytes().to_vec())).collect()
}

fn commit(sha: &str, files: Files) -> FakeCommit {
    FakeCommit { sha: sha.to_owned(), files, comment: FakeComment::Sha }
}

fn repo(parts: &[&str], refs: &[(&str, &str)], commits: Vec<FakeCommit>) -> FakeRepo {
    FakeRepo {
        parts: parts.iter().map(|part| (*part).to_owned()).collect(),
        refs: refs.iter().map(|(name, sha)| ((*name).to_owned(), (*sha).to_owned())).collect(),
        peeled: Vec::new(),
        head: Some("refs/heads/main".to_owned()),
        commits,
    }
}

/// A private forge with three repos: acme/lib (`main` and the tag `v2`: `lib@1.0.0` at two commits), acme/mid
/// (`mid@1.0.0`, which depends on acme/lib#main) and acme/crm (`@acme/crm@1.0.0`, which depends on acme/mid), and the
/// git trees that the tests load from it, all with a trusted fetch and the token of the forge.
struct World {
    data: Data,
    fake: FakeForge,
    settings: GitSettings,
    work: GitWork,
}

impl World {
    async fn new() -> World {
        let lib = |marker: &str| files(&[("package.json", r#"{"name":"lib","version":"1.0.0"}"#), ("index.js", marker)]);
        let placeholder = || files(&[("package.json", "{}")]);
        let repos = vec![
            repo(
                &["acme", "lib"],
                &[("refs/heads/main", MAIN), ("refs/tags/v2", MOVED)],
                vec![commit(MAIN, lib("a")), commit(MOVED, lib("b"))],
            ),
            // The commits that no ref names yet: a test of a branch that moves serves them (`serve`).
            repo(&["acme", "mid"], &[("refs/heads/main", MID)], vec![commit(MID, placeholder()), commit(MID_MOVED, placeholder())]),
            repo(&["acme", "crm"], &[("refs/heads/main", CRM)], vec![commit(CRM, placeholder()), commit(CRM_OPTIONAL, placeholder())]),
            repo(&["acme", "zed"], &[("refs/heads/main", ZED)], vec![commit(ZED, placeholder()), commit(ZED_GONE, placeholder())]),
            repo(&["acme", "top"], &[("refs/heads/main", TOP)], vec![commit(TOP, placeholder())]),
        ];
        let fake = FakeForge::start_private(FakeKind::Gitea, repos, TOKEN).await;
        let host = fake.host_item();
        let settings = || {
            GitSettings::new(LIMITS.max_bytes)
                .with_host(&host, fake.kind().setting())
                .and_then(|settings| settings.with_token(&host, Zeroizing::new(TOKEN.to_owned())))
                .expect("the settings")
        };
        let forge: Arc<dyn Forge> = Arc::new(HttpForge::new(settings(), Arc::new(Semaphore::new(2))).expect("the forge"));
        let world = World { data: Data::new(), settings: settings(), work: GitWork::new(forge, GIT_BUDGET), fake };
        // The specs in the package.json of mid and crm name the port of the fake.
        let mid_json = format!(r#"{{"name":"mid","version":"1.0.0","dependencies":{{"lib":"{}"}}}}"#, world.spec("lib", "#main"));
        let crm_json = format!(r#"{{"name":"@acme/crm","version":"1.0.0","dependencies":{{"mid":"{}"}}}}"#, world.spec("mid", ""));
        world.fake.replace_archive(MID, git_archive_tgz(&format!("mid-{MID}"), &files(&[("package.json", &mid_json)]), Some(MID)));
        world.fake.replace_archive(CRM, git_archive_tgz(&format!("crm-{CRM}"), &files(&[("package.json", &crm_json)]), Some(CRM)));
        let zed_json = format!(r#"{{"name":"zed","version":"1.0.0","dependencies":{{"mid":"{}"}}}}"#, world.spec("mid", ""));
        let top_json = format!(r#"{{"name":"top","version":"1.0.0","dependencies":{{"zed":"{}"}}}}"#, world.spec("zed", ""));
        world.fake.replace_archive(ZED, git_archive_tgz(&format!("zed-{ZED}"), &files(&[("package.json", &zed_json)]), Some(ZED)));
        world.fake.replace_archive(TOP, git_archive_tgz(&format!("top-{TOP}"), &files(&[("package.json", &top_json)]), Some(TOP)));
        world
    }

    /// The spec text of the repo acme/`repo` with `committish` (`""` or `#…`).
    fn spec(&self, repo: &str, committish: &str) -> String {
        format!("git+http://{}/acme/{repo}{committish}", self.fake.host_item())
    }

    /// The tree of `spec`, loaded now (trusted, with the token of the forge).
    async fn tree(&self, spec: &str) -> Arc<GitTree> {
        let spec = GitSpec::parse_dep(spec).expect("the spec").expect("a git spec");
        let store = Store::open(&self.data.path()).expect("the store");
        let tree = tokio::time::timeout(HANG_GUARD, self.work.tree(&spec, &self.settings, &store, &LIMITS, Trust::Trusted))
            .await
            .expect("the tree did not end")
            .expect("the tree");
        assert!(tree.token, "the fake is private: the trusted load sends the token");
        Arc::new(tree)
    }

    /// The identity text of acme/`repo` at `sha`.
    fn identity(&self, repo: &str, sha: &str) -> String {
        format!("{}/acme/{repo}#{sha}", self.fake.host_item())
    }

    /// The repo label of acme/`repo`.
    fn label(&self, repo: &str) -> String {
        format!("{}/acme/{repo}", self.fake.host_item())
    }
}

/// The packuments of the registry and the git trees by spec text. A git spec of no tree is `git_not_found`. Each ask is
/// recorded with its trust; as the loader, a tree that an untrusted ask gets says that it sent no token. A spec of
/// `private` is a private repo: an untrusted ask of it is `git_auth`.
struct GitMeta {
    packuments: BTreeMap<NpmName, Arc<Packument>>,
    trees: BTreeMap<String, Arc<GitTree>>,
    asked: Vec<(String, Trust)>,
    private: BTreeSet<String>,
    /// A trusted ask of one of these specs gets this tree: a branch that moved between an untrusted and a trusted ask.
    moved: BTreeMap<String, Arc<GitTree>>,
}

impl GitMeta {
    fn new(packuments: Vec<Arc<Packument>>, trees: Vec<(String, Arc<GitTree>)>) -> GitMeta {
        GitMeta {
            packuments: packuments.into_iter().map(|packument| (packument.name.clone(), packument)).collect(),
            // Each tree also answers the spec of its commit, `git+https://<identity>`: the fetch of a locked commit.
            trees: trees
                .iter()
                .map(|(_, tree)| (format!("git+https://{}", tree.identity.text()), tree.clone()))
                .chain(trees.iter().cloned())
                .collect(),
            asked: Vec::new(),
            private: BTreeSet::new(),
            moved: BTreeMap::new(),
        }
    }
}

impl Metadata for GitMeta {
    fn packument(&mut self, name: &NpmName) -> Result<Arc<Packument>, FetchError> {
        self.packuments.get(name).cloned().ok_or_else(|| FetchError { code: "npm_not_found", message: format!("no {}", name.as_str()) })
    }

    fn git_tree(&mut self, spec: &GitSpec, trust: Trust) -> Result<Arc<GitTree>, FetchError> {
        self.asked.push((spec.text().to_owned(), trust));
        if trust == Trust::Untrusted && self.private.contains(spec.text()) {
            return Err(FetchError { code: "git_auth", message: "the host asks for a token".to_owned() });
        }
        let moved = self.moved.get(spec.text()).filter(|_| trust == Trust::Trusted);
        let tree = moved
            .or_else(|| self.trees.get(spec.text()))
            .ok_or_else(|| FetchError { code: "git_not_found", message: "no such repo or commit".to_owned() })?;
        let mut tree = GitTree::clone(tree);
        tree.token &= trust == Trust::Trusted;
        tree.trust = trust;
        Ok(Arc::new(tree))
    }
}

/// One version entry: `body` is more JSON fields (with a leading comma), or empty.
fn entry(package: &str, version: &str, body: &str) -> String {
    format!(
        "\"{version}\": {{\"name\": \"{package}\", \"version\": \"{version}\", \"dist\": {{\"tarball\": \"http://r.test/{package}-{version}.tgz\", \"integrity\": \"{INTEGRITY}\"}}{body}}}"
    )
}

fn packument(package: &str, versions: &[(&str, &str)]) -> Arc<Packument> {
    let entries: Vec<String> = versions.iter().map(|(version, body)| entry(package, version, body)).collect();
    let latest = versions.last().map_or("0.0.0", |(version, _)| *version);
    let text = format!("{{\"name\": \"{package}\", \"dist-tags\": {{\"latest\": \"{latest}\"}}, \"versions\": {{{}}}}}", entries.join(","));
    Arc::new(Packument::parse(text.as_bytes(), &name(package)).expect("packument"))
}

/// The registry root `crm` from the npm package `crm@1.0.0` with `body`.
fn registry_root(body: &str) -> DepsRoot {
    registry_root_of("crm", "crm", body)
}

/// The registry root `package` from the npm package `npm@1.0.0` with `body`.
fn registry_root_of(package: &str, npm: &str, body: &str) -> DepsRoot {
    let meta = packument(npm, &[("1.0.0", body)]).versions.get("1.0.0").expect("version").clone();
    DepsRoot { package: PackageName::parse(package).expect("package"), npm: name(npm), meta, git: None }
}

/// The root `crm` from the git tree `tree`.
fn git_root(tree: &Arc<GitTree>) -> DepsRoot {
    git_root_of("crm", tree)
}

/// The root `package` from the git tree `tree`.
fn git_root_of(package: &str, tree: &Arc<GitTree>) -> DepsRoot {
    DepsRoot {
        package: PackageName::parse(package).expect("package"),
        npm: tree.name.clone(),
        meta: tree.meta.clone(),
        git: Some(tree.clone()),
    }
}

/// `"dependencies": {…}` of `items`, with a leading comma.
fn deps(field: &str, items: &[(&str, &str)]) -> String {
    let items: Vec<String> = items.iter().map(|(key, spec)| format!("\"{key}\": \"{spec}\"")).collect();
    format!(", \"{field}\": {{{}}}", items.join(", "))
}

struct Run<'a> {
    roots: Vec<DepsRoot>,
    pins: Vec<AppPin>,
    locked: Vec<LockRow>,
    kept: Vec<PackageName>,
    package_npm_names: BTreeSet<NpmName>,
    /// The installed git packages that are recorded as trusted.
    trusted: BTreeSet<String>,
    meta: &'a mut GitMeta,
}

impl Run<'_> {
    fn resolve(self) -> Result<Resolved, DepsRefusal> {
        let platform = linux();
        let input = DepsInput {
            roots: &self.roots,
            pins: &self.pins,
            locked: &self.locked,
            kept: &self.kept,
            package_npm_names: &self.package_npm_names,
            trusted: &self.trusted,
            platform: &platform,
        };
        resolve_deps(&input, self.meta)
    }
}

fn run(roots: Vec<DepsRoot>, meta: &mut GitMeta) -> Run<'_> {
    let package_npm_names = roots.iter().map(|root| root.npm.clone()).collect();
    let trusted = BTreeSet::from(["crm".to_owned()]);
    Run { roots, pins: Vec::new(), locked: Vec::new(), kept: Vec::new(), package_npm_names, trusted, meta }
}

/// Each row as `(name, version, git text)`.
fn row_keys(resolved: &Resolved) -> BTreeSet<(String, String, String)> {
    resolved
        .rows
        .iter()
        .map(|row| (row.name.clone(), row.version.clone(), row.git.as_ref().map_or_else(String::new, GitIdentity::text)))
        .collect()
}

fn keys(items: &[(&str, &str, &str)]) -> BTreeSet<(String, String, String)> {
    items.iter().map(|(name, version, git)| ((*name).to_owned(), (*version).to_owned(), (*git).to_owned())).collect()
}

fn row<'a>(resolved: &'a Resolved, name: &str, git: Option<&str>) -> &'a LockRow {
    resolved
        .rows
        .iter()
        .find(|row| row.name == name && row.git.as_ref().map(GitIdentity::text).as_deref() == git)
        .unwrap_or_else(|| panic!("no row {name} {git:?} in {:?}", row_keys(resolved)))
}

fn fetch(name: &str, label: &str, sha: &str, token: bool) -> (String, String, String, bool) {
    (name.to_owned(), label.to_owned(), sha.to_owned(), token)
}

/// A registry package names a git dependency: the fetch is untrusted (no token), and so is the fetch of each git
/// dependency below it. The git row has its own key beside a registry row of the same version, which a range takes.
#[tokio::test]
async fn a_git_dependency_of_a_registry_package() {
    let world = World::new().await;
    let (mid_spec, lib_spec) = (world.spec("mid", ""), world.spec("lib", "#main"));
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let other = packument("other", &[("1.0.0", &deps("dependencies", &[("lib", "^1.0.0")]))]);
    let mut meta = GitMeta::new(vec![other, packument("lib", &[("1.0.0", "")])], trees.clone());
    let root = registry_root(&deps("dependencies", &[("mid", &mid_spec), ("other", "^1")]));
    let resolved = run(vec![root], &mut meta).resolve().expect("resolved");

    let (mid, lib) = (world.identity("mid", MID), world.identity("lib", MAIN));
    let expected =
        keys(&[("crm", "1.0.0", ""), ("other", "1.0.0", ""), ("lib", "1.0.0", ""), ("mid", "1.0.0", &mid), ("lib", "1.0.0", &lib)]);
    assert_eq!(row_keys(&resolved), expected);
    let mut asked = meta.asked.clone();
    asked.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(asked, vec![(lib_spec.clone(), Trust::Untrusted), (mid_spec.clone(), Trust::Untrusted)]);
    let lib_row = row(&resolved, "lib", Some(&lib));
    assert_eq!(lib_row.integrity, trees[1].1.integrity.to_text());
    assert_eq!(lib_row.resolved, format!("git+https://{lib}"));
    assert_eq!(lib_row.package, None);
    assert_eq!(
        row(&resolved, "crm", None).dependencies,
        format!(r#"{{"mid":{{"range":"{mid_spec}","to":"1.0.0","git":"{mid}"}},"other":{{"range":"^1","to":"1.0.0"}}}}"#)
    );
    assert_eq!(row(&resolved, "mid", Some(&mid)).dependencies, format!(r#"{{"lib":{{"range":"{lib_spec}","to":"1.0.0","git":"{lib}"}}}}"#));
    assert_eq!(row(&resolved, "other", None).dependencies, r#"{"lib":{"range":"^1.0.0","to":"1.0.0"}}"#);
    assert_eq!(resolved.git_fetches, vec![fetch("lib", &world.label("lib"), MAIN, false), fetch("mid", &world.label("mid"), MID, false)]);
}

/// The git dependencies of a git package of the operator are fetched trusted, below each trusted git row.
#[tokio::test]
async fn a_git_dependency_of_a_git_package_is_trusted() {
    let world = World::new().await;
    let (crm_spec, mid_spec, lib_spec) = (world.spec("crm", ""), world.spec("mid", ""), world.spec("lib", "#main"));
    let crm = world.tree(&crm_spec).await;
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let mut meta = GitMeta::new(Vec::new(), trees);
    let resolved = run(vec![git_root(&crm)], &mut meta).resolve().expect("resolved");

    let crm_identity = world.identity("crm", CRM);
    let expected = keys(&[
        ("@acme/crm", "1.0.0", &crm_identity),
        ("mid", "1.0.0", &world.identity("mid", MID)),
        ("lib", "1.0.0", &world.identity("lib", MAIN)),
    ]);
    assert_eq!(row_keys(&resolved), expected);
    assert_eq!(meta.asked, vec![(mid_spec, Trust::Trusted), (lib_spec, Trust::Trusted)]);
    let root = row(&resolved, "@acme/crm", Some(&crm_identity));
    assert_eq!(root.package.as_deref(), Some("crm"));
    assert_eq!(root.integrity, crm.integrity.to_text());
    assert_eq!(root.resolved, format!("git+https://{crm_identity}"));
    assert_eq!(
        resolved.git_fetches,
        vec![
            fetch("@acme/crm", &world.label("crm"), CRM, true),
            fetch("lib", &world.label("lib"), MAIN, true),
            fetch("mid", &world.label("mid"), MID, true),
        ]
    );
}

/// D6: the root of a git `peerSources` of a registry package is fetched untrusted, and so is each git dependency below it
/// (R6): no fetch of the resolve is trusted and none sends the token.
#[tokio::test]
async fn a_git_dependency_of_an_untrusted_git_root_is_untrusted() {
    let world = World::new().await;
    let (crm_spec, mid_spec, lib_spec) = (world.spec("crm", ""), world.spec("mid", ""), world.spec("lib", "#main"));
    let mut crm = GitTree::clone(&*world.tree(&crm_spec).await);
    (crm.trust, crm.token) = (Trust::Untrusted, false);
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let mut meta = GitMeta::new(Vec::new(), trees);
    let resolved = run(vec![git_root(&Arc::new(crm))], &mut meta).resolve().expect("resolved");

    assert_eq!(asks(&meta), vec![(lib_spec, false), (mid_spec, false)]);
    assert!(resolved.git_fetches.iter().all(|(_, _, _, token)| !token), "{:?}", resolved.git_fetches);
}

/// A locked edge of the same spec text keeps its commit after the branch moved: nothing is fetched (P4).
#[tokio::test]
async fn a_branch_dependency_keeps_its_locked_sha() {
    let world = World::new().await;
    let lib_spec = world.spec("lib", "#main");
    let locked_tree = world.tree(&lib_spec).await;
    world.fake.set_ref("refs/heads/main", MOVED);
    let moved = world.tree(&lib_spec).await;
    assert_eq!(moved.identity.sha(), MOVED, "the branch moved");
    let lib = world.identity("lib", MAIN);
    let locked = vec![
        LockRow {
            name: "crm".to_owned(),
            version: "1.0.0".to_owned(),
            integrity: INTEGRITY.to_owned(),
            resolved: "http://r.test/crm-1.0.0.tgz".to_owned(),
            package: Some("crm".to_owned()),
            dependencies: format!(r#"{{"lib":{{"range":"{lib_spec}","to":"1.0.0","git":"{lib}"}}}}"#),
            peers: "{}".to_owned(),
            optional: false,
            os: Vec::new(),
            cpu: Vec::new(),
            libc: Vec::new(),
            git: None,
        },
        LockRow {
            name: "lib".to_owned(),
            version: "1.0.0".to_owned(),
            integrity: locked_tree.integrity.to_text(),
            resolved: format!("git+https://{lib}"),
            package: None,
            dependencies: "{}".to_owned(),
            peers: "{}".to_owned(),
            optional: false,
            os: Vec::new(),
            cpu: Vec::new(),
            libc: Vec::new(),
            git: Some(GitIdentity::parse(&lib).expect("identity")),
        },
    ];
    let mut meta = GitMeta::new(Vec::new(), vec![(lib_spec.clone(), moved)]);
    let mut work = run(vec![registry_root(&deps("dependencies", &[("lib", &lib_spec)]))], &mut meta);
    work.locked = locked.clone();
    let resolved = work.resolve().expect("resolved");
    assert_eq!(row_keys(&resolved), keys(&[("crm", "1.0.0", ""), ("lib", "1.0.0", &lib)]));
    assert_eq!(row(&resolved, "lib", Some(&lib)), &locked[1], "the locked row, unchanged");
    assert!(meta.asked.is_empty(), "no git fetch: {:?}", meta.asked);
    assert!(resolved.git_fetches.is_empty());

    // A new spec text of the dependant moves it (P4).
    let tagged = world.spec("lib", "#v2");
    let mut meta = GitMeta::new(Vec::new(), vec![(tagged.clone(), world.tree(&tagged).await)]);
    let mut work = run(vec![registry_root(&deps("dependencies", &[("lib", &tagged)]))], &mut meta);
    work.locked = locked;
    let resolved = work.resolve().expect("resolved");
    assert_eq!(row_keys(&resolved), keys(&[("crm", "1.0.0", ""), ("lib", "1.0.0", &world.identity("lib", MOVED))]));
    assert_eq!(meta.asked, vec![(tagged, Trust::Untrusted)]);
}

/// The tree of `base` as the spec `text` of github.com gives it: the identity that the forge of the spec makes.
fn as_github(base: &GitTree, text: &str) -> (String, Arc<GitTree>) {
    let spec = GitSpec::parse_dep(text).expect("the spec").expect("a git spec");
    let repo = GitRepo::of_spec(&spec, &GitSettings::new(LIMITS.max_bytes)).expect("a built-in host");
    let identity = repo.identity(&Sha40::parse(MAIN).expect("sha"), None).expect("identity");
    assert_eq!(repo.label(), "github.com/acme/lib", "{text}: the label is lower case (R16)");
    assert_eq!(identity.text(), format!("github.com/acme/lib#{MAIN}"), "{text}: the identity is lower case (R16)");
    let mut tree = base.clone();
    tree.meta.tarball = format!("git+https://{}", identity.text());
    tree.identity = identity;
    tree.spec = spec;
    (text.to_owned(), Arc::new(tree))
}

/// The lock reuse compares the repo and the directory of a spec with a locked identity, in lower case for github.com
/// and bitbucket.org only (R16), at any commit.
#[test]
fn a_spec_names_the_repo_of_an_identity() {
    let spec = |text: &str| GitSpec::parse_dep(text).expect("the spec").expect("a git spec");
    let identity = |text: &str| GitIdentity::parse(text).expect("identity");
    let lib = identity(&format!("github.com/acme/lib#{MAIN}"));
    for text in ["github:Acme/Lib", "Acme/Lib#main", "git+https://GitHub.com/acme/LIB.git#v1", "github:acme/lib"] {
        assert!(GitRepo::spec_names(&spec(text), &lib), "{text}");
    }
    for text in ["github:acme/lib2", "github:acme/lib#main::path:sub", "gitlab:acme/lib", "git+https://github.com:8443/acme/lib"] {
        assert!(!GitRepo::spec_names(&spec(text), &lib), "{text}");
    }
    let sub = identity(&format!("bitbucket.org/acme/lib#{MAIN}::path:sub"));
    assert!(GitRepo::spec_names(&spec("bitbucket:Acme/Lib#main::path:sub"), &sub));
    let gitlab = identity(&format!("gitlab.com/Acme/Lib#{MAIN}"));
    assert!(GitRepo::spec_names(&spec("gitlab:Acme/Lib"), &gitlab));
    assert!(!GitRepo::spec_names(&spec("gitlab:acme/lib"), &gitlab), "gitlab keeps the case");
    let local = identity(&format!("127.0.0.1:4000/Acme/Lib#{MAIN}"));
    assert!(GitRepo::spec_names(&spec("git+http://127.0.0.1:4000/Acme/Lib.git"), &local));
    assert!(!GitRepo::spec_names(&spec("git+http://127.0.0.1:4000/acme/lib"), &local), "a configured host keeps the case");
}

/// `github:Acme/Lib` and `git+https://github.com/acme/lib.git` are one repo: one identity and one row (R16).
#[tokio::test]
async fn case_variants_reuse_one_row() {
    let world = World::new().await;
    let base = world.tree(&world.spec("lib", "#main")).await;
    let (upper, url) = ("github:Acme/Lib", "git+https://github.com/acme/lib.git");
    let trees = vec![as_github(&base, upper), as_github(&base, url)];
    let other = packument("other", &[("1.0.0", &deps("dependencies", &[("lib", url)]))]);
    let mut meta = GitMeta::new(vec![other], trees);
    let root = registry_root(&deps("dependencies", &[("lib", upper), ("other", "^1")]));
    let resolved = run(vec![root], &mut meta).resolve().expect("resolved");

    let lib = format!("github.com/acme/lib#{MAIN}");
    assert_eq!(row_keys(&resolved), keys(&[("crm", "1.0.0", ""), ("other", "1.0.0", ""), ("lib", "1.0.0", &lib)]));
    assert!(row(&resolved, "crm", None).dependencies.contains(&format!(r#""git":"{lib}""#)));
    assert!(row(&resolved, "other", None).dependencies.contains(&format!(r#""git":"{lib}""#)));
    assert_eq!(resolved.git_fetches, vec![fetch("lib", "github.com/acme/lib", MAIN, false)]);
}

/// Two git edges to one repo at two commits make two rows of one name and one version (R2).
#[tokio::test]
async fn two_shas_of_one_repo_are_two_rows() {
    let world = World::new().await;
    let (main, tagged) = (world.spec("lib", "#main"), world.spec("lib", "#v2"));
    let trees = vec![(main.clone(), world.tree(&main).await), (tagged.clone(), world.tree(&tagged).await)];
    let other = packument("other", &[("1.0.0", &deps("dependencies", &[("lib", &tagged)]))]);
    let mut meta = GitMeta::new(vec![other], trees);
    let root = registry_root(&deps("dependencies", &[("lib", &main), ("other", "^1")]));
    let resolved = run(vec![root], &mut meta).resolve().expect("resolved");

    let (first, second) = (world.identity("lib", MAIN), world.identity("lib", MOVED));
    let expected = keys(&[("crm", "1.0.0", ""), ("other", "1.0.0", ""), ("lib", "1.0.0", &first), ("lib", "1.0.0", &second)]);
    assert_eq!(row_keys(&resolved), expected);
    assert_ne!(row(&resolved, "lib", Some(&first)).integrity, row(&resolved, "lib", Some(&second)).integrity);
    assert!(row(&resolved, "crm", None).dependencies.contains(&first));
    assert!(row(&resolved, "other", None).dependencies.contains(&second));
}

/// A framework pin never answers a git edge, and a peer takes no git spec (R3, RL8).
#[tokio::test]
async fn a_peer_or_a_pin_never_takes_a_git_row() {
    let world = World::new().await;
    let lib_spec = world.spec("lib", "#main");
    let tree = world.tree(&lib_spec).await;
    let mut meta = GitMeta::new(Vec::new(), vec![(lib_spec.clone(), tree.clone())]);
    let mut work = run(vec![registry_root(&deps("dependencies", &[("lib", &lib_spec)]))], &mut meta);
    work.pins = vec![AppPin { name: name("lib"), version: NpmVersion::parse("1.0.0").expect("version") }];
    let resolved = work.resolve().expect("resolved");
    let lib = world.identity("lib", MAIN);
    assert_eq!(row_keys(&resolved), keys(&[("crm", "1.0.0", ""), ("lib", "1.0.0", &lib)]));
    assert_eq!(row(&resolved, "crm", None).dependencies, format!(r#"{{"lib":{{"range":"{lib_spec}","to":"1.0.0","git":"{lib}"}}}}"#));
    assert!(resolved.warnings.iter().all(|warning| !warning.starts_with("npm_duplicate_of_app")), "{:?}", resolved.warnings);

    let mut meta = GitMeta::new(Vec::new(), vec![(lib_spec.clone(), tree)]);
    let refusal = run(vec![registry_root(&deps("peerDependencies", &[("lib", &lib_spec)]))], &mut meta).resolve().expect_err("refused");
    assert_eq!(refusal.code, "git_spec_unsupported");
    assert_eq!(refusal.details, vec![format!("crm@1.0.0 → lib@{lib_spec}: a peer takes a registry range")]);
    assert!(meta.asked.is_empty(), "a peer spec is not fetched: {:?}", meta.asked);
}

#[tokio::test]
async fn the_key_must_be_the_package_name() {
    let world = World::new().await;
    let lib_spec = world.spec("lib", "#main");
    let mut meta = GitMeta::new(Vec::new(), vec![(lib_spec.clone(), world.tree(&lib_spec).await)]);
    let refusal = run(vec![registry_root(&deps("dependencies", &[("wrong", &lib_spec)]))], &mut meta).resolve().expect_err("refused");
    assert_eq!(refusal.code, "git_name_mismatch");
    assert_eq!(refusal.details.len(), 1);
    assert!(refusal.details[0].starts_with(&format!("crm@1.0.0 → wrong@{lib_spec}: ")), "{:?}", refusal.details);
}

/// A git dependency whose name is a Ferrobase package is refused before any fetch.
#[tokio::test]
async fn a_git_package_dependency_is_refused() {
    let world = World::new().await;
    let lib_spec = world.spec("lib", "#main");
    let mut meta = GitMeta::new(Vec::new(), vec![(lib_spec.clone(), world.tree(&lib_spec).await)]);
    let mut work = run(vec![registry_root(&deps("dependencies", &[("lib", &lib_spec)]))], &mut meta);
    work.package_npm_names.insert(name("lib"));
    let refusal = work.resolve().expect_err("refused");
    assert_eq!(refusal.code, "npm_dependency_is_package");
    assert!(meta.asked.is_empty(), "{:?}", meta.asked);
}

#[tokio::test]
async fn an_optional_git_dependency_that_fails_is_skipped() {
    let world = World::new().await;
    let gone = world.spec("gone", "");
    let mut meta = GitMeta::new(Vec::new(), Vec::new());
    let resolved = run(vec![registry_root(&deps("optionalDependencies", &[("gone", &gone)]))], &mut meta).resolve().expect("resolved");
    assert_eq!(row_keys(&resolved), keys(&[("crm", "1.0.0", "")]));
    let skipped: Vec<&String> = resolved.warnings.iter().filter(|warning| warning.starts_with("npm_optional_skipped:")).collect();
    assert_eq!(skipped.len(), 1, "{:?}", resolved.warnings);
    assert!(skipped[0].contains(&format!("gone@{gone}")) && skipped[0].contains("no such repo or commit"), "{skipped:?}");
    assert!(resolved.git_fetches.is_empty());
}

/// The asks as `(spec, trusted)`, sorted, each once.
fn asks(meta: &GitMeta) -> Vec<(String, bool)> {
    let mut asked: Vec<(String, bool)> = meta.asked.iter().map(|(spec, trust)| (spec.clone(), *trust == Trust::Trusted)).collect();
    asked.sort();
    asked.dedup();
    asked
}

/// A registry root and a git root reach one git row. The root names put the registry root first or last in the walk,
/// and the two resolves give the same rows, asks and fetches: the row is trusted, as a trusted edge reaches it (RL11).
#[tokio::test]
async fn the_trust_of_a_shared_row_does_not_depend_on_the_order() {
    let world = World::new().await;
    let (crm_spec, mid_spec, lib_spec) = (world.spec("crm", ""), world.spec("mid", ""), world.spec("lib", "#main"));
    let crm = world.tree(&crm_spec).await;
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let mut results = Vec::new();
    for npm in ["0reg", "zreg"] {
        let mut meta = GitMeta::new(Vec::new(), trees.clone());
        let reg = registry_root_of("reg", npm, &deps("dependencies", &[("mid", &mid_spec)]));
        let resolved = run(vec![reg, git_root(&crm)], &mut meta).resolve().unwrap_or_else(|refusal| panic!("{npm}: {refusal:?}"));
        let rows: BTreeSet<_> = row_keys(&resolved).into_iter().filter(|(name, ..)| name != npm).collect();
        results.push((rows, asks(&meta), resolved.git_fetches.clone()));
    }
    assert_eq!(results[0], results[1], "the order of the roots changes the result");
    let fetches = vec![
        fetch("@acme/crm", &world.label("crm"), CRM, true),
        fetch("lib", &world.label("lib"), MAIN, true),
        fetch("mid", &world.label("mid"), MID, true),
    ];
    assert_eq!(results[0].2, fetches);
}

/// A row that an untrusted edge walked first and a trusted edge reaches later is raised, and so is each git edge
/// below it: `lib` (below `mid`) is fetched trusted in the result.
#[tokio::test]
async fn raising_a_row_raises_the_git_edges_below_it() {
    let world = World::new().await;
    let (top_spec, zed_spec, mid_spec, lib_spec) =
        (world.spec("top", ""), world.spec("zed", ""), world.spec("mid", ""), world.spec("lib", "#main"));
    let top = world.tree(&top_spec).await;
    let mut trees = Vec::new();
    for spec in [&zed_spec, &mid_spec, &lib_spec] {
        trees.push((spec.clone(), world.tree(spec).await));
    }
    let mut meta = GitMeta::new(Vec::new(), trees);
    // `0reg` reaches mid in the second breadth; the trusted path top → zed → mid reaches it in the third.
    let reg = registry_root_of("reg", "0reg", &deps("dependencies", &[("mid", &mid_spec)]));
    let resolved = run(vec![reg, git_root_of("top", &top)], &mut meta).resolve().expect("resolved");
    assert!(asks(&meta).contains(&(lib_spec.clone(), true)), "{:?}", meta.asked);
    let fetches = vec![
        fetch("lib", &world.label("lib"), MAIN, true),
        fetch("mid", &world.label("mid"), MID, true),
        fetch("top", &world.label("top"), TOP, true),
        fetch("zed", &world.label("zed"), ZED, true),
    ];
    assert_eq!(resolved.git_fetches, fetches);
}

/// An untrusted edge does not reuse a locked row that a trusted fetch made (fail closed): it fetches untrusted, as it
/// would with no lock. A trusted edge reuses it.
#[tokio::test]
async fn an_untrusted_edge_does_not_reuse_a_trusted_locked_row() {
    let world = World::new().await;
    let (crm_spec, mid_spec, lib_spec) = (world.spec("crm", ""), world.spec("mid", ""), world.spec("lib", "#main"));
    let crm = world.tree(&crm_spec).await;
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let mut meta = GitMeta::new(Vec::new(), trees.clone());
    let locked = run(vec![git_root(&crm)], &mut meta).resolve().expect("resolved").rows;

    let mut meta = GitMeta::new(Vec::new(), trees.clone());
    let mut work = run(vec![git_root(&crm)], &mut meta);
    work.locked = locked.clone();
    work.resolve().expect("resolved");
    assert!(meta.asked.is_empty(), "a trusted edge reuses the locked rows: {:?}", meta.asked);

    let mut meta = GitMeta::new(Vec::new(), trees);
    let mut work = run(vec![registry_root_of("reg", "reg", &deps("dependencies", &[("mid", &mid_spec)]))], &mut meta);
    work.locked = locked;
    let resolved = work.resolve().expect("resolved");
    assert_eq!(asks(&meta), vec![(lib_spec, false), (mid_spec, false)]);
    let fetches = vec![fetch("lib", &world.label("lib"), MAIN, false), fetch("mid", &world.label("mid"), MID, false)];
    assert_eq!(resolved.git_fetches, fetches, "the trusted locked rows are fetched again, untrusted");
}

/// The lock of a trusted resolve: the git root `@acme/crm` → mid → lib#main, all trusted.
async fn trusted_lock(world: &World, trees: &[(String, Arc<GitTree>)]) -> (Arc<GitTree>, Vec<LockRow>) {
    let crm = world.tree(&world.spec("crm", "")).await;
    let mut meta = GitMeta::new(Vec::new(), trees.to_vec());
    let locked = run(vec![git_root(&crm)], &mut meta).resolve().expect("resolved").rows;
    (crm, locked)
}

/// The lock rows below a git root that is not recorded as trusted are not trusted: an untrusted edge reuses them, and no
/// fetch is made. Below a trusted root the same edge fetches them again, untrusted.
#[tokio::test]
async fn the_locked_rows_of_an_untrusted_root_are_not_trusted() {
    let world = World::new().await;
    let (mid_spec, lib_spec) = (world.spec("mid", ""), world.spec("lib", "#main"));
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let (_, locked) = trusted_lock(&world, &trees).await;

    let mut meta = GitMeta::new(Vec::new(), trees);
    let mut work = run(vec![registry_root_of("reg", "reg", &deps("dependencies", &[("mid", &mid_spec)]))], &mut meta);
    (work.locked, work.trusted) = (locked, BTreeSet::new());
    work.resolve().expect("resolved");
    assert!(meta.asked.is_empty(), "{:?}", meta.asked);
}

/// A kept trusted git package reaches its locked rows in each pass, so the first pass starts with them trusted: an
/// untrusted edge of a registry root reuses the locked mid and fetches nothing, not even in a first pass that is thrown
/// away.
#[tokio::test]
async fn the_first_pass_knows_the_trusted_rows_of_a_kept_package() {
    let world = World::new().await;
    let (mid_spec, lib_spec) = (world.spec("mid", ""), world.spec("lib", "#main"));
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let (_, locked) = trusted_lock(&world, &trees).await;

    let mut meta = GitMeta::new(Vec::new(), trees);
    let mut work = run(vec![registry_root_of("reg", "reg", &deps("dependencies", &[("mid", &mid_spec)]))], &mut meta);
    work.locked = locked.clone();
    work.kept = vec![PackageName::parse("crm").expect("package")];
    work.package_npm_names.insert(name("@acme/crm"));
    let resolved = work.resolve().expect("resolved");
    assert!(meta.asked.is_empty(), "{:?}", meta.asked);
    assert!(resolved.git_fetches.is_empty(), "{:?}", resolved.git_fetches);
    let unchanged: Vec<&LockRow> = locked.iter().filter(|row| row.name == "mid" || row.name == "lib").collect();
    let reused: Vec<&LockRow> = resolved.rows.iter().filter(|row| row.name == "mid" || row.name == "lib").collect();
    assert_eq!(reused, unchanged, "mid and lib are the locked rows");
}

/// With a lock, a registry root and the git root reach the locked mid. Both orders of the roots give the same rows
/// and fetches: the trusted edge reaches mid, so the untrusted edge may use its locked row (RL11).
#[tokio::test]
async fn a_shared_locked_row_does_not_depend_on_the_order() {
    let world = World::new().await;
    let (mid_spec, lib_spec) = (world.spec("mid", ""), world.spec("lib", "#main"));
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let (crm, locked) = trusted_lock(&world, &trees).await;
    let mut results = Vec::new();
    for npm in ["0reg", "zreg"] {
        let mut meta = GitMeta::new(Vec::new(), trees.clone());
        let reg = registry_root_of("reg", npm, &deps("dependencies", &[("mid", &mid_spec)]));
        let mut work = run(vec![reg, git_root(&crm)], &mut meta);
        work.locked = locked.clone();
        let resolved = work.resolve().unwrap_or_else(|refusal| panic!("{npm}: {refusal:?}"));
        let rows: Vec<LockRow> = resolved.rows.iter().filter(|row| row.name != npm).cloned().collect();
        results.push((rows, resolved.git_fetches.clone()));
    }
    assert_eq!(results[0], results[1], "the order of the roots changes the result");
    let unchanged: Vec<&LockRow> = locked.iter().filter(|row| row.name == "mid" || row.name == "lib").collect();
    let reused: Vec<&LockRow> = results[0].0.iter().filter(|row| row.name == "mid" || row.name == "lib").collect();
    assert_eq!(reused, unchanged, "mid and lib are the locked rows");
    assert_eq!(results[0].1, vec![fetch("@acme/crm", &world.label("crm"), CRM, true)]);
}

/// A private repo (an untrusted ask is `git_auth`) that a registry root and the git root both name. With no lock, the
/// untrusted fetch fails in both orders (D7: fail closed). With a lock, a trusted edge reaches the locked row, so the
/// untrusted edge reuses it in both orders and fetches nothing (RL11: the trust is of the graph, not of the walk).
#[tokio::test]
async fn a_private_repo_of_an_untrusted_edge_fails_in_both_orders() {
    let world = World::new().await;
    let (mid_spec, lib_spec) = (world.spec("mid", ""), world.spec("lib", "#main"));
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let (crm, locked) = trusted_lock(&world, &trees).await;
    let locked_lib: Vec<LockRow> = locked.iter().filter(|row| row.name == "lib").cloned().collect();
    for lock in [Vec::new(), locked] {
        for npm in ["0reg", "zreg"] {
            let mut meta = GitMeta::new(Vec::new(), trees.clone());
            meta.private.insert(lib_spec.clone());
            let reg = registry_root_of("reg", npm, &deps("dependencies", &[("lib", &lib_spec)]));
            let mut work = run(vec![reg, git_root(&crm)], &mut meta);
            work.locked = lock.clone();
            let result = work.resolve();
            if lock.is_empty() {
                let refusal = result.expect_err("refused");
                assert_eq!(refusal.code, "git_auth", "{npm}");
                assert_eq!(refusal.details, vec![format!("{npm}@1.0.0 → lib@{lib_spec}: the host asks for a token")]);
                continue;
            }
            let resolved = result.unwrap_or_else(|refusal| panic!("{npm}: {refusal:?}"));
            let lib: Vec<LockRow> = resolved.rows.iter().filter(|row| row.name == "lib").cloned().collect();
            assert_eq!(lib, locked_lib, "{npm}");
            assert_eq!(resolved.git_fetches, vec![fetch("@acme/crm", &world.label("crm"), CRM, true)], "{npm}");
            // The walk can ask untrusted before the trusted path is known; it never asks with the token.
            assert!(!meta.asked.contains(&(lib_spec.clone(), Trust::Trusted)), "{npm}: {:?}", meta.asked);
        }
    }
}

/// Serves `json` as the `package.json` of the commit `sha` of acme/`repo`, at the ref `refs/heads/<branch>`.
fn serve(world: &World, repo: &str, branch: &str, sha: &str, json: &str) {
    world.fake.replace_archive(sha, git_archive_tgz(&format!("{repo}-{sha}"), &files(&[("package.json", json)]), Some(sha)));
    world.fake.set_ref(&format!("refs/heads/{branch}"), sha);
}

/// M2 (a): only a registry package names `mid#main`; the trusted root reaches mid by its default branch. The branch
/// moves between the untrusted fetch and the trusted fetch of the raise. The moved commit is in no row: no trusted path
/// reaches it, and a trusted row below a registry package would fetch its git edges with the token (R6). The row that
/// the trusted path reaches is trusted.
#[tokio::test]
async fn a_branch_that_moves_before_the_raise_gives_no_trusted_row() {
    let world = World::new().await;
    let (crm_spec, mid_spec, mid_main, lib_spec) =
        (world.spec("crm", ""), world.spec("mid", ""), world.spec("mid", "#main"), world.spec("lib", "#main"));
    let crm = world.tree(&crm_spec).await;
    let trees = vec![
        (mid_spec.clone(), world.tree(&mid_spec).await),
        (mid_main.clone(), world.tree(&mid_main).await),
        (lib_spec.clone(), world.tree(&lib_spec).await),
    ];
    let mid_json = format!(r#"{{"name":"mid","version":"1.0.0","dependencies":{{"lib":"{lib_spec}"}}}}"#);
    serve(&world, "mid", "main", MID_MOVED, &mid_json);
    let moved = world.tree(&mid_main).await;
    assert_eq!(moved.identity.text(), world.identity("mid", MID_MOVED));
    let mut meta = GitMeta::new(Vec::new(), trees);
    meta.moved.insert(mid_main.clone(), moved);
    // `0reg` walks first: its untrusted edge adds mid, and the trusted edge of crm raises it.
    let reg = registry_root_of("reg", "0reg", &deps("dependencies", &[("mid", &mid_main)]));
    let resolved = run(vec![reg, git_root(&crm)], &mut meta).resolve().expect("resolved");
    let rows = row_keys(&resolved);
    assert!(!rows.contains(&("mid".to_owned(), "1.0.0".to_owned(), world.identity("mid", MID_MOVED))), "{rows:?}");
    let fetches = vec![
        fetch("@acme/crm", &world.label("crm"), CRM, true),
        fetch("lib", &world.label("lib"), MAIN, true),
        fetch("mid", &world.label("mid"), MID, true),
    ];
    assert_eq!(resolved.git_fetches, fetches);
}

/// M2 (b): the trusted root reaches mid only through an optional edge whose branch fails, so the edge is dropped. A
/// registry package also names mid. The pass before the drop found mid trusted; after the drop no trusted path reaches
/// it, so mid and lib below it are fetched untrusted, with no token.
#[tokio::test]
async fn a_dropped_optional_edge_takes_the_trust_away() {
    let world = World::new().await;
    let (mid_spec, mid_main, lib_spec, gone) =
        (world.spec("mid", ""), world.spec("mid", "#main"), world.spec("lib", "#main"), world.spec("gone", ""));
    let zed_spec = world.spec("zed", "#gone");
    let zed_json = format!(r#"{{"name":"zed","version":"1.0.0","dependencies":{{"mid":"{mid_spec}","gone":"{gone}"}}}}"#);
    serve(&world, "zed", "gone", ZED_GONE, &zed_json);
    let crm_spec = world.spec("crm", "#optional");
    let crm_json = format!(r#"{{"name":"@acme/crm","version":"1.0.0","optionalDependencies":{{"zed":"{zed_spec}"}}}}"#);
    serve(&world, "crm", "optional", CRM_OPTIONAL, &crm_json);
    let crm = world.tree(&crm_spec).await;
    let mut trees = Vec::new();
    for spec in [&zed_spec, &mid_spec, &mid_main, &lib_spec] {
        trees.push((spec.clone(), world.tree(spec).await));
    }
    let mut meta = GitMeta::new(Vec::new(), trees);
    let reg = registry_root_of("reg", "0reg", &deps("dependencies", &[("mid", &mid_main)]));
    let resolved = run(vec![reg, git_root(&crm)], &mut meta).resolve().expect("resolved");
    assert!(!row_keys(&resolved).iter().any(|(name, ..)| name == "zed"), "{:?}", row_keys(&resolved));
    assert!(resolved.warnings.iter().any(|warning| warning.starts_with("npm_optional_skipped:")), "{:?}", resolved.warnings);
    let fetches = vec![
        fetch("@acme/crm", &world.label("crm"), CRM_OPTIONAL, true),
        fetch("lib", &world.label("lib"), MAIN, false),
        fetch("mid", &world.label("mid"), MID, false),
    ];
    assert_eq!(resolved.git_fetches, fetches);
}

/// A git tree counts in the name budget of one resolve with the packuments (C3): 1000 packuments and 1000 git specs
/// pass, one more git spec is `npm_too_large`.
#[test]
fn git_trees_count_in_the_name_budget() {
    let names: Vec<String> = (0..1000).map(|index| format!("p{index:04}")).collect();
    let packuments: Vec<Arc<Packument>> = names.iter().map(|name| packument(name, &[("1.0.0", "")])).collect();
    let registry: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "^1")).collect();
    let resolve = |git_count: usize| {
        let keys: Vec<(String, String)> =
            (0..git_count).map(|index| (format!("g{index:04}"), format!("github:acme/g{index:04}"))).collect();
        let git: Vec<(&str, &str)> = keys.iter().map(|(key, spec)| (key.as_str(), spec.as_str())).collect();
        let body = format!("{}{}", deps("dependencies", &registry), deps("optionalDependencies", &git));
        let mut meta = GitMeta::new(packuments.clone(), Vec::new());
        let result = run(vec![registry_root(&body)], &mut meta).resolve();
        (result, meta.asked.len())
    };
    let (result, asked) = resolve(1000);
    let resolved = result.expect("2000 names fit the budget");
    assert_eq!((resolved.rows.len(), asked), (1001, 1000), "each git spec is asked once over the passes");
    let (result, _) = resolve(1001);
    assert_eq!(result.map(|_| ()).map_err(|refusal| refusal.code), Err("npm_too_large"));
}

/// A registry row `name@1.0.0` of the lock (the root of `package`, or a dependency) whose one edge is `lib` to the
/// locked lib row.
fn registry_lock_row(package: Option<&str>, name: &str, lib_spec: &str, lib: &str) -> LockRow {
    LockRow {
        name: name.to_owned(),
        version: "1.0.0".to_owned(),
        integrity: INTEGRITY.to_owned(),
        resolved: format!("http://r.test/{name}-1.0.0.tgz"),
        package: package.map(str::to_owned),
        dependencies: format!(r#"{{"lib":{{"range":"{lib_spec}","to":"1.0.0","git":"{lib}"}}}}"#),
        peers: "{}".to_owned(),
        optional: false,
        os: Vec::new(),
        cpu: Vec::new(),
        libc: Vec::new(),
        git: None,
    }
}

/// The world, its trees of mid and lib#main, and a lock where the git root `@acme/crm` (trusted, gone from the new
/// set) reaches lib through mid, and the registry row `base` (the root of `package`, or a dependency) reaches lib too.
async fn shared_lib_lock(package: Option<&str>) -> (World, Vec<(String, Arc<GitTree>)>, Vec<LockRow>) {
    let world = World::new().await;
    let (mid_spec, lib_spec) = (world.spec("mid", ""), world.spec("lib", "#main"));
    let trees = vec![(mid_spec.clone(), world.tree(&mid_spec).await), (lib_spec.clone(), world.tree(&lib_spec).await)];
    let (_, mut locked) = trusted_lock(&world, &trees).await;
    locked.push(registry_lock_row(package, "base", &lib_spec, &world.identity("lib", MAIN)));
    (world, trees, locked)
}

/// The spec of the locked commit of acme/`repo`.
fn commit_spec(world: &World, repo: &str, sha: &str) -> String {
    format!("git+https://{}", world.identity(repo, sha))
}

/// The lock row of lib was fetched with a token for a git root that is gone. A registry row that the lock gives
/// keeps it only after a fetch of its commit with no token (R6, RL11).
#[tokio::test]
async fn a_trusted_locked_row_below_a_reused_registry_row_is_fetched_untrusted() {
    let (world, trees, locked) = shared_lib_lock(None).await;
    let mut meta = GitMeta::new(Vec::new(), trees);
    let mut work = run(vec![registry_root(&deps("dependencies", &[("base", "^1")]))], &mut meta);
    work.locked = locked.clone();
    let resolved = work.resolve().expect("resolved");
    let lib = world.identity("lib", MAIN);
    assert_eq!(row_keys(&resolved), keys(&[("crm", "1.0.0", ""), ("base", "1.0.0", ""), ("lib", "1.0.0", &lib)]));
    assert_eq!(asks(&meta), vec![(commit_spec(&world, "lib", MAIN), false)]);
    assert_eq!(resolved.git_fetches, vec![fetch("lib", &world.label("lib"), MAIN, false)]);
    let locked_lib = locked.iter().find(|row| row.name == "lib").expect("the locked lib");
    assert_eq!(row(&resolved, "lib", Some(&lib)).integrity, locked_lib.integrity, "the same commit and files");
}

/// The same lock with a private lib: the fetch with no token fails, and the resolve is refused `git_auth`, naming only
/// the repo.
#[tokio::test]
async fn a_private_trusted_locked_row_with_no_trusted_path_is_refused() {
    let (world, trees, locked) = shared_lib_lock(None).await;
    let mut meta = GitMeta::new(Vec::new(), trees);
    meta.private.insert(commit_spec(&world, "lib", MAIN));
    let mut work = run(vec![registry_root(&deps("dependencies", &[("base", "^1")]))], &mut meta);
    work.locked = locked;
    let refusal = work.resolve().expect_err("refused");
    assert_eq!(refusal.code, "git_auth");
    assert_eq!(refusal.details.len(), 1);
    assert!(refusal.details[0].contains(&world.label("lib")), "{:?}", refusal.details);
    assert!(!refusal.details[0].contains(MAIN) && !refusal.details[0].contains(TOKEN), "{:?}", refusal.details);
}

/// A kept package gets no exception: its version and commit stay, its trusted locked lib is fetched with no token.
#[tokio::test]
async fn a_kept_package_keeps_its_commit_and_loses_the_token() {
    let (world, trees, locked) = shared_lib_lock(Some("base")).await;
    let mut meta = GitMeta::new(Vec::new(), trees);
    let mut work = run(Vec::new(), &mut meta);
    work.locked = locked;
    work.kept = vec![PackageName::parse("base").expect("package")];
    work.package_npm_names.insert(name("base"));
    let resolved = work.resolve().expect("resolved");
    let lib = world.identity("lib", MAIN);
    assert_eq!(row_keys(&resolved), keys(&[("base", "1.0.0", ""), ("lib", "1.0.0", &lib)]));
    assert_eq!(asks(&meta), vec![(commit_spec(&world, "lib", MAIN), false)]);
    assert_eq!(resolved.git_fetches, vec![fetch("lib", &world.label("lib"), MAIN, false)]);
}

/// An untrusted git edge whose fetch gives the commit of a trusted locked row that no trusted edge reaches: the row
/// is kept on the strength of that untrusted fetch (the same files), never of the fetch with the token.
#[tokio::test]
async fn an_untrusted_edge_to_a_trusted_locked_row_does_not_use_the_token_fetch() {
    let (world, mut trees, locked) = shared_lib_lock(None).await;
    // Another spec text than the locked edges: the edge fetches, and the default branch is the locked commit.
    let default = world.spec("lib", "");
    trees.push((default.clone(), world.tree(&default).await));
    let mut meta = GitMeta::new(Vec::new(), trees);
    // `base` comes first in the walk: lib is the locked row when the git edge reaches it.
    let mut work = run(vec![registry_root(&deps("dependencies", &[("base", "^1"), ("lib", &default)]))], &mut meta);
    work.locked = locked;
    let resolved = work.resolve().expect("resolved");
    let lib = world.identity("lib", MAIN);
    assert_eq!(row_keys(&resolved), keys(&[("crm", "1.0.0", ""), ("base", "1.0.0", ""), ("lib", "1.0.0", &lib)]));
    assert_eq!(asks(&meta), vec![(default, false)], "the untrusted fetch of the edge counts; no other fetch");
    assert_eq!(resolved.git_fetches, vec![fetch("lib", &world.label("lib"), MAIN, false)]);
}
