//! The plan of an operation (plan 4c, task 7): the pure part. It checks the asked changes against the installed
//! packages and the binary, and gives the order of the new set. The binary adds the facts of the database.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::PackageName;
use ferrobase_data::grants::Grants;

use crate::grants::{GrantInput, GrantLine, GrantState};
use crate::manifest::{CompiledManifest, PackageKind};
use crate::set::{SetCheckFailed, check_set};
use crate::version::PackageVersion;

/// One installed package as `_packages` records it.
#[derive(Debug, Clone)]
pub struct Installed {
    /// The package name.
    pub name: PackageName,
    /// `js` or `rust`.
    pub kind: String,
    /// `app` (the base set) or `operator`.
    pub origin: String,
    /// The installed version text.
    pub version: String,
    /// The stored manifest.
    pub manifest: CompiledManifest,
    /// The stored grants of the row.
    pub grants: Grants,
}

/// One asked change.
#[derive(Debug, Clone)]
pub enum Change {
    /// A new package, with the JSON of its source.
    Install(CompiledManifest, String),
    /// A higher version of an installed package.
    Upgrade(CompiledManifest, String),
    /// A lower version of an installed package.
    Downgrade(CompiledManifest, String),
    /// The removal of an installed package.
    Uninstall(PackageName),
}

/// The kind of an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// An operator install.
    Install,
    /// An operator upgrade.
    Upgrade,
    /// An operator downgrade.
    Downgrade,
    /// An operator uninstall.
    Uninstall,
    /// The change of the base set at a start or a `SIGHUP`.
    BaseSet,
}

/// The inputs of a plan (pure: no I/O).
pub struct PlanInput<'a> {
    /// The kind of the operation.
    pub kind: ChangeKind,
    /// The packages that are installed now.
    pub installed: &'a [Installed],
    /// The asked changes.
    pub changes: &'a [Change],
    /// The version of the binary.
    pub binary: &'a PackageVersion,
    /// True for an operator command: it cannot change a package of origin `app`, or a Rust version.
    pub operator: bool,
    /// The grants that the command gives.
    pub grants: GrantInput<'a>,
    /// The packages whose upgrade may keep the installed version: a package from git that moves to another commit of
    /// the same version (U1, `sameVersion`).
    pub same_version: &'a BTreeSet<String>,
}

/// A refusal of the plan: the code and each failure.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PlanRefusal {
    /// The code of the first failure.
    pub code: &'static str,
    /// One text for each failure.
    pub details: Vec<String>,
}

/// The plan before the database facts (migrations, owned rows, losses) are added by the binary.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// The kind of the operation.
    pub kind: ChangeKind,
    /// One JSON object for each change.
    pub changes: Vec<serde_json::Value>,
    /// The dependency order of the new set.
    pub order: Vec<String>,
    /// The `(package, file)` pairs to run up; the binary fills them.
    pub up: Vec<(String, String)>,
    /// The `(package, file)` pairs to run down; the binary fills them.
    pub down: Vec<(String, String)>,
    /// What each uninstall removes; the binary fills it.
    pub removes: Vec<serde_json::Value>,
    /// The data that a down loses; the binary fills it.
    pub data_loss: Vec<serde_json::Value>,
    /// The memory need and the free memory; the binary fills it.
    pub memory: Option<serde_json::Value>,
    /// The warnings.
    pub warnings: Vec<String>,
    /// One line for each capability that each changed package asks, in the order of `order`.
    pub grants: Vec<GrantLine>,
    /// The npm part of the plan (ruling 22 of plan 4g): `null` with no npm work. The binary sets it; no `resolved` URL is
    /// in it.
    pub npm: Option<serde_json::Value>,
    /// The native check of a `serve` with `--native` (ruling 19 of plan 4e); the binary fills it. `None` (`null`) when
    /// the check is skipped (no `--native`, or no server).
    pub native_modules: Option<NativeModules>,
    /// The stored grants of each changed package that is not uninstalled, after the operation.
    #[serde(skip)]
    pub new_grants: BTreeMap<String, Grants>,
}

/// The native modules of the new set and the modules that each active update line lacks (ruling 19 of plan 4e).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NativeModules {
    /// The native modules that the packages of the new set need, sorted.
    pub new: Vec<String>,
    /// One entry for each active line of the channel, for each platform of `--native`.
    pub lines: Vec<NativeLine>,
}

/// One active update line and the native modules of the new set that its current release does not have.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NativeLine {
    /// The platform: `ios` or `android`.
    pub platform: String,
    /// The fingerprint of the binaries of the line.
    pub fingerprint: String,
    /// The modules of the new set that the binaries of the line do not have, sorted: none for a line of the app's own
    /// fingerprint (ruling 19a of plan 4e), else the modules that its current release does not have
    /// ([`crate::native::added_native_modules`]).
    pub added: Vec<String>,
}

impl NativeModules {
    /// The lines whose binaries lack a module of the new set.
    #[must_use]
    pub fn changed_lines(&self) -> Vec<&NativeLine> {
        self.lines.iter().filter(|line| !line.added.is_empty()).collect()
    }
}

impl Plan {
    /// One line `<package>:<capability> (<asked>)` for each `missing` line, in plan order: the details of `grant_missing`.
    #[must_use]
    pub fn missing_grants(&self) -> Vec<String> {
        self.grants
            .iter()
            .filter(|line| line.state == GrantState::Missing)
            .map(|line| format!("{}:{} ({})", line.package, line.capability, asked_text(&line.asked)))
            .collect()
    }
}

/// The asked list joined with `, `, or `true` for `sql`.
fn asked_text(asked: &serde_json::Value) -> String {
    match asked {
        serde_json::Value::Array(items) => items.iter().filter_map(serde_json::Value::as_str).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

/// The package that a change names.
fn target(change: &Change) -> &str {
    match change {
        Change::Install(manifest, _) | Change::Upgrade(manifest, _) | Change::Downgrade(manifest, _) => manifest.name.as_str(),
        Change::Uninstall(name) => name.as_str(),
    }
}

fn refuse(code: &'static str, details: Vec<String>) -> Result<(), PlanRefusal> {
    if details.is_empty() { Ok(()) } else { Err(PlanRefusal { code, details }) }
}

/// Two changes of one package in one request cannot both hold: the request is refused as a whole.
fn check_twice(input: &PlanInput<'_>) -> Result<(), PlanRefusal> {
    let mut seen = std::collections::BTreeSet::new();
    let details = input
        .changes
        .iter()
        .map(target)
        .filter(|name| !seen.insert(*name))
        .map(|name| format!("{name} is changed more than once in this request"))
        .collect();
    refuse("package_twice", details)
}

/// The failures of each change against what is installed. The code is the one of the first failure, and `details` has
/// each failure of each code, as `code: text`. A text of a version that does not parse is `invalid_version`.
fn check_changes(input: &PlanInput<'_>) -> Result<(), PlanRefusal> {
    let mut failures: Vec<(&'static str, String)> = Vec::new();
    for change in input.changes {
        let name = target(change);
        let current = input.installed.iter().find(|item| item.name.as_str() == name);
        match (change, current) {
            (Change::Install(..), Some(_)) => failures.push(("package_installed", format!("{name} is installed"))),
            (Change::Install(..), None) => {}
            (_, None) => failures.push(("package_not_installed", format!("{name} is not installed"))),
            (change, Some(current)) => check_installed_change(input, change, current, &mut failures),
        }
    }
    let first = failures.first().map(|(code, _)| *code);
    match first {
        Some(code) => refuse(code, failures.into_iter().map(|(each, text)| format!("{each}: {text}")).collect()),
        None => Ok(()),
    }
}

fn check_installed_change(input: &PlanInput<'_>, change: &Change, current: &Installed, failures: &mut Vec<(&'static str, String)>) {
    let name = current.name.as_str();
    if input.operator && current.origin == "app" {
        failures.push(("package_origin_app", format!("{name} comes from the app; change it with a deploy")));
        return;
    }
    let (new, ordering) = match change {
        Change::Upgrade(manifest, _) => (Some(manifest), std::cmp::Ordering::Greater),
        Change::Downgrade(manifest, _) => (Some(manifest), std::cmp::Ordering::Less),
        Change::Install(..) | Change::Uninstall(_) => (None, std::cmp::Ordering::Equal),
    };
    let Some(new) = new else { return };
    if input.operator && (current.kind == "rust" || new.kind == PackageKind::Rust) {
        failures.push(("rust_version_fixed", format!("{name} is a Rust package; its version is the one of the binary")));
        return;
    }
    let (old_version, new_version) = match (PackageVersion::parse(&current.version), PackageVersion::parse(&new.version)) {
        (Ok(old), Ok(new)) => (old, new),
        (Err(error), _) | (_, Err(error)) => {
            failures.push(("invalid_version", format!("{name}: {error}")));
            return;
        }
    };
    let same_version_move = matches!(change, Change::Upgrade(..)) && new_version == old_version && input.same_version.contains(name);
    if new_version.cmp(&old_version) != ordering && !same_version_move {
        let (code, word) = if ordering == std::cmp::Ordering::Greater { ("not_an_upgrade", "above") } else { ("not_a_downgrade", "below") };
        failures.push((code, format!("{name} {new_version} is not {word} the installed {old_version}")));
    }
}

/// An uninstall is refused when a package that stays needs the package as a required peer.
fn check_required_by(input: &PlanInput<'_>, staying: &[&CompiledManifest]) -> Result<(), PlanRefusal> {
    let mut details = Vec::new();
    for change in input.changes {
        let Change::Uninstall(name) = change else { continue };
        for manifest in staying {
            if manifest.required_peers().contains(&name.as_str()) {
                details.push(format!("{} needs {name}", manifest.name));
            }
        }
    }
    refuse("package_required_by", details)
}

/// The manifests of the set after the changes: the installed ones, each replaced or removed by its change.
fn new_set<'a>(input: &'a PlanInput<'a>) -> Vec<&'a CompiledManifest> {
    let mut set: Vec<&CompiledManifest> = input
        .installed
        .iter()
        .filter(|item| !input.changes.iter().any(|change| target(change) == item.name.as_str()))
        .map(|item| &item.manifest)
        .collect();
    for change in input.changes {
        match change {
            Change::Install(manifest, _) | Change::Upgrade(manifest, _) | Change::Downgrade(manifest, _) => set.push(manifest),
            Change::Uninstall(_) => {}
        }
    }
    set
}

fn kind_text(kind: PackageKind) -> &'static str {
    match kind {
        PackageKind::Js => "js",
        PackageKind::Rust => "rust",
    }
}

/// The JSON of one change (ruling 24). A source text that is not JSON stays a string.
fn change_json(change: &Change, installed: &[Installed]) -> serde_json::Value {
    let from = installed.iter().find(|item| item.name.as_str() == target(change));
    let (kind, to, source) = match change {
        Change::Install(manifest, source) | Change::Upgrade(manifest, source) | Change::Downgrade(manifest, source) => (
            kind_text(manifest.kind).to_owned(),
            serde_json::Value::String(manifest.version.clone()),
            ferrobase_json::from_str(source).unwrap_or_else(|_| serde_json::Value::String(source.clone())),
        ),
        Change::Uninstall(_) => (from.map_or_else(String::new, |item| item.kind.clone()), serde_json::Value::Null, serde_json::Value::Null),
    };
    serde_json::json!({
        "package": target(change),
        "kind": kind,
        "from": from.map_or(serde_json::Value::Null, |item| serde_json::Value::String(item.version.clone())),
        "to": to,
        "source": source,
    })
}

/// The refusal of a failed set check. The set check never gives an empty list; if it did, the refusal says so in its
/// own code instead of naming a failure that did not happen.
fn set_refusal(failed: SetCheckFailed) -> PlanRefusal {
    let Some(first) = failed.0.first() else {
        return PlanRefusal { code: "plan_internal_error", details: vec!["the set check failed with no failure".to_owned()] };
    };
    PlanRefusal {
        code: first.code,
        details: failed.0.iter().map(|failure| format!("{} ({}): {}", failure.code, failure.package, failure.message)).collect(),
    }
}

/// Plans the changes of `input`.
///
/// # Errors
/// The refusal with its code and each failure: the checks of each change, then `package_required_by`, then the set
/// check (`peer_missing`, `peer_conflict`, `dependency_cycle`, ...), whose code is the one of its first failure.
pub fn plan(input: &PlanInput<'_>) -> Result<Plan, PlanRefusal> {
    check_twice(input)?;
    check_changes(input)?;
    let staying = new_set(input);
    check_required_by(input, &staying)?;
    let manifests: Vec<CompiledManifest> = staying.into_iter().cloned().collect();
    let order = check_set(&manifests, input.binary).map_err(set_refusal)?;
    let order: Vec<String> = order.iter().map(|name| name.as_str().to_owned()).collect();
    let grants = crate::grants::lines_of(input, &order)?;
    Ok(Plan {
        kind: input.kind,
        changes: input.changes.iter().map(|change| change_json(change, input.installed)).collect(),
        order,
        up: Vec::new(),
        down: Vec::new(),
        removes: Vec::new(),
        data_loss: Vec::new(),
        memory: None,
        warnings: Vec::new(),
        grants: grants.lines,
        npm: None,
        native_modules: None,
        new_grants: grants.new_grants,
    })
}
