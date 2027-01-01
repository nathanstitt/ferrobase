//! The compiled manifest and its validator (spec 5.1 and 5.3).

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use ferrobase_packages::manifest::{CompiledManifest, ManifestError, SlotEntry, compile_js};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Makes `<tmp>/packages/notes/` with the named files; a name that ends in `/` is a directory.
fn package(files: &[&str]) -> (TempDir, PathBuf) {
    let tmp = ferrobase_testlog::private_tempdir();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).expect("mode");
    let dir = tmp.path().join("packages").join("notes");
    fs::create_dir_all(&dir).expect("package dir");
    for file in files {
        let path = dir.join(file);
        if file.ends_with('/') {
            fs::create_dir_all(&path).expect("directory");
        } else {
            fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
            fs::write(&path, "").expect("file");
        }
    }
    (tmp, dir)
}

fn base() -> Value {
    json!({"name": "notes", "version": "1.0.0", "description": "Notes", "peerVersions": {"ferrobase": "*"}})
}

fn with(extra: &[(&str, Value)]) -> Value {
    let mut value = base();
    for (key, field) in extra {
        value[*key] = field.clone();
    }
    value
}

fn run(dir: &Path, value: &Value) -> Result<CompiledManifest, ManifestError> {
    compile_js(dir, "notes", &value.to_string())
}

fn ok(value: &Value) -> CompiledManifest {
    let (_tmp, dir) = package(&[]);
    run(&dir, value).unwrap_or_else(|error| panic!("{value}: {error}"))
}

fn refused(value: &Value, code: &str) -> ManifestError {
    let (_tmp, dir) = package(&["schema.ts"]);
    let error = run(&dir, value).expect_err(&value.to_string());
    assert_eq!(error.code, code, "{value}: {error}");
    error
}

#[test]
fn a_typo_is_an_error() {
    let typo = json!({"name": "notes", "version": "1.0.0", "description": "Notes", "peerVersion": {"ferrobase": "*"}});
    let error = refused(&typo, "manifest_field");
    assert!(error.message.contains("peerVersion"), "{error}");
    assert_eq!(error.field, "peerVersion");
    assert_eq!(error.package, "notes");
    assert_eq!(error.file, "packages/notes/manifest.ts");

    refused(&with(&[("version", json!(1))]), "manifest_field");
    refused(&with(&[("client", json!({"route": "routes"}))]), "manifest_field");
    refused(&json!({"version": "1.0.0", "description": "Notes", "peerVersions": {"ferrobase": "*"}}), "manifest_field");
    refused(&with(&[("capabilities", json!({"fetch": [], "sqll": true}))]), "manifest_field");
    ok(&base());
}

#[test]
fn the_name() {
    let error = refused(&with(&[("name", json!("crm"))]), "manifest_name");
    assert!(error.message.contains("the name \"crm\" differs from the directory packages/notes"), "{error}");
    let error = refused(&with(&[("name", json!("app"))]), "manifest_name");
    assert!(error.message.contains("reserved"), "{error}");
    let long = "x".repeat(5000);
    let error = refused(&with(&[("name", json!(long))]), "manifest_name");
    assert!(error.message.len() < 300, "an unbounded text is not echoed");
    assert_eq!(ok(&base()).name, "notes");
}

#[test]
fn the_compiled_form() {
    let (_tmp, dir) = package(&["schema.ts", "server/index.ts", "migrations/"]);
    let manifest = run(&dir, &base()).expect("compiles");
    assert_eq!(
        manifest.to_json().expect("json"),
        r#"{"formatVersion":1,"kind":"js","name":"notes","version":"1.0.0","description":"Notes","peerVersions":{"ferrobase":"*"},"optionalPeers":[],"peerSources":{},"schema":"schema.ts","migrations":"migrations","server":"server/index.ts","seed":null,"config":{},"secrets":{},"capabilities":{"fetch":[],"sql":false,"listen":[]},"csp":{"connectSrc":[]},"client":{"routes":null,"nav":null,"settings":[],"help":null,"helpTokens":{},"slotTypes":{},"slots":{},"publicRoutes":null,"only":[]},"nativeModules":[]}"#
    );
    // A text that an older binary stored has no `publicRoutes`: it reads as none.
    let old = r#"{"formatVersion":1,"kind":"js","name":"notes","version":"1.0.0","description":"Notes","peerVersions":{"ferrobase":"*"},"optionalPeers":[],"peerSources":{},"schema":null,"migrations":null,"server":null,"seed":null,"config":{},"secrets":{},"capabilities":{"fetch":[],"sql":false,"listen":[]},"client":{"routes":"routes","nav":null,"settings":[],"help":null,"helpTokens":{},"slotTypes":{},"slots":{}},"nativeModules":[]}"#;
    let stored: CompiledManifest = serde_json::from_str(old).expect("an old stored text reads");
    assert_eq!((stored.client.routes.as_deref(), stored.client.public_routes), (Some("routes"), None));
    // Nor `only` (ruling 11 of plan wrong-side-imports): it reads as no folder.
    assert!(stored.client.only.is_empty(), "{:?}", stored.client.only);

    let bare = ok(&base());
    assert_eq!((bare.schema, bare.migrations, bare.server, bare.seed), (None, None, None, None));

    let (_tmp, dir) = package(&["seed.ts"]);
    assert_eq!(run(&dir, &base()).expect("compiles").seed.as_deref(), Some("seed.ts"));
    // A default of the wrong kind is no default.
    let (_tmp, dir) = package(&["schema.ts/", "migrations"]);
    let manifest = run(&dir, &base()).expect("compiles");
    assert_eq!((manifest.schema, manifest.migrations), (None, None));
}

#[test]
fn the_client_directories_have_defaults() {
    let (_tmp, dir) = package(&["routes/", "help/"]);
    let manifest = run(&dir, &base()).expect("compiles");
    assert_eq!(manifest.client.routes.as_deref(), Some("routes"));
    assert_eq!(manifest.client.help.as_deref(), Some("help"));
    let json = manifest.to_json().expect("json");
    assert!(
        json.contains(r#""client":{"routes":"routes","nav":null,"settings":[],"help":"help","helpTokens":{},"slotTypes":{},"slots":{},"publicRoutes":null,"only":[]}"#),
        "{json}"
    );
}

#[test]
fn a_file_is_no_default_directory() {
    let (_tmp, dir) = package(&["routes", "help"]);
    let manifest = run(&dir, &base()).expect("compiles");
    assert_eq!((manifest.client.routes, manifest.client.help), (None, None));

    let (_tmp, dir) = package(&["routes/", "screens/"]);
    let manifest = run(&dir, &with(&[("client", json!({"routes": "screens"}))])).expect("compiles");
    assert_eq!(manifest.client.routes.as_deref(), Some("screens"));
}

/// Ruling 2 of plan package-mounts: `client.publicRoutes` is a directory of the package, and it has no default: a
/// directory `public-routes` that the manifest does not name is not public.
#[test]
fn public_routes_is_a_path_with_no_default() {
    let (_tmp, dir) = package(&["public-routes/", "routes/"]);
    let named = run(&dir, &with(&[("client", json!({"publicRoutes": "public-routes"}))])).expect("compiles");
    assert_eq!(named.client.public_routes.as_deref(), Some("public-routes"));
    assert!(named.to_json().expect("json").contains(r#""slots":{},"publicRoutes":"public-routes","only":[]}"#));

    let unnamed = run(&dir, &base()).expect("compiles");
    assert_eq!((unnamed.client.routes.as_deref(), unnamed.client.public_routes), (Some("routes"), None));

    for bad in ["../x", "missing", ".hidden-dir/x"] {
        let error = run(&dir, &with(&[("client", json!({"publicRoutes": bad}))])).expect_err(bad);
        assert_eq!((error.code, error.field.as_str()), ("manifest_path", "client.publicRoutes"), "{bad}: {error}");
    }
    let (_tmp, dir) = package(&["node_modules/x/"]);
    let error = run(&dir, &with(&[("client", json!({"publicRoutes": "node_modules/x"}))])).expect_err("hidden");
    assert_eq!((error.code, error.field.as_str()), ("manifest_client", "client.publicRoutes"), "{error}");
}

/// The security checklist of plan package-mounts: one file is in one route directory only, so `client.routes` and
/// `client.publicRoutes` are not one directory and neither is inside the other. A sibling directory is the twin.
#[test]
fn the_routes_and_the_public_routes_are_apart() {
    let (_tmp, dir) = package(&["routes/public/", "public/", "routes-b/"]);
    for (routes, public) in [("routes", "routes/public"), ("routes/public", "routes"), ("routes", "routes")] {
        let value = with(&[("client", json!({"routes": routes, "publicRoutes": public}))]);
        let error = run(&dir, &value).expect_err(&value.to_string());
        assert_eq!((error.code, error.field.as_str()), ("manifest_client", "client.publicRoutes"), "{value}: {error}");
    }
    // The default `routes` counts too.
    let error = run(&dir, &with(&[("client", json!({"publicRoutes": "routes/public"}))])).expect_err("default routes");
    assert_eq!((error.code, error.field.as_str()), ("manifest_client", "client.publicRoutes"), "{error}");

    let twin = run(&dir, &with(&[("client", json!({"routes": "routes", "publicRoutes": "routes-b"}))])).expect("apart");
    assert_eq!((twin.client.routes.as_deref(), twin.client.public_routes.as_deref()), (Some("routes"), Some("routes-b")));
    let twin = run(&dir, &with(&[("client", json!({"publicRoutes": "public"}))])).expect("apart");
    assert_eq!(twin.client.public_routes.as_deref(), Some("public"));
}

/// A link inside the package can make two names for one directory: the check compares the real directories.
#[test]
fn a_link_cannot_make_the_public_routes_the_routes() {
    let (_tmp, dir) = package(&["routes/"]);
    symlink(dir.join("routes"), dir.join("public")).expect("link");
    let error = run(&dir, &with(&[("client", json!({"publicRoutes": "public"}))])).expect_err("a link to the routes");
    assert_eq!((error.code, error.field.as_str()), ("manifest_client", "client.publicRoutes"), "{error}");
}

/// Ruling 11 of plan wrong-side-imports: `client.only` names folders of the package, and the compiled form drops the one
/// trailing `/`. No key is no folder (ruling 12).
#[test]
fn client_only_names_folders() {
    let (_tmp, dir) = package(&["client/", "ui/"]);
    let named = run(&dir, &with(&[("client", json!({"only": ["client/", "ui"]}))])).expect("compiles");
    assert_eq!(named.client.only, ["client", "ui"]);
    let json = named.to_json().expect("json");
    assert!(json.contains(r#""publicRoutes":null,"only":["client","ui"]}"#), "{json}");

    let unnamed = run(&dir, &base()).expect("compiles");
    assert_eq!(unnamed.client.only, Vec::<String>::new());
}

/// One row of `client_only_refusals`: the files and links of the package, the other manifest keys, the value of
/// `client.only`, and the code, field and a part of the message of the refusal.
struct OnlyRow {
    name: &'static str,
    files: Vec<String>,
    links: &'static [(&'static str, &'static str)],
    extra: Vec<(&'static str, Value)>,
    only: Value,
    code: &'static str,
    field: &'static str,
    message: &'static str,
}

fn only_row(name: &'static str, files: &[&str], only: Value, code: &'static str, field: &'static str, message: &'static str) -> OnlyRow {
    let files = files.iter().map(|file| (*file).to_string()).collect();
    OnlyRow { name, files, links: &[], extra: Vec::new(), only, code, field, message }
}

/// Ruling 11 of plan wrong-side-imports: each bad value of `client.only` is refused (fail closed), and the server build
/// never gets a start inside a client-only folder, by the text or by a link inside the package. The twin is
/// `client_only_names_folders`.
#[test]
fn client_only_refusals() {
    const NOT_RELATIVE: &str = "not a relative path";
    const HIDDEN: &str = "must not start with . or be node_modules";
    const SERVER: &str = "must not be server";
    const ON_DISK: &str = "real directory";
    let seventeen: Vec<String> = (0..17).map(|n| format!("d{n}/")).collect();
    let seventeen_names: Vec<String> = (0..17).map(|n| format!("d{n}")).collect();
    let rows = vec![
        only_row("climbs out", &["client/"], json!(["../x"]), "manifest_path", "client.only[0]", NOT_RELATIVE),
        only_row("no folder", &["client/"], json!(["x"]), "manifest_path", "client.only[0]", "does not exist"),
        only_row("a file", &["schema.ts"], json!(["schema.ts"]), "manifest_path", "client.only[0]", "not a directory"),
        only_row("hidden", &[".hidden/"], json!([".hidden"]), "manifest_client", "client.only[0]", HIDDEN),
        only_row("node_modules", &["node_modules/x/"], json!(["node_modules/x"]), "manifest_client", "client.only[0]", HIDDEN),
        only_row("twice", &["client/"], json!(["client", "client/"]), "manifest_client", "client.only[1]", "two times"),
        only_row("nested", &["client/a/"], json!(["client", "client/a"]), "manifest_client", "client.only[1]", "inside another"),
        only_row(
            "nested, outer last",
            &["client/a/"],
            json!(["client/a", "client"]),
            "manifest_client",
            "client.only[1]",
            "inside another",
        ),
        only_row("server", &["server/"], json!(["server"]), "manifest_client", "client.only[0]", SERVER),
        only_row("inside server", &["server/ui/"], json!(["server/ui"]), "manifest_client", "client.only[0]", SERVER),
        only_row("the package", &["client/"], json!(["."]), "manifest_path", "client.only[0]", NOT_RELATIVE),
        OnlyRow {
            extra: vec![("seed", json!("lib/seed.ts"))],
            ..only_row("holds the seed", &["lib/seed.ts"], json!(["lib"]), "manifest_client", "client.only[0]", "the seed")
        },
        OnlyRow {
            extra: vec![("schema", json!("lib/schema.ts"))],
            ..only_row("holds the schema", &["lib/schema.ts"], json!(["lib"]), "manifest_client", "client.only[0]", "the schema")
        },
        OnlyRow {
            extra: vec![("server", json!("api/index.ts"))],
            ..only_row("holds the server entry", &["api/index.ts"], json!(["api"]), "manifest_client", "client.only[0]", "the server entry")
        },
        only_row("migrations", &["migrations/"], json!(["migrations"]), "manifest_client", "client.only[0]", "the migrations"),
        OnlyRow {
            files: seventeen,
            ..only_row("17 entries", &[], json!(seventeen_names), "manifest_client", "client.only", "more than 16")
        },
        only_row("two slashes", &["client/"], json!(["client//"]), "manifest_path", "client.only[0]", NOT_RELATIVE),
        OnlyRow {
            links: &[("ui", "server")],
            ..only_row("a link to server", &["server/"], json!(["ui"]), "manifest_client", "client.only[0]", ON_DISK)
        },
        OnlyRow {
            links: &[("a", "client")],
            ..only_row("one directory twice", &["client/"], json!(["client", "a"]), "manifest_client", "client.only[1]", ON_DISK)
        },
    ];
    for row in rows {
        let files: Vec<&str> = row.files.iter().map(String::as_str).collect();
        let (_tmp, dir) = package(&files);
        for (link, target) in row.links {
            symlink(dir.join(target), dir.join(link)).expect("link");
        }
        let mut extra = row.extra.clone();
        extra.push(("client", json!({ "only": row.only })));
        let result = run(&dir, &with(&extra));
        assert!(result.is_err(), "{}: expected Err({}), got Ok", row.name, row.code);
        let Err(error) = result else { continue };
        assert_eq!((error.code, error.field.as_str()), (row.code, row.field), "{}: {error}", row.name);
        assert!(error.message.contains(row.message), "{}: {error}", row.name);
        assert!(error.message.len() < 300, "{}: an unbounded text is not echoed", row.name);
    }
    // The twins: a sibling folder, a folder beside the starts of the server, and a link to a folder that no entry names.
    let (_tmp, dir) = package(&["client/", "client-b/", "server/index.ts", "migrations/", "seed.ts", "schema.ts", "ui/"]);
    symlink(dir.join("ui"), dir.join("view")).expect("link");
    let twin = run(&dir, &with(&[("client", json!({"only": ["client", "client-b", "view"]}))])).expect("apart");
    assert_eq!(twin.client.only, ["client", "client-b", "view"]);
}

/// Fix round 1 of Task 1 of plan wrong-side-imports: a path that a message repeats is escaped, so a control, line
/// separator or bidi character of a manifest never reaches a terminal or a log raw. One rule for each path field.
#[test]
fn a_path_in_a_message_is_escaped() {
    let (_tmp, dir) = package(&["client/"]);
    for (raw, escaped) in [('\u{1b}', r"\u{1b}"), ('\u{2028}', r"\u{2028}"), ('\u{202e}', r"\u{202e}")] {
        let text = format!("client{raw}x");
        for (value, field) in
            [(with(&[("client", json!({"only": [text.clone()]}))]), "client.only[0]"), (with(&[("schema", json!(text.clone()))]), "schema")]
        {
            let result = run(&dir, &value);
            assert!(result.is_err(), "{field} {escaped}: expected Err(manifest_path), got Ok");
            let Err(error) = result else { continue };
            assert_eq!((error.code, error.field.as_str()), ("manifest_path", field), "{error}");
            assert!(error.message.contains(&format!("client{escaped}x")), "{field}: the escaped form is in {:?}", error.message);
            assert!(!error.message.contains(raw), "{field}: no raw {escaped} in {:?}", error.message);
        }
    }
}

#[test]
fn help_tokens_name_a_string_setting() {
    let config = json!({
        "mailHost": {"type": "string", "description": "x"},
        "port": {"type": "int", "description": "x"},
        "secure": {"type": "bool", "description": "x"},
    });
    let secrets = json!({"apiKey": {"description": "x"}});
    let tokens = |value: Value| with(&[("config", config.clone()), ("secrets", secrets.clone()), ("client", json!({"helpTokens": value}))]);
    let manifest = ok(&tokens(json!({"mail-host": {"setting": "mailHost"}})));
    let json = manifest.to_json().expect("json");
    assert!(
        json.contains(r#""helpTokens":{"mail-host":{"setting":"mailHost"}},"slotTypes":{},"slots":{},"publicRoutes":null,"only":[]}"#),
        "{json}"
    );

    let field = |value: Value| refused(&tokens(value), "manifest_client").field;
    assert_eq!(field(json!({"server-host": {"setting": "mailHost"}})), "client.helpTokens.server-host");
    assert_eq!(field(json!({"Mail": {"setting": "mailHost"}})), "client.helpTokens.Mail");
    let long = "x".repeat(33);
    assert_eq!(field(json!({ long.clone(): {"setting": "mailHost"} })), format!("client.helpTokens.{long}"));
    assert_eq!(field(json!({"mail-host": {"setting": "absent"}})), "client.helpTokens.mail-host");
    assert_eq!(field(json!({"mail-host": {"setting": "port"}})), "client.helpTokens.mail-host");
    assert_eq!(field(json!({"mail-host": {"setting": "secure"}})), "client.helpTokens.mail-host");
    // A secret is never a token value: its key is not a key of config.
    assert_eq!(field(json!({"mail-host": {"setting": "apiKey"}})), "client.helpTokens.mail-host");
    refused(&tokens(json!({"mail-host": {"setting": "mailHost", "x": 1}})), "manifest_field");

    ok(&tokens(json!({ "x".repeat(32): {"setting": "mailHost"} })));
    let many: serde_json::Map<String, Value> = (0..257).map(|n| (format!("t{n}"), json!({"setting": "mailHost"}))).collect();
    assert_eq!(field(Value::Object(many)), "client.helpTokens");
}

#[test]
fn client_paths_cannot_be_hidden() {
    let (_tmp, dir) = package(&[".routes/", "node_modules/x/", "settings/.hidden", "screens/"]);
    let client = |value: Value| with(&[("client", value)]);
    let component = json!({"settings": [{"id": "g", "label": "G", "component": "settings/.hidden"}]});
    for (value, field) in [
        (json!({"routes": ".routes"}), "client.routes"),
        (json!({"help": "node_modules/x"}), "client.help"),
        (component, "client.settings[0].component"),
    ] {
        let error = run(&dir, &client(value.clone())).expect_err(&value.to_string());
        assert_eq!((error.code, error.field.as_str()), ("manifest_client", field), "{value}: {error}");
    }
    let manifest = run(&dir, &client(json!({"routes": "screens"}))).expect("twin");
    assert_eq!(manifest.client.routes.as_deref(), Some("screens"));
}

#[test]
fn paths_stay_in_the_package() {
    for bad in ["../x.ts", "/etc/passwd", "./schema.ts", "a\\b.ts", "", "missing.ts", "dir", "a//b.ts", "a/../schema.ts", &"x".repeat(256)]
    {
        let (_tmp, dir) = package(&["schema.ts", "dir/"]);
        let error = run(&dir, &with(&[("schema", json!(bad))])).expect_err(bad);
        assert_eq!(error.code, "manifest_path", "{bad:?}: {error}");
        assert_eq!(error.field, "schema", "{bad:?}");
        assert!(error.message.len() < 300, "an unbounded text is not echoed");
    }
    let (tmp, dir) = package(&[]);
    fs::write(tmp.path().join("outside.ts"), "").expect("outside");
    symlink(tmp.path().join("outside.ts"), dir.join("schema.ts")).expect("link");
    let error = run(&dir, &with(&[("schema", json!("schema.ts"))])).expect_err("link out");
    assert_eq!((error.code, error.field.as_str()), ("manifest_path", "schema"));
    // The link is refused as a default too.
    let error = run(&dir, &base()).expect_err("link out as default");
    assert_eq!((error.code, error.field.as_str()), ("manifest_path", "schema"));

    let (_tmp, dir) = package(&["schema.ts", "migrations/", "routes/", "help/", "server/index.ts", "seed.ts"]);
    let value = with(&[
        ("schema", json!("schema.ts")),
        ("migrations", json!("migrations")),
        ("server", json!("server/index.ts")),
        ("seed", json!("seed.ts")),
        ("client", json!({"routes": "routes", "help": "help"})),
    ]);
    assert_eq!(run(&dir, &value).expect("twin").server.as_deref(), Some("server/index.ts"));
    // A directory where a file is needed, and the reverse.
    let error = run(&dir, &with(&[("migrations", json!("schema.ts"))])).expect_err("file for directory");
    assert_eq!((error.code, error.field.as_str()), ("manifest_path", "migrations"));
    let error = run(&dir, &with(&[("client", json!({"routes": "missing"}))])).expect_err("missing routes");
    assert_eq!((error.code, error.field.as_str()), ("manifest_path", "client.routes"));
}

#[test]
fn peers() {
    let no_ferrobase = with(&[("peerVersions", json!({"mail": "^1"}))]);
    assert_eq!(refused(&no_ferrobase, "manifest_peers").field, "peerVersions");
    let missing = json!({"name": "notes", "version": "1.0.0", "description": "Notes"});
    assert_eq!(refused(&missing, "manifest_peers").field, "peerVersions");
    refused(&with(&[("peerVersions", json!({"ferrobase": "*", "notes": "^1"}))]), "manifest_peers");
    refused(&with(&[("peerVersions", json!({"ferrobase": "*", "app": "^1"}))]), "manifest_peers");
    refused(&with(&[("peerVersions", json!({"ferrobase": "*", "Bad-Name": "^1"}))]), "manifest_peers");
    let error = refused(&with(&[("peerVersions", json!({"ferrobase": "*", "mail": "^^1"}))]), "manifest_range");
    assert_eq!(error.field, "peerVersions.mail");
    let error = refused(&with(&[("peerVersions", json!({"ferrobase": "*", "mail": "x"}))]), "manifest_range");
    assert_eq!(error.field, "peerVersions.mail");
    refused(&with(&[("optionalPeers", json!(["calendar"]))]), "manifest_peers");
    refused(&with(&[("optionalPeers", json!(["ferrobase"]))]), "manifest_peers");
    let peers = json!({"ferrobase": "*", "mail": "^1.2", "calendar": "^2"});
    refused(&with(&[("peerVersions", peers.clone()), ("optionalPeers", json!(["calendar", "calendar"]))]), "manifest_peers");

    let manifest = ok(&with(&[("peerVersions", peers), ("optionalPeers", json!(["calendar"]))]));
    assert_eq!(manifest.required_peers(), vec!["mail"]);
    assert_eq!(manifest.optional_peers, vec!["calendar".to_string()]);
}

fn with_sources(sources: Value) -> Value {
    with(&[("peerVersions", json!({"ferrobase": "*", "calendar": "^2"})), ("peerSources", sources)])
}

#[test]
fn peer_sources_name_npm_packages_of_peers() {
    let manifest = ok(&with_sources(json!({"calendar": "@acme/ferrobase-calendar"})));
    let expected: std::collections::BTreeMap<String, String> = [("calendar".to_string(), "@acme/ferrobase-calendar".to_string())].into();
    assert_eq!(manifest.peer_sources, expected);

    for (sources, field) in [
        (json!({"mail": "x"}), "peerSources.mail"),
        (json!({"ferrobase": "x"}), "peerSources.ferrobase"),
        (json!({"calendar": "../x"}), "peerSources.calendar"),
    ] {
        let error = refused(&with_sources(sources.clone()), "manifest_peer_sources");
        assert_eq!(error.field, field, "{sources}");
    }

    assert!(ok(&base()).peer_sources.is_empty());
}

/// D6, RL10: a value of `peerSources` is an npm name or a git spec of the command-line forms (a prefix is required).
#[test]
fn a_peer_source_may_be_a_git_spec() {
    for spec in ["git+https://h/a/b#v1", "github:a/b"] {
        assert_eq!(ok(&with_sources(json!({ "calendar": spec }))).peer_sources.get("calendar").map(String::as_str), Some(spec));
    }
    for spec in ["a/b", "git@h:a/b"] {
        let error = refused(&with_sources(json!({ "calendar": spec })), "manifest_peer_sources");
        assert_eq!(error.field, "peerSources.calendar", "{spec}");
    }
    let peers = json!({"ferrobase": "*", "cal": "^1", "cal2": "^1"});
    let sources = json!({"cal": "github:a/b", "cal2": "github:a/b"});
    let error = refused(&with(&[("peerVersions", peers), ("peerSources", sources)]), "manifest_peer_sources");
    assert_eq!(error.field, "peerSources.cal2");
    assert!(error.message.contains("have one git spec github:a/b"), "{}", error.message);
}

/// Two spellings of one host, repo and directory are one git source, at any commit.
#[test]
fn two_peer_sources_with_one_git_repo_are_refused() {
    let two = |first: &str, second: &str| {
        let peers = json!({"ferrobase": "*", "cal": "^1", "cal2": "^1"});
        with(&[("peerVersions", peers), ("peerSources", json!({"cal": first, "cal2": second}))])
    };
    for (first, second) in [
        ("github:a/b", "GITHUB:a/b"),
        ("github:a/b", "git+https://github.com/a/b"),
        ("github:a/b", "git+https://GitHub.com/A/B.git"),
        ("github:a/b#v1", "github:a/b#v2"),
        ("github:a/b#path:p", "git+https://github.com/a/b#v1::path:p"),
        ("git+https://h/a/b", "git+https://H:443/a/b.git"),
    ] {
        let error = refused(&two(first, second), "manifest_peer_sources");
        assert_eq!(error.field, "peerSources.cal2", "{first} {second}");
        assert!(error.message.contains(&format!("have one git spec {second}")), "{}", error.message);
    }
    // The twins: another repo, directory, forge or port, and a case that the host does not fold.
    for (first, second) in [
        ("github:a/b", "github:a/c"),
        ("github:a/b#path:p", "github:a/b#path:q"),
        ("github:a/b#path:p", "github:a/b"),
        ("github:a/b", "gitlab:a/b"),
        ("git+https://h/a/b", "git+https://h:8443/a/b"),
        ("git+https://h/a/b", "git+https://h/A/b"),
    ] {
        assert_eq!(ok(&two(first, second)).peer_sources.len(), 2, "{first} {second}");
    }
}

/// Final review I2: two keys of `peerSources` with one npm name are refused, and the message names both keys. The build
/// takes the first optional peer that matches and `ferrobase types` the last, so a duplicate would give two answers.
#[test]
fn two_peer_sources_with_one_npm_name_are_refused() {
    let peers = json!({"ferrobase": "*", "cal": "^1", "cal2": "^1"});
    let optional = json!(["cal", "cal2"]);
    let sources = json!({"cal": "@a/cal", "cal2": "@a/cal"});
    let value = with(&[("peerVersions", peers.clone()), ("optionalPeers", optional.clone()), ("peerSources", sources)]);
    let error = refused(&value, "manifest_peer_sources");
    assert_eq!(error.field, "peerSources.cal2");
    // The text of npm before git.
    for text in ["\"cal\"", "\"cal2\"", "have one npm name @a/cal"] {
        assert!(error.message.contains(text), "{text} is not in {}", error.message);
    }
    let error = refused(&with_sources(json!({"ferrobase": "@a/x"})), "manifest_peer_sources");
    assert!(error.message.contains("ferrobase is not a package; it has no npm name"), "{}", error.message);

    // The twin: one npm name each.
    let sources = json!({"cal": "@a/cal", "cal2": "@a/cal2"});
    let value = with(&[("peerVersions", peers), ("optionalPeers", optional), ("peerSources", sources)]);
    assert_eq!(ok(&value).peer_sources.len(), 2);
}

#[test]
fn peer_sources_of_every_peer_compile() {
    // peerVersions holds at most 256 keys, one of them `ferrobase`, so 255 sources is the most that a manifest can reach.
    let letter = |index: u32| char::from(b'a' + (index % 26) as u8);
    let mut peers = serde_json::Map::new();
    peers.insert("ferrobase".to_string(), json!("*"));
    let mut sources = serde_json::Map::new();
    for index in 0..255u32 {
        let name = format!("peer{}{}", letter(index / 26), letter(index));
        peers.insert(name.clone(), json!("^1"));
        sources.insert(name.clone(), json!(format!("pkg-{name}")));
    }
    let value = with(&[("peerVersions", Value::Object(peers)), ("peerSources", Value::Object(sources))]);
    assert_eq!(ok(&value).peer_sources.len(), 255);
}

#[test]
fn the_compiled_json_has_peer_sources() {
    let manifest = ok(&with_sources(json!({"calendar": "@acme/ferrobase-calendar"})));
    let text = manifest.to_json().expect("json");
    assert!(text.contains(r#""peerSources":{"calendar":"@acme/ferrobase-calendar"}"#), "{text}");
    let back: CompiledManifest = serde_json::from_str(&text).expect("parses");
    assert_eq!(back, manifest);
}

#[test]
fn config_and_secrets() {
    let key = |name: &str, value: Value| with(&[("config", json!({ name: value }))]);
    let days = json!({"type": "int", "default": 30, "description": "Days"});
    refused(&key("SyncDays", days.clone()), "manifest_key");
    refused(&key(&"a".repeat(49), days.clone()), "manifest_key");
    refused(&with(&[("secrets", json!({"1key": {"description": "A"}}))]), "manifest_key");
    refused(
        &with(&[("config", json!({"syncDays": days.clone()})), ("secrets", json!({"syncDays": {"description": "A"}}))]),
        "manifest_key",
    );
    refused(&key("syncDays", json!({"type": "int", "default": "30", "description": "Days"})), "manifest_key");
    refused(&key("syncDays", json!({"type": "int", "default": 1.5, "description": "Days"})), "manifest_key");
    refused(&key("syncDays", json!({"type": "int", "default": 9_223_372_036_854_775_808_u64, "description": "Days"})), "manifest_key");
    refused(&key("flag", json!({"type": "bool", "default": "true", "description": "Flag"})), "manifest_key");
    refused(&key("every", json!({"type": "duration", "default": 5, "description": "Every"})), "manifest_key");
    refused(&key("syncDays", json!({"type": "int", "default": 1, "description": ""})), "manifest_description");
    refused(&with(&[("secrets", json!({"token": {"description": "a\nb"}}))]), "manifest_description");
    refused(&key("syncDays", json!({"type": "float", "description": "Days"})), "manifest_field");

    let manifest = ok(&key("syncDays", days));
    assert_eq!(manifest.config.len(), 1);
    assert!(manifest.config.contains_key("syncDays"));
    ok(&key("a".repeat(48).as_str(), json!({"type": "duration", "default": "5m", "description": "Every"})));
    ok(&with(&[("secrets", json!({"token": {"description": "A token"}}))]));
}

/// `routeMemoryMb` (ruling 16 of user-sql-read): a whole number of MiB of at least 1. A manifest that gives it stores it
/// as the last key; a manifest with no value stores the JSON of an older binary (ruling 26), and that JSON reads back.
#[test]
fn route_memory() {
    let raised = ok(&with(&[("routeMemoryMb", json!(64))]));
    assert_eq!(raised.route_memory_mb, Some(64));
    let text = raised.to_json().expect("json");
    assert!(text.ends_with(r#","nativeModules":[],"routeMemoryMb":64}"#), "{text}");
    assert_eq!(serde_json::from_str::<CompiledManifest>(&text).expect("reads back"), raised);
    for bad in [json!(0), json!(1.5), json!(-1), json!("64"), json!(u64::from(u32::MAX) + 1)] {
        let error = refused(&with(&[("routeMemoryMb", bad.clone())]), "manifest_field");
        assert_eq!(error.field, "routeMemoryMb", "{bad}: {error}");
    }
    let plain = ok(&base());
    assert_eq!(plain.route_memory_mb, None);
    let text = plain.to_json().expect("json");
    assert!(!text.contains("routeMemoryMb"), "{text}");
    assert_eq!(serde_json::from_str::<CompiledManifest>(&text).expect("reads back"), plain);
}

#[test]
fn capabilities() {
    let caps = |value: Value| with(&[("capabilities", value)]);
    let manifest = ok(&caps(json!({"fetch": ["*.example.com", "api.example.com", "*"], "sql": true, "listen": ["imap"]})));
    assert!(manifest.capabilities.sql);
    assert_eq!(manifest.capabilities.fetch.len(), 3);
    for bad in ["exa mple.com", "-a.com", "*.*.com", "a..com", "a-.com", "A.com", "", "*.", &format!("{}.com", "a".repeat(64))] {
        refused(&caps(json!({ "fetch": [bad] })), "manifest_capability");
    }
    refused(&caps(json!({"fetch": ["a.com", "a.com"]})), "manifest_capability");
    refused(&caps(json!({"sql": false})), "manifest_capability");
    refused(&caps(json!({"listen": ["imap", "imap"]})), "manifest_capability");
    refused(&caps(json!({"listen": ["Imap"]})), "manifest_capability");
    refused(&caps(json!({"listen": ["-imap"]})), "manifest_capability");
    // One name rule for a JS manifest and a Rust decl (D8): a `-` after the first character is allowed.
    assert_eq!(ok(&caps(json!({"listen": ["mail-imap"]}))).capabilities.listen, ["mail-imap"]);
    refused(&caps(json!({"listen": [&"a".repeat(33)]})), "manifest_capability");
    assert!(!ok(&caps(json!({}))).capabilities.sql);
}

#[test]
fn csp_connect_src() {
    let csp = |list: Value| with(&[("csp", json!({ "connectSrc": list }))]);
    let compiled = ok(&csp(json!(["https://api.a.example", "WSS://Push.A.example:8443", "http://localhost:4200/"])));
    assert_eq!(compiled.csp.connect_src, ["https://api.a.example", "wss://push.a.example:8443", "http://localhost:4200"]);
    assert_eq!(ok(&base()).csp.connect_src, Vec::<String>::new());
    for bad in [
        "https://*.a.example",
        "https://a.example/x",
        "ftp://a.example",
        "https://u@a.example",
        "'self'",
        "*",
        "https://[::1]",
        "https://a.example\n",
    ] {
        let error = refused(&csp(json!([bad])), "manifest_csp");
        assert_eq!(error.field, "csp.connectSrc", "{bad}");
    }
    assert_eq!(
        refused(&csp(json!(["https://a.example", "HTTPS://A.example"])), "manifest_csp").message,
        "\"HTTPS://A.example\" is given two times"
    );
    let many: Vec<String> = (0..17).map(|i| format!("https://h{i}.example")).collect();
    assert!(refused(&csp(json!(many)), "manifest_csp").message.contains("more than 16"));
    assert_eq!(refused(&with(&[("csp", json!({ "scriptSrc": [] }))]), "manifest_field").field, "csp.scriptSrc");
}

/// Ruling C2: a stored manifest that an older binary wrote has no `csp`; it reads as no extra origin.
#[test]
fn a_stored_manifest_with_no_csp_reads_as_an_empty_list() {
    let manifest = ok(&base());
    let text = manifest.to_json().expect("json");
    let old = text.replacen(r#""csp":{"connectSrc":[]},"#, "", 1);
    assert_ne!(old, text, "the stored form had the key");
    let back: CompiledManifest = serde_json::from_str(&old).expect("parses");
    assert_eq!(back.csp.connect_src, Vec::<String>::new());
    assert_eq!(back, manifest);
}

/// Ruling C8: a stored row with a bad origin still reads, so it cannot stop `serve` or block its own uninstall. It
/// reaches no policy: the origins of a policy come from the manifest compiled again at start.
#[test]
fn a_stored_manifest_with_a_bad_origin_still_reads() {
    let manifest = ok(&with(&[("csp", json!({ "connectSrc": ["https://api.a.example"] }))]));
    let text = manifest.to_json().expect("json");
    let good = r#""csp":{"connectSrc":["https://api.a.example"]}"#;
    assert!(text.contains(good), "{text}");
    let stored = text.replacen(good, r#""csp":{"connectSrc":["*"]}"#, 1);
    assert_ne!(stored, text, "the bad origin is in the row");
    let back: CompiledManifest = serde_json::from_str(&stored).expect("the row reads");
    assert_eq!(back.csp.connect_src, vec!["*".to_string()]);
}

#[test]
fn client() {
    let client = |value: Value| with(&[("client", value)]);
    let (_tmp, dir) = package(&["routes/", "help/"]);
    let twin = client(json!({
        "routes": "routes",
        "nav": {"label": "Notes", "icon": "sticky-note", "order": 10},
        "settings": [{"id": "general", "label": "General", "component": "settings/General"}],
        "help": "help"
    }));
    let manifest = run(&dir, &twin).expect("spec 5.1 twin");
    assert_eq!(manifest.client.nav.as_ref().map(|nav| nav.order), Some(10));
    assert_eq!(manifest.client.settings.len(), 1);

    let screen = |id: &str, component: &str| json!({"id": id, "label": "General", "component": component});
    refused(&client(json!({"settings": [screen("general", "a"), screen("general", "b")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("general", "../x")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("general", "/x")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("general", "a/./b")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("General", "a")]})), "manifest_client");
    refused(&client(json!({"settings": [screen("general", "a b")]})), "manifest_client");
    refused(&client(json!({"settings": [{"id": "g", "label": "", "component": "a"}]})), "manifest_client");
    refused(&client(json!({"nav": {"label": "Notes", "icon": "Users", "order": 1}})), "manifest_client");
    refused(&client(json!({"nav": {"label": "", "icon": "users", "order": 1}})), "manifest_client");
    refused(&client(json!({"nav": {"label": "x".repeat(65), "icon": "users", "order": 1}})), "manifest_client");
    ok(&client(json!({"nav": {"label": "x".repeat(64), "icon": "users", "order": -1}})));
}

#[test]
fn client_slots_compile_and_round_trip() {
    let value = with(&[(
        "client",
        json!({
            "slotTypes": {"searchAdapters": "lib/search#SearchAdapter"},
            "slots": {"core.searchAdapters": "lib/a", "core.setupSteps": ["setup/a", {"module": "setup/b", "order": -5}]},
        }),
    )]);
    let manifest = ok(&value);
    let entry = |module: &str, order| SlotEntry { module: module.to_string(), order };
    assert_eq!(manifest.client.slot_types.get("searchAdapters").map(String::as_str), Some("lib/search#SearchAdapter"));
    assert_eq!(manifest.client.slots.get("core.searchAdapters"), Some(&vec![entry("lib/a", 0)]));
    assert_eq!(manifest.client.slots.get("core.setupSteps"), Some(&vec![entry("setup/a", 0), entry("setup/b", -5)]));

    let text = manifest.to_json().expect("json");
    let compiled = r#""slotTypes":{"searchAdapters":"lib/search#SearchAdapter"},"slots":{"core.searchAdapters":[{"module":"lib/a","order":0}],"core.setupSteps":[{"module":"setup/a","order":0},{"module":"setup/b","order":-5}]}"#;
    assert!(text.contains(compiled), "{text}");
    let back: CompiledManifest = serde_json::from_str(&text).expect("parses");
    assert_eq!(back, manifest);
}

#[test]
fn client_slot_values_are_checked() {
    let client = |value: Value| with(&[("client", value)]);
    let field = |value: Value| refused(&value, "manifest_client").field;

    let types = |name: &str, target: &str| client(json!({"slotTypes": { name: target }}));
    let long_name = format!("a{}", "b".repeat(64));
    for name in ["Search", "a-b", "1a", "", long_name.as_str()] {
        assert_eq!(field(types(name, "lib/search#T")), format!("client.slotTypes.{name}"), "{name:?}");
    }
    ok(&types(&format!("a{}", "B".repeat(63)), "lib/search#T"));
    let long_type = format!("lib/search#{}", "T".repeat(129));
    for target in [
        "lib/search",
        "lib/search#1x",
        "lib/search#",
        "#T",
        "lib/.hidden/search#T",
        "node_modules/x#T",
        "../search#T",
        "lib/../search#T",
        "/lib/search#T",
        "lib/search#T#U",
        "lib/search#a-b",
        "lib//search#T",
        "lib/#T",
        long_type.as_str(),
    ] {
        assert_eq!(field(types("search", target)), "client.slotTypes.search", "{target:?}");
    }
    ok(&types("search", &format!("lib/search#{}", "T".repeat(128))));
    ok(&types("search", "lib/search#$_x9"));
    let many: serde_json::Map<String, Value> = (0..65).map(|n| (format!("s{n}"), json!("lib/search#T"))).collect();
    assert_eq!(field(client(json!({ "slotTypes": Value::Object(many.clone()) }))), "client.slotTypes");
    let most: serde_json::Map<String, Value> = many.into_iter().take(64).collect();
    ok(&client(json!({ "slotTypes": Value::Object(most) })));

    let slots = |value: Value| client(json!({ "slots": value }));
    for key in ["Core.x", "core.", "core.x.y", "core", ".x", "app.x", "core.X", "core.a-b"] {
        assert_eq!(field(slots(json!({ key: "lib/a" }))), format!("client.slots.{key}"), "{key:?}");
    }
    let many: serde_json::Map<String, Value> = (0..65).map(|n| (format!("core.s{n}"), json!("lib/a"))).collect();
    assert_eq!(field(slots(Value::Object(many.clone()))), "client.slots");
    let most: serde_json::Map<String, Value> = many.into_iter().take(64).collect();
    ok(&slots(Value::Object(most)));

    let entries = |value: Value| slots(json!({ "core.steps": value }));
    assert_eq!(field(entries(json!("../a"))), "client.slots.core.steps[0].module");
    assert_eq!(field(entries(json!(["a", ".hidden/b"]))), "client.slots.core.steps[1].module");
    assert_eq!(field(entries(json!(["a", "node_modules/b"]))), "client.slots.core.steps[1].module");
    assert_eq!(field(entries(json!(["a", ""]))), "client.slots.core.steps[1].module");
    assert_eq!(field(entries(json!(["a", "a//b"]))), "client.slots.core.steps[1].module");
    assert_eq!(field(entries(json!(["a", {"module": "a/"}]))), "client.slots.core.steps[1].module");
    assert_eq!(field(entries(json!(["a", "a"]))), "client.slots.core.steps[1].module");
    assert_eq!(field(entries(json!(["a", {"module": "a", "order": 3}]))), "client.slots.core.steps[1].module");
    assert_eq!(field(entries(json!({"module": "a", "order": 1_000_001}))), "client.slots.core.steps[0].order");
    assert_eq!(field(entries(json!(["b", {"module": "a", "order": -1_000_001}]))), "client.slots.core.steps[1].order");
    ok(&entries(json!([{"module": "a", "order": 1_000_000}, {"module": "b", "order": -1_000_000}])));
    let list = |count: usize| entries(Value::Array((0..count).map(|n| json!(format!("lib/e{n}"))).collect()));
    ok(&list(16));
    assert_eq!(field(list(17)), "client.slots.core.steps");
    assert_eq!(field(list(0)), "client.slots.core.steps");
    ok(&list(1));
}

#[test]
fn a_slot_form_error_is_a_field_error() {
    let entries = |value: Value| with(&[("client", json!({ "slots": { "core.steps": value } }))]);
    for value in [json!({"module": "a", "x": 1}), json!({"module": "a", "order": "x"}), json!([{"module": "a", "order": 1.5}]), json!(5)] {
        let error = refused(&entries(value.clone()), "manifest_field");
        assert_eq!(error.field, "client.slots.core.steps", "{value}: {error}");
    }
    let error = refused(&with(&[("client", json!({ "slotTypes": { "search": 1 } }))]), "manifest_field");
    assert_eq!(error.field, "client.slotTypes.search", "{error}");
}

#[test]
fn native_modules_and_description() {
    let modules = |value: Value| with(&[("nativeModules", value)]);
    refused(&modules(json!(["React-Native"])), "manifest_native_module");
    refused(&modules(json!(["@op-engineering/op-sqlite", "@op-engineering/op-sqlite"])), "manifest_native_module");
    refused(&modules(json!(["@scope"])), "manifest_native_module");
    refused(&modules(json!(["@scope/"])), "manifest_native_module");
    refused(&modules(json!([""])), "manifest_native_module");
    refused(&modules(json!(["a".repeat(215)])), "manifest_native_module");
    assert_eq!(ok(&modules(json!(["@op-engineering/op-sqlite", "react-native-mmkv"]))).native_modules.len(), 2);
    ok(&modules(json!(["a".repeat(214)])));

    refused(&with(&[("description", json!(""))]), "manifest_description");
    refused(&with(&[("description", json!("a\nb"))]), "manifest_description");
    refused(&with(&[("description", json!("a".repeat(201)))]), "manifest_description");
    ok(&with(&[("description", json!("a".repeat(200)))]));
}

#[test]
fn the_version_is_checked() {
    assert_eq!(refused(&with(&[("version", json!("1.0"))]), "manifest_version").field, "version");
    assert_eq!(refused(&with(&[("version", json!("1.0.0+b"))]), "manifest_version").field, "version");
}

#[test]
fn a_type_error_names_its_field() {
    assert_eq!(refused(&with(&[("version", json!(1))]), "manifest_field").field, "version");
    let nav = json!({"nav": {"label": "Notes", "icon": "users", "order": 1.5}});
    assert_eq!(refused(&with(&[("client", nav)]), "manifest_field").field, "client.nav.order");
    let settings = json!({"settings": [{"id": 5, "label": "General", "component": "a"}]});
    assert_eq!(refused(&with(&[("client", settings)]), "manifest_field").field, "client.settings[0].id");
    assert_eq!(refused(&with(&[("peerVersions", json!({"ferrobase": 1}))]), "manifest_field").field, "peerVersions.ferrobase");
    // An unknown field and a missing field still name the field itself.
    let typo =
        json!({"name": "notes", "version": "1.0.0", "description": "Notes", "peerVersions": {"ferrobase": "*"}, "client": {"route": "r"}});
    assert_eq!(refused(&typo, "manifest_field").field, "client.route");
    assert_eq!(refused(&json!({"version": "1.0.0", "description": "Notes"}), "manifest_field").field, "name");
}

#[test]
fn the_clip_cuts_the_value_and_never_the_field_or_the_expected_fields() {
    let typo = json!({"name": "notes", "version": "1.0.0", "description": "Notes", "peerVersions": {"ferrobase": "*"}, "peerVersion": {}});
    let error = refused(&typo, "manifest_field");
    assert!(error.message.contains("`nativeModules`"), "the list of expected fields is whole: {error}");
    assert_eq!(error.field, "peerVersion");

    let long = "x".repeat(500);
    let mut typo = base();
    typo[long.as_str()] = json!(1);
    let error = refused(&typo, "manifest_field");
    assert!(error.message.contains("`nativeModules`") && error.message.contains("..."), "{error}");
    assert!(error.message.len() < 700, "the long name is cut: {}", error.message.len());

    let mut value = base();
    value["version"] = json!(long);
    let error = refused(&value, "manifest_version");
    assert!(error.message.len() < 400 && error.field == "version", "{error}");
}

#[test]
fn a_label_has_no_control_character_and_a_description_is_one_line() {
    let nav = |label: &str| with(&[("client", json!({"nav": {"label": label, "icon": "users", "order": 1}}))]);
    for label in ["a\nb", "a\u{0}b", "a\u{7f}", "a\u{85}b"] {
        refused(&nav(label), "manifest_client");
    }
    ok(&nav("Notes and more"));
    let screen = |label: &str| with(&[("client", json!({"settings": [{"id": "g", "label": label, "component": "a"}]}))]);
    refused(&screen("a\tb"), "manifest_client");
    ok(&screen("General"));
    for text in ["a\u{2028}b", "a\u{2029}b"] {
        refused(&with(&[("description", json!(text))]), "manifest_description");
        refused(&with(&[("config", json!({"k": {"type": "int", "description": text}}))]), "manifest_description");
    }
}

#[test]
fn a_list_or_a_map_has_at_most_256_entries() {
    let many = |count: usize, make: &dyn Fn(usize) -> String| (0..count).map(make).collect::<Vec<_>>();
    let modules = |count| with(&[("nativeModules", json!(many(count, &|i| format!("m{i}"))))]);
    ok(&modules(256));
    refused(&modules(257), "manifest_native_module");

    let fetch = |count| with(&[("capabilities", json!({"fetch": many(count, &|i| format!("h{i}.example.com"))}))]);
    ok(&fetch(256));
    refused(&fetch(257), "manifest_capability");
    let listen = |count| with(&[("capabilities", json!({"listen": many(count, &|i| format!("l{i}"))}))]);
    ok(&listen(256));
    refused(&listen(257), "manifest_capability");

    let settings = |count| {
        let screens: Vec<Value> = (0..count).map(|i| json!({"id": format!("s{i}"), "label": "S", "component": "a"})).collect();
        with(&[("client", json!({"settings": screens}))])
    };
    ok(&settings(256));
    refused(&settings(257), "manifest_client");

    let config = |count: usize| {
        let keys: serde_json::Map<String, Value> =
            (0..count).map(|i| (format!("k{i}"), json!({"type": "int", "description": "d"}))).collect();
        with(&[("config", Value::Object(keys))])
    };
    ok(&config(256));
    refused(&config(257), "manifest_key");
    let secrets = |count: usize| {
        let keys: serde_json::Map<String, Value> = (0..count).map(|i| (format!("k{i}"), json!({"description": "d"}))).collect();
        with(&[("secrets", Value::Object(keys))])
    };
    ok(&secrets(256));
    refused(&secrets(257), "manifest_key");

    let peers = |count: usize| {
        let mut peers = serde_json::Map::new();
        peers.insert("ferrobase".into(), json!("*"));
        for i in 0..count {
            peers.insert(format!("p{i}"), json!("^1"));
        }
        with(&[("peerVersions", Value::Object(peers))])
    };
    ok(&peers(255));
    refused(&peers(256), "manifest_peers");
}
