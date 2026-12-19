//! `listeners.define` at load (plan 3c-2, Task 4, a security task): the checks of a definition (`listener_definition`),
//! the `listen` grant of the bundle at the start and at a swap (`capability_missing`), the load only, and the table hash.
//!
//! Test rules: no sleep, no time bound. A test waits on the load, the swap or an answer (`HANG_GUARD` is a failure path
//! only). `registration_differs` uses `Math.random()` in an option, in a band that `__test.loads()` sets: the load of a
//! call and the load of its thread give two other values by construction.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{Grants, PackageName};
use ferrobase_js::listeners::{
    DEFAULT_IDLE, DEFAULT_MAX_FRAME, DEFAULT_MAX_LINE, MAX_CLOSE_REPLY, MAX_LISTENERS_PER_PACKAGE, MAX_MAX_FRAME, MAX_MAX_LINE,
};
use ferrobase_js::{Bundle, ListenerEntry, ListenerOptions, LoadError, Pool, PoolError, PoolSettings};
use support::{HANG_GUARD, TestTimer, bundle, pool_schema, shared_settings};

const PRELUDE: &str = "import { listeners, jobs } from 'ferrobase:server'\n";

fn notes() -> PackageName {
    PackageName::parse("notes").unwrap()
}

fn settings() -> PoolSettings {
    shared_settings(1, 4)
}

/// The bundle of `code` whose package `notes` has the grants of the app's own code and the `listen` grant for `listen`.
fn granted(code: &str, listen: &[&str]) -> Bundle {
    let mut bundle = bundle(&format!("{PRELUDE}{code}"));
    bundle.grants.set(notes(), Grants { listen: listen.iter().map(ToString::to_string).collect(), ..Grants::app_code() });
    bundle
}

fn start_bundle(bundle: Bundle) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle, Arc::new(pool_schema()), settings(), TestTimer::held())
}

fn start(code: &str, listen: &[&str]) -> Arc<Pool> {
    start_bundle(granted(code, listen)).unwrap_or_else(|error| panic!("the pool did not start: {error}"))
}

/// The code and the message of a refused registration, or a text that says what came instead.
fn refusal_of(result: Result<Arc<Pool>, PoolError>) -> Result<(&'static str, String), String> {
    match result {
        Err(PoolError::Load(LoadError::Registration { code, message, .. })) => Ok((code, message)),
        Err(other) => Err(format!("another error: {other}")),
        Ok(_) => Err("the bundle loaded".to_string()),
    }
}

/// Each name that the tests define, so that a refusal is of the definition and not of the grant.
const ALL_NAMES: &[&str] = &["hello", "a", "Hello"];

fn listener(pool: &Pool, name: &str) -> ListenerEntry {
    pool.registrations().listeners.get(name).cloned().unwrap_or_else(|| panic!("no listener {name}"))
}

/// R1: a good definition loads, with the defaults for each option that it does not give; a definition at each limit
/// loads too (the twin of each case of R2).
#[test]
fn a_good_definition_loads() {
    let pool = start("listeners.define('notes.hello', { port: 7000, onFrame() {} })\n", &["hello"]);
    let table = pool.registrations();
    assert_eq!(table.listeners.len(), 1);
    assert_eq!(
        listener(&pool, "notes.hello"),
        ListenerEntry {
            package: notes(),
            name: "notes.hello".to_string(),
            options: ListenerOptions {
                port: 7000,
                max_line: DEFAULT_MAX_LINE,
                max_frame: DEFAULT_MAX_FRAME,
                idle: DEFAULT_IDLE,
                close_reply: Vec::new(),
                has_connect: false,
            },
            index: 0,
        }
    );
    assert_eq!((DEFAULT_MAX_LINE, DEFAULT_MAX_FRAME, DEFAULT_IDLE), (8192, 1024 * 1024, Duration::from_secs(300)));
    assert_eq!(table.all.len(), 1);
    assert_eq!(table.all[0].kind, ferrobase_js::RegistrationKind::Listener);
    assert_eq!(table.listeners["notes.hello"].short_name(), "hello");

    // Each option at its limit, with `onConnect`; a short name of 32 bytes; 16 listeners of one package.
    let reply = "é".repeat(MAX_CLOSE_REPLY / 2);
    let mut code = format!(
        "listeners.define('notes.hello', {{ port: 65535, maxLine: {MAX_MAX_LINE}, maxFrame: {MAX_MAX_FRAME}, idleMs: 3600000, closeReply: '{reply}', onConnect() {{}}, onFrame() {{}} }})\n\
         listeners.define('notes.a', {{ port: 1, maxLine: 1, maxFrame: 1, idleMs: 1000, onConnect: undefined, onFrame() {{}} }})\n\
         listeners.define('notes.{long}', {{ port: 2, onFrame() {{}} }})\n",
        long = "a".repeat(32)
    );
    for at in 3..MAX_LISTENERS_PER_PACKAGE {
        code.push_str(&format!("listeners.define('notes.l{at}', {{ port: {}, onFrame() {{}} }})\n", 7000 + at));
    }
    let names: Vec<String> = ["hello".to_string(), "a".to_string(), "a".repeat(32)]
        .into_iter()
        .chain((3..MAX_LISTENERS_PER_PACKAGE).map(|at| format!("l{at}")))
        .collect();
    let pool = start(&code, &names.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(pool.registrations().listeners.len(), MAX_LISTENERS_PER_PACKAGE);
    assert_eq!(
        listener(&pool, "notes.hello").options,
        ListenerOptions {
            port: 65535,
            max_line: MAX_MAX_LINE,
            max_frame: MAX_MAX_FRAME,
            idle: Duration::from_secs(3600),
            close_reply: reply.into_bytes(),
            has_connect: true,
        }
    );
    assert_eq!(
        listener(&pool, "notes.a").options,
        ListenerOptions { port: 1, max_line: 1, max_frame: 1, idle: Duration::from_secs(1), close_reply: Vec::new(), has_connect: false }
    );
    assert_eq!(listener(&pool, "notes.l15").index, 15);
}

/// R2: each bad name, handler and option refuses the bundle with `listener_definition` and a message that names the
/// listener and the option. Each case is run, and the test lists each case that did not give its refusal.
#[test]
fn each_bad_option_is_refused() {
    let good = "port: 7000, onFrame() {}";
    let one = |options: &str| format!("listeners.define('notes.hello', {{ {options} }})\n");
    let prefix = "listeners.define: the listener `notes.hello`";
    let seventeen: String =
        (0..=MAX_LISTENERS_PER_PACKAGE).map(|at| format!("listeners.define('notes.l{at}', {{ port: 1, onFrame() {{}} }})\n")).collect();
    let cases: Vec<(String, String)> = vec![
        ("listeners.define(7, { port: 1, onFrame() {} })\n".to_string(), "listeners.define: the name is not a text".to_string()),
        (
            "listeners.define('hello', { port: 1, onFrame() {} })\n".to_string(),
            "listeners.define: the name `hello` is not `<package>.<name>`".to_string(),
        ),
        (
            "listeners.define('crm.hello', { port: 1, onFrame() {} })\n".to_string(),
            "listeners.define: the name `crm.hello` must start with `notes.`, the package of the module that defines it".to_string(),
        ),
        (
            "listeners.define('notes.Hello', { port: 1, onFrame() {} })\n".to_string(),
            "listeners.define: the name `notes.Hello` is not valid: the part after the dot must match ^[a-z][a-z0-9-]{0,31}$".to_string(),
        ),
        (
            format!("listeners.define('notes.{}', {{ port: 1, onFrame() {{}} }})\n", "a".repeat(33)),
            format!(
                "listeners.define: the name `notes.{}` is not valid: the part after the dot must match ^[a-z][a-z0-9-]{{0,31}}$",
                "a".repeat(33)
            ),
        ),
        (
            format!("listeners.define('notes.{}', {{ port: 1, onFrame() {{}} }})\n", "a".repeat(300)),
            "listeners.define: the name is longer than 256 bytes".to_string(),
        ),
        (format!("{}{}", one(good), one(good)), "listeners.define: the listener `notes.hello` is defined twice".to_string()),
        (
            seventeen,
            format!(
                "listeners.define: the listener `notes.l16` is one too many: the package notes defines at most {MAX_LISTENERS_PER_PACKAGE} listeners"
            ),
        ),
        (one("port: 0, onFrame() {}"), format!("{prefix}: port must be a whole number from 1 to 65535")),
        (one("port: 65536, onFrame() {}"), format!("{prefix}: port must be a whole number from 1 to 65535")),
        (one("port: 1.5, onFrame() {}"), format!("{prefix}: port must be a whole number from 1 to 65535")),
        (one("port: '80', onFrame() {}"), format!("{prefix}: port must be a whole number from 1 to 65535")),
        (one("port: NaN, onFrame() {}"), format!("{prefix}: port must be a whole number from 1 to 65535")),
        (one("onFrame() {}"), format!("{prefix}: port must be a whole number from 1 to 65535")),
        (one("port: 1, maxLine: 0, onFrame() {}"), format!("{prefix}: maxLine must be a whole number of bytes from 1 to 65536")),
        (one("port: 1, maxLine: 65537, onFrame() {}"), format!("{prefix}: maxLine must be a whole number of bytes from 1 to 65536")),
        (one("port: 1, maxFrame: 0, onFrame() {}"), format!("{prefix}: maxFrame must be a whole number of bytes from 1 to 8388608")),
        (one("port: 1, maxFrame: 8388609, onFrame() {}"), format!("{prefix}: maxFrame must be a whole number of bytes from 1 to 8388608")),
        (
            one("port: 1, idleMs: 999, onFrame() {}"),
            format!("{prefix}: idleMs must be a whole number of milliseconds from 1000 to 3600000"),
        ),
        (
            one("port: 1, idleMs: 3600001, onFrame() {}"),
            format!("{prefix}: idleMs must be a whole number of milliseconds from 1000 to 3600000"),
        ),
        (
            one(&format!("port: 1, closeReply: '{}', onFrame() {{}}", "é".repeat(MAX_CLOSE_REPLY / 2 + 1))),
            format!("{prefix}: closeReply must be at most 512 bytes of UTF-8"),
        ),
        (
            one(&format!("port: 1, closeReply: '{}', onFrame() {{}}", "x".repeat(300 * 1024))),
            format!("{prefix}: closeReply must be at most 512 bytes of UTF-8"),
        ),
        (one("port: 1, closeReply: 5, onFrame() {}"), format!("{prefix}: closeReply must be a text")),
        (one("port: 1, closeReply: '\\ud800', onFrame() {}"), format!("{prefix}: closeReply must be a text")),
        (one("port: 1, onFrame: 5"), format!("{prefix}: onFrame must be a function")),
        (one("port: 1"), format!("{prefix}: onFrame must be a function")),
        (one("port: 1, onConnect: 5, onFrame() {}"), format!("{prefix}: onConnect must be a function or absent")),
        (one("port: 1, onConnect: null, onFrame() {}"), format!("{prefix}: onConnect must be a function or absent")),
    ];
    let mut grant: Vec<String> = ALL_NAMES.iter().map(ToString::to_string).collect();
    grant.extend((0..=MAX_LISTENERS_PER_PACKAGE).map(|at| format!("l{at}")));
    let grant: Vec<&str> = grant.iter().map(String::as_str).collect();
    let mut missed = Vec::new();
    for (code, message) in &cases {
        match refusal_of(start_bundle(granted(code, &grant))) {
            Ok(("listener_definition", got)) if got == *message => {}
            other => missed.push(format!("{}\n  expected {message}\n  got {other:?}", code.lines().last().unwrap_or_default())),
        }
    }
    assert!(missed.is_empty(), "{} of {} cases did not give their refusal:\n{}", missed.len(), cases.len(), missed.join("\n"));
    // An option that is no data property is refused in JS, before Rust sees it, as for each `ownOption`.
    let accessor = "listeners.define('notes.hello', { port: 1, get onFrame() { return () => {} } })\n";
    match start_bundle(granted(accessor, &["hello"])) {
        Err(error) => assert!(error.to_string().contains("onFrame must be a data property"), "{error}"),
        Ok(_) => panic!("a getter of onFrame loaded"),
    }
    match start_bundle(granted("listeners.define('notes.hello', 7)\n", &["hello"])) {
        Err(error) => assert!(error.to_string().contains("listeners.define: the definition must be an object"), "{error}"),
        Ok(_) => panic!("a definition that is no object loaded"),
    }
}

/// R3: `listeners.define` after the load throws `unavailable_here`, and the table has no listener.
#[test]
fn define_after_load_is_unavailable_here() {
    let pool = start(
        "jobs.define('late', () => { try { listeners.define('notes.late', { port: 1, onFrame() {} }); return 'no throw' } catch (error) { return error.code } })\n",
        &["late"],
    );
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let answer = runtime.block_on(async { tokio::time::timeout(HANG_GUARD, pool.run_for_tests("late", "null")).await.expect("an answer") });
    assert_eq!(answer.unwrap(), "\"unavailable_here\"");
    assert!(pool.registrations().listeners.is_empty());
    // The twin: at the load the same call registers a listener.
    let pool = start("listeners.define('notes.late', { port: 1, onFrame() {} })\n", &["late"]);
    assert_eq!(pool.registrations().listeners.len(), 1);
}

/// R4 (fact B1): a listener whose package has no `listen` grant for it refuses the bundle with `capability_missing`, at
/// the start and at a swap; the grants are those of the bundle that loads. The twin with the grant loads.
#[test]
fn an_ungranted_listener_refuses_the_bundle() {
    let code =
        "listeners.define('notes.hello', { port: 7000, onFrame() {} })\nlisteners.define('notes.other', { port: 7001, onFrame() {} })\n";
    let missing = "listeners.define: the package notes has no `listen` grant for the listener `notes.other`".to_string();
    // No grant: `Bundle::single` gives the app's own code no listener.
    assert_eq!(
        refusal_of(start_bundle(bundle(&format!("{PRELUDE}{code}")))),
        Ok(("capability_missing", "listeners.define: the package notes has no `listen` grant for the listener `notes.hello`".to_string()))
    );
    // A grant of one name is not a grant of another.
    assert_eq!(refusal_of(start_bundle(granted(code, &["hello"]))), Ok(("capability_missing", missing.clone())));
    // A grant of the full name is not a grant of the short name: the grant names the short name.
    assert_eq!(
        refusal_of(start_bundle(granted(code, &["notes.hello", "notes.other"]))),
        Ok(("capability_missing", "listeners.define: the package notes has no `listen` grant for the listener `notes.hello`".to_string()))
    );
    // The grant of another package is no grant of `notes`.
    let mut other = granted(code, &[]);
    other
        .grants
        .set(PackageName::parse("crm").unwrap(), Grants { listen: vec!["hello".to_string(), "other".to_string()], ..Grants::default() });
    assert_eq!(
        refusal_of(start_bundle(other)),
        Ok(("capability_missing", "listeners.define: the package notes has no `listen` grant for the listener `notes.hello`".to_string()))
    );
    // The twin: with both grants the bundle loads.
    let pool = start(code, &["hello", "other"]);
    assert_eq!(pool.registrations().listeners.len(), 2);

    // A swap loads with the grants of its own bundle: a bundle that lost a grant is refused and changes nothing.
    assert_eq!(refusal_of(pool.swap(granted(code, &["hello"])).map(|()| pool.clone())), Ok(("capability_missing", missing)));
    assert_eq!(pool.registrations().listeners.len(), 2);
    let one = "listeners.define('notes.hello', { port: 7000, onFrame() {} })\n";
    pool.swap(granted(one, &["hello"])).unwrap_or_else(|error| panic!("the swap with the grant: {error}"));
    assert_eq!(pool.registrations().listeners.keys().collect::<Vec<_>>(), ["notes.hello"]);
    // A swap that adds a grant can add the listener again.
    pool.swap(granted(code, &["hello", "other"])).unwrap_or_else(|error| panic!("the swap with two grants: {error}"));
    assert_eq!(pool.registrations().listeners.len(), 2);
}

/// R5: the table hash covers a listener: two loads with another `idleMs` give other hashes, the same bundle gives the
/// same hash, and a load that defines an option by `Math.random()` is `registration_differs`.
#[test]
fn the_hash_covers_a_listener() {
    let with_idle = |idle: u32| format!("listeners.define('notes.hello', {{ port: 7000, idleMs: {idle}, onFrame() {{}} }})\n");
    let first = start(&with_idle(1000), &["hello"]).table_hash_for_tests();
    let other = start(&with_idle(2000), &["hello"]).table_hash_for_tests();
    let same = start(&with_idle(1000), &["hello"]).table_hash_for_tests();
    assert_ne!(first, other);
    assert_eq!(first, same);
    // `idleMs` from `Math.random()`: the load of a call gives another value than the load of the thread, so the call
    // ends with `registration_differs`. The loads run in runtimes that share no state, so the difference comes from
    // `__test.loads()` (1, then 2): the value is in the band 1000 * (1 + loads) + [0, 1000), and the two bands do not
    // overlap. The random part stays in each band.
    let random = format!(
        "{PRELUDE}jobs.define('probe', () => 1)\n\
         listeners.define('notes.hello', {{ port: 7000, idleMs: 1000 * (1 + __test.loads()) + Math.floor(Math.random() * 1000), onFrame() {{}} }})\n"
    );
    let (raw, end) = support::call_runtime_end(&random);
    let drawn = raw.iter().find_map(|registration| registration.payload.clone()).unwrap_or_default();
    assert_eq!(
        end,
        ferrobase_js::CallEnd::LoadFailed("registration_differs".to_string()),
        "the options of the thread: {drawn}; the call load draws idleMs in [3000, 4000)"
    );
}
