//! Env values in the web build. One rule: only a name with the public prefix `FERROBASE_PUBLIC_`
//! ever reaches a client file. A server secret in a JavaScript file that every browser downloads is the
//! failure that this module exists to prevent.
//!
//! # How a value gets into the bundle
//!
//! The bundle gets values through Rolldown's `define` option, which replaces exact member
//! expressions. The define list is built from three parts only, and nothing else:
//!
//! 1. the fixed values of the build's mode (`process.env.NODE_ENV`, `import.meta.env.MODE`, ...; see [`EnvMode`]);
//! 2. the names that One's client runtime needs (`ONE_CLIENT_ENV`, an allow-list in code);
//! 3. the public values: names with the prefix `FERROBASE_PUBLIC_` from the build's environment.
//!
//! A value that is not in the list cannot be in the bundle, because no code ever copies the
//! environment into it. The fallback defines (`process.env` and `import.meta.env` become `{}`, as
//! Vite's define plugin does for a client build) make every other name read as `undefined` (`process.env.NAME`
//! compiles to `{}.NAME`): also in a library, which can probe names freely and never sees the real environment. Rolldown applies
//! a longer define (`process.env.NAME`) before the shorter fallback.
//!
//! # Checks for app code
//!
//! The fallback is the safe default, but a developer must know that a value did not arrive. The
//! plugin `transform` hook of the web build parses each file of the app (`web::is_app_code`) with Oxc
//! and calls `scan_env_uses`:
//!
//! - `process.env.NAME` or `import.meta.env.NAME` where `NAME` is not defined: one warning for each
//!   distinct name, with the first file (sorted by path) that uses it.
//! - `process.env` or `import.meta.env` as a whole object (an alias, a spread, `Object.keys`, a
//!   destructuring, a computed key `process.env[name]`, an optional chain `process.env?.NAME`): a build
//!   error with the file, line and column. A computed key is refused even with a literal, because the
//!   define cannot replace it.
//!
//! A file of a library is not checked: its `process.env.X` is `undefined` and its `process.env` is `{}`.
//!
//! # Where the values come from
//!
//! The process environment is a parameter of the build (`BuildEnv`), so that a test never changes the
//! real one; the binary passes its own (`process_environment`). The process environment wins over each
//! file. The files, each later one winning over the earlier ones: in a production build `<app>/.env`, then
//! `<app>/.env.production`; in the dev build (`ferrobase dev`) `<app>/.env`, `.env.development`, `.env.local`,
//! then `.env.development.local`. A production build never reads `.env.local`, `.env.development`, `.env.test`
//! or any `.env.*.local`; no build reads `.env.test`, `.env.production.local`, or a file of a parent directory.
//! A `.env` file is read in full (an invalid line is an
//! error), but only public names are kept; the other names are counted and never logged at info level.
//! There is no variable expansion: `${OTHER}` stays literal, because an expansion could copy a secret
//! into a public value.
//!
//! # Embedding
//!
//! A value is written as a JSON string (`js_string`) with `<`, `>`, `&`, U+2028 and U+2029 also
//! escaped, so that it is valid in a `.js` file and would also be safe inside an inline `<script>`.
//! Values go into `.js` files only; `index.html` never holds one, and must keep it so.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use oxc::{
    allocator::Allocator,
    ast::ast::{Expression, MemberExpression, StaticMemberExpression},
    ast_visit::{Visit, walk},
    parser::Parser,
    span::GetSpan,
};

use crate::diagnostic::Diagnostic;
use crate::error::{BuildError, io};
use crate::native::Platform;

/// The environment of a build: the names and values of the process environment, as a map.
pub type BuildEnv = BTreeMap<String, String>;

/// The prefix that makes a name public.
pub const PUBLIC_PREFIX: &str = "FERROBASE_PUBLIC_";

/// Which build reads the env values: a production build (`ferrobase build`, `serve`) or the dev build (`ferrobase dev`).
/// It chooses the env files and the fixed values of the define list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnvMode {
    /// A production build.
    Production,
    /// The web build and the native build of dev mode.
    Development,
}

/// The env files that a build reads, from the lowest precedence to the highest: a later file replaces the value of
/// an earlier one, and the process environment replaces each. As Vite's modes: a production build reads `.env` and
/// `.env.production` (no `.local` file: the build of a release does not depend on the files of one machine); the dev
/// build reads `.env`, `.env.development`, `.env.local` and `.env.development.local`.
fn env_files(mode: EnvMode) -> &'static [&'static str] {
    match mode {
        EnvMode::Production => &[".env", ".env.production"],
        EnvMode::Development => &[".env", ".env.development", ".env.local", ".env.development.local"],
    }
}

/// The real environment of this process, for a caller that builds with it. A name or a value that is
/// not valid Unicode is left out.
#[must_use]
pub fn process_environment() -> BuildEnv {
    std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?))).collect()
}

/// Whether `name` is a valid env name: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The global that the build defines as the schema version of the server (`BuildOptions::schema_version`): the client
/// sends it in `hello`, and the server closes a socket with a version that it does not serve (protocol 7).
pub(crate) const SCHEMA_VERSION_DEFINE: &str = "__FERROBASE_SCHEMA_VERSION__";

fn is_public(name: &str) -> bool {
    name.starts_with(PUBLIC_PREFIX) && is_valid_name(name)
}

/// A JavaScript string literal for `text`: a JSON string, with `<`, `>`, `&`, U+2028 and U+2029 escaped.
pub(crate) fn js_string(text: &str) -> String {
    let json = serde_json::to_string(text).expect("a string always serializes");
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out
}

// The `.env` parser.

/// The pairs of a `.env` file, in file order (a later line for a name is a later pair).
///
/// `KEY=value`, with an optional `export ` prefix. A line that is empty or starts with `#` is a comment. A
/// value is single-quoted (literal), double-quoted (the escapes `\n`, `\"` and `\\`; any other `\x` stays as
/// written), or unquoted (trimmed; a `#` after whitespace starts a comment). A quoted value is on one line.
/// A BOM and CRLF line ends are accepted. There is no variable expansion.
///
/// # Errors
///
/// An invalid line (`BuildError::EnvFile`, with `file` and the line; the reason never holds a value).
pub(crate) fn parse_dotenv(text: &str, file: &str) -> Result<Vec<(String, String)>, BuildError> {
    let mut pairs = Vec::new();
    for (index, raw) in text.strip_prefix('\u{feff}').unwrap_or(text).split('\n').enumerate() {
        let fail = |reason: &str| BuildError::EnvFile { file: file.to_string(), line: index + 1, reason: reason.to_string() };
        let line = raw.trim_end_matches('\r').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = match line.strip_prefix("export") {
            Some(rest) if rest.starts_with(char::is_whitespace) => rest.trim_start(),
            _ => line,
        };
        let Some((name, rest)) = line.split_once('=') else { return Err(fail("not a NAME=value line")) };
        let name = name.trim_end();
        if !is_valid_name(name) {
            return Err(fail("the name is not valid: it must match [A-Za-z_][A-Za-z0-9_]*"));
        }
        let value = parse_value(rest).map_err(fail)?;
        pairs.push((name.to_string(), value));
    }
    Ok(pairs)
}

/// The value after `=`: see `parse_dotenv`.
fn parse_value(rest: &str) -> Result<String, &'static str> {
    let trimmed = rest.trim_start();
    let after_quote = |quote_end: usize| -> Result<(), &'static str> {
        let tail = trimmed[quote_end..].trim_start();
        // Only a comment may follow a closing quote, and only after whitespace.
        if tail.is_empty() || (tail.starts_with('#') && trimmed[quote_end..].starts_with(char::is_whitespace)) {
            Ok(())
        } else {
            Err("text after the closing quote")
        }
    };
    match trimmed.chars().next() {
        Some('\'') => {
            let end = trimmed[1..].find('\'').ok_or("a quote is not closed")? + 1;
            after_quote(end + 1)?;
            Ok(trimmed[1..end].to_string())
        }
        Some('"') => {
            let mut value = String::new();
            let mut chars = trimmed.char_indices().skip(1);
            while let Some((at, c)) = chars.next() {
                match c {
                    '"' => {
                        after_quote(at + 1)?;
                        return Ok(value);
                    }
                    '\\' => match chars.next() {
                        Some((_, 'n')) => value.push('\n'),
                        Some((_, '"')) => value.push('"'),
                        Some((_, '\\')) => value.push('\\'),
                        Some((_, other)) => {
                            value.push('\\');
                            value.push(other);
                        }
                        None => return Err("a quote is not closed"),
                    },
                    other => value.push(other),
                }
            }
            Err("a quote is not closed")
        }
        _ => {
            // A comment starts at a `#` that follows whitespace; a `#` right after `=` is part of the value.
            let comment = rest.char_indices().find(|&(at, c)| c == '#' && rest[..at].ends_with(char::is_whitespace)).map(|(at, _)| at);
            Ok(rest[..comment.unwrap_or(rest.len())].trim().to_string())
        }
    }
}

// The public values.

/// The public env values of a build: `FERROBASE_PUBLIC_` names, with their values. No other name or value is
/// kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PublicEnv {
    values: BTreeMap<String, String>,
    /// The schema version of the server that the build is made for: the value of the global `__FERROBASE_SCHEMA_VERSION__`.
    schema_version: Option<String>,
}

impl PublicEnv {
    /// Reads the sources (see the module documentation) and keeps the public names.
    ///
    /// # Errors
    ///
    /// An env file that cannot be read, or has an invalid line.
    pub(crate) fn load(app: &Path, process: &BuildEnv, mode: EnvMode) -> Result<Self, BuildError> {
        let mut values = BTreeMap::new();
        let mut ignored: BTreeSet<&str> = BTreeSet::new();
        let mut owned_ignored: BTreeSet<String> = BTreeSet::new();
        for file in env_files(mode) {
            let path = app.join(file);
            if !path.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&path).map_err(io("read", &path))?;
            // A name that appears twice in one file: the later line wins; a later file wins over an earlier one.
            for (name, value) in parse_dotenv(&text, file)? {
                if is_public(&name) {
                    values.insert(name, value);
                } else {
                    owned_ignored.insert(name);
                }
            }
        }
        // The process environment wins over each file.
        for (name, value) in process {
            if is_public(name) {
                values.insert(name.clone(), value.clone());
            } else {
                ignored.insert(name);
            }
        }
        let ignored_count = ignored.iter().map(ToString::to_string).chain(owned_ignored).collect::<BTreeSet<_>>().len();
        tracing::info!(public_names = values.len(), ignored_names = ignored_count, "env values for the web build");
        // The names only; never a value, and never a name that is not public.
        tracing::debug!(names = ?values.keys().collect::<Vec<_>>(), "public env names");
        Ok(Self { values, schema_version: None })
    }

    /// The same values, with the schema version that the define `__FERROBASE_SCHEMA_VERSION__` gets (none: no define).
    pub(crate) fn with_schema_version(mut self, schema_version: Option<&str>) -> Self {
        self.schema_version = schema_version.map(str::to_string);
        self
    }

    /// The `(name, value)` pairs, sorted by name: what the build id hashes.
    pub(crate) fn pairs(&self) -> Vec<(String, String)> {
        self.values.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

// The define list.

/// The names that One's client runtime reads in a production web SPA build, with One's values
/// (the app name is `ONE_APP_NAME`, added by `client_defines`). An allow-list: nothing else from One.
///
/// - `NODE_ENV`: `vxrn/src/config/getBaseViteConfigOnly.ts` (`define`, line 88: the mode, `production`). The
///   value here is that of a production build; `one_client_env` gives `development` in the dev build.
/// - `REACT_NATIVE_VERSION`: the same file and block: the `version` of `react-native/package.json`.
/// - `VITE_ENVIRONMENT`, `VITE_NATIVE`, `ONE_PLATFORM`, `TAMAGUI_TARGET`, `TAMAGUI_ENVIRONMENT`: the
///   `client` entry of `@vxrn/utils/src/platformEnv.ts`, which `one/src/vite/one.ts` line 742
///   (`getPlatformEnvDefine('client')`) defines as `process.env.<NAME>` and `import.meta.env.<NAME>`.
///   `EXPO_OS` is set for native only, so it is not defined on web.
/// - `ONE_DEFAULT_RENDER_MODE`: `one/src/vite/one.ts` lines 746-751 (`web.defaultRenderMode`); One's
///   client reads it in `one/src/config.ts` line 6. A SPA build is `spa`.
/// - `TAMAGUI_REACT_19`: `one/src/vite/one.ts` line 841.
const ONE_CLIENT_ENV: &[(&str, &str)] = &[
    ("NODE_ENV", "production"),
    ("REACT_NATIVE_VERSION", "0.88.0"),
    ("VITE_ENVIRONMENT", "client"),
    ("VITE_NATIVE", ""),
    ("ONE_PLATFORM", "web"),
    ("TAMAGUI_TARGET", "web"),
    ("TAMAGUI_ENVIRONMENT", "client"),
    ("ONE_DEFAULT_RENDER_MODE", "spa"),
    ("TAMAGUI_REACT_19", "1"),
];

/// The client that a define list is for: the web SPA, or a native bundle of one platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientTarget {
    /// The web SPA.
    Web,
    /// A React Native bundle.
    Native(Platform),
}

/// The names that One's client runtime reads, with their values as JavaScript text.
///
/// On the web, `ONE_CLIENT_ENV`. On native, the values of One's native build (vxrn's native
/// `define`, as spike 2 of the native bundle took them): `VITE_ENVIRONMENT`, `ONE_PLATFORM`,
/// `EXPO_OS` and `TAMAGUI_ENVIRONMENT` are the platform, `VITE_NATIVE` is `"1"`, `TAMAGUI_TARGET`
/// is `native`, and `VXRN_REACT_19` is the boolean `false`.
fn one_client_env(target: ClientTarget, mode: EnvMode) -> Vec<(String, String)> {
    let node_env = match mode {
        EnvMode::Production => "production",
        EnvMode::Development => "development",
    };
    match target {
        ClientTarget::Web => {
            ONE_CLIENT_ENV.iter().map(|(k, v)| ((*k).to_string(), js_string(if *k == "NODE_ENV" { node_env } else { v }))).collect()
        }
        ClientTarget::Native(platform) => {
            let platform = js_string(platform.as_str());
            [
                ("NODE_ENV", js_string(node_env)),
                ("VXRN_REACT_19", "false".to_string()),
                ("VITE_ENVIRONMENT", platform.clone()),
                ("VITE_NATIVE", js_string("1")),
                ("ONE_PLATFORM", platform.clone()),
                ("EXPO_OS", platform.clone()),
                ("TAMAGUI_TARGET", js_string("native")),
                ("TAMAGUI_ENVIRONMENT", platform),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect()
        }
    }
}

/// The define list of a client build, sorted by key: the fixed values, One's names for the target, the
/// app name and the public values; then the fallbacks that make every other name `undefined` (and the
/// whole object `{}`), as Vite's define plugin does for a client build.
pub(crate) fn client_defines(target: ClientTarget, app_name: &str, public: &PublicEnv, mode: EnvMode) -> Vec<(String, String)> {
    let mut list: BTreeMap<String, String> = BTreeMap::new();
    // `__DEV__`: `vxrn/src/config/getBaseViteConfigOnly.ts` line 88, false in production. The
    // `import.meta.env` built-ins are Vite's for a client build. The dev build has React's development builds,
    // which Fast Refresh needs.
    let (dev, prod, name) = match mode {
        EnvMode::Production => ("false", "true", "\"production\""),
        EnvMode::Development => ("true", "false", "\"development\""),
    };
    for (key, value) in [
        ("__DEV__", dev),
        ("import.meta.env.SSR", "false"),
        ("import.meta.env.DEV", dev),
        ("import.meta.env.PROD", prod),
        ("import.meta.env.MODE", name),
        ("process.env", "{}"),
        ("global.process.env", "{}"),
        ("globalThis.process.env", "{}"),
        ("import.meta.env", "{}"),
    ] {
        list.insert(key.to_string(), value.to_string());
    }
    // The client reads this global for the `schemaVersion` of its `hello` (protocol 7). With no version the name is not
    // defined, and the client finds no global and sends `null`.
    if let Some(version) = &public.schema_version {
        list.insert(SCHEMA_VERSION_DEFINE.to_string(), js_string(version));
    }
    // `ONE_APP_NAME`: `one/src/vite/one.ts` line 1025, read by `one/src/platform/app-info`.
    let one = one_client_env(target, mode).into_iter().chain([("ONE_APP_NAME".to_string(), js_string(app_name))]);
    let public = public.values.iter().map(|(k, v)| (k.clone(), js_string(v)));
    for (name, value) in one.chain(public) {
        // The scanner takes `globalThis.process.env.NAME` and `global.process.env.NAME` as the same name.
        for prefix in ["", "globalThis.", "global."] {
            list.insert(format!("{prefix}process.env.{name}"), value.clone());
        }
        list.insert(format!("import.meta.env.{name}"), value);
    }
    list.into_iter().collect()
}

/// The names that a define list gives a value, for `process.env` and for `import.meta.env`.
#[derive(Debug, Clone, Default)]
pub(crate) struct DefinedNames {
    process: BTreeSet<String>,
    meta: BTreeSet<String>,
}

impl DefinedNames {
    pub(crate) fn of(defines: &[(String, String)]) -> Self {
        let mut names = Self::default();
        for (key, _) in defines {
            if let Some(name) = key.strip_prefix("process.env.") {
                names.process.insert(name.to_string());
            } else if let Some(name) = key.strip_prefix("import.meta.env.") {
                names.meta.insert(name.to_string());
            }
        }
        names
    }

    fn is_defined(&self, object: EnvObject, name: &str) -> bool {
        match object {
            EnvObject::Process => self.process.contains(name),
            EnvObject::ImportMeta => self.meta.contains(name),
        }
    }
}

// The scan of app code.

/// `process.env` or `import.meta.env`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum EnvObject {
    Process,
    ImportMeta,
}

impl EnvObject {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Process => "process.env",
            Self::ImportMeta => "import.meta.env",
        }
    }
}

/// One use of an env object in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnvUse {
    pub(crate) object: EnvObject,
    /// `Some(NAME)` for `object.NAME`; `None` for the object as a whole (or a computed key).
    pub(crate) name: Option<String>,
    pub(crate) line: usize,
    pub(crate) column: usize,
}

/// The line and column (from 1) of the byte `offset` of `source`. Oxc's offsets count a BOM at the start; the column
/// does not (an editor does not show it).
pub(crate) fn position(source: &str, offset: usize) -> (usize, usize) {
    let before = &source[..offset.min(source.len())];
    let before = before.strip_prefix('\u{feff}').unwrap_or(before);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |last| last.chars().count()) + 1;
    (line, column)
}

fn is_process(expr: &Expression<'_>) -> bool {
    match expr.get_inner_expression() {
        Expression::Identifier(id) => id.name == "process",
        Expression::StaticMemberExpression(member) => {
            member.property.name == "process"
                && matches!(member.object.get_inner_expression(), Expression::Identifier(id) if id.name == "globalThis" || id.name == "global")
        }
        _ => false,
    }
}

/// The env object that `member` is, when it is `process.env` (also `globalThis.process.env`) or `import.meta.env`.
fn static_env_object(member: &StaticMemberExpression<'_>) -> Option<EnvObject> {
    if member.property.name != "env" {
        None
    } else if is_process(&member.object) {
        Some(EnvObject::Process)
    } else if matches!(member.object.get_inner_expression(), Expression::ImportMeta(_)) {
        Some(EnvObject::ImportMeta)
    } else {
        None
    }
}

fn env_object(expr: &Expression<'_>) -> Option<EnvObject> {
    match expr.get_inner_expression() {
        Expression::StaticMemberExpression(member) => static_env_object(member),
        _ => None,
    }
}

struct Scanner<'s> {
    source: &'s str,
    uses: Vec<EnvUse>,
}

impl Scanner<'_> {
    fn record(&mut self, object: EnvObject, name: Option<String>, offset: u32) {
        let (line, column) = position(self.source, offset as usize);
        self.uses.push(EnvUse { object, name, line, column });
    }
}

impl<'a> Visit<'a> for Scanner<'_> {
    fn visit_expression(&mut self, it: &Expression<'a>) {
        // An env object that no member access below consumed: a whole-object use.
        if let Some(object) = env_object(it) {
            self.record(object, None, it.span().start);
            return;
        }
        walk::walk_expression(self, it);
    }

    fn visit_member_expression(&mut self, it: &MemberExpression<'a>) {
        if let Some(object) = env_object(it.object()) {
            match it {
                MemberExpression::StaticMemberExpression(member) if !member.optional => {
                    self.record(object, Some(member.property.name.to_string()), it.span().start);
                }
                // A computed key, also a literal one, and an optional chain: the define cannot replace it.
                _ => self.record(object, None, it.span().start),
            }
            if let MemberExpression::ComputedMemberExpression(member) = it {
                self.visit_expression(&member.expression);
            }
            return;
        }
        // `process.env = x`: the object itself in a position that is not an expression.
        if let MemberExpression::StaticMemberExpression(member) = it
            && let Some(object) = static_env_object(member)
        {
            self.record(object, None, it.span().start);
            return;
        }
        walk::walk_member_expression(self, it);
    }
}

/// The uses of `process.env` and `import.meta.env` in the JavaScript or TypeScript `source` of the file `path`,
/// in source order, read as the client builds read it (`crate::syntax`). A file that does not parse, or that has an
/// extension that Oxc does not know, has none: Rolldown reports the error itself.
pub(crate) fn scan_env_uses(path: &str, source: &str) -> Vec<EnvUse> {
    let Some(source_type) = crate::syntax::source_type(path) else { return Vec::new() };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return Vec::new();
    }
    let mut scanner = Scanner { source, uses: Vec::new() };
    scanner.visit_program(&parsed.program);
    scanner.uses.sort_by_key(|u| (u.line, u.column));
    scanner.uses
}

/// What the app code of a build used: the names that are not defined (the first place of each, by
/// file path then line), and the uses of a whole object.
#[derive(Debug, Default)]
pub(crate) struct EnvReport {
    /// `(object, name)` to `(file, line)` of the first use.
    undefined: BTreeMap<(EnvObject, String), (String, usize)>,
    /// `(file, line, column, object)` of each whole-object use.
    whole: BTreeSet<(String, usize, usize, EnvObject)>,
}

impl EnvReport {
    /// Adds the uses of the file `file` (relative to the app).
    pub(crate) fn add(&mut self, file: &str, uses: &[EnvUse], names: &DefinedNames) {
        for used in uses {
            match &used.name {
                None => {
                    self.whole.insert((file.to_string(), used.line, used.column, used.object));
                }
                Some(name) if !names.is_defined(used.object, name) => {
                    let place = (file.to_string(), used.line);
                    let first = self.undefined.entry((used.object, name.clone())).or_insert_with(|| place.clone());
                    if place < *first {
                        *first = place;
                    }
                }
                Some(_) => {}
            }
        }
    }

    /// The first whole-object use, by file, line and column.
    pub(crate) fn error(&self) -> Option<BuildError> {
        self.whole.iter().next().map(|(file, line, column, object)| BuildError::EnvObject {
            file: file.clone(),
            line: *line,
            column: *column,
            object: object.text(),
        })
    }

    /// One warning for each name that is not defined, sorted, in the words of the build `target`.
    pub(crate) fn warnings(&self, target: ClientTarget) -> Vec<Diagnostic> {
        self.undefined
            .iter()
            .map(|((object, name), (file, line))| {
                let object = object.text();
                let message = match target {
                    ClientTarget::Web => format!(
                        "{object}.{name} is not public; the web build replaces it with undefined. Rename it to {PUBLIC_PREFIX}... if the browser needs it, or read it in a server hook."
                    ),
                    ClientTarget::Native(_) => format!(
                        "{object}.{name} is not public; the native build replaces it with undefined. Rename it to {PUBLIC_PREFIX}... if the app needs it at run time."
                    ),
                };
                let mut found = Diagnostic::new("env_not_public", message).in_file(file.clone());
                found.line = Some(*line);
                found
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Vec<(String, String)> {
        parse_dotenv(text, ".env").unwrap()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    #[test]
    fn the_parser_reads_each_form_of_a_line() {
        let table: &[(&str, &[(&str, &str)])] = &[
            ("A=1", &[("A", "1")]),
            ("export A=1", &[("A", "1")]),
            ("export   A = 1", &[("A", "1")]),
            ("exportA=1", &[("exportA", "1")]),
            ("A=", &[("A", "")]),
            ("A=   ", &[("A", "")]),
            ("A=''", &[("A", "")]),
            ("A=\"\"", &[("A", "")]),
            ("A=a=b=c", &[("A", "a=b=c")]),
            ("A=  spaced out  ", &[("A", "spaced out")]),
            ("A=one # a comment", &[("A", "one")]),
            ("A=one\t# a comment", &[("A", "one")]),
            ("A=one#not-a-comment", &[("A", "one#not-a-comment")]),
            ("A=#hash-first", &[("A", "#hash-first")]),
            ("A= # only a comment", &[("A", "")]),
            ("A='single # kept \\n literal'", &[("A", "single # kept \\n literal")]),
            ("A=\"double # kept\"", &[("A", "double # kept")]),
            ("A=\"line\\nbreak \\\"q\\\" back\\\\slash \\x\"", &[("A", "line\nbreak \"q\" back\\slash \\x")]),
            ("A=\"quoted\" # then a comment", &[("A", "quoted")]),
            ("A='quoted' # then a comment", &[("A", "quoted")]),
            ("# a comment\n\n   # indented comment\nA=1", &[("A", "1")]),
            ("A=1\r\nB=2\r\n", &[("A", "1"), ("B", "2")]),
            ("\u{feff}A=1", &[("A", "1")]),
            ("A=1\nA=2", &[("A", "1"), ("A", "2")]),
            ("A=${B}\nB=x", &[("A", "${B}"), ("B", "x")]),
            ("A=\"${B}\"", &[("A", "${B}")]),
            ("A=$B", &[("A", "$B")]),
            ("_under_9=1", &[("_under_9", "1")]),
            ("A=it's fine", &[("A", "it's fine")]),
            ("", &[]),
        ];
        for (text, expected) in table {
            assert_eq!(parse(text), pairs(expected), "{text:?}");
        }
    }

    #[test]
    fn an_invalid_line_is_an_error_with_the_file_and_line_and_no_value() {
        let table = [
            ("no equals sign", 1),
            ("A=1\n1A=2", 2),
            ("A=1\n\n-A=2", 3),
            ("A B=2", 1),
            ("=2", 1),
            ("A=\"open", 1),
            ("A='open", 1),
            ("A=\"quoted\" trailing", 1),
            ("A='quoted'trailing", 1),
            ("A=\"quoted\"# glued comment", 1),
        ];
        for (text, line) in table {
            let error = parse_dotenv(text, ".env.production").unwrap_err();
            assert!(
                matches!(&error, BuildError::EnvFile { file, line: l, .. } if file == ".env.production" && *l == line),
                "{text:?}: {error}"
            );
            assert!(!error.to_string().contains("trailing") && !error.to_string().contains("open\""), "{error}");
        }
    }

    #[test]
    fn a_value_is_a_json_string_with_the_html_and_line_separator_characters_escaped() {
        assert_eq!(js_string("a\"b\\c\nd"), r#""a\"b\\c\nd""#);
        assert_eq!(js_string("</script>&"), r#""\u003c/script\u003e\u0026""#);
        assert_eq!(js_string("\u{2028}\u{2029}"), r#""\u2028\u2029""#);
        for text in ["plain", "\"", "\\", "\n\r\t", "</script><!--", "\u{2028}x\u{2029}", "emoji \u{1f600}", "\u{0}"] {
            let encoded = js_string(text);
            assert_eq!(serde_json::from_str::<String>(&encoded).unwrap(), text, "{encoded}");
            assert!(!encoded.contains(['<', '>', '&', '\u{2028}', '\u{2029}', '\n']), "{encoded}");
        }
    }

    fn app_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = ferrobase_testlog::private_tempdir();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    fn env(list: &[(&str, &str)]) -> BuildEnv {
        pairs(list).into_iter().collect()
    }

    #[test]
    fn only_public_names_are_kept_and_the_sources_have_a_fixed_order() {
        let dir = app_with(&[
            (".env", "FERROBASE_PUBLIC_A=env\nFERROBASE_PUBLIC_B=env\nFERROBASE_PUBLIC_C=env\nSECRET=abc\nPUBLIC_NOT=x\n"),
            (".env.production", "FERROBASE_PUBLIC_A=prod\nFERROBASE_PUBLIC_B=prod\nSECRET=def\n"),
            (".env.local", "FERROBASE_PUBLIC_A=local\nFERROBASE_PUBLIC_L=local\n"),
            (".env.development", "FERROBASE_PUBLIC_D=development\n"),
            (".env.test", "FERROBASE_PUBLIC_T=test\n"),
            (".env.production.local", "FERROBASE_PUBLIC_P=production-local\n"),
        ]);
        let loaded =
            PublicEnv::load(dir.path(), &env(&[("FERROBASE_PUBLIC_A", "process"), ("SECRET", "ghi"), ("HOME", "/h")]), EnvMode::Production)
                .unwrap();
        assert_eq!(
            loaded.pairs(),
            pairs(&[("FERROBASE_PUBLIC_A", "process"), ("FERROBASE_PUBLIC_B", "prod"), ("FERROBASE_PUBLIC_C", "env")])
        );
    }

    #[test]
    fn a_public_name_that_is_not_a_valid_identifier_is_ignored() {
        let dir = app_with(&[]);
        let loaded = PublicEnv::load(
            dir.path(),
            &env(&[("FERROBASE_PUBLIC_A-B", "x"), ("FERROBASE_PUBLIC_OK", "y"), ("FERROBASE_PUBLIC_", "z")]),
            EnvMode::Production,
        )
        .unwrap();
        assert_eq!(loaded.pairs(), pairs(&[("FERROBASE_PUBLIC_", "z"), ("FERROBASE_PUBLIC_OK", "y")]));
    }

    #[test]
    fn the_defines_are_sorted_and_hold_only_the_allow_list_and_the_public_values() {
        let dir = app_with(&[(".env", "FERROBASE_PUBLIC_G=hi\nSECRET=abc\n")]);
        let public = PublicEnv::load(dir.path(), &env(&[("SECRET", "ghi")]), EnvMode::Production).unwrap();
        let list = client_defines(ClientTarget::Web, "My \"app\"", &public, EnvMode::Production);
        assert!(list.windows(2).all(|w| w[0].0 < w[1].0), "sorted and unique");
        let map: BTreeMap<_, _> = list.iter().cloned().collect();
        assert_eq!(map["process.env.ONE_APP_NAME"], "\"My \\\"app\\\"\"");
        assert_eq!(map["import.meta.env.ONE_APP_NAME"], "\"My \\\"app\\\"\"");
        assert_eq!(map["process.env.NODE_ENV"], "\"production\"");
        assert_eq!(map["import.meta.env.MODE"], "\"production\"");
        assert_eq!(map["import.meta.env.PROD"], "true");
        assert_eq!(map["import.meta.env.DEV"], "false");
        assert_eq!(map["import.meta.env.SSR"], "false");
        assert_eq!(map["process.env.FERROBASE_PUBLIC_G"], "\"hi\"");
        assert_eq!(map["import.meta.env.FERROBASE_PUBLIC_G"], "\"hi\"");
        assert_eq!(map["process.env"], "{}");
        assert_eq!(map["import.meta.env"], "{}");
        assert_eq!(map["__DEV__"], "false");
        for (key, value) in &list {
            assert!(!key.contains("SECRET") && !value.contains("abc") && !value.contains("ghi"), "{key}");
        }
        // Each name of One's list is defined for both forms.
        for (name, _) in ONE_CLIENT_ENV {
            assert!(map.contains_key(&format!("process.env.{name}")) && map.contains_key(&format!("import.meta.env.{name}")), "{name}");
        }
        assert_eq!(map["process.env.ONE_PLATFORM"], "\"web\"");
        assert!(!map.contains_key("process.env.EXPO_OS"));
    }

    #[test]
    fn the_development_files_are_read_and_a_later_file_wins() {
        let dir = app_with(&[
            (".env", "FERROBASE_PUBLIC_A=1\nFERROBASE_PUBLIC_B=1\n"),
            (".env.development", "FERROBASE_PUBLIC_B=2\nFERROBASE_PUBLIC_C=2\n"),
            (".env.local", "FERROBASE_PUBLIC_C=3\n"),
            (".env.development.local", "FERROBASE_PUBLIC_A=4\n"),
            (".env.production", "FERROBASE_PUBLIC_D=9\n"),
        ]);
        let development = PublicEnv::load(dir.path(), &env(&[]), EnvMode::Development).unwrap();
        assert_eq!(development.pairs(), pairs(&[("FERROBASE_PUBLIC_A", "4"), ("FERROBASE_PUBLIC_B", "2"), ("FERROBASE_PUBLIC_C", "3")]));
        // The process environment wins over each file.
        let process = PublicEnv::load(dir.path(), &env(&[("FERROBASE_PUBLIC_B", "7")]), EnvMode::Development).unwrap();
        assert_eq!(process.pairs(), pairs(&[("FERROBASE_PUBLIC_A", "4"), ("FERROBASE_PUBLIC_B", "7"), ("FERROBASE_PUBLIC_C", "3")]));
        let production = PublicEnv::load(dir.path(), &env(&[]), EnvMode::Production).unwrap();
        assert_eq!(production.pairs(), pairs(&[("FERROBASE_PUBLIC_A", "1"), ("FERROBASE_PUBLIC_B", "1"), ("FERROBASE_PUBLIC_D", "9")]));
    }

    #[test]
    fn a_secret_of_env_local_is_not_defined() {
        let dir = app_with(&[(".env.local", "SECRET=abc123xyz\nFERROBASE_PUBLIC_X=1\n")]);
        let public = PublicEnv::load(dir.path(), &env(&[]), EnvMode::Development).unwrap();
        assert_eq!(public.pairs(), pairs(&[("FERROBASE_PUBLIC_X", "1")]));
        let list = client_defines(ClientTarget::Web, "app", &public, EnvMode::Development);
        assert!(list.iter().all(|(key, value)| !key.contains("SECRET") && !value.contains("abc123xyz")), "{list:#?}");
    }

    #[test]
    fn the_development_defines_have_the_mode() {
        let public = PublicEnv::default();
        let development: BTreeMap<_, _> = client_defines(ClientTarget::Web, "app", &public, EnvMode::Development).into_iter().collect();
        let production: BTreeMap<_, _> = client_defines(ClientTarget::Web, "app", &public, EnvMode::Production).into_iter().collect();
        let keys = ["process.env.NODE_ENV", "import.meta.env.MODE", "__DEV__", "import.meta.env.DEV", "import.meta.env.PROD"];
        let values = |map: &BTreeMap<String, String>| keys.iter().map(|key| map[*key].clone()).collect::<Vec<_>>();
        assert_eq!(values(&development), ["\"development\"", "\"development\"", "true", "true", "false"]);
        assert_eq!(values(&production), ["\"production\"", "\"production\"", "false", "false", "true"]);
        // Each form of `NODE_ENV` follows the mode.
        for key in ["globalThis.process.env.NODE_ENV", "global.process.env.NODE_ENV", "import.meta.env.NODE_ENV"] {
            assert_eq!(development[key], "\"development\"", "{key}");
        }
        // Only the mode differs: the same keys, and the same values for every other key.
        assert_eq!(development.keys().collect::<Vec<_>>(), production.keys().collect::<Vec<_>>());
        let differ: Vec<&String> = development.keys().filter(|key| development[*key] != production[*key]).collect();
        assert_eq!(differ.len(), 8, "{differ:#?}");
    }

    #[test]
    fn the_native_defines_have_the_platform_and_the_same_app_name_and_public_values() {
        let dir = app_with(&[(".env", "FERROBASE_PUBLIC_G=hi\nSECRET=abc\n")]);
        let public = PublicEnv::load(dir.path(), &env(&[]), EnvMode::Production).unwrap();
        for platform in [Platform::Ios, Platform::Android] {
            let list = client_defines(ClientTarget::Native(platform), "notes", &public, EnvMode::Production);
            let map: BTreeMap<_, _> = list.iter().cloned().collect();
            let name = format!("\"{}\"", platform.as_str());
            for key in ["ONE_PLATFORM", "EXPO_OS", "VITE_ENVIRONMENT", "TAMAGUI_ENVIRONMENT"] {
                assert_eq!(map[&format!("process.env.{key}")], name, "{key}");
            }
            assert_eq!(map["process.env.TAMAGUI_TARGET"], "\"native\"");
            assert_eq!(map["process.env.VITE_NATIVE"], "\"1\"");
            assert_eq!(map["process.env.VXRN_REACT_19"], "false");
            assert_eq!(map["process.env.NODE_ENV"], "\"production\"");
            assert_eq!(map["process.env.ONE_APP_NAME"], "\"notes\"");
            assert_eq!(map["process.env.FERROBASE_PUBLIC_G"], "\"hi\"");
            assert_eq!(map["__DEV__"], "false");
            assert!(!map.contains_key("process.env.ONE_DEFAULT_RENDER_MODE"));
            assert!(list.iter().all(|(k, v)| !k.contains("SECRET") && !v.contains("abc")));
        }
    }

    /// The one place of `__DEV__` and `NODE_ENV` for a native build: the mode of the define list (spec 8 of part 5e).
    #[test]
    fn the_defines_of_a_native_target_by_mode() {
        let public = PublicEnv::default();
        for platform in [Platform::Ios, Platform::Android] {
            for (mode, dev, node_env) in
                [(EnvMode::Development, "true", "\"development\""), (EnvMode::Production, "false", "\"production\"")]
            {
                let map: BTreeMap<_, _> = client_defines(ClientTarget::Native(platform), "app", &public, mode).into_iter().collect();
                assert_eq!(map["__DEV__"], dev, "{platform:?} {mode:?}");
                assert_eq!(map["process.env.NODE_ENV"], node_env, "{platform:?} {mode:?}");
                assert_eq!(map["process.env.ONE_PLATFORM"], format!("\"{}\"", platform.as_str()), "{platform:?} {mode:?}");
            }
        }
    }

    fn scan(text: &str) -> Vec<(EnvObject, Option<String>, usize, usize)> {
        scan_env_uses("app/x.tsx", text).into_iter().map(|u| (u.object, u.name, u.line, u.column)).collect()
    }

    #[test]
    fn the_scan_finds_names_and_whole_uses_with_positions() {
        use EnvObject::{ImportMeta, Process};
        let named = |o, n: &str, l, c| (o, Some(n.to_string()), l, c);
        assert_eq!(scan("const a = process.env.A"), [named(Process, "A", 1, 11)]);
        assert_eq!(scan("x\n  const a = import.meta.env.B + (process.env).C"), [named(ImportMeta, "B", 2, 13), named(Process, "C", 2, 33)]);
        assert_eq!(scan("const e = process.env"), [(Process, None, 1, 11)]);
        assert_eq!(scan("f(import.meta.env)"), [(ImportMeta, None, 1, 3)]);
        assert_eq!(scan("g({ ...process.env })"), [(Process, None, 1, 8)]);
        assert_eq!(scan("const { A } = process.env"), [(Process, None, 1, 15)]);
        assert_eq!(scan("process.env[k]"), [(Process, None, 1, 1)]);
        assert_eq!(scan("process.env['A']"), [(Process, None, 1, 1)]);
        assert_eq!(scan("process.env?.A"), [(Process, None, 1, 1)]);
        assert_eq!(scan("globalThis.process.env.A"), [named(Process, "A", 1, 1)]);
        assert_eq!(scan("const t = <T,>(x: T) => process.env.A as string"), [named(Process, "A", 1, 25)]);
        assert_eq!(scan("// process.env\nconst s = 'process.env'; const o = { process: { env: 1 } }; o.process.env"), []);
        assert_eq!(scan("const process = 1; process.x"), []);
        assert_eq!(scan("this is not javascript ("), []);
        assert_eq!(scan_env_uses("styles.css", "process.env"), []);
        // A BOM is not a column of the first line; CRLF ends a line.
        assert_eq!(scan("\u{feff}const a = process.env.A"), [named(Process, "A", 1, 11)]);
        assert_eq!(scan("\u{feff}x\r\n  const a = process.env.B"), [named(Process, "B", 2, 13)]);
    }

    /// The scan reads a file as the bundlers read it: `.js` with JSX, `.mjs` and `.cjs` without.
    #[test]
    fn the_scan_reads_jsx_in_a_js_file() {
        let jsx = "const a = <A b={process.env.B} />";
        let names = |file| scan_env_uses(file, jsx).into_iter().map(|u| u.name).collect::<Vec<_>>();
        assert_eq!(names("app/x.js"), [Some("B".to_string())]);
        assert_eq!(names("app/x.mjs"), Vec::<Option<String>>::new());
        assert_eq!(names("app/x.cjs"), Vec::<Option<String>>::new());
        // A `.js` file with no JSX is read as before.
        assert_eq!(scan_env_uses("app/x.js", "const a = 1 < 2 > process.env.C").len(), 1);
    }

    #[test]
    fn the_report_has_one_warning_for_each_name_with_its_first_file_and_one_error_for_the_first_whole_use() {
        let names = DefinedNames::of(&client_defines(ClientTarget::Web, "a", &PublicEnv::default(), EnvMode::Production));
        let mut report = EnvReport::default();
        let use_of = |name: Option<&str>, line| EnvUse { object: EnvObject::Process, name: name.map(String::from), line, column: 1 };
        report.add("app/z.tsx", &[use_of(Some("SECRET_KEY"), 1), use_of(Some("NODE_ENV"), 2)], &names);
        report.add("app/a.tsx", &[use_of(Some("SECRET_KEY"), 9), use_of(None, 4)], &names);
        report.add("app/a.tsx", &[use_of(Some("SECRET_KEY"), 2)], &names);
        assert_eq!(report.warnings(ClientTarget::Web).len(), 1);
        assert!(
            report.warnings(ClientTarget::Web)[0]
                .to_string()
                .starts_with("app/a.tsx:2: process.env.SECRET_KEY is not public; the web build replaces it with undefined.")
        );
        assert!(matches!(report.error(), Some(BuildError::EnvObject { file, line: 4, .. }) if file == "app/a.tsx"));
    }

    #[test]
    fn the_not_public_warning_names_the_build_that_replaces_the_value() {
        let names = DefinedNames::of(&client_defines(ClientTarget::Web, "a", &PublicEnv::default(), EnvMode::Production));
        let mut report = EnvReport::default();
        report.add("app/a.tsx", &[EnvUse { object: EnvObject::Process, name: Some("SECRET_KEY".into()), line: 1, column: 1 }], &names);
        let web = report.warnings(ClientTarget::Web)[0].message.clone();
        assert!(web.contains("the web build replaces it with undefined") && web.contains("if the browser needs it"), "{web}");
        for platform in [Platform::Ios, Platform::Android] {
            let native = report.warnings(ClientTarget::Native(platform))[0].message.clone();
            assert!(native.contains("the native build replaces it with undefined"), "{native}");
            assert!(native.contains("if the app needs it at run time"), "{native}");
            assert!(!native.contains("web") && !native.contains("browser") && !native.contains("server hook"), "{native}");
        }
    }
}
