//! The set check (spec 9.3) and the dependency order (ruling 11 of plan 4a-1).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ferrobase_data::PackageName;
/// The peers of a package, as `ferrobase_data` defines them (4a-2 imports them from here or from there).
pub use ferrobase_data::Peers;

use crate::manifest::CompiledManifest;
use crate::version::{PackageVersion, VersionRange};

/// One failure of the set check (spec 9.3). The set check gives each one, not only the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetFailure {
    /// `package_name_taken`, `peer_missing`, `peer_conflict` or `dependency_cycle`.
    pub code: &'static str,
    /// The package whose manifest has the failure (for a cycle: the first name of the cycle).
    pub package: String,
    /// The text for the operator: it names the peer, the range and the version, or the members of the cycle.
    pub message: String,
}

/// Every failure of one set check. A caller that gets it in an `anyhow` error can downcast to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetCheckFailed(pub Vec<SetFailure>);

impl fmt::Display for SetCheckFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, failure) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{} ({}): {}", failure.code, failure.package, failure.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for SetCheckFailed {}

/// The order of `edges` (each package to the packages that it needs first): the smallest topological order by name
/// (ruling 11 of plan 4a-1). An edge to a name that is not a key is ignored.
///
/// # Errors
/// The members of one cycle, in their order on the cycle, starting with the smallest name.
pub fn dependency_order(edges: &BTreeMap<PackageName, BTreeSet<PackageName>>) -> Result<Vec<PackageName>, Vec<PackageName>> {
    let mut waiting: BTreeMap<&PackageName, usize> = BTreeMap::new();
    let mut dependants: BTreeMap<&PackageName, Vec<&PackageName>> = BTreeMap::new();
    for (name, peers) in edges {
        let known: Vec<&PackageName> = peers.iter().filter(|peer| edges.contains_key(*peer)).collect();
        waiting.insert(name, known.len());
        for peer in known {
            dependants.entry(peer).or_default().push(name);
        }
    }
    let mut ready: BTreeSet<&PackageName> = waiting.iter().filter(|(_, count)| **count == 0).map(|(n, _)| *n).collect();
    let mut order = Vec::with_capacity(edges.len());
    while let Some(name) = ready.pop_first() {
        order.push(name.clone());
        for dependant in dependants.get(name).into_iter().flatten() {
            if let Some(count) = waiting.get_mut(dependant) {
                *count -= 1;
                if *count == 0 {
                    ready.insert(dependant);
                }
            }
        }
    }
    if order.len() == edges.len() {
        return Ok(order);
    }
    let placed: BTreeSet<&PackageName> = order.iter().collect();
    let left: BTreeSet<&PackageName> = edges.keys().filter(|name| !placed.contains(name)).collect();
    Err(left.first().map_or_else(Vec::new, |start| cycle_from(edges, &left, start)))
}

/// Every cycle of `edges`: one for each strongly connected component that has more than one node or a node that needs
/// itself, in the order of its smallest name. Each cycle is in the form that `dependency_order` gives.
#[must_use]
pub fn dependency_cycles(edges: &BTreeMap<PackageName, BTreeSet<PackageName>>) -> Vec<Vec<PackageName>> {
    let reach: BTreeMap<&PackageName, BTreeSet<&PackageName>> = edges.keys().map(|name| (name, reachable(edges, name))).collect();
    let mut seen: BTreeSet<&PackageName> = BTreeSet::new();
    let mut cycles = Vec::new();
    for (name, forward) in &reach {
        if seen.contains(name) || !forward.contains(name) {
            continue;
        }
        let component: BTreeSet<&PackageName> =
            forward.iter().copied().filter(|other| reach.get(other).is_some_and(|back| back.contains(name))).collect();
        seen.extend(component.iter().copied());
        cycles.push(cycle_from(edges, &component, name));
    }
    cycles
}

/// The names that `from` reaches by one or more edges.
fn reachable<'a>(edges: &'a BTreeMap<PackageName, BTreeSet<PackageName>>, from: &'a PackageName) -> BTreeSet<&'a PackageName> {
    let mut found = BTreeSet::new();
    let mut stack = vec![from];
    while let Some(current) = stack.pop() {
        for peer in edges.get(current).into_iter().flatten() {
            if edges.contains_key(peer) && found.insert(peer) {
                stack.push(peer);
            }
        }
    }
    found
}

/// The cycle that `start` reaches inside `allowed`: step to the smallest peer in `allowed` until a name repeats; the
/// cycle is the path from the first repeat, rotated to its smallest name. Each name of `allowed` has a peer in it; when
/// one has none (it cannot happen) `allowed` is the answer.
fn cycle_from(
    edges: &BTreeMap<PackageName, BTreeSet<PackageName>>,
    allowed: &BTreeSet<&PackageName>,
    start: &PackageName,
) -> Vec<PackageName> {
    let mut path: Vec<&PackageName> = Vec::new();
    let mut current = start;
    loop {
        if let Some(index) = path.iter().position(|name| *name == current) {
            let mut cycle: Vec<PackageName> = path[index..].iter().map(|name| (*name).clone()).collect();
            let smallest = cycle.iter().enumerate().min_by(|a, b| a.1.cmp(b.1)).map_or(0, |(i, _)| i);
            cycle.rotate_left(smallest);
            return cycle;
        }
        path.push(current);
        let next = edges.get(current).and_then(|peers| peers.iter().find(|peer| allowed.contains(peer)));
        match next {
            Some(next) => current = next,
            None => return allowed.iter().map(|name| (*name).clone()).collect(),
        }
    }
}

/// Checks the set `manifests` against itself and against the binary's version `binary`, and gives its dependency order
/// (an edge to each installed peer, required or optional).
///
/// # Errors
/// Every failure, in the order: names taken, then for each package in name order its `ferrobase` range, its peers in
/// name order, then each cycle. A name that two manifests have is `package_name_taken` only: neither manifest is
/// checked, and no peer is checked against it, so that the failures do not depend on the order of `manifests`.
pub fn check_set(manifests: &[CompiledManifest], binary: &PackageVersion) -> Result<Vec<PackageName>, SetCheckFailed> {
    let mut failures = Vec::new();
    let mut by_name: BTreeMap<&str, &CompiledManifest> = BTreeMap::new();
    let mut taken: BTreeSet<&str> = BTreeSet::new();
    for manifest in manifests {
        if by_name.insert(manifest.name.as_str(), manifest).is_some() {
            taken.insert(manifest.name.as_str());
        }
    }
    by_name.retain(|name, _| !taken.contains(name));
    for name in &taken {
        failures.push(SetFailure {
            code: "package_name_taken",
            package: (*name).to_owned(),
            message: format!("more than one package has the name {name}"),
        });
    }
    let mut edges: BTreeMap<PackageName, BTreeSet<PackageName>> = BTreeMap::new();
    for (name, manifest) in &by_name {
        check_manifest(name, manifest, &by_name, &taken, binary, &mut failures, &mut edges);
    }
    match dependency_order(&edges) {
        Ok(order) if failures.is_empty() => Ok(order),
        Ok(_) => Err(SetCheckFailed(failures)),
        Err(_) => {
            for cycle in dependency_cycles(&edges) {
                let mut path: Vec<&str> = cycle.iter().map(PackageName::as_str).collect();
                let first = path.first().copied().unwrap_or_default();
                path.push(first);
                failures.push(SetFailure {
                    code: "dependency_cycle",
                    package: first.to_owned(),
                    message: format!("the peers of the set make a cycle: {}", path.join(" -> ")),
                });
            }
            Err(SetCheckFailed(failures))
        }
    }
}

/// The failures of one manifest and its edges.
fn check_manifest(
    name: &str,
    manifest: &CompiledManifest,
    by_name: &BTreeMap<&str, &CompiledManifest>,
    taken: &BTreeSet<&str>,
    binary: &PackageVersion,
    failures: &mut Vec<SetFailure>,
    edges: &mut BTreeMap<PackageName, BTreeSet<PackageName>>,
) {
    let conflict = |message: String| SetFailure { code: "peer_conflict", package: name.to_owned(), message };
    let Ok(package) = PackageName::parse(name) else {
        failures.push(conflict(format!("the package name {name} is not valid")));
        return;
    };
    if let Some(range_text) = manifest.peer_versions.get("ferrobase") {
        match VersionRange::parse(range_text) {
            Ok(range) if range.satisfies(binary) => {}
            Ok(_) => failures.push(conflict(format!("{name} needs ferrobase {range_text}; this binary is {binary}"))),
            Err(error) => failures.push(conflict(format!("{name} needs ferrobase {range_text}; {error}"))),
        }
    }
    let mut peers = BTreeSet::new();
    for (peer, range_text) in manifest.peer_versions.iter().filter(|(peer, _)| *peer != "ferrobase") {
        let range = match VersionRange::parse(range_text) {
            Ok(range) => range,
            Err(error) => {
                failures.push(conflict(format!("{name} needs {peer} {range_text}; {error}")));
                continue;
            }
        };
        if taken.contains(peer.as_str()) {
            continue;
        }
        let optional = manifest.optional_peers.contains(peer);
        let Some(installed) = by_name.get(peer.as_str()) else {
            if !optional {
                failures.push(SetFailure {
                    code: "peer_missing",
                    package: name.to_owned(),
                    message: format!("{name} needs {peer} {range_text}; {peer} is not installed"),
                });
            }
            continue;
        };
        match PackageVersion::parse(&installed.version) {
            Ok(version) if range.satisfies(&version) => {}
            Ok(_) => failures.push(conflict(format!("{name} needs {peer} {range_text}; the installed version is {}", installed.version))),
            Err(error) => failures.push(conflict(format!("{name} needs {peer} {range_text}; {error}"))),
        }
        if let Ok(peer_name) = PackageName::parse(peer) {
            peers.insert(peer_name);
        }
    }
    edges.insert(package, peers);
}
