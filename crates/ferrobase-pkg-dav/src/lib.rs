//! The WebDAV package of Ferrobase: the DAV server that serves the files, the calendars and the address books of an
//! app. This crate holds the vendored XML reader (`vendor/quick-xml`) and its test, the declaration of the package, its
//! four registries and its settings; the server parts are added by the tasks that follow.

pub mod error;
mod registries;
mod settings;
pub mod xml;

use std::sync::Arc;

use axum::Router;
use ferrobase_packages::manifest::ConfigType;
use ferrobase_packages::rust::{CapabilitiesDecl, EmbeddedMigration, KeyDecl, PackageDecl};
use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture, PackageHandle, RustPackage};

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
    private_tables: &["_dav_inbox", "_dav_props"],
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
            key: "maxTreeItems",
            key_type: ConfigType::Int,
            default: Some("10000"),
            description: "The most rows of one folder DELETE, COPY or MOVE",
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
    ],
    secrets: &[],
    required: &[],
    listeners: &[],
    top_level_paths: &["/dav", "/.well-known/caldav", "/.well-known/carddav"],
    capabilities: CapabilitiesDecl { fetch: &[], sql: false },
    has_seed: false,
    client: None,
};

/// The DAV package (spec 6.1).
#[derive(Debug, Default, Clone, Copy)]
pub struct Dav;

impl RustPackage for Dav {
    fn decl(&self) -> &'static PackageDecl {
        &DECL
    }

    /// No route yet: the router is made by the task that adds the protocol.
    fn router(&self, _cx: &Arc<PackageContext>) -> Router {
        Router::new()
    }

    /// No service yet: the trim of the stores is made by a later task.
    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }

    fn registry_types(&self) -> Option<&'static str> {
        Some(include_str!("../dav-registries.d.ts"))
    }
}
