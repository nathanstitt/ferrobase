//! Q6 (spike 2): uniwind's NATIVE build path with no Node. What uniwind's Metro transformer does for the
//! CSS entry (`uniwind/src/bundler/adapters/metro/transformer.ts` 81-112), with uniwind's own build code
//! in QuickJS where the transformer runs it, and Rust in place of its Node packages:
//!
//! 1. the `uniwind.css` artifact (theme variants): uniwind's `buildCSS`, in QuickJS, written to memory;
//! 2. `compileTailwind`: the `tailwind` crate (Rust port of Tailwind CSS), as the Tailwind version that
//!    uniwind's own `@tailwindcss/node` depends on (4.3.3 for uniwind 1.14.0, not the app's 4.3.5), and the
//!    class scan of `tailwind-scanner` with uniwind's sources (the CSS entry's directory, `**/*`, plus the
//!    entry's `@source` rules);
//! 3. `compileNativeCSS`: uniwind's code, in QuickJS; Lightning CSS's parse is the Rust crate (AST as JSON);
//! 4. the module text: `const { Uniwind } = require('uniwind');Uniwind.__reinit(rt => <code>, <themes>,
//!    '<sha256(code \0 themes)>');` (transformer.ts 95-110, the non-dev form: no stylesheet requires).
//!
//! The QuickJS context is the part 5a sandbox's (crates/ferrobase-build/src/quickjs.rs): no clock, no
//! random source, no `eval`. The shims are part 5a's (`uniwind_native/*.js`), with a native entry.
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use rolldown::{
    plugin::{
        __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
        HookUsage, Plugin, PluginContext, SharedLoadPluginContext,
    },
    Bundler, BundlerOptions, InputItem, OutputFormat, Platform, ResolveOptions,
};
use rquickjs::{
    context::intrinsic::{Eval, Json, MapSet, Promise as PromiseIntrinsic, Proxy, RegExp, RegExpCompiler},
    Context, Function, Promise, Runtime,
};
use sha2::{Digest, Sha256};

const SHIMS: &[(&str, &str)] = &[
    ("virtual:uniwind-native", include_str!("uniwind_native/entry.js")),
    ("fs", include_str!("uniwind_native/fs.js")),
    ("path", include_str!("uniwind_native/path.js")),
    ("crypto", include_str!("uniwind_native/crypto.js")),
    ("lightningcss", include_str!("uniwind_native/lightningcss.js")),
    ("@tailwindcss/node", include_str!("uniwind_native/tailwind_node.js")),
];

#[derive(Debug)]
struct Shims;

impl Plugin for Shims {
    fn name(&self) -> Cow<'static, str> {
        "spike:uniwind-native-shims".into()
    }

    async fn resolve_id(&self, _ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        let specifier = args.specifier.strip_prefix("node:").unwrap_or(args.specifier);
        if SHIMS.iter().any(|(name, _)| *name == specifier) {
            return Ok(Some(HookResolveIdOutput::from_id(format!("\0shim:{specifier}"))));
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

/// uniwind's build code (its TypeScript source) and the shims, as one IIFE script.
async fn bundle(package: &Path) -> anyhow::Result<String> {
    let options = BundlerOptions {
        input: Some(vec![InputItem { name: Some("uniwind".into()), import: "virtual:uniwind-native".into() }]),
        cwd: Some(package.to_path_buf()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Iife),
        resolve: Some(ResolveOptions {
            alias: Some(vec![("@".to_string(), vec![Some(package.join("src").display().to_string())])]),
            condition_names: Some(["import", "default"].map(String::from).to_vec()),
            main_fields: Some(["module", "main"].map(String::from).to_vec()),
            extensions: Some([".ts", ".tsx", ".mjs", ".js", ".json"].map(String::from).to_vec()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut bundler = Bundler::with_plugins(options, vec![Arc::new(Pluginable::new(Shims))])?;
    let output = bundler.generate().await.map_err(|errors| anyhow::anyhow!("bundle of uniwind's build code: {errors:?}"))?;
    if let Some(warning) = output.warnings.iter().find(|w| format!("{w:?}").contains("UNRESOLVED_IMPORT")) {
        anyhow::bail!("bundle of uniwind's build code: {warning:?}");
    }
    output
        .assets
        .iter()
        .find_map(|asset| match asset {
            rolldown_common::Output::Chunk(chunk) => Some(chunk.code.clone()),
            rolldown_common::Output::Asset(_) => None,
        })
        .ok_or_else(|| anyhow::anyhow!("no chunk"))
}

/// The part 5a sandbox's setup: no clock, no random source, no run-time compilation.
const SETUP: &str = r"
(() => {
    const impure = (name) => function () { throw new Error(name + ' is not available to build code') }
    Object.defineProperty(globalThis, 'Date', { get: impure('Date'), configurable: false, enumerable: false })
    Object.defineProperty(Math, 'random', { value: impure('Math.random'), writable: false, configurable: false })
    delete globalThis.eval
    const line = (...args) => __log(args.map((a) => (typeof a === 'string' ? a : JSON.stringify(a))).join(' '))
    globalThis.console = { log: line, info: line, warn: line, error: line, debug: line }
    globalThis.Buffer = { from: (value) => String(value) }
    globalThis.structuredClone = (value) => JSON.parse(JSON.stringify(value))
})()
";

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Reads the stylesheets of `@import` for the Tailwind compiler as `@tailwindcss/node` does: files written
/// in this run first (uniwind's artifact), then the disk; a package by its `style` entry. Records each file.
struct Stylesheets<'a> {
    overlay: &'a BTreeMap<PathBuf, String>,
    read: RefCell<Vec<PathBuf>>,
}

impl Stylesheets<'_> {
    fn resolve(id: &str, base: &Path) -> Result<PathBuf, String> {
        if id.starts_with('.') || id.starts_with('/') {
            let file = normalize(&base.join(id));
            return Ok(if file.extension().is_none() { file.with_extension("css") } else { file });
        }
        let (name, sub) = match id.strip_prefix('@') {
            Some(rest) => {
                let mut parts = rest.splitn(3, '/');
                let (scope, pkg, sub) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next());
                (format!("@{scope}/{pkg}"), sub.map(String::from))
            }
            None => {
                let mut parts = id.splitn(2, '/');
                (parts.next().unwrap_or("").to_string(), parts.next().map(String::from))
            }
        };
        let dir = base
            .ancestors()
            .map(|d| d.join("node_modules").join(&name))
            .find(|d| d.join("package.json").is_file())
            .ok_or_else(|| format!("cannot resolve the @import {id:?} from {}", base.display()))?;
        if let Some(sub) = sub {
            let file = dir.join(sub);
            return Ok(if file.extension().is_none() { file.with_extension("css") } else { file });
        }
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("package.json")).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let style = manifest
            .pointer("/exports/./style")
            .or_else(|| manifest.get("style"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("index.css");
        Ok(normalize(&dir.join(style)))
    }

    fn load(&self, id: &str, base: &str) -> Result<tailwind::Stylesheet, String> {
        let path = Self::resolve(id, Path::new(base))?;
        let content = match self.overlay.get(&path) {
            Some(text) => text.clone(),
            None => std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?,
        };
        self.read.borrow_mut().push(path.clone());
        Ok(tailwind::Stylesheet { base: path.parent().unwrap().display().to_string(), path: path.display().to_string(), content })
    }

    fn compile(&self, css: &str, base: &Path, version: tailwind::Version) -> Result<tailwind::Compiler, String> {
        let failure = RefCell::new(None::<String>);
        let loader = |id: &str, from: &str| {
            self.load(id, from).map_err(|message| {
                failure.borrow_mut().get_or_insert_with(|| message.clone());
                tailwind::Error::new(message)
            })
        };
        let options = tailwind::CompileOptions {
            base: base.display().to_string(),
            load_stylesheet: Some(&loader),
            version: Some(version),
            ..tailwind::CompileOptions::default()
        };
        let result = tailwind::compile(css, options);
        if let Some(message) = failure.into_inner() {
            return Err(message);
        }
        result.map_err(|e| e.message)
    }
}

/// The Lightning CSS crate's AST of `code` as JSON, in the form that uniwind's own `lightningcss` npm
/// package (1.30.1, Rust crate 1.0.0-alpha.67) gives its JS visitor. The crate here is 1.0.0-alpha.72;
/// with `NPM_FORM=0` in the environment the JSON is the crate's plain serde form (to show the differences).
pub fn parse_css(code: &str) -> String {
    use lightningcss::stylesheet::{ParserOptions, StyleSheet};
    let sheet = match StyleSheet::parse(code, ParserOptions { filename: "tailwind.css".into(), ..ParserOptions::default() }) {
        Ok(sheet) => sheet,
        Err(error) => return serde_json::json!({ "error": error.to_string() }).to_string(),
    };
    if std::env::var("NPM_FORM").as_deref() == Ok("0") {
        return serde_json::to_string(&sheet).unwrap_or_else(|e| serde_json::json!({ "error": e.to_string() }).to_string());
    }
    match serde::Serialize::serialize(&sheet, serde_content::Serializer::new()) {
        Ok(mut value) => {
            if std::env::var("Q6_DEBUG_AST").is_ok() {
                eprintln!("{value:#?}");
            }
            normalize_token_lists(&mut value, false);
            let mut out = String::new();
            write_json(&value, &mut out);
            out
        }
        Err(error) => serde_json::json!({ "error": error.to_string() }).to_string(),
    }
}

/// JSON text of a serde value, as serde_json writes it, except numbers: an `f32` is widened to `f64`
/// (the npm package passes the f32 to JS as a double: -0.025 becomes -0.02500000037252903), and an
/// infinite number is `1e999`, which `JSON.parse` reads as `Infinity` (serde_json writes `null`;
/// `calc(infinity * 1px)` of `rounded-full` is such a number).
fn write_json(value: &serde_content::Value<'_>, out: &mut String) {
    use serde_content::{Data, Number, Value};
    fn float(x: f64, out: &mut String) {
        if x.is_nan() {
            out.push_str("null");
        } else if x.is_infinite() {
            out.push_str(if x > 0.0 { "1e999" } else { "-1e999" });
        } else {
            out.push_str(&serde_json::Number::from_f64(x).map(|n| n.to_string()).unwrap_or_else(|| "null".into()));
        }
    }
    fn fields(items: &[(std::borrow::Cow<'static, str>, Value<'_>)], out: &mut String) {
        out.push('{');
        for (i, (key, value)) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&serde_json::to_string(key.as_ref()).unwrap());
            out.push(':');
            write_json(value, out);
        }
        out.push('}');
    }
    fn seq(items: &[Value<'_>], out: &mut String) {
        out.push('[');
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json(item, out);
        }
        out.push(']');
    }
    match value {
        Value::Unit => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match n {
            Number::F32(x) => float(f64::from(*x), out),
            Number::F64(x) => float(*x, out),
            Number::I8(x) => out.push_str(&x.to_string()),
            Number::U8(x) => out.push_str(&x.to_string()),
            Number::I16(x) => out.push_str(&x.to_string()),
            Number::U16(x) => out.push_str(&x.to_string()),
            Number::I32(x) => out.push_str(&x.to_string()),
            Number::U32(x) => out.push_str(&x.to_string()),
            Number::I64(x) => out.push_str(&x.to_string()),
            Number::U64(x) => out.push_str(&x.to_string()),
            Number::I128(x) => out.push_str(&x.to_string()),
            Number::U128(x) => out.push_str(&x.to_string()),
            _ => out.push_str("null"),
        },
        Value::Char(c) => out.push_str(&serde_json::to_string(&c.to_string()).unwrap()),
        Value::String(s) => out.push_str(&serde_json::to_string(s.as_ref()).unwrap()),
        Value::Bytes(b) => seq(&b.iter().map(|x| Value::Number(Number::U8(*x))).collect::<Vec<_>>(), out),
        Value::Seq(items) | Value::Tuple(items) => seq(items, out),
        Value::Map(entries) => {
            out.push('{');
            for (i, (key, value)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match key {
                    Value::String(s) => out.push_str(&serde_json::to_string(s.as_ref()).unwrap()),
                    other => {
                        let mut text = String::new();
                        write_json(other, &mut text);
                        out.push_str(&serde_json::to_string(text.trim_matches('"')).unwrap());
                    }
                }
                out.push(':');
                write_json(value, out);
            }
            out.push('}');
        }
        Value::Option(None) => out.push_str("null"),
        Value::Option(Some(inner)) => write_json(inner, out),
        Value::Struct(s) => match &s.data {
            Data::Unit => out.push_str("null"),
            Data::NewType { value } => write_json(value, out),
            Data::Tuple { values } => seq(values, out),
            Data::Struct { fields: items } => fields(items, out),
        },
        Value::Enum(e) => {
            let name = serde_json::to_string(e.variant.as_ref()).unwrap();
            match &e.data {
                Data::Unit => out.push_str(&name),
                Data::NewType { value } => {
                    out.push_str(&format!("{{{name}:"));
                    write_json(value, out);
                    out.push('}');
                }
                Data::Tuple { values } => {
                    out.push_str(&format!("{{{name}:"));
                    seq(values, out);
                    out.push('}');
                }
                Data::Struct { fields: items } => {
                    out.push_str(&format!("{{{name}:"));
                    fields(items, out);
                    out.push('}');
                }
            }
        }
    }
}

/// A field of a tagged struct (`type`, `value`, ...) of the serde form.
fn field<'v, 'a>(value: &'v serde_content::Value<'a>, name: &str) -> Option<&'v serde_content::Value<'a>> {
    match value {
        serde_content::Value::Struct(s) => match &s.data {
            serde_content::Data::Struct { fields } => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v),
            // serde's adjacently tagged form wraps a newtype variant's value in a newtype struct.
            serde_content::Data::NewType { value } => field(value, name),
            _ => None,
        },
        serde_content::Value::Map(entries) => {
            entries.iter().find(|(k, _)| matches!(k, serde_content::Value::String(s) if s == name)).map(|(_, v)| v)
        }
        _ => None,
    }
}

fn tag(value: &serde_content::Value<'_>) -> Option<String> {
    match field(value, "type") {
        Some(serde_content::Value::String(s)) => Some(s.to_string()),
        // The tag of serde's adjacently tagged form is a unit variant.
        Some(serde_content::Value::Enum(e)) => Some(e.variant.to_string()),
        _ => None,
    }
}

/// The kind of a `TokenOrValue` item for the whitespace rule of Lightning CSS 1.0.0-alpha.67.
enum Kind {
    Space,
    Open,
    Close,
    /// After it, whitespace is dropped (`var()`, `env()`, a function, an unresolved colour).
    DelimValue,
    /// A `,` or a delimiter token: it also replaces a whitespace token before it.
    DelimToken,
    Other,
}

fn kind(item: &serde_content::Value<'_>) -> Kind {
    match tag(item).as_deref() {
        Some("token") => match field(item, "value").and_then(tag).as_deref() {
            Some("white-space" | "comment") => Kind::Space,
            Some("parenthesis-block" | "square-bracket-block" | "curly-bracket-block") => Kind::Open,
            Some("close-parenthesis" | "close-square-bracket" | "close-curly-bracket") => Kind::Close,
            Some("delim" | "comma") => Kind::DelimToken,
            _ => Kind::Other,
        },
        Some("var" | "env" | "function" | "unresolved-color") => Kind::DelimValue,
        _ => Kind::Other,
    }
}

fn space() -> serde_content::Value<'static> {
    use serde_content::{Data, Struct, Value};
    let token = Value::Struct(Box::new(Struct {
        name: "Token".into(),
        data: Data::Struct {
            fields: vec![("type".into(), Value::String("white-space".into())), ("value".into(), Value::String(" ".into()))],
        },
    }));
    Value::Struct(Box::new(Struct {
        name: "TokenOrValue".into(),
        data: Data::Struct { fields: vec![("type".into(), Value::String("token".into())), ("value".into(), token)] },
    }))
}

/// Lightning CSS 1.0.0-alpha.67 (`TokenList::parse_into`) drops whitespace after a delimiter, replaces a
/// whitespace before `,` or a delimiter token, and writes every other whitespace or comment as one " ".
/// 1.0.0-alpha.72 keeps the whitespace as written. This gives alpha.72's list (already trimmed at both
/// ends, as alpha.67 trims it) in alpha.67's form. A block's contents restart the rule; a block counts
/// as a delimiter after its end.
fn normalize_list(items: Vec<serde_content::Value<'static>>) -> Vec<serde_content::Value<'static>> {
    let mut out = Vec::with_capacity(items.len());
    let (mut last_delim, mut last_space) = (false, false);
    let mut iter = items.into_iter().peekable();
    while let Some(item) = iter.next() {
        match kind(&item) {
            Kind::Space => {
                if !last_delim {
                    out.push(space());
                    last_space = true;
                }
            }
            Kind::Open => {
                out.push(item);
                let mut depth = 0;
                let mut inner = Vec::new();
                let mut close = None;
                for next in iter.by_ref() {
                    match kind(&next) {
                        Kind::Open => depth += 1,
                        Kind::Close if depth == 0 => {
                            close = Some(next);
                            break;
                        }
                        Kind::Close => depth -= 1,
                        _ => {}
                    }
                    inner.push(next);
                }
                out.extend(normalize_list(inner));
                out.extend(close);
                last_delim = true;
                last_space = false;
            }
            Kind::DelimValue => {
                out.push(item);
                last_delim = true;
                last_space = false;
            }
            Kind::DelimToken => {
                if last_space {
                    *out.last_mut().unwrap() = item;
                } else {
                    out.push(item);
                }
                last_delim = true;
                last_space = false;
            }
            Kind::Close | Kind::Other => {
                out.push(item);
                last_delim = false;
                last_space = false;
            }
        }
    }
    out
}

/// Applies `normalize_list` to each token list (a list of `TokenOrValue`) of the AST, except in
/// selectors (their raw arguments are not normalized in either version).
fn normalize_token_lists(value: &mut serde_content::Value<'static>, in_selector: bool) {
    use serde_content::{Data, Value};
    match value {
        Value::Seq(items) => {
            for item in items.iter_mut() {
                normalize_token_lists(item, in_selector);
            }
            let is_tokens = !items.is_empty() && items.iter().all(|i| matches!(i, Value::Struct(s) if s.name == "TokenOrValue"));
            if is_tokens && !in_selector {
                *items = normalize_list(std::mem::take(items));
            }
        }
        Value::Tuple(items) => items.iter_mut().for_each(|i| normalize_token_lists(i, in_selector)),
        Value::Map(entries) => {
            for (key, item) in entries.iter_mut() {
                let selector = in_selector || matches!(key, Value::String(s) if s.starts_with("selector"));
                normalize_token_lists(item, selector);
            }
        }
        Value::Option(Some(inner)) => normalize_token_lists(inner, in_selector),
        Value::Struct(s) => match &mut s.data {
            Data::NewType { value } => normalize_token_lists(value, in_selector),
            Data::Tuple { values } => values.iter_mut().for_each(|v| normalize_token_lists(v, in_selector)),
            Data::Struct { fields } => {
                for (key, item) in fields.iter_mut() {
                    normalize_token_lists(item, in_selector || key.starts_with("selector"));
                }
            }
            Data::Unit => {}
        },
        Value::Enum(e) => match &mut e.data {
            Data::NewType { value } => normalize_token_lists(value, in_selector),
            Data::Tuple { values } => values.iter_mut().for_each(|v| normalize_token_lists(v, in_selector)),
            Data::Struct { fields } => fields.iter_mut().for_each(|(_, v)| normalize_token_lists(v, in_selector)),
            Data::Unit => {}
        },
        _ => {}
    }
}

/// The Tailwind version that uniwind's own `@tailwindcss/node` depends on (an exact version).
fn uniwind_tailwind_version(package: &Path) -> anyhow::Result<tailwind::Version> {
    let node = [package.join("node_modules/@tailwindcss/node"), package.join("../@tailwindcss/node")]
        .into_iter()
        .find(|d| d.join("package.json").is_file())
        .ok_or_else(|| anyhow::anyhow!("uniwind's @tailwindcss/node is not installed"))?;
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(node.join("package.json"))?)?;
    let text = manifest.pointer("/dependencies/tailwindcss").and_then(serde_json::Value::as_str).unwrap_or("");
    tailwind::Version::parse(text).ok_or_else(|| anyhow::anyhow!("@tailwindcss/node depends on tailwindcss {text:?}, not an exact version"))
}

/// The result: the module text and what led to it (for the comparison with the reference).
pub struct NativeStyles {
    pub module: String,
    pub artifact: String,
    pub tailwind_css: String,
    pub candidates: usize,
    pub tailwind_version: String,
    pub log: Vec<String>,
    pub timings: String,
}

/// uniwind's native style module for the CSS entry `css_entry` (relative to `app`, e.g. `./global.css`).
pub async fn build(app: &Path, platform: &str, css_entry: &str) -> anyhow::Result<NativeStyles> {
    let started = std::time::Instant::now();
    let package = app.join("node_modules/uniwind").canonicalize()?;
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(app.join("package.json"))?)?;
    let extra_themes = manifest.pointer("/uniwind/extraThemes").cloned().unwrap_or(serde_json::json!([]));
    let mut version = uniwind_tailwind_version(&package)?;
    // Q6 experiment only: compile as another Tailwind version (e.g. the app's 4.3.5).
    if let Some(other) = std::env::var("Q6_TAILWIND_VERSION").ok().and_then(|v| tailwind::Version::parse(&v)) {
        version = other;
    }
    let script = bundle(&package).await?;
    let bundled = started.elapsed().as_millis();

    let written: Rc<RefCell<BTreeMap<PathBuf, String>>> = Rc::default();
    let log: Rc<RefCell<Vec<String>>> = Rc::default();
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(64 * 1024 * 1024);
    let context = Context::custom::<(Eval, Json, Proxy, MapSet, PromiseIntrinsic, RegExp, RegExpCompiler)>(&runtime)?;
    let artifact_path = package.join("uniwind.css");
    let entry_file = normalize(&app.join(css_entry));

    let catch = |ctx: &rquickjs::Ctx<'_>, error: rquickjs::Error| anyhow::anyhow!("QuickJS: {error}: {:?}", ctx.catch());
    let themes: String = context.with(|ctx| -> anyhow::Result<String> {
        let globals = ctx.globals();
        let process = rquickjs::Object::new(ctx.clone())?;
        let cwd = app.display().to_string();
        process.set("cwd", Function::new(ctx.clone(), move || cwd.clone())?)?;
        process.set("env", rquickjs::Object::new(ctx.clone())?)?;
        process.set("pid", 1)?;
        globals.set("process", process)?;
        let (base, files) = (app.to_path_buf(), written.clone());
        globals.set(
            "__readFile",
            Function::new(ctx.clone(), move |path: String| -> Option<String> {
                let path = normalize(&base.join(path));
                files.borrow().get(&path).cloned().or_else(|| std::fs::read_to_string(&path).ok())
            })?,
        )?;
        let (base, files) = (app.to_path_buf(), written.clone());
        globals.set(
            "__writeFile",
            Function::new(ctx.clone(), move |path: String, text: String| {
                files.borrow_mut().insert(normalize(&base.join(path)), text);
            })?,
        )?;
        let (base, files) = (app.to_path_buf(), written.clone());
        globals.set(
            "__renameFile",
            Function::new(ctx.clone(), move |from: String, to: String| {
                let mut files = files.borrow_mut();
                if let Some(text) = files.remove(&normalize(&base.join(from))) {
                    files.insert(normalize(&base.join(to)), text);
                }
            })?,
        )?;
        let (base, files) = (app.to_path_buf(), written.clone());
        globals.set(
            "__removeFile",
            Function::new(ctx.clone(), move |path: String| {
                files.borrow_mut().remove(&normalize(&base.join(path)));
            })?,
        )?;
        globals.set("__parseCss", Function::new(ctx.clone(), |code: String| parse_css(&code))?)?;
        let (base, files) = (app.to_path_buf(), written.clone());
        globals.set(
            "__tailwindDependencies",
            Function::new(ctx.clone(), move |css: String, dir: String| -> String {
                let overlay = files.borrow().clone();
                let sheets = Stylesheets { overlay: &overlay, read: RefCell::default() };
                let _ = sheets.compile(&css, &normalize(&base.join(dir)), version);
                let read: Vec<String> = sheets.read.borrow().iter().map(|p| p.display().to_string()).collect();
                serde_json::to_string(&read).unwrap_or_else(|_| "[]".into())
            })?,
        )?;
        let lines = log.clone();
        globals.set("__log", Function::new(ctx.clone(), move |text: String| lines.borrow_mut().push(text))?)?;
        ctx.eval::<(), _>(SETUP).map_err(|e| catch(&ctx, e))?;
        ctx.eval::<(), _>(script.as_str()).map_err(|e| catch(&ctx, e))?;
        let make: Function = globals.get("__uniwindArtifact")?;
        let promise: Promise = make
            .call((css_entry.to_string(), extra_themes.to_string(), artifact_path.display().to_string(), platform.to_string()))
            .map_err(|e| catch(&ctx, e))?;
        promise.finish::<String>().map_err(|e| catch(&ctx, e))
    })?;
    let artifact_ms = started.elapsed().as_millis();
    // uniwind writes the artifact only when it differs from the file on disk (artifacts/css/index.ts 23-27).
    let artifact = match written.borrow().get(&artifact_path) {
        Some(text) => text.clone(),
        None => std::fs::read_to_string(&artifact_path)?,
    };

    // compileTailwind (uniwind/src/bundler/css-compiler/compileTailwind.ts), in Rust.
    let overlay = written.borrow().clone();
    let sheets = Stylesheets { overlay: &overlay, read: RefCell::default() };
    let css = std::fs::read_to_string(&entry_file)?;
    let entry_dir = entry_file.parent().unwrap().to_path_buf();
    let mut compiler = sheets.compile(&css, &entry_dir, version).map_err(|e| anyhow::anyhow!("tailwind: {e}"))?;
    let mut sources: Vec<tailwindcss_oxide::PublicSourceEntry> = compiler
        .sources
        .iter()
        .map(|s| tailwindcss_oxide::PublicSourceEntry { base: s.base.clone(), pattern: s.pattern.clone(), negated: s.negated })
        .collect();
    sources.push(tailwindcss_oxide::PublicSourceEntry { base: entry_dir.display().to_string(), pattern: "**/*".into(), negated: false });
    let candidates = tailwindcss_oxide::Scanner::new(sources).scan();
    let tailwind_css = compiler.build(&candidates);
    let tailwind_ms = started.elapsed().as_millis();

    let code: String = context.with(|ctx| -> anyhow::Result<String> {
        let native: Function = ctx.globals().get("__uniwindNative")?;
        native.call((tailwind_css.clone(),)).map_err(|e| catch(&ctx, e))
    })?;
    let fingerprint = {
        let mut hash = Sha256::new();
        hash.update(code.as_bytes());
        hash.update(b"\0");
        hash.update(themes.as_bytes());
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let module = format!("const {{ Uniwind }} = require('uniwind');Uniwind.__reinit(rt => {code}, {themes}, '{fingerprint}');");
    let timings = format!(
        "bundle {bundled} ms, artifact {} ms, tailwind {} ms, native processor {} ms, total {} ms",
        artifact_ms - bundled,
        tailwind_ms - artifact_ms,
        started.elapsed().as_millis() - tailwind_ms,
        started.elapsed().as_millis()
    );
    let log = log.borrow().clone();
    Ok(NativeStyles { module, artifact, tailwind_css, candidates: candidates.len(), tailwind_version: version.to_string(), log, timings })
}
