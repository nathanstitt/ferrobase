//! Facts about One, Rolldown and uniwind that the design of the production web build depends on
//! (`docs/specs/2026-12-01-build-5a-web-build-design.md`, section 11). An upgrade that changes one
//! of them fails here.
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// Copies `fixture` (no `node_modules`) to `to`, and links `to/node_modules` to the example app's.
fn copy_app(fixture: &Path, to: &Path) {
    for entry in walkdir::WalkDir::new(fixture).into_iter().filter_map(Result::ok) {
        let relative = entry.path().strip_prefix(fixture).unwrap();
        if relative.components().any(|c| c.as_os_str() == "node_modules") {
            continue;
        }
        let target = to.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    std::os::unix::fs::symlink(repo().join("example/node_modules"), to.join("node_modules")).unwrap();
}

// Fact A: One's router takes each route file as a lazy loader, and each route is its own chunk.

/// The marker text that each route file of `tests/fixture-routes` renders, and only that file.
const ROUTE_MARKERS: [&str; 5] =
    ["MARKER_ROOT_LAYOUT", "MARKER_HOME_PAGE", "MARKER_NOTES_LAYOUT", "MARKER_NOTES_INDEX", "MARKER_NOTE_PAGE"];

#[tokio::test]
async fn each_route_file_is_its_own_chunk_and_the_entry_has_no_route_code() {
    let app = ferrobase_testlog::private_tempdir();
    copy_app(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-routes"), app.path());
    let out = ferrobase_testlog::private_tempdir();
    let out = out.path();
    let output =
        ferrobase_build::build_web(app.path(), out, &ferrobase_build::BuildOptions { minify: true, ..Default::default() }).await.unwrap();

    let chunks: Vec<(String, String)> =
        output.files.iter().filter(|f| f.ends_with(".js")).map(|f| (f.clone(), std::fs::read_to_string(out.join(f)).unwrap())).collect();
    let entry = chunks.iter().find(|(name, _)| name.starts_with("assets/entry-")).expect("an entry chunk");
    let mut route_chunks = Vec::new();
    for marker in ROUTE_MARKERS {
        assert!(!entry.1.contains(marker), "the entry chunk {} has the code of {marker}", entry.0);
        let holders: Vec<&str> = chunks.iter().filter(|(_, code)| code.contains(marker)).map(|(name, _)| name.as_str()).collect();
        assert_eq!(holders.len(), 1, "{marker} must be in exactly one chunk: {holders:?}");
        route_chunks.push(holders[0]);
    }
    route_chunks.sort_unstable();
    route_chunks.dedup();
    assert_eq!(route_chunks.len(), ROUTE_MARKERS.len(), "each route file must have a chunk of its own: {route_chunks:?}");
    // The route table that One's router reads: a key `/app/<file>` and a lazy loader for each route file.
    assert!(entry.1.contains("\"/app/notes/[id].tsx\""), "the entry must hold the route table");
}

// Fact B: the cache seam of the `rolldown` crate.
//
// A plugin's `load` hook can give a module's code already transformed, with `module_type: Js` and
// a source map. Rolldown then skips only its TypeScript and JSX transform (`rolldown`
// `src/utils/pre_process_ecma_ast.rs`, step 3); it still parses, runs the defines, the dead-code pass,
// the scan, the link, the minify and the write for every module.

/// A plugin that serves every module in `modules` (absolute path to JavaScript and a JSON source map) from memory.
#[derive(Debug, Clone)]
struct TransformedModules {
    modules: Arc<std::collections::HashMap<String, (String, String)>>,
}

impl rolldown::plugin::Plugin for TransformedModules {
    fn name(&self) -> std::borrow::Cow<'static, str> {
        "transformed-modules".into()
    }

    async fn load(
        &self,
        _ctx: rolldown::plugin::SharedLoadPluginContext,
        args: &rolldown::plugin::HookLoadArgs<'_>,
    ) -> rolldown::plugin::HookLoadReturn {
        let Some((code, map)) = self.modules.get(args.id) else { return Ok(None) };
        let map = oxc_sourcemap::SourceMap::from_json_string(map)?.into_owned();
        Ok(Some(rolldown::plugin::HookLoadOutput {
            code: code.as_str().into(),
            map: Some(map),
            module_type: Some(rolldown_common::ModuleType::Js),
            ..Default::default()
        }))
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
        rolldown::plugin::HookUsage::Load
    }
}

/// What Rolldown's own transform does to a `.ts` or `.tsx` module in the web build: strip the
/// types and compile JSX with the automatic runtime. Gives JavaScript and a JSON source map.
fn transform_with_oxc(path: &Path, source: &str) -> (String, String) {
    let allocator = oxc::allocator::Allocator::default();
    let source_type = oxc::span::SourceType::from_path(path).unwrap();
    let parsed = oxc::parser::Parser::new(&allocator, source, source_type).parse();
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let mut program = parsed.program;
    let scoping = oxc::semantic::SemanticBuilder::new().with_enum_eval(true).build(&program).semantic.into_scoping();
    let mut options = oxc::transformer::TransformOptions::default();
    options.jsx.runtime = oxc::transformer::JsxRuntime::Automatic;
    let transformed = oxc::transformer::Transformer::new(&allocator, path, &options).build_with_scoping(scoping, &mut program);
    assert!(transformed.diagnostics.is_empty(), "{:?}", transformed.diagnostics);
    let printed = oxc::codegen::Codegen::new()
        .with_options(oxc::codegen::CodegenOptions { source_map_path: Some(path.to_path_buf()), ..Default::default() })
        .build(&program);
    (printed.code, printed.map.expect("a source map").to_json_string())
}

/// The Rolldown options of a production web build of `app/index.tsx`, as the web build sets them.
fn synthetic_options(app: &Path, out: &Path, incremental: bool) -> rolldown::BundlerOptions {
    rolldown::BundlerOptions {
        input: Some(vec![rolldown::InputItem { name: Some("entry".into()), import: "./index.tsx".into() }]),
        cwd: Some(app.to_path_buf()),
        dir: Some(out.display().to_string()),
        platform: Some(rolldown::Platform::Browser),
        format: Some(rolldown::OutputFormat::Esm),
        minify: Some(rolldown::RawMinifyOptions::Bool(true)),
        define: Some([("process.env.NODE_ENV".to_string(), "\"production\"".to_string())].into_iter().collect()),
        transform: Some(rolldown::BundlerTransformOptions {
            jsx: Some(rolldown::Either::Right(rolldown::JsxOptions { runtime: Some("automatic".into()), ..Default::default() })),
            ..Default::default()
        }),
        experimental: incremental.then(|| rolldown::ExperimentalOptions { incremental_build: Some(true), ..Default::default() }),
        ..Default::default()
    }
}

/// Writes `count` TSX components that import `react` and two earlier components, and an
/// `index.tsx` that imports them all. Each module has types, an interface, an enum and JSX.
fn write_synthetic_app(app: &Path, count: usize) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for i in 0..count {
        let imports: String = [i / 2, i / 3]
            .into_iter()
            .filter(|&j| j < i)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|j| format!("import {{ C{j} }} from './m{j}'\n"))
            .collect();
        let uses: String = [i / 2, i / 3]
            .into_iter()
            .filter(|&j| j < i)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|j| format!("            <C{j} label=\"from {i}\" />\n"))
            .collect();
        let code = format!(
            "import {{ useState, type ReactNode }} from 'react'\n{imports}\n\
             export enum Kind{i} {{ Small = 'small', Large = 'large' }}\n\n\
             export interface Props{i} {{\n    label: string\n    kind?: Kind{i}\n    children?: ReactNode\n}}\n\n\
             type Count = number\n\n\
             function items(label: string, n: Count): string[] {{\n    return Array.from({{ length: n }}, (_, k) => `${{label}}-${{k}}-{i}`)\n}}\n\n\
             export function C{i}({{ label, kind = Kind{i}.Small, children }}: Props{i}) {{\n    \
             const [count, setCount] = useState<Count>(0)\n    \
             const list = items(label, kind === Kind{i}.Small ? 3 : 9)\n    \
             return (\n        <section className=\"c{i}\" onClick={{() => setCount(count + 1)}}>\n            \
             <h2>{{label}} {{count}}</h2>\n            <ul>{{list.map((item) => <li key={{item}}>{{item}}</li>)}}</ul>\n{uses}            \
             {{children}}\n        </section>\n    )\n}}\n\nexport default C{i}\n"
        );
        let file = app.join(format!("m{i}.tsx"));
        std::fs::write(&file, code).unwrap();
        files.push(file);
    }
    let imports: String = (0..count).map(|i| format!("import C{i} from './m{i}'\n")).collect();
    let list: String = (0..count).map(|i| format!("C{i}, ")).collect();
    let index = app.join("index.tsx");
    std::fs::write(&index, format!("{imports}\nexport const components: unknown[] = [{list}]\n")).unwrap();
    files.push(index);
    std::os::unix::fs::symlink(repo().join("example/node_modules"), app.join("node_modules")).unwrap();
    files
}

/// The JavaScript files that a build wrote to `out`, by name, with their bytes.
fn written(out: &Path) -> std::collections::BTreeMap<String, String> {
    std::fs::read_dir(out)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "js"))
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).unwrap()))
        .collect()
}

async fn full_build(app: &Path, out: &Path, plugin: Option<&TransformedModules>) -> Duration {
    let _ = std::fs::remove_dir_all(out);
    let started = Instant::now();
    let plugins = plugin.into_iter().map(|p| rolldown::plugin::__inner::Pluginable::new_shared(p.clone())).collect();
    let mut bundler = rolldown::Bundler::with_plugins(synthetic_options(app, out, false), plugins).unwrap();
    bundler.write().await.unwrap();
    started.elapsed()
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

/// A module that a plugin gives as JavaScript is not transformed again: TypeScript in it is a parse error.
#[tokio::test]
async fn a_module_loaded_as_javascript_skips_the_typescript_transform() {
    let app = ferrobase_testlog::private_tempdir();
    std::fs::write(app.path().join("index.tsx"), "export const a: number = 1\n").unwrap();
    let out = ferrobase_testlog::private_tempdir();
    let id = app.path().canonicalize().unwrap().join("index.tsx").display().to_string();
    let map = "{\"version\":3,\"sources\":[],\"names\":[],\"mappings\":\"\"}".to_string();

    let served = |code: &str| {
        let modules = [(id.clone(), (code.to_string(), map.clone()))].into();
        vec![rolldown::plugin::__inner::Pluginable::new_shared(TransformedModules { modules: Arc::new(modules) })]
    };
    let options = || synthetic_options(&app.path().canonicalize().unwrap(), out.path(), false);
    let mut bundler = rolldown::Bundler::with_plugins(options(), served("export const a = 1\n")).unwrap();
    bundler.write().await.unwrap();

    let mut bundler = rolldown::Bundler::with_plugins(options(), served("export const a: number = 1\n")).unwrap();
    let Err(errors) = bundler.write().await else { panic!("TypeScript in a module loaded as JavaScript must not build") };
    let text = format!("{:?}", errors.into_vec());
    assert!(text.contains("PARSE_ERROR"), "{text}");
}

/// Rolldown inlines a TypeScript enum's members into the modules that use them only when it transforms
/// the enum's module itself. A module served as JavaScript keeps the enum object; without an enum the
/// output is the same.
#[tokio::test]
async fn a_pre_transformed_module_gives_the_same_output_unless_it_has_an_enum() {
    async fn build(app: &Path, modules: Option<TransformedModules>) -> String {
        let out = ferrobase_testlog::private_tempdir();
        let mut options = synthetic_options(app, out.path(), false);
        options.minify = Some(rolldown::RawMinifyOptions::Bool(false));
        let plugins = modules.into_iter().map(rolldown::plugin::__inner::Pluginable::new_shared).collect();
        rolldown::Bundler::with_plugins(options, plugins).unwrap().write().await.unwrap();
        written(out.path()).into_values().collect()
    }
    for (kind, declaration, same) in [
        ("enum", "export enum Size { Small = 'small-value', Large = 'large-value' }\n", false),
        ("object", "export const Size = { Small: 'small-value', Large: 'large-value' } as const\n", true),
    ] {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        std::fs::write(app.join("size.ts"), declaration).unwrap();
        std::fs::write(
            app.join("index.tsx"),
            "import { Size } from './size'\nexport const pick = (big: boolean): string => big ? Size.Large : Size.Small\n",
        )
        .unwrap();
        let modules = ["size.ts", "index.tsx"]
            .map(|name| {
                let path = app.join(name);
                (path.display().to_string(), transform_with_oxc(&path, &std::fs::read_to_string(&path).unwrap()))
            })
            .into();
        let normal = build(&app, None).await;
        let cached = build(&app, Some(TransformedModules { modules: Arc::new(modules) })).await;
        assert_eq!(normal == cached, same, "{kind}:\n--- normal\n{normal}\n--- cached\n{cached}");
    }
}

/// The numbers of Fact B. Release profile: `cargo test --release -p ferrobase-build --test integration -- --ignored --nocapture
/// --exact facts::measure_the_cache_seam_on_300_modules`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement that takes about a minute; run it by hand and record its output in the design"]
async fn measure_the_cache_seam_on_300_modules() {
    const MODULES: usize = 300;
    const RUNS: usize = 5;
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    let files = write_synthetic_app(&app, MODULES);
    let app = app.canonicalize().unwrap();
    let out = dir.path().join("out");

    // 1. Cold: the first build in this process.
    let cold = full_build(&app, &out, None).await;
    let reference = written(&out);

    // 2. A second build with a new `Bundler` each time.
    let mut times = Vec::new();
    for _ in 0..RUNS {
        times.push(full_build(&app, &out, None).await);
    }
    let warm = median(times);

    // 3. The in-process incremental build: one `Bundler`, a full build, then builds with no change.
    let _ = std::fs::remove_dir_all(&out);
    let mut bundler = rolldown::Bundler::new(synthetic_options(&app, &out, true)).unwrap();
    bundler.write().await.unwrap();
    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        bundler.incremental_write(rolldown_common::ScanMode::Partial(vec![])).await.unwrap();
        times.push(started.elapsed());
    }
    let incremental = median(times);
    assert_eq!(written(&out), reference, "the incremental build must write the same files");
    // One changed module.
    let changed = &files[MODULES / 2].canonicalize().unwrap();
    let text = std::fs::read_to_string(changed).unwrap();
    std::fs::write(changed, text.replace("<h2>", "<h3>").replace("</h2>", "</h3>")).unwrap();
    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        bundler.incremental_write(rolldown_common::ScanMode::Partial(vec![changed.display().to_string().into()])).await.unwrap();
        times.push(started.elapsed());
    }
    let incremental_one_change = median(times);
    let h2 = |files: &std::collections::BTreeMap<String, String>| files.values().map(|c| c.matches("h2").count()).sum::<usize>();
    assert_eq!(h2(&written(&out)), h2(&reference) - 1, "the incremental build must take the change");
    std::fs::write(changed, text).unwrap();
    drop(bundler);

    // 4. The transform alone, with Oxc as Rolldown runs it, for every app module.
    let sources: Vec<(PathBuf, String)> = files.iter().map(|f| (f.canonicalize().unwrap(), std::fs::read_to_string(f).unwrap())).collect();
    let mut times = Vec::new();
    let mut transformed = std::collections::HashMap::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        transformed = sources.iter().map(|(path, source)| (path.display().to_string(), transform_with_oxc(path, source))).collect();
        times.push(started.elapsed());
    }
    let transform_only = median(times);

    // 5. A build where a plugin serves every app module from the pre-transformed cache.
    let plugin = TransformedModules { modules: Arc::new(transformed) };
    let mut times = Vec::new();
    for _ in 0..RUNS {
        times.push(full_build(&app, &out, Some(&plugin)).await);
    }
    let cached = median(times);
    let cached_output = written(&out);

    // 6. For scale: the web build of the One fixture (5 route files, One and react-native-web), whose time
    // is almost all in `node_modules`, where no TypeScript transform runs.
    let one_app = ferrobase_testlog::private_tempdir();
    copy_app(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-routes"), one_app.path());
    let one_out = ferrobase_testlog::private_tempdir();
    ferrobase_build::build_web(one_app.path(), one_out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() })
        .await
        .unwrap();
    let mut times = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        ferrobase_build::build_web(one_app.path(), one_out.path(), &ferrobase_build::BuildOptions { minify: true, ..Default::default() })
            .await
            .unwrap();
        times.push(started.elapsed());
    }
    let one_build = median(times);

    let share = |part: Duration| 100.0 * part.as_secs_f64() / warm.as_secs_f64();
    println!("FACT B: {MODULES} TSX modules + react, minified, median of {RUNS}");
    println!("  cold build (first in process)        {}", ms(cold));
    println!("  second build, new Bundler            {}", ms(warm));
    println!("  incremental_write, no change         {}  ({:.0} % of the second build)", ms(incremental), share(incremental));
    println!(
        "  incremental_write, one changed file  {}  ({:.0} % of the second build)",
        ms(incremental_one_change),
        share(incremental_one_change)
    );
    println!(
        "  Oxc transform alone, all modules     {}  ({:.0} % of the second build, single thread)",
        ms(transform_only),
        share(transform_only)
    );
    println!("  build with pre-transformed modules   {}  ({:.0} % of the second build)", ms(cached), share(cached));
    println!("  saved by the load-hook cache         {:.0} %", 100.0 - share(cached));
    println!("  output equal to the normal build:    {}", cached_output == reference);
    println!("  for scale, build_web of fixture-routes (One, 5 routes), second build: {}", ms(one_build));
}

// Fact C (uniwind's themes on the web) is now the production adapter's check: `tests/tailwind.rs`.

// Facts of the server module (docs/specs/2026-12-06-js-runtime-3-design.md, risks 3 and 6 of section 21).

/// A plugin that makes the import `ferrobase:server` external.
#[derive(Debug)]
struct ExternalServerModule;

impl rolldown::plugin::Plugin for ExternalServerModule {
    fn name(&self) -> std::borrow::Cow<'static, str> {
        "external-server-module".into()
    }

    async fn resolve_id(
        &self,
        _ctx: &rolldown::plugin::PluginContext,
        args: &rolldown::plugin::HookResolveIdArgs<'_>,
    ) -> rolldown::plugin::HookResolveIdReturn {
        if args.specifier != "ferrobase:server" {
            return Ok(None);
        }
        Ok(Some(rolldown::plugin::HookResolveIdOutput {
            id: "ferrobase:server".into(),
            external: Some(rolldown_common::ResolvedExternal::Bool(true)),
            ..Default::default()
        }))
    }

    fn register_hook_usage(&self) -> rolldown::plugin::HookUsage {
        rolldown::plugin::HookUsage::ResolveId
    }
}

/// The helper module of the server app: line 3 has the `throw`.
const SERVER_HELPER: &str =
    "export function check(title: string): void {\n    if (title.length > 0) return\n    throw new Error('empty title')\n}\n";

/// Writes a two-file TypeScript server app, bundles `server/index.ts` as one ES module with a source map
/// that has no `sourcesContent`, and gives the code and the map.
async fn server_module(app: &Path) -> (String, String) {
    std::fs::create_dir_all(app.join("server")).unwrap();
    std::fs::write(
        app.join("server/index.ts"),
        "import { hooks } from 'ferrobase:server'\nimport { check } from './helper'\n\nhooks.before('notes/notes', 'create', (ctx: { record: { title: string } }) => {\n    check(ctx.record.title)\n})\n",
    )
    .unwrap();
    std::fs::write(app.join("server/helper.ts"), SERVER_HELPER).unwrap();
    let out = app.join("out");
    let options = rolldown::BundlerOptions {
        input: Some(vec![rolldown::InputItem { name: Some("server".into()), import: "./server/index.ts".into() }]),
        cwd: Some(app.to_path_buf()),
        dir: Some(out.display().to_string()),
        platform: Some(rolldown::Platform::Neutral),
        format: Some(rolldown::OutputFormat::Esm),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(false)),
        sourcemap: Some(rolldown::SourceMapType::Hidden),
        sourcemap_exclude_sources: Some(true),
        ..Default::default()
    };
    let plugin = rolldown::plugin::__inner::Pluginable::new(ExternalServerModule);
    let mut bundler = rolldown::Bundler::with_plugins(options, vec![Arc::new(plugin)]).unwrap();
    let output = bundler.write().await.unwrap();
    assert!(output.warnings.is_empty(), "{:?}", output.warnings.iter().map(|w| w.kind().to_string()).collect::<Vec<_>>());
    let files: Vec<String> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(files.iter().filter(|f| f.ends_with(".js")).count(), 1, "one module: {files:?}");
    (std::fs::read_to_string(out.join("server.js")).unwrap(), std::fs::read_to_string(out.join("server.js.map")).unwrap())
}

#[tokio::test]
async fn rolldown_keeps_an_external_import_of_ferrobase_server_in_an_es_module() {
    let app = ferrobase_testlog::private_tempdir();
    let (code, _) = server_module(&app.path().canonicalize().unwrap()).await;
    println!("{code}");
    assert!(code.contains("from \"ferrobase:server\"") || code.contains("from 'ferrobase:server'"), "{code}");
    assert!(code.contains("empty title"), "the helper is bundled: {code}");
}

#[tokio::test]
async fn a_source_map_without_sources_content_maps_a_position_to_its_typescript_line() {
    let app = ferrobase_testlog::private_tempdir();
    let (code, map) = server_module(&app.path().canonicalize().unwrap()).await;
    let parsed: serde_json::Value = serde_json::from_str(&map).unwrap();
    assert!(parsed.get("sourcesContent").is_none_or(serde_json::Value::is_null), "{map}");
    let map = oxc_sourcemap::SourceMap::from_json_string(&map).unwrap();
    println!("sources: {:?}", map.get_sources().collect::<Vec<_>>());
    let table = map.generate_lookup_table();
    // The 0-based line and column of `Error` in the output, as a QuickJS frame gives them 1-based.
    let (line, text) = code
        .lines()
        .enumerate()
        .find(|(_, text)| text.contains("new Error('empty title')") || text.contains("new Error(\"empty title\")"))
        .unwrap();
    let column = text.find("Error").unwrap();
    let token = map.lookup_source_view_token(&table, u32::try_from(line).unwrap(), u32::try_from(column).unwrap()).unwrap();
    let source = token.get_source().unwrap();
    println!("output {}:{} maps to {source}:{}:{}", line + 1, column + 1, token.get_src_line() + 1, token.get_src_col() + 1);
    // Rolldown writes each source relative to the map's directory (`out/`); the server code's path
    // transform makes it relative to the app.
    assert_eq!(source, "../server/helper.ts");
    assert_eq!(token.get_src_line() + 1, 3, "the line of the throw in helper.ts");
}
