//! The registration of a route and the route table (docs/plans/2026-12-12-js-runtime-3b.md, rulings 4, 5, 32; Task 11):
//! the pattern (RT1), the match order (RT2, RT3), the percent forms (RT4), the methods (RT5), the trailing slash (RT6),
//! the load (RT7, RT8, RT9) and the options that server code cannot forge (RT10).
//!
//! No sleep, no time bound: the tests start no call.
use crate::support;

use std::collections::BTreeMap;
use std::time::Duration;

use ferrobase_js::{
    Bundle, LoadError, RawRegistration, RegistrationKind, Registrations, RouteEntry, RouteLookup, RouteMethod, RoutePattern, RouteTable,
    RuntimeSettings, RuntimeThread,
};
use support::pool_schema;

fn access() -> ferrobase_data::PackageAccess {
    ferrobase_data::PackageAccess::single(ferrobase_data::PackageName::parse("notes").unwrap())
}

fn notes() -> ferrobase_data::PackageName {
    ferrobase_data::PackageName::parse("notes").unwrap()
}

fn entry(method: RouteMethod, pattern: &str, index: usize) -> RouteEntry {
    RouteEntry { method, pattern: RoutePattern::parse(pattern).unwrap(), public: false, stream: false, index }
}

/// A table of the routes in `routes`; the index of a route is its place in the list.
fn table(routes: &[(RouteMethod, &str)]) -> RouteTable {
    let mut table = RouteTable::default();
    for (index, (method, pattern)) in routes.iter().enumerate() {
        table.insert(entry(*method, pattern, index)).unwrap();
    }
    table
}

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())).collect()
}

/// The index and the parameters of the route that `method` and `path` find.
fn found(table: &RouteTable, method: &str, path: &str) -> (usize, BTreeMap<String, String>) {
    match table.find(method, path) {
        RouteLookup::Found(found) => (found.entry.index, found.params),
        other => panic!("{method} {path} must find a route; it gave {other:?}"),
    }
}

use RouteMethod::{Delete, Get, Patch, Post, Put};

/// A generation with no routes answers 404 for each path, also for a path that is not valid.
#[test]
fn a_table_with_no_routes_finds_nothing_for_any_path() {
    let empty = RouteTable::default();
    for path in ["/", "", "/a", "/a%2Fb", "/%zz", "/a//b", "/.."] {
        assert_eq!(empty.find("GET", path), RouteLookup::NotFound, "{path}");
    }
    let full = table(&[(Get, "/a")]);
    assert_eq!(full.find("GET", "/%zz"), RouteLookup::BadPath);
}

#[test]
fn a_pattern_parses_and_each_bad_form_is_refused() {
    let segments = |count: usize, width: usize| -> String {
        format!("/{}", std::iter::repeat_n("a".repeat(width), count).collect::<Vec<_>>().join("/"))
    };
    let good: Vec<String> = [
        "/",
        "/notes",
        "/notes/:id",
        "/notes/:id/comments",
        "/files/*path",
        "/a/b/c/d",
        "/v1.2/x_y~z-w",
        "/:a/:b/:c",
        "/a/:x/*rest",
        "/Notes/ABC",
        "/:id",
        "/*all",
        "/:aB_9",
        "/a/:id/b/:other",
        "/a.b/...",
    ]
    .iter()
    .map(|text| (*text).to_string())
    .chain([format!("/{}", "a".repeat(64)), segments(32, 7), format!("/:{}", "a".repeat(32)), format!("/*{}", "a".repeat(32))])
    .collect();
    assert!(good.len() >= 15);
    for text in &good {
        let pattern = RoutePattern::parse(text).unwrap_or_else(|error| panic!("{text:?} must parse: {error}"));
        assert_eq!(pattern.text(), text);
    }
    let bad: Vec<(String, &str)> = vec![
        (String::new(), "empty"),
        ("notes".to_string(), "no leading slash"),
        ("/notes/".to_string(), "trailing slash"),
        ("//".to_string(), "empty segment"),
        ("/a//b".to_string(), "empty segment"),
        ("/a b".to_string(), "space"),
        ("/a%20b".to_string(), "percent"),
        ("/caf\u{e9}".to_string(), "not ASCII"),
        ("/:".to_string(), "no name"),
        ("/:1a".to_string(), "name starts with a digit"),
        ("/:Id".to_string(), "name starts with a capital"),
        ("/:a-b".to_string(), "dash in a name"),
        ("/:a/:a".to_string(), "name twice"),
        ("/:a/*a".to_string(), "name twice"),
        ("/*a/b".to_string(), "rest not last"),
        ("/*a/*b".to_string(), "rest not last"),
        ("/a/*".to_string(), "rest with no name"),
        ("/*Rest".to_string(), "name starts with a capital"),
        ("/..".to_string(), "dot segment"),
        ("/a/./b".to_string(), "dot segment"),
        ("/a?b".to_string(), "query"),
        ("/a#b".to_string(), "fragment"),
        ("/a\\b".to_string(), "backslash"),
        (format!("/{}", "a".repeat(65)), "literal of 65"),
        (format!("/:{}", "a".repeat(33)), "name of 33"),
        (segments(33, 1), "33 segments"),
        (format!("{}/aaaaaaaaa", segments(31, 7)), "257 bytes"),
    ];
    assert!(bad.len() >= 15);
    for (text, why) in &bad {
        assert!(RoutePattern::parse(text).is_err(), "{text:?} must be refused ({why})");
    }
}

#[test]
fn a_literal_wins_over_a_parameter_which_wins_over_a_rest() {
    let routes = [(Get, "/a/b"), (Get, "/a/:x"), (Get, "/a/*r"), (Get, "/:p/z"), (Get, "/a/b/c")];
    let table = table(&routes);
    assert_eq!(found(&table, "GET", "/a/b"), (0, params(&[])));
    assert_eq!(found(&table, "GET", "/a/c"), (1, params(&[("x", "c")])));
    assert_eq!(found(&table, "GET", "/a/c/d"), (2, params(&[("r", "c/d")])));
    assert_eq!(found(&table, "GET", "/a/b/c"), (4, params(&[])));
    assert_eq!(found(&table, "GET", "/q/z"), (3, params(&[("p", "q")])));
    // The order of the registrations changes no result.
    let mut reversed = RouteTable::default();
    for (index, (method, pattern)) in routes.iter().enumerate().rev() {
        reversed.insert(entry(*method, pattern, index)).unwrap();
    }
    for path in ["/a/b", "/a/c", "/a/c/d", "/a/b/c", "/q/z"] {
        assert_eq!(table.find("GET", path), reversed.find("GET", path), "{path}");
    }
    // A rest takes one segment or more, not none.
    let rest = self::table(&[(Get, "/f/*p")]);
    assert_eq!(rest.find("GET", "/f"), RouteLookup::NotFound);
    assert_eq!(found(&rest, "GET", "/f/x"), (0, params(&[("p", "x")])));
}

#[test]
fn back_tracking_finds_the_route_of_each_path() {
    let both = table(&[(Get, "/a/:x/c"), (Get, "/a/b/:y")]);
    assert_eq!(found(&both, "GET", "/a/q/c"), (0, params(&[("x", "q")])));
    assert_eq!(found(&both, "GET", "/a/b/d"), (1, params(&[("y", "d")])));
    // The literal comes first and leads to a route.
    assert_eq!(found(&both, "GET", "/a/b/c"), (1, params(&[("y", "c")])));
    // The literal branch has no route for the path: the walk goes back to the parameter, then to the rest.
    let back = table(&[(Get, "/a/b/x"), (Get, "/a/:p/y"), (Get, "/a/*r")]);
    assert_eq!(found(&back, "GET", "/a/b/x"), (0, params(&[])));
    assert_eq!(found(&back, "GET", "/a/b/y"), (1, params(&[("p", "b")])));
    assert_eq!(found(&back, "GET", "/a/b/z"), (2, params(&[("r", "b/z")])));
    assert_eq!(found(&back, "GET", "/a/c/y"), (1, params(&[("p", "c")])));
    assert_eq!(found(&back, "GET", "/a/c/y/z"), (2, params(&[("r", "c/y/z")])));
    let deep = table(&[(Get, "/a/b/c/d"), (Get, "/a/:p/c/e")]);
    assert_eq!(found(&deep, "GET", "/a/b/c/e"), (1, params(&[("p", "b")])));
    assert_eq!(deep.find("GET", "/a/b/c/f"), RouteLookup::NotFound);
}

#[test]
fn percent_forms_are_decoded_in_parameters_and_dot_segments_are_refused() {
    let table = table(&[(Get, "/files/:name"), (Get, "/g/*p"), (Get, "/notes")]);
    assert_eq!(found(&table, "GET", "/files/caf%C3%A9"), (0, params(&[("name", "caf\u{e9}")])));
    assert_eq!(found(&table, "GET", "/files/a+b"), (0, params(&[("name", "a+b")])));
    assert_eq!(found(&table, "GET", "/files/a%20b"), (0, params(&[("name", "a b")])));
    assert_eq!(found(&table, "GET", "/g/a/b/c"), (1, params(&[("p", "a/b/c")])));
    // A literal is compared after the decode.
    assert_eq!(found(&table, "GET", "/%6Eotes"), (2, params(&[])));
    for bad in [
        "/files/%2e%2e",
        "/files/%2E",
        "/files/%2e",
        "/files/..",
        "/files/.",
        "/files/%ff",
        "/files/%c3",
        "/files/a%2",
        "/files/%zz",
        "/files/%",
        "/nothing/%ff",
        "/g/a/%2e%2e",
        // A decoded segment with a `/`, a `\` or a NUL is no name, for each kind of parameter (the path of a request
        // that a function maps to a key or a file).
        "/files/a%2Fb",
        "/files/a%2fb",
        "/files/%2F..%2Fsecret",
        "/files/..%2Fsecret",
        "/files/%2e%2e%2fx",
        "/files/a%5Cb",
        "/files/a%5cb",
        "/files/a%00b",
        "/files/%00",
        "/g/a%2F..%2F..%2Fetc",
        "/g/x/a%2Fb",
        "/g/a%5Cb",
        "/g/a%00",
        "/notes%2Fx",
        "/nothing/a%2Fb",
    ] {
        assert_eq!(table.find("GET", bad), RouteLookup::BadPath, "{bad}");
    }
    assert_eq!(table.find("POST", "/files/%ff"), RouteLookup::BadPath);
}

#[test]
fn head_reads_get_and_a_missing_method_lists_the_allowed_ones() {
    let table =
        table(&[(Get, "/n"), (Post, "/n"), (Delete, "/n"), (Put, "/m"), (Post, "/p"), (Get, "/a/:x"), (Post, "/a/b"), (Patch, "/q")]);
    let (index, _) = found(&table, "HEAD", "/n");
    assert_eq!(index, 0);
    match table.find("HEAD", "/n") {
        RouteLookup::Found(found) => assert_eq!(found.entry.method, Get),
        other => panic!("{other:?}"),
    }
    let allowed = |method: &str, path: &str| match table.find(method, path) {
        RouteLookup::MethodNotAllowed { allow } => allow,
        other => panic!("{method} {path}: {other:?}"),
    };
    assert_eq!(allowed("PATCH", "/n"), ["GET", "HEAD", "POST", "DELETE"]);
    assert_eq!(allowed("OPTIONS", "/n"), ["GET", "HEAD", "POST", "DELETE"]);
    assert_eq!(allowed("GET", "/m"), ["PUT"]);
    assert_eq!(allowed("HEAD", "/p"), ["POST"]);
    // The methods of each route that matches the path.
    assert_eq!(allowed("PUT", "/a/b"), ["GET", "HEAD", "POST"]);
    assert_eq!(allowed("PATCH", "/m"), ["PUT"]);
    assert_eq!(found(&table, "PATCH", "/q").0, 7);
    assert_eq!(allowed("PUT", "/q"), ["PATCH"]);
    // The method is the exact text: a lower-case method has no route.
    assert_eq!(allowed("get", "/n"), ["GET", "HEAD", "POST", "DELETE"]);
    assert_eq!(table.find("GET", "/none"), RouteLookup::NotFound);
    assert_eq!(table.find("OPTIONS", "/none"), RouteLookup::NotFound);
    assert_eq!(table.find("PATCH", "/none"), RouteLookup::NotFound);
}

#[test]
fn a_trailing_slash_of_a_request_is_dropped() {
    let table = table(&[(Get, "/n"), (Get, "/files/*p"), (Post, "/")]);
    assert_eq!(found(&table, "GET", "/n/").0, 0);
    assert_eq!(found(&table, "GET", "/files/a/b/"), (1, params(&[("p", "a/b")])));
    // The root has two forms.
    assert_eq!(found(&table, "POST", "").0, 2);
    assert_eq!(found(&table, "POST", "/").0, 2);
    // One slash only: another one is an empty segment.
    assert_eq!(table.find("GET", "/n//"), RouteLookup::BadPath);
    assert_eq!(table.find("GET", "//"), RouteLookup::BadPath);
    assert_eq!(table.find("GET", "/files//a"), RouteLookup::BadPath);
    assert_eq!(table.find("GET", "n"), RouteLookup::BadPath);
    assert_eq!(table.find("GET", "/missing/"), RouteLookup::NotFound);
}

const PRELUDE: &str = "import { routes } from 'ferrobase:server'\n";

fn untimed() -> RuntimeSettings {
    RuntimeSettings { load_limit: Duration::from_secs(3600), ..RuntimeSettings::default() }
}

fn bundle(code: &str) -> Bundle {
    support::single(ferrobase_data::PackageName::parse("notes").unwrap(), format!("{PRELUDE}{code}"), None, "test-build")
}

fn load(code: &str) -> (RuntimeThread, Vec<RawRegistration>) {
    RuntimeThread::start(&bundle(code), &untimed()).unwrap_or_else(|error| panic!("the load failed: {error}"))
}

/// The registration error of a bundle that loads: its message and its position.
fn refused(code: &str) -> (String, String) {
    let (_runtime, raw) = load(code);
    match Registrations::check(raw, &pool_schema(), &access()) {
        Ok(table) => panic!("the table must be refused; it is {table:?}"),
        Err(LoadError::Registration { message, position, .. }) => (message, position),
        Err(other) => panic!("the error must be a registration error; it is {other:?}"),
    }
}

fn checked(code: &str) -> Registrations {
    let (_runtime, raw) = load(code);
    Registrations::check(raw, &pool_schema(), &access()).unwrap_or_else(|error| panic!("the table must be good: {error}"))
}

#[test]
fn two_routes_of_one_shape_refuse_the_bundle_with_both_patterns() {
    let (message, position) = refused("routes.get('/notes/:id', () => {})\nroutes.get('/notes/:key', () => {})\n");
    assert_eq!(message, "route_conflict: GET /notes/:id and GET /notes/:key");
    assert!(position.starts_with("server/notes.js:3:"), "{position}");
    let (message, _) = refused("routes.post('/a/*x', () => {})\nroutes.post('/a/*y', () => {})\n");
    assert_eq!(message, "route_conflict: POST /a/*x and POST /a/*y");
    let (message, _) = refused("routes.delete('/', () => {})\nroutes.delete('/', () => {})\n");
    assert_eq!(message, "route_conflict: DELETE / and DELETE /");
    let (message, _) = refused("routes.put('/a/:x/b', () => {})\nroutes.get('/z', () => {})\nroutes.put('/a/:y/b', () => {})\n");
    assert_eq!(message, "route_conflict: PUT /a/:x/b and PUT /a/:y/b");
    // The twin: another method, another place of the parameter, a literal and a parameter, a rest and a parameter.
    let table = checked(
        "routes.get('/notes/:id', () => {})\nroutes.post('/notes/:key', () => {})\nroutes.patch('/notes/:id', () => {})\n\
         routes.get('/notes/:id/x', () => {})\nroutes.get('/notes/new', () => {})\nroutes.get('/notes/*rest', () => {})\n\
         routes.put('/:a/b', () => {})\nroutes.put('/a/:b', () => {})\n",
    );
    match table.routes[&notes()].find("PATCH", "/notes/1") {
        RouteLookup::Found(found) => assert_eq!((found.entry.index, found.params), (2, params(&[("id", "1")]))),
        other => panic!("{other:?}"),
    }
    let all: Vec<usize> = table.all.iter().map(|registration| registration.index).collect();
    assert_eq!(all, [0, 1, 2, 3, 4, 5, 6, 7]);
    match table.routes[&notes()].find("GET", "/notes/new") {
        RouteLookup::Found(found) => assert_eq!(found.entry.index, 4),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_bad_route_registration_is_refused_with_its_position() {
    let cases: [(&str, &str); 8] = [
        ("routes.get('/a/', () => {})", "trailing"),
        ("routes.get('no-slash', () => {})", "no-slash"),
        ("routes.get(42, () => {})", "not a text"),
        ("routes.get('/a', 'not a function')", "not a function"),
        ("routes.get('/a', () => {}, { public: 'yes' })", "public"),
        ("routes.get('/a', () => {}, { stream: 1 })", "stream"),
        ("routes.get('/a/:id/:id', () => {})", "once"),
        ("routes.post('/a/*r/b', () => {})", "last"),
    ];
    for (code, expected) in cases {
        let (message, position) = refused(&format!("\n{code}\n"));
        assert!(message.starts_with("routes."), "{code}: {message}");
        assert!(message.contains(expected), "{code}: {message}");
        assert!(position.starts_with("server/notes.js:3:"), "{code}: {position}");
    }
    let (message, _) = refused(&format!("routes.get('/{}', () => {{}})\n", "a".repeat(300)));
    assert!(message.contains("256"), "{message}");
}

#[test]
fn a_registration_after_the_load_throws_unavailable_here() {
    let (runtime, _) = load("globalThis.late = routes\n");
    for method in ["get", "post", "put", "patch", "delete"] {
        let code = runtime
            .eval_for_tests(&format!(
                "try {{ late.{method}('/late', () => {{}}); 'no error' }} catch (error) {{ `${{error.name}} ${{error.code}}` }}"
            ))
            .unwrap();
        assert_eq!(code, "FerrobaseError unavailable_here", "{method}");
    }
}

// RT9 (a table that differs between two loads is `registration_differs`, also for `public` and `stream`) is a
// deterministic unit test of `same_table` and `canonical`: `pool.rs` and `engine.rs`, `mod tests`.

#[test]
fn a_route_option_is_read_as_an_own_data_property() {
    // `Object.prototype` has a `public`, a `stream` and a `toJSON`: none is an option of the call.
    let table = checked(
        "Object.prototype.public = true\nObject.prototype.stream = true\nObject.prototype.toJSON = () => 'x'\n\
         Object.defineProperty(Array.prototype, 'toJSON', { value: () => 'y', configurable: true })\n\
         routes.get('/a', () => {}, {})\nroutes.get('/b', () => {})\nroutes.get('/c', () => {}, { public: false })\n\
         routes.get('/d', () => {}, { public: true, stream: true })\n",
    );
    let flags = |path: &str| match table.routes[&notes()].find("GET", path) {
        RouteLookup::Found(found) => (found.entry.public, found.entry.stream),
        other => panic!("{path}: {other:?}"),
    };
    assert_eq!(flags("/a"), (false, false));
    assert_eq!(flags("/b"), (false, false));
    assert_eq!(flags("/c"), (false, false));
    assert_eq!(flags("/d"), (true, true));
    // An accessor is not a data property, and the options must be an object.
    for code in [
        "routes.get('/a', () => {}, { get public() { return true } })",
        "routes.get('/a', () => {}, null)",
        "routes.get('/a', () => {}, 'public')",
    ] {
        match RuntimeThread::start(&bundle(code), &untimed()) {
            Err(error) => assert!(error.to_string().contains("routes.get"), "{code}: {error}"),
            Ok(_) => panic!("{code}: the load must fail"),
        }
    }
}

#[test]
fn a_page_pattern_is_registered_in_the_table_of_frames() {
    let table = checked(
        "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => 'any')\npages.frameAncestors('/embed/:id', () => 'none')\n",
    );
    match table.frames.find("GET", "/p/forms/abc") {
        RouteLookup::Found(found) => assert_eq!((found.entry.index, found.params), (0, params(&[("token", "abc")]))),
        other => panic!("{other:?}"),
    }
    assert_eq!(table.frames.find("GET", "/p/forms/abc/x"), RouteLookup::NotFound, "a sub-path never matches");
    assert_eq!(table.all[0].kind, RegistrationKind::FrameAncestors);
}

#[test]
fn two_page_patterns_of_one_shape_refuse_the_bundle() {
    let (message, position) = refused(
        "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/forms/:token', () => 'any')\npages.frameAncestors('/p/forms/:id', () => 'any')\n",
    );
    assert_eq!(message, "frame_conflict: /p/forms/:token (package notes) and /p/forms/:id (package notes)");
    // Line 1 is PRELUDE, line 2 the import of `pages`, line 4 the second registration.
    assert!(position.starts_with("server/notes.js:4:"), "{position}");
}

#[test]
fn a_bad_page_pattern_is_refused() {
    for (code, needle) in [
        ("pages.frameAncestors('/api/x', () => 'any')", "reserved"),
        ("pages.frameAncestors('/WS', () => 'any')", "reserved"),
        ("pages.frameAncestors('/ota/x', () => 'any')", "reserved"),
        ("pages.frameAncestors('/assets/:f', () => 'any')", "reserved"),
        ("pages.frameAncestors('/_test', () => 'any')", "reserved"),
        ("pages.frameAncestors('/p/*rest', () => 'any')", "*name"),
        ("pages.frameAncestors('/p/', () => 'any')", "trailing"),
        ("pages.frameAncestors('/', () => 'any')", "the path `/` is the app index, which cannot be framed"),
        ("pages.frameAncestors(42, () => 'any')", "not a text"),
        ("pages.frameAncestors('/p', 'any')", "not a function"),
    ] {
        let (message, _) = refused(&format!("import {{ pages }} from 'ferrobase:server'\n{code}\n"));
        assert!(message.starts_with("pages.frameAncestors") && message.contains(needle), "{code}: {message}");
    }
    // A route of the same shape in `routes` is no conflict: the two tables are apart.
    checked(
        "import { pages } from 'ferrobase:server'\npages.frameAncestors('/p/:x', () => 'any')\nroutes.get('/p/:x', () => new Response())\n",
    );
}

#[test]
fn a_page_pattern_after_the_load_throws_unavailable_here() {
    // As `a_registration_after_the_load_throws_unavailable_here`.
    let (runtime, _) = load("import { pages } from 'ferrobase:server'\nglobalThis.late = pages\n");
    let code = runtime
        .eval_for_tests("try { late.frameAncestors('/late', () => 'any'); 'no error' } catch (error) { `${error.name} ${error.code}` }")
        .unwrap();
    assert_eq!(code, "FerrobaseError unavailable_here");
}
