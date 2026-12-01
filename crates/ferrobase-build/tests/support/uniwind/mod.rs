//! A test-only adapter that gives the web CSS of an app that uses uniwind, with uniwind's own build
//! code in QuickJS and no Node. It follows the steps that a Vite build with `@tailwindcss/vite` and
//! uniwind's Vite plugin runs on the CSS entry:
//!
//! 1. uniwind writes its `uniwind.css` artifact (the theme variants), in QuickJS.
//! 2. Tailwind compiles the CSS entry with the class names found in the app, in QuickJS (Tailwind's own
//!    compiler from `node_modules/tailwindcss`); the scan runs in Rust (the `tailwind-scanner` crate).
//! 3. `@tailwindcss/vite` optimizes the CSS with Lightning CSS and Tailwind's own options: here the
//!    Lightning CSS crate.
//! 4. Vite runs Lightning CSS with uniwind's CSS visitor and Vite's default targets: the visitor in
//!    QuickJS on the crate's AST as JSON, the rest in the crate.
//! 5. Vite minifies the CSS chunk with Lightning CSS (when `build.cssMinify` is on): the crate.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::Arc,
};

use lightningcss::{
    printer::PrinterOptions,
    rules::{CssRule, CssRuleList},
    stylesheet::{MinifyOptions, ParserFlags, ParserOptions, StyleSheet},
    targets::{Browsers, Features, Targets},
};
use rolldown::plugin::{
    __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
    HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
};

const SHIMS: &[(&str, &str)] = &[
    ("virtual:uniwind-web", include_str!("entry.js")),
    ("fs", include_str!("fs.js")),
    ("path", include_str!("path.js")),
    ("crypto", include_str!("crypto.js")),
    ("lightningcss", include_str!("lightningcss.js")),
    ("@tailwindcss/node", include_str!("tailwind_node.js")),
    ("@tailwindcss/oxide", include_str!("tailwind_oxide.js")),
];

/// Serves the shims in place of the Node modules that uniwind's build code imports.
#[derive(Debug)]
struct Shims;

impl Plugin for Shims {
    fn name(&self) -> Cow<'static, str> {
        "uniwind-shims".into()
    }

    async fn resolve_id(&self, _ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        if SHIMS.iter().any(|(name, _)| *name == args.specifier) {
            return Ok(Some(HookResolveIdOutput::from_id(format!("\0shim:{}", args.specifier))));
        }
        Ok(None)
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        let Some(name) = args.id.strip_prefix("\0shim:") else { return Ok(None) };
        let code = SHIMS.iter().find(|(n, _)| *n == name).map_or("", |(_, code)| *code);
        Ok(Some(HookLoadOutput { code: code.into(), ..Default::default() }))
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load
    }
}

/// One script: uniwind's build code from `<app>/node_modules/uniwind/src`, Tailwind's compiler and the shims.
async fn bundle(app: &Path) -> String {
    assert!(
        app.join("node_modules/uniwind").is_dir(),
        "{} has no node_modules/uniwind: run `pnpm install --frozen-lockfile` in that directory",
        app.display()
    );
    let out = tempfile::tempdir().unwrap();
    let options = rolldown::BundlerOptions {
        input: Some(vec![rolldown::InputItem { name: Some("uniwind".into()), import: "virtual:uniwind-web".into() }]),
        cwd: Some(app.to_path_buf()),
        dir: Some(out.path().display().to_string()),
        platform: Some(rolldown::Platform::Neutral),
        format: Some(rolldown::OutputFormat::Iife),
        resolve: Some(rolldown::ResolveOptions {
            alias: Some(vec![("@".to_string(), vec![Some(app.join("node_modules/uniwind/src").display().to_string())])]),
            condition_names: Some(["import", "default"].map(String::from).to_vec()),
            main_fields: Some(["module", "main"].map(String::from).to_vec()),
            extensions: Some([".ts", ".tsx", ".mjs", ".js", ".json"].map(String::from).to_vec()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut bundler = rolldown::Bundler::with_plugins(options, vec![Arc::new(Pluginable::new(Shims))]).unwrap();
    let output = match bundler.write().await {
        Ok(output) => output,
        Err(errors) => panic!("the uniwind bundle failed: {:?}", errors.into_vec()),
    };
    assert_eq!(output.assets.len(), 1, "one script");
    std::fs::read_to_string(out.path().join(output.assets[0].filename())).unwrap()
}

/// The class-name candidates of `sources` (Tailwind's `{ base, pattern, negated }` list), from the
/// `tailwind-scanner` crate's port of Tailwind's scanner (from the third-party `tailwind` crate).
fn scan(sources: &str) -> String {
    let sources: Vec<serde_json::Value> = serde_json::from_str(sources).unwrap();
    let entries = sources
        .iter()
        .map(|s| tailwindcss_oxide::PublicSourceEntry {
            base: s["base"].as_str().unwrap().to_string(),
            pattern: s["pattern"].as_str().unwrap().to_string(),
            negated: s["negated"].as_bool().unwrap_or(false),
        })
        .collect();
    serde_json::to_string(&tailwindcss_oxide::Scanner::new(entries).scan()).unwrap()
}

/// The Lightning CSS AST of `code` as JSON, or `{"error": ...}`.
fn parse_css(code: &str) -> String {
    match StyleSheet::parse(code, ParserOptions { filename: "uniwind.css".into(), ..ParserOptions::default() }) {
        Ok(stylesheet) => serde_json::to_string(&stylesheet).unwrap(),
        Err(error) => serde_json::json!({ "error": error.to_string() }).to_string(),
    }
}

/// Runs `transform` of the npm package: parse, minify with `targets` (lowering and merging), print.
fn transform(code: &str, flags: ParserFlags, targets: Targets, minify: bool) -> String {
    let options = ParserOptions { filename: "uniwind.css".into(), flags, error_recovery: true, ..ParserOptions::default() };
    let mut stylesheet = StyleSheet::parse(code, options).unwrap();
    stylesheet.minify(MinifyOptions { targets, ..MinifyOptions::default() }).unwrap();
    stylesheet.to_css(PrinterOptions { minify, targets, ..PrinterOptions::default() }).unwrap().code
}

/// `value` as a `serde_content` value. The workspace builds `serde_json` with `arbitrary_precision`,
/// which gives a number to an untagged enum (Lightning CSS's `CssColor`) as a map, so a JSON AST does
/// not deserialize straight from `serde_json`.
fn content(value: serde_json::Value) -> serde_content::Value<'static> {
    use serde_content::{Number, Value};
    match value {
        serde_json::Value::Null => Value::Option(None),
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Number(n) => Value::Number(match (n.as_u64(), n.as_i64()) {
            (Some(u), _) => Number::U64(u),
            (None, Some(i)) => Number::I64(i),
            _ => Number::F64(n.as_f64().unwrap()),
        }),
        serde_json::Value::String(s) => Value::String(s.into()),
        serde_json::Value::Array(items) => Value::Seq(items.into_iter().map(content).collect()),
        serde_json::Value::Object(map) => Value::Map(map.into_iter().map(|(k, v)| (Value::String(k.into()), content(v))).collect()),
    }
}

/// The nested rule list of `rule`, for the rule kinds that have one.
fn children_mut<'a, 'i>(rule: &'a mut CssRule<'i>) -> Option<&'a mut CssRuleList<'i>> {
    Some(match rule {
        CssRule::Style(r) => &mut r.rules,
        CssRule::Media(r) => &mut r.rules,
        CssRule::Supports(r) => &mut r.rules,
        CssRule::LayerBlock(r) => &mut r.rules,
        CssRule::Scope(r) => &mut r.rules,
        CssRule::Container(r) => &mut r.rules,
        CssRule::StartingStyle(r) => &mut r.rules,
        CssRule::MozDocument(r) => &mut r.rules,
        _ => return None,
    })
}

fn at_path<'i>(rules: &CssRuleList<'i>, path: &[serde_json::Value]) -> CssRule<'i> {
    let mut rule = rules.0[usize::try_from(path[0].as_u64().unwrap()).unwrap()].clone();
    for step in &path[1..] {
        let index = usize::try_from(step.as_u64().unwrap()).unwrap();
        rule = children_mut(&mut rule).expect("a path through a rule with children").0[index].clone();
    }
    rule
}

/// The rule list that the visitor gave: a `$keep` entry is the parsed rule at that path (with its
/// children rebuilt), any other entry a rule that a visitor returned, deserialized.
fn rebuild<'i>(entries: Vec<serde_json::Value>, parsed: &CssRuleList<'i>) -> CssRuleList<'i> {
    CssRuleList(
        entries
            .into_iter()
            .map(|mut entry| match entry.get("$keep").and_then(serde_json::Value::as_array).cloned() {
                Some(path) => {
                    let mut rule = at_path(parsed, &path);
                    if let Some(children) = entry.get_mut("rules").map(serde_json::Value::take) {
                        let children = serde_json::from_value(children).unwrap();
                        *children_mut(&mut rule).unwrap() = rebuild(children, parsed);
                    }
                    rule
                }
                None => serde::Deserialize::deserialize(serde_content::Deserializer::new(content(entry))).unwrap(),
            })
            .collect(),
    )
}

const fn version(major: u32, minor: u32) -> Option<u32> {
    Some((major << 16) | (minor << 8))
}

/// `optimize` of `@tailwindcss/node`: two passes with Tailwind's own options, then its `@media not` fix.
fn tailwind_optimize(css: &str, minify: bool) -> String {
    let targets = Targets {
        browsers: Some(Browsers {
            safari: version(16, 4),
            ios_saf: version(16, 4),
            firefox: version(128, 0),
            chrome: version(111, 0),
            ..Browsers::default()
        }),
        include: Features::Nesting | Features::MediaQueries,
        exclude: Features::LogicalProperties | Features::DirSelector | Features::LightDark,
    };
    let flags = ParserFlags::CUSTOM_MEDIA | ParserFlags::DEEP_SELECTOR_COMBINATOR;
    let once = transform(css, flags.clone(), targets, minify);
    transform(&once, flags, targets, minify).replace("@media not (", "@media not all and (")
}

/// Vite 8's default CSS targets (`baseline-widely-available`: chrome 111, edge 111, firefox 114, safari 16.4).
fn vite_targets() -> Targets {
    Targets {
        browsers: Some(Browsers {
            chrome: version(111, 0),
            edge: version(111, 0),
            firefox: version(114, 0),
            safari: version(16, 4),
            ios_saf: version(16, 4),
            ..Browsers::default()
        }),
        ..Targets::default()
    }
}

/// The web CSS of `app` (an app directory with uniwind and Tailwind in its `node_modules`): what a
/// production Vite build with `@tailwindcss/vite` and `uniwind({ cssEntryFile, extraThemes })` writes,
/// with `minify` for Vite's `build.cssMinify`.
pub async fn web_css(app: &Path, css_entry: &str, extra_themes: &[&str], minify: bool) -> String {
    let app = app.canonicalize().unwrap();
    let script = bundle(&app).await;
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let modules: PathBuf = app.join("node_modules");
    let tailwind_css = context.with(|ctx| {
        let globals = ctx.globals();
        let prelude = format!(
            "globalThis.process = {{ cwd: () => {cwd}, env: {{}}, pid: 1 }};\n\
             globalThis.Buffer = {{ from: (value) => value }};\n\
             globalThis.console = {{ log() {{}}, warn() {{}}, error() {{}}, info() {{}}, debug() {{}} }};\n\
             if (typeof structuredClone === 'undefined') globalThis.structuredClone = (v) => JSON.parse(JSON.stringify(v));\n",
            cwd = serde_json::to_string(&app.display().to_string()).unwrap()
        );
        ctx.eval::<(), _>(prelude).unwrap();
        globals
            .set("__readFile", rquickjs::Function::new(ctx.clone(), |path: String| std::fs::read_to_string(path).ok()).unwrap())
            .unwrap();
        globals.set("__scan", rquickjs::Function::new(ctx.clone(), |sources: String| scan(&sources)).unwrap()).unwrap();
        globals.set("__parseCss", rquickjs::Function::new(ctx.clone(), |code: String| parse_css(&code)).unwrap()).unwrap();
        globals
            .set(
                "__resolveStylesheet",
                rquickjs::Function::new(ctx.clone(), move |id: String, base: String| {
                    let file = match id.as_str() {
                        "tailwindcss" => modules.join("tailwindcss/index.css"),
                        "uniwind" => modules.join("uniwind/uniwind.css"),
                        _ if id.starts_with('.') || id.starts_with('/') => Path::new(&base).join(&id),
                        _ => modules.join(&id),
                    };
                    file.display().to_string()
                })
                .unwrap(),
            )
            .unwrap();
        if let Err(error) = ctx.eval::<(), _>(script) {
            panic!("the uniwind bundle did not load: {error:?}: {:?}", ctx.catch());
        }
        let compile: rquickjs::Function = globals.get("__uniwindTailwind").unwrap();
        let artifact = app.join("node_modules/uniwind/uniwind.css").display().to_string();
        let themes = serde_json::to_string(extra_themes).unwrap();
        let promise: rquickjs::Promise = compile.call((css_entry.to_string(), themes, artifact)).unwrap();
        match promise.finish::<String>() {
            Ok(css) => css,
            Err(error) => panic!("uniwind failed in QuickJS: {error:?}: {:?}", ctx.catch()),
        }
    });

    let optimized = tailwind_optimize(&tailwind_css, minify);

    // Vite's Lightning CSS step with uniwind's visitor: the AST goes to QuickJS and back.
    let mut stylesheet =
        StyleSheet::parse(&optimized, ParserOptions { filename: "global.css".into(), ..ParserOptions::default() }).unwrap();
    let ast = serde_json::to_string(&stylesheet).unwrap();
    let visited: String = context.with(|ctx| {
        let visit: rquickjs::Function = ctx.globals().get("__uniwindVisit").unwrap();
        match visit.call((ast.clone(),)) {
            Ok(json) => json,
            Err(error) => panic!("uniwind's visitor failed in QuickJS: {error:?}: {:?}", ctx.catch()),
        }
    });
    let visited: Vec<serde_json::Value> = serde_json::from_str(&visited).unwrap();
    stylesheet.rules = rebuild(visited, &stylesheet.rules);
    let targets = vite_targets();
    stylesheet.minify(MinifyOptions { targets, ..MinifyOptions::default() }).unwrap();
    let css = stylesheet.to_css(PrinterOptions { targets, ..PrinterOptions::default() }).unwrap().code;
    // Vite's `minifyCSS` adds a line end to a CSS chunk that is not inlined.
    if minify { transform(&css, ParserFlags::empty(), targets, true) + "\n" } else { css }
}
