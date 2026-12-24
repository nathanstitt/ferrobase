//! The slot `notes.cards` of the example (plan client-slots, Task 7; spec 14.5): `notes` declares it, its peer `drive`
//! gives one entry, and the route `/notes/cards` shows the cards. The web build, the committed `ferrobase-slots.ts`
//! files with tsc, and `slot()` of the generated module run in QuickJS.
use std::{collections::BTreeMap, path::Path, process::Output};

use ferrobase::app::App;
use rquickjs::{CatchResultExt, Context, Function, Module, Runtime};
use serde_json::{Value, json};

use crate::common::{EXAMPLE, example_copy, ferrobase, guarded_output};

/// The text of drive's entry `slots/card.ts`, which the build keeps in the chunk of the entry.
const CARD_TEXT: &str = "Folders and files, also served over WebDAV";

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `tsc` of the project `project` (`tsc -p`, relative to `app`). `drive` is a project of its own (spec 14.4.6): the
/// app's project leaves it out.
fn tsc(app: &Path, project: &str) -> Output {
    let binary = Path::new(EXAMPLE).join("node_modules/.bin/tsc");
    assert!(binary.is_file(), "example/node_modules has no tsc: run `pnpm install` in example/ (this test does not skip)");
    std::process::Command::new(binary).args(["--noEmit", "--pretty", "false", "-p", project]).current_dir(app).output().unwrap()
}

/// The web build of the example puts drive's entry in a chunk of its own: not the entry chunk, and not the chunk of the
/// slot list (the entry is a lazy import).
#[test]
fn the_web_build_puts_the_entry_of_drive_in_its_own_chunk() {
    let app = example_copy();
    let out = ferrobase_testlog::private_tempdir();
    let web = out.path().join("web");
    let output = guarded_output(&mut ferrobase(&["build", "--app", app.path().to_str().unwrap(), "--out", web.to_str().unwrap()]));
    assert_eq!(output.status.code(), Some(0), "stderr: {}", text(&output.stderr));
    let manifest: Value = serde_json::from_slice(&std::fs::read(web.join("build.json")).unwrap()).unwrap();
    let entry = manifest["entry"].as_str().unwrap();
    let mut holding = Vec::new();
    for file in std::fs::read_dir(web.join("assets")).unwrap() {
        let path = file.unwrap().path();
        let code = std::fs::read_to_string(&path).unwrap_or_default();
        if path.extension().is_some_and(|e| e == "js") && code.contains(CARD_TEXT) {
            holding.push((format!("assets/{}", path.file_name().unwrap().to_string_lossy()), code));
        }
    }
    assert_eq!(holding.len(), 1, "{:?}", holding.iter().map(|(name, _)| name).collect::<Vec<_>>());
    let (name, code) = &holding[0];
    assert_ne!(name, entry);
    assert!(!code.contains("notes.cards"), "{name} holds the slot list: {code}");
}

/// The committed slot files of the example are what `ferrobase types` writes, and tsc accepts the example with them.
/// Twin: an entry that does not satisfy `NoteCard` is a tsc error in drive's slot file.
#[test]
fn tsc_accepts_the_example_with_its_slot_files() {
    let app = example_copy();
    let output = guarded_output(&mut ferrobase(&["types", "--app", app.path().to_str().unwrap()]));
    assert_eq!(output.status.code(), Some(0), "stderr: {}", text(&output.stderr));
    for file in ["ferrobase-slots.ts", "packages/notes/ferrobase-slots.ts", "packages/drive/ferrobase-slots.ts"] {
        let committed = std::fs::read_to_string(Path::new(EXAMPLE).join(file)).unwrap();
        assert_eq!(std::fs::read_to_string(app.path().join(file)).unwrap(), committed, "{file} is not current: run `ferrobase types`");
    }
    for project in [".", "packages/drive"] {
        let output = tsc(app.path(), project);
        assert_eq!(output.status.code(), Some(0), "{project}\nstdout:\n{}\nstderr:\n{}", text(&output.stdout), text(&output.stderr));
    }

    let card = app.path().join("packages/drive/slots/card.ts");
    let source = std::fs::read_to_string(&card).unwrap();
    std::fs::write(&card, source.replace("title: 'Drive'", "title: 7")).unwrap();
    let output = tsc(app.path(), "packages/drive");
    let stdout = text(&output.stdout);
    assert_ne!(output.status.code(), Some(0), "{stdout}");
    let errors: Vec<&str> = stdout.lines().filter(|line| line.contains("error TS")).collect();
    assert!(!errors.is_empty() && errors.iter().all(|line| line.starts_with("packages/drive/ferrobase-slots.ts")), "{stdout}");
}

/// `slot()` of the module `ferrobase:packages` of the example, run in QuickJS: a slot name of data that is a key of
/// `Object.prototype` gives an empty list, and `notes.cards` gives the one entry of drive.
#[tokio::test]
async fn slot_of_the_example_runs() {
    let app = App::load(Path::new(EXAMPLE), &ferrobase::core_package::ManagerRoles::NONE, ferrobase::rust_packages::compiled_in().unwrap())
        .await
        .unwrap();
    let mounts = ferrobase_build::package_mounts(Path::new(EXAMPLE)).unwrap();
    let code = ferrobase_build::packages_module_for_tests(
        &app.client_packages(),
        &BTreeMap::new(),
        &mounts,
        &ferrobase_data::BuildIdentity::unknown(),
    );
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    let results = context.with(|ctx| -> Value {
        let (module, done) =
            Module::declare(ctx.clone(), "ferrobase:packages", code.as_str()).catch(&ctx).unwrap().eval().catch(&ctx).unwrap();
        done.finish::<()>().catch(&ctx).unwrap();
        ctx.globals().set("slot", module.get::<_, Function>("slot").catch(&ctx).unwrap()).unwrap();
        // A value that is no list is given as its type, so that a wrong value fails the assertion, not the script.
        let read = "JSON.stringify(['__proto__', 'constructor', 'toString', 'notes.cards'].map((name) => slot(name)).map((list) => \
                    Array.isArray(list) ? list.map((e) => ({ slot: e.slot, package: e.package, order: e.order, load: typeof e.load, \
                    frozen: Object.isFrozen(e) })) : typeof list))";
        serde_json::from_str(&ctx.eval::<String, _>(read).catch(&ctx).unwrap()).unwrap()
    });
    let drive = json!({ "slot": "notes.cards", "package": "drive", "order": 0, "load": "function", "frozen": true });
    assert_eq!(results, json!([[], [], [], [drive]]));
}
