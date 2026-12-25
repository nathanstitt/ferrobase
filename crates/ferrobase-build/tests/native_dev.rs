//! The native dev engine of the product (`DevNative`): its env files, its React Compiler cache, its bundle with the
//! lowering step, its errors and its stub of React Native's HMR client (spec 8 of part 5e).
use crate::flow_package::TYPED_INDEX;
use crate::native_app;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use ferrobase_build::dev::{ChangeKind, ClientUpdate, FileChange, PageChange, Patch};
use ferrobase_build::{
    BundleError, Bytecode, Cancel, ClientPackage, CompileWatch, DevNative, Diagnostic, MissingSet, NativeDevBundle, NativeDevOptions,
    NativeDevOutput, NativeOptions, NativeTask, Platform, build_native, head_line, stale_style_entries,
};
use native_app::{App, fixture, options};
use rquickjs::CatchResultExt;

const PLATFORMS: [Platform; 2] = [Platform::Ios, Platform::Android];

fn chunk(platform: Platform, task: &NativeTask) -> &str {
    &output(platform, task).chunk
}

fn output(platform: Platform, task: &NativeTask) -> &NativeDevOutput {
    match &task.build {
        Ok(output) => output,
        Err(errors) => panic!("{platform}: the task failed: {errors:#?}"),
    }
}

fn errors(task: &NativeTask) -> &[Diagnostic] {
    match &task.build {
        Ok(_) => panic!("the task built; it must fail"),
        Err(errors) => errors,
    }
}

fn change(path: PathBuf, kind: ChangeKind) -> FileChange {
    FileChange { path, kind }
}

fn update(path: PathBuf) -> FileChange {
    change(path, ChangeKind::Update)
}

async fn start(app: &App) -> (DevNative, NativeTask) {
    // Fast Refresh on, as the product starts it: a change of JavaScript is `Code` for a client, not a reload.
    DevNative::start(&app.root, NativeDevOptions { fast_refresh: true, ..options(Platform::Ios) }).await.unwrap()
}

/// The patch of `client` in `task`.
fn patch_of<'a>(task: &'a NativeTask, client: &str) -> &'a Patch {
    task.updates
        .iter()
        .find_map(|update| match update {
            ClientUpdate::Patch { client: c, patch } if c == client => Some(patch),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no patch for {client}: {:#?}", task.updates))
}

/// The home page of the fixture with the marker `marker` in place of its own.
fn home_page(app: &App, marker: &str) -> String {
    app.read("app/index.tsx").replace("MARKER_HOME", marker)
}

/// Puts a top-level use of each name of `names` into `app/index.tsx`: the dead-code step keeps a value that app code
/// uses (ruling R18), so the chunk holds the value of each name.
fn use_env(app: &App, names: &[&str]) {
    let index = app.read("app/index.tsx");
    let uses: String = names.iter().map(|name| format!("(globalThis as Record<string, unknown>).{name} = process.env.{name}\n")).collect();
    app.write("app/index.tsx", format!("{index}\n{uses}"));
}

/// A guard (no red run: `DevNative::start` reads the env files of `EnvMode::Development` since Task 2).
#[tokio::test]
async fn a_dev_build_reads_the_development_env_files() {
    let app = App::new();
    app.write(".env.development", "FERROBASE_PUBLIC_X=from-env-development\n");
    app.write(".env.production", "FERROBASE_PUBLIC_X=from-env-production\nFERROBASE_PUBLIC_Y=only-in-env-production\n");
    use_env(&app, &["FERROBASE_PUBLIC_X", "FERROBASE_PUBLIC_Y"]);
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&app.root, options(platform)).await.unwrap();
        let chunk = chunk(platform, &task);
        assert!(chunk.contains("from-env-development"), "{platform}: the value of .env.development is not in the chunk");
        for production in ["from-env-production", "only-in-env-production"] {
            assert!(!chunk.contains(production), "{platform}: the chunk has the value {production} of .env.production");
        }
        dev.close().await.unwrap();
    }
}

/// A guard (no red run, as above): a name that is not public gets no value, also when app code reads it.
#[tokio::test]
async fn a_secret_of_env_local_is_not_in_the_chunk() {
    let app = App::new();
    app.write(".env.local", "SECRET_TOKEN=local-secret-a1b2c3\nFERROBASE_PUBLIC_SEEN=public-local-value\n");
    app.write(".env.development.local", "OTHER_SECRET=local-secret-d4e5f6\n");
    use_env(&app, &["SECRET_TOKEN", "OTHER_SECRET", "FERROBASE_PUBLIC_SEEN"]);
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&app.root, options(platform)).await.unwrap();
        let chunk = chunk(platform, &task);
        // The public value of the same file is there: the file was read.
        assert!(chunk.contains("public-local-value"), "{platform}: .env.local was not read");
        for secret in ["local-secret-a1b2c3", "local-secret-d4e5f6"] {
            assert!(!chunk.contains(secret), "{platform}: the chunk has the secret {secret}");
        }
        dev.close().await.unwrap();
    }
}

/// `Build::NativeDev` has its own key: a dev start on the cache of a `build-native` run compiles each file again, and
/// a second dev start on the same cache finds each entry of the first.
#[tokio::test]
async fn the_compiler_cache_of_dev_is_not_the_cache_of_production() {
    let app = App::new();
    let work = ferrobase_testlog::private_tempdir();
    let cache = work.path().join("cache");
    let production = NativeOptions {
        platform: Platform::Ios,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: Some(cache.clone()),
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    };
    let built = build_native(&app.root, &work.path().join("native"), &production).await.unwrap();
    let compiled = built.react_compiler.cache_misses;
    assert!(compiled > 0 && built.react_compiler.cache_hits == 0, "the production build compiled nothing: {:?}", built.react_compiler);
    let dev_options = || ferrobase_build::NativeDevOptions { cache: Some(cache.clone()), ..options(Platform::Ios) };
    let (dev, task) = DevNative::start(&app.root, dev_options()).await.unwrap();
    chunk(Platform::Ios, &task);
    let first = &task.react_compiler;
    assert_eq!((first.cache_hits, first.cache_misses), (0, compiled), "the dev start used the entries of production: {first:?}");
    dev.close().await.unwrap();
    // The cache is in use: a second dev start finds each entry of the first.
    let (dev, task) = DevNative::start(&app.root, dev_options()).await.unwrap();
    let second = &task.react_compiler;
    assert_eq!((second.cache_hits, second.cache_misses), (compiled, 0), "the second dev start: {second:?}");
    dev.close().await.unwrap();
}

// Task 9: the engine of the product.

#[tokio::test]
async fn the_bundle_is_lowered_one_time_for_one_build() {
    let app = App::new();
    let original = app.read("app/index.tsx");
    for platform in PLATFORMS {
        app.write("app/index.tsx", &original);
        let (dev, task) = DevNative::start(&app.root, options(platform)).await.unwrap();
        output(platform, &task);
        assert_eq!(dev.platform(), platform);
        let (first, second) = tokio::join!(dev.bundle(), dev.bundle());
        let (first, second) = (first.unwrap(), second.unwrap());
        assert!(Arc::ptr_eq(&first, &second), "{platform}: two texts for one build");
        assert_eq!(dev.lowerings(), 1, "{platform}");
        // The text for Hermes (spec 8), with the notice line first.
        assert!(first.build_text.starts_with("// Copied from vxrn"), "{platform}: {}", &first.build_text[..80]);
        assert!(first.build_text.trim_end().ends_with("})();"), "{platform}: no module scope");
        assert!(first.build_text.contains("MARKER_HOME"), "{platform}");
        assert!(first.map.is_none(), "{platform}: a map with maps off");
        let index = app.write("app/index.tsx", home_page(&app, "MARKER_HOME_BUNDLE_2"));
        output(platform, &dev.change(&[update(index)]).await);
        let third = dev.bundle().await.unwrap();
        assert!(!Arc::ptr_eq(&first, &third), "{platform}: the text of the earlier build");
        assert!(third.build_text.contains("MARKER_HOME_BUNDLE_2"), "{platform}");
        assert_eq!(dev.lowerings(), 2, "{platform}");
        dev.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_change_with_no_bundle_request_runs_no_lowering() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let original = app.read("app/index.tsx");
    for n in 0..3 {
        let index = app.write("app/index.tsx", original.replace("MARKER_HOME", &format!("MARKER_HOME_{n}")));
        output(Platform::Ios, &dev.change(&[update(index)]).await);
    }
    assert_eq!(dev.lowerings(), 0);
    dev.close().await.unwrap();
}

/// A package with Flow types and no `@flow` comment, with maps on (the mapped path of the transforms).
#[tokio::test]
async fn a_flow_package_without_a_flow_comment_loads_in_dev() {
    let app = App::new();
    app.write("node_modules/typed-dev/package.json", "{\"name\": \"typed-dev\", \"version\": \"1.0.0\", \"main\": \"index.js\"}");
    app.write("node_modules/typed-dev/index.js", TYPED_INDEX);
    app.write("node_modules/typed-dev/t.js", "export type T = string\n");
    let index = app.read("app/index.tsx");
    app.write(
        "app/index.tsx",
        format!(
            "import {{ addCode, MARKER_TYPED }} from 'typed-dev'\n{index}\n(globalThis as Record<string, unknown>).typed = addCode(MARKER_TYPED, new Error())\n"
        ),
    );
    let (dev, task) = DevNative::start(&app.root, NativeDevOptions { maps: true, ..options(Platform::Ios) }).await.unwrap();
    assert!(task.build.is_ok(), "{:#?}", task.build.as_ref().err());
    assert!(chunk(Platform::Ios, &task).contains("MARKER_TYPED"));
    dev.close().await.unwrap();
}

/// A package script with a class field with no value loses it in dev with maps on (the mapped path of the
/// transforms), as in the production build.
#[tokio::test]
async fn a_package_field_with_no_value_is_removed_in_dev_with_maps() {
    let app = App::new();
    app.write("node_modules/fields-dev/package.json", "{\"name\": \"fields-dev\", \"version\": \"1.0.0\", \"main\": \"index.js\"}");
    app.write("node_modules/fields-dev/index.js", "export class A { childOnlyField; marker = 'MARKER_FIELDS'; }\n");
    let index = app.read("app/index.tsx");
    app.write(
        "app/index.tsx",
        format!("import {{ A }} from 'fields-dev'\n{index}\n(globalThis as Record<string, unknown>).fields = new A()\n"),
    );
    let (dev, task) = DevNative::start(&app.root, NativeDevOptions { maps: true, ..options(Platform::Ios) }).await.unwrap();
    assert!(task.build.is_ok(), "{:#?}", task.build.as_ref().err());
    let chunk = chunk(Platform::Ios, &task);
    assert!(chunk.contains("MARKER_FIELDS"), "the package is not in the chunk");
    assert!(!chunk.contains("childOnlyField"), "the field with no value is in the chunk");
    dev.close().await.unwrap();
}

/// Package source installed in `node_modules` (a client package's companion, given through the watch) keeps its class
/// field with no value in dev with maps on; a plain package loses its field.
#[tokio::test]
async fn a_companion_keeps_its_fields_in_dev_with_maps() {
    let app = App::new();
    app.write(
        "node_modules/@acme/fields-client/package.json",
        "{\"name\": \"@acme/fields-client\", \"version\": \"1.0.0\", \"main\": \"lib.js\"}",
    );
    app.write("node_modules/@acme/fields-client/lib.js", "export class P { pkgSourceField; marker = 'MARKER_PKG_SOURCE'; }\n");
    app.write("node_modules/fields-plain/package.json", "{\"name\": \"fields-plain\", \"version\": \"1.0.0\", \"main\": \"index.js\"}");
    app.write("node_modules/fields-plain/index.js", "export class Q { plainOnlyField; marker = 'MARKER_PLAIN'; }\n");
    let index = app.read("app/index.tsx");
    app.write(
        "app/index.tsx",
        format!(
            "import {{ P }} from '@acme/fields-client'\nimport {{ Q }} from 'fields-plain'\n{index}\n(globalThis as Record<string, unknown>).fields = [new P(), new Q()]\n"
        ),
    );
    let package = ClientPackage {
        name: "fields".into(),
        version: "1.0.0".into(),
        dir: app.root.join("node_modules/@acme/fields-client").canonicalize().unwrap(),
        companion: Some("@acme/fields-client".into()),
        companion_missing: None,
        routes: None,
        public_routes: None,
        nav: None,
        settings: Vec::new(),
        help: None,
        native_modules: Vec::new(),
        schema: None,
        required_peers: Vec::new(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: std::collections::BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: std::collections::BTreeMap::new(),
        config_bools: Vec::new(),
    };
    let options =
        NativeDevOptions { maps: true, watch: CompileWatch::default().with_client_packages(vec![package]), ..options(Platform::Ios) };
    let (dev, task) = DevNative::start(&app.root, options).await.unwrap();
    assert!(task.build.is_ok(), "{:#?}", task.build.as_ref().err());
    let chunk = chunk(Platform::Ios, &task);
    assert!(chunk.contains("MARKER_PKG_SOURCE") && chunk.contains("MARKER_PLAIN"), "the packages are not in the chunk");
    assert!(chunk.contains("pkgSourceField"), "the field of package source was removed");
    assert!(!chunk.contains("plainOnlyField"), "the field of the plain package is in the chunk");
    dev.close().await.unwrap();
}

#[tokio::test]
async fn a_failed_first_build_has_no_bundle() {
    let app = App::new();
    let good = app.read("app/index.tsx");
    let index = app.write("app/index.tsx", "export default function (");
    let (dev, task) = start(&app).await;
    errors(&task);
    match dev.bundle().await {
        Err(BundleError::NoGoodBuild(errors)) => {
            assert!(errors.iter().any(|e| e.code == "syntax_error" && e.file.as_deref() == Some("app/index.tsx")), "{errors:#?}");
        }
        other => panic!("no good build: {other:?}"),
    }
    app.write("app/index.tsx", &good);
    output(Platform::Ios, &dev.change(&[update(index)]).await);
    let bundle = dev.bundle().await.unwrap();
    assert!(bundle.build_text.contains("MARKER_HOME"));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn a_failed_later_build_keeps_the_last_good_bundle() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let good = dev.bundle().await.unwrap();
    let index = app.write("app/index.tsx", "export default function (");
    errors(&dev.change(&[update(index)]).await);
    let after = dev.bundle().await.unwrap();
    assert!(Arc::ptr_eq(&good, &after), "the bundle after a failed build is not the last good one");
    assert_eq!(dev.lowerings(), 1);
    dev.close().await.unwrap();
}

/// As 5d Task 12, on the native engine: a client, a syntax error, then the fix, twice; the fix reaches the client as a
/// patch (the exception after a failed batch).
#[tokio::test]
async fn a_syntax_error_then_its_fix() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let good = home_page(&app, "NATIVE_FIXED");
    for _ in 0..2 {
        let index = app.write("app/index.tsx", "export default function (");
        let task = dev.change(&[update(index.clone())]).await;
        let [error] = errors(&task) else { panic!("one error: {:#?}", task.build.as_ref().err()) };
        assert_eq!((error.code.as_str(), error.file.as_deref()), ("syntax_error", Some("app/index.tsx")), "{error:#?}");
        assert!(error.line.is_some() && error.column.is_some(), "{error:#?}");
        app.write("app/index.tsx", &good);
        let task = dev.change(&[update(index)]).await;
        output(Platform::Ios, &task);
        let patch = patch_of(&task, "c1");
        assert!(patch.code.contains("NATIVE_FIXED"), "{}", patch.code);
        // Lowered: the text for Hermes has no `import.meta` (the engine's patch has `import.meta.hot`).
        assert!(!patch.code.contains("import.meta"), "the patch is not lowered: {}", patch.code);
        dev.delivered(&patch.file.clone()).await;
        assert_eq!(task.page_change, PageChange::Code);
    }
    dev.close().await.unwrap();
}

/// As 5d Task 12: `lib/platform.native.ts` is the module that the home page imports.
#[tokio::test]
async fn a_module_deleted_under_an_importer_fails_and_its_restore_builds() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let platform = app.root.join("lib/platform.native.ts");
    let text = std::fs::read_to_string(&platform).unwrap();
    std::fs::remove_file(&platform).unwrap();
    let task = dev.change(&[change(platform.clone(), ChangeKind::Delete)]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.code == "unresolved_import" && d.file.as_deref() == Some("app/index.tsx")), "{found:#?}");
    app.write("lib/platform.native.ts", text.replace("'native'", "'NATIVE_RESTORED'"));
    let task = dev.change(&[change(platform, ChangeKind::Create)]).await;
    output(Platform::Ios, &task);
    assert!(patch_of(&task, "c1").code.contains("NATIVE_RESTORED"), "{:#?}", task.updates);
    assert_eq!(task.page_change, PageChange::Code);
    dev.close().await.unwrap();
}

/// A rename in one batch (an editor's rename or a `git checkout`): a create, a delete, and the importer changed to the
/// new name. The build after the HMR stage cannot resolve the deleted file; a full build reads the graph again.
#[tokio::test]
async fn a_rename_with_its_importer_in_one_batch_patches_the_client() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let platform = app.root.join("lib/platform.native.ts");
    let text = std::fs::read_to_string(&platform).unwrap();
    let other = app.write("lib/other-platform.ts", text.replace("'native'", "'NATIVE_RENAMED'"));
    std::fs::remove_file(&platform).unwrap();
    let index = app.write("app/index.tsx", app.read("app/index.tsx").replace("lib/platform'", "lib/other-platform'"));
    let task = dev.change(&[change(other, ChangeKind::Create), change(platform, ChangeKind::Delete), update(index)]).await;
    output(Platform::Ios, &task);
    assert!(patch_of(&task, "c1").code.contains("NATIVE_RENAMED"), "{:#?}", task.updates);
    assert!(dev.bundle().await.unwrap().build_text.contains("NATIVE_RENAMED"));
    dev.close().await.unwrap();
}

#[tokio::test]
async fn a_full_build_reads_a_new_route() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    app.write(
        "app/extra.tsx",
        "import { View } from 'react-native'\n\nexport default function Extra() {\n    return <View nativeID=\"MARKER_EXTRA\" />\n}\n",
    );
    let task = dev.full_build().await.unwrap();
    output(Platform::Ios, &task);
    assert_eq!(task.updates, vec![ClientUpdate::FullReload { client: "c1".into(), reason: "full build".into() }]);
    assert_eq!(task.page_change, PageChange::Reload("full build".into()));
    assert!(dev.bundle().await.unwrap().build_text.contains("MARKER_EXTRA"), "the new route is not in the bundle");
    dev.close().await.unwrap();
}

/// Spec 8: no client speaks Metro's protocol, because React Native's `HMRClient` is a stub.
#[tokio::test]
async fn the_stub_replaces_the_hmr_client() {
    let app = App::new();
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&app.root, options(platform)).await.unwrap();
        let chunk = chunk(platform, &task);
        assert!(chunk.contains("ferrobase-hmr-client-stub"), "{platform}: the stub is not in the chunk");
        assert!(!chunk.contains("register-entrypoints"), "{platform}: the stock HMR client is in the chunk");
        assert!(!chunk.contains("Libraries/Utilities/HMRClient.js"), "{platform}: the stock HMR client is in the chunk");
        dev.close().await.unwrap();
    }
}

/// The method names of the object that React Native's `HMRClient.js` exports by default.
fn stock_hmr_client_methods() -> Vec<String> {
    use oxc::ast::ast::{ExportDefaultDeclarationKind, Expression, ObjectPropertyKind, Statement};
    let path = fixture().join("node_modules/react-native/Libraries/Utilities/HMRClient.js");
    let source = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("React Native has no module at Libraries/Utilities/HMRClient.js: the stub rule of spec 8 must change ({error})")
    });
    let plain = ferrobase_build::strip_flow_for_tests("node_modules/react-native/Libraries/Utilities/HMRClient.js", &source).unwrap();
    let allocator = oxc::allocator::Allocator::default();
    let parsed = oxc::parser::Parser::new(&allocator, &plain, oxc::span::SourceType::mjs()).parse();
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let exported = parsed
        .program
        .body
        .iter()
        .find_map(|statement| match statement {
            Statement::ExportDefaultDeclaration(export) => match &export.declaration {
                ExportDefaultDeclarationKind::Identifier(name) => Some(name.name.to_string()),
                _ => None,
            },
            _ => None,
        })
        .expect("HMRClient.js has no `export default <name>`");
    let object = parsed
        .program
        .body
        .iter()
        .find_map(|statement| {
            let Statement::VariableDeclaration(declaration) = statement else { return None };
            declaration.declarations.iter().find_map(|d| match (&d.id, &d.init) {
                (pattern, Some(Expression::ObjectExpression(object)))
                    if pattern.get_identifier_name().is_some_and(|n| n == exported.as_str()) =>
                {
                    Some(object)
                }
                _ => None,
            })
        })
        .expect("the default export of HMRClient.js is no object");
    object
        .properties
        .iter()
        .filter_map(|property| match property {
            ObjectPropertyKind::ObjectProperty(property) => property.key.static_name().map(|name| name.display().to_string()),
            ObjectPropertyKind::SpreadProperty(_) => None,
        })
        .collect()
}

#[tokio::test]
async fn the_stub_has_each_function_of_the_stock_hmr_client() {
    let stock = stock_hmr_client_methods();
    assert!(stock.iter().any(|name| name == "setup"), "{stock:?}");
    let app = App::new();
    let (dev, task) = start(&app).await;
    let chunk = chunk(Platform::Ios, &task);
    // The module of the stub: from its id to the next module of the chunk.
    let at = chunk.find("ferrobase-hmr-client-stub").expect("the stub");
    let end = chunk[at..].find("//#region").map_or(chunk.len(), |end| at + end);
    let stub = &chunk[at..end];
    for name in &stock {
        assert!(stub.contains(&format!("{name}()")), "the stub has no {name}: {stub}");
    }
    dev.close().await.unwrap();
}

#[test]
fn the_head_line_is_one_line_of_valid_javascript() {
    let bundle = |build| NativeDevBundle { build, build_text: Arc::from(""), map: None };
    let line = head_line("s\"x", &bundle(3), Platform::Ios, "c", "k");
    assert!(line.ends_with('\n'), "{line:?}");
    assert!(!line[..line.len() - 1].contains(['\n', '\r', '\u{2028}', '\u{2029}']), "{line:?}");
    assert!(line.starts_with("var __FERROBASE_DEV__="), "{line:?}");
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let value: String = context.with(|ctx| {
        ctx.eval::<(), _>(line.as_str()).catch(&ctx).unwrap();
        ctx.eval::<String, _>("JSON.stringify(__FERROBASE_DEV__)").catch(&ctx).unwrap()
    });
    assert_eq!(value, r#"{"session":"s\"x","build":3,"platform":"ios","client":"c","secret":"k"}"#);
    // A value with a line separator stays one line.
    let line = head_line("a\u{2028}b", &bundle(1), Platform::Android, "c\nd", "k");
    assert_eq!(line.matches('\n').count(), 1, "{line:?}");
    assert!(!line.contains('\u{2028}'), "{line:?}");
}

/// No client is registered: the task gives no update, and `page_change` is what a client would get, from the observer
/// client. A native bundle holds every module, so a change of the home page gives `Code`; the same bytes again give
/// `None`, because the observer's patch was reported as run.
#[tokio::test]
async fn with_no_client_the_task_says_what_a_client_would_get() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let second = home_page(&app, "NATIVE_NO_CLIENT_2");
    let index = app.write("app/index.tsx", home_page(&app, "NATIVE_NO_CLIENT"));
    let task = dev.change(&[update(index.clone())]).await;
    output(Platform::Ios, &task);
    assert_eq!((task.updates.as_slice(), &task.page_change), (&[][..], &PageChange::Code));
    let task = dev.change(&[update(index)]).await;
    output(Platform::Ios, &task);
    assert_eq!((task.updates.as_slice(), &task.page_change), (&[][..], &PageChange::None));
    // A registered client and a removed one.
    dev.register_client(ferrobase_build::dev::OBSERVER).await;
    dev.register_client("c1").await;
    dev.remove_client("c1").await;
    dev.remove_client(ferrobase_build::dev::OBSERVER).await;
    let index = app.write("app/index.tsx", second);
    let task = dev.change(&[update(index)]).await;
    assert_eq!((task.updates.as_slice(), &task.page_change), (&[][..], &PageChange::Code), "the observer stays, c1 is gone");
    dev.close().await.unwrap();
}

/// The text after `key: "` of the asset registration of `name` in `code`.
fn registration_field(code: &str, name: &str, key: &str) -> String {
    let at = code.find(&format!("name: \"{name}\"")).unwrap_or_else(|| panic!("no registration of {name}"));
    let rest = &code[at..];
    let start = rest.find(&format!("{key}: \"")).unwrap() + key.len() + 3;
    rest[start..start + rest[start..].find('"').unwrap()].to_string()
}

/// The key of `/assets` for the scale 1 of the asset `name`, from its registration: the URL that React Native asks for
/// is `<httpServerLocation>/<name>.<type>`.
fn served_key(code: &str, name: &str) -> String {
    let location = registration_field(code, name, "httpServerLocation");
    let kind = registration_field(code, name, "type");
    let dir = location.strip_prefix("/assets").unwrap().trim_start_matches('/');
    if dir.is_empty() { format!("{name}.{kind}") } else { format!("{dir}/{name}.{kind}") }
}

#[tokio::test]
async fn an_asset_of_a_changed_module_is_in_the_output() {
    let app = App::new();
    let (dev, task) = start(&app).await;
    let first = output(Platform::Ios, &task);
    let logo = served_key(&first.chunk, "logo");
    assert_eq!(logo, "assets/logo.png");
    let logo_bytes = std::fs::read(app.root.join("assets/logo.png")).unwrap();
    assert_eq!(first.assets.get(&logo).map(|bytes| bytes.to_vec()), Some(logo_bytes.clone()), "{:?}", first.assets.keys());
    for scale in ["assets/pixel.png", "assets/pixel@2x.png", "assets/pixel@3x.png"] {
        assert!(first.assets.contains_key(scale), "{scale}: {:?}", first.assets.keys());
    }
    std::fs::copy(app.root.join("assets/pixel@2x.png"), app.root.join("assets/extra.png")).unwrap();
    let second = app.read("app/second.tsx");
    let changed =
        app.write("app/second.tsx", format!("import extra from '../assets/extra.png'\n{second}\nexport const extraAsset = extra\n"));
    let task = dev.change(&[update(changed.clone())]).await;
    let after = output(Platform::Ios, &task);
    let extra = served_key(&after.chunk, "extra");
    assert_eq!(after.assets.get(&extra).map(|bytes| bytes.to_vec()), Some(std::fs::read(app.root.join("assets/extra.png")).unwrap()));
    // The asset of a module that the task did not load again stays.
    assert_eq!(after.assets.get(&logo).map(|bytes| bytes.to_vec()), Some(logo_bytes));
    // An asset whose import was removed leaves the output.
    app.write("app/second.tsx", &second);
    let task = dev.change(&[update(changed)]).await;
    assert!(!output(Platform::Ios, &task).assets.contains_key(&extra), "the asset of a removed import stays");
    dev.close().await.unwrap();
}

/// The asset registration of `assets/<name>.<type>` in `code`, with no white space (one registration only).
fn registration(code: &str, name: &str) -> String {
    let calls: Vec<String> = code
        .split("registerAsset(")
        .skip(1)
        .map(|call| call[..call.find("})").unwrap_or(call.len())].split_whitespace().collect())
        .filter(|call: &String| call.contains(&format!("name:\"{name}\",")) && call.contains("httpServerLocation:\"/assets/assets\","))
        .collect();
    assert_eq!(calls.len(), 1, "the asset {name} is not registered once: {calls:?}");
    calls[0].clone()
}

/// Plan nb-g40, R12: a deleted scale file of a used asset makes the module of the asset again, so the next build
/// registers the scales that are left.
#[tokio::test]
async fn an_asset_module_is_made_again_when_one_of_its_scale_files_is_deleted() {
    let app = App::new();
    for (from, to) in [("pixel.png", "scaled.png"), ("pixel@2x.png", "scaled@2x.png"), ("pixel@3x.png", "scaled@3x.png")] {
        std::fs::copy(app.root.join("assets").join(from), app.root.join("assets").join(to)).unwrap();
    }
    let (dev, _) = start(&app).await;
    let home = app.read("app/index.tsx");
    let changed =
        app.write("app/index.tsx", format!("import scaled from '../assets/scaled.png'\n{home}\nexport const scaledAsset = scaled\n"));
    let task = dev.change(&[update(changed)]).await;
    let before = registration(&output(Platform::Ios, &task).chunk, "scaled");
    assert!(before.contains("scales:[1,2,3],"), "{before}");
    let deleted = app.root.join("assets/scaled@3x.png");
    std::fs::remove_file(&deleted).unwrap();
    let task = dev.change(&[change(deleted, ChangeKind::Delete)]).await;
    let after = registration(&output(Platform::Ios, &task).chunk, "scaled");
    assert!(after.contains("scales:[1,2],"), "{after}");
    dev.close().await.unwrap();
}

/// An Android engine on `app`: Android keeps every scale of an asset (iOS keeps 1, 2 and 3 only).
async fn start_android(app: &App) -> (DevNative, NativeTask) {
    DevNative::start(&app.root, NativeDevOptions { fast_refresh: true, ..options(Platform::Android) }).await.unwrap()
}

/// Copies the fixture's `assets/<from>` to `assets/<to>` in `app`, as bytes.
fn copy_asset(app: &App, from: &str, to: &str) -> PathBuf {
    let path = app.root.join("assets").join(to);
    std::fs::copy(app.root.join("assets").join(from), &path).unwrap();
    path
}

/// Imports `assets/<name>.png` in the home page; the Android registration of the asset after that change.
async fn import_on_android(app: &App, dev: &DevNative, name: &str) -> String {
    let home = app.read("app/index.tsx");
    let changed = app.write("app/index.tsx", format!("import asset from '../assets/{name}.png'\n{home}\nexport const usedAsset = asset\n"));
    let task = dev.change(&[update(changed)]).await;
    registration(&output(Platform::Android, &task).chunk, name)
}

/// Plan nb-g40, R12 (review item 1): the scale files of an asset are the files beside the import, also when one scale
/// file is a link to a file in another directory, so a new scale file beside the import makes the module again.
#[tokio::test]
async fn a_new_scale_file_beside_an_import_whose_scale_is_a_link_makes_the_module_again() {
    let app = App::new();
    copy_asset(&app, "pixel.png", "linked.png");
    std::fs::create_dir_all(app.root.join("shared")).unwrap();
    std::fs::copy(app.root.join("assets/pixel@2x.png"), app.root.join("shared/small.png")).unwrap();
    std::os::unix::fs::symlink(app.root.join("shared/small.png"), app.root.join("assets/linked@0.75x.png")).unwrap();
    let (dev, _) = start_android(&app).await;
    let before = import_on_android(&app, &dev, "linked").await;
    // The chunk is lowered: the scale 0.75 is printed as `.75`.
    assert!(before.contains("scales:[.75,1],"), "{before}");
    let created = copy_asset(&app, "pixel@2x.png", "linked@2x.png");
    let task = dev.change(&[change(created, ChangeKind::Create)]).await;
    let after = registration(&output(Platform::Android, &task).chunk, "linked");
    assert!(after.contains("scales:[.75,1,2],"), "{after}");
    // Re-review item 1: the watcher names an edit of the link's target by the target's own path (in `shared/`).
    let target = app.root.join("shared/small.png");
    std::fs::copy(app.root.join("assets/pixel@3x.png"), &target).unwrap();
    let task = dev.change(&[update(target)]).await;
    let edited = registration(&output(Platform::Android, &task).chunk, "linked");
    assert!(edited.contains("scales:[.75,1,2],"), "{edited}");
    assert_ne!(hash_in(&after), hash_in(&edited), "an edit of the link's target left the old hash");
    dev.close().await.unwrap();
}

/// The value of `hash` of a registration with no white space.
fn hash_in(call: &str) -> &str {
    call.split("hash:\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or_else(|| panic!("no hash: {call}"))
}

/// Each asset registration of `assets/<name>.<type>` in `code`, with no white space.
fn registrations(code: &str, name: &str) -> Vec<String> {
    code.split("registerAsset(")
        .skip(1)
        .map(|call| call[..call.find("})").unwrap_or(call.len())].split_whitespace().collect::<String>())
        .filter(|call| call.contains(&format!("name:\"{name}\",")) && call.contains("httpServerLocation:\"/assets/assets\","))
        .collect()
}

/// Plan nb-g40, R12 (re-review item 2): a file can be a module and also a file of another asset. On iOS the import of
/// `dual.png` takes `dual.ios.png`, which the app imports too; an edit of `dual.ios.png` makes both modules again.
#[tokio::test]
async fn an_edit_of_a_module_that_is_a_file_of_another_asset_makes_both_modules_again() {
    let app = App::new();
    copy_asset(&app, "pixel.png", "dual.png");
    let platform_file = copy_asset(&app, "pixel@2x.png", "dual.ios.png");
    let (dev, _) = start(&app).await;
    let home = app.read("app/index.tsx");
    let changed = app.write(
        "app/index.tsx",
        format!("import dual from '../assets/dual.png'\nimport dualIos from '../assets/dual.ios.png'\n{home}\nexport const both = [dual, dualIos]\n"),
    );
    let task = dev.change(&[update(changed)]).await;
    let before = registrations(&output(Platform::Ios, &task).chunk, "dual");
    assert_eq!(before.len(), 2, "{before:?}");
    std::fs::copy(app.root.join("assets/pixel@3x.png"), &platform_file).unwrap();
    let task = dev.change(&[update(platform_file)]).await;
    let after = registrations(&output(Platform::Ios, &task).chunk, "dual");
    assert_eq!(after.len(), 2, "{after:?}");
    for call in &after {
        assert_ne!(hash_in(call), hash_in(&before[0]), "a module of the asset keeps the old hash: {after:?}");
    }
    dev.close().await.unwrap();
}

/// Plan nb-g40, R12 (review ruling 2): any `@<n>x` scale that the asset takes makes the module again, not only the
/// scales of Metro's `assetResolutions`: a new `@0.75x` file (Android's `ldpi`).
#[tokio::test]
async fn a_new_scale_file_of_any_scale_makes_the_module_again() {
    let app = App::new();
    copy_asset(&app, "pixel.png", "anyscale.png");
    copy_asset(&app, "pixel@3x.png", "anyscale@3x.png");
    let (dev, _) = start_android(&app).await;
    let before = import_on_android(&app, &dev, "anyscale").await;
    assert!(before.contains("scales:[1,3],"), "{before}");
    let created = copy_asset(&app, "pixel@2x.png", "anyscale@0.75x.png");
    let task = dev.change(&[change(created, ChangeKind::Create)]).await;
    let after = registration(&output(Platform::Android, &task).chunk, "anyscale");
    assert!(after.contains("scales:[.75,1,3],"), "{after}");
    dev.close().await.unwrap();
}

/// Plan nb-g40 (review item 3): a deleted file below a class-scan directory of the style module, which is no module,
/// gives a good build (the build after the HMR stage would scan the deleted path as an entry), and the style module is
/// made again without the classes of the file.
#[tokio::test]
async fn a_deleted_class_file_that_is_no_module_makes_the_style_module_again() {
    let app = App::new();
    // A value that is in no other text of the chunk.
    let classes = app.write("lib/unused-classes.tsx", "export const unused = 'pt-[7919357px]'\n");
    let (dev, task) = start(&app).await;
    assert!(output(Platform::Ios, &task).chunk.contains("7919357"), "the scan did not read lib/unused-classes.tsx");
    std::fs::remove_file(&classes).unwrap();
    let task = dev.change(&[change(classes, ChangeKind::Delete)]).await;
    assert!(!output(Platform::Ios, &task).chunk.contains("7919357"), "the style module keeps the class of the deleted file");
    dev.close().await.unwrap();
}

/// The paths of a set of failed imports (`DevNative::missing`), as a set.
fn missing_paths(missing: &MissingSet) -> BTreeSet<PathBuf> {
    missing.paths.keys().cloned().collect()
}

/// Writes `app/index.tsx` as `home` with an import of `freshValue` from `specifier` and a use of it; returns its path.
fn home_importing(app: &App, home: &str, specifier: &str) -> PathBuf {
    app.write(
        "app/index.tsx",
        format!("import {{ freshValue }} from '{specifier}'\n{home}\n(globalThis as Record<string, unknown>).freshValue = freshValue\n"),
    )
}

/// Plan nb-g40, Task 3 (R2, R3): a failed relative import of app code records each path that would resolve it, by the
/// resolver's own options (with the platform extensions); a good build after the new file leaves no record. A read of
/// the importer again drops its record (the `transform` hook): a failed import of another name, then none.
#[tokio::test]
async fn a_failed_import_records_the_paths_that_would_resolve_it() {
    let app = App::new();
    let (dev, task) = start(&app).await;
    output(Platform::Ios, &task);
    let home = app.read("app/index.tsx");
    let index = home_importing(&app, &home, "../lib/fresh-value");
    let task = dev.change(&[update(index.clone())]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.code == "unresolved_import"), "{found:#?}");
    let missing = dev.missing();
    let lib = app.root.join("lib");
    let paths = missing_paths(&missing);
    let names = ["fresh-value.ts", "fresh-value.tsx", "fresh-value.ios.ts", "fresh-value.native.ts"];
    for name in names.into_iter().chain(["fresh-value/index.ts", "fresh-value/package.json"]) {
        assert!(paths.contains(&lib.join(name)), "{name}: {paths:#?}");
    }
    assert!(!paths.contains(&lib.join("platform.native.ts")), "{paths:#?}");
    assert_eq!(missing.paths.get(&lib.join("fresh-value.ts")), Some(&BTreeSet::from([index.display().to_string()])));

    let created = app.write("lib/fresh-value.ts", "export const freshValue = 'MARKER_FRESH_VALUE'\n");
    let task = dev.change(&[change(created, ChangeKind::Create)]).await;
    output(Platform::Ios, &task);
    assert_eq!(dev.missing(), MissingSet::default());

    home_importing(&app, &home, "../lib/other-value");
    let task = dev.change(&[update(index.clone())]).await;
    errors(&task);
    assert!(missing_paths(&dev.missing()).contains(&lib.join("other-value.ts")), "{:#?}", dev.missing());
    app.write("app/index.tsx", &home);
    let task = dev.change(&[update(index)]).await;
    output(Platform::Ios, &task);
    assert_eq!(dev.missing(), MissingSet::default(), "the read of the importer again kept its record");
    dev.close().await.unwrap();
}

/// Plan nb-g40, Task 3 (R2): a failed import of an asset records the plain name and each scale name that Metro's
/// `resolveAsset` tries (`assetResolutions`: 1, 1.5, 2, 3, 4).
#[tokio::test]
async fn an_asset_import_that_failed_records_its_scale_names() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let home = app.read("app/index.tsx");
    let index = app.write("app/index.tsx", format!("import fresh from '../assets/fresh.png'\n{home}\nexport const freshAsset = fresh\n"));
    let task = dev.change(&[update(index)]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.code == "unresolved_import"), "{found:#?}");
    let assets = app.root.join("assets");
    let expected: BTreeSet<PathBuf> = ["fresh.png", "fresh@1x.png", "fresh@1.5x.png", "fresh@2x.png", "fresh@3x.png", "fresh@4x.png"]
        .iter()
        .map(|name| assets.join(name))
        .collect();
    let paths = missing_paths(&dev.missing());
    assert!(expected.is_subset(&paths), "{:#?}", expected.difference(&paths).collect::<Vec<_>>());
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round of Task 3 (R2): a failed import of an asset by its absolute path records the plain name and
/// each scale name, as a relative one does.
#[tokio::test]
async fn an_absolute_asset_import_that_failed_records_its_scale_names() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let home = app.read("app/index.tsx");
    let assets = app.root.join("assets");
    let absolute = assets.join("fresh.png");
    let index =
        app.write("app/index.tsx", format!("import fresh from '{}'\n{home}\nexport const freshAsset = fresh\n", absolute.display()));
    let task = dev.change(&[update(index)]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.code == "unresolved_import"), "{found:#?}");
    let expected: BTreeSet<PathBuf> = ["fresh.png", "fresh@1x.png", "fresh@1.5x.png", "fresh@2x.png", "fresh@3x.png", "fresh@4x.png"]
        .iter()
        .map(|name| assets.join(name))
        .collect();
    let paths = missing_paths(&dev.missing());
    assert!(expected.is_subset(&paths), "{:#?}", expected.difference(&paths).collect::<Vec<_>>());
    dev.close().await.unwrap();
}

/// Plan nb-g40, fix round of Task 3 (R3): the pairs of an importer that leaves the graph (its importer drops the import)
/// go with the task that drops it, not at the next full build.
#[tokio::test]
async fn an_importer_that_leaves_the_graph_leaves_the_record() {
    let app = App::new();
    let (dev, task) = start(&app).await;
    output(Platform::Ios, &task);
    let home = app.read("app/index.tsx");
    let broken = app.write("lib/broken.ts", "import { freshValue as fresh } from './fresh-value'\nexport const freshValue = () => fresh\n");
    let index = home_importing(&app, &home, "../lib/broken");
    errors(&dev.change(&[update(index.clone())]).await);
    let fresh = app.root.join("lib/fresh-value.ts");
    assert_eq!(dev.missing().paths.get(&fresh), Some(&BTreeSet::from([broken.display().to_string()])));
    app.write("app/index.tsx", &home);
    output(Platform::Ios, &dev.change(&[update(index)]).await);
    assert_eq!(dev.missing(), MissingSet::default(), "the pairs of an importer that left the graph stayed");
    dev.close().await.unwrap();
}

/// The lib modules of the missing-export tests: `lib/y.ts` lacks `nope`; `lib/a.ts` imports it; the home page uses
/// `lib/a.ts`.
fn with_a_missing_export(app: &App) {
    app.write("lib/y.ts", "export const yes = 1\n");
    app.write("lib/a.ts", "import { nope, yes } from './y'\nexport const a = [nope, yes]\n");
    app.write("app/index.tsx", format!("import {{ a }} from '../lib/a'\n{}\nexport const used = a\n", app.read("app/index.tsx")));
}

fn production_options(platform: Platform) -> NativeOptions {
    NativeOptions {
        platform,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
        known_bytecode: Vec::new(),
        schema_version: None,
    }
}

/// Rule D35 of 5d on the native engine: the dev build shims a missing export, and finds its importer, so the error is
/// the one of `ferrobase build-native`.
#[tokio::test]
async fn a_missing_export_of_app_code_is_the_error_of_production() {
    let app = App::new();
    with_a_missing_export(&app);
    let work = ferrobase_testlog::private_tempdir();
    let production =
        build_native(&app.root, &work.path().join("native"), &production_options(Platform::Ios)).await.unwrap_err().diagnostics();
    assert!(production.iter().any(|d| d.code == "missing_export" && d.file.as_deref() == Some("lib/a.ts")), "{production:#?}");
    let (dev, task) = start(&app).await;
    assert_eq!(errors(&task), production.as_slice());
    dev.close().await.unwrap();
}

/// A missing export inside a package is a warning, as in production.
#[tokio::test]
async fn a_missing_export_of_a_dependency_is_the_warning_of_production() {
    let app = App::new();
    let package = app.root.join("node_modules/dep-lacks");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("package.json"), r#"{"name": "dep-lacks", "version": "1.0.0", "main": "index.js"}"#).unwrap();
    std::fs::write(package.join("index.js"), "import { gone } from './inner.js'\nexport const value = [gone]\n").unwrap();
    std::fs::write(package.join("inner.js"), "export const other = 1\n").unwrap();
    app.write("app/index.tsx", format!("import {{ value }} from 'dep-lacks'\n{}\nexport const used = value\n", app.read("app/index.tsx")));
    let work = ferrobase_testlog::private_tempdir();
    let production = build_native(&app.root, &work.path().join("native"), &production_options(Platform::Ios)).await.unwrap();
    let missing = |warnings: &[Diagnostic]| warnings.iter().filter(|w| w.code == "missing_export").cloned().collect::<Vec<_>>();
    let expected = missing(&production.warnings);
    assert_eq!(expected.len(), 1, "{:#?}", production.warnings);
    let (dev, task) = start(&app).await;
    output(Platform::Ios, &task);
    assert_eq!(missing(&task.warnings), expected);
    dev.close().await.unwrap();
}

#[tokio::test]
async fn the_engine_gives_its_options_and_its_module_files() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    assert_eq!(dev.platform(), Platform::Ios);
    assert!(dev.fast_refresh());
    let files = dev.module_files();
    assert!(files.contains(&app.root.join("app/index.tsx")), "{files:?}");
    assert!(files.contains(&app.root.join("lib/platform.native.ts")), "{files:?}");
    assert!(files.iter().all(|file| file.is_absolute()));
    dev.close().await.unwrap();
}

/// The id of uniwind's native style module (the CSS entry `global.css`) among `ids`, when it is there.
fn style_id(ids: &[String]) -> Option<&String> {
    ids.iter().find(|id| id.ends_with("global.css"))
}

/// A new class in a component: the scan directory of Tailwind is a watch path of the style module, so the task makes
/// the style module again, and the client's patch holds its new text.
#[tokio::test]
async fn a_new_class_in_a_component_makes_the_style_module_again() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let styled = app.write("app/styled.tsx", app.read("app/styled.tsx").replace("h-24 w-24", "h-24 w-24 pt-[37px]"));
    let task = dev.change(&[update(styled)]).await;
    output(Platform::Ios, &task);
    let patch = patch_of(&task, "c1");
    assert!(style_id(&patch.changed_ids).is_some(), "the style module is not in the patch: {:?}", patch.changed_ids);
    assert!(patch.code.contains("37"), "the patch has no style of pt-[37px]");
    dev.close().await.unwrap();
}

/// Spec C3, stage 2: with Fast Refresh the style module ends with the call that makes it a boundary, after uniwind's
/// registration call; with no Fast Refresh (and in production) it has no such call. The chunk of the build holds the
/// call in the factory of the style module.
#[tokio::test]
async fn the_style_module_accepts_itself() {
    let app = App::new();
    let (dev, task) = start(&app).await;
    let module = dev.style_module_for_tests().unwrap();
    assert!(module.ends_with("');import.meta.hot.accept();"), "the style module ends with: {}", &module[module.len().saturating_sub(80)..]);
    assert_eq!(module.matches("import.meta.hot.accept()").count(), 1);
    let chunk = chunk(Platform::Ios, &task);
    let at = chunk.find("Uniwind.__reinit(").expect("the chunk has the registration of the style module");
    assert!(chunk[at..].contains("hot.accept()"), "the factory of the style module has no accept call");
    dev.close().await.unwrap();
    let (dev, _) = DevNative::start(&app.root, refresh_options(false)).await.unwrap();
    assert!(!dev.style_module_for_tests().unwrap().contains("hot.accept"), "a build with no Fast Refresh has an accept call");
    dev.close().await.unwrap();
}

/// A route file is a module that the entry loads with `import()`, and the phone ran it when the user opened the route
/// (the dev lab of the device flows). A change of its text is a patch for a client that the engine knows from the
/// bundle request, the same as a change of a module that the entry imports at its top level.
#[tokio::test]
async fn a_change_of_a_route_component_gives_a_client_a_patch() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let lab = app.write("app/dev.tsx", app.read("app/dev.tsx").replace("DEV_LAB_TEXT_A", "DEV_LAB_TEXT_B"));
    let task = dev.change(&[update(lab)]).await;
    output(Platform::Ios, &task);
    assert_eq!(task.page_change, PageChange::Code, "{:?}", task.updates);
    let patch = patch_of(&task, "c1");
    assert!(patch.changed_ids.iter().any(|id| id.ends_with("app/dev.tsx")), "{:?}", patch.changed_ids);
    assert!(patch.code.contains("DEV_LAB_TEXT_B"));
    dev.close().await.unwrap();
}

/// A new class gives a client a patch, and the page change is code (a refresh), not a reload: no update is a reload.
#[tokio::test]
async fn a_new_class_is_refresh_not_reload() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let styled = app.write("app/styled.tsx", app.read("app/styled.tsx").replace("h-24 w-24", "h-24 w-24 pt-[41px]"));
    let task = dev.change(&[update(styled)]).await;
    output(Platform::Ios, &task);
    assert_eq!(task.page_change, PageChange::Code, "{:?}", task.updates);
    assert!(style_id(&patch_of(&task, "c1").changed_ids).is_some());
    dev.close().await.unwrap();
}

/// A guard (no red run: the same text gives no update, 5d fact R4): a change with no new class makes the style module
/// again with the text that it had, so the patch has no style module.
#[tokio::test]
async fn a_change_with_no_new_class_does_not_change_the_style_module() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    dev.register_client("c1").await;
    let text = app.read("app/styled.tsx");
    assert!(text.contains("\n                Styled\n"), "the fixture's styled screen changed");
    let styled = app.write("app/styled.tsx", text.replace("\n                Styled\n", "\n                Styled again\n"));
    let task = dev.change(&[update(styled)]).await;
    output(Platform::Ios, &task);
    let patch = patch_of(&task, "c1");
    assert!(patch.code.contains("Styled again"), "the change is not in the patch");
    assert_eq!(style_id(&patch.changed_ids), None, "the style module is in the patch: {:?}", patch.changed_ids);
    dev.close().await.unwrap();
}

/// Review 11, item 2: Tailwind and uniwind run again only when a changed path can change the style module: a file whose
/// class candidates differ from the last scan, the CSS entry, or a stylesheet that it imports. The test counts the runs.
#[tokio::test]
async fn the_style_module_is_made_again_only_when_its_inputs_or_its_classes_change() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    assert_eq!(dev.style_runs(), 1, "the first build");
    let first = dev.style_module_for_tests().unwrap();
    // The same candidates: one more line end in a screen with classes, and in a file of the app with no class.
    let styled_text = app.read("app/styled.tsx");
    let styled = app.write("app/styled.tsx", format!("{styled_text}\n"));
    output(Platform::Ios, &dev.change(&[update(styled.clone())]).await);
    let platform_text = app.read("lib/platform.native.ts");
    let platform = app.write("lib/platform.native.ts", format!("{platform_text}\n"));
    output(Platform::Ios, &dev.change(&[update(platform)]).await);
    assert_eq!(dev.style_runs(), 1, "a change with the same candidates made the style module again");
    assert_eq!(dev.style_module_for_tests().unwrap(), first, "the kept style module changed");
    assert!(!first.contains("7319"), "the fixture has pt-[7319px] already");
    // A new class.
    app.write("app/styled.tsx", styled_text.replace("h-24 w-24", "h-24 w-24 pt-[7319px]"));
    output(Platform::Ios, &dev.change(&[update(styled)]).await);
    assert_eq!(dev.style_runs(), 2, "a new class");
    assert!(dev.style_module_for_tests().unwrap().contains("7319"), "the style module has no pt-[7319px]");
    // The CSS entry, then a stylesheet that it imports.
    let css_text = app.read("global.css");
    assert!(css_text.contains("@import 'uniwind';\n"), "the fixture's CSS entry changed");
    app.write("theme.css", ".theme-probe {\n    color: red;\n}\n");
    let css = app.write("global.css", css_text.replacen("@import 'uniwind';\n", "@import 'uniwind';\n@import './theme.css';\n", 1));
    output(Platform::Ios, &dev.change(&[update(css)]).await);
    assert_eq!(dev.style_runs(), 3, "the CSS entry");
    let theme = app.write("theme.css", ".theme-probe {\n    color: blue;\n}\n");
    output(Platform::Ios, &dev.change(&[update(theme)]).await);
    assert_eq!(dev.style_runs(), 4, "an imported stylesheet");
    dev.close().await.unwrap();
}

/// Plan nb-g40, Task 5 fix round (R6, one class scan for a batch): a task given the session's check of the style
/// modules takes its result and does not scan again. The test counts the style runs: a check that said "current" before
/// a new class keeps the style module (no second scan saw the class); a check that says "stale" makes it again.
#[tokio::test]
async fn a_checked_change_takes_the_check_and_does_not_scan_again() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    assert_eq!(dev.style_runs(), 1, "the first build");
    let before = stale_style_entries(&dev.style_inputs());
    assert!(before.stale().is_empty(), "{before:?}");
    let text = app.read("app/styled.tsx");
    let styled = app.write("app/styled.tsx", text.replace("h-24 w-24", "h-24 w-24 pt-[7417px]"));
    output(Platform::Ios, &dev.change_checked(&[update(styled.clone())], before).await);
    assert_eq!(dev.style_runs(), 1, "the task scanned again after the check said current");
    let after = stale_style_entries(&dev.style_inputs());
    assert_eq!(after.stale().len(), 1, "{after:?}");
    output(Platform::Ios, &dev.change_checked(&[update(styled)], after).await);
    assert_eq!(dev.style_runs(), 2, "a stale check did not make the style module again");
    assert!(dev.style_module_for_tests().unwrap().contains("7417"), "the style module has no pt-[7417px]");
    dev.close().await.unwrap();
}

/// A change of the CSS entry: the next bundle has the new theme value.
#[tokio::test]
async fn a_css_entry_change_makes_the_style_module_again() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    assert!(!dev.bundle().await.unwrap().build_text.contains("#13579b"));
    let css = app.write("global.css", app.read("global.css").replacen("--color-ink: #111827;", "--color-ink: #13579b;", 1));
    let task = dev.change(&[update(css)]).await;
    output(Platform::Ios, &task);
    assert!(dev.bundle().await.unwrap().build_text.contains("#13579b"), "the bundle has not the new theme value");
    dev.close().await.unwrap();
}

/// A CSS syntax error is an error of the build with the CSS file and its line; the fix builds.
#[tokio::test]
async fn a_style_error_is_a_build_error() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let good = app.read("global.css");
    let broken = format!("{good}\n.broken {{\n    color: red;\n");
    let line = broken.lines().position(|l| l == ".broken {").unwrap() + 1;
    let css = app.write("global.css", &broken);
    let task = dev.change(&[update(css.clone())]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.file.as_deref() == Some("global.css") && d.line == Some(line)), "line {line}: {found:#?}");
    app.write("global.css", good.replacen("--color-ink: #111827;", "--color-ink: #2468ac;", 1));
    let task = dev.change(&[update(css)]).await;
    output(Platform::Ios, &task);
    assert!(dev.bundle().await.unwrap().build_text.contains("#2468ac"), "the fix is not in the bundle");
    dev.close().await.unwrap();
}

/// Review 11, item 5: a syntax error of the CSS entry is `css_error` with its line and column in the production native
/// build too (Task 10 changed it from `tailwind_error` with no place); the README's table and spec 16 say so.
#[tokio::test]
async fn a_syntax_error_of_the_css_entry_has_its_place_in_the_production_build() {
    let app = App::new();
    let broken = format!("{}\n.broken {{\n    color: red;\n", app.read("global.css"));
    let line = broken.lines().position(|l| l == ".broken {").unwrap() + 1;
    app.write("global.css", &broken);
    let work = ferrobase_testlog::private_tempdir();
    let found = build_native(&app.root, &work.path().join("native"), &production_options(Platform::Ios)).await.unwrap_err().diagnostics();
    assert!(
        found
            .iter()
            .any(|d| d.code == "css_error" && d.file.as_deref() == Some("global.css") && d.line == Some(line) && d.column.is_some()),
        "line {line}: {found:#?}"
    );
}

/// Review 9, item 1: the checks of the text for Hermes run when the build ends. A top-level `await` with no client is a
/// failed build; the last good bundle stays, and no request lowers the failed build.
#[tokio::test]
async fn a_top_level_await_with_no_client_fails_the_build_and_keeps_the_last_good_bundle() {
    // A plain entry (the reviewer's probe): the entry keeps its `await` at the top level of the chunk. A route module
    // of the One app gets an `async` initializer: the next test.
    let dir = ferrobase_testlog::private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    let index = root.join("index.js");
    std::fs::write(&index, "globalThis.first = 'v1';\n").unwrap();
    let (dev, _) = DevNative::start_plain_for_tests(&root, "index.js", options(Platform::Ios)).await.unwrap();
    let first = dev.bundle().await.unwrap();
    std::fs::write(&index, "const v = await Promise.resolve(3);\nglobalThis.second = 'v2 ' + v;\n").unwrap();
    let task = dev.change(&[update(index)]).await;
    let found = errors(&task);
    assert!(found.iter().any(|d| d.message.contains("top-level await") && d.message.contains("index.js")), "{found:#?}");
    for _ in 0..3 {
        let bundle = dev.bundle().await.unwrap();
        assert!(Arc::ptr_eq(&bundle, &first), "the bundle is not the last good build");
    }
    assert_eq!(dev.lowerings(), 1, "a request lowered the failed build");
    dev.close().await.unwrap();
}

/// Whether `found` has the error of production for a top-level `await` in `file`.
fn is_tla_error(found: &[Diagnostic], file: &str) -> bool {
    found.iter().any(|d| d.code == "invalid_tla_format" && d.file.as_deref() == Some(file))
}

/// The line and the column of the error of production for a top-level `await` in `file`.
fn tla_place(found: &[Diagnostic], file: &str) -> (Option<usize>, Option<usize>) {
    let error = found.iter().find(|d| d.code == "invalid_tla_format" && d.file.as_deref() == Some(file));
    error.map_or((None, None), |error| (error.line, error.column))
}

/// The ruling after Review 9, and Review 11 item 1: top-level `await` in app code is treated in dev as production
/// treats it. The production native build (Rolldown's IIFE) refuses a route with a top-level `await`
/// (`invalid_tla_format`), so it has no bytes to run on Hermes. The dev chunk gives the route an `async` initializer,
/// which the text step accepts; the dev build refuses the module by Rolldown's own flag of the module when the build
/// ends, at the start and after a change, with or without a client, and the last good bundle stays.
#[tokio::test]
async fn a_top_level_await_in_a_route_is_refused_as_production_refuses_it() {
    // The reviewer's input (`app/index.tsx`) and a second route.
    for (file, tla) in [
        ("app/index.tsx", "\nexport const MARKER_TLA = await Promise.resolve(1)\n"),
        ("app/second.tsx", "\nexport const tlaValue = await Promise.resolve('TLA_DONE');\nglobalThis.tlaSeen = tlaValue;\n"),
        // The place of the first top-level `await`: an `await` in a function before it is not at the top level, and a
        // character of two UTF-16 units comes before it on its line.
        (
            "app/second.tsx",
            "\nasync function early() { await 0 }\nif (globalThis.go !== false) { globalThis.s = '\u{1F600}'; globalThis.v = await Promise.resolve(early) }\nawait 1\n",
        ),
    ] {
        let app = App::new();
        let good = app.read(file);
        let with_await = format!("{good}{tla}");
        let path = app.write(file, &with_await);
        let work = ferrobase_testlog::private_tempdir();
        let mut place = None;
        for platform in PLATFORMS {
            let production = build_native(&app.root, &work.path().join(platform.as_str()), &production_options(platform))
                .await
                .unwrap_err()
                .diagnostics();
            assert!(is_tla_error(&production, file), "{file} {platform}: {production:#?}");
            let (dev, task) = DevNative::start(&app.root, options(platform)).await.unwrap();
            let found = errors(&task);
            assert!(is_tla_error(found, file), "{file} {platform}: {found:#?}");
            // The note after Task 12: the dev error has the line and the column of production's.
            let production_place = tla_place(&production, file);
            assert!(production_place.0.is_some(), "{file} {platform}: production has no line: {production:#?}");
            assert_eq!(tla_place(found, file), production_place, "{file} {platform}: {found:#?} {production:#?}");
            place = Some(production_place);
            dev.close().await.unwrap();
        }
        let place = place.unwrap();

        // After a change, with no client and then with a client: the good build stays.
        for client in [None, Some("c")] {
            app.write(file, &good);
            let (dev, task) = start(&app).await;
            output(Platform::Ios, &task);
            let first = match client {
                Some(client) => dev.bundle_for(client).await.unwrap(),
                None => dev.bundle().await.unwrap(),
            };
            app.write(file, &with_await);
            let task = dev.change(&[update(path.clone())]).await;
            let found = errors(&task);
            assert!(is_tla_error(found, file), "{file} {client:?}: {found:#?}");
            assert_eq!(tla_place(found, file), place, "{file} {client:?}: {found:#?}");
            assert!(Arc::ptr_eq(&dev.bundle().await.unwrap(), &first), "{file} {client:?}: the bundle is not the last good build");
            // The fix builds again.
            app.write(file, &good);
            let task = dev.change(&[update(path.clone())]).await;
            output(Platform::Ios, &task);
            dev.close().await.unwrap();
        }
    }
}

/// Review 13, item 1: a module with a top-level `await` that leaves the graph and comes back with no change of its own
/// is refused again. Rolldown does not parse it again, so its mark must stay while Rolldown holds the module.
#[tokio::test]
async fn a_top_level_await_module_that_leaves_the_graph_and_comes_back_is_refused_again() {
    for client in [None, Some("c")] {
        let app = App::new();
        app.write("lib/tla.ts", "export const t = await Promise.resolve(1)\n");
        let second = app.read("app/second.tsx");
        let with = format!("import {{ t }} from '../lib/tla'\nexport const usedT = t\n{second}");
        let path = app.write("app/second.tsx", &with);
        let (dev, task) = start(&app).await;
        assert!(is_tla_error(errors(&task), "lib/tla.ts"), "{client:?} step 1: {:#?}", errors(&task));
        app.write("app/second.tsx", &second);
        let task = dev.change(&[update(path.clone())]).await;
        output(Platform::Ios, &task);
        if let Some(client) = client {
            dev.bundle_for(client).await.unwrap();
        }
        app.write("app/second.tsx", &with);
        let task = dev.change(&[update(path.clone())]).await;
        assert!(is_tla_error(errors(&task), "lib/tla.ts"), "{client:?} step 3: {:#?}", task.build.as_ref().map(|_| "built"));
        dev.close().await.unwrap();
    }
}

/// Review 9, item 2: a request that took build N and lowers it after a request of build N+1 does not replace the kept
/// text of N+1. Each bundle names its build. The steps are held by the hook of the feature `test-support`.
#[tokio::test]
async fn an_older_bundle_request_does_not_replace_the_kept_text_of_a_newer_build() {
    let app = App::new();
    let (dev, _) = start(&app).await;
    let dev = Arc::new(dev);
    let (reached, release) = dev.hold_next_bundle();
    let older = ferrobase_spawn::spawn({
        let dev = dev.clone();
        async move { dev.bundle_for("a").await.unwrap() }
    });
    let held_build = reached.await.unwrap();
    let home = app.read("app/index.tsx");
    let index = app.write("app/index.tsx", home.replace("MARKER_HOME", "MARKER_NEWER"));
    let task = dev.change(&[update(index)]).await;
    output(Platform::Ios, &task);
    // The client `a` was registered with the build of its text, before the change: the change gives it a patch.
    assert!(patch_of(&task, "a").code.contains("MARKER_NEWER"));
    let newer = dev.bundle_for("b").await.unwrap();
    assert_eq!(newer.build, held_build + 1);
    assert!(newer.build_text.contains("MARKER_NEWER"));
    release.send(()).unwrap();
    let older = older.await.unwrap();
    assert_eq!(older.build, held_build);
    assert!(!older.build_text.contains("MARKER_NEWER"));
    let kept = dev.bundle().await.unwrap();
    assert!(Arc::ptr_eq(&kept, &newer), "the older request replaced the kept text of the newer build");
    assert_eq!(dev.lowerings(), 2);
    // `b` was registered with the build of its text: the next change gives it a patch.
    let index = app.write("app/index.tsx", home.replace("MARKER_HOME", "MARKER_AFTER"));
    let task = dev.change(&[update(index)]).await;
    assert!(patch_of(&task, "b").code.contains("MARKER_AFTER"));
    Arc::into_inner(dev).unwrap().close().await.unwrap();
}

/// Review 9, item 3: an asset whose importer chain no longer reaches the entry leaves the output.
#[tokio::test]
async fn the_asset_of_an_importer_chain_that_left_the_graph_leaves_the_output() {
    let app = App::new();
    std::fs::copy(app.root.join("assets/pixel@2x.png"), app.root.join("assets/orphan.png")).unwrap();
    app.write("lib/holder.ts", "import orphan from '../assets/orphan.png'\nexport const held = orphan\n");
    let second = app.read("app/second.tsx");
    let changed = app.write("app/second.tsx", format!("import {{ held }} from '../lib/holder'\n{second}\nexport const h = held\n"));
    let (dev, task) = start(&app).await;
    let orphans = |task: &NativeTask| output(Platform::Ios, task).assets.keys().filter(|k| k.contains("orphan")).count();
    assert_eq!(orphans(&task), 1, "the asset is not in the first output");
    app.write("app/second.tsx", &second);
    let task = dev.change(&[update(changed)]).await;
    assert_eq!(orphans(&task), 0, "the asset of lib/holder.ts, which no module of the entry imports, stays");
    dev.close().await.unwrap();
}

/// The options of a dev build of the fixture with Fast Refresh on or off.
fn refresh_options(fast_refresh: bool) -> NativeDevOptions {
    NativeDevOptions { fast_refresh, ..options(Platform::Ios) }
}

/// Spec C2 and fact N4: a second copy of `react-refresh` in the bundle (a package with its own) gives one warning with the
/// two files, and each JavaScript change is a reload, because the copy that React Native's set-up loads would not be
/// the copy that the dev runtime refreshes.
#[tokio::test]
async fn two_copies_of_react_refresh_turn_fast_refresh_off_with_one_warning() {
    let app = App::new();
    let other = "node_modules/other-lib";
    app.write(&format!("{other}/package.json"), r#"{"name":"other-lib","version":"1.0.0","main":"index.js"}"#);
    app.write(&format!("{other}/index.js"), "module.exports = require('react-refresh/runtime');\n");
    app.write(&format!("{other}/node_modules/react-refresh/package.json"), r#"{"name":"react-refresh","version":"0.0.0"}"#);
    app.write(
        &format!("{other}/node_modules/react-refresh/runtime.js"),
        "module.exports = require('./cjs/react-refresh-runtime.development.js');\n",
    );
    app.write(&format!("{other}/node_modules/react-refresh/cjs/react-refresh-runtime.development.js"), "exports.other = 1;\n");
    let index = app.read("app/index.tsx");
    app.write(
        "app/index.tsx",
        format!("import other from 'other-lib'\n{index}\n(globalThis as Record<string, unknown>).otherLib = other\n"),
    );
    let (dev, task) = DevNative::start(&app.root, refresh_options(true)).await.unwrap();
    output(Platform::Ios, &task);
    assert_eq!(dev.refresh_copies_for_tests(), 2);
    assert!(!dev.fast_refresh(), "two copies leave Fast Refresh on");
    let warnings: Vec<&Diagnostic> = task.warnings.iter().filter(|w| w.code.starts_with("fast_refresh")).collect();
    let [warning] = warnings.as_slice() else { panic!("one fast refresh warning: {:#?}", task.warnings) };
    assert_eq!(warning.code, "fast_refresh_two_copies");
    assert!(warning.message.starts_with("the bundle has two copies of react-refresh ("), "{}", warning.message);
    assert!(warning.message.ends_with("), so each JavaScript change reloads the app"), "{}", warning.message);
    assert!(
        warning.message.contains("other-lib/node_modules/react-refresh/cjs/react-refresh-runtime.development.js"),
        "{}",
        warning.message
    );
    assert!(!warning.message.contains(app.root.to_str().unwrap()), "an absolute path: {}", warning.message);
    // A change of a component is a reload for a client.
    dev.register_client("c1").await;
    let index = app.write("app/index.tsx", home_page(&app, "MARKER_TWO_COPIES"));
    let task = dev.change(&[update(index)]).await;
    output(Platform::Ios, &task);
    assert!(matches!(task.page_change, PageChange::Reload(_)), "{:?}", task.page_change);
    dev.close().await.unwrap();
}

/// Spec C2: with the option off the chunk has no refresh registration, no footer and no preamble, no warning comes, and a
/// patch is a reload.
#[tokio::test]
async fn with_no_fast_refresh_option_the_chunk_has_no_refresh_code() {
    let app = App::new();
    let (dev, task) = DevNative::start(&app.root, refresh_options(false)).await.unwrap();
    let chunk = chunk(Platform::Ios, &task);
    for unwanted in ["$RefreshReg$(", ".ferrobaseEnd()", "ferrobase-native-preamble", "__ferrobase_refresh_hook = "] {
        assert!(!chunk.contains(unwanted), "the chunk has {unwanted}");
    }
    assert!(!dev.fast_refresh());
    assert!(task.warnings.iter().all(|w| !w.code.starts_with("fast_refresh")), "{:#?}", task.warnings);
    dev.register_client("c1").await;
    let index = app.write("app/index.tsx", home_page(&app, "MARKER_NO_REFRESH"));
    let task = dev.change(&[update(index)]).await;
    output(Platform::Ios, &task);
    assert!(matches!(task.page_change, PageChange::Reload(_)), "{:?}", task.page_change);
    dev.close().await.unwrap();
}

/// With Fast Refresh on the footer goes after the code of a module, so the maps of the module and of the modules after it
/// keep their places (fact N6 with the footer).
#[tokio::test]
async fn the_footer_does_not_move_a_source_position() {
    let app = App::new();
    let mark = |file: &str, after: &str, text: &str| {
        let source = app.read(file);
        let mut lines: Vec<&str> = source.lines().collect();
        let at = lines.iter().position(|line| line.starts_with(after)).unwrap();
        lines.insert(at + 1, text);
        app.write(file, format!("{}\n", lines.join("\n")));
        u32::try_from(at + 2).unwrap()
    };
    let home = mark("app/index.tsx", "export default function Home() {", "    if (globalThis.__footer) throw new Error('FOOTER_HOME')");
    let second = mark("app/memo.tsx", "function Compiled() {", "    if (globalThis.__footer) throw new Error('FOOTER_SECOND')");
    let options = NativeDevOptions { maps: true, fast_refresh: true, ..options(Platform::Ios) };
    let (dev, task) = DevNative::start(&app.root, options).await.unwrap();
    let out = output(Platform::Ios, &task);
    assert!(out.chunk.contains(".ferrobaseEnd()"), "no footer in the chunk");
    let (text, map) = ferrobase_build::lower_mapped(&out.chunk, out.map.as_deref()).unwrap();
    let map_text = map.unwrap();
    let map = oxc_sourcemap::SourceMap::from_json_string(&map_text).unwrap();
    let table = map.generate_lookup_table();
    for (needle, file, line) in [("\"FOOTER_HOME\"", "app/index.tsx", home), ("\"FOOTER_SECOND\"", "app/memo.tsx", second)] {
        let at = text.find(needle).unwrap();
        // The map counts the head line of the bundle, which `lower_mapped` does not return.
        let (row, column) = (text[..at].matches('\n').count() + 1, at - text[..at].rfind('\n').map_or(0, |end| end + 1));
        let token = map.lookup_token(&table, u32::try_from(row).unwrap(), u32::try_from(column).unwrap()).unwrap();
        let source = token.get_source_id().and_then(|id| map.get_source(id)).unwrap_or_default();
        assert_eq!((source, token.get_src_line() + 1), (file, line), "{needle}");
    }
    dev.close().await.unwrap();
}

/// G42 in dev: an app that does not list `react-native-safe-area-context` gets One's own copy, as One aliases it.
#[tokio::test]
async fn safe_area_unlisted_resolves_to_ones_copy_in_dev() {
    let app = App::new();
    // Not `app/safe-area.tsx`: the fixture has the routes of `app/safe-area/` (e2e-native/maestro/safe-area.yaml).
    app.write(
        "app/safe-area-probe.tsx",
        "import { Stack, useSafeAreaInsets as oneInsets } from 'one'
import { useSafeAreaInsets as npmInsets } from 'react-native-safe-area-context'
export default function SafeAreaProbe() {
    console.log('MARKER_SAFE_AREA_PROBE', npmInsets === oneInsets)
    return <Stack />
}
",
    );
    let (dev, task) = start(&app).await;
    // `chunk` fails with the errors of the task when it has any.
    let chunk = chunk(Platform::Ios, &task);
    assert!(chunk.contains("MARKER_SAFE_AREA_PROBE"), "the route is not in the chunk");
    assert!(!chunk.contains("RNCSafeAreaProvider"), "the chunk has RNCSafeAreaProvider of the npm package");
    // The dev chunk has no `//#region` lines: Rolldown puts a `// <module id>` line before the code of each module.
    let ids: Vec<&str> =
        chunk.lines().filter_map(|line| line.strip_prefix("// ")).filter(|rest| rest.contains('/') && !rest.contains(' ')).collect();
    assert!(ids.contains(&"app/safe-area-probe.tsx"), "no module line of the route among {} module lines", ids.len());
    let safe: Vec<&&str> = ids.iter().filter(|id| id.contains("safe")).collect();
    assert!(ids.iter().any(|id| id.contains("one/dist/esm/safe-area-context/")), "no module of One's safe area copy: {safe:?}");
    let npm: Vec<&&str> = ids.iter().filter(|id| id.contains("react-native-safe-area-context")).collect();
    assert!(npm.is_empty(), "modules of the npm package: {npm:?}");
    dev.close().await.unwrap();
}
