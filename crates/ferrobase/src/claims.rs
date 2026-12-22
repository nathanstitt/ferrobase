//! The paths that Rust packages claim (plan dav-1c, rulings 5, 7 and 8; spec 8.5): their check, and the cache of the
//! claims of the current pool generation.
//!
//! The check is pure: it reads no pool and writes no log. The caller gives it the declared paths and the claims. The
//! cache runs the packages' `claimed_paths`, the check, and writes the `path_claim_refused` lines.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use ferrobase_js::Pool;
use ferrobase_packages::rust::is_top_level_path;
use ferrobase_packages::rust_package::{PackagePool, PoolSource, RustPackage};
use ferrobase_packages::shared_path::{SharedPath, SharedPredicate};

use crate::dev::native::{is_bundle_path, is_refused_path};
use crate::http::CORE_PATH_PREFIXES;
use crate::rust_runtime::{DeclaredPath, RustRoutes, overlaps, overlaps_declared};

/// One accepted claim.
#[derive(Clone)]
pub(crate) struct Claim {
    /// The package that claimed the path.
    pub(crate) package: String,
    /// The path.
    pub(crate) path: String,
    /// Which requests to the path go to the package.
    pub(crate) predicate: SharedPredicate,
    /// True after the first panic of the predicate (ruling R-P7 a). The clones of the claim share it, and the claim table
    /// of a new generation has new claims, so the mark ends with its generation.
    broken: Arc<AtomicBool>,
}

impl Claim {
    /// True when the request goes to the package. The predicate is package code: a panic in it is caught and counts as
    /// false (the request goes on to the web shell). The first panic writes one error line and marks the claim broken; after
    /// it the predicate does not run, no line is written, and each request is refused, so that a broken predicate does not
    /// fill the log and Sentry.
    pub(crate) fn admits(&self, method: &axum::http::Method, headers: &axum::http::HeaderMap) -> bool {
        if self.broken.load(Ordering::Acquire) {
            return false;
        }
        match catch_unwind(AssertUnwindSafe(|| (self.predicate)(method, headers))) {
            Ok(admits) => admits,
            Err(_) => {
                if !first_mark(&self.broken) {
                    return false;
                }
                tracing::error!(
                    event = "path_claim_panicked",
                    package = %self.package,
                    path = %self.path,
                    "path_claim_panicked: the predicate of the path {} of the package {} panicked; this request and each later request of this generation go to the web shell",
                    self.path,
                    self.package
                );
                false
            }
        }
    }
}

/// Sets the broken mark. True for the one call that set it first: two requests can see a panic of one predicate at the
/// same time, and only the first writes the line.
fn first_mark(broken: &AtomicBool) -> bool {
    !broken.swap(true, Ordering::AcqRel)
}

/// Why a claim is refused (ruling 7: the `reason` of `path_claim_refused`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimRefusal {
    /// The path is not a top-level path by the rule of a declared path.
    NotTopLevel,
    /// `dev` answers the path for the native client.
    Native,
    /// The path overlaps a path that the core serves.
    Core,
    /// The path overlaps a declared top-level path of an installed Rust package.
    Declared,
    /// The path overlaps a claim that the check accepted before.
    Claimed,
}

impl ClaimRefusal {
    /// The `reason` of the log line `path_claim_refused`.
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ClaimRefusal::NotTopLevel => "not_a_path",
            ClaimRefusal::Native => "native_path",
            ClaimRefusal::Core => "core_path",
            ClaimRefusal::Declared => "declared_path",
            ClaimRefusal::Claimed => "claimed_path",
        }
    }
}

/// The accepted claims of one generation, and the refused ones with their reasons.
pub(crate) struct ClaimTable {
    /// The accepted claims, in the order that they were given.
    pub(crate) accepted: Vec<Claim>,
    /// Each refused claim: the package, the path and the reason.
    pub(crate) refused: Vec<(String, String, ClaimRefusal)>,
}

impl ClaimTable {
    /// The accepted claim that `path` belongs to. Accepted claims never overlap, so at most one is found.
    pub(crate) fn claim_of(&self, path: &str) -> Option<&Claim> {
        self.accepted.iter().find(|claim| crate::rust_runtime::belongs(path, &claim.path))
    }
}

/// The claimers of a set of routes: each installed Rust package of the start, in dependency order (ruling 9).
pub(crate) type Claimers = Vec<(String, Arc<dyn RustPackage>)>;

/// What makes the claims of the cache current: the pool, its generation, and the claimers of the routes. The weak
/// references keep each allocation, so that a new pool or list can never have the address of a cached one.
struct CacheKey {
    generation: u64,
    pool: Weak<Pool>,
    claimers: Weak<Claimers>,
}

impl CacheKey {
    fn of(generation: u64, pool: &Arc<Pool>, claimers: &Arc<Claimers>) -> CacheKey {
        CacheKey { generation, pool: Arc::downgrade(pool), claimers: Arc::downgrade(claimers) }
    }

    /// True for the same pool and the same claimers.
    fn same_source(&self, other: &CacheKey) -> bool {
        Weak::ptr_eq(&self.pool, &other.pool) && Weak::ptr_eq(&self.claimers, &other.claimers)
    }
}

/// The claims of the current pool generation, computed at the first request of each generation (ruling 8). A value of
/// one `TopLevel`: no process-wide state.
#[derive(Default)]
pub(crate) struct ClaimCache {
    table: Mutex<Option<(CacheKey, Arc<ClaimTable>)>>,
}

impl ClaimCache {
    /// The claims of `routes` on the current generation of `pool`. `None` when no pool runs or the routes have no
    /// claimer. The first call of a generation runs `claimed_paths` of each claimer (with no lock held), checks the claims,
    /// and writes one `path_claim_refused` line for each refused claim.
    pub(crate) fn current(&self, routes: &RustRoutes, pool: &PoolSource) -> Option<Arc<ClaimTable>> {
        let claimers = routes.claimers();
        if claimers.is_empty() {
            return None;
        }
        let pool = pool()?;
        let key = CacheKey::of(pool.generation().0, &pool, claimers);
        if let Some((cached, table)) = &*self.table.lock().unwrap_or_else(PoisonError::into_inner)
            && cached.same_source(&key)
            && cached.generation == key.generation
        {
            return Some(table.clone());
        }
        let table = Arc::new(compute(claimers, routes.declared(), &PackagePool::of(pool, routes.peers().clone())));
        let mut cached = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((other, stored)) = &*cached
            && other.same_source(&key)
        {
            // Another request computed the claims of this generation first, and wrote its lines.
            if other.generation == key.generation {
                return Some(stored.clone());
            }
            // A request of a later generation stored its claims while this one computed: they stay.
            if other.generation > key.generation {
                return Some(table);
            }
        }
        *cached = Some((key, table.clone()));
        drop(cached);
        for (package, path, reason) in &table.refused {
            let reason = reason.as_str();
            tracing::warn!(
                event = "path_claim_refused",
                package = %package,
                path = %path,
                reason,
                "path_claim_refused: the package {package} claims the path {path}, which is refused ({reason}); the web shell answers it"
            );
        }
        Some(table)
    }
}

/// The claims of each claimer, in order, checked against `declared`.
fn compute(claimers: &Claimers, declared: &[DeclaredPath], pool: &PackagePool) -> ClaimTable {
    let mut claims = Vec::new();
    for (package, rust) in claimers {
        // `claimed_paths` is package code that runs on the path of a request: a panic is caught, logged, and gives no claim.
        match catch_unwind(AssertUnwindSafe(|| rust.claimed_paths(pool))) {
            Ok(paths) => claims.extend(paths.into_iter().map(|path| (package.clone(), path))),
            Err(_) => tracing::error!(
                event = "path_claim_panicked",
                package = %package,
                "path_claim_panicked: claimed_paths of the package {package} panicked; it claims no path in this generation"
            ),
        }
    }
    check_claims(declared, claims)
}

/// The check of ruling 5. `declared` is each declared top-level path with its package. `claims` is each claim with its
/// package, in the order of ruling 5: the packages in dependency order, then the order that each package gave.
///
/// A claim with two faults gets the first reason of this order: not a path, a declared path, a core path, a native path, an
/// earlier claim. A declared path comes before a core path because the core prefix `/.well-known/acme-challenge` lies below
/// `/.well-known`, which a package may also have a declared path below.
#[must_use]
pub(crate) fn check_claims(declared: &[DeclaredPath], claims: Vec<(String, SharedPath)>) -> ClaimTable {
    let mut table = ClaimTable { accepted: Vec::new(), refused: Vec::new() };
    for (package, shared) in claims {
        match refusal_of(&shared.path, declared, &table.accepted) {
            Some(why) => table.refused.push((package, shared.path, why)),
            None => table.accepted.push(Claim { package, path: shared.path, predicate: shared.predicate, broken: Arc::default() }),
        }
    }
    table
}

fn refusal_of(path: &str, declared: &[DeclaredPath], accepted: &[Claim]) -> Option<ClaimRefusal> {
    if !is_top_level_path(path) {
        return Some(ClaimRefusal::NotTopLevel);
    }
    // A claim takes the paths below it; a declared exact path takes only itself.
    if declared.iter().any(|other| overlaps_declared(path, false, &other.path, other.exact)) {
        return Some(ClaimRefusal::Declared);
    }
    if CORE_PATH_PREFIXES.iter().any(|prefix| overlaps(path, prefix)) {
        return Some(ClaimRefusal::Core);
    }
    if is_refused_path(path) || is_bundle_path(path) {
        return Some(ClaimRefusal::Native);
    }
    if accepted.iter().any(|claim| overlaps(path, &claim.path)) {
        return Some(ClaimRefusal::Claimed);
    }
    None
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll, no time bound, no random input. Each refusal has its own test, so that the removal of
    //! one check fails the test of that check only.
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn claim(path: &str) -> SharedPath {
        SharedPath { path: path.to_string(), predicate: Arc::new(|_, _| true) }
    }

    fn path(package: &str, path: &str) -> DeclaredPath {
        DeclaredPath { path: path.to_string(), package: package.to_string(), exact: false }
    }

    fn declared() -> Vec<DeclaredPath> {
        vec![path("dav", "/dav"), path("other", "/.well-known/caldav")]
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
        assert_refused(&["/api", "/api/x", "/ws", "/ota/v1", "/assets/x", "/__ferrobase", "/status"], ClaimRefusal::Core);
    }

    // K2
    #[test]
    fn native_paths_are_refused() {
        assert_refused(&["/index.bundle", "/inspector", "/json/list"], ClaimRefusal::Native);
    }

    // K2: with no declared path below `/.well-known`, the claim `/.well-known` holds the core path
    // `/.well-known/acme-challenge` below it, so it is a core path (the core check must see a path above a core prefix).
    #[test]
    fn a_path_above_a_core_path_is_refused() {
        let declared = vec![path("dav", "/dav")];
        let table = check_claims(&declared, vec![("dav".to_string(), claim("/.well-known"))]);
        assert!(table.accepted.is_empty(), "/.well-known is accepted");
        assert_eq!(refusals(&table), vec![("dav", "/.well-known", ClaimRefusal::Core)]);
    }

    // K2 twin: a path that only starts with the letters of a core path is accepted.
    #[test]
    fn a_path_that_starts_like_a_core_path_is_accepted() {
        // `/fb..bad` is a plain segment (plan ruling 5), not the `/__ferrobase` or `..` form: it is accepted.
        for path in ["/apis", "/statuses", "/jsonx", "/fb..bad"] {
            let table = check_claims(&declared(), vec![("dav".to_string(), claim(path))]);
            assert!(table.refused.is_empty(), "{path}: {:?}", refusals(&table));
            assert_eq!(table.accepted.len(), 1, "{path}");
        }
    }

    // K3
    #[test]
    fn a_path_below_a_declared_path_is_refused() {
        assert_refused(&["/dav/x", "/dav"], ClaimRefusal::Declared);
    }

    // K3
    #[test]
    fn a_path_above_a_declared_path_of_another_package_is_refused() {
        assert_refused(&["/.well-known", "/.well-known/caldav/x"], ClaimRefusal::Declared);
    }

    // K3
    #[test]
    fn the_second_claim_of_a_path_is_refused() {
        let claims = vec![("a".to_string(), claim("/calendar")), ("b".to_string(), claim("/calendar"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.iter().map(|c| c.package.as_str()).collect::<Vec<_>>(), vec!["a"]);
        assert_eq!(refusals(&table), vec![("b", "/calendar", ClaimRefusal::Claimed)]);

        let claims = vec![("a".to_string(), claim("/calendar")), ("a".to_string(), claim("/calendar"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.len(), 1);
        assert_eq!(refusals(&table), vec![("a", "/calendar", ClaimRefusal::Claimed)]);
    }

    // K3
    #[test]
    fn a_claim_below_or_above_an_earlier_claim_is_refused() {
        let claims = vec![("a".to_string(), claim("/cal")), ("b".to_string(), claim("/cal/x"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.len(), 1);
        assert_eq!(refusals(&table), vec![("b", "/cal/x", ClaimRefusal::Claimed)]);

        let claims = vec![("a".to_string(), claim("/cal/x")), ("b".to_string(), claim("/cal"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.len(), 1);
        assert_eq!(refusals(&table), vec![("b", "/cal", ClaimRefusal::Claimed)]);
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
        assert_refused(&["calendar", "/Cal endar", "/a/../b", "/a//b", "/a/./b", "/x/", "", "/", &long], ClaimRefusal::NotTopLevel);
    }

    // K4 twin; a path with A-Z is a path (ruling 38 of plan mail-2).
    #[test]
    fn a_path_of_64_bytes_is_accepted() {
        let path = format!("/{}", "a".repeat(63));
        assert_eq!(path.len(), 64);
        let table = check_claims(&declared(), vec![("dav".to_string(), claim(&path)), ("cal".to_string(), claim("/Calendar"))]);
        assert_eq!(table.accepted.len(), 2);
    }

    #[test]
    fn the_reasons_have_their_log_names() {
        let names = [
            (ClaimRefusal::NotTopLevel, "not_a_path"),
            (ClaimRefusal::Native, "native_path"),
            (ClaimRefusal::Core, "core_path"),
            (ClaimRefusal::Declared, "declared_path"),
            (ClaimRefusal::Claimed, "claimed_path"),
        ];
        for (refusal, name) in names {
            assert_eq!(refusal.as_str(), name);
        }
    }

    /// The one accepted claim `/calendar` with `predicate`.
    fn accepted_with(predicate: SharedPredicate) -> Claim {
        let shared = SharedPath { path: "/calendar".to_string(), predicate };
        let mut table = check_claims(&declared(), vec![("dav".to_string(), shared)]);
        assert_eq!(table.accepted.len(), 1);
        table.accepted.remove(0)
    }

    /// Three requests to `claim` (the second to a clone of it): what it gives for each, and the captured
    /// `path_claim_panicked` lines.
    fn three_requests(claim: &Claim) -> (Vec<bool>, Vec<ferrobase_testlog::Event>) {
        let log = ferrobase_testlog::Capturing::start();
        let headers = axum::http::HeaderMap::new();
        let clone = claim.clone();
        let answers = vec![
            claim.admits(&axum::http::Method::PUT, &headers),
            clone.admits(&axum::http::Method::PUT, &headers),
            claim.admits(&axum::http::Method::PUT, &headers),
        ];
        let lines = log.all().into_iter().filter(|event| event.field("event") == Some("path_claim_panicked")).collect();
        (answers, lines)
    }

    // A1 (ruling R-P7 a): the first panic writes one error line and marks the claim broken; a later request does not run
    // the predicate, writes no line, and is refused.
    #[test]
    fn a_panicking_predicate_logs_one_line_and_then_refuses() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = runs.clone();
        let claim = accepted_with(Arc::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            panic!("a test panic of a predicate");
        }));
        let (answers, lines) = three_requests(&claim);
        assert_eq!(answers, [false, false, false]);
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the predicate runs one time only");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].level, tracing::Level::ERROR);
        assert_eq!((lines[0].field("package"), lines[0].field("path")), (Some("dav"), Some("/calendar")), "{:?}", lines[0].fields);
    }

    // Fix round 1: of 16 threads that mark one claim broken at the same time, exactly one is the first (and writes the
    // line). The barrier starts them together; no timing is measured.
    #[test]
    fn one_of_many_concurrent_marks_is_the_first() {
        const THREADS: usize = 16;
        let broken = Arc::new(AtomicBool::new(false));
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                let (broken, barrier) = (broken.clone(), barrier.clone());
                ferrobase_log::spawn_thread(move || {
                    barrier.wait();
                    first_mark(&broken)
                })
            })
            .collect();
        let firsts = threads.into_iter().map(|thread| thread.join().unwrap()).filter(|first| *first).count();
        assert_eq!(firsts, 1);
        assert!(broken.load(Ordering::SeqCst));
        assert!(!first_mark(&broken), "a later mark is not the first");
    }

    // A1 twin: a predicate that does not panic runs at each request and gives its answer.
    #[test]
    fn a_good_predicate_runs_at_each_request() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = runs.clone();
        let claim = accepted_with(Arc::new(move |method, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            method == axum::http::Method::PUT
        }));
        let (answers, lines) = three_requests(&claim);
        assert_eq!(answers, [true, true, true]);
        assert_eq!(runs.load(Ordering::SeqCst), 3);
        assert!(lines.is_empty(), "{lines:?}");
        assert!(!claim.admits(&axum::http::Method::GET, &axum::http::HeaderMap::new()), "the predicate refuses a GET");
    }

    #[test]
    fn one_refused_claim_does_not_stop_the_others() {
        let claims = vec![("a".to_string(), claim("/api")), ("a".to_string(), claim("/calendar")), ("a".to_string(), claim("bad"))];
        let table = check_claims(&declared(), claims);
        assert_eq!(table.accepted.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec!["/calendar"]);
        assert_eq!(refusals(&table), vec![("a", "/api", ClaimRefusal::Core), ("a", "bad", ClaimRefusal::NotTopLevel)]);
    }
}
