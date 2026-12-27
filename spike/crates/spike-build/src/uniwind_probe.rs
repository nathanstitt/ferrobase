//! Q5 probe: run uniwind's own native compile pipeline (TypeScript source) in QuickJS, with no Node.
//! Rolldown bundles it with shims for the Node modules; Rust supplies file reads, the CSS parse
//! (lightningcss crate) and the class-name scan.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use rolldown::{
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
    },
    Bundler, BundlerOptions, InputItem, OutputFormat, Platform, ResolveOptions,
};

const SHIMS: &[(&str, &str)] = &[
    ("virtual:uniwind-probe", include_str!("uniwind_shims/entry.js")),
    ("fs", include_str!("uniwind_shims/fs.js")),
    ("path", include_str!("uniwind_shims/path.js")),
    ("crypto", include_str!("uniwind_shims/crypto.js")),
    ("node:crypto", include_str!("uniwind_shims/crypto.js")),
    ("lightningcss", include_str!("uniwind_shims/lightningcss.js")),
    ("@tailwindcss/node", include_str!("uniwind_shims/tailwind_node.js")),
    ("@tailwindcss/oxide", include_str!("uniwind_shims/tailwind_oxide.js")),
];

#[derive(Debug)]
struct ShimPlugin;

impl Plugin for ShimPlugin {
    fn name(&self) -> Cow<'static, str> {
        "spike:uniwind-shims".into()
    }

    async fn resolve_id(&self, _ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if SHIMS.iter().any(|(name, _)| *name == args.specifier) {
            return Ok(Some(HookResolveIdOutput::from_id(format!("\0shim:{}", args.specifier))));
        }
        Ok(None)
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        let Some(name) = args.id.strip_prefix("\0shim:") else { return Ok(None) };
        let code = SHIMS.iter().find(|(n, _)| *n == name).map(|(_, code)| *code).unwrap_or("");
        Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load
    }
}

async fn bundle(app: &Path) -> anyhow::Result<String> {
    let out_dir = std::env::temp_dir().join("spike-uniwind-bundle");
    let uniwind_src = app.join("node_modules/uniwind/src").display().to_string();
    let options = BundlerOptions {
        input: Some(vec![InputItem { name: Some("uniwind".into()), import: "virtual:uniwind-probe".into() }]),
        cwd: Some(app.to_path_buf()),
        dir: Some(out_dir.display().to_string()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Iife),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(false)),
        resolve: Some(ResolveOptions {
            alias: Some(vec![("@".to_string(), vec![Some(uniwind_src)])]),
            condition_names: Some(["import", "default"].map(String::from).to_vec()),
            main_fields: Some(["module", "main"].map(String::from).to_vec()),
            extensions: Some([".ts", ".tsx", ".mjs", ".js", ".json"].map(String::from).to_vec()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut bundler = Bundler::with_plugins(options, vec![std::sync::Arc::new(Pluginable::new(ShimPlugin))])?;
    let output = bundler.write().await?;
    for warning in output.warnings.iter().take(8) {
        let text = format!("{warning:?}");
        eprintln!("bundle warning: {}", &text[..text.len().min(240)]);
    }
    Ok(std::fs::read_to_string(out_dir.join("uniwind.js"))?)
}

/// Class-name candidates, from the Rust port of Tailwind's scanner (`tailwind-scanner`, third party).
/// It applies `.gitignore`, as Tailwind's own scanner does.
pub fn scan(app: &Path) -> String {
    use tailwindcss_oxide::{PublicSourceEntry, Scanner};
    let mut scanner =
        Scanner::new(vec![PublicSourceEntry { base: app.display().to_string(), pattern: "**/*".to_string(), negated: false }]);
    serde_json::to_string(&scanner.scan()).unwrap_or_else(|_| "[]".into())
}

fn parse_css(code: &str) -> anyhow::Result<String> {
    use lightningcss::stylesheet::{ParserOptions, StyleSheet};
    let stylesheet = StyleSheet::parse(code, ParserOptions { filename: "tailwind.css".into(), ..Default::default() })
        .map_err(|e| anyhow::anyhow!("lightningcss parse error: {e}"))?;
    Ok(serde_json::to_string(&stylesheet)?)
}

pub async fn run(app: &Path, platform: &str, css_entry: &str) -> anyhow::Result<String> {
    let started = std::time::Instant::now();
    let script = bundle(app).await?;
    let bundled_ms = started.elapsed().as_millis();
    let app_dir: PathBuf = app.to_path_buf();
    let runtime = rquickjs::Runtime::new()?;
    let context = rquickjs::Context::full(&runtime)?;
    let json = context.with(|ctx| -> anyhow::Result<String> {
        let globals = ctx.globals();
        let prelude = format!(
            "globalThis.process = {{ cwd: () => {:?}, env: {{}}, pid: 1 }};\n\
             globalThis.Buffer = {{ from: (value) => value }};\n\
             globalThis.console = {{ log() {{}}, warn() {{}}, error() {{}}, info() {{}}, debug() {{}} }};\n\
             if (typeof structuredClone === 'undefined') globalThis.structuredClone = (v) => JSON.parse(JSON.stringify(v));\n",
            app_dir.display().to_string()
        );
        ctx.eval::<(), _>(prelude).map_err(|e| anyhow::anyhow!("prelude: {e:?}"))?;
        globals.set("__readFile", rquickjs::Function::new(ctx.clone(), |path: String| std::fs::read_to_string(path).ok())?)?;
        let scan_dir = app_dir.clone();
        globals.set("__scan", rquickjs::Function::new(ctx.clone(), move || scan(&scan_dir))?)?;
        globals.set(
            "__parseCss",
            rquickjs::Function::new(ctx.clone(), |code: String| {
                parse_css(&code).unwrap_or_else(|e| format!("{{\"error\":{:?}}}", e.to_string()))
            })?,
        )?;
        let modules = app_dir.join("node_modules");
        globals.set(
            "__resolveStylesheet",
            rquickjs::Function::new(ctx.clone(), move |id: String, base: String| {
                let file = match id.as_str() {
                    "tailwindcss" => modules.join("tailwindcss/index.css"),
                    "uniwind" => modules.join("uniwind/uniwind.css"),
                    _ if id.starts_with('.') || id.starts_with('/') => Path::new(&base).join(&id),
                    _ => modules.join(&id),
                };
                file.display().to_string()
            })?,
        )?;
        ctx.eval::<(), _>(script).map_err(|e| anyhow::anyhow!("bundle eval failed: {e:?}: {:?}", ctx.catch()))?;
        let compile: rquickjs::Function = globals.get("__uniwindCompile")?;
        let promise: rquickjs::Promise = compile.call((platform.to_string(), css_entry.to_string()))?;
        promise.finish::<String>().map_err(|e| anyhow::anyhow!("uniwind failed in QuickJS: {e:?}: {:?}", ctx.catch()))
    })?;
    eprintln!("uniwind in QuickJS: bundle {bundled_ms} ms, total {} ms", started.elapsed().as_millis());
    Ok(json)
}
