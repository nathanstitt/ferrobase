//! The WebDAV package of Ferrobase: the DAV server that serves the files, the calendars and the address books of an
//! app. This crate holds the declaration of the package, its four registries and its settings, the XML layer, the Basic
//! sign-in, the paths, the checked mapping, the resolver, the hook call, the router, the properties, the privileges and
//! the methods `OPTIONS`, `PROPFIND`, `PROPPATCH`, `GET`, `HEAD`, `PUT`, `DELETE`, `MKCOL`, `COPY`, `MOVE`, `LOCK`,
//! `UNLOCK` and `REPORT` (`sync-collection` of a folder) of files, the lock table and the `If` header, the durable walk
//! below a deleted folder, the staged tree COPY, and the sync token and the ctag of a folder; the other methods are added
//! by the tasks that follow.

pub mod auth;
pub mod caldav;
pub mod carddav;
pub mod copy;
pub mod dead_props;
pub mod error;
pub mod files;
pub mod hooks;
pub mod if_header;
pub mod locks;
pub mod mapping;
pub mod methods;
pub mod names;
pub mod object;
pub(crate) mod parent;
pub mod path;
pub mod principal_reports;
pub mod privileges;
pub mod props;
mod registries;
pub mod resolve;
pub mod router;
pub(crate) mod seen;
mod settings;
pub mod state;
pub mod sync;
pub mod tree;
pub mod trim;
pub mod xml;

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderMap, Method, header};
use ferrobase_packages::manifest::ConfigType;
use ferrobase_packages::rust::{CapabilitiesDecl, EmbeddedMigration, KeyDecl, PackageDecl};
use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture, PackageHandle, PackagePool, RustPackage};
use ferrobase_packages::shared_path::{SharedPath, SharedPredicate};

pub use error::{DavError, Precondition};
pub use registries::{ADDRESSBOOKS, CALENDARS, FILES, HOOKS};
pub use settings::DavSettings;

/// The declaration of `dav` (spec 6.1).
pub const DECL: PackageDecl = PackageDecl {
    name: "dav",
    version: env!("CARGO_PKG_VERSION"),
    crate_name: env!("CARGO_PKG_NAME"),
    description: "WebDAV, CalDAV and CardDAV for the files, calendars and address books of an app",
    peer_versions: &[],
    schema: None,
    migrations: &[EmbeddedMigration { name: "0001_dav.sql", sql: include_str!("../migrations/0001_dav.sql") }],
    private_tables: &["_dav_copies", "_dav_inbox", "_dav_props", "_dav_sync_names", "_dav_walk_folders", "_dav_walks"],
    registries: &[CALENDARS, ADDRESSBOOKS, FILES, HOOKS],
    config: &[
        KeyDecl {
            key: "realm",
            key_type: ConfigType::String,
            default: Some("\"Ferrobase\""),
            description: "The realm of the Basic challenge",
        },
        KeyDecl {
            key: "maxObjectBytes",
            key_type: ConfigType::Int,
            default: Some("10485760"),
            description: "The most bytes of one calendar object or contact",
        },
        KeyDecl {
            key: "maxXmlBytes",
            key_type: ConfigType::Int,
            default: Some("1048576"),
            description: "The most bytes of an XML request body",
        },
        KeyDecl {
            key: "maxXmlDepth",
            key_type: ConfigType::Int,
            default: Some("64"),
            description: "The deepest element nesting of an XML request",
        },
        KeyDecl {
            key: "maxExpandInstances",
            key_type: ConfigType::Int,
            default: Some("1000"),
            description: "The most recurrence instances that one query or free-busy request expands",
        },
        KeyDecl {
            key: "maxSeriesInstances",
            key_type: ConfigType::Int,
            default: Some("100000"),
            description: "The most instances that the index computes for one series with COUNT",
        },
        KeyDecl {
            key: "maxMultigetHrefs",
            key_type: ConfigType::Int,
            default: Some("1000"),
            description: "The most hrefs in one multiget",
        },
        KeyDecl {
            key: "maxAnswerBytes",
            key_type: ConfigType::Int,
            default: Some("67108864"),
            description: "The most bytes of the answer body of one REPORT",
        },
        KeyDecl {
            key: "maxTreeItems",
            key_type: ConfigType::Int,
            default: Some("10000"),
            description: "The most rows of one folder list and of one first sync, and the most folders above a row in a walk up the tree",
        },
        KeyDecl {
            key: "syncRetention",
            key_type: ConfigType::Duration,
            default: Some("\"30d\""),
            description: "How long departures and tombstones of a mapped collection are kept",
        },
        KeyDecl {
            key: "lockMaxDuration",
            key_type: ConfigType::Duration,
            default: Some("\"10m\""),
            description: "The longest lock timeout",
        },
        KeyDecl { key: "maxLocks", key_type: ConfigType::Int, default: Some("10000"), description: "The most locks at one time" },
        KeyDecl {
            key: "maxLocksPerUser",
            key_type: ConfigType::Int,
            default: Some("100"),
            description: "The most locks of one user at one time",
        },
    ],
    secrets: &[],
    required: &[],
    listeners: &[],
    top_level_paths: &["/dav", "/.well-known/caldav", "/.well-known/carddav"],
    exact_paths: &[],
    capabilities: CapabilitiesDecl { fetch: &[], sql: false },
    has_seed: false,
    client: None,
    wrapped_tables: &[],
    audit: &[],
};

/// The DAV package (spec 6.1).
///
/// It holds the state that `router` made for a start until `start` takes it: the router and the walks below deleted
/// folders of one start share it (Task 8 fix round 1, M1), so the stop of the package ends the walks that requests
/// started. A value of the package is made for each list of the binary's packages; no `static` holds a state.
#[derive(Default)]
pub struct Dav {
    made: std::sync::Mutex<Option<Arc<state::DavState>>>,
}

impl std::fmt::Debug for Dav {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dav").finish_non_exhaustive()
    }
}

impl Dav {
    /// The state that `router` made for `cx`, or a new one when `router` made none for it. A state of `router` for another
    /// context is dropped with an `error` line `dav_state_mismatch`: the stop of the package does not stop the walks that
    /// the requests of that router start.
    fn state_for(&self, cx: &Arc<PackageContext>) -> Arc<state::DavState> {
        let made = self.made.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        match made {
            Some(state) if Arc::ptr_eq(&state.cx, cx) => state,
            Some(_) => {
                tracing::error!(
                    event = "dav_state_mismatch",
                    "the start has another context than the router: the stop of the package does not stop the walks of the router"
                );
                Arc::new(state::DavState::new(cx))
            }
            None => Arc::new(state::DavState::new(cx)),
        }
    }
}

impl RustPackage for Dav {
    fn decl(&self) -> &'static PackageDecl {
        &DECL
    }

    /// The DAV router on a new state of this start (plan ruling 8); `start` takes the same state.
    fn router(&self, cx: &Arc<PackageContext>) -> Router {
        let state = Arc::new(state::DavState::new(cx));
        *self.made.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state.clone());
        router::router(state)
    }

    /// The aliases of the entries of the three data registries, each one time, with the predicate of spec 10.3.
    fn claimed_paths(&self, pool: &PackagePool) -> Vec<SharedPath> {
        claims(pool)
    }

    /// Ends each tree COPY that a stop of the server left in the middle ([`copy::resume`]: its staged rows go, or its
    /// last pass ends), then resumes each walk below a deleted folder ([`tree::resume`]). The stop of the package ends the
    /// resume and each walk and COPY of the start, also those that requests started. It also starts the daily trim of
    /// `_dav_props` and `_dav_sync_names` ([`trim::daily`]), which the stop of the package ends too.
    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        let state = self.state_for(&cx);
        Box::pin(async move {
            let span = cx.span();
            let resumed = state.clone();
            let resume = async move {
                copy::resume(&resumed).await;
                tree::resume(resumed).await;
            };
            state.walks.start("resume", tracing::Instrument::instrument(resume, span.clone()));
            state.walks.start("trim", tracing::Instrument::instrument(trim::daily(state.clone()), span));
            Ok(PackageHandle::new(move || {
                Box::pin(async move {
                    state.walks.stop().await;
                    state.names.stop().await;
                })
            }))
        })
    }

    fn registry_types(&self) -> Option<&'static str> {
        Some(include_str!("../dav-registries.d.ts"))
    }

    /// The group member check of cards on every write path (plan dav-4, Task 3c; the module `carddav::guard`).
    fn guard(&self, cx: &Arc<PackageContext>) -> Option<Arc<dyn ferrobase_packages::package_guard::RustGuard>> {
        Some(Arc::new(carddav::guard::CardGuard::new(cx.clone())))
    }
}

/// The predicate of spec 10.3: the method is not `GET` or `HEAD`, or the scheme of `Authorization` is `Basic` (any case).
/// A browser that opens the page (a `GET` with no credentials) gets the web shell.
#[must_use]
pub fn dav_request(method: &Method, headers: &HeaderMap) -> bool {
    if method != Method::GET && method != Method::HEAD {
        return true;
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_ascii_whitespace().next())
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("basic"))
}

/// The claims of [`Dav::claimed_paths`]: each alias of each value of the data registries, in registry order, each one
/// time. A registry that cannot be read gives none, with a `warn` line.
fn claims(pool: &PackagePool) -> Vec<SharedPath> {
    let predicate: SharedPredicate = Arc::new(dav_request);
    let mut seen = BTreeSet::new();
    let mut claims = Vec::new();
    for registry in [CALENDARS, ADDRESSBOOKS, FILES] {
        let values = match pool.registry_data(registry.name) {
            Ok(values) => values,
            Err(error) => {
                tracing::warn!(event = "dav_registry_unread", registry = registry.name, error = %error, "no alias of this registry is claimed");
                continue;
            }
        };
        let aliases = values.iter().filter_map(|value| value.value.get("aliases").and_then(serde_json::Value::as_array)).flatten();
        for alias in aliases.filter_map(serde_json::Value::as_str) {
            if seen.insert(alias.to_string()) {
                claims.push(SharedPath { path: alias.to_string(), predicate: predicate.clone() });
            }
        }
    }
    claims
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_authorization(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, value.parse().unwrap());
        headers
    }

    /// The predicate of spec 10.3. The twins: a `GET` or a `HEAD` with no credentials or with a bearer goes to the web shell.
    #[test]
    fn the_predicate_admits_dav_requests_only() {
        let none = HeaderMap::new();
        for method in ["PROPFIND", "REPORT", "PUT", "DELETE", "OPTIONS", "POST"] {
            assert!(dav_request(&method.parse().unwrap(), &none), "{method}");
        }
        for value in ["Basic dTpw", "basic dTpw", "BASIC dTpw"] {
            assert!(dav_request(&Method::GET, &with_authorization(value)), "{value}");
            assert!(dav_request(&Method::HEAD, &with_authorization(value)), "{value}");
        }
        assert!(!dav_request(&Method::GET, &none));
        assert!(!dav_request(&Method::HEAD, &none));
        assert!(!dav_request(&Method::GET, &with_authorization("Bearer abc")));
        assert!(!dav_request(&Method::GET, &with_authorization("Basicx dTpw")));
    }
}
