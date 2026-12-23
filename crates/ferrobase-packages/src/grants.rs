//! The grant lines of a plan (plan 4f, task 4; rulings 3, 11 and 12). The planner never refuses for a missing grant;
//! the binary reads the `missing` lines.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::grants::{Capability, Grants, UrlHost};

use crate::manifest::{CompiledManifest, PackageKind};
use crate::plan::{Change, Installed, PlanInput, PlanRefusal};

/// What a manifest asks (its `capabilities`, ruling 2).
#[must_use]
pub fn asked_of(manifest: &CompiledManifest) -> Grants {
    Grants {
        fetch: manifest.capabilities.fetch.clone(),
        sql: manifest.capabilities.sql,
        listen: manifest.capabilities.listen.clone(),
        sessions: manifest.capabilities.sessions.clone(),
    }
}

/// One `--grant <package>:<capability>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantSpec {
    /// The package name.
    pub package: String,
    /// The capability.
    pub capability: Capability,
}

impl GrantSpec {
    /// Reads `<name>:<fetch|sql|listen|sessions>`.
    ///
    /// # Errors
    /// `invalid_grant` for another text.
    pub fn parse(text: &str) -> Result<GrantSpec, PlanRefusal> {
        let invalid =
            || PlanRefusal { code: "invalid_grant", details: vec![format!("\"{text}\" is not <name>:<fetch|sql|listen|sessions>")] };
        let (package, capability) = text.split_once(':').ok_or_else(invalid)?;
        let capability = Capability::parse(capability).ok_or_else(invalid)?;
        ferrobase_data::PackageName::parse(package).map_err(|_| invalid())?;
        Ok(GrantSpec { package: package.to_owned(), capability })
    }
}

/// The state of one plan line (ruling 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantState {
    /// A package of the app: it gets what it asks.
    App,
    /// A Rust package: it gets what it asks.
    Binary,
    /// The stored grant covers the ask.
    Kept,
    /// The command gives it.
    Given,
    /// An operator package asks for it and nothing gives it.
    Missing,
}

/// One line of `plan.grants`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct GrantLine {
    /// The package name.
    pub package: String,
    /// `fetch`, `sql`, `listen` or `sessions`.
    pub capability: &'static str,
    /// The asked value: a list, `true` for `sql`, or the object of `sessions`.
    pub asked: serde_json::Value,
    /// What happens to it.
    pub state: GrantState,
}

/// The grants that the command gives.
#[derive(Debug, Clone, Copy, Default)]
pub struct GrantInput<'a> {
    /// Each `--grant`.
    pub given: &'a [GrantSpec],
    /// `--grant-all`.
    pub all: bool,
}

/// The lines and the stored values that a plan has.
pub(crate) struct Lines {
    pub lines: Vec<GrantLine>,
    pub new_grants: BTreeMap<String, Grants>,
}

/// The manifest of a change that gives a package to the new set.
fn new_manifest(change: &Change) -> Option<&CompiledManifest> {
    match change {
        Change::Install(manifest, _) | Change::Upgrade(manifest, _) | Change::Downgrade(manifest, _) => Some(manifest),
        Change::Uninstall(_) => None,
    }
}

/// True when `pattern` is `*`, a host or `*.host` in the form that `host_matches` compares: a pattern in another form
/// (upper case, a trailing dot, a port, a path) would be stored and never match.
fn is_normal_pattern(pattern: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let host = pattern.strip_prefix("*.").unwrap_or(pattern);
    // An IP literal matches only itself or `*`, so `*.` before one never matches.
    if host != pattern && (host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok()) {
        return false;
    }
    let plain = host.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.'));
    (plain || host.starts_with('[')) && UrlHost::parse(host).is_some_and(|parsed| parsed.as_str() == host)
}

/// The manifests of the changes are checked again here: the plan also reads stored manifests, and the ask is stored as a
/// grant.
fn check_patterns(input: &PlanInput<'_>) -> Result<(), PlanRefusal> {
    let details: Vec<String> = input
        .changes
        .iter()
        .filter_map(new_manifest)
        .flat_map(|manifest| {
            manifest.capabilities.fetch.iter().filter(|pattern| !is_normal_pattern(pattern)).map(|pattern| {
                let shown: String = pattern.chars().take(64).collect();
                format!("{}: the fetch pattern \"{shown}\" is not *, a lower-case host or *.host", manifest.name)
            })
        })
        .collect();
    if details.is_empty() { Ok(()) } else { Err(PlanRefusal { code: "manifest_capability", details }) }
}

fn state_of(
    input: &PlanInput<'_>,
    manifest: &CompiledManifest,
    stored: Option<&Installed>,
    asked: &Grants,
    capability: Capability,
) -> GrantState {
    if manifest.kind == PackageKind::Rust {
        return GrantState::Binary;
    }
    if !input.operator {
        return GrantState::App;
    }
    let name = manifest.name.as_str();
    let named = input.grants.given.iter().any(|spec| spec.package == name && spec.capability == capability);
    if named || input.grants.all {
        return GrantState::Given;
    }
    let ask = Grants::default().with_from(asked, capability);
    match stored {
        Some(row) if row.grants.covers(&ask).is_empty() => GrantState::Kept,
        _ => GrantState::Missing,
    }
}

/// The lines, in the order of `order`, and the stored value of each changed package.
///
/// # Errors
/// `manifest_capability` for a fetch pattern in a form that cannot match, then `grant_not_asked`.
pub(crate) fn lines_of(input: &PlanInput<'_>, order: &[String]) -> Result<Lines, PlanRefusal> {
    check_patterns(input)?;
    let mut lines = Vec::new();
    let mut new_grants = BTreeMap::new();
    let mut operator_asks = BTreeSet::new();
    let manifests: BTreeMap<&str, &CompiledManifest> =
        input.changes.iter().filter_map(new_manifest).map(|manifest| (manifest.name.as_str(), manifest)).collect();
    let installed: BTreeMap<&str, &Installed> = input.installed.iter().map(|row| (row.name.as_str(), row)).collect();
    for name in order {
        let Some(manifest) = manifests.get(name.as_str()).copied() else { continue };
        let stored = installed.get(name.as_str()).copied();
        let asked = asked_of(manifest);
        let mut value = Grants::default();
        for capability in Capability::ALL.into_iter().filter(|capability| asked.asks(*capability)) {
            let state = state_of(input, manifest, stored, &asked, capability);
            if state != GrantState::Missing {
                value = value.with_from(&asked, capability);
            }
            if matches!(state, GrantState::Kept | GrantState::Given | GrantState::Missing) {
                operator_asks.insert((name.clone(), capability));
            }
            lines.push(GrantLine { package: name.clone(), capability: capability.name(), asked: asked.value_of(capability), state });
        }
        new_grants.insert(name.clone(), value);
    }
    let not_asked: Vec<String> = input
        .grants
        .given
        .iter()
        .filter(|spec| !operator_asks.contains(&(spec.package.clone(), spec.capability)))
        .map(|spec| format!("{}:{}", spec.package, spec.capability.name()))
        .collect();
    if not_asked.is_empty() { Ok(Lines { lines, new_grants }) } else { Err(PlanRefusal { code: "grant_not_asked", details: not_asked }) }
}
