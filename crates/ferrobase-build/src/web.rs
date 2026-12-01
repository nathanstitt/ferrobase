//! The web SPA build of a One app (onestack.dev), ported from the Vite build that One runs.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rolldown::{
    Bundler, BundlerOptions, BundlerTransformOptions, Either, InputItem, JsxOptions, OutputFormat, Platform, RawMinifyOptions,
    ResolveOptions,
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookTransformArgs, HookTransformOutput, HookTransformReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
        SharedTransformPluginContext,
    },
};
use rolldown_error::{BuildDiagnostic, DiagnosticOptions};

use tracing::Instrument;

use crate::error::{BuildError, io};

const ENTRY: &str = "virtual:one-entry";
const ENTRY_RESOLVED: &str = "\0virtual:one-entry";
/// vxrn's web resolve order: `.web.*` files win over the plain ones.
const WEB_EXTENSIONS: &[&str] = &[".web.tsx", ".web.ts", ".web.mjs", ".web.js", ".mjs", ".js", ".ts", ".tsx", ".json"];
const ASSET_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "svg", "ttf", "otf", "woff", "woff2"];

/// What a web build wrote, relative to the output directory, and what Rolldown warned about.
#[derive(Debug, Default)]
pub struct WebOutput {
    /// The files written, sorted, with `/` as separator.
    pub files: Vec<String>,
    /// One line for each Rolldown warning that does not stop the build.
    pub warnings: Vec<String>,
}

/// Ports the Vite asset pipeline: `<name>-<content hash>.<ext>`. The same content gives the same name.
fn asset_file_name(stem: &str, ext: &str, bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{stem}-{:016x}.{ext}", hasher.finish())
}

/// Copies an imported asset to `<out>/assets/<name>-<hash>.<ext>` and returns its file name.
/// Rolldown's `Asset` module type gives a URL relative to the chunk, which a page at `/second` cannot use,
/// so the module exports an absolute URL instead.
fn emit_asset(file: &Path, out: &Path) -> Result<String, BuildError> {
    let bytes = std::fs::read(file).map_err(io("read", file))?;
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
    let ext = file.extension().and_then(|s| s.to_str()).unwrap_or("bin");
    let name = asset_file_name(stem, ext, &bytes);
    std::fs::create_dir_all(out.join("assets")).map_err(io("create", out.join("assets")))?;
    let target = out.join("assets").join(&name);
    std::fs::write(&target, bytes).map_err(io("write", target))?;
    Ok(name)
}

/// Ports One's file-system routing: every `.ts` and `.tsx` file under `<app>/app` is a route module,
/// except the native-only files (`.native.`, `.ios.`, `.android.`) and the `+api` endpoints, which
/// run on a server and have no place in a browser bundle.
fn route_files(app: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(app.join("app"))
        .into_iter()
        .filter_map(Result::ok)
        .map(walkdir::DirEntry::into_path)
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let is_source = name.ends_with(".tsx") || name.ends_with(".ts");
            let is_native = [".native.", ".ios.", ".android."].iter().any(|s| name.contains(s));
            let is_api = name.contains("+api.");
            p.is_file() && is_source && !is_native && !is_api
        })
        .collect();
    files.sort();
    files
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

/// Ports One's `virtual:one-entry`: the route table and the `createApp` call. Every path enters
/// the code as a JSON string literal.
fn entry_code(app: &Path) -> String {
    let routes: String = route_files(app)
        .iter()
        .map(|file| {
            let relative = file.strip_prefix(app).unwrap_or(file).to_string_lossy().replace('\\', "/");
            format!("  {}: () => import({}),\n", json_string(&format!("/{relative}")), json_string(&file.display().to_string()))
        })
        .collect();
    format!(
        "import {{ createApp, registerPreloadedRoute as _registerPreloadedRoute }} from 'one'\n\
         export function registerPreloadedRoute(key, module) {{ return _registerPreloadedRoute(key, module) }}\n\
         if (typeof window !== 'undefined') {{ window.__oneRegisterPreloadedRoute = registerPreloadedRoute }}\n\
         export default createApp({{ routes: {{\n{routes}}}, routerRoot: \"app\", flags: {{}} }})\n"
    )
}

/// `ONE_APP_NAME` is the `name` of `<app>/package.json`; without it, the app directory's name.
fn app_name(app: &Path) -> String {
    let from_package = std::fs::read_to_string(app.join("package.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|json| json.get("name").and_then(|n| n.as_str()).map(String::from));
    from_package.or_else(|| app.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default()
}

#[derive(Debug)]
struct OneEntryPlugin {
    app: PathBuf,
    out: PathBuf,
    assets: Arc<Mutex<Vec<String>>>,
}

impl Plugin for OneEntryPlugin {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:one-entry".into()
    }

    async fn resolve_id(&self, _ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if args.specifier == ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(ENTRY_RESOLVED)));
        }
        Ok(None)
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        let path = Path::new(args.id);
        let is_asset = path.extension().and_then(|e| e.to_str()).is_some_and(|e| ASSET_EXTENSIONS.contains(&e));
        if is_asset {
            let name = emit_asset(path, &self.out)?;
            // A poisoned list holds plain names, so its content is still usable.
            self.assets.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("assets/{name}"));
            let url = json_string(&format!("/assets/{name}"));
            return Ok(Some(HookLoadOutput { code: format!("export default {url}").into(), ..Default::default() }));
        }
        if args.id != ENTRY_RESOLVED {
            return Ok(None);
        }
        Ok(Some(HookLoadOutput { code: entry_code(&self.app).into(), ..Default::default() }))
    }

    /// Ports `one:remove-server-from-client`: the client has no AsyncLocalStorage.
    async fn transform(&self, _ctx: SharedTransformPluginContext, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        const SERVER_IMPORT: &str = "import { AsyncLocalStorage } from \"node:async_hooks\"";
        if !args.id.contains("one-server-only") || !args.code.contains(SERVER_IMPORT) {
            return Ok(None);
        }
        let code = args.code.replace(SERVER_IMPORT, "class AsyncLocalStorage {}");
        Ok(Some(HookTransformOutput { code: Some(code), ..Default::default() }))
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load | HookUsage::Transform
    }
}

/// Ports vxrn's client defines and Vite's define plugin: the `process.env.X` and `import.meta.env.X`
/// values One reads, plus the `process.env` fallbacks that make an env name with no value read as undefined.
fn defines(app_name: &str) -> Vec<(String, String)> {
    let env = [
        ("NODE_ENV", "\"production\"".to_string()),
        ("VITE_ENVIRONMENT", "\"client\"".to_string()),
        ("VITE_NATIVE", "\"\"".to_string()),
        ("ONE_PLATFORM", "\"web\"".to_string()),
        ("TAMAGUI_TARGET", "\"web\"".to_string()),
        ("TAMAGUI_ENVIRONMENT", "\"client\"".to_string()),
        ("ONE_DEFAULT_RENDER_MODE", "\"spa\"".to_string()),
        ("TAMAGUI_REACT_19", "\"1\"".to_string()),
        ("ONE_APP_NAME", json_string(app_name)),
        ("REACT_NATIVE_VERSION", "\"0.88.0\"".to_string()),
    ];
    let mut out: Vec<(String, String)> = [
        ("__DEV__", "false"),
        ("import.meta.env.SSR", "false"),
        ("import.meta.env.DEV", "false"),
        ("import.meta.env.PROD", "true"),
        ("import.meta.env.MODE", "\"production\""),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .to_vec();
    for (key, value) in env {
        out.push((format!("process.env.{key}"), value.clone()));
        out.push((format!("import.meta.env.{key}"), value));
    }
    out.extend(
        [("process.env", "{}"), ("global.process.env", "{}"), ("globalThis.process.env", "{}"), ("import.meta.env", "{}")]
            .map(|(k, v)| (k.to_string(), v.to_string())),
    );
    out
}

const HTML_HEAD: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<script>globalThis['global'] = globalThis</script>
<script>globalThis['__vxrnIsSPA'] = true</script>
<script>globalThis["__one_server_context__"] = {"loaderProps":{"path":location.pathname,"params":{}},"loaderData":{}}</script>
<script>globalThis.__oneLoadedCSS = new Set([])</script>
"#;

/// Ports One's SPA `index.html`: the globals One's client expects, then the entry chunk.
/// `stylesheets` are URLs; with none there is no `<link>`.
fn write_html(out: &Path, file_names: &[String], stylesheets: &[String]) -> Result<(), BuildError> {
    let entry = file_names.iter().find(|name| name.starts_with("entry")).ok_or(BuildError::NoEntryChunk)?;
    let links: String = stylesheets.iter().map(|href| format!("<link rel=\"stylesheet\" href=\"{href}\">\n")).collect();
    let html = format!("{HTML_HEAD}{links}<script type=\"module\" src=\"/assets/{entry}\"></script>\n</head><body></body></html>\n");
    std::fs::write(out.join("index.html"), html).map_err(io("write", out.join("index.html")))?;
    Ok(())
}

/// The Rolldown options of the web build: One's entry, web platform extensions, the
/// `react-native-web` alias and the defines. `shim` turns a missing export into `undefined`
/// instead of an error; see `build_web` for when it is on.
fn options(app: &Path, out: &Path, minify: bool, shim: bool) -> BundlerOptions {
    BundlerOptions {
        input: Some(vec![InputItem { name: Some("entry".into()), import: ENTRY.into() }]),
        entry_filenames: Some("[name]-[hash].js".to_string().into()),
        cwd: Some(app.to_path_buf()),
        dir: Some(out.join("assets").display().to_string()),
        platform: Some(Platform::Browser),
        format: Some(OutputFormat::Esm),
        shim_missing_exports: Some(shim),
        minify: Some(RawMinifyOptions::Bool(minify)),
        define: Some(defines(&app_name(app)).into_iter().collect()),
        resolve: Some(ResolveOptions {
            extensions: Some(WEB_EXTENSIONS.iter().map(ToString::to_string).collect()),
            condition_names: Some(["vxrn-web", "browser", "import", "module", "default"].map(String::from).to_vec()),
            main_fields: Some(["browser", "module", "main"].map(String::from).to_vec()),
            alias_fields: Some(vec![vec!["browser".to_string()]]),
            alias: Some(vec![("react-native".to_string(), vec![Some("react-native-web".to_string())])]),
            ..Default::default()
        }),
        transform: Some(BundlerTransformOptions {
            jsx: Some(Either::Right(JsxOptions { runtime: Some("automatic".into()), ..Default::default() })),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Removes the files that an earlier build wrote: `assets/` (hashed names, so old ones never get replaced) and
/// `index.html`. Nothing else, because `out` may be a directory that the user chose and that holds other files.
fn clear_output(out: &Path) -> Result<(), BuildError> {
    match std::fs::remove_dir_all(out.join("assets")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io("clear", out.join("assets"))(e)),
        _ => {}
    }
    match std::fs::remove_file(out.join("index.html")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io("clear", out.join("index.html"))(e)),
        _ => {}
    }
    Ok(())
}

/// One line for a Rolldown diagnostic: its kind, where it is (paths relative to the app), and its message.
pub(crate) fn describe(diagnostic: &BuildDiagnostic, app: &Path) -> String {
    let options = DiagnosticOptions { cwd: app.to_path_buf() };
    let place = diagnostic
        .to_diagnostic_with(&options)
        .get_primary_location()
        .map(|(file, line, column, _)| format!("{file}:{line}:{}", column + 1))
        .or_else(|| diagnostic.id().map(|id| options.stabilize_path(id)));
    let message = diagnostic.to_message_with(&options).replace('\n', " ");
    match place {
        Some(place) => format!("{} in {place}: {message}", diagnostic.kind()),
        None => format!("{}: {message}", diagnostic.kind()),
    }
}

fn is_dependency(id: &str) -> bool {
    Path::new(id).components().any(|c| c.as_os_str() == "node_modules")
}

/// A missing export whose importer is a dependency: third-party packages import names behind
/// platform checks that a web build does not take. One in app code is a mistake.
fn is_dependency_missing_export(diagnostic: &BuildDiagnostic) -> bool {
    diagnostic.kind().to_string() == "MISSING_EXPORT" && diagnostic.id().is_some_and(|id| is_dependency(&id))
}

fn failure(diagnostics: &[BuildDiagnostic], app: &Path) -> BuildError {
    BuildError::Web(diagnostics.iter().map(|d| describe(d, app)).collect())
}

struct Bundled {
    output: rolldown::BundleOutput,
    assets: Vec<String>,
}

async fn bundle(app: &Path, out: &Path, minify: bool, shim: bool) -> Result<Result<Bundled, Vec<BuildDiagnostic>>, BuildError> {
    clear_output(out)?;
    let assets = Arc::new(Mutex::new(Vec::new()));
    let plugin = Pluginable::new(OneEntryPlugin { app: app.to_path_buf(), out: out.to_path_buf(), assets: assets.clone() });
    let mut bundler = Bundler::with_plugins(options(app, out, minify, shim), vec![Arc::new(plugin)]).map_err(BuildError::Bundler)?;
    Ok(match bundler.write().await {
        Ok(output) => Ok(Bundled { output, assets: assets.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() }),
        Err(errors) => Err(errors.into_vec()),
    })
}

/// Builds the app's web SPA into `out`: `index.html` and `assets/*`.
/// The app needs its `node_modules` (One, React). Ports `one build` in SPA mode.
///
/// An import that does not resolve is an error. A missing export is an error when app code imports
/// it; when only dependencies have missing exports, the build runs again with them shimmed (as
/// `undefined`) and each one becomes a warning.
///
/// # Errors
///
/// A missing app directory, an output that cannot be written, or Rolldown errors
/// (`BuildError::Web`, one line for each, with the file and place).
pub async fn build_web(app: &Path, out: &Path, minify: bool) -> Result<WebOutput, BuildError> {
    let span =
        tracing::info_span!("web_build", app = %app.display(), duration_ms = tracing::field::Empty, warnings = tracing::field::Empty);
    let started = std::time::Instant::now();
    let result = build_web_in_span(app, out, minify).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(output) = &result {
        span.record("warnings", output.warnings.len());
    }
    result
}

async fn build_web_in_span(app: &Path, out: &Path, minify: bool) -> Result<WebOutput, BuildError> {
    // Rolldown resolves the imports of a dependency against paths that must not depend on the working directory.
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    let app = app.as_path();
    std::fs::create_dir_all(out).map_err(io("create", out))?;
    let out = out.canonicalize().map_err(io("read", out))?;
    let mut warnings = Vec::new();
    let bundled = match bundle(app, &out, minify, false).await? {
        Ok(bundled) => bundled,
        Err(errors) if errors.iter().all(is_dependency_missing_export) => {
            warnings.extend(errors.iter().map(|d| describe(d, app)));
            bundle(app, &out, minify, true).await?.map_err(|errors| failure(&errors, app))?
        }
        Err(errors) => return Err(failure(&errors, app)),
    };
    let mut fatal = Vec::new();
    for warning in bundled.output.warnings {
        match warning.kind().to_string().as_str() {
            // "use client" directives have no effect in an SPA bundle; each shim is a MISSING_EXPORT warning already.
            "MODULE_LEVEL_DIRECTIVE" | "SHIMMED_EXPORT" => {}
            "UNRESOLVED_IMPORT" => fatal.push(warning),
            _ => warnings.push(describe(&warning, app)),
        }
    }
    if !fatal.is_empty() {
        return Err(failure(&fatal, app));
    }
    let chunk_names: Vec<String> = bundled.output.assets.iter().map(|a| a.filename().to_string()).collect();
    write_html(&out, &chunk_names, &[])?;
    let mut files = vec!["index.html".to_string()];
    files.extend(chunk_names.iter().map(|name| format!("assets/{name}")));
    files.extend(bundled.assets);
    files.sort();
    files.dedup();
    Ok(WebOutput { files, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_output_removes_old_assets_and_the_index_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("assets/old-123.js"), "x").unwrap();
        std::fs::write(dir.path().join("index.html"), "x").unwrap();
        std::fs::write(dir.path().join("keep.txt"), "x").unwrap();
        clear_output(dir.path()).unwrap();
        assert!(!dir.path().join("assets").exists());
        assert!(!dir.path().join("index.html").exists());
        assert!(dir.path().join("keep.txt").is_file());
        // Nothing to remove is not an error.
        clear_output(dir.path()).unwrap();
    }

    fn touch(root: &Path, relative: &str) {
        let file = root.join(relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "export default 1\n").unwrap();
    }

    fn relative_routes(app: &Path) -> Vec<String> {
        route_files(app).iter().map(|f| f.strip_prefix(app).unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn route_files_skip_native_and_api_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "app/index.tsx",
            "app/notes/[id].tsx",
            "app/_layout.tsx",
            "app/home.native.tsx",
            "app/home.ios.tsx",
            "app/home.android.ts",
            "app/hello+api.ts",
            "app/readme.md",
        ] {
            touch(dir.path(), name);
        }
        touch(dir.path(), "other/not-a-route.tsx");
        assert_eq!(relative_routes(dir.path()), ["app/_layout.tsx", "app/index.tsx", "app/notes/[id].tsx"]);
    }

    #[test]
    fn the_entry_module_lists_each_route_with_escaped_paths() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), "app/index.tsx");
        touch(dir.path(), "app/it's here/page.tsx");
        touch(dir.path(), "app/say \"hi\"/page.tsx");
        let code = entry_code(dir.path());
        let root = json_string(&dir.path().display().to_string());
        let root = &root[1..root.len() - 1];
        assert!(code.contains("\"/app/index.tsx\": () => import("), "{code}");
        assert!(code.contains("\"/app/it's here/page.tsx\": () => import("), "{code}");
        assert!(code.contains(&format!("import(\"{root}/app/it's here/page.tsx\")")), "{code}");
        assert!(code.contains("\"/app/say \\\"hi\\\"/page.tsx\""), "{code}");
        assert!(code.contains("routerRoot: \"app\""));
        assert!(code.starts_with("import { createApp"));
    }

    #[test]
    fn the_defines_carry_the_app_name_and_the_env_fallbacks() {
        let list: std::collections::HashMap<_, _> = defines("My \"app\"").into_iter().collect();
        assert_eq!(list["process.env.ONE_APP_NAME"], "\"My \\\"app\\\"\"");
        assert_eq!(list["import.meta.env.ONE_APP_NAME"], "\"My \\\"app\\\"\"");
        assert_eq!(list["process.env.NODE_ENV"], "\"production\"");
        assert_eq!(list["process.env"], "{}");
        assert_eq!(list["__DEV__"], "false");
    }

    #[test]
    fn the_app_name_comes_from_package_json_or_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("my-app");
        std::fs::create_dir_all(&app).unwrap();
        assert_eq!(app_name(&app), "my-app");
        std::fs::write(app.join("package.json"), "{}").unwrap();
        assert_eq!(app_name(&app), "my-app");
        std::fs::write(app.join("package.json"), "{\"name\": \"notes-app\"}").unwrap();
        assert_eq!(app_name(&app), "notes-app");
    }

    #[test]
    fn asset_names_have_name_hash_and_extension_and_follow_the_content() {
        let a = asset_file_name("logo", "png", b"one");
        assert_eq!(a, asset_file_name("logo", "png", b"one"));
        assert_ne!(a, asset_file_name("logo", "png", b"two"));
        let hash = a.strip_prefix("logo-").unwrap().strip_suffix(".png").unwrap();
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn emit_asset_writes_the_named_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("logo.svg");
        std::fs::write(&src, "<svg/>").unwrap();
        let name = emit_asset(&src, dir.path()).unwrap();
        assert_eq!(std::fs::read(dir.path().join("assets").join(&name)).unwrap(), b"<svg/>");
    }

    #[test]
    fn the_html_has_the_entry_script_and_no_stylesheet_link_without_one() {
        let dir = tempfile::tempdir().unwrap();
        write_html(dir.path(), &["other.js".into(), "entry-abc.js".into()], &[]).unwrap();
        let html = std::fs::read_to_string(dir.path().join("index.html")).unwrap();
        assert!(html.contains("<script type=\"module\" src=\"/assets/entry-abc.js\"></script>"));
        assert!(!html.contains("rel=\"stylesheet\""));
        write_html(dir.path(), &["entry-abc.js".into()], &["/assets/a.css".into()]).unwrap();
        let html = std::fs::read_to_string(dir.path().join("index.html")).unwrap();
        assert!(html.contains("<link rel=\"stylesheet\" href=\"/assets/a.css\">"));
    }

    #[test]
    fn the_html_needs_an_entry_chunk() {
        let dir = tempfile::tempdir().unwrap();
        assert!(write_html(dir.path(), &["other.js".into()], &[]).is_err());
    }
}
