//! The check of the paths that Rust packages claim (plan dav-1c, ruling 5; spec 8.5).
//!
//! The check is pure: it reads no pool and writes no log. The caller gives it the declared paths and the claims.

use ferrobase_packages::rust::is_top_level_path;
use ferrobase_packages::shared_path::{SharedPath, SharedPredicate};

use crate::dev::native::{is_bundle_path, is_refused_path};
use crate::http::CORE_PATH_PREFIXES;
use crate::rust_runtime::overlaps;

/// One accepted claim.
#[derive(Clone)]
pub struct Claim {
    /// The package that claimed the path.
    pub package: String,
    /// The path.
    pub path: String,
    /// Which requests to the path go to the package.
    pub predicate: SharedPredicate,
}

/// Why a claim is refused (ruling 7: the `reason` of `path_claim_refused`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimRefusal {
    /// The path is not a top-level path by the rule of a declared path.
    NotAPath,
    /// `dev` answers the path for the native client.
    NativePath,
    /// The path overlaps a path that the core serves.
    CorePath,
    /// The path overlaps a declared top-level path of an installed Rust package.
    DeclaredPath,
    /// The path overlaps a claim that the check accepted before.
    ClaimedPath,
}

impl ClaimRefusal {
    /// The `reason` of the log line `path_claim_refused`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ClaimRefusal::NotAPath => "not_a_path",
            ClaimRefusal::NativePath => "native_path",
            ClaimRefusal::CorePath => "core_path",
            ClaimRefusal::DeclaredPath => "declared_path",
            ClaimRefusal::ClaimedPath => "claimed_path",
        }
    }
}

/// The accepted claims of one generation, and the refused ones with their reasons.
pub struct ClaimTable {
    /// The accepted claims, in the order that they were given.
    pub accepted: Vec<Claim>,
    /// Each refused claim: the package, the path and the reason.
    pub refused: Vec<(String, String, ClaimRefusal)>,
}

/// The check of ruling 5. `declared` is each declared top-level path with its package. `claims` is each claim with its
/// package, in the order of ruling 5: the packages in dependency order, then the order that each package gave.
///
/// A claim with two faults gets the first reason of this order: not a path, a declared path, a core path, a native path, an
/// earlier claim. A declared path comes before a core path because the core prefix `/.well-known/acme-challenge` lies below
/// `/.well-known`, which a package may also have a declared path below.
#[must_use]
pub fn check_claims(declared: &[(String, String)], claims: Vec<(String, SharedPath)>) -> ClaimTable {
    let mut table = ClaimTable { accepted: Vec::new(), refused: Vec::new() };
    for (package, shared) in claims {
        match refusal_of(&shared.path, declared, &table.accepted) {
            Some(why) => table.refused.push((package, shared.path, why)),
            None => table.accepted.push(Claim { package, path: shared.path, predicate: shared.predicate }),
        }
    }
    table
}

fn refusal_of(path: &str, declared: &[(String, String)], accepted: &[Claim]) -> Option<ClaimRefusal> {
    if !is_top_level_path(path) {
        return Some(ClaimRefusal::NotAPath);
    }
    if declared.iter().any(|(_, other)| overlaps(path, other)) {
        return Some(ClaimRefusal::DeclaredPath);
    }
    if CORE_PATH_PREFIXES.iter().any(|prefix| overlaps(path, prefix)) {
        return Some(ClaimRefusal::CorePath);
    }
    if is_refused_path(path) || is_bundle_path(path) {
        return Some(ClaimRefusal::NativePath);
    }
    if accepted.iter().any(|claim| overlaps(path, &claim.path)) {
        return Some(ClaimRefusal::ClaimedPath);
    }
    None
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll, no time bound, no random input. Each refusal has its own test, so that the removal of
    //! one check fails the test of that check only.
    use std::sync::Arc;

    use super::*;

    fn claim(path: &str) -> SharedPath {
        SharedPath { path: path.to_string(), predicate: Arc::new(|_, _| true) }
    }

    fn declared() -> Vec<(String, String)> {
        vec![("dav".to_string(), "/dav".to_string()), ("other".to_string(), "/.well-known/caldav".to_string())]
    }

    fn refusals(table: &ClaimTable) -> Vec<(&str, &str, ClaimRefusal)> {
        table.refused.iter().map(|(package, path, why)| (package.as_str(), path.as_str(), *why)).collect()
    }

    /// The package `dav` claims each path in `paths`; the refusal of each is `expected`.
    fn assert_refused(paths: &[&str], expected: ClaimRefusal) {
        assert!(!paths.is_empty());
        for path in paths {
            let table = check_claims(&declared(), vec![("dav".to_string(), claim(path))]);
            assert!(table.accepted.is_empty(), "{path} is accepted");
            assert_eq!(refusals(&table), vec![("dav", *path, expected)], "{path}");
        }
    }

    // K1
    #[test]
    fn a_good_claim_is_accepted() {
        let table = check_claims(&declared(), vec![("dav".to_string(), claim("/calendar"))]);
        assert!(table.refused.is_empty());
        assert_eq!(table.accepted.len(), 1);
        let accepted = &table.accepted[0];
        assert_eq!((accepted.package.as_str(), accepted.path.as_str()), ("dav", "/calendar"));
        assert!((accepted.predicate)(&axum::http::Method::GET, &axum::http::HeaderMap::new()));
    }

    // K2
    #[test]
    fn core_paths_are_refused() {
        assert_refused(&["/api", "/api/x", "/ws", "/ota/v1", "/assets/x", "/__ferrobase", "/status"], ClaimRefusal::CorePath);
    }

    // K2
    #[test]
    fn native_paths_are_refused() {
        assert_refused(&["/index.bundle", "/inspector", "/json/list"], ClaimRefusal::NativePath);
    }

    // K3
    #[test]
    fn a_path_below_a_declared_path_is_refused() {
        assert_refused(&["/dav/x", "/dav"], ClaimRefusal::DeclaredPath);
    }

    // K3
    #[test]
    fn a_path_above_a_declared_path_of_another_package_is_refused() {
        assert_refused(&["/.well-known", "/.well-known/caldav/x"], ClaimRefusal::DeclaredPath);
    }

    // K3
    #[test]
    fn the_second_claim_of_a_path_is_refused() {
        let claims = vec![("a".to_string(), claim("/calendar")), ("b".to_string(), claim("/calendar"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.iter().map(|c| c.package.as_str()).collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(refusals(&table), vec![("b", "/calendar", ClaimRefusal::ClaimedPath)]);

        let claims = vec![("a".to_string(), claim("/calendar")), ("a".to_string(), claim("/calendar"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.len(), 1);
        assert_eq!(refusals(&table), vec![("a", "/calendar", ClaimRefusal::ClaimedPath)]);
    }

    // K3
    #[test]
    fn a_claim_below_or_above_an_earlier_claim_is_refused() {
        let claims = vec![("a".to_string(), claim("/cal")), ("b".to_string(), claim("/cal/x"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.len(), 1);
        assert_eq!(refusals(&table), vec![("b", "/cal/x", ClaimRefusal::ClaimedPath)]);

        let claims = vec![("a".to_string(), claim("/cal/x")), ("b".to_string(), claim("/cal"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.len(), 1);
        assert_eq!(refusals(&table), vec![("b", "/cal", ClaimRefusal::ClaimedPath)]);
    }

    // K3 twin
    #[test]
    fn paths_that_share_only_a_prefix_of_letters_are_accepted() {
        let claims = vec![("a".to_string(), claim("/calendar")), ("b".to_string(), claim("/calendars"))];
        let table = check_claims(&declared(), claims);
        assert!(table.refused.is_empty());
        assert_eq!(table.accepted.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec!["/calendar", "/calendars"]);
    }

    // K4
    #[test]
    fn a_bad_path_is_refused() {
        let long = format!("/{}", "a".repeat(64));
        assert_eq!(long.len(), 65);
        assert_refused(&["calendar", "/Calendar", "/a/../b", "/x/", "", "/", &long], ClaimRefusal::NotAPath);
    }

    // K4 twin
    #[test]
    fn a_path_of_64_bytes_is_accepted() {
        let path = format!("/{}", "a".repeat(63));
        assert_eq!(path.len(), 64);
        let table = check_claims(&declared(), vec![("dav".to_string(), claim(&path))]);
        assert_eq!(table.accepted.len(), 1);
    }

    #[test]
    fn the_reasons_have_their_log_names() {
        let names = [
            (ClaimRefusal::NotAPath, "not_a_path"),
            (ClaimRefusal::NativePath, "native_path"),
            (ClaimRefusal::CorePath, "core_path"),
            (ClaimRefusal::DeclaredPath, "declared_path"),
            (ClaimRefusal::ClaimedPath, "claimed_path"),
        ];
        for (refusal, name) in names {
            assert_eq!(refusal.as_str(), name);
        }
    }

    #[test]
    fn one_refused_claim_does_not_stop_the_others() {
        let claims = vec![("a".to_string(), claim("/api")), ("a".to_string(), claim("/calendar")), ("a".to_string(), claim("bad"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec!["/calendar"]);
        assert_eq!(refusals(&table), vec![("a", "/api", ClaimRefusal::CorePath), ("a", "bad", ClaimRefusal::NotAPath)]);
    }
}
