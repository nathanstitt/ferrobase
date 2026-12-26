//! The seed of a package in its server entry (plan 4d, Task 3): a package with a `seed.ts` has server code also with no
//! entry file, the generated entry registers the seed with `__registerSeed`, and the build refuses a default export that
//! is no function (`seed_shape`).
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, ServerBundle, ServerEntry, ServerPackageInput, build_server_bundle_with_files, server_entry};

const EXAMPLE_MODULES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example/node_modules");

fn write(app: &Path, relative: &str, text: &str) {
    let file = app.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// An app in a temporary directory with the files `files`, and a link to the `node_modules` of the example (fact C20).
fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = ferrobase_testlog::private_tempdir();
    std::os::unix::fs::symlink(Path::new(EXAMPLE_MODULES).canonicalize().unwrap(), dir.path().join("node_modules")).unwrap();
    for (relative, text) in files {
        write(dir.path(), relative, text);
    }
    dir
}

/// The server build of the package `demo` of `app`, with no entry file and the seed `seed.ts`.
async fn build(app: &Path) -> Result<ServerBundle, BuildError> {
    let dir: PathBuf = app.join("packages/demo");
    let inputs =
        [ServerPackageInput { name: "demo", dir: &dir, entry: None, version: "1.0.0", fields_module: None, seed: Some("seed.ts") }];
    build_server_bundle_with_files(app, &inputs, "app").await.0
}

fn code_of<'a>(bundle: &'a ServerBundle, file: &str) -> &'a str {
    match bundle.modules.iter().find(|module| module.file == file) {
        Some(module) => &module.code,
        None => panic!("no module {file}; the modules are {:?}", bundle.modules.iter().map(|m| m.file.as_str()).collect::<Vec<_>>()),
    }
}

const SEED: &str = "export default async (ctx) => { ctx.log.info('s', 'x') }\n";

/// E1: the package has no entry file, and its seed is in its entry.
#[tokio::test]
async fn a_seed_is_in_the_entry_of_its_package() {
    let dir = app(&[("packages/demo/seed.ts", SEED)]);
    assert_eq!(server_entry(&dir.path().join("packages/demo"), None, Some("seed.ts")), Some(ServerEntry::Generated));
    assert_eq!(ServerEntry::Generated.file(), None);
    let bundle = build(dir.path()).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    assert!(code_of(&bundle, "server/demo.js").contains("__registerSeed"), "{}", code_of(&bundle, "server/demo.js"));
}

/// G125: the seed and the files that only it imports are a lazy chunk of the entry, so that a runtime that runs no seed
/// does not load them. A file that the entry and the seed import is in one module only. The entry awaits the loader, so
/// that a seed that does not settle fails the load.
#[tokio::test]
async fn a_seed_and_its_imports_are_a_lazy_chunk() {
    let seed = "import { tag } from './server/tag.ts'\nimport { big } from './big.ts'\nexport default async (ctx) => { ctx.log.info('s', tag(big)) }\n";
    let dir = app(&[
        (
            "packages/demo/server/index.ts",
            "import { hooks } from 'ferrobase:server'\nimport { tag } from './tag.ts'\nhooks.use(tag('entry'))\n",
        ),
        ("packages/demo/server/tag.ts", "export const tag = (t: string): string => t + 'TAG_SHARED'\n"),
        ("packages/demo/big.ts", "export const big = 'SEED_ONLY_MARKER'\n"),
        ("packages/demo/seed.ts", seed),
    ]);
    let bundle = build(dir.path()).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    let entry = code_of(&bundle, "server/demo.js");
    assert!(!entry.contains("SEED_ONLY_MARKER"), "{entry}");
    assert!(entry.contains("import("), "{entry}");
    assert!(entry.contains("await __registerSeed("), "{entry}");
    let shared: Vec<&str> =
        bundle.modules.iter().filter(|module| module.code.contains("TAG_SHARED")).map(|module| module.file.as_str()).collect();
    assert_eq!(shared.len(), 1, "{shared:?}");
    let marked: Vec<&str> =
        bundle.modules.iter().filter(|module| module.code.contains("SEED_ONLY_MARKER")).map(|module| module.file.as_str()).collect();
    assert!(marked.len() == 1 && marked[0].starts_with("server/demo_"), "{marked:?}");
    for module in &bundle.modules {
        assert!(!module.code.contains("\"./demo.js\""), "{} imports the entry: {}", module.file, module.code);
    }
}

/// E2: the shapes of the default export, as the build reads them from the text.
#[tokio::test]
async fn seed_shapes() {
    let refused = [
        "export default { up() {} }\n",
        "export default 3\n",
        "export default class {}\n",
        "export const other = async () => {}\n",
        "export default defineSeed(3)\n",
        "export default defineSeed()\n",
        "const s = { run() {} }\nexport default s\n",
    ];
    for text in refused {
        let dir = app(&[("packages/demo/seed.ts", text)]);
        match build(dir.path()).await {
            Ok(_) => panic!("the seed `{text}` must be refused"),
            Err(error) => {
                assert_eq!(error.code(), "seed_shape", "{text}: {error}");
                assert!(error.to_string().contains("packages/demo/seed.ts"), "{text}: {error}");
            }
        }
    }
    let accepted = [
        "import { defineSeed } from '@ferrobase/client/seed'\nexport default defineSeed(async (ctx) => {})\n",
        "const s = async (ctx) => {}\nexport default s\n",
        "export default async function seed(ctx) {}\n",
        "export default function (ctx) {}\n",
        "export default (async (ctx) => {}) as never\n",
        "const s = async (ctx) => {}\nexport { s as default }\n",
    ];
    for text in accepted {
        let dir = app(&[("packages/demo/seed.ts", text)]);
        if let Err(error) = build(dir.path()).await {
            panic!("the seed `{text}` must build: {error}");
        }
    }
}

/// E3: with no seed in the manifest, the package has no server code.
#[test]
fn no_seed_no_registration() {
    let dir = app(&[("packages/demo/manifest.ts", "export default {}\n")]);
    assert_eq!(server_entry(&dir.path().join("packages/demo"), None, None), None);
}

/// A seed that the manifest names and that is no file is one error, with or without other server code.
#[tokio::test]
async fn a_missing_seed_file_is_one_error() {
    let with_entry = app(&[("packages/demo/server/index.ts", "export {}\n")]);
    let alone = app(&[("packages/demo/manifest.ts", "export default {}\n")]);
    for (dir, declared) in [(&with_entry, Some("server/index.ts")), (&alone, None)] {
        let package = dir.path().join("packages/demo");
        let entry = server_entry(&package, declared, Some("seed.ts"));
        assert!(entry.is_some(), "{declared:?}: the package has server code");
        let inputs = [ServerPackageInput {
            name: "demo",
            dir: &package,
            entry: declared,
            version: "1.0.0",
            fields_module: None,
            seed: Some("seed.ts"),
        }];
        let Err(error) = build_server_bundle_with_files(dir.path(), &inputs, "app").await.0 else {
            panic!("{declared:?}: the build must fail")
        };
        assert_eq!(error.code(), "file_refused", "{declared:?}: {error}");
        assert!(error.to_string().contains("packages/demo/seed.ts"), "{declared:?}: {error}");
    }
}

/// Q3 (fact B3): the import of `defineSeed` from the client is bundled, so the module has no import of it left.
#[tokio::test]
async fn a_seed_imports_the_client_seed_module() {
    let text =
        "import { defineSeed } from '@ferrobase/client/seed'\nexport default defineSeed(async (ctx) => { ctx.log.info('s', 'x') })\n";
    let dir = app(&[("packages/demo/seed.ts", text)]);
    let bundle = build(dir.path()).await.unwrap_or_else(|error| panic!("the build failed: {error}"));
    for module in &bundle.modules {
        assert!(!module.code.contains("@ferrobase/client"), "{} keeps the import: {}", module.file, module.code);
    }
    assert!(code_of(&bundle, "server/demo.js").contains("__registerSeed"));
}
