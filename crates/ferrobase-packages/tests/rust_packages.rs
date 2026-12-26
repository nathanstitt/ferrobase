//! The list of Rust packages and the context that the binary gives one (plan 4b, Task 4).
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use ferrobase_auth::app_passwords::BasicProtocol;
use ferrobase_auth::basic::BasicRefusal;
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{
    Authority, CollectionName, Database, NoServerCode, Op, Options, PackageAccess, PackageName, Peers, Schema, Value as DataValue, test_id,
    test_user,
};
use ferrobase_js::channels::RowCan;
use ferrobase_js::rpc::FunctionScope;
use ferrobase_js::{ClientAddress, PackageSecretError, PackageSecrets, RouteIdentity, RouteScopes};
use ferrobase_listen::{ConnThrottle, TlsMode};
use ferrobase_packages::itip::{ItipIncoming, ItipOutgoing, ItipReceiver, ItipRefusal, ItipStatus, ItipTransport};
use ferrobase_packages::package_auth::PackageAuth;
use ferrobase_packages::package_channels::{RustChannel, RustChannelRule, check_channels};
use ferrobase_packages::package_rpc::{CallRecord, RustCall, RustFunction, RustRpcError, check_functions};
use ferrobase_packages::peer_handles::{HandleTable, PackageHandles};
use ferrobase_packages::rust::{CapabilitiesDecl, PackageDecl};
use ferrobase_packages::rust_package::{
    BoundListener, PackageContext, PackageError, PackageFuture, PackageHandle, PackagePool, RustPackage, RustPackages,
};
use ferrobase_packages::{Supervisor, SupervisorEvent};
use serde_json::json;
use zeroize::Zeroizing;

const DEMO: PackageDecl = PackageDecl {
    name: "demo",
    version: "1.0.0",
    crate_name: "demo-crate",
    description: "A demo package",
    peer_versions: &[],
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
    capabilities: CapabilitiesDecl { fetch: &[], sql: false },
    has_seed: false,
    client: None,
    wrapped_tables: &[],
    audit: &[],
};

struct Demo;

impl RustPackage for Demo {
    fn decl(&self) -> &'static PackageDecl {
        &DEMO
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
        axum::Router::new()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }
}

fn demo() -> Arc<dyn RustPackage> {
    Arc::new(Demo)
}

#[test]
fn the_list_refuses_a_name_twice() {
    let error = RustPackages::new(vec![demo(), demo()]).err().expect("a name two times is refused");
    assert_eq!(error.code, "manifest_name");

    let list = RustPackages::new(vec![demo()]).expect("one passes");
    assert!(list.find("demo").is_some());
    assert!(list.find("other").is_none());
    assert_eq!(list.names().collect::<Vec<_>>(), ["demo"]);
    assert_eq!(list.without("demo").names().count(), 0);
    assert_eq!(list.names().count(), 1, "without gives a copy");
}

const NEEDY: PackageDecl = PackageDecl { name: "needy", crate_name: "needy-crate", peer_versions: &[("demo", "*")], ..DEMO };

struct Needy;

impl RustPackage for Needy {
    fn decl(&self) -> &'static PackageDecl {
        &NEEDY
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
        axum::Router::new()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }
}

/// Spec 9.2: a Rust package depends on Rust packages of the binary only.
#[test]
fn a_peer_of_a_rust_package_is_a_rust_package_of_the_list() {
    let error = RustPackages::new(vec![Arc::new(Needy)]).err().expect("a peer that the list lacks is refused");
    assert_eq!((error.code, error.field.as_str()), ("manifest_peers", "peerVersions.demo"), "{error}");
    assert!(error.message.contains("demo"), "{error}");

    // The twin: the peer is in the list, in either order.
    for list in [vec![demo(), Arc::new(Needy) as Arc<dyn RustPackage>], vec![Arc::new(Needy), demo()]] {
        let list = RustPackages::new(list).expect("the peer is a Rust package of the list");
        assert_eq!(list.names().count(), 2);
    }
}

struct Secrets;

impl PackageSecrets for Secrets {
    fn get(&self, package: &PackageName, key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        match (package.as_str(), key) {
            ("demo", "token") => Ok(Some(Zeroizing::new("t".to_string()))),
            ("demo", "gone") => Err(PackageSecretError::Unavailable("the store is closed".to_string())),
            _ => Ok(None),
        }
    }
}

#[test]
fn a_context_gives_its_parts() {
    let dir = ferrobase_testlog::private_tempdir();
    let database = Database::open(&dir.path().join("data"), Schema::default(), Options::default()).expect("open");
    let package = PackageName::parse("demo").expect("name");
    let scope = PackageScope {
        package: package.clone(),
        private_tables: Default::default(),
        access: Arc::new(PackageAccess::new(BTreeMap::new())),
    };
    let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = socket.local_addr().expect("addr").port();
    let cx = PackageContext::new(
        package.clone(),
        PackageDb::new(Arc::new(database), scope),
        Arc::new(|| None),
        BTreeMap::from([("greeting".to_string(), Some(json!("hi"))), ("x".to_string(), None)]),
        Arc::new(Secrets),
        BTreeMap::from([("greet".to_string(), socket)]),
    );

    assert_eq!(cx.package(), &package);
    assert_eq!(cx.setting("greeting"), Some(&json!("hi")));
    assert_eq!(cx.setting("x"), None, "a key with no value");
    assert_eq!(cx.setting("nope"), None, "an unknown key");
    assert_eq!(cx.secret("token").expect("secret").as_deref().map(String::as_str), Some("t"));
    assert!(cx.secret("other").expect("secret").is_none());
    assert_eq!(cx.secret("gone").expect_err("unavailable"), PackageSecretError::Unavailable("the store is closed".to_string()));
    assert!(cx.pool().is_none());

    let taken = cx.take_listener("greet").expect("the socket the first time");
    assert_eq!(taken.local_addr().expect("addr").port(), port);
    assert!(cx.take_listener("greet").is_none(), "the socket is given one time");
    assert!(cx.take_listener("other").is_none());
}

/// A context of the package `name` over the one store `Secrets`.
fn context_of(name: &str, dir: &tempfile::TempDir) -> PackageContext {
    let database = Database::open(&dir.path().join(name), Schema::default(), Options::default()).expect("open");
    let package = PackageName::parse(name).expect("name");
    let scope = PackageScope {
        package: package.clone(),
        private_tables: Default::default(),
        access: Arc::new(PackageAccess::new(BTreeMap::new())),
    };
    PackageContext::new(
        package,
        PackageDb::new(Arc::new(database), scope),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(Secrets),
        BTreeMap::new(),
    )
}

/// K5 (plan dav-1c, ruling 4): a package that does not override `claimed_paths` claims no path.
#[test]
fn the_default_claims_nothing() {
    let settings = ferrobase_js::PoolSettings {
        write_runtimes: 2,
        shared_threads: 0,
        server_sessions: ferrobase_js::default_server_sessions(2),
        ..ferrobase_js::PoolSettings::default()
    };
    let pool = ferrobase_js::Pool::start(ferrobase_js::Bundle::empty(), Arc::new(Schema::default()), settings).expect("the pool starts");
    let claims = Demo.claimed_paths(&PackagePool::of(pool, HandleTable::default()));
    assert!(claims.is_empty());
}

/// The key of a pool (plan dav-2, Task 6 fix round 1): two handles of one pool have the same key; another pool, which
/// also counts its generations from 0, has another key.
#[test]
fn a_pool_key_names_one_pool() {
    let start = || {
        let settings = ferrobase_js::PoolSettings {
            write_runtimes: 2,
            shared_threads: 0,
            server_sessions: ferrobase_js::default_server_sessions(2),
            ..ferrobase_js::PoolSettings::default()
        };
        ferrobase_js::Pool::start(ferrobase_js::Bundle::empty(), Arc::new(Schema::default()), settings).expect("the pool starts")
    };
    let (first, second) = (start(), start());
    let (one, again, other) = (
        PackagePool::of(first.clone(), HandleTable::default()),
        PackagePool::of(first, HandleTable::default()),
        PackagePool::of(second, HandleTable::default()),
    );
    assert!(one.pool_key().same(&again.pool_key()), "the same pool");
    assert_eq!(one.generation(), other.generation(), "both pools are at their first generation");
    assert!(!one.pool_key().same(&other.pool_key()), "another pool");
}

const TYPED_LABELS: ferrobase_js::RegistryDecl = ferrobase_js::RegistryDecl {
    name: "typed.labels",
    form: ferrobase_js::RegistryForm::Data,
    cardinality: ferrobase_js::Cardinality::Many,
    check: |_| Ok(()),
    limit: std::time::Duration::ZERO,
    max_entries: 4,
    failure: "a data entry is never called",
};

const TYPED: PackageDecl = PackageDecl { name: "typed", crate_name: "typed-crate", registries: &[TYPED_LABELS], ..DEMO };

/// A package with the registry `typed.labels` and the registry types `text`.
struct Typed(&'static str);

impl RustPackage for Typed {
    fn decl(&self) -> &'static PackageDecl {
        &TYPED
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
        axum::Router::new()
    }

    fn registry_types(&self) -> Option<&'static str> {
        Some(self.0)
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }
}

const GOOD_TYPES: &str = "// The registries of the test package typed.\ndeclare module 'ferrobase:server' {\n    interface Registries {\n        'typed.labels': string\n    }\n}\n";

/// The code that `RustPackages::new` gives for the types text `text`.
fn code_of(text: &'static str) -> Option<&'static str> {
    RustPackages::new(vec![Arc::new(Typed(text))]).err().map(|error| error.code)
}

/// T3 (plan dav-1c, ruling 13): `RustPackages::new` refuses a registry types text of the wrong form, or one that names a
/// registry that the decl does not have.
#[test]
fn a_wrong_types_text_is_refused() {
    // The twin: the right text passes.
    assert_eq!(code_of(GOOD_TYPES), None);
    assert_eq!(code_of("declare module 'ferrobase:server' {\n    interface Registries {\n    }\n}\n"), None);

    let other_module = "declare module 'other:module' {\n    interface Registries {\n        'typed.labels': string\n    }\n}\n";
    assert_eq!(code_of(other_module), Some("manifest_registry_types"));
    assert_eq!(code_of("interface Registries {\n    'typed.labels': string\n}\n"), Some("manifest_registry_types"));

    let foreign = "declare module 'ferrobase:server' {\n    interface Registries {\n        'other.thing': string\n    }\n}\n";
    assert_eq!(code_of(foreign), Some("manifest_registry_types"));

    let no_interface = "declare module 'ferrobase:server' {\n    interface Other {\n        'typed.labels': string\n    }\n}\n";
    assert_eq!(code_of(no_interface), Some("manifest_registry_types"));

    // A second `Registries` block that names another registry is refused; the twin: a closing text with comments and
    // blank lines after the interface passes.
    let second_block = "declare module 'ferrobase:server' {\n    interface Registries {\n        'typed.labels': string\n    }\n    interface Registries {\n        'other.reg': string\n    }\n}\n";
    assert_eq!(code_of(second_block), Some("manifest_registry_types"));
    let quiet_tail = "declare module 'ferrobase:server' {\n    interface Registries {\n        'typed.labels': string\n    }\n\n    // end\n}\n\n// done\n";
    assert_eq!(code_of(quiet_tail), None);

    // The closing `}` of the `declare module` block is required.
    let open_module = "declare module 'ferrobase:server' {\n    interface Registries {\n        'typed.labels': string\n    }\n";
    assert_eq!(code_of(open_module), Some("manifest_registry_types"));

    let error = RustPackages::new(vec![Arc::new(Typed(foreign))]).err().expect("refused");
    assert_eq!((error.package.as_str(), error.field.as_str()), ("typed", "registryTypes"));
    assert!(error.message.contains("other.thing"), "{}", error.message);
}

/// A package reads its own secrets only: the context names its own package in each read, and the pool gives no reader of
/// the secrets of the packages to a package (`Pool::package_secrets` is not public).
#[test]
fn a_context_reads_the_secrets_of_its_own_package_only() {
    let dir = ferrobase_testlog::private_tempdir();
    let demo = context_of("demo", &dir);
    let other = context_of("other", &dir);
    assert_eq!(demo.secret("token").expect("secret").as_deref().map(String::as_str), Some("t"));
    assert!(other.secret("token").expect("secret").is_none(), "the key of demo is not a key of other");
}

/// K5 (plan dav-1a, Task 6): a context that the binary made with no auth has no handle. The twin gives the handle, and the
/// handle runs the Basic check of its `Auth`: a name that no user has is `Invalid`.
#[tokio::test]
async fn a_context_with_no_auth_gives_none() {
    let dir = ferrobase_testlog::private_tempdir();
    let bare = context_of("demo", &dir);
    assert!(bare.auth().is_none(), "no auth was given");

    let auth = ferrobase_auth::test_support::TestAuth::start(ferrobase_auth::test_support::SettingsPatch::default()).await;
    let with = context_of("other", &dir).with_auth(PackageAuth::new(auth.auth().clone()));
    let handle = with.auth().expect("the handle");
    let peer = std::net::IpAddr::from([127, 0, 0, 1]);
    let refused = handle.verify_basic("nobody@example.test", "a password of no user", BasicProtocol::Dav, peer).await;
    assert_eq!(refused, Err(BasicRefusal::Invalid));
}

/// C1 `no_key_handles_without_auth` (plan mail-1b, Task 3): a context with no `with_seal` and no `with_mac` gives no key
/// handle; its clock is the clock of its database (a test clock at 1000 gives 1000).
#[test]
fn no_key_handles_without_auth() {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { clock: Arc::new(ferrobase_data::TestClock::at(1000)), ..Options::default() };
    let database = Database::open(&dir.path().join("clocked"), Schema::default(), options).expect("open");
    let package = PackageName::parse("demo").expect("name");
    let scope = PackageScope {
        package: package.clone(),
        private_tables: Default::default(),
        access: Arc::new(PackageAccess::new(BTreeMap::new())),
    };
    let cx = PackageContext::new(
        package,
        PackageDb::new(Arc::new(database), scope),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(Secrets),
        BTreeMap::new(),
    );
    assert!(cx.seal().is_none(), "no seal handle was given");
    assert!(cx.mac().is_none(), "no keyed hash handle was given");
    assert!(cx.users().is_none(), "no users handle was given (Task 4)");
    assert_eq!(cx.clock().now_ms(), 1000, "the clock of the database");
    assert_eq!(cx.db().clock().now_ms(), 1000, "PackageDb::clock is the clock of the database");
}

/// A push service that sends nothing, for the handle of a context.
struct NoPush;

impl ferrobase_js::push::AppPush for NoPush {
    fn send(&self, _request: ferrobase_js::push::AppPushRequest) -> ferrobase_js::push::AppPushFuture {
        Box::pin(async { Ok(ferrobase_js::push::AppPushCounts { sent: 0, failed: 0, disabled: 0, devices: Vec::new() }) })
    }

    fn remove(&self, _target: ferrobase_js::push::AppPushTarget) -> ferrobase_js::push::AppPushRemoveFuture {
        Box::pin(async { Ok(0) })
    }
}

/// P3 `no_push_without_the_service` (plan mail-1b, Task 5): a context with no `with_push` has no push handle; the twin: a
/// context with one gives it.
#[test]
fn no_push_without_the_service() {
    let dir = ferrobase_testlog::private_tempdir();
    assert!(context_of("nopush", &dir).push().is_none(), "no push handle was given");
    let handle = ferrobase_packages::package_handles::PackagePush::new(Arc::new(NoPush));
    assert!(context_of("withpush", &dir).with_push(handle).push().is_some(), "the twin: a given handle is there");
}

struct Admit;

impl ConnThrottle for Admit {
    fn admit(&self, _peer: SocketAddr) -> bool {
        true
    }
}

fn bound(mode: TlsMode) -> BoundListener {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    BoundListener { sockets: vec![socket], accepts: Vec::new(), mode, tls: None, throttle: Arc::new(Admit) }
}

/// A supervisor that keeps each event.
#[derive(Default)]
struct Kept(std::sync::Mutex<Vec<SupervisorEvent>>);

impl Supervisor for Kept {
    fn send(&self, event: SupervisorEvent) {
        self.0.lock().expect("lock").push(event);
    }
}

/// Plan 9-1, ruling 22: a context sends its events to the supervisor that the binary gives, in order; a context with
/// none (`serve`) drops them.
#[test]
fn the_events_of_a_context_go_to_its_supervisor() {
    let dir = ferrobase_testlog::private_tempdir();
    let kept = Arc::new(Kept::default());
    let cx = context_of("demo", &dir).with_supervisor(kept.clone());
    let claim = SupervisorEvent::Claim { kind: "mail-domain".to_string(), value: "a.example".to_string() };
    let release = SupervisorEvent::Release { kind: "mail-domain".to_string(), value: "a.example".to_string() };
    cx.supervisor().send(claim.clone());
    cx.supervisor().send(release.clone());
    assert_eq!(*kept.0.lock().expect("lock"), vec![claim.clone(), release]);
    // The twin: a context with no supervisor sends to none, and the kept list does not change.
    context_of("other", &dir).supervisor().send(claim);
    assert_eq!(kept.0.lock().expect("lock").len(), 2);
}

/// K1: a bound listener is given one time with its mode, and only `take_bound` reaches a TLS bind.
#[test]
fn a_bound_listener_is_taken_one_time() {
    let dir = ferrobase_testlog::private_tempdir();
    let greet = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let greet_port = greet.local_addr().expect("addr").port();
    let cx = context_of("demo", &dir).with_bound(BTreeMap::from([("smtp".to_string(), bound(TlsMode::StartTls))]));
    // The twin: a plain bind is in the map of `take_listener`.
    let listeners = BTreeMap::from([("greet".to_string(), greet)]);
    let plain = PackageContext::new(
        PackageName::parse("demo").expect("name"),
        cx_db(&dir, "plain"),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(Secrets),
        listeners,
    );

    assert!(cx.take_listener("smtp").is_none(), "a TLS bind is not a plain socket");
    let taken = cx.take_bound("smtp").expect("the bound listener the first time");
    assert_eq!(taken.mode, TlsMode::StartTls);
    assert_eq!(taken.sockets.len(), 1);
    assert!(taken.tls.is_none());
    assert!(cx.take_bound("smtp").is_none(), "the listener is given one time");
    assert!(cx.take_bound("other").is_none());

    assert!(plain.take_bound("greet").is_none(), "a plain bind is not a bound listener");
    let socket = plain.take_listener("greet").expect("the plain socket");
    assert_eq!(socket.local_addr().expect("addr").port(), greet_port);
    assert!(plain.take_listener("greet").is_none());
}

fn cx_db(dir: &tempfile::TempDir, name: &str) -> PackageDb {
    let database = Database::open(&dir.path().join(name), Schema::default(), Options::default()).expect("open");
    let scope = PackageScope {
        package: PackageName::parse("demo").expect("name"),
        private_tables: Default::default(),
        access: Arc::new(PackageAccess::new(BTreeMap::new())),
    };
    PackageDb::new(Arc::new(database), scope)
}

const NAMED: PackageDecl = PackageDecl { name: "named", crate_name: "named-crate", ..DEMO };

struct Named;

impl RustPackage for Named {
    fn decl(&self) -> &'static PackageDecl {
        &NAMED
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
        axum::Router::new()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }

    fn tls_names(&self, settings: &BTreeMap<String, Option<serde_json::Value>>) -> Vec<String> {
        settings.get("hostname").and_then(Option::as_ref).and_then(|value| value.as_str()).map(str::to_string).into_iter().collect()
    }
}

/// K2: a package that does not override `tls_names` has none; one that does gives its names from its settings.
#[test]
fn tls_names_default_to_none() {
    let settings = BTreeMap::from([("hostname".to_string(), Some(json!("mail.example.org")))]);
    assert!(Demo.tls_names(&settings).is_empty());
    assert_eq!(Named.tls_names(&settings), ["mail.example.org"]);
    assert!(Named.tls_names(&BTreeMap::new()).is_empty(), "no setting, no name");
}

/// K3: a context made with no `with_tls` has no names handle.
#[test]
fn no_tls_handle_without_tls() {
    let dir = ferrobase_testlog::private_tempdir();
    assert!(context_of("demo", &dir).tls().is_none());
}

/// A package whose functions have the short names `names`: each function echoes its arguments.
struct Echoes(&'static [&'static str]);

impl RustPackage for Echoes {
    fn decl(&self) -> &'static PackageDecl {
        &DEMO
    }

    fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
        axum::Router::new()
    }

    fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        Box::pin(async { Ok(PackageHandle::none()) })
    }

    fn functions(&self) -> Vec<RustFunction> {
        self.0
            .iter()
            .map(|name| {
                RustFunction::typed(name, FunctionScope::Read, "unknown", "unknown", |_call, args: serde_json::Value| async move {
                    Ok::<serde_json::Value, RustRpcError>(args)
                })
            })
            .collect()
    }
}

/// The code of the refusal of the names of a package with the functions `names`, or `None` when the names pass.
fn refused_names(package: &str, names: &'static [&'static str]) -> Option<&'static str> {
    check_functions(package, &Echoes(names).functions()).err().map(|error| error.code)
}

/// U9: two functions with one name stop the start (`rpc_name_taken`), a name that is no short name is refused, and a name
/// of another package is `rpc_name_package`. The twins: one `echo` passes, and so do the longest name and a name with
/// capitals after the first letter.
#[test]
fn duplicate_and_bad_names_stop_the_start() {
    assert_eq!(refused_names("demo", &["echo", "echo"]), Some("rpc_name_taken"));
    let taken = check_functions("demo", &Echoes(&["echo", "echo"]).functions()).expect_err("refused");
    assert!(taken.message.contains("demo.echo"), "the message names the function: {}", taken.message);
    assert_eq!(refused_names("demo", &["echo", "addNote", "echo"]), Some("rpc_name_taken"), "a repeat that is not next to its twin");

    assert_eq!(refused_names("demo", &["Echo"]), Some("rpc_name_invalid"), "a capital first letter");
    assert_eq!(refused_names("demo", &["1echo"]), Some("rpc_name_invalid"), "a digit first");
    assert_eq!(refused_names("demo", &["echo-it"]), Some("rpc_name_invalid"), "a dash");
    assert_eq!(refused_names("demo", &[""]), Some("rpc_name_invalid"), "no name");
    assert_eq!(
        refused_names("demo", &["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]),
        Some("rpc_name_invalid"),
        "65 characters"
    );
    assert_eq!(refused_names("demo", &["other.echo"]), Some("rpc_name_package"), "the full name of another package");
    assert_eq!(refused_names("demo", &["demo.echo"]), Some("rpc_name_invalid"), "the name of a function is the short name");

    assert_eq!(refused_names("demo", &["echo"]), None, "one echo starts");
    assert_eq!(refused_names("demo", &["echo", "addNote", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]), None);
    assert_eq!(refused_names("demo", &[]), None, "a package with no function");
}

/// A signed-in channel of the short name `name` with the bounds `max_bytes` and `publish_per_second`.
fn channel(name: &'static str, max_bytes: Option<usize>, publish_per_second: Option<u32>) -> RustChannel {
    RustChannel { name, subscribe: RustChannelRule::SignedIn, publish: Some(RustChannelRule::SignedIn), max_bytes, publish_per_second }
}

/// A channel whose subscribe rule is the row rule of `collection`.
fn row_channel(name: &'static str, collection: &'static str, can: RowCan) -> RustChannel {
    RustChannel { name, subscribe: RustChannelRule::Row { collection, can }, publish: None, max_bytes: None, publish_per_second: None }
}

/// The schema of `fbtest` and its access with no peer.
fn fbtest_schema() -> (Schema, PackageAccess) {
    let name = PackageName::parse("fbtest").expect("name");
    let schema =
        Schema::from_compiled(&name, ferrobase_pkg_fbtest::DECL.schema.expect("fbtest has a schema")).expect("the schema of fbtest");
    (schema, PackageAccess::single(name))
}

/// The code of the refusal of the channels `channels` of `fbtest`, or `None` when they pass.
fn refused_channels(channels: &[RustChannel]) -> Option<&'static str> {
    let (schema, access) = fbtest_schema();
    check_channels("fbtest", channels, &schema, &access).err().map(|error| error.code)
}

/// V6: the start checks the channels of a Rust package with the codes of `channels.define` (rulings 17, 20): two `feed`
/// channels are `channel_name_taken`; a `max_bytes` of 65,537 or 0 and a `publish_per_second` of 51 or 0 are `registration`
/// (the code of a bad registration option, fact B4); a row rule of `fbtest/none`, of a package that is not installed, or of
/// an address that does not parse is `registration`; a row rule of a package that is installed and is not a peer is
/// `collection_not_a_peer`; a name of another package is `channel_name_package`, and a name that is no short name is
/// `registration`. The twins: the bounds 65,536 and 50 and 1 start, a row rule of `fbtest/shared` starts, and the channels
/// of `fbtest` start.
#[test]
fn bad_channel_declarations_stop_the_start() {
    assert_eq!(refused_channels(&[channel("feed", None, None), channel("feed", None, None)]), Some("channel_name_taken"));
    let taken = {
        let (schema, access) = fbtest_schema();
        check_channels("fbtest", &[channel("feed", None, None), channel("feed", None, None)], &schema, &access).expect_err("refused")
    };
    assert_eq!(taken.code, "channel_name_taken");
    assert!(taken.message.contains("fbtest.feed"), "the message names the channel: {}", taken.message);
    assert_eq!(
        refused_channels(&[channel("feed", None, None), channel("other", None, None), channel("feed", None, None)]),
        Some("channel_name_taken")
    );

    assert_eq!(refused_channels(&[channel("feed", Some(65_537), None)]), Some("registration"), "max_bytes above 64 KiB");
    assert_eq!(refused_channels(&[channel("feed", Some(0), None)]), Some("registration"), "max_bytes 0");
    assert_eq!(refused_channels(&[channel("feed", None, Some(51))]), Some("registration"), "publish_per_second above 50");
    assert_eq!(refused_channels(&[channel("feed", None, Some(0))]), Some("registration"), "publish_per_second 0");
    assert_eq!(refused_channels(&[channel("feed", Some(65_536), Some(50))]), None, "the largest bounds start");
    assert_eq!(refused_channels(&[channel("feed", Some(1), Some(1))]), None, "the smallest bounds start");

    assert_eq!(refused_channels(&[row_channel("notes", "fbtest/none", RowCan::Read)]), Some("registration"), "no such collection");
    assert_eq!(refused_channels(&[row_channel("notes", "crm/notes", RowCan::Read)]), Some("registration"), "a package not installed");
    assert_eq!(refused_channels(&[row_channel("notes", "not an address", RowCan::Read)]), Some("registration"));
    let publish_row = RustChannel {
        publish: Some(RustChannelRule::Row { collection: "fbtest/none", can: RowCan::Update }),
        ..channel("feed", None, None)
    };
    assert_eq!(refused_channels(&[publish_row]), Some("registration"), "the publish rule is checked too");
    assert_eq!(refused_channels(&[row_channel("notes", "fbtest/shared", RowCan::Read)]), None, "a collection of the schema starts");
    assert_eq!(refused_channels(&[row_channel("notes", "fbtest/items", RowCan::Update)]), None);

    let (schema, _) = fbtest_schema();
    let both = PackageAccess::new(BTreeMap::from([
        (PackageName::parse("fbtest").expect("name"), Default::default()),
        (PackageName::parse("crm").expect("name"), Default::default()),
    ]));
    let peer = check_channels("fbtest", &[row_channel("notes", "crm/notes", RowCan::Read)], &schema, &both).expect_err("refused");
    assert_eq!(peer.code, "collection_not_a_peer", "{}", peer.message);

    assert_eq!(refused_channels(&[channel("other.feed", None, None)]), Some("channel_name_package"));
    // As `channels.define`: the form of the short part is checked before its package.
    assert_eq!(refused_channels(&[channel("other.Bad", None, None)]), Some("registration"), "a bad short part of another package");
    assert_eq!(refused_channels(&[channel("fbtest.feed", None, None)]), Some("registration"), "the name is the short name");
    assert_eq!(refused_channels(&[channel("Feed", None, None)]), Some("registration"));
    assert_eq!(refused_channels(&[channel("", None, None)]), Some("registration"));

    assert_eq!(refused_channels(&ferrobase_pkg_fbtest::Fbtest::default().channels()), None, "the channels of fbtest start");
    assert_eq!(refused_channels(&[]), None, "a package with no channel");
}

/// A receiver of the tests that takes each message.
struct TakeAll;

impl ItipReceiver for TakeAll {
    fn receive(&self, _message: ItipIncoming) -> PackageFuture<'_, Result<(), ItipRefusal>> {
        Box::pin(async { Ok(()) })
    }
}

/// A transport of the tests that sends nothing.
struct SendNone;

impl ItipTransport for SendNone {
    fn send(&self, _message: ItipOutgoing) -> PackageFuture<'_, Vec<(String, ItipStatus)>> {
        Box::pin(async { Vec::new() })
    }
}

/// H1 (ruling 14): a handle is taken by its type. The value of `dyn ItipReceiver` is the same `Arc`; a type that the
/// package does not give is `None`.
#[test]
fn a_handle_is_taken_by_its_type() {
    let receiver: Arc<dyn ItipReceiver> = Arc::new(TakeAll);
    let handles = PackageHandles::default().with::<dyn ItipReceiver>(receiver.clone());

    let taken = handles.get::<dyn ItipReceiver>().expect("the package gives a receiver");
    assert!(Arc::ptr_eq(&taken, &receiver), "the same Arc");
    assert!(handles.get::<dyn ItipTransport>().is_none(), "the package gives no transport");
}

/// H5 (fact B5): an `Arc` of a concrete type and of two `dyn` types each come back as the same `Arc` from one set of
/// handles; a type with no value is `None`.
#[test]
fn a_dyn_handle_round_trips() {
    let concrete = Arc::new(TakeAll);
    let receiver: Arc<dyn ItipReceiver> = Arc::new(TakeAll);
    let transport: Arc<dyn ItipTransport> = Arc::new(SendNone);
    let handles = PackageHandles::default()
        .with::<TakeAll>(concrete.clone())
        .with::<dyn ItipReceiver>(receiver.clone())
        .with::<dyn ItipTransport>(transport.clone());

    assert!(Arc::ptr_eq(&handles.get::<TakeAll>().expect("the concrete value"), &concrete));
    assert!(Arc::ptr_eq(&handles.get::<dyn ItipReceiver>().expect("the receiver"), &receiver));
    assert!(Arc::ptr_eq(&handles.get::<dyn ItipTransport>().expect("the transport"), &transport));
    assert!(handles.get::<SendNone>().is_none(), "a concrete type with no value");
}

/// The table of handles (ruling 14): an entry gives its handles until it is removed; a package with no entry gives `None`.
#[test]
fn the_table_gives_the_handles_of_an_entry_until_it_is_removed() {
    let receiver: Arc<dyn ItipReceiver> = Arc::new(TakeAll);
    let table = HandleTable::default();
    table.insert("dav", PackageHandles::default().with::<dyn ItipReceiver>(receiver.clone()));
    let shared = table.clone();

    let taken = shared.get::<dyn ItipReceiver>("dav").expect("the entry of dav");
    assert!(Arc::ptr_eq(&taken, &receiver), "a clone of the table reads the same entry");
    assert!(shared.get::<dyn ItipReceiver>("mail").is_none(), "no entry for mail");

    assert!(table.remove("dav"), "the entry was there");
    assert!(shared.get::<dyn ItipReceiver>("dav").is_none(), "no handle after the remove");
    assert!(!table.remove("dav"), "the second remove finds no entry");
}

/// `crm/deals`: a user reads the deals that they own.
const DEALS: &str = r#"{"formatVersion":6,"collections":{"deals":{
    "fields":{"owner":{"type":"text","required":true},"title":{"type":"text","required":true}},
    "indexes":[],
    "rules":{"read":{"owner":{"_eq":{"_user":"id"}}},"create":null,"update":null,"delete":null}}}}"#;

/// A context of the package `crm` over a database with one deal of alice, and the database.
fn deals_context(dir: &tempfile::TempDir) -> PackageContext {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("0700");
    let package = PackageName::parse("crm").expect("name");
    let schema = Schema::from_compiled(&package, DEALS).expect("schema");
    let database = Database::open(&dir.path().join("crm"), schema.clone(), Options::default()).expect("open");
    let mut ddl = Vec::new();
    for name in schema.collections.keys() {
        ddl.extend(ferrobase_migrate::create_statements(&schema, &name.table()).expect("ddl"));
    }
    let ddl = ddl.join("\n");
    database.with_writer(move |conn| conn.execute_batch(&ddl)).expect("writer").expect("ddl runs");
    let row = [("id", test_id("d1")), ("owner", test_id("alice")), ("title", "d1".to_string())]
        .into_iter()
        .map(|(key, value)| (key.to_string(), DataValue::Text(value)))
        .collect();
    let collection = CollectionName::parse("crm/deals").expect("collection");
    database.write_as(&Authority::Full, vec![Op::Insert { collection, row }]).expect("the deal");
    let scope = PackageScope {
        package: package.clone(),
        private_tables: Default::default(),
        access: Arc::new(PackageAccess::new(BTreeMap::from([(package.clone(), Peers::default())]))),
    };
    PackageContext::new(
        package,
        PackageDb::new(Arc::new(database), scope),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(Secrets),
        BTreeMap::new(),
    )
}

/// Fix H ruling R9: `CallerDb::get` and `find` of a caller whose token has no `read` scope are `insufficient_scope`, also
/// for a row that the rules show to the caller. The twin: a token with `read` reads the row.
#[tokio::test]
async fn a_write_only_caller_cannot_read_through_call_db() {
    let dir = ferrobase_testlog::private_tempdir();
    let cx = Arc::new(deals_context(&dir));
    let call = |read: bool| {
        let identity = RouteIdentity {
            user: test_user(test_id("alice"), "member"),
            scopes: Some(RouteScopes { read, write: true }),
            mark: None,
            session: None,
            recheck: None,
        };
        RustCall::new(identity, None, "c1".into(), "r1".into(), json!(null), cx.clone(), (CallRecord::new(), Arc::new(NoServerCode)))
    };
    let writer = call(false);
    let found = writer.db().find("crm/deals", json!(null)).await.expect_err("a find needs read");
    assert_eq!(found.code, "insufficient_scope");
    let got = writer.db().get("crm/deals", &test_id("d1")).await.expect_err("a get needs read");
    assert_eq!(got.code, "insufficient_scope");

    let reader = call(true);
    assert_eq!(reader.db().find("crm/deals", json!(null)).await.expect("find").len(), 1);
    assert!(reader.db().get("crm/deals", &test_id("d1")).await.expect("get").is_some());
}

/// G19: a Rust function reads the client address that the server gave its call (`RustCall::client`, as `ctx.client` of a
/// JS function); a call with no socket peer has none.
#[tokio::test]
async fn a_rust_call_gives_the_client_it_was_given() {
    let dir = ferrobase_testlog::private_tempdir();
    let cx = Arc::new(deals_context(&dir));
    let call = |client: Option<ClientAddress>| {
        let identity =
            RouteIdentity { user: test_user(test_id("alice"), "member"), scopes: None, mark: None, session: None, recheck: None };
        RustCall::new(identity, client, "c1".into(), "r1".into(), json!(null), cx.clone(), (CallRecord::new(), Arc::new(NoServerCode)))
    };
    let client = ClientAddress { address: "203.0.113.9".parse().unwrap(), network: "203.0.113.9/32".parse().unwrap() };
    assert_eq!(call(Some(client)).client(), Some(&client));
    assert_eq!(call(None).client(), None);
}
