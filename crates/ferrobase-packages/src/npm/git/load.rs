//! The git tree loader: one git spec to one unpacked tree in the store, its `package.json` and the build checks (B1),
//! within the budgets of one resolve (R13: 64 repos, 600 s of git work). **\[hard\]**
//!
//! Trust is taken here, at plan time (R11): the first archive of a commit gives the tree value (trust on first use), and
//! each later fetch of that commit ([`GitWork::refetch`]) must give the same value, or nothing is written.
//!
//! The budgets are fields of a [`GitWork`], one value for one resolve: no process-wide state. The store writes and the
//! reads of the tree are blocking file work on the thread of the caller; the resolver runs on a blocking thread and
//! drives these futures with `block_on`.
//!
//! No field of a [`GitTree`], no `Debug` text and no error holds a token: `token` says only that one was sent.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ferrobase_data::{GitIdentity, LockRow};
use serde_json::Value;
use tokio::time::Instant;

use super::super::{
    FetchError, GitUnpack, NpmError, NpmName, RowId, RowKey, Store, StoreError, UnpackLimits, VersionMeta, clip, edge_id, parse_edges,
    row_id,
};
use super::{Forge, GitRepo, GitSettings, GitSpec, Picked, Sha40, SubPath, TreeIntegrity, Trust, pick};

/// The wall budget of the git work (the refs and archive fetches) of one resolve.
pub const GIT_BUDGET: Duration = Duration::from_secs(600);
/// The most distinct repos that one resolve reads.
pub const MAX_REPOS: usize = 64;

/// The scripts that npm runs for a git dependency and that Ferrobase never runs (B1).
const BUILD_SCRIPTS: [&str; 5] = ["prepare", "prepack", "preinstall", "install", "postinstall"];
/// The first bytes of a git LFS pointer file.
const LFS_POINTER: &[u8] = b"version https://git-lfs.github.com/spec/v1";
/// The fields of `package.json` whose string names one file of the package.
const ENTRY_FIELDS: [&str; 3] = ["main", "module", "browser"];
/// The ends that a resolver of `main` (Node) or of `module` and `browser` (a bundler) tries after the path itself.
const ENTRY_ENDS: [&str; 6] = [".js", ".json", ".node", ".mjs", ".cjs", "/index.js"];
/// The most paths that one warning names.
const MAX_LISTED: usize = 5;

/// One git package, unpacked in the store.
#[derive(Debug, Clone)]
pub struct GitTree {
    /// The `name` of its `package.json`.
    pub name: NpmName,
    /// The identity of the commit and the directory: the `git` column of its lock row.
    pub identity: GitIdentity,
    /// The spec that asked for it.
    pub spec: GitSpec,
    /// The commit that the spec picked, and how.
    pub picked: Picked,
    /// The fields of its `package.json`; `tarball` is `git+https://<identity>`, `integrity` the tree value.
    pub meta: VersionMeta,
    /// The tree value (trust on first use).
    pub integrity: TreeIntegrity,
    /// The store entry.
    pub dir: PathBuf,
    /// Who asked for the fetch.
    pub trust: Trust,
    /// True when the fetch was trusted and the settings hold a token for the host of the repo (the `token` of
    /// `npm.gitFetches`, R6).
    pub token: bool,
    /// Each `<code>: <text>` of the pick and of the build checks.
    pub warnings: Vec<String>,
}

/// What one resolve has spent.
struct Spent {
    /// Set at the first forge call: the end of the budget.
    deadline: Option<Instant>,
    /// The label of each repo read.
    repos: BTreeSet<String>,
}

/// The git work of one resolve: the forge, and the budgets that its fetches share.
pub struct GitWork {
    forge: Arc<dyn Forge>,
    budget: Duration,
    spent: Mutex<Spent>,
}

impl fmt::Debug for GitWork {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("GitWork").field("budget", &self.budget).field("repos", &self.spent().repos.len()).finish_non_exhaustive()
    }
}

impl GitWork {
    /// The work of one resolve through `forge`, with the wall budget `budget` (`GIT_BUDGET`; a test gives another).
    #[must_use]
    pub fn new(forge: Arc<dyn Forge>, budget: Duration) -> GitWork {
        GitWork { forge, budget, spent: Mutex::new(Spent { deadline: None, repos: BTreeSet::new() }) }
    }

    fn spent(&self) -> MutexGuard<'_, Spent> {
        self.spent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The end of the budget; the first call sets it.
    fn deadline(&self) -> Instant {
        *self.spent().deadline.get_or_insert_with(|| {
            let now = Instant::now();
            now.checked_add(self.budget).or_else(|| now.checked_add(GIT_BUDGET)).unwrap_or(now)
        })
    }

    /// Counts the repo `label`; a repo that was read counts once.
    fn count(&self, label: &str) -> Result<(), NpmError> {
        let mut spent = self.spent();
        if spent.repos.contains(label) {
            return Ok(());
        }
        if spent.repos.len() >= MAX_REPOS {
            return Err(NpmError::new(
                "git_too_many",
                format!("one resolve reads at most {MAX_REPOS} git repos; {} is one more", clip(label)),
            ));
        }
        spent.repos.insert(label.to_owned());
        Ok(())
    }

    /// `call` within the budget. The timer only ends a call that is pending: it needs no sleep.
    async fn timed<T>(&self, call: impl Future<Output = Result<T, FetchError>>) -> Result<T, NpmError> {
        match tokio::time::timeout_at(self.deadline(), call).await {
            Ok(result) => result.map_err(|error| NpmError::new(error.code, error.message)),
            Err(_) => Err(NpmError::new("git_too_large", format!("the git fetches took longer than {} s", self.budget.as_secs()))),
        }
    }

    /// Loads the tree of `spec`: the repo (counted), its refs, the pick, the archive of the commit, the unpack into the
    /// store (trust on first use), its `package.json` and the build checks.
    ///
    /// `settings` must be the settings value of the forge of this work (`HttpForge::settings`): the forge sends the
    /// token of its own settings, and `GitTree::token` is read from `settings`.
    ///
    /// # Errors
    /// `git_host_unknown`, `git_spec`, `git_too_many`, `git_too_large`, a fetch code, a pick code, a tarball or archive
    /// code, `git_path`, `git_package_json`, `git_build_needed`, `storage`.
    pub async fn tree(
        &self,
        spec: &GitSpec,
        settings: &GitSettings,
        store: &Store,
        limits: &UnpackLimits,
        trust: Trust,
    ) -> Result<GitTree, NpmError> {
        let repo = GitRepo::of_spec(spec, settings)?;
        let label = repo.label();
        self.count(&label)?;
        let advertisement = self.timed(self.forge.refs(&repo, trust)).await?;
        let picked = pick(&advertisement, &spec.committish)?;
        let subdir = spec.committish.path.as_ref();
        let identity = repo.identity(&picked.sha, subdir)?;
        let tgz = self.timed(self.forge.archive(&repo, &picked.sha, trust)).await?;
        let git = GitUnpack { subdir, sha: &picked.sha, comment_required: repo.kind().requires_pax_comment() };
        let (dir, integrity) = store.put_tree(None, &tgz, limits, &git).map_err(|error| store_error(&error, &label))?;
        drop(tgz);

        let place = subdir.map_or_else(|| label.clone(), |subdir| format!("{label} path:{}", subdir.as_text()));
        let bytes = read_package_json(&dir, &place)?;
        let value: Value = ferrobase_json::from_slice(&bytes)
            .map_err(|error| package_json(&place, &format!("package.json is not JSON ({})", clip(&error.to_string()))))?;
        let name = match value.get("name") {
            Some(Value::String(name)) => {
                NpmName::parse(name).map_err(|_| package_json(&place, &format!("the name \"{}\" is not an npm name", clip(name))))?
            }
            _ => return Err(package_json(&place, "name is missing or not a string")),
        };
        let mut meta = VersionMeta::from_package_json(&bytes, format!("git+https://{}", identity.text()), integrity.to_text())
            .map_err(|reason| package_json(&place, &reason))?;
        // A registry tarball holds its bundled copies; a git archive holds them only when the repo commits
        // `node_modules`. A bundled name with no copy in the tree resolves as a dependency, so none goes missing.
        meta.bundled.retain(|bundled| has_bundled_copy(&dir, bundled));
        // B1 gives `git_prepare_skipped` for the scripts; a `hasInstallScript` key of a git package.json is not read.
        meta.has_install_script = false;
        let mut warnings = picked.warnings.clone();
        warnings.extend(check_build(&dir, &value).map_err(|error| NpmError::new(error.code, format!("{place}: {}", error.message)))?);
        // The refs URL has the origin of the repo: its token is the token of the host of the repo.
        let token = repo.token_for_hop(settings, &repo.refs_url(), trust).is_some();
        Ok(GitTree { name, identity, spec: spec.clone(), picked, meta, integrity, dir, trust, token, warnings })
    }

    /// Fetches the archive of the commit of a lock row again (R1: by the stored SHA, never by a ref) and puts it in the
    /// store only when its tree value is `expected` (R11). Gives the store entry.
    ///
    /// # Errors
    /// `git_host_unknown`, `git_spec`, `git_too_large`, a fetch code, a tarball or archive code, `git_path`,
    /// `git_integrity_mismatch` (nothing written), `storage`.
    pub async fn refetch(
        &self,
        identity: &GitIdentity,
        expected: &TreeIntegrity,
        settings: &GitSettings,
        store: &Store,
        limits: &UnpackLimits,
        trust: Trust,
    ) -> Result<PathBuf, NpmError> {
        let repo = GitRepo::of_identity(identity, settings)?;
        let label = repo.label();
        let sha = Sha40::parse(identity.sha())?;
        let subdir = identity.path().map(SubPath::parse).transpose()?;
        let tgz = self.timed(self.forge.archive(&repo, &sha, trust)).await?;
        let git = GitUnpack { subdir: subdir.as_ref(), sha: &sha, comment_required: repo.kind().requires_pax_comment() };
        let (dir, _) = store.put_tree(Some(expected), &tgz, limits, &git).map_err(|error| store_error(&error, &label))?;
        Ok(dir)
    }
}

fn package_json(place: &str, reason: &str) -> NpmError {
    NpmError::new("git_package_json", format!("the package.json of {place}: {reason}"))
}

fn storage(error: &io::Error) -> NpmError {
    NpmError::new("storage", format!("cannot read the store: {}", clip(&error.to_string())))
}

fn store_error(error: &StoreError, label: &str) -> NpmError {
    match error {
        StoreError::Tarball(failure) => NpmError::new(failure.code, format!("the archive of {label}: {failure}")),
        StoreError::Mismatch => NpmError::new("npm_integrity_mismatch", error.to_string()),
        StoreError::TreeMismatch => {
            NpmError::new("git_integrity_mismatch", format!("the files of the archive of {label} are not the files of its first install"))
        }
        StoreError::Io(_) => NpmError::new("storage", error.to_string()),
    }
}

/// The bytes of the `package.json` file at the top of the tree (M2). A link or a directory there is not one.
fn read_package_json(dir: &Path, place: &str) -> Result<Vec<u8>, NpmError> {
    let path = dir.join("package.json");
    let is_file = fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file());
    if !is_file {
        return Err(package_json(place, "the tree has no package.json file at its top"));
    }
    fs::read(&path).map_err(|error| storage(&error))
}

/// The build checks of the tree `dir` of a git package (B1). Gives the warnings `git_prepare_skipped`,
/// `git_submodules_skipped` and `git_lfs_pointer`.
///
/// # Errors
/// `git_build_needed` when `main`, `module`, `browser` (a string) or a literal `exports` target (`./…` with no `*`, in
/// any nesting of conditions) names no file of the tree; `storage` when the tree does not read.
pub fn check_build(dir: &Path, package_json: &Value) -> Result<Vec<String>, NpmError> {
    for field in ENTRY_FIELDS {
        if let Some(Value::String(target)) = package_json.get(field)
            && !target.is_empty()
            && !names_entry(dir, target)
        {
            return Err(build_needed(field, target));
        }
    }
    if let Some(exports) = package_json.get("exports") {
        check_exports(dir, exports, "exports")?;
    }
    let mut warnings = Vec::new();
    let scripts = package_json.get("scripts").and_then(Value::as_object);
    let skipped: Vec<&str> =
        BUILD_SCRIPTS.into_iter().filter(|script| scripts.is_some_and(|scripts| scripts.contains_key(*script))).collect();
    if !skipped.is_empty() {
        warnings.push(format!(
            "git_prepare_skipped: the scripts {} of package.json do not run; the tree is installed as the repo holds it",
            skipped.join(", ")
        ));
    }
    let scan = scan(dir).map_err(|error| storage(&error))?;
    if scan.gitmodules {
        warnings.push("git_submodules_skipped: the tree has a .gitmodules file; an archive holds no file of a submodule".to_owned());
    }
    if !scan.lfs.is_empty() {
        warnings.push(format!("git_lfs_pointer: {} files are git LFS pointers, not their content: {}", scan.lfs.len(), listed(&scan.lfs)));
    }
    Ok(warnings)
}

fn build_needed(field: &str, target: &str) -> NpmError {
    NpmError::new(
        "git_build_needed",
        format!(
            "the package.json field {} names {}, which the tree does not have; ask the author for a committed build or a published version",
            clip(field),
            clip(target)
        ),
    )
}

/// True when the tree holds the bundled copy of `name`: `node_modules/<name>/package.json`, for a valid npm name.
fn has_bundled_copy(dir: &Path, name: &str) -> bool {
    NpmName::parse(name).is_ok() && is_file_of(dir, &format!("node_modules/{name}/package.json"))
}

/// The parts of `target` below the package; `None` for a target that leaves it (an absolute path or a `..`).
fn parts_of(target: &str) -> Option<Vec<&str>> {
    if target.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part => parts.push(part),
        }
    }
    Some(parts)
}

/// True when `target` is a file of `dir`. A link of the tree never leaves it (the unpack refuses one that does).
fn is_file_of(dir: &Path, target: &str) -> bool {
    parts_of(target)
        .is_some_and(|parts| fs::metadata(parts.iter().fold(dir.to_path_buf(), |path, part| path.join(part))).is_ok_and(|m| m.is_file()))
}

/// True when the entry `target` of `main`, `module` or `browser` resolves to a file: the path, or the path with an
/// end that a resolver tries.
fn names_entry(dir: &Path, target: &str) -> bool {
    is_file_of(dir, target) || ENTRY_ENDS.iter().any(|end| is_file_of(dir, &format!("{}{end}", target.trim_end_matches('/'))))
}

/// Each literal target of `exports` (a string `./…` with no `*` and no `/` at its end) names a file of the tree.
fn check_exports(dir: &Path, value: &Value, at: &str) -> Result<(), NpmError> {
    match value {
        Value::String(target) => {
            let literal = target.starts_with("./") && !target.contains('*') && !target.ends_with('/');
            if literal && !is_file_of(dir, target) {
                return Err(build_needed(at, target));
            }
            Ok(())
        }
        Value::Object(map) => map.iter().try_for_each(|(key, value)| check_exports(dir, value, &format!("{at}[\"{key}\"]"))),
        Value::Array(items) => items.iter().enumerate().try_for_each(|(index, value)| check_exports(dir, value, &format!("{at}[{index}]"))),
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

/// What a walk of the tree found.
struct Scan {
    gitmodules: bool,
    /// The paths of the LFS pointer files, sorted.
    lfs: Vec<String>,
}

/// Walks the tree (links not followed): a `.gitmodules` file, and the regular files that start as an LFS pointer.
fn scan(dir: &Path) -> io::Result<Scan> {
    let mut found = Scan { gitmodules: false, lfs: Vec::new() };
    let mut stack = vec![PathBuf::new()];
    while let Some(relative) = stack.pop() {
        for item in fs::read_dir(dir.join(&relative))? {
            let item = item?;
            let kind = item.file_type()?;
            let path = relative.join(item.file_name());
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                found.gitmodules |= item.file_name() == ".gitmodules";
                if is_lfs_pointer(&item.path())? {
                    found.lfs.push(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    found.lfs.sort();
    Ok(found)
}

fn is_lfs_pointer(path: &Path) -> io::Result<bool> {
    let mut head = Vec::with_capacity(LFS_POINTER.len());
    File::open(path)?.take(LFS_POINTER.len() as u64).read_to_end(&mut head)?;
    Ok(head == LFS_POINTER)
}

/// The first paths of `paths`, clipped, and the count of the rest.
fn listed(paths: &[String]) -> String {
    let mut text = paths.iter().take(MAX_LISTED).map(|path| clip(path)).collect::<Vec<_>>().join(", ");
    if paths.len() > MAX_LISTED {
        text.push_str(&format!(" and {} more", paths.len() - MAX_LISTED));
    }
    text
}

/// The git rows that a trusted fetch may load (RL11, R6): each git row that is the root of a package of the operator
/// (`package` and `git` set), and each git row that a dependency edge of a row of the set reaches. A registry row ends a
/// path: a git row below it is not trusted. A row whose edges do not read reaches nothing (fail closed).
#[must_use]
pub fn git_trust(rows: &[LockRow]) -> BTreeSet<RowId> {
    git_trust_without(rows, &BTreeSet::new())
}

/// [`git_trust`] where no path starts at a root of `untrusted`: the roots that this resolve fetched untrusted.
pub(crate) fn git_trust_without(rows: &[LockRow], untrusted: &BTreeSet<RowId>) -> BTreeSet<RowId> {
    let by_id: BTreeMap<RowId, &LockRow> = rows.iter().map(|row| (row_id(row), row)).collect();
    let roots = rows.iter().filter(|row| row.package.is_some() && row.git.is_some());
    let mut stack: Vec<RowId> = roots.map(row_id).filter(|id| !untrusted.contains(id)).collect();
    let mut trusted = BTreeSet::new();
    while let Some(id) = stack.pop() {
        let Some(row) = by_id.get(&id) else { continue };
        if !trusted.insert(id) {
            continue;
        }
        let Ok(edges) = parse_edges(&row.dependencies) else { continue };
        for (key, edge) in &edges {
            if let Some(next @ (_, RowKey::Git(_))) = edge_id(key, edge)
                && !trusted.contains(&next)
            {
                stack.push(next);
            }
        }
    }
    trusted
}
