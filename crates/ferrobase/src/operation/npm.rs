//! The npm part of the steps of an operation with no server (plan 4g, Task 13): the plan (the solve and the resolve), the
//! fetch of the tarballs, the module tree and the links of the build, the lock rows of the hold, and the trim at the end.
//! Every function that blocks (a fetch, a write of the store or of the tree) runs on `spawn_blocking` or is called off the
//! async workers.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use ferrobase_data::{PackageName, PackageRow, package_lock::LockRow};
use ferrobase_packages::{
    manifest::CompiledManifest,
    npm::{
        DepsInput, DepsRoot, Integrity, Modules, NpmName, NpmRange, NpmVersion, Platform, Request, Resolved, RowIntegrity, Store,
        git::{Committish, GitSpec, GitTree, PickedKind, Selector, SubPath, Trust, git_trust},
        git_commit_text, identity_link_name, resolve_deps, row_id, source_link_name,
    },
    plan::PlanRefusal,
    rust_package::RustPackages,
    solve::{Asked, AvailableRust, Chosen, ChosenReason, Fixed, Solution, SolveIndex, SolveInput, solve},
    version::PackageVersion,
};
use serde_json::{Value, json};

use super::request::{OpKind, OpRefused, OpRequest, Spec};
use crate::{
    app::Origin,
    npm_source::{NpmPlan, NpmSource},
};

/// The npm name of an installed row that comes from npm, or `None` for another source.
pub(crate) fn npm_of(row: &PackageRow) -> Option<String> {
    let source: Value = ferrobase_json::from_str(&row.source).ok()?;
    source.get("npm").and_then(Value::as_str).map(str::to_string)
}

/// The stored range of an installed row that comes from npm.
fn range_of(row: &PackageRow) -> Option<String> {
    let source: Value = ferrobase_json::from_str(&row.source).ok()?;
    source.get("range").and_then(Value::as_str).map(str::to_string)
}

/// True when the row is an operator package from npm.
pub(crate) fn is_operator_npm(row: &PackageRow) -> bool {
    row.origin == Origin::Operator.as_str() && npm_of(row).is_some()
}

/// The source of an installed package from git, as `_packages.source` stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitSource {
    /// The spec with no committish.
    pub spec: String,
    /// The selector that the install asked (`ref`: a branch, a tag, a commit or `semver:<range>`, with no `path:`), or
    /// `None` for the default branch.
    pub committish: Option<String>,
    /// The subdirectory of `path:`, or `None` for the root of the repo.
    pub path: Option<String>,
    /// The commit.
    pub sha: String,
    /// The tree value.
    pub integrity: String,
    /// The record of the operator's consent (R6): true when the operator named the source, or a trusted package did. Only
    /// then may a fetch of it use a token and a private origin.
    pub trusted: bool,
}

/// The source of an installed row that comes from git, or `None` for another source.
pub(crate) fn git_of(row: &PackageRow) -> Option<GitSource> {
    let source: Value = ferrobase_json::from_str(&row.source).ok()?;
    let text = |key: &str| source.get(key).and_then(Value::as_str).map(str::to_string);
    Some(GitSource {
        spec: text("git")?,
        committish: text("ref"),
        path: text("path"),
        sha: text("sha")?,
        integrity: text("integrity")?,
        trusted: source.get("trusted").and_then(Value::as_bool) == Some(true),
    })
}

/// The packages from git of `rows` that are recorded as trusted: the roots of `git_trust`.
pub(crate) fn trusted_git_packages(rows: &[PackageRow]) -> BTreeSet<String> {
    rows.iter().filter(|row| git_of(row).is_some_and(|git| git.trusted)).map(|row| row.name.clone()).collect()
}

/// The trust of a fetch of the installed source `source`.
fn trust_of(source: &GitSource) -> Trust {
    if source.trusted { Trust::Trusted } else { Trust::Untrusted }
}

/// The text of `selector` alone, as `ref` of the source JSON stores it: `None` for the default branch.
fn selector_text(selector: &Selector) -> Option<String> {
    Committish { selector: selector.clone(), path: None }.text()
}

/// The source JSON of a package from git (section 8): the spec with no committish, `selector` (the stored `ref`), the
/// subdirectory, the commit and the tree value. It holds no `resolved` text and no token.
pub(crate) fn git_source_json(tree: &GitTree, selector: Option<String>) -> Value {
    // `ref` is the selector alone (branch, tag, commit or `semver:<range>`); the subdirectory is `path`.
    json!({
        "git": tree.spec.without_committish(),
        "ref": selector,
        "path": tree.spec.committish.path.as_ref().map(SubPath::as_text),
        "sha": tree.identity.sha(),
        "integrity": tree.integrity.to_text(),
        "trusted": tree.trust == Trust::Trusted,
    })
}

/// The name of the link `sources/<package>/<name>` of an installed row with lock rows: its version, or for a package from
/// git its version and its commit ([`source_link_name`]), so that two commits of one version never share a link.
pub(crate) fn source_link_of(row: &PackageRow) -> String {
    let commit = git_of(row).map(|git| git_commit_text(&git.sha, git.path.as_deref()));
    source_link_name(&row.version, commit.as_deref())
}

/// The directory `<data>/packages/sources/<package>/<name>` of the row (see [`source_link_of`]).
pub(crate) fn source_link_path(data: &Path, row: &PackageRow) -> PathBuf {
    data.join("packages").join("sources").join(&row.name).join(source_link_of(row))
}

/// True when the row is an operator package from git.
pub(crate) fn is_operator_git(row: &PackageRow) -> bool {
    row.origin == Origin::Operator.as_str() && git_of(row).is_some()
}

/// True when the row has lock rows: a package from npm or from git.
pub(crate) fn uses_lock(row: &PackageRow) -> bool {
    npm_of(row).is_some() || git_of(row).is_some()
}

/// The npm name of an installed row: the `npm` of its source, or for a package from git the name of its git root lock row
/// in `locked` (RL6).
fn npm_name_of(row: &PackageRow, locked: &[LockRow]) -> Option<String> {
    if let Some(npm) = npm_of(row) {
        return Some(npm);
    }
    git_of(row)?;
    let root = locked.iter().find(|lock| lock.package.as_deref() == Some(row.name.as_str()) && lock.git.is_some())?;
    Some(root.name.clone())
}

/// True when the request needs the registry, the store or the lock: an npm spec, or an upgrade, a downgrade or an uninstall
/// of an installed package that comes from npm.
pub(crate) fn involves_npm(request: &OpRequest, rows: &[PackageRow]) -> bool {
    request.specs.iter().any(|spec| match spec {
        Spec::Npm(_) | Spec::Git(_) => true,
        Spec::Name(name) | Spec::NameAt(name, _) => rows.iter().any(|row| row.name == *name && uses_lock(row)),
        Spec::Local(_) => false,
    })
}

fn refusal(code: &'static str, detail: impl Into<String>) -> PlanRefusal {
    PlanRefusal { code, details: vec![detail.into()] }
}

/// The `OpRefused` of a refusal of the plan.
pub(crate) fn refused_of(refusal: &PlanRefusal) -> OpRefused {
    OpRefused { code: refusal.code.to_string(), message: refusal.details.join("; "), details: refusal.details.clone() }
}

/// What the request asks of npm: the asked packages and the packages that go away.
struct Work {
    asked: Vec<Asked>,
    /// With [`OpRequest::keep_range`]: the stored range of each asked package, which the plan takes in place of the
    /// text of the request.
    kept_ranges: BTreeMap<NpmName, String>,
    /// The package names that the operation changes or removes.
    named: BTreeSet<String>,
    removed: Vec<PackageName>,
    /// The tree of each git spec of the command, by its npm name.
    git_trees: BTreeMap<String, Arc<GitTree>>,
    /// Each upgrade and downgrade of an installed package from git, by its npm name.
    git_moves: BTreeMap<String, GitMove>,
    /// The warnings of the request (`git_tag_moved`).
    warnings: Vec<String>,
}

/// The upgrade or the downgrade of an installed package from git (U1, U2).
struct GitMove {
    /// The commit that is installed now.
    from_sha: String,
    /// The `ref` that the new source JSON stores.
    stored_ref: Option<String>,
    /// True when the new commit has the installed version (`sameVersion`).
    same_version: bool,
}

/// The `ref` that a move of a package from git stores.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StoredRef {
    /// This text (`None`: the default branch).
    Text(Option<String>),
    /// The commit that the fetch picked (a downgrade, as `=<version>` of npm).
    Sha,
}

/// The text of the refusal of a downgrade of a git package that names no commit and no tag.
const DOWNGRADE_NAMES_A_COMMIT: &str = "a downgrade of a git package names a commit SHA or a tag";

/// The spec that a move of the installed git package `name` (of `source`) fetches, and the `ref` that it stores (U1, U2).
/// `asked` is the text after `@`; with `keep_range` the stored committish stays, and the text of an upgrade is read as
/// `semver:<text>`. A committish with no `path:` keeps the stored subdirectory. Reads nothing.
///
/// # Errors
/// `not_an_upgrade` for an upgrade with no `@` of a package pinned to a commit; `git_spec` for a downgrade that names no
/// commit and no tag that the text can show (no `@`, `semver:`, only `path:`), and for a text that does not parse.
fn move_spec(
    name: &str,
    source: &GitSource,
    kind: OpKind,
    asked: Option<&str>,
    keep_range: bool,
) -> Result<(GitSpec, StoredRef), PlanRefusal> {
    let parse = |text: &str| Committish::parse(text).map_err(|error| refusal(error.code, error.message));
    let stored = match &source.committish {
        Some(text) => parse(text)?.selector,
        None => Selector::Default,
    };
    let asked = match asked {
        Some(text) if keep_range && kind == OpKind::Upgrade => Some(parse(&format!("semver:{text}"))?),
        Some(text) => Some(parse(text)?),
        None => None,
    };
    if kind == OpKind::Downgrade
        && asked.as_ref().is_none_or(|committish| matches!(committish.selector, Selector::Default | Selector::Semver(_)))
    {
        return Err(refusal("git_spec", format!("{DOWNGRADE_NAMES_A_COMMIT}: `downgrade {name}@<sha or tag>`")));
    }
    if kind == OpKind::Upgrade
        && asked.is_none()
        && let Selector::Sha(sha) = &stored
    {
        return Err(refusal(
            "not_an_upgrade",
            format!("{name} is pinned to the commit {}; to move it, name a committish: `upgrade {name}@<committish>`", sha.as_str()),
        ));
    }
    let stored_path = source.path.as_deref().map(SubPath::parse).transpose().map_err(|error| refusal(error.code, error.message))?;
    let (selector, path) = match &asked {
        Some(committish) => (committish.selector.clone(), committish.path.clone().or(stored_path)),
        None => (stored.clone(), stored_path),
    };
    let stored_ref = match (&asked, kind) {
        (None, _) => StoredRef::Text(source.committish.clone()),
        (Some(_), _) if keep_range => StoredRef::Text(source.committish.clone()),
        (Some(_), OpKind::Downgrade) => StoredRef::Sha,
        (Some(committish), _) => StoredRef::Text(selector_text(&committish.selector)),
    };
    let text = match (Committish { selector, path }).text() {
        Some(committish) => format!("{}#{committish}", source.spec),
        None => source.spec.clone(),
    };
    let spec = GitSpec::parse_top(&text)
        .map_err(|error| refusal(error.code, error.message))?
        .ok_or_else(|| refusal("plan_internal_error", format!("the stored git source of {name} is not a git spec")))?;
    Ok((spec, stored_ref))
}

/// The first 12 hex digits of a commit, as the plan texts show it.
fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// The upgrade or the downgrade of the installed git package `row` (U1, U2, R12): fetches the new commit with `load_git`
/// and checks it against the installed one. Adds the asked package, its tree and its move to `work`.
///
/// # Errors
/// The errors of [`move_spec`] and of the fetch; `git_name_mismatch` for a `package.json` of another npm name; `git_spec`
/// for a downgrade to a branch; `not_an_upgrade` for an upgrade to the installed commit or to a lower version.
fn classify_git_move(
    work: &mut Work,
    request: &OpRequest,
    row: &PackageRow,
    source: &GitSource,
    locked: &[LockRow],
    asked: Option<&str>,
    load_git: &mut LoadGit<'_>,
) -> Result<(), PlanRefusal> {
    let name = row.name.as_str();
    if row.origin == Origin::App.as_str() {
        return Err(refusal("package_origin_app", format!("{name} comes from the app; change it with a deploy")));
    }
    let installed_npm = npm_name_of(row, locked)
        .ok_or_else(|| refusal("plan_internal_error", format!("the lockfile has no root row of the git package {name}")))?;
    let (spec, stored_ref) = move_spec(name, source, request.kind, asked, request.keep_range)?;
    // A move keeps the trust of the installed source: it never raises it (R6).
    let tree = load_git(&spec, trust_of(source))?;
    if tree.name.as_str() != installed_npm {
        return Err(refusal(
            "git_name_mismatch",
            format!(
                "the package.json of {} names {}, not {installed_npm}; install the other package by its own spec",
                tree.identity.text(),
                tree.name.as_str()
            ),
        ));
    }
    if request.kind == OpKind::Downgrade && !matches!(tree.picked.kind, PickedKind::Sha | PickedKind::Tag(_)) {
        return Err(refusal("git_spec", format!("{DOWNGRADE_NAMES_A_COMMIT}, and {:?} is a branch", spec.text())));
    }
    let sha = tree.identity.sha().to_owned();
    // An automatic upgrade installs the commit that its dry run read: a tag that moved since is a change of the set.
    if let Some(planned) = request.expect_from.get(name).and_then(|expected| expected.to_sha.as_deref())
        && planned != sha
    {
        return Err(refusal(
            "set_changed",
            format!("{name}: the ref picks the commit {}, not the commit {} of the dry run", short_sha(&sha), short_sha(planned)),
        ));
    }
    let version = tree.meta.version.as_str();
    let mut same_version = false;
    if request.kind == OpKind::Upgrade {
        if sha == source.sha {
            return Err(refusal("not_an_upgrade", format!("{name} is at the commit {} already", short_sha(&sha))));
        }
        let invalid = |error: ferrobase_packages::version::VersionError| refusal("invalid_version", format!("{name}: {error}"));
        let (new, old) = (PackageVersion::parse(version).map_err(invalid)?, PackageVersion::parse(&row.version).map_err(invalid)?);
        if new < old {
            return Err(refusal(
                "not_an_upgrade",
                format!("{name} {new} of the commit {} is not above the installed {old}; downgrade it instead", short_sha(&sha)),
            ));
        }
        same_version = new == old;
    }
    if let PickedKind::Tag(tag) = &tree.picked.kind
        && sha != source.sha
        && source.committish.as_deref().is_some_and(|stored| stored == tag || stored.strip_prefix("refs/tags/") == Some(tag.as_str()))
    {
        work.warnings.push(format!("git_tag_moved: {name}: the tag {tag} moved from {} to {}", short_sha(&source.sha), short_sha(&sha)));
    }
    let range = NpmRange::parse(&format!("={version}")).map_err(|error| refusal(error.code, error.message))?;
    let package = PackageName::parse(name).map_err(|error| refusal("invalid_spec", error.to_string()))?;
    let stored_ref = match stored_ref {
        StoredRef::Text(text) => text,
        StoredRef::Sha => Some(sha),
    };
    work.asked.push(Asked { npm: tree.name.clone(), request: Request::Range(range), package: Some(package) });
    work.named.insert(name.to_owned());
    work.git_moves.insert(tree.name.as_str().to_owned(), GitMove { from_sha: source.sha.clone(), stored_ref, same_version });
    work.git_trees.insert(tree.name.as_str().to_owned(), tree);
    Ok(())
}

/// The refusal of a downgrade that does not name an exact version.
fn version_needed(text: &str) -> PlanRefusal {
    refusal(
        "npm_version_needed",
        format!("a downgrade of a package from npm names an exact version (`downgrade <package>@<version>`), and {text:?} is not one"),
    )
}

/// The request that a downgrade names: an exact version.
fn exact_request(text: &str) -> Result<Request, PlanRefusal> {
    let version = NpmVersion::parse(text).map_err(|_| version_needed(text))?;
    if PackageVersion::parse(text).is_err() || version.as_str() != text {
        return Err(version_needed(text));
    }
    let range = NpmRange::parse(&format!("={text}")).map_err(|error| refusal(error.code, error.message))?;
    Ok(Request::Range(range))
}

/// `package_installed` when a row of `installed` has the npm name `npm` (from npm, or from git by its lock root row),
/// naming the way to change it.
fn refuse_installed(npm: &NpmName, installed: &[PackageRow], locked: &[LockRow]) -> Result<(), PlanRefusal> {
    let Some(row) = installed.iter().find(|row| npm_name_of(row, locked).as_deref() == Some(npm.as_str())) else { return Ok(()) };
    let change = if row.origin == Origin::App.as_str() {
        "it comes from the app: change it in the package.json of the app (its dependencies and `ferrobase.packages`), then deploy"
    } else {
        "upgrade or downgrade it"
    };
    Err(refusal("package_installed", format!("{} is installed as the package {}; {change}", npm.as_str(), row.name)))
}

/// The loader of the tree of a git spec of the command.
type LoadGit<'a> = dyn FnMut(&GitSpec, Trust) -> Result<Arc<GitTree>, PlanRefusal> + 'a;

/// What the request asks of npm. A git spec of the command is fetched with `load_git` (C2: trusted) and asks the one
/// version of its tree.
fn classify(request: &OpRequest, installed: &[PackageRow], locked: &[LockRow], load_git: &mut LoadGit<'_>) -> Result<Work, PlanRefusal> {
    let mut work = Work {
        asked: Vec::new(),
        kept_ranges: BTreeMap::new(),
        named: BTreeSet::new(),
        removed: Vec::new(),
        git_trees: BTreeMap::new(),
        git_moves: BTreeMap::new(),
        warnings: Vec::new(),
    };
    let keep_range = request.keep_range;
    for spec in &request.specs {
        match (request.kind, spec) {
            (_, Spec::Npm(install)) => {
                refuse_installed(&install.name, installed, locked)?;
                work.asked.push(Asked { npm: install.name.clone(), request: install.request.clone(), package: None });
            }
            (_, Spec::Git(git)) => {
                // C2: a spec of the operator is trusted.
                let tree = load_git(git, Trust::Trusted)?;
                refuse_installed(&tree.name, installed, locked)?;
                let version = tree.meta.version.as_str();
                let range = NpmRange::parse(&format!("={version}")).map_err(|error| refusal(error.code, error.message))?;
                work.asked.push(Asked { npm: tree.name.clone(), request: Request::Range(range), package: None });
                work.git_trees.insert(tree.name.as_str().to_string(), tree);
            }
            (OpKind::Uninstall, Spec::Name(name)) => {
                if installed.iter().any(|row| row.name == *name && uses_lock(row)) {
                    work.removed.push(PackageName::parse(name).map_err(|error| refusal("invalid_spec", error.to_string()))?);
                    work.named.insert(name.clone());
                }
            }
            (OpKind::Upgrade | OpKind::Downgrade, Spec::Name(name) | Spec::NameAt(name, _)) => {
                let git_row =
                    installed.iter().find(|row| row.name == *name && npm_of(row).is_none()).and_then(|row| Some((row, git_of(row)?)));
                if let Some((row, source)) = git_row {
                    let asked = if let Spec::NameAt(_, text) = spec { Some(text.as_str()) } else { None };
                    classify_git_move(&mut work, request, row, &source, locked, asked, load_git)?;
                    continue;
                }
                let Some((row, npm)) = installed.iter().find(|row| row.name == *name).and_then(|row| Some((row, npm_of(row)?))) else {
                    continue;
                };
                if row.origin == Origin::App.as_str() {
                    return Err(refusal("package_origin_app", format!("{name} comes from the app; change it with a deploy")));
                }
                let request = match (request.kind, spec) {
                    (OpKind::Downgrade, Spec::NameAt(_, version)) => exact_request(version)?,
                    (OpKind::Downgrade, _) => return Err(version_needed("")),
                    (_, Spec::NameAt(_, text)) => {
                        Request::parse_optional(Some(text)).map_err(|error| refusal(error.code, error.message))?
                    }
                    _ => Request::parse_optional(range_of(row).as_deref()).map_err(|error| refusal(error.code, error.message))?,
                };
                let package = PackageName::parse(name).map_err(|error| refusal("invalid_spec", error.to_string()))?;
                let npm = NpmName::parse(&npm).map_err(|error| refusal(error.code, error.message))?;
                if keep_range {
                    let range = range_of(row).ok_or_else(|| {
                        refusal("npm_range_missing", format!("{name} has no stored range to keep; upgrade it with a range first"))
                    })?;
                    work.kept_ranges.insert(npm.clone(), range);
                }
                work.asked.push(Asked { npm, request, package: Some(package) });
                work.named.insert(name.clone());
            }
            _ => {}
        }
    }
    Ok(work)
}

/// The text of the stored range of a request (ruling 21): the range as it was written, a tag as the range of its version.
fn stored_range(request: &Request, version: &str) -> String {
    match request {
        Request::Range(range) => range.as_str().to_string(),
        Request::Tag(_) => peer_range(version),
    }
}

/// The range of a package that no command named a range for: `^<version>`, and `=<version>` for a pre-release.
fn peer_range(version: &str) -> String {
    if NpmVersion::parse(version).is_ok_and(|parsed| parsed.is_pre_release()) { format!("={version}") } else { format!("^{version}") }
}

fn reason_text(reason: &ChosenReason) -> String {
    match reason {
        ChosenReason::Asked => "asked".to_string(),
        ChosenReason::PeerOf(name) => format!("peer of {name}"),
    }
}

/// The key of a lock row: `(name, version, git text)`.
fn key_of(row: &LockRow) -> (String, String, String) {
    (row.name.clone(), row.version.clone(), row.git_text())
}

/// `[name, version]` for a registry row, `[name, version, "<identity>"]` for a git row.
fn keys_json(rows: &BTreeSet<(String, String, String)>) -> Value {
    Value::Array(
        rows.iter().map(|(name, version, git)| if git.is_empty() { json!([name, version]) } else { json!([name, version, git]) }).collect(),
    )
}

/// The npm part of the plan JSON (ruling 22). A package from git has `git: {spec, sha}` (the spec with no committish), and
/// `gitFetches` lists each git row that the resolve fetched (RL9). No entry has a `resolved` text.
fn plan_json(solution: &Solution, work: &Work, resolved: &Resolved, locked: &[LockRow], warnings: &[String]) -> Value {
    let rows = &resolved.rows;
    let mut chosen: Vec<&Chosen> = solution.chosen.iter().collect();
    chosen.sort_by(|a, b| a.package.cmp(&b.package));
    let packages: Vec<Value> = chosen
        .iter()
        .map(|each| {
            let version = each.version.as_str();
            let integrity = rows.iter().find(|row| is_root_of(row, each)).map(|row| row.integrity.clone());
            let range = match work.asked.iter().find(|asked| asked.npm == each.npm) {
                Some(asked) => work.kept_ranges.get(&each.npm).cloned().unwrap_or_else(|| stored_range(&asked.request, version)),
                None => peer_range(version),
            };
            let moved = work.git_moves.get(each.npm.as_str());
            let git = work.git_trees.get(each.npm.as_str()).map(|tree| {
                let mut git = json!({ "spec": tree.spec.without_committish(), "sha": tree.identity.sha() });
                if let Some(moved) = moved {
                    git["fromSha"] = json!(moved.from_sha);
                }
                git
            });
            let mut entry = json!({
                "package": each.package.as_str(),
                "npm": each.npm.as_str(),
                "version": version,
                "integrity": integrity,
                "range": range,
                "reason": reason_text(&each.reason),
                "git": git,
            });
            if moved.is_some_and(|moved| moved.same_version) {
                entry["sameVersion"] = json!(true);
            }
            entry
        })
        .collect();
    let git_fetches: Vec<Value> = resolved
        .git_fetches
        .iter()
        .map(|(name, repo, sha, token)| json!({ "name": name, "repo": repo, "sha": sha, "token": token }))
        .collect();
    let new: BTreeSet<(String, String, String)> = rows.iter().map(key_of).collect();
    let old: BTreeSet<(String, String, String)> = locked.iter().map(key_of).collect();
    json!({
        "packages": packages,
        "added": keys_json(&new.difference(&old).cloned().collect()),
        "removed": keys_json(&old.difference(&new).cloned().collect()),
        "gitFetches": git_fetches,
        "warnings": warnings,
    })
}

/// The stored manifest of an installed row.
fn stored_manifest(row: &PackageRow) -> Result<CompiledManifest, PlanRefusal> {
    ferrobase_json::from_str(&row.manifest)
        .map_err(|error| refusal("plan_internal_error", format!("the stored manifest of {} does not read: {error}", row.name)))
}

/// The rows of the lockfile and nothing else of the database, on a read-only open.
fn read_lock(data: &Path) -> anyhow::Result<Vec<LockRow>> {
    let Some(conn) = super::record::read_only(data)? else { return Ok(Vec::new()) };
    if !super::record::has_table(&conn, "_package_lock")? {
        return Ok(Vec::new());
    }
    Ok(ferrobase_data::package_lock::lock_rows_on(&conn)?)
}

/// The Rust packages of the binary that `rows` do not install, as the candidates of the solve.
fn available_rust(rows: &[PackageRow], rust: &RustPackages) -> Result<Vec<AvailableRust>, PlanRefusal> {
    let mut available = Vec::new();
    for name in rust.names() {
        if rows.iter().any(|row| row.name == name) {
            continue;
        }
        let Some(package) = rust.find(name) else { continue };
        let manifest = ferrobase_packages::rust::compile_rust(package.decl())
            .map_err(|error| refusal(error.code, format!("{}: {}", error.file, error.message)))?;
        available.push(AvailableRust { manifest });
    }
    Ok(available)
}

/// The packages of the command that are not from npm (local package directories, Rust packages of the binary): the new
/// manifest of each install, upgrade and downgrade, and the name of each uninstall. The solve takes them as the new set
/// has them, so an npm package of the command can have one of them as its peer, and the reverse.
#[derive(Debug, Clone, Default)]
pub(crate) struct OtherChanges {
    /// The manifests that the command installs or changes to.
    pub(crate) manifests: Vec<CompiledManifest>,
    /// The names that the command uninstalls.
    pub(crate) uninstalled: Vec<PackageName>,
}

/// True when a package of the command from another source needs a peer that only its `peerSources` can give: the peer is
/// required, not installed, not in the command and not a Rust package of the binary. The command then has npm work.
pub(crate) fn needs_peer_source(other: &OtherChanges, installed: &[PackageRow], rust: &RustPackages) -> bool {
    let present = |peer: &str| {
        installed.iter().any(|row| row.name == peer)
            || other.manifests.iter().any(|manifest| manifest.name == peer)
            || rust.find(peer).is_some()
    };
    other
        .manifests
        .iter()
        .any(|manifest| manifest.required_peers().into_iter().any(|peer| manifest.peer_sources.contains_key(peer) && !present(peer)))
}

/// The packages whose git `peerSources` are fetched trusted (R6): each installed package that does not come from npm (a
/// package from git only when it is recorded as trusted), each package of the command from another source, and each
/// package of a git tree of the command that was fetched trusted. A package from the registry is never one of them.
fn git_trusted(
    source: &NpmSource,
    installed: &[PackageRow],
    other: &OtherChanges,
    git_trees: &BTreeMap<String, Arc<GitTree>>,
) -> Result<BTreeSet<PackageName>, PlanRefusal> {
    let invalid = |error: ferrobase_data::NameError| refusal("plan_internal_error", error.to_string());
    let local =
        installed.iter().filter(|row| npm_of(row).is_none() && git_of(row).is_none_or(|git| git.trusted)).map(|row| row.name.as_str());
    let mut trusted = local
        .chain(other.manifests.iter().map(|manifest| manifest.name.as_str()))
        .map(|name| PackageName::parse(name).map_err(invalid))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut index = source.clone();
    for tree in git_trees.values().filter(|tree| tree.trust == Trust::Trusted) {
        // A version that is no package version is no candidate of the solve.
        let Some(version) = tree.meta.version.package_version() else { continue };
        let manifest = index.manifest(&tree.name, &version).map_err(|error| PlanRefusal { code: error.code, details: vec![error.text] })?;
        trusted.insert(PackageName::parse(&manifest.name).map_err(invalid)?);
    }
    Ok(trusted)
}

fn plan_blocking(
    source: &NpmSource,
    request: &OpRequest,
    installed: &[PackageRow],
    rust: &RustPackages,
    other: &OtherChanges,
) -> Result<Option<NpmPlan>, PlanRefusal> {
    let locked = read_lock(source.data()).map_err(|error| refusal("storage", format!("{error:#}")))?;
    // The tree value is the first fetch's (C5); the apply checks the same value.
    let mut load_git = |spec: &GitSpec, trust: Trust| {
        source.git_tree(spec, trust).map_err(|error| PlanRefusal { code: error.code, details: vec![error.text] })
    };
    let mut work = classify(request, installed, &locked, &mut load_git)?;
    let needs_peer = needs_peer_source(other, installed, rust);
    if work.asked.is_empty() && work.removed.is_empty() && !needs_peer {
        return Ok(None);
    }
    for tree in work.git_trees.values() {
        source.add_git_root(tree.clone());
    }
    let binary = PackageVersion::parse(env!("CARGO_PKG_VERSION")).map_err(|error| refusal("plan_internal_error", error.to_string()))?;
    // The rows that the command changes by another source give way to their new manifests (or go, for an uninstall).
    let replaced: BTreeSet<&str> = other
        .manifests
        .iter()
        .map(|manifest| manifest.name.as_str())
        .chain(other.uninstalled.iter().map(PackageName::as_str))
        .chain(work.removed.iter().map(PackageName::as_str))
        .collect();
    let staying: Vec<&PackageRow> =
        installed.iter().filter(|row| !work.named.contains(&row.name) && !replaced.contains(row.name.as_str())).collect();
    let solution = if work.asked.is_empty() && !needs_peer {
        Solution { chosen: Vec::new(), rust: Vec::new(), warnings: Vec::new() }
    } else {
        let mut fixed = staying.iter().map(|row| Ok(Fixed { manifest: stored_manifest(row)? })).collect::<Result<Vec<_>, PlanRefusal>>()?;
        fixed.extend(other.manifests.iter().map(|manifest| Fixed { manifest: manifest.clone() }));
        let mut available = available_rust(installed, rust)?;
        available.retain(|candidate| !replaced.contains(candidate.manifest.name.as_str()));
        let trusted = git_trusted(source, installed, other, &work.git_trees)?;
        let input = SolveInput {
            binary: &binary,
            fixed: &fixed,
            available_rust: &available,
            asked: &work.asked,
            removed: &work.removed,
            git_trusted: &trusted,
        };
        let mut index = source.clone();
        solve(&input, &mut index).map_err(|error| PlanRefusal { code: error.code, details: vec![error.text] })?
    };
    // A peer from a git `peerSources`: the source gave its tree to the solve. As a git spec of the command, it is refused
    // when an installed package has its npm name.
    for each in &solution.chosen {
        if !work.git_trees.contains_key(each.npm.as_str())
            && let Some(tree) = source.git_root(&each.npm)
        {
            refuse_installed(&tree.name, installed, &locked)?;
            work.git_trees.insert(tree.name.as_str().to_owned(), tree);
        }
    }

    let mut roots = Vec::with_capacity(solution.chosen.len());
    let mut git_sources = BTreeMap::new();
    for each in &solution.chosen {
        if let Some(tree) = work.git_trees.get(each.npm.as_str()) {
            let selector = match work.git_moves.get(each.npm.as_str()) {
                Some(moved) => moved.stored_ref.clone(),
                None => selector_text(&tree.spec.committish.selector),
            };
            git_sources.insert(each.package.as_str().to_string(), git_source_json(tree, selector));
            roots.push(DepsRoot { package: each.package.clone(), npm: each.npm.clone(), meta: tree.meta.clone(), git: Some(tree.clone()) });
            continue;
        }
        let packument = source.read_packument(&each.npm).map_err(|error| refusal(error.code, error.message))?;
        let meta = packument
            .versions
            .get(each.version.as_str())
            .ok_or_else(|| refusal("npm_no_version", format!("the registry has no version {} of {}", each.version, each.npm.as_str())))?;
        roots.push(DepsRoot { package: each.package.clone(), npm: each.npm.clone(), meta: meta.clone(), git: None });
    }
    let kept: Vec<PackageName> = staying
        .iter()
        .filter(|row| is_operator_npm(row) || is_operator_git(row))
        .map(|row| PackageName::parse(&row.name).map_err(|error| refusal("plan_internal_error", error.to_string())))
        .collect::<Result<_, _>>()?;
    let mut package_npm_names: BTreeSet<NpmName> =
        staying.iter().filter_map(|row| npm_name_of(row, &locked)).filter_map(|text| NpmName::parse(&text).ok()).collect();
    package_npm_names.extend(solution.chosen.iter().map(|each| each.npm.clone()));
    let manifests = staying.iter().map(|row| stored_manifest(row)).collect::<Result<Vec<_>, _>>()?;
    for manifest in manifests.iter().chain(&other.manifests).chain(solution.chosen.iter().map(|each| &each.manifest)) {
        package_npm_names.extend(manifest.peer_sources.values().filter_map(|text| NpmName::parse(text).ok()));
    }
    let pins = crate::app::npm_pins(source.app()).map_err(|error| refusal("plan_internal_error", format!("{error:#}")))?;
    let platform = Platform::current();
    let trusted = trusted_git_packages(installed);
    let input = DepsInput {
        roots: &roots,
        pins: &pins,
        locked: &locked,
        kept: &kept,
        package_npm_names: &package_npm_names,
        trusted: &trusted,
        platform: &platform,
    };
    let mut meta = source.clone();
    let resolved = resolve_deps(&input, &mut meta).map_err(|error| PlanRefusal { code: error.code, details: error.details })?;
    let mut warnings = solution.warnings.clone();
    warnings.extend(resolved.warnings.iter().cloned());
    warnings.extend(work.warnings.iter().cloned());
    warnings.sort();
    let json = plan_json(&solution, &work, &resolved, &locked, &warnings);
    let same_version = solution
        .chosen
        .iter()
        .filter(|each| work.git_moves.get(each.npm.as_str()).is_some_and(|moved| moved.same_version))
        .map(|each| each.package.as_str().to_owned())
        .collect();
    // The trusted git roots of the new set: the chosen trees that a trusted fetch gave, and the rows that stay.
    let staying_trusted = staying.iter().filter(|row| git_of(row).is_some_and(|git| git.trusted)).map(|row| row.name.clone());
    let fresh = roots.iter().filter(|root| root.git.as_ref().is_some_and(|tree| tree.trust == Trust::Trusted));
    let trusted_git = staying_trusted.chain(fresh.map(|root| root.package.as_str().to_owned())).collect();
    Ok(Some(NpmPlan {
        trusted_git,
        chosen: solution.chosen,
        rust: solution.rust,
        rows: resolved.rows,
        locked,
        json,
        warnings,
        git_sources,
        same_version,
    }))
}

/// The npm part of the plan of `request`: `None` when the request has no npm work. Reads the registry and puts the tarball
/// of each solved manifest in the store.
///
/// # Errors
/// The refusal of the request (`package_installed`, `npm_version_needed`, `package_origin_app`), of the solve (`no_solution`,
/// `package_name_taken`, `npm_integrity_mismatch`, ...) or of the resolve (`npm_peer_conflict`, `npm_platform`, ...).
pub(crate) async fn plan_npm(
    source: &NpmSource,
    request: &OpRequest,
    installed: &[PackageRow],
    rust: &RustPackages,
    other: &OtherChanges,
) -> Result<Option<NpmPlan>, PlanRefusal> {
    let (source, request, installed, rust, other) = (source.clone(), request.clone(), installed.to_vec(), rust.clone(), other.clone());
    ferrobase_log::spawn_blocking(move || plan_blocking(&source, &request, &installed, &rust, &other))
        .await
        .map_err(|error| refusal("plan_internal_error", format!("the npm plan did not finish: {error}")))?
}

/// True when `row` is the root row of `each`: the row whose `package` is the chosen package (a git row and a registry
/// row of one npm name and version can both be in the set; only the root row names the package).
fn is_root_of(row: &LockRow, each: &Chosen) -> bool {
    row.package.as_deref() == Some(each.package.as_str()) && row.name == each.npm.as_str() && row.version == each.version.as_str()
}

/// The directory of the module tree of the package `package` of `plan`: the link `sources/<package>/<version>`.
///
/// # Errors
/// A chosen package that has no lock row, or a version that does not parse: never a silent skip.
fn root_rows(plan: &NpmPlan) -> anyhow::Result<Vec<(&Chosen, &LockRow, NpmVersion)>> {
    plan.chosen
        .iter()
        .map(|each| {
            let row = plan.rows.iter().find(|row| is_root_of(row, each)).ok_or_else(|| {
                anyhow::anyhow!(
                    "the plan has no lock row for {}@{} (the root of {})",
                    each.npm.as_str(),
                    each.version.as_str(),
                    each.package
                )
            })?;
            let version = NpmVersion::parse(each.version.as_str()).map_err(|error| anyhow::anyhow!("{error}"))?;
            Ok((each, row, version))
        })
        .collect()
}

/// Gives each new npm package a package directory that holds only its own files (no dependencies), and the link in
/// `sources/`: the manifest, the schema and the migration files of the plan load from it. The build replaces it with the
/// full tree. A link or an entry that the lock does not name is removed by the trim.
///
/// # Errors
/// A store entry that is not there, or a write of the tree that fails.
pub(crate) fn scratch_npm(source: &NpmSource, plan: &NpmPlan) -> anyhow::Result<()> {
    let modules = Modules::open(source.data())?;
    let store = source.store();
    // An entry with the files of the row is the live one (or an earlier scratch): it is kept, so the live entry is not
    // replaced before the checks pass. An entry of other bytes at the same name and version (a version that was published
    // again) is replaced, so the plan reads the files of the row; the trim at the end makes the tree of the lock again.
    let alone: Vec<LockRow> = root_rows(plan)?
        .into_iter()
        .filter(|(_, row, _)| !modules.has_files_of(store, row))
        .map(|(_, row, _)| LockRow { dependencies: "{}".to_string(), peers: "{}".to_string(), ..row.clone() })
        .collect();
    modules.materialize(source.store(), &alone, source.app())?;
    link_roots(&modules, plan)?;
    Ok(())
}

/// The link `sources/<package>/<name>` ([`identity_link_name`]) of each new package from npm or git, and the
/// directories that they name.
fn link_roots(modules: &Modules, plan: &NpmPlan) -> anyhow::Result<Vec<(PackageName, PathBuf)>> {
    let mut linked = Vec::new();
    for (each, row, version) in root_rows(plan)? {
        let dir = modules.package_dir(&each.npm, &version, row.git.as_ref());
        // A package from git links by its version and its commit: the plan of a move to another commit of the same version
        // makes a new link beside the live one, never in its place.
        let link = modules.link_source(&each.package, &identity_link_name(each.version.as_str(), row.git.as_ref()), &dir)?;
        linked.push((each.package.clone(), link));
    }
    Ok(linked)
}

/// Step 2: puts the tarball of each lock row of the new set in the store, with its integrity checked.
///
/// # Errors
/// The code and the text of the first failure: a fetch code, `npm_integrity_mismatch`, a tarball code, `storage`.
pub(crate) async fn fetch_npm(source: &NpmSource, plan: &NpmPlan) -> Result<(), OpRefused> {
    let (source, rows, roots) = (source.clone(), plan.rows.clone(), plan.trusted_git.clone());
    let fetch = move || -> Result<(), OpRefused> {
        // RL11: the trust of a git row is the trust that the plan gave it, a function of the lock graph.
        let trusted = git_trust(&rows, &roots);
        for row in &rows {
            if row.git.is_some() {
                let trust = if trusted.contains(&row_id(row)) { Trust::Trusted } else { Trust::Untrusted };
                source
                    .put_git_row(row, trust)
                    .map_err(|error| OpRefused::new(error.code, format!("{}@{}: {}", row.name, row.version, error.text)))?;
                continue;
            }
            let name = NpmName::parse(&row.name).map_err(|error| OpRefused::new(error.code, error.message))?;
            let integrity = Integrity::parse(&row.integrity).map_err(|error| OpRefused::new(error.code, error.message))?;
            source
                .put_tarball(&name, &integrity, &row.resolved)
                .map_err(|error| OpRefused::new(error.code, format!("{}@{}: {}", row.name, row.version, error.text)))?;
        }
        Ok(())
    };
    ferrobase_log::spawn_blocking(fetch).await.map_err(|error| OpRefused::new("storage", format!("the fetch did not finish: {error}")))?
}

/// Step 3: the module tree of the new set and the links in `sources/`. Gives the package and the link of each new npm
/// package.
///
/// # Errors
/// The error of the module tree (`package_store_missing`, `npm_case_conflict`, a write that fails).
pub(crate) async fn build_npm(source: &NpmSource, plan: &NpmPlan) -> anyhow::Result<Vec<(PackageName, PathBuf)>> {
    let (source, plan) = (source.clone(), plan.clone());
    let build = move || -> anyhow::Result<Vec<(PackageName, PathBuf)>> {
        let modules = Modules::open(source.data())?;
        modules.materialize(source.store(), &plan.rows, source.app())?;
        link_roots(&modules, &plan)
    };
    ferrobase_log::spawn_blocking(build).await?
}

/// The lock rows that the hold writes: the rows of the plan, or `locked` when the operation has no npm plan.
#[must_use]
pub(crate) fn lock_rows_of(plan: Option<&NpmPlan>, locked: &[LockRow]) -> Vec<LockRow> {
    plan.map_or_else(|| locked.to_vec(), |plan| plan.rows.clone())
}

/// The end of an operation with npm work: makes the module tree of the lock rows that the database holds now (so that
/// after a failed operation the tree of the last good state comes back), then deletes each store entry and each module entry
/// that no lock row names, each link in `sources/` that no operator row of `_packages` names, and the scratch directories.
/// Blocks; the caller holds the lock of the data directory.
///
/// # Errors
/// The database cannot be read; the tree cannot be made (the delete is then skipped); a delete fails.
pub(crate) fn trim_npm(data: &Path, app: &Path) -> anyhow::Result<()> {
    let Some(conn) = super::record::read_only(data)? else { return Ok(()) };
    // A database with no lock table yet still has store entries of the operation to remove.
    let lock =
        if super::record::has_table(&conn, "_package_lock")? { ferrobase_data::package_lock::lock_rows_on(&conn)? } else { Vec::new() };
    let keep_sources: Vec<(String, String)> = if super::record::has_table(&conn, "_packages")? {
        ferrobase_data::packages::rows_on(&conn)?
            .into_iter()
            .filter(|row| row.origin == Origin::Operator.as_str() && uses_lock(row))
            .map(|row| {
                let link = source_link_of(&row);
                (row.name, link)
            })
            .collect()
    } else {
        Vec::new()
    };
    drop(conn);
    let store = Store::open(data)?;
    let modules = Modules::open(data)?;
    modules.materialize(&store, &lock, app)?;
    let (mut keep, mut keep_trees) = (BTreeSet::new(), BTreeSet::new());
    for row in &lock {
        match RowIntegrity::of_row(row).map_err(|error| anyhow::anyhow!("{error}"))? {
            RowIntegrity::Tarball(integrity) => keep.extend(integrity.hexes()),
            RowIntegrity::Tree(integrity) => {
                keep_trees.insert(integrity.hex());
            }
        }
    }
    store.trim(&keep, &keep_trees)?;
    modules.trim(&lock, &keep_sources)?;
    Ok(())
}

/// The sources of the new rows of an operation (ruling 21) by package name, for the changes of the planner.
pub(crate) fn changes_of(plan: &NpmPlan) -> BTreeMap<String, (CompiledManifest, String)> {
    plan.chosen
        .iter()
        .filter_map(|each| Some((each.package.as_str().to_string(), (each.manifest.clone(), plan.source_json(each.package.as_str())?))))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::MetadataExt as _,
        sync::{Arc, Mutex},
    };

    use ferrobase_packages::{
        manifest::{Capabilities, ClientParts, MANIFEST_FORMAT, ManifestCsp, PackageKind},
        npm::{
            FetchError, Registry, UnpackLimits,
            fake::tgz,
            git::{
                Advertisement, Forge, GitRepo, GitSettings, HttpForge, Sha40,
                fake::{FakeComment, FakeCommit, FakeForge, FakeKind, FakeRepo},
            },
        },
    };
    use ferrobase_sync::test_support::HANG_GUARD;
    use futures_util::future::BoxFuture;

    use super::*;

    /// A registry that the test never reaches.
    struct Nowhere;

    impl Registry for Nowhere {
        fn packument<'a>(&'a self, _: &'a NpmName) -> BoxFuture<'a, Result<Vec<u8>, FetchError>> {
            Box::pin(async { Err(FetchError { code: "npm_unreachable", message: "no registry in this test".to_string() }) })
        }

        fn tarball<'a>(&'a self, _: &'a NpmName, _: &'a str) -> BoxFuture<'a, Result<Vec<u8>, FetchError>> {
            Box::pin(async { Err(FetchError { code: "npm_unreachable", message: "no registry in this test".to_string() }) })
        }
    }

    fn manifest() -> CompiledManifest {
        CompiledManifest {
            format_version: MANIFEST_FORMAT,
            kind: PackageKind::Js,
            name: "crmlib".to_string(),
            version: "1.0.0".to_string(),
            description: "a test package".to_string(),
            peer_versions: BTreeMap::new(),
            optional_peers: Vec::new(),
            peer_sources: BTreeMap::new(),
            schema: None,
            migrations: None,
            server: None,
            seed: None,
            config: BTreeMap::new(),
            secrets: BTreeMap::new(),
            capabilities: Capabilities::default(),
            csp: ManifestCsp::default(),
            client: ClientParts::default(),
            native_modules: Vec::new(),
            route_memory_mb: None,
        }
    }

    fn row(name: &str, bytes: &[u8], package: Option<&str>, dependencies: &str) -> LockRow {
        LockRow {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            integrity: Integrity::of_bytes(bytes).to_sri(),
            resolved: String::new(),
            package: package.map(str::to_string),
            dependencies: dependencies.to_string(),
            peers: "{}".to_string(),
            optional: false,
            os: Vec::new(),
            cpu: Vec::new(),
            libc: Vec::new(),
            git: None,
        }
    }

    /// F11: the plan-time scratch step never replaces an entry of the module tree that is there already. A root with the
    /// name and the version of a live entry (which has its dependency links) keeps that entry: same directory, same link.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_scratch_step_keeps_a_live_entry() {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let (data, app) = (dir.path().join("data"), dir.path().join("app"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        let limits = UnpackLimits { max_bytes: 1 << 20, max_entries: 100 };
        let source = NpmSource::with_registry(&data, &app, Arc::new(Nowhere), limits).unwrap();
        let package_json =
            |name: &str| (String::from("package.json"), format!("{{\"name\":\"{name}\",\"version\":\"1.0.0\"}}").into_bytes());
        let (lib_bytes, dep_bytes) = (tgz(&[package_json("crm-lib")]), tgz(&[package_json("dep")]));
        let live = row("crm-lib", &lib_bytes, Some("crmlib"), r#"{"dep":{"range":"^1","to":"1.0.0"}}"#);
        let dep = row("dep", &dep_bytes, None, "{}");
        for (each, bytes) in [(&live, &lib_bytes), (&dep, &dep_bytes)] {
            source.store().put(&Integrity::parse(&each.integrity).unwrap(), bytes, &limits).unwrap();
        }
        let modules = Modules::open(&data).unwrap();
        modules.materialize(source.store(), &[live.clone(), dep], &app).unwrap();
        let name = NpmName::parse("crm-lib").unwrap();
        let entry = modules.package_dir(&name, &NpmVersion::parse("1.0.0").unwrap(), None);
        let top = entry.parent().and_then(Path::parent).unwrap().to_path_buf();
        let link = entry.parent().unwrap().join("dep");
        let (top_ino, target) = (std::fs::metadata(&top).unwrap().ino(), std::fs::read_link(&link).unwrap());

        let chosen = Chosen {
            package: PackageName::parse("crmlib").unwrap(),
            npm: name,
            version: PackageVersion::parse("1.0.0").unwrap(),
            manifest: manifest(),
            reason: ChosenReason::Asked,
        };
        let plan = NpmPlan {
            chosen: vec![chosen],
            rust: Vec::new(),
            rows: vec![live],
            locked: Vec::new(),
            json: Value::Null,
            warnings: Vec::new(),
            git_sources: BTreeMap::new(),
            trusted_git: BTreeSet::new(),
            same_version: BTreeSet::new(),
        };
        scratch_npm(&source, &plan).unwrap();
        assert_eq!(std::fs::metadata(&top).unwrap().ino(), top_ino, "the live entry was replaced");
        assert_eq!(std::fs::read_link(&link).unwrap(), target, "the live entry lost its dependency link");
        assert!(data.join("packages/sources/crmlib/1.0.0").exists(), "the source link is made");
    }

    fn private_tree() -> tempfile::TempDir {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::set_permissions(dir.path(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::create_dir_all(dir.path().join("app")).unwrap();
        dir
    }

    /// A chosen package that the lock rows lack is an error: the scratch step never skips it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_root_with_no_lock_row_is_an_error() {
        let dir = private_tree();
        let limits = UnpackLimits { max_bytes: 1 << 20, max_entries: 100 };
        let source = NpmSource::with_registry(&dir.path().join("data"), &dir.path().join("app"), Arc::new(Nowhere), limits).unwrap();
        let chosen = Chosen {
            package: PackageName::parse("crmlib").unwrap(),
            npm: NpmName::parse("crm-lib").unwrap(),
            version: PackageVersion::parse("1.0.0").unwrap(),
            manifest: manifest(),
            reason: ChosenReason::Asked,
        };
        let plan = NpmPlan {
            chosen: vec![chosen],
            rust: Vec::new(),
            rows: Vec::new(),
            locked: Vec::new(),
            json: Value::Null,
            warnings: Vec::new(),
            git_sources: BTreeMap::new(),
            trusted_git: BTreeSet::new(),
            same_version: BTreeSet::new(),
        };
        let error = scratch_npm(&source, &plan).unwrap_err();
        assert!(format!("{error:#}").contains("no lock row for crm-lib@1.0.0"), "{error:#}");
    }

    fn installed_row(origin: Origin) -> PackageRow {
        PackageRow {
            name: "crm".to_string(),
            kind: "js".to_string(),
            origin: origin.as_str().to_string(),
            version: "1.0.0".to_string(),
            source: json!({ "npm": "@acme/crm", "integrity": null }).to_string(),
            manifest: "{}".to_string(),
            schema: None,
            grants: "{}".to_string(),
            installed_at: 0,
            updated_at: 0,
        }
    }

    fn install_of(text: &str) -> OpRequest {
        OpRequest {
            kind: OpKind::Install,
            specs: vec![Spec::parse(OpKind::Install, text).unwrap()],
            dry_run: false,
            allow_data_loss: false,
            files_gone: false,
            skip_memory_check: false,
            keep_prebuilt_native: false,
            new_store_binary: false,
            grants: Vec::new(),
            grant_all: false,
            keep_range: false,
            expect_from: BTreeMap::new(),
            actor: super::super::request::Actor::Cli,
        }
    }

    /// [`classify`] of a request with no git spec and an empty lock.
    fn classify_npm(request: &OpRequest, installed: &[PackageRow]) -> Result<Work, PlanRefusal> {
        classify(request, installed, &[], &mut |_, _| Err(refusal("git_fetch_failed", "this test reads no git spec")))
    }

    /// With `keep_range`, a row with no stored range refuses: the text `=<version>` of the request would take its place,
    /// and would pin the package.
    #[test]
    fn keep_range_with_no_stored_range_is_refused() {
        let spec = Spec::parse(OpKind::Upgrade, "crm@=1.1.0").unwrap();
        let request = OpRequest { kind: OpKind::Upgrade, specs: vec![spec], keep_range: true, ..install_of("@acme/crm") };
        let refused = classify_npm(&request, &[installed_row(Origin::Operator)]).map(|work| work.kept_ranges);
        assert_eq!(refused.map_err(|error| error.code), Err("npm_range_missing"));
    }

    /// `package_installed` tells what changes the package: an operator package is upgraded or downgraded; a package of the
    /// app changes with `ferrobase.packages` of its `package.json` (an upgrade of it is `package_origin_app`).
    #[test]
    fn package_installed_names_the_way_to_change_the_package() {
        let Err(operator) = classify_npm(&install_of("@acme/crm"), &[installed_row(Origin::Operator)]) else { panic!("refused") };
        assert_eq!(operator.code, "package_installed");
        assert!(operator.details[0].contains("upgrade or downgrade it"), "{:?}", operator.details);
        let Err(app) = classify_npm(&install_of("@acme/crm"), &[installed_row(Origin::App)]) else { panic!("refused") };
        assert_eq!(app.code, "package_installed");
        let text = &app.details[0];
        assert!(text.contains("ferrobase.packages") && text.contains("package.json"), "{text}");
        assert!(!text.contains("upgrade") && !text.contains("downgrade"), "{text}");
    }

    fn git_source(committish: Option<&str>, path: Option<&str>) -> GitSource {
        GitSource {
            spec: "github:acme/crm".to_string(),
            committish: committish.map(str::to_string),
            path: path.map(str::to_string),
            sha: "1".repeat(40),
            integrity: String::new(),
            trusted: true,
        }
    }

    /// `(spec text, stored ref)` of [`move_spec`], or the refusal code.
    fn moved(source: &GitSource, kind: OpKind, asked: Option<&str>, keep_range: bool) -> Result<(String, StoredRef), &'static str> {
        move_spec("crm", source, kind, asked, keep_range)
            .map(|(spec, stored)| (spec.text().to_string(), stored))
            .map_err(|error| error.code)
    }

    /// U1, U2: the committish that a move fetches and the `ref` that it stores.
    #[test]
    fn a_git_move_fetches_and_stores_its_committish() {
        let text = |value: &str| StoredRef::Text(Some(value.to_string()));
        let main = git_source(Some("main"), None);
        assert_eq!(moved(&main, OpKind::Upgrade, None, false), Ok(("github:acme/crm#main".to_string(), text("main"))));
        assert_eq!(moved(&main, OpKind::Upgrade, Some("v2"), false), Ok(("github:acme/crm#v2".to_string(), text("v2"))));
        // With keep_range the text is a range, and the stored committish stays.
        assert_eq!(moved(&main, OpKind::Upgrade, Some("^1.2"), true), Ok(("github:acme/crm#semver:^1.2".to_string(), text("main"))));
        let default = git_source(None, None);
        assert_eq!(moved(&default, OpKind::Upgrade, None, false), Ok(("github:acme/crm".to_string(), StoredRef::Text(None))));
        // A committish with no path: keeps the stored subdirectory.
        let mono = git_source(Some("mono"), Some("packages/crm"));
        assert_eq!(moved(&mono, OpKind::Upgrade, Some("v2"), false), Ok(("github:acme/crm#v2::path:packages/crm".to_string(), text("v2"))));

        let sha = "2".repeat(40);
        assert_eq!(moved(&main, OpKind::Downgrade, Some(&sha), false), Ok((format!("github:acme/crm#{sha}"), StoredRef::Sha)));
        assert_eq!(moved(&main, OpKind::Downgrade, Some("v1"), false), Ok(("github:acme/crm#v1".to_string(), StoredRef::Sha)));
        // A downgrade with keep_range still names a commit or a tag, and keeps the stored committish.
        assert_eq!(moved(&main, OpKind::Downgrade, Some("v1"), true), Ok(("github:acme/crm#v1".to_string(), text("main"))));
        for asked in [None, Some("semver:^1"), Some("path:packages/crm")] {
            assert_eq!(moved(&main, OpKind::Downgrade, asked, false).map(|_| ()), Err("git_spec"), "{asked:?}");
        }
        let pinned = git_source(Some(&sha), None);
        assert_eq!(moved(&pinned, OpKind::Upgrade, None, false).map(|_| ()), Err("not_an_upgrade"));
        assert_eq!(moved(&pinned, OpKind::Upgrade, Some("main"), false), Ok(("github:acme/crm#main".to_string(), text("main"))));
    }

    /// A registry with one package, `@acme/crm@1.0.0`, whose tarball is `bytes`.
    struct OneCrm {
        packument: Vec<u8>,
        bytes: Vec<u8>,
    }

    impl Registry for OneCrm {
        fn packument<'a>(&'a self, _: &'a NpmName) -> BoxFuture<'a, Result<Vec<u8>, FetchError>> {
            Box::pin(async { Ok(self.packument.clone()) })
        }

        fn tarball<'a>(&'a self, _: &'a NpmName, _: &'a str) -> BoxFuture<'a, Result<Vec<u8>, FetchError>> {
            Box::pin(async { Ok(self.bytes.clone()) })
        }
    }

    /// A forge that records the trust of each fetch and serves it as a trusted one. An untrusted fetch reaches only a
    /// public host, and a fake is on the loopback: with this forge a test can do an untrusted install.
    struct Recording {
        inner: HttpForge,
        asked: Arc<Mutex<Vec<Trust>>>,
    }

    impl Forge for Recording {
        fn refs<'a>(&'a self, repo: &'a GitRepo, trust: Trust) -> BoxFuture<'a, Result<Advertisement, FetchError>> {
            self.asked.lock().unwrap().push(trust);
            self.inner.refs(repo, Trust::Trusted)
        }

        fn archive<'a>(&'a self, repo: &'a GitRepo, sha: &'a Sha40, trust: Trust) -> BoxFuture<'a, Result<Vec<u8>, FetchError>> {
            self.asked.lock().unwrap().push(trust);
            self.inner.archive(repo, sha, Trust::Trusted)
        }
    }

    const CALENDAR_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn package_manifest(name: &str, fields: &str) -> Vec<u8> {
        format!(
            "import {{ defineManifest }} from '@ferrobase/client/manifest'\n\nexport default defineManifest({{ name: '{name}', version: '1.0.0', description: 'Test package {name}', {fields} }})\n"
        )
        .into_bytes()
    }

    /// R6, D7: a git root that the `peerSources` of a registry package installs is recorded as not trusted, and each later
    /// fetch of it is untrusted: the apply fetch, a later solve. Below a package that the operator gave, the same root is
    /// recorded as trusted.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_git_peer_of_a_registry_package_stays_untrusted() {
        let calendar = FakeRepo {
            parts: vec!["acme".to_owned(), "calendar".to_owned()],
            refs: vec![("refs/heads/main".to_owned(), CALENDAR_SHA.to_owned())],
            peeled: Vec::new(),
            head: Some("refs/heads/main".to_owned()),
            commits: vec![FakeCommit {
                sha: CALENDAR_SHA.to_owned(),
                files: vec![
                    ("package.json".to_owned(), br#"{"name":"@acme/calendar","version":"1.0.0"}"#.to_vec()),
                    ("manifest.ts".to_owned(), package_manifest("calendar", "peerVersions: { ferrobase: '*' }")),
                ],
                comment: FakeComment::Sha,
            }],
        };
        let fake = FakeForge::start(FakeKind::Gitea, vec![calendar]).await;
        let spec = format!("git+http://{}/acme/calendar", fake.host_item());
        let fields = format!("peerVersions: {{ ferrobase: '*', calendar: '^1' }}, peerSources: {{ calendar: '{spec}' }}");
        let bytes = tgz(&[
            ("package.json".to_owned(), br#"{"name":"@acme/crm","version":"1.0.0"}"#.to_vec()),
            ("manifest.ts".to_owned(), package_manifest("crm", &fields)),
        ]);
        let packument = serde_json::json!({ "name": "@acme/crm", "dist-tags": { "latest": "1.0.0" }, "versions": { "1.0.0": {
            "name": "@acme/crm", "version": "1.0.0",
            "dist": { "tarball": "http://r.test/crm.tgz", "integrity": Integrity::of_bytes(&bytes).to_sri() },
        } } });
        let registry = Arc::new(OneCrm { packument: packument.to_string().into_bytes(), bytes });
        let asked = Arc::new(Mutex::new(Vec::new()));
        let limits = UnpackLimits { max_bytes: 1 << 20, max_entries: 100 };
        let settings = GitSettings::new(limits.max_bytes).with_host(&fake.host_item(), fake.kind().setting()).unwrap();
        let source_of = |dir: &Path| {
            let forge = HttpForge::new(settings.clone(), Arc::new(tokio::sync::Semaphore::new(2))).unwrap();
            let forge = Arc::new(Recording { inner: forge, asked: asked.clone() });
            NpmSource::with_sources(&dir.join("data"), &dir.join("app"), registry.clone(), forge, settings.clone(), limits).unwrap()
        };

        let dir = private_tree();
        let source = source_of(dir.path());
        let planner = source.clone();
        let request = install_of("@acme/crm");
        let plan = tokio::time::timeout(HANG_GUARD, plan_npm(&planner, &request, &[], &RustPackages::default(), &OtherChanges::default()))
            .await
            .expect("the plan did not end")
            .expect("the plan")
            .expect("npm work");
        let stored: Value = ferrobase_json::from_str(&plan.source_json("calendar").unwrap()).unwrap();
        assert_eq!(stored["trusted"], json!(false), "{stored}");
        assert_eq!(*asked.lock().unwrap(), vec![Trust::Untrusted; 2], "the refs and the archive of the plan");

        // The apply fetch of a store that lost the tree.
        ferrobase_packages::npm::store::make_writable_for_tests(&dir.path().join("data")).unwrap();
        std::fs::remove_dir_all(dir.path().join("data/packages/store")).unwrap();
        std::fs::create_dir_all(dir.path().join("data/packages/store")).unwrap();
        Store::open(&dir.path().join("data")).unwrap();
        asked.lock().unwrap().clear();
        tokio::time::timeout(HANG_GUARD, fetch_npm(&source, &plan)).await.expect("the fetch did not end").expect("the fetch");
        assert_eq!(*asked.lock().unwrap(), vec![Trust::Untrusted]);

        // The installed row is no trusted dependant of its own `peerSources`.
        let mut row = installed_row(Origin::Operator);
        (row.name, row.source) = ("calendar".to_owned(), stored.to_string());
        let trusted = git_trusted(&source, &[row], &OtherChanges::default(), &BTreeMap::new()).unwrap();
        assert!(trusted.is_empty(), "{trusted:?}");

        // A package of the operator names the same root: it is trusted.
        let dir = private_tree();
        let source = source_of(dir.path());
        let mut agenda = plan.chosen.iter().find(|each| each.package.as_str() == "crm").unwrap().manifest.clone();
        agenda.name = "agenda".to_owned();
        let other = OtherChanges { manifests: vec![agenda], uninstalled: Vec::new() };
        let request = OpRequest { specs: Vec::new(), ..install_of("@acme/crm") };
        asked.lock().unwrap().clear();
        let plan = tokio::time::timeout(HANG_GUARD, plan_npm(&source, &request, &[], &RustPackages::default(), &other))
            .await
            .expect("the plan did not end")
            .expect("the plan")
            .expect("npm work");
        let stored: Value = ferrobase_json::from_str(&plan.source_json("calendar").unwrap()).unwrap();
        assert_eq!(stored["trusted"], json!(true), "{stored}");
        assert_eq!(*asked.lock().unwrap(), vec![Trust::Trusted; 2]);
    }

    /// A database with no `_package_lock` table yet: the trim still removes the store entries that the operation fetched.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_trim_works_with_no_lock_table() {
        let dir = private_tree();
        let (data, app) = (dir.path().join("data"), dir.path().join("app"));
        std::fs::create_dir_all(data.join("db")).unwrap();
        ferrobase_data::connection::open(data.join("db/data.sqlite")).unwrap().execute_batch("CREATE TABLE other (x INTEGER)").unwrap();
        let limits = UnpackLimits { max_bytes: 1 << 20, max_entries: 100 };
        let store = Store::open(&data).unwrap();
        let bytes = tgz(&[(String::from("package.json"), br#"{"name":"x","version":"1.0.0"}"#.to_vec())]);
        let integrity = Integrity::of_bytes(&bytes);
        store.put(&integrity, &bytes, &limits).unwrap();
        assert!(store.contains(&integrity));
        trim_npm(&data, &app).unwrap();
        assert!(!store.contains(&integrity), "the fetched entry is removed");
    }
}
