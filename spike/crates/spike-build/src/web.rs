//! Q1: SPA web build of a One app with the Rolldown crate.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use rolldown::{
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookTransformArgs, HookTransformOutput, HookTransformReturn, HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
        SharedTransformPluginContext,
    },
    Bundler, BundlerOptions, BundlerTransformOptions, Either, InputItem, JsxOptions, OutputFormat, Platform, RawMinifyOptions,
    ResolveOptions,
};

const ENTRY: &str = "virtual:one-entry";
const ENTRY_RESOLVED: &str = "\0virtual:one-entry";
const WEB_EXTENSIONS: &[&str] = &[".web.tsx", ".web.ts", ".web.mjs", ".web.js", ".mjs", ".js", ".ts", ".tsx", ".json"];

/// One's `virtual:one-entry`: the route table and the `createApp` call.
#[derive(Debug)]
struct OneEntryPlugin {
    app: PathBuf,
    out: PathBuf,
    stylesheets: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    react_compiler: bool,
}

const ASSET_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "svg", "ttf", "otf", "woff", "woff2"];

/// Copies an imported asset to `<out>/assets/<name>-<hash>.<ext>` and returns its absolute URL.
/// Rolldown's `Asset` module type gives a URL relative to the chunk, which a page at `/second` cannot use.
fn emit_asset(file: &Path, out: &Path) -> anyhow::Result<String> {
    use std::hash::{Hash, Hasher};
    let bytes = std::fs::read(file)?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
    let ext = file.extension().and_then(|s| s.to_str()).unwrap_or("bin");
    let name = format!("{stem}-{:016x}.{ext}", hasher.finish());
    std::fs::create_dir_all(out.join("assets"))?;
    std::fs::write(out.join("assets").join(&name), bytes)?;
    Ok(format!("/assets/{name}"))
}

fn route_files(app: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(app.join("app"))
        .into_iter()
        .filter_map(Result::ok)
        .map(|e| e.into_path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let is_source = name.ends_with(".tsx") || name.ends_with(".ts");
            let is_native = [".native.", ".ios.", ".android."].iter().any(|s| name.contains(s));
            p.is_file() && is_source && !is_native
        })
        .collect();
    files.sort();
    files
}

impl Plugin for OneEntryPlugin {
    fn name(&self) -> Cow<'static, str> {
        "spike:one-entry".into()
    }

    async fn resolve_id(&self, _ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if args.specifier == ENTRY {
            return Ok(Some(HookResolveIdOutput::from_id(ENTRY_RESOLVED)));
        }
        // Port of uniwind's Vite plugin: `react-native` gives uniwind's web components (they accept `className`),
        // except inside uniwind itself; and react-native-web's style sheet is replaced by uniwind's ordered one.
        let importer = args.importer.unwrap_or("");
        let uniwind = self.app.join("node_modules/uniwind/dist/module/components/web");
        if uniwind.exists() {
            if args.specifier == "react-native" && !importer.contains("/node_modules/uniwind/") {
                return Ok(Some(HookResolveIdOutput::from_id(uniwind.join("index.js").display().to_string())));
            }
            let is_style_sheet =
                args.specifier == "./createOrderedCSSStyleSheet" && importer.contains("react-native-web/dist/exports/StyleSheet");
            if is_style_sheet {
                return Ok(Some(HookResolveIdOutput::from_id(uniwind.join("createOrderedCSSStyleSheet.js").display().to_string())));
            }
        }
        Ok(None)
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        let path = Path::new(args.id);
        let is_asset = path.extension().and_then(|e| e.to_str()).is_some_and(|e| ASSET_EXTENSIONS.contains(&e));
        if is_asset {
            let url = emit_asset(path, &self.out)?;
            return Ok(Some(HookLoadOutput { code: format!("export default {url:?}").into(), ..Default::default() }));
        }
        if path.extension().and_then(|e| e.to_str()) == Some("css") && !args.id.contains("/node_modules/") {
            // Tailwind's compiler runs in QuickJS. uniwind's web CSS visitor is not ported (see Q5).
            let candidates: Vec<String> = serde_json::from_str(&crate::uniwind_probe::scan(&self.app))?;
            let css = crate::tailwind_probe::run(path, &self.app.join("node_modules/tailwindcss"), &candidates)?;
            std::fs::create_dir_all(self.out.join("assets"))?;
            let name = format!("{}.css", path.file_stem().and_then(|s| s.to_str()).unwrap_or("style"));
            std::fs::write(self.out.join("assets").join(&name), css)?;
            self.stylesheets.lock().unwrap().push(format!("/assets/{name}"));
            return Ok(Some(HookLoadOutput {
                code: "export {}".into(),
                module_type: Some(rolldown::ModuleType::Js),
                ..Default::default()
            }));
        }
        if args.id != ENTRY_RESOLVED {
            return Ok(None);
        }
        let routes: String = route_files(&self.app)
            .iter()
            .map(|file| {
                let key = format!("/{}", file.strip_prefix(&self.app).unwrap().display());
                format!("  {key:?}: () => import({:?}),\n", file.display().to_string())
            })
            .collect();
        let code = format!(
            "import {{ createApp, registerPreloadedRoute as _registerPreloadedRoute }} from 'one'\n\
             export function registerPreloadedRoute(key, module) {{ return _registerPreloadedRoute(key, module) }}\n\
             if (typeof window !== 'undefined') {{ window.__oneRegisterPreloadedRoute = registerPreloadedRoute }}\n\
             export default createApp({{ routes: {{\n{routes}}}, routerRoot: \"app\", flags: {{}} }})\n"
        );
        Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
    }

    /// Port of `one:remove-server-from-client`: the client has no AsyncLocalStorage.
    async fn transform(&self, _ctx: SharedTransformPluginContext, args: &HookTransformArgs<'_>) -> HookTransformReturn {
        const SERVER_IMPORT: &str = "import { AsyncLocalStorage } from \"node:async_hooks\"";
        let is_app_source = !args.id.contains("/node_modules/") && (args.id.ends_with(".tsx") || args.id.ends_with(".ts"));
        if self.react_compiler && is_app_source {
            let compiled = crate::compiler_bench::compile_source(Path::new(args.id), args.code)?;
            return Ok(compiled.map(|code| HookTransformOutput { code: Some(code), ..Default::default() }));
        }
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

fn defines() -> Vec<(&'static str, &'static str)> {
    let env: &[(&str, &str)] = &[
        ("NODE_ENV", "\"production\""),
        ("VITE_ENVIRONMENT", "\"client\""),
        ("VITE_NATIVE", "\"\""),
        ("ONE_PLATFORM", "\"web\""),
        ("TAMAGUI_TARGET", "\"web\""),
        ("TAMAGUI_ENVIRONMENT", "\"client\""),
        ("ONE_DEFAULT_RENDER_MODE", "\"spa\""),
        ("TAMAGUI_REACT_19", "\"1\""),
        ("ONE_APP_NAME", "\"Fixture\""),
        ("REACT_NATIVE_VERSION", "\"0.88.0\""),
    ];
    let mut out = vec![
        ("__DEV__", "false"),
        ("import.meta.env.SSR", "false"),
        ("import.meta.env.DEV", "false"),
        ("import.meta.env.PROD", "true"),
        ("import.meta.env.MODE", "\"production\""),
    ];
    // Vite's define plugin does the same in a client build: an env name with no value reads as undefined.
    let fallbacks = [("process.env", "{}"), ("global.process.env", "{}"), ("globalThis.process.env", "{}"), ("import.meta.env", "{}")];
    for (key, value) in env {
        out.push((Box::leak(format!("process.env.{key}").into_boxed_str()), value));
        out.push((Box::leak(format!("import.meta.env.{key}").into_boxed_str()), value));
    }
    out.extend(fallbacks);
    out
}

const HTML_HEAD: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<script>globalThis['global'] = globalThis</script>
<script>globalThis['__vxrnIsSPA'] = true</script>
<script>globalThis["__one_server_context__"] = {"loaderProps":{"path":location.pathname,"params":{}},"loaderData":{}}</script>
<script>globalThis.__oneLoadedCSS = new Set([])</script>
"#;

pub type Stylesheets = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// The Rolldown options and plugins of the web build. `dev.rs` uses the same ones.
pub fn config(
    app: &Path,
    out: &Path,
    minify: bool,
    react_compiler: bool,
) -> anyhow::Result<(BundlerOptions, Vec<rolldown::plugin::__inner::SharedPluginable>, Stylesheets, PathBuf)> {
    std::fs::create_dir_all(out)?;
    let out = out.canonicalize()?;
    let mut define = <_>::default();
    for (key, value) in defines() {
        indexmap_insert(&mut define, key, value);
    }
    let options = BundlerOptions {
        input: Some(vec![InputItem { name: Some("entry".into()), import: ENTRY.into() }]),
        entry_filenames: Some("[name]-[hash].js".to_string().into()),
        cwd: Some(app.to_path_buf()),
        dir: Some(out.join("assets").display().to_string()),
        platform: Some(Platform::Browser),
        format: Some(OutputFormat::Esm),
        shim_missing_exports: Some(true),
        minify: Some(if minify { RawMinifyOptions::Bool(true) } else { RawMinifyOptions::Bool(false) }),
        define: Some(define),
        resolve: Some(ResolveOptions {
            extensions: Some(WEB_EXTENSIONS.iter().map(|s| s.to_string()).collect()),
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
    };
    let stylesheets = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let plugin = std::sync::Arc::new(Pluginable::new(OneEntryPlugin {
        app: app.to_path_buf(),
        out: out.clone(),
        stylesheets: stylesheets.clone(),
        react_compiler,
    }));
    Ok((options, vec![plugin], stylesheets, out))
}

/// Writes `index.html` for the entry chunk. `extra_head` is for the dev reload script.
pub fn write_html(out: &Path, file_names: &[String], stylesheets: &Stylesheets, extra_head: &str) -> anyhow::Result<()> {
    let entry = file_names.iter().find(|name| name.starts_with("entry")).ok_or_else(|| anyhow::anyhow!("no entry chunk in the output"))?;
    let mut hrefs = stylesheets.lock().unwrap().clone();
    hrefs.dedup();
    let links: String = hrefs.iter().map(|href| format!("<link rel=\"stylesheet\" href=\"{href}\">\n")).collect();
    let html =
        format!("{HTML_HEAD}{links}{extra_head}<script type=\"module\" src=\"/assets/{entry}\"></script>\n</head><body></body></html>\n");
    std::fs::write(out.join("index.html"), html)?;
    Ok(())
}

pub async fn build(app: &Path, out: &Path, minify: bool, react_compiler: bool) -> anyhow::Result<()> {
    let (options, plugins, stylesheets, out) = config(app, out, minify, react_compiler)?;
    let mut bundler = Bundler::with_plugins(options, plugins)?;
    let output = bundler.write().await?;
    for warning in &output.warnings {
        let text = format!("{warning:?}");
        // "use client" directives have no effect in an SPA bundle
        if !text.contains("MODULE_LEVEL_DIRECTIVE") {
            eprintln!("warning: {}", &text[..text.len().min(300)]);
        }
    }
    let file_names: Vec<String> = output.assets.iter().map(|a| a.filename().to_string()).collect();
    write_html(&out, &file_names, &stylesheets, "")?;
    eprintln!("wrote {} files to {}", output.assets.len() + 1, out.display());
    Ok(())
}

fn indexmap_insert<M: Extend<(String, String)>>(map: &mut M, key: &str, value: &str) {
    map.extend([(key.to_string(), value.to_string())]);
}
