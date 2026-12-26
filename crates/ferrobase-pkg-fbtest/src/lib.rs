//! The test package of Ferrobase (plan 4b). It has one collection, one private table, two registries, a setting, a
//! secret, a listener and a top-level path, so that each part of a Rust package has a test that runs on a real binary.
//! No product build holds it: the binary lists it only under the cargo feature `pkg-fbtest`. Its data routes (`data.rs`)
//! take the user from the request, with no sign-in, for the tests of the data handles.

mod basic;
mod bearer;
mod channels;
mod follow;
mod guard;
mod itip;
mod keys;
mod push;
mod rpc;
mod secure;
mod users;
mod yjs;

pub use channels::{FEED_MAX_BYTES, GATED_TITLE};
pub use guard::{GUARD_REASON, GUARD_TITLE};
pub use itip::{ITIP_PROBE_DECL, ItipProbe};
pub use rpc::Probes;
pub use yjs::{TRIGGER_DELAY, TRIGGER_RAN};

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, MatchedPath, Path, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ferrobase_data::{OffboardCounts, OffboardError, WriteError};
use ferrobase_js::seed::SeedUserArgs;
use ferrobase_js::{Cardinality, EntryOutcome, RegistryDecl, RegistryForm, ValueFault};
use ferrobase_packages::SupervisorEvent;
use ferrobase_packages::itip::ItipReceiver;
use ferrobase_packages::manifest::ConfigType;
use ferrobase_packages::offboard::OffboardContext;
use ferrobase_packages::package_rpc::RustFunction;
use ferrobase_packages::peer_handles::PackageHandles;
use ferrobase_packages::rust::{
    AuditDecl, AuditReaders, CapabilitiesDecl, ClientDecl, EmbeddedMigration, HelpTokenDecl, KeyDecl, ListenerDecl, ListenerTls, NavDecl,
    PackageDecl, SettingsDecl, WrappedTable,
};
use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture, PackageHandle, PackagePool, RustPackage, SeedContext};
use ferrobase_packages::shared_path::SharedPath;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tracing::Instrument;
use zeroize::Zeroizing;

mod data;
mod routing;

/// The most bytes of a token and of a label.
const MAX_TEXT_BYTES: usize = 64;

/// The function registry `fbtest.echo`: an entry gets `{ text }` and gives an object with a text `text`.
const ECHO: RegistryDecl = RegistryDecl {
    name: "fbtest.echo",
    form: RegistryForm::Function,
    cardinality: Cardinality::Many,
    check: check_echo,
    limit: Duration::from_secs(5),
    max_entries: 8,
    failure: "the echo route leaves out the answer of a failed entry",
};

/// The data registry `fbtest.labels`: each entry is a text of 1 to 64 bytes.
const LABELS: RegistryDecl = RegistryDecl {
    name: "fbtest.labels",
    form: RegistryForm::Data,
    cardinality: Cardinality::Many,
    check: check_label,
    limit: Duration::ZERO,
    max_entries: 16,
    failure: "a data entry is never called",
};

/// The declaration of `fbtest`.
pub const DECL: PackageDecl = PackageDecl {
    name: "fbtest",
    version: env!("CARGO_PKG_VERSION"),
    crate_name: env!("CARGO_PKG_NAME"),
    description: "The test package of Ferrobase",
    peer_versions: &[],
    schema: Some(include_str!("../schema.compiled.json")),
    migrations: &[
        EmbeddedMigration { name: "0001_items.sql", sql: include_str!("../migrations/0001_items.sql") },
        EmbeddedMigration { name: "0002_tokens.sql", sql: include_str!("../migrations/0002_tokens.sql") },
        EmbeddedMigration { name: "0003_shared.sql", sql: include_str!("../migrations/0003_shared.sql") },
        EmbeddedMigration { name: "0004_sealed.sql", sql: include_str!("../migrations/0004_sealed.sql") },
        EmbeddedMigration { name: "0005_docs.sql", sql: include_str!("../migrations/0005_docs.sql") },
        EmbeddedMigration { name: "0006_runs.sql", sql: include_str!("../migrations/0006_runs.sql") },
    ],
    private_tables: &["_fbtest_tokens", "_fbtest_sealed", "_fbtest_runs"],
    registries: &[ECHO, LABELS],
    config: &[
        KeyDecl {
            key: "greeting",
            key_type: ConfigType::String,
            default: Some("\"hello\""),
            description: "The text that the listener writes to each connection",
        },
        KeyDecl {
            key: "tlsName",
            key_type: ConfigType::String,
            default: None,
            description: "The TLS name that the package gives to the TLS service (the default name of its listener secure)",
        },
    ],
    secrets: &[KeyDecl {
        key: "token",
        key_type: ConfigType::String,
        default: None,
        description: "The secret that makes the package active",
    }],
    required: &["token"],
    // `greet` writes its greeting; `secure` serves the line protocol of `secure.rs`, with STARTTLS.
    listeners: &[
        ListenerDecl { name: "greet", port: 7070, tls: ListenerTls::None },
        ListenerDecl { name: "secure", port: 7071, tls: ListenerTls::StartTls },
    ],
    top_level_paths: &["/.well-known/fbtest"],
    exact_paths: &[],
    capabilities: CapabilitiesDecl { fetch: &[], sql: false },
    has_seed: true,
    // The nine test files that install `fbtest` need no companion (ruling 40 of plan 4e): `fbclient` has the client part.
    client: None,
    wrapped_tables: &[SEALED],
    // The audit log tests change the title of an item (`crates/ferrobase/tests/audit.rs`).
    audit: &[AuditDecl { collection: "items", fields: &["title"], redact: &[], parent: None, readers: AuditReaders::Rule }],
};

/// The wrapped table `_fbtest_sealed` (ruling 17 of plan mail-1b): each value is sealed with the package label `sealed`
/// and the `aad` of its row, so a master key rotation seals it again.
pub const SEALED: WrappedTable = WrappedTable {
    table: "_fbtest_sealed",
    label: "sealed",
    select: "SELECT id, aad, value FROM _fbtest_sealed WHERE value IS NOT NULL",
    update: "UPDATE _fbtest_sealed SET value = ?1 WHERE id = ?2",
    reset: "UPDATE _fbtest_sealed SET value = NULL",
};

/// The declaration of `fbputprobe`: a package with a seed that tries to put a row that a user made (plan 4d, U5).
pub const PUT_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbputprobe",
    description: "The seed of this package puts the row of a user, to test that a Rust seed never writes it",
    peer_versions: &[("fbtest", "*")],
    schema: None,
    migrations: &[],
    private_tables: &[],
    registries: &[],
    config: &[],
    secrets: &[],
    required: &[],
    listeners: &[],
    top_level_paths: &[],
    exact_paths: &[],
    // Said here, not only inherited: each probe that copies this decl with `..` must have no client part (ruling 40).
    client: None,
    // A probe has no private table, so it has no wrapped table.
    wrapped_tables: &[],
    // A probe has no collection, so it records none.
    audit: &[],
    ..DECL
};

/// The declaration of `fbscopeprobe`: a package with a seed that writes the private table of `fbtest` (plan 4d, U4).
pub const SCOPE_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbscopeprobe",
    description: "The seed of this package writes the private table of another package, to test its scope",
    ..PUT_PROBE_DECL
};

/// The declaration of `fbserialprobe`: a package with a seed that puts many rows of `fbtest/items`, each with a new id and a
/// time of the seed clock, to test that a fresh run keeps the JS `after` runs and the jobs until the seed ends (ruling 32).
pub const SERIAL_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbserialprobe",
    description: "The seed of this package puts many rows, to test that a Rust seed holds the serial place of a fresh run",
    ..PUT_PROBE_DECL
};

/// The declaration of `fbstopprobe`: a package with a seed that puts rows on a blocking thread until a put fails, and that
/// never returns, to test the end of a Rust seed at `seed.limitMs`.
pub const STOP_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbstopprobe",
    description: "The seed of this package never ends, to test that the run stops its blocking work",
    ..PUT_PROBE_DECL
};

/// The declaration of `fbhangprobe`: a package with no peer and a seed that never returns and writes nothing, so that it can
/// be the only seed of an app, to test the timer of `seed.limitMs`.
pub const HANG_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbhangprobe",
    description: "The seed of this package never ends, to test the timer of seed.limitMs",
    peer_versions: &[],
    ..PUT_PROBE_DECL
};

/// The declaration of `fbfailprobe`: a package that is always active and never starts, to test the end of a start that a
/// package stops (`package_start_failed`) after the TLS service started (mail-1a, E7).
pub const FAIL_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbfailprobe",
    description: "The start of this package always fails, to test the stop of a start after a failed package",
    peer_versions: &[],
    has_seed: false,
    ..PUT_PROBE_DECL
};

/// The declaration of `fbrawprobe`: an active package with one plain listener that it takes only as a socket of this
/// process (`take_listener`), never as a bound listener, to test that an org of a shard refuses it (plan 9-1, ruling 20).
pub const RAW_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbrawprobe",
    description: "This package takes its listener as a socket only, to test the refusal of an org of a shard",
    peer_versions: &[],
    listeners: &[ListenerDecl { name: "raw", port: 7072, tls: ListenerTls::None }],
    has_seed: false,
    ..PUT_PROBE_DECL
};

/// The test package that takes its listener `raw` only as a socket of this process: in an org of a shard it gets none,
/// and serves nothing.
pub struct RawProbe;

impl RustPackage for RawProbe {
    fn decl(&self) -> &'static PackageDecl {
        &RAW_PROBE_DECL
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> Router {
        Router::new()
    }

    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async move {
            // The socket closes when it drops: the probe serves no connection, it only takes the socket.
            drop(cx.take_listener("raw"));
            Ok(PackageHandle::none())
        })
    }
}

/// The declaration of `fbfrontprobe`: an active package with one `Implicit` listener `imaps` that serves the line protocol
/// of `secure.rs`, to test a connection whose TLS the front of a shard ended (plan 9-1, the Task 8 ruling I1).
pub const FRONT_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbfrontprobe",
    description: "This package has an implicit TLS listener, to test the TLS that the front of a shard ends",
    peer_versions: &[],
    listeners: &[ListenerDecl { name: "imaps", port: 7073, tls: ListenerTls::Implicit }],
    has_seed: false,
    ..PUT_PROBE_DECL
};

/// The test package with the `Implicit` listener `imaps`, taken as a bound listener.
pub struct FrontProbe;

impl RustPackage for FrontProbe {
    fn decl(&self) -> &'static PackageDecl {
        &FRONT_PROBE_DECL
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> Router {
        Router::new()
    }

    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async move {
            let Some(bound) = cx.take_bound("imaps") else { return Ok(PackageHandle::none()) };
            let listener =
                secure::serve(bound).map_err(|error| PackageError { code: "fbfrontprobe_listener", message: error.to_string() })?;
            Ok(PackageHandle::new(move || {
                Box::pin(async move {
                    listener.stop(ferrobase_listen::DEFAULT_GRACE).await;
                })
            }))
        })
    }
}

/// The declaration of `fbclient`: a package with client parts in the companion npm package `@ferrobase/fbclient-client`
/// (plan 4e, ruling 40). Its secret `token` is required and has no value in the tests, so the package is inactive: its
/// client parts still mount (ruling 60). It has no seed.
pub const CLIENT_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbclient",
    description: "The client parts of this package are in a companion npm package, to test the mount of a Rust package",
    config: &[KeyDecl {
        key: "greeting",
        key_type: ConfigType::String,
        default: Some("\"hello\""),
        description: "The text that the help topic of the package shows",
    }],
    secrets: &[KeyDecl {
        key: "token",
        key_type: ConfigType::String,
        default: None,
        description: "The secret that makes the package active",
    }],
    required: &["token"],
    has_seed: false,
    client: Some(ClientDecl {
        npm: "@ferrobase/fbclient-client",
        routes: Some("routes"),
        public_routes: None,
        help: Some("help"),
        nav: Some(NavDecl { label: "Test", icon: "flask", order: 99 }),
        settings: &[SettingsDecl { id: "main", label: "Main", component: "settings/main" }],
        native_modules: &[],
        help_tokens: &[HelpTokenDecl { name: "fbclient-greeting", setting: "greeting" }],
    }),
    ..PUT_PROBE_DECL
};

/// The declaration of `fbstartprobe`: a package whose `start` writes the row [`START_ROW`] of `fbtest/items` through
/// `system()`, to test that a data handle can write while the Rust packages start (plan dav-1b, fix round 1 of Task 7).
pub const START_PROBE_DECL: PackageDecl = PackageDecl {
    name: "fbstartprobe",
    description: "The start of this package writes a row, to test a write of a data handle in the start",
    has_seed: false,
    ..PUT_PROBE_DECL
};

/// The row of `fbtest/items` that `fbstartprobe` writes at each start.
pub const START_ROW: &str = "01KSTARTPR0BE0000000000000";

/// The rows that `fbserialprobe` puts.
pub const SERIAL_ROWS: usize = 40;

/// The row that `fbputprobe` puts and its test makes: a row of a user, which no seed owns.
pub const USER_ROW: &str = "user-row-1";

fn check_echo(value: &Value) -> Result<(), ValueFault> {
    let Some(object) = value.as_object() else {
        return Err(ValueFault::new("$", "is not an object"));
    };
    match object.get("text") {
        Some(Value::String(_)) => Ok(()),
        _ => Err(ValueFault::new("$.text", "is not a text")),
    }
}

fn check_label(value: &Value) -> Result<(), ValueFault> {
    match value.as_str() {
        Some(text) if (1..=MAX_TEXT_BYTES).contains(&text.len()) => Ok(()),
        _ => Err(ValueFault::new("$", "is not a text of 1 to 64 bytes")),
    }
}

/// The test package. Each value has its own gate for `fbtest.slow`, so no state is shared between two starts of an app.
#[derive(Debug, Default)]
pub struct Fbtest {
    gate: Arc<rpc::Gate>,
    probes: Arc<Probes>,
    /// The receiver that the package gives as its typed handle `dyn ItipReceiver` (plan mail-1b, Task 7).
    itip: Arc<itip::Recorder>,
    /// The seam that ends the `GET /api/fbtest/hang` requests that wait: each connection to the listener `greet` of this
    /// value. A test of `test-server` whose reset holds the slot cannot end a hang through HTTP (each request waits behind
    /// the reset), and `greet` is a listener of the package, outside the slot.
    hang_end: Arc<tokio::sync::Notify>,
}

impl Fbtest {
    /// What a test reads from the work that the functions detached.
    #[must_use]
    pub fn probes(&self) -> Arc<Probes> {
        self.probes.clone()
    }
}

impl RustPackage for Fbtest {
    fn decl(&self) -> &'static PackageDecl {
        &DECL
    }

    fn functions(&self) -> Vec<RustFunction> {
        rpc::functions(&self.gate, &self.probes)
    }

    fn channels(&self) -> Vec<ferrobase_packages::package_channels::RustChannel> {
        channels::channels()
    }

    fn yjs_triggers(&self) -> Vec<ferrobase_packages::package_yjs::RustYjsTrigger> {
        yjs::triggers()
    }

    fn router(&self, cx: &Arc<PackageContext>) -> Router {
        let hang_end = self.hang_end.clone();
        Router::new()
            .route("/api/fbtest/state", get(state))
            .route("/api/fbtest/tokens", axum::routing::post(add_token))
            .route("/api/fbtest/claim", axum::routing::post(claim))
            .route("/api/fbtest/verify-name", get(verify_name))
            .route("/api/fbtest/echo", get(echo))
            .route("/api/fbtest/labels", get(labels))
            .route("/api/fbtest/convert-text", axum::routing::post(convert_text))
            .route("/api/fbtest/yjs/apply", axum::routing::post(yjs::apply))
            .route("/api/fbtest/data/write", axum::routing::post(data::write))
            .route("/api/fbtest/data/can", axum::routing::post(data::can))
            .route("/api/fbtest/data/get", get(data::get))
            .route("/api/fbtest/data/find", get(data::find))
            .route("/api/fbtest/hang", get(move || hang(hang_end)))
            .route("/.well-known/fbtest", get(well_known))
            .route("/.well-known/fbtest/{*rest}", get(well_known))
            .route("/api/fbtest/param/{name}", get(param))
            .route("/.well-known/fbtest/param/{name}", get(param))
            .with_state(cx.clone())
            .merge(basic::routes(cx))
            .merge(bearer::routes(cx))
            .merge(channels::routes(cx))
            .merge(routing::routes(cx))
            .merge(keys::routes(cx))
            .merge(users::routes(cx))
            .merge(push::routes(cx))
            .merge(follow::routes(cx))
            .merge(itip::routes(&self.itip))
    }

    fn handles(&self, _cx: &Arc<PackageContext>) -> PackageHandles {
        PackageHandles::default().with::<dyn ItipReceiver>(self.itip.clone())
    }

    fn guard(&self, _cx: &Arc<PackageContext>) -> Option<Arc<dyn ferrobase_packages::package_guard::RustGuard>> {
        Some(Arc::new(guard::TitleGuard))
    }

    fn claimed_paths(&self, pool: &PackagePool) -> Vec<SharedPath> {
        routing::claims(pool)
    }

    fn registry_types(&self) -> Option<&'static str> {
        Some(include_str!("../fbtest-registries.d.ts"))
    }

    fn seed(&self, cx: SeedContext) -> Option<PackageFuture<'static, Result<(), PackageError>>> {
        Some(Box::pin(seed_fbtest(cx)))
    }

    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        let hang_end = self.hang_end.clone();
        Box::pin(async move {
            let greeting = cx.setting("greeting").and_then(Value::as_str).unwrap_or_default().to_string();
            let listen_fault = |error: ferrobase_listen::ListenError| PackageError { code: "fbtest_listener", message: error.to_string() };
            let mut task = match cx.take_listener("greet") {
                Some(socket) => {
                    let fault = |error: std::io::Error| PackageError { code: "fbtest_listener", message: error.to_string() };
                    socket.set_nonblocking(true).map_err(fault)?;
                    let listener = tokio::net::TcpListener::from_std(socket).map_err(fault)?;
                    Some(AbortOnDrop(ferrobase_spawn::spawn(greet(listener, greeting.clone(), hang_end).instrument(cx.span()))))
                }
                None => None,
            };
            // In an org of a shard, `greet` is a bound listener with the source of the shard (plan 9-1, ruling 20).
            let greet_bound = match cx.take_bound("greet") {
                Some(bound) => {
                    let (_never, stop) = tokio::sync::watch::channel(false);
                    let greet = Arc::new(Greet { line: format!("{greeting}\r\n") });
                    Some(bound.serve(ferrobase_listen::ListenLimits::mail(), greet, stop).map_err(listen_fault)?)
                }
                None => None,
            };
            let secure = match cx.take_bound("secure") {
                Some(bound) => Some(secure::serve(bound).map_err(listen_fault)?),
                None => None,
            };
            let listeners: Vec<ferrobase_listen::Listener> = greet_bound.into_iter().chain(secure).collect();
            if task.is_none() && listeners.is_empty() {
                return Ok(PackageHandle::none());
            }
            Ok(PackageHandle::new(move || {
                Box::pin(async move {
                    if let Some(task) = &mut task {
                        task.0.abort();
                        // The task ends by the abort; its result is a cancellation.
                        let _ = (&mut task.0).await;
                    }
                    for listener in listeners {
                        listener.stop(ferrobase_listen::DEFAULT_GRACE).await;
                    }
                })
            }))
        })
    }

    fn tls_names(&self, settings: &BTreeMap<String, Option<Value>>) -> Vec<String> {
        settings
            .get("tlsName")
            .and_then(Option::as_ref)
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .into_iter()
            .collect()
    }

    fn offboard_before(&self, cx: &mut OffboardContext<'_, '_>) -> Result<OffboardCounts, OffboardError> {
        Ok(offboard_counts(cx, "before"))
    }

    fn offboard(&self, cx: &mut OffboardContext<'_, '_>) -> Result<OffboardCounts, OffboardError> {
        Ok(offboard_counts(cx, "main"))
    }
}

/// The option of a user delete that makes each offboard step of fbtest give one count (plan offboard, Task 4).
pub const OFFBOARD_COUNTS_OPTION: &str = "fbtestCounts";

/// The counts of an offboard step of fbtest: `{ <key>: 1 }` when the delete has the option [`OFFBOARD_COUNTS_OPTION`]
/// `true`, so that a test of the binary sees that the server runs the steps of a started package. With no such option
/// the step does nothing, as the default step: the other tests that delete a user with fbtest installed see no count.
fn offboard_counts(cx: &OffboardContext<'_, '_>, key: &str) -> OffboardCounts {
    if cx.options().get(OFFBOARD_COUNTS_OPTION) == Some(&Value::Bool(true)) {
        OffboardCounts::from([(key.to_string(), 1)])
    } else {
        OffboardCounts::new()
    }
}

/// The test package whose start always fails.
pub struct FailProbe;

impl RustPackage for FailProbe {
    fn decl(&self) -> &'static PackageDecl {
        &FAIL_PROBE_DECL
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> Router {
        Router::new()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Err(PackageError { code: "fbfailprobe_start", message: "the probe never starts".to_string() }) })
    }
}

/// The statement of a put: an `INSERT` for a new row, an `UPDATE` of its title for a row that exists (static texts).
fn put_item(tx: &rusqlite::Transaction<'_>, exists: bool, id: &str, title: &str) -> Result<(), WriteError> {
    let sql =
        if exists { "UPDATE fbtest_items SET title = ?2 WHERE id = ?1" } else { "INSERT INTO fbtest_items (id, title) VALUES (?1, ?2)" };
    tx.execute(sql, [id, title]).map(drop).map_err(|error| WriteError::Storage(error.to_string()))
}

fn seed_error(error: &WriteError) -> PackageError {
    PackageError { code: error.code(), message: error.to_string() }
}

/// The id of a keyed row of the seed (`ctx.id(key)`): a key that the seed writes is always valid.
fn keyed(cx: &SeedContext, key: &str) -> Result<String, PackageError> {
    cx.id(key).ok_or_else(|| PackageError { code: "fbtest_seed_key", message: format!("the key {key} is not an id key") })
}

/// Runs the blocking work of a seed on the blocking pool (`PackageDb` and `SeedContext::put` block their thread).
async fn blocking(work: impl FnOnce() -> Result<(), PackageError> + Send + 'static) -> Result<(), PackageError> {
    ferrobase_spawn::spawn_blocking(work).await.map_err(|error| PackageError { code: "fbtest_seed_join", message: error.to_string() })?
}

/// The seed of `fbtest`: one item through `put` (owned check, write and mark in one transaction) and one token in its private
/// table, which no user can write and the seed writes again at each run.
async fn seed_fbtest(cx: SeedContext) -> Result<(), PackageError> {
    // The anchor of the run, for the test of the accessors (`seed_rust.rs`).
    tracing::info!("fbtest seed clock: day {}, utcOffsetMinutes {}", cx.clock_day(), cx.utc_offset_minutes());
    blocking(move || {
        let item = keyed(&cx, "item-1")?;
        let title = format!("seeded:{}", cx.env().as_str());
        cx.put("fbtest/items", &item.clone(), move |tx, exists| put_item(tx, exists, &item, &title)).map_err(|error| seed_error(&error))?;
        let token = keyed(&cx, "token-1")?;
        cx.db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO _fbtest_tokens (id, value) VALUES (?1, 'seed-token') ON CONFLICT (id) DO UPDATE SET value = excluded.value",
                    [&token],
                )
                .map(drop)
                .map_err(|error| WriteError::Storage(error.to_string()))
            })
            .map_err(|error| seed_error(&error))
    })
    .await
}

/// The seed of `fbputprobe`: its own row first (it passes), then the row of a user (`seed_row_not_seeded`).
async fn seed_put_probe(cx: SeedContext) -> Result<(), PackageError> {
    blocking(move || {
        cx.put("fbtest/items", "probe-row", |tx, exists| put_item(tx, exists, "probe-row", "probe")).map_err(|error| seed_error(&error))?;
        cx.put("fbtest/items", USER_ROW, |tx, exists| put_item(tx, exists, USER_ROW, "clobbered")).map_err(|error| seed_error(&error))
    })
    .await
}

/// The seed of `fbscopeprobe`: a write of `_fbtest_tokens`, a private table of another package.
async fn seed_scope_probe(cx: SeedContext) -> Result<(), PackageError> {
    blocking(move || {
        cx.db()
            .write(|tx| {
                tx.execute("INSERT INTO _fbtest_tokens (id, value) VALUES ('probe', 'probe')", [])
                    .map(drop)
                    .map_err(|error| WriteError::Storage(error.to_string()))
            })
            .map_err(|error| seed_error(&error))
    })
    .await
}

/// A package with no router and no service, whose seed is `seed`.
struct Probe {
    decl: &'static PackageDecl,
    seed: fn(SeedContext) -> PackageFuture<'static, Result<(), PackageError>>,
}

/// The seed-only test package of the row of a user (U5).
pub fn put_probe() -> impl RustPackage {
    Probe { decl: &PUT_PROBE_DECL, seed: |cx| Box::pin(seed_put_probe(cx)) }
}

/// The seed-only test package of the scope (U4).
pub fn scope_probe() -> impl RustPackage {
    Probe { decl: &SCOPE_PROBE_DECL, seed: |cx| Box::pin(seed_scope_probe(cx)) }
}

/// The seed-only test package of the serial place of a Rust seed.
pub fn serial_probe() -> impl RustPackage {
    Probe { decl: &SERIAL_PROBE_DECL, seed: |cx| Box::pin(seed_serial_probe(cx)) }
}

/// The seed-only test package of the end of a Rust seed at its limit.
pub fn stop_probe() -> impl RustPackage {
    Probe { decl: &STOP_PROBE_DECL, seed: |cx| Box::pin(seed_stop_probe(cx)) }
}

/// The seed-only test package of the timer of `seed.limitMs`.
pub fn hang_probe() -> impl RustPackage {
    Probe { decl: &HANG_PROBE_DECL, seed: |cx| Box::pin(seed_hang_probe(cx)) }
}

/// The test package of the client parts of a Rust package: no router, no service, no seed.
pub struct ClientProbe;

impl RustPackage for ClientProbe {
    fn decl(&self) -> &'static PackageDecl {
        &CLIENT_PROBE_DECL
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> Router {
        Router::new()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }
}

/// The test package of a write in `start`: no router, no seed. Its start writes [`START_ROW`] and logs
/// `fbstartprobe_wrote`; a refused write fails the start (`package_start_failed`).
pub struct StartProbe;

impl RustPackage for StartProbe {
    fn decl(&self) -> &'static PackageDecl {
        &START_PROBE_DECL
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> Router {
        Router::new()
    }

    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async move {
            let fault = |message: String| PackageError { code: "fbstartprobe_write", message };
            // `system()` skips the rules of `fbtest/items` (no user may create a row of it). It is safe here: this test
            // package writes one fixed row of its peer at its start, and no request reaches the write.
            let data = cx.system().ok_or_else(|| fault("the binary gave no data parts".to_string()))?;
            let written = ferrobase_spawn::spawn_blocking(move || {
                let title = ferrobase_data::Row::from([("title".to_string(), ferrobase_data::Value::Text("start".to_string()))]);
                match data.get("fbtest/items", START_ROW)? {
                    Some(_) => data.update("fbtest/items", START_ROW, title, None),
                    None => {
                        let mut row = title;
                        row.insert("id".to_string(), ferrobase_data::Value::Text(START_ROW.to_string()));
                        data.insert("fbtest/items", row)
                    }
                }
            })
            .await
            .map_err(|error| fault(error.to_string()))?;
            written.map_err(|error| fault(format!("{}: {error}", error.code())))?;
            tracing::info!("fbstartprobe_wrote {START_ROW}");
            Ok(PackageHandle::none())
        })
    }
}

/// The seed of `fbserialprobe`: for each of `serial-00` to `serial-39`, a user with that name (a record write of `users`,
/// which starts the `after` hooks of a JS package), then the row of `fbtest/items` with that id and a title of a new id and a
/// time of the seed clock.
async fn seed_serial_probe(cx: SeedContext) -> Result<(), PackageError> {
    for number in 0..SERIAL_ROWS {
        let name = format!("serial-{number:02}");
        let args = SeedUserArgs {
            id: None,
            email: format!("{name}@example.test"),
            role: "member".to_string(),
            name: Some(name.clone()),
            username: None,
            superuser: false,
            demo: false,
            password: Some(Zeroizing::new("seed-password".to_string())),
        };
        cx.create_user(args)
            .await
            .map_err(|error| PackageError { code: "fbtest_seed_user", message: format!("{}: {}", error.code, error.message) })?;
        let cx = cx.clone();
        blocking(move || {
            let title = format!("{}:{}", cx.new_id(), cx.now_ms());
            cx.put("fbtest/items", &name.clone(), move |tx, exists| put_item(tx, exists, &name, &title)).map_err(|error| seed_error(&error))
        })
        .await?;
    }
    Ok(())
}

/// The seed of `fbstopprobe`: puts the rows `stop-<n>` on a blocking thread that it does not wait for, until a put fails; then
/// logs `fbstopprobe_stopped` with the count of the puts and the code of the failure. After its first put it tells a run on
/// the test seam of the limit that it meets its limit, and goes on. The seed itself never returns.
async fn seed_stop_probe(cx: SeedContext) -> Result<(), PackageError> {
    drop(ferrobase_spawn::spawn_blocking(move || {
        let mut puts: u64 = 0;
        loop {
            let id = format!("stop-{puts:06}");
            if let Err(error) = cx.put("fbtest/items", &id.clone(), move |tx, exists| put_item(tx, exists, &id, "stop")) {
                tracing::info!("fbstopprobe_stopped: {puts} puts, then {}", error.code());
                return;
            }
            puts += 1;
            #[cfg(feature = "test-support")]
            if puts == 1 {
                cx.at_limit_for_tests();
            }
        }
    }));
    std::future::pending().await
}

/// The seed of `fbhangprobe`: it never returns and writes nothing.
async fn seed_hang_probe(_cx: SeedContext) -> Result<(), PackageError> {
    std::future::pending().await
}

impl RustPackage for Probe {
    fn decl(&self) -> &'static PackageDecl {
        self.decl
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> Router {
        Router::new()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }

    fn seed(&self, cx: SeedContext) -> Option<PackageFuture<'static, Result<(), PackageError>>> {
        Some((self.seed)(cx))
    }
}

/// Aborts its task when it drops: a handle that drops with no `stop` (a later package failed to start) leaves no task.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Writes the greeting to each connection and closes it. Each connection first ends the `hang` requests that wait
/// (`hang_end`), so a client that read the greeting knows that they were told to end.
async fn greet(listener: tokio::net::TcpListener, greeting: String, hang_end: Arc<tokio::sync::Notify>) {
    let line = format!("{greeting}\r\n");
    loop {
        let (mut stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "the greet listener stopped");
                return;
            }
        };
        hang_end.notify_waiters();
        if let Err(error) = stream.write_all(line.as_bytes()).await {
            tracing::debug!(%error, "a greeting was not written");
            continue;
        }
        if let Err(error) = stream.shutdown().await {
            tracing::debug!(%error, "a connection was not closed clean");
        }
    }
}

/// The protocol of the bound listener `greet` (an org of a shard): it writes the greeting to each connection and closes
/// it, as [`greet`] does on a socket of this process.
struct Greet {
    line: String,
}

impl ferrobase_listen::Handler for Greet {
    fn serve(&self, mut conn: ferrobase_listen::Conn) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let line = self.line.clone();
        Box::pin(async move {
            if let Err(error) = conn.write_all(line.as_bytes()).await {
                tracing::debug!(%error, "a greeting was not written");
                return;
            }
            if let Err(error) = conn.shutdown().await {
                tracing::debug!(%error, "a connection was not closed clean");
            }
        })
    }
}

/// `POST /api/fbtest/claim` with `{kind, value}`: sends a `Claim` of the name to the supervisor of the server (plan 9-1,
/// ruling 22), as a package does when it verifies a domain. A server with no supervisor drops it.
async fn claim(State(cx): State<Arc<PackageContext>>, body: String) -> Response {
    let Ok(body) = ferrobase_json::from_str::<Value>(&body) else {
        return failure(StatusCode::BAD_REQUEST, "fbtest_claim", "the body is not JSON");
    };
    let (Some(kind), Some(value)) = (body["kind"].as_str(), body["value"].as_str()) else {
        return failure(StatusCode::BAD_REQUEST, "fbtest_claim", "the body has no kind and value texts");
    };
    cx.supervisor().send(SupervisorEvent::Claim { kind: kind.to_string(), value: value.to_string() });
    Json(json!({ "sent": true })).into_response()
}

/// `GET /api/fbtest/verify-name`: `{verifyName}`, the value of the core key `supervisor.verifyName` that the package sees
/// (plan 9-3, Q9), or `null`.
async fn verify_name(State(cx): State<Arc<PackageContext>>) -> Response {
    Json(json!({ "verifyName": cx.verify_name() })).into_response()
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

fn storage_failure(message: &str) -> Response {
    tracing::warn!(error = message, "a database call of fbtest failed");
    failure(StatusCode::INTERNAL_SERVER_ERROR, "fbtest_storage", "the database call failed")
}

/// `GET /api/fbtest/hang`: a request that does not end on its own, also after the close of its instance and after its
/// client went away, to test a stop and a reset while a request cannot end. It logs `fbtest_hang_begun` first, so a test
/// knows when it runs. A connection to `greet` of the same package value ends it (`end`): it logs `fbtest_hang_ended`
/// and answers `{"ended": true}`. A hang whose future is dropped before that logs `fbtest_hang_dropped`.
async fn hang(end: Arc<tokio::sync::Notify>) -> Response {
    let ended = end.notified();
    tokio::pin!(ended);
    // Registered before the line, so that a connection to `greet` after the test saw the line is not lost.
    ended.as_mut().enable();
    tracing::info!(event = "fbtest_hang_begun", "a hang request began");
    let mut dropped = HangDropped(true);
    ended.await;
    dropped.0 = false;
    tracing::info!(event = "fbtest_hang_ended", "a hang request ended by its seam");
    Json(json!({ "ended": true })).into_response()
}

/// Logs `fbtest_hang_dropped` at its drop while it holds `true`: the future of a hang was dropped before its seam ended it.
struct HangDropped(bool);

impl Drop for HangDropped {
    fn drop(&mut self) {
        if self.0 {
            tracing::info!(event = "fbtest_hang_dropped", "a hang request was dropped before its seam ended it");
        }
    }
}

async fn state(State(cx): State<Arc<PackageContext>>) -> Response {
    let db = cx.db().clone();
    // The database calls block their thread (`PackageDb`), so they run on the blocking pool.
    let count = ferrobase_spawn::spawn_blocking(move || {
        db.read(|conn| conn.query_row("SELECT count(*) FROM _fbtest_tokens", [], |row| row.get::<_, i64>(0)))
    })
    .await;
    match count {
        Ok(Ok(tokens)) => Json(json!({ "greeting": cx.setting("greeting"), "tokens": tokens })).into_response(),
        Ok(Err(error)) => storage_failure(&error.to_string()),
        Err(error) => storage_failure(&error.to_string()),
    }
}

async fn add_token(State(cx): State<Arc<PackageContext>>, body: String) -> Response {
    if !(1..=MAX_TEXT_BYTES).contains(&body.len()) {
        return failure(StatusCode::BAD_REQUEST, "fbtest_token_invalid", "a token is a text of 1 to 64 bytes");
    }
    let db = cx.db().clone();
    let written = ferrobase_spawn::spawn_blocking(move || {
        db.write(move |tx| match tx.execute("INSERT INTO _fbtest_tokens (id, value) VALUES (?1, ?1)", [&body]) {
            Ok(_) => Ok(true),
            // A refused row leaves the transaction sound: the statement is the unit that failed.
            Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ConstraintViolation => Ok(false),
            Err(error) => Err(WriteError::Storage(error.to_string())),
        })
    })
    .await;
    match written {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => failure(StatusCode::CONFLICT, "fbtest_token_exists", "the token is stored already"),
        Ok(Err(error)) => storage_failure(&error.to_string()),
        Err(error) => storage_failure(&error.to_string()),
    }
}

/// The text of the docx in the body, through the convert service of the context (`PackageContext::convert`).
async fn convert_text(State(cx): State<Arc<PackageContext>>, body: axum::body::Bytes) -> Response {
    let Some(convert) = cx.convert() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "fbtest_no_convert", "the binary gave no convert service");
    };
    match convert.convert().text(body.to_vec(), "docx").await {
        Ok(converted) => converted.text.into_response(),
        Err(error) => failure(StatusCode::BAD_GATEWAY, error.code(), "the conversion failed"),
    }
}

async fn echo(State(cx): State<Arc<PackageContext>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let Some(text) = query.get("text") else {
        return failure(StatusCode::BAD_REQUEST, "fbtest_text_missing", "the query has no text");
    };
    let Some(pool) = cx.pool() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "fbtest_no_pool", "the server code is not ready");
    };
    match pool.call_registry("fbtest.echo", &json!({ "text": text }), None).await {
        Ok(answers) => {
            let rows: Vec<Value> = answers
                .into_iter()
                .map(|answer| {
                    let value = match answer.outcome {
                        EntryOutcome::Answered(value) => value,
                        other => json!({ "error": other.code() }),
                    };
                    json!({ "package": answer.package.to_string(), "answer": value })
                })
                .collect();
            Json(rows).into_response()
        }
        Err(error) => failure(StatusCode::INTERNAL_SERVER_ERROR, error.code(), &error.to_string()),
    }
}

async fn labels(State(cx): State<Arc<PackageContext>>) -> Response {
    let Some(pool) = cx.pool() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "fbtest_no_pool", "the server code is not ready");
    };
    match pool.registry_data("fbtest.labels") {
        Ok(values) => {
            let rows: Vec<Value> =
                values.into_iter().map(|entry| json!({ "package": entry.package.to_string(), "value": entry.value })).collect();
            Json(rows).into_response()
        }
        Err(error) => failure(StatusCode::INTERNAL_SERVER_ERROR, error.code(), &error.to_string()),
    }
}

async fn well_known() -> &'static str {
    "fbtest"
}

/// The path parameter `name`, the route that this router matched, and whether the request has its peer address. A test
/// reads that the core gives the package router no route parameter and no matched path of an outer route.
async fn param(Path(name): Path<String>, matched: MatchedPath, request: Request) -> Json<Value> {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>().is_some();
    Json(json!({ "name": name, "matched": matched.as_str(), "peer": peer }))
}
