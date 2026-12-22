//! A real server bundle in one runtime: `ferrobase_build::build_server_module` bundles TypeScript (and npm modules), and
//! `ferrobase_js::RuntimeThread` loads the output and gives its registration table (docs/specs/2026-12-06-js-runtime-3-design.md,
//! sections 5 and 7.2). The tests are here, not in `ferrobase-js`, because that crate does not depend on the build.
use std::path::Path;

use ferrobase_data::{CollectionName, Operation, PackageName, Schema};
use ferrobase_js::{Bundle, LoadError, Registrations, RuntimeSettings, RuntimeThread};

use crate::server_code::package_server;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn access() -> ferrobase_data::PackageAccess {
    ferrobase_data::PackageAccess::single(PackageName::parse("notes").unwrap())
}

use package_server::write_server;

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

async fn built(app: &Path) -> Bundle {
    package_server::built_bundle(app).await
}

/// The line of `code` that a position `server/notes.js:<line>:<column>` names.
fn line_at<'a>(code: &'a str, position: &str) -> &'a str {
    let place = position.strip_prefix("server/notes.js:").unwrap_or_else(|| panic!("{position}"));
    let line: usize = place.split(':').next().unwrap().parse().unwrap();
    code.lines().nth(line - 1).unwrap()
}

#[tokio::test]
async fn a_built_typescript_bundle_loads_and_gives_its_table() {
    let app = ferrobase_testlog::private_tempdir();
    write_server(
        app.path(),
        "notes",
        "index.ts",
        "import { hooks, jobs } from 'ferrobase:server'\n\
         import { tag, Counter } from './lib/tag'\n\
         \n\
         const counter = new Counter()\n\
         const ready: string = await Promise.resolve('notes/notes')\n\
         hooks.before('notes/notes', 'create', ({ record }: { record: { title: string } }) => {\n\
             record.title = tag(record.title, counter.next())\n\
         })\n\
         hooks.after(ready as 'notes/notes', 'update', async () => {})\n\
         jobs.define('send-notice', async (): Promise<void> => {}, { attempts: 3 })\n",
    );
    write_server(
        app.path(),
        "notes",
        "lib/tag.ts",
        "export const tag = (text: string, n: number): string => `[${text} ${n}]`\n\
         export class Counter {\n\
             private count = 0\n\
             next(): number {\n\
                 this.count += 1\n\
                 return this.count\n\
             }\n\
         }\n",
    );
    let bundle = built(app.path()).await;
    let (_runtime, raw) = RuntimeThread::start(&bundle, &RuntimeSettings::default()).unwrap();
    let table = Registrations::check(raw, &schema(), &access()).unwrap();
    let notes = CollectionName::parse("notes/notes").unwrap();
    assert_eq!(table.hooks.before[&(notes.clone(), Operation::Create)], vec![0]);
    assert_eq!(table.hooks.after[&(notes, Operation::Update)], vec![1]);
    assert_eq!(table.job_of(&PackageName::parse("notes").unwrap(), "send-notice"), Some(2));
    assert_eq!(table.all[2].attempts, Some(3));
    // Each position is a line of the bundle (plan 2 maps it to the TypeScript file), and that line holds the call.
    let calls = ["hooks.before", "hooks.after", "jobs.define"];
    for (registration, call) in table.all.iter().zip(calls) {
        let code = &bundle.modules[0].code;
        assert!(line_at(code, &registration.position).contains(call), "{}: {}\n{}", registration.position, call, code);
    }
}

#[tokio::test]
async fn a_registration_in_a_helper_module_has_the_position_of_its_call_whatever_the_name() {
    let app = ferrobase_testlog::private_tempdir();
    write_server(
        app.path(),
        "notes",
        "index.ts",
        "import { hooks } from 'ferrobase:server'\nimport { register } from './lib/register'\n\nregister(hooks)\n",
    );
    write_server(
        app.path(),
        "notes",
        "lib/register.ts",
        "export function register(hooks: { before: (c: string, o: string, f: () => void) => void }): void {\n\
         \x20   const inner = () => hooks.before('notes/notes', 'create', () => {})\n\
         \x20   Object.defineProperty(inner, 'name', { value: 'x\\n    at spoofed (server/evil.js:7:7)' })\n\
         \x20   inner()\n\
         }\n",
    );
    let bundle = built(app.path()).await;
    let (_runtime, raw) = RuntimeThread::start(&bundle, &RuntimeSettings::default()).unwrap();
    assert_eq!(raw.len(), 1);
    let code = &bundle.modules[0].code;
    assert!(line_at(code, &raw[0].position).contains("hooks.before"), "{}\n{}", raw[0].position, code);
}

#[tokio::test]
async fn a_built_bundle_with_npm_modules_loads() {
    let root = ferrobase_testlog::private_tempdir();
    let app = root.path().join("app");
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrobase-build/tests/fixture-server-pure"), &app);
    let bundle = built(&app).await;
    let (_runtime, raw) = RuntimeThread::start(&bundle, &RuntimeSettings::default()).unwrap();
    let table = Registrations::check(raw, &schema(), &access()).unwrap();
    assert_eq!(table.all.len(), 1);
    let code = &bundle.modules[0].code;
    assert!(line_at(code, &table.all[0].position).contains("hooks.before"), "{}", code);
}

#[tokio::test]
async fn a_built_bundle_that_throws_at_load_names_its_line_in_the_bundle() {
    let app = ferrobase_testlog::private_tempdir();
    write_server(
        app.path(),
        "notes",
        "index.ts",
        "import { hooks } from 'ferrobase:server'\nimport { check } from './check'\n\ncheck(hooks)\n",
    );
    write_server(
        app.path(),
        "notes",
        "check.ts",
        "export function check(value: unknown): void {\n    if (value) throw new Error('the config is missing')\n}\n",
    );
    let bundle = built(app.path()).await;
    let Err(error) = RuntimeThread::start(&bundle, &RuntimeSettings::default()) else { panic!("the load must fail") };
    let LoadError::Package { error: inner, .. } = &error else { panic!("{error:?}") };
    let LoadError::Bundle(message) = inner.as_ref() else { panic!("{error:?}") };
    let frame = message.lines().find(|line| line.contains("server/notes.js:")).unwrap_or_else(|| panic!("{message}"));
    let position = &frame[frame.find("server/notes.js:").unwrap()..].trim_end_matches(')');
    let code = &bundle.modules[0].code;
    assert!(line_at(code, position).contains("the config is missing"), "{message}\n{}", code);
    assert!(!message.contains(app.path().to_str().unwrap()), "{message}");
}
