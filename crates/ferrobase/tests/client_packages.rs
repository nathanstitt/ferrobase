//! `App::client_packages`: the client parts of each package, read from the manifests (plan 4e, Task 2).
use std::{collections::BTreeMap, path::Path};

use ferrobase::app::App;

const SCHEMA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/data-step/packages/notes/schema.ts");

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// An app with the packages `notes` (client parts, a schema) and `extra` (a peer `notes`, no client), and a link to the
/// example's `node_modules` (the schema imports `@ferrobase/client/schema`).
fn app(notes_manifest: &str) -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    let notes = app.path().join("packages/notes");
    write(&notes.join("manifest.ts"), notes_manifest);
    write(&notes.join("schema.ts"), &std::fs::read_to_string(SCHEMA).unwrap());
    write(&notes.join("routes/index.tsx"), "export default function Index() { return null }\n");
    write(&notes.join("help/intro.md"), "---\ntitle: Intro\nsummary: Start here\n---\nHello\n");
    write(&notes.join("settings/general.tsx"), "export default function General() { return null }\n");
    write(
        &app.path().join("packages/extra/manifest.ts"),
        "export default { name: 'extra', version: '1.0.0', description: 'No client', peerVersions: { ferrobase: '*', notes: '^1' } }\n",
    );
    app
}

const PLAIN: &str = "export default {
    name: 'notes',
    version: '1.0.0',
    description: 'Notes',
    peerVersions: { ferrobase: '*' },
    client: {
        nav: { label: 'Notes', icon: 'notebook', order: 10 },
        settings: [{ id: 'general', label: 'General', component: 'settings/general' }],
    },
    nativeModules: ['react-native-keychain'],
}
";

const WITH_TOKENS: &str = "export default {
    name: 'notes',
    version: '1.0.0',
    description: 'Notes',
    peerVersions: { ferrobase: '*' },
    config: {
        hideTips: { type: 'bool', default: false, description: 'Hide the tips' },
        host: { type: 'string', default: 'notes.example.com', description: 'The host' },
    },
    client: {
        nav: { label: 'Notes', icon: 'notebook', order: 10 },
        helpTokens: { 'notes-host': { setting: 'host' } },
    },
}
";

async fn load(app: &Path) -> App {
    App::load(app, &ferrobase::core_package::ManagerRoles::NONE, ferrobase::rust_packages::compiled_in().unwrap()).await.unwrap()
}

#[tokio::test]
async fn client_packages_reads_the_manifests() {
    let dir = app(PLAIN);
    let packages = load(dir.path()).await.client_packages();
    assert_eq!(packages.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["extra", "notes"]);
    let (extra, notes) = (&packages[0], &packages[1]);

    assert_eq!(notes.version, "1.0.0");
    assert_eq!(notes.dir, dir.path().join("packages/notes"));
    assert_eq!(notes.companion_missing, None);
    assert_eq!(notes.routes.as_deref(), Some("routes"));
    assert_eq!(notes.help.as_deref(), Some("help"));
    assert_eq!(notes.schema.as_deref(), Some("schema.ts"));
    assert_eq!(notes.native_modules, ["react-native-keychain"]);
    let nav = notes.nav.as_ref().unwrap();
    assert_eq!((nav.label.as_str(), nav.icon.as_str(), nav.order), ("Notes", "notebook", 10));
    assert_eq!(notes.settings.len(), 1);
    assert_eq!(
        (notes.settings[0].id.as_str(), notes.settings[0].label.as_str(), notes.settings[0].component.as_str()),
        ("general", "General", "settings/general")
    );
    assert!(notes.has_client_parts());
    assert!(notes.required_peers.is_empty());

    assert_eq!(extra.required_peers, ["notes"]);
    assert_eq!(extra.routes, None);
    assert_eq!(extra.help, None);
    assert_eq!(extra.nav, None);
    assert!(extra.settings.is_empty());
    assert!(!extra.has_client_parts());
}

/// `notes` declares slots and has no other client part; `extra` gives entries and has no other client part.
const ONLY_SLOT_TYPES: &str = "export default {
    name: 'notes',
    version: '1.0.0',
    description: 'Notes',
    peerVersions: { ferrobase: '*' },
    client: { slotTypes: { searchAdapters: 'lib/search#SearchAdapter', setupSteps: 'lib/setup#SetupStep' } },
}
";

const ONLY_SLOTS: &str = "export default {
    name: 'extra',
    version: '1.0.0',
    description: 'Slot entries',
    peerVersions: { ferrobase: '*', notes: '^1', zeta: '*', alpha: '*' },
    optionalPeers: ['zeta', 'notes', 'alpha'],
    client: {
        slots: {
            'notes.setupSteps': ['setup/b', { module: 'setup/a', order: -5 }],
            'notes.searchAdapters': { module: 'search/adapter', order: 3 },
        },
    },
}
";

#[tokio::test]
async fn the_slots_and_the_optional_peers_of_a_package_are_read() {
    let dir = app(ONLY_SLOT_TYPES);
    write(&dir.path().join("packages/extra/manifest.ts"), ONLY_SLOTS);
    let packages = load(dir.path()).await.client_packages();
    let (extra, notes) = (&packages[0], &packages[1]);

    assert_eq!(
        notes.slot_types,
        BTreeMap::from([
            ("searchAdapters".to_string(), "lib/search#SearchAdapter".to_string()),
            ("setupSteps".to_string(), "lib/setup#SetupStep".to_string()),
        ])
    );
    assert!(notes.slots.is_empty());
    assert!(notes.optional_peers.is_empty());
    assert!(notes.has_client_parts());

    let entry =
        |slot: &str, module: &str, order| ferrobase_build::ClientSlotEntry { slot: slot.to_string(), module: module.to_string(), order };
    assert_eq!(
        extra.slots,
        [
            entry("notes.searchAdapters", "search/adapter", 3),
            entry("notes.setupSteps", "setup/b", 0),
            entry("notes.setupSteps", "setup/a", -5),
        ]
    );
    assert!(extra.slot_types.is_empty());
    assert_eq!(extra.optional_peers, ["alpha", "notes", "zeta"]);
    // The installed optional peer notes is not absent.
    assert_eq!(extra.absent_optional_peers, ["alpha", "zeta"]);
    assert!(notes.absent_optional_peers.is_empty());
    assert!(extra.has_client_parts());
}

#[tokio::test]
async fn the_help_tokens_and_the_bool_settings_of_a_package_have_their_full_keys() {
    let dir = app(WITH_TOKENS);
    let packages = load(dir.path()).await.client_packages();
    let notes = packages.iter().find(|p| p.name == "notes").unwrap();
    assert_eq!(notes.help_tokens, BTreeMap::from([("notes-host".to_string(), "pkg.notes.host".to_string())]));
    assert_eq!(notes.config_bools, ["pkg.notes.hideTips"]);
}

/// The `package.json` of [`mounts_app`]: the routes of each package mount below `app/a/(app)/`, its public routes below
/// `app/p/` (plan package-mounts, ruling 1).
const MOUNTS_PACKAGE_JSON: &str =
    r#"{"name": "mounts", "private": true, "type": "module", "ferrobase": {"packageRoutes": {"dir": "a/(app)", "publicDir": "p"}}}"#;

/// An app with the layouts `app/_layout.tsx`, `app/a/_layout.tsx`, `app/a/(app)/_layout.tsx` and `app/p/_layout.tsx`,
/// and the package `notes` with the route `x.tsx` and the public route `share/[id].tsx`, with a link to the example's
/// `node_modules`.
fn mounts_app() -> tempfile::TempDir {
    let app = ferrobase_testlog::private_tempdir();
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/node_modules").canonicalize().unwrap();
    std::os::unix::fs::symlink(modules, app.path().join("node_modules")).unwrap();
    write(&app.path().join("package.json"), MOUNTS_PACKAGE_JSON);
    let layout = "import { Slot } from 'one'\n\nexport default function Layout() {\n    return <Slot />\n}\n";
    for dir in ["app", "app/a", "app/a/(app)", "app/p"] {
        write(&app.path().join(dir).join("_layout.tsx"), layout);
    }
    let notes = app.path().join("packages/notes");
    write(
        &notes.join("manifest.ts"),
        "export default { name: 'notes', version: '1.0.0', description: 'Notes', peerVersions: { ferrobase: '*' }, \
         client: { routes: 'routes', publicRoutes: 'public-routes' } }\n",
    );
    write(&notes.join("routes/x.tsx"), "export default function X() { return 'MARKER_X' }\n");
    write(&notes.join("public-routes/share/[id].tsx"), "export default function Share() { return 'MARKER_SHARE' }\n");
    app
}

/// Task 3 of plan package-mounts: `serve` builds the app and answers a page of each mount with the shell page, and
/// the route table of the served entry has the page of `routes` below `app/a/(app)/` and the public page below `app/p/`.
#[tokio::test]
async fn a_served_app_answers_at_the_mounts() {
    let app = mounts_app();
    let data = ferrobase_testlog::private_tempdir();
    let server = crate::common::start_app(app.path(), data.path());
    let client = ferrobase_client_tls::builder().unwrap().build().unwrap();
    let get = |path: &str, accept: &str| client.get(format!("{}{path}", server.url)).header(reqwest::header::ACCEPT, accept).send();
    let shell = get("/", "text/html").await.unwrap().text().await.unwrap();
    for path in ["/a/notes/x", "/p/notes/share/1"] {
        let answer = get(path, "text/html").await.unwrap();
        assert_eq!(answer.status(), 200, "{path}");
        assert_eq!(answer.text().await.unwrap(), shell, "{path}: not the shell page");
    }
    let entry = shell
        .split("<script type=\"module\" src=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("no entry script in {shell}"));
    let table = get(entry, "*/*").await.unwrap().text().await.unwrap();
    for key in ["\"/app/a/(app)/notes/x.tsx\"", "\"/app/p/notes/share/[id].tsx\""] {
        assert!(table.contains(key), "the served route table has no {key}");
    }
    assert!(!table.contains("\"/app/notes/"), "the served route table has the old mount /notes");
}
