//! The uniwind adapter of the web build. uniwind (Tailwind for React Native) supports Vite (web) and
//! Metro (native); this module does on the web what its Vite plugin
//! (`uniwind/src/bundler/adapters/vite/vite.ts`) does, with uniwind's own build code where the plugin
//! runs it:
//!
//! - **Activation.** The app lists `uniwind` in the `dependencies` or `devDependencies` of its
//!   `package.json`. The plugin's options come from the `uniwind` key of the same file: `extraThemes`
//!   (a list of theme names) is the only one; the CSS entry (the plugin's `cssEntryFile`) is the one CSS
//!   file that the app imports and that holds `@import "uniwind"`. With no key, the plugin's defaults
//!   apply (the themes `light` and `dark`).
//! - **Versions.** The adapter uses uniwind's internal source layout, so the installed `uniwind` and
//!   `tailwindcss` must be the versions it was checked against ([`UNIWIND_VERSION`],
//!   `crate::tailwind::TAILWIND_VERSION`).
//! - **Resolve.** `react-native` is uniwind's web components, except inside uniwind's own `dist`, where
//!   it is `react-native-web`; `./createOrderedCSSStyleSheet` from `react-native-web`'s StyleSheet is
//!   uniwind's version of that file (see `crate::web`).
//! - **Themes in JS.** uniwind's `config.js` gets `;Uniwind.__reinit(() => ({}), [<themes>])` appended,
//!   so that `Uniwind.setTheme` accepts the app's own themes at run time.
//! - **CSS.** In this order, as a Vite build with `@tailwindcss/vite` and the plugin runs them:
//!   1. uniwind writes its `uniwind.css` artifact (the theme variants of the CSS entry): uniwind's code,
//!      in QuickJS (`crate::quickjs`), writing to memory;
//!   2. Tailwind compiles the CSS entry with the app's class names (`crate::tailwind`, no JavaScript);
//!   3. `@tailwindcss/vite` optimizes it (`crate::tailwind::optimize`);
//!   4. Vite's Lightning CSS step runs uniwind's CSS visitor: the AST goes to QuickJS as JSON, uniwind's
//!      visitor changes it, and only the rules that a visitor returned come back through JSON;
//!   5. Vite minifies the CSS (when the build minifies).
//!
//! No code of `node_modules` runs on the host: Rolldown bundles uniwind's build code (it parses, never
//! runs it), and QuickJS runs it with a time limit, the 64 MiB memory limit, no clock and no random
//! source. [`UniwindRun`] is one such run, for the web or for native; `UniwindRun::start` lists the
//! functions that the code gets.
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use lightningcss::{
    printer::PrinterOptions,
    rules::{CssRule, CssRuleList},
    stylesheet::{MinifyOptions, ParserFlags, ParserOptions, StyleSheet},
    targets::{Browsers, Targets},
};
use rolldown::plugin::{
    __inner::Pluginable, HookLoadArgs, HookLoadOutput, HookLoadReturn, HookResolveIdArgs, HookResolveIdOutput, HookResolveIdReturn,
    HookUsage, Plugin, PluginContext, PluginContextResolveOptions, SharedLoadPluginContext,
};
use rquickjs::{Function, Promise};

mod function;
mod native;
pub(crate) mod native_resolve;
mod npm_form;
mod visited_json;

pub(crate) use native::{NativeStyles, StyleCheck, StyleMode};
use npm_form::NpmFormError;
pub(crate) use npm_form::parse_css_npm_form;
use visited_json::VisitedJson;

use crate::{
    error::{BuildError, io},
    native::Platform,
    quickjs::Sandbox,
    sources::{Refusal, check_build_read, display, normalize},
    tailwind::{self, ScanSources, TAILWIND_VERSION, TailwindSettings, check_version},
};

/// The uniwind version that this adapter was checked against (`tests/tailwind.rs`).
pub(crate) const UNIWIND_VERSION: &str = "1.14.0";

/// The time that uniwind's build code may take in one build (bundle load, artifact and visitor).
const SCRIPT_LIMIT: Duration = Duration::from_secs(30);

/// The largest total size of the files that build code writes to memory: 16 MiB.
const MAX_WRITTEN_BYTES: usize = 16 * 1024 * 1024;

/// The name of the entry module of a run's bundle; its code is the run's entry script.
const ENTRY: &str = "virtual:uniwind-entry";

/// The entry script of the web run: the artifact step, then uniwind's CSS visitor (`__uniwindVisit`).
const WEB_ENTRY: &str = include_str!("uniwind/entry.js");

/// The modules that uniwind's build code and the entry scripts import and that the bundle gets from these
/// shims. `virtual:uniwind-artifact` is the artifact step that every entry script imports.
const SHIMS: &[(&str, &str)] = &[
    ("virtual:uniwind-artifact", include_str!("uniwind/artifact.js")),
    ("fs", include_str!("uniwind/fs.js")),
    ("path", include_str!("uniwind/path.js")),
    ("crypto", include_str!("uniwind/crypto.js")),
    ("lightningcss", include_str!("uniwind/lightningcss.js")),
    ("@tailwindcss/node", include_str!("uniwind/tailwind_node.js")),
];

/// The themes that uniwind always has.
const BASE_THEMES: &[&str] = &["light", "dark"];

/// An app that uses uniwind: its package directory and its themes.
#[derive(Debug, Clone)]
pub(crate) struct Uniwind {
    /// `node_modules/uniwind`, canonical.
    package: PathBuf,
    /// `extraThemes` of the app's options, in order.
    extra_themes: Vec<String>,
}

/// The `uniwind` key of `package.json`: the options of uniwind's Vite plugin that Ferrobase reads.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Options {
    #[serde(default)]
    extra_themes: Vec<String>,
}

/// A theme name becomes a CSS class and a JS string: a letter, then letters, digits, `-` and `_`.
fn valid_theme(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Uniwind {
    /// The uniwind setup of `app` (canonical): `None` when its `package.json` does not list `uniwind`.
    ///
    /// # Errors
    ///
    /// uniwind or tailwindcss is not installed or not the supported version
    /// (`BuildError::PackageMissing`, `BuildError::UnsupportedVersion`), or the `uniwind` options are
    /// not valid (`BuildError::Uniwind`).
    pub(crate) fn detect(app: &Path) -> Result<Option<Self>, BuildError> {
        let Ok(text) = std::fs::read_to_string(app.join("package.json")) else { return Ok(None) };
        let Ok(manifest) = ferrobase_json::from_str::<serde_json::Value>(&text) else { return Ok(None) };
        let listed = ["dependencies", "devDependencies"].iter().any(|key| manifest.get(*key).and_then(|d| d.get("uniwind")).is_some());
        if !listed {
            return Ok(None);
        }
        let package = check_version(app, "uniwind", UNIWIND_VERSION)?;
        check_version(app, "tailwindcss", TAILWIND_VERSION)?;
        let options: Options = match manifest.get("uniwind") {
            None => Options::default(),
            Some(value) => ferrobase_json::from_value(value.clone()).map_err(|e| BuildError::Uniwind {
                reason: format!(
                    "the \"uniwind\" key of package.json is not valid ({e}); the only option is \"extraThemes\": [\"<name>\", ...]"
                ),
            })?,
        };
        if let Some(bad) = options.extra_themes.iter().find(|name| !valid_theme(name)) {
            return Err(BuildError::Uniwind {
                reason: format!("the theme name {bad:?} in package.json is not valid: a letter, then letters, digits, - and _"),
            });
        }
        Ok(Some(Self { package, extra_themes: options.extra_themes }))
    }

    /// All the themes, as uniwind's config gives them: `light`, `dark`, then the app's, each once.
    pub(crate) fn themes(&self) -> Vec<String> {
        let mut themes: Vec<String> = BASE_THEMES.iter().map(ToString::to_string).collect();
        for theme in &self.extra_themes {
            if !themes.contains(theme) {
                themes.push(theme.clone());
            }
        }
        themes
    }

    /// uniwind's web components: what `react-native` resolves to on the web, outside uniwind's `dist`.
    pub(crate) fn components(&self) -> PathBuf {
        self.package.join("dist/module/components/web/index.js")
    }

    /// uniwind's version of `react-native-web`'s `createOrderedCSSStyleSheet.js`.
    pub(crate) fn ordered_stylesheet(&self) -> PathBuf {
        self.package.join("dist/module/components/web/createOrderedCSSStyleSheet.js")
    }

    /// Whether the module `id` is part of uniwind's built code (`dist/`).
    pub(crate) fn is_own_dist(&self, id: &str) -> bool {
        Path::new(id).starts_with(self.package.join("dist"))
    }

    /// The code that the plugin appends to uniwind's `config.js` (`dist/**/config/config.js`), or `None`
    /// for any other module.
    pub(crate) fn config_suffix(&self, id: &str) -> Option<String> {
        if !self.is_own_dist(id) || !id.replace('\\', "/").ends_with("config/config.js") {
            return None;
        }
        Some(format!("\n;Uniwind.__reinit(() => ({{}}), {})", self.stringified_themes()))
    }

    /// The Tailwind version of uniwind's native path: the exact `dependencies.tailwindcss` of uniwind's own
    /// `@tailwindcss/node` (in uniwind's `node_modules`, else beside uniwind), which uniwind's Metro transformer
    /// compiles with. It can differ from the app's `tailwindcss`, which the web build uses.
    ///
    /// # Errors
    ///
    /// `BuildError::PackageMissing` when uniwind has no `@tailwindcss/node`; `BuildError::Uniwind` when it depends on
    /// a range, or on a version that the Tailwind compiler cannot compile as. The cause is then uniwind's own package,
    /// not the app's `tailwindcss`, so the error says so.
    pub(crate) fn tailwind_version_for_native(&self) -> Result<tailwind::Version, BuildError> {
        const NODE: &str = "@tailwindcss/node";
        let manifest = [Some(self.package.join("node_modules").join(NODE)), self.package.parent().map(|dir| dir.join(NODE))]
            .into_iter()
            .flatten()
            .map(|dir| dir.join("package.json"))
            .find(|file| file.is_file())
            .ok_or_else(|| BuildError::PackageMissing { package: NODE.to_string() })?;
        let text = std::fs::read_to_string(&manifest).map_err(io("read", &manifest))?;
        let dependency = ferrobase_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|json| json.pointer("/dependencies/tailwindcss").and_then(serde_json::Value::as_str).map(String::from))
            .unwrap_or_default();
        let (oldest, newest) = (tailwind::Version::OLDEST, tailwind::Version::NATIVE);
        match tailwind::Version::parse(&dependency) {
            Some(version) if (oldest..=newest).contains(&version) => Ok(version),
            _ => Err(BuildError::Uniwind {
                reason: format!(
                    "uniwind's own {NODE} depends on tailwindcss {dependency:?}, which is not an exact version from {oldest} to \
                     {newest}; uniwind's native styles compile with that dependency, not with the app's tailwindcss, so this \
                     uniwind package is not one that the build supports (uniwind {UNIWIND_VERSION} is)"
                ),
            }),
        }
    }

    /// The Tailwind settings of uniwind's native path: [`Self::tailwind_version_for_native`] and uniwind's
    /// scan sources ([`ScanSources::EntryDirectory`]).
    ///
    /// # Errors
    ///
    /// As [`Self::tailwind_version_for_native`].
    pub(crate) fn native_tailwind_settings(&self) -> Result<TailwindSettings, BuildError> {
        Ok(TailwindSettings { version: self.tailwind_version_for_native()?, sources: ScanSources::EntryDirectory })
    }

    /// The web CSS of the CSS entry `entry` (a canonical file of the app) and uniwind's console lines.
    ///
    /// # Errors
    ///
    /// The bundle of uniwind's build code fails (`BuildError::Uniwind`), the script fails
    /// (`BuildError::BuildScript`), a read is refused, or Tailwind fails (`BuildError::Tailwind`).
    pub(crate) async fn web_css(
        &self,
        app: &Path,
        entry: &Path,
        minify: bool,
        marks: &crate::css::UrlMarks,
    ) -> Result<UniwindCss, BuildError> {
        let (scan, run) = self.web_scan(app, entry, marks).await?;
        Self::web_finish(app, entry, &run, scan, minify)
    }

    /// The first part of [`Self::web_css`]: uniwind's run with its artifact, and the Tailwind scan of `entry` in it.
    ///
    /// # Errors
    ///
    /// As [`Self::web_css`].
    pub(crate) async fn web_scan(
        &self,
        app: &Path,
        entry: &Path,
        marks: &crate::css::UrlMarks,
    ) -> Result<(tailwind::EntryScan, UniwindRun), BuildError> {
        let run = UniwindRun::start(self, app, WEB_ENTRY, TailwindSettings::web(), CssAstForm::Crate).await?;
        run.artifact(entry, None)?;
        let scan = run.scan(entry, Some(marks))?;
        Ok((scan, run))
    }

    /// The rest of [`Self::web_css`] for the scan of [`Self::web_scan`]: Tailwind's CSS, `optimize`, and uniwind's
    /// CSS visitor in the same run.
    ///
    /// # Errors
    ///
    /// As [`Self::web_css`].
    pub(crate) fn web_finish(
        app: &Path,
        entry: &Path,
        run: &UniwindRun,
        scan: tailwind::EntryScan,
        minify: bool,
    ) -> Result<UniwindCss, BuildError> {
        let compiled = scan.build();
        let fail = |reason: String| BuildError::Tailwind { file: display(app, entry), reason };
        let optimized = tailwind::optimize(&compiled, minify).map_err(fail)?;

        // Vite's Lightning CSS step with uniwind's visitor.
        let mut stylesheet = StyleSheet::parse(&optimized, ParserOptions { filename: "global.css".into(), ..ParserOptions::default() })
            .map_err(|e| fail(e.to_string()))?;
        // NaN and infinite numbers go to the visitor as JavaScript has them, as Vite's Lightning CSS gives them: JSON's
        // `null` for them is another value, which uniwind's `removeNulls` drops.
        let ast = npm_form::marked_json(&stylesheet).map_err(|e| fail(e.to_string()))?;
        let visited = run.call("uniwind's CSS visitor", "__uniwindVisit", ast)?;
        let visited: Vec<serde_json::Value> = ferrobase_json::from_str(&visited).map_err(|e| fail(format!("the visitor's rules: {e}")))?;
        stylesheet.rules = rebuild(visited, &stylesheet.rules).map_err(fail)?;
        let targets = vite_targets();
        stylesheet.minify(MinifyOptions { targets, ..MinifyOptions::default() }).map_err(|e| fail(e.to_string()))?;
        let css = stylesheet.to_css(PrinterOptions { targets, ..PrinterOptions::default() }).map_err(|e| fail(e.to_string()))?.code;
        // Vite's `minifyCSS` adds a line end to a CSS chunk.
        let css = if minify { tailwind::transform(&css, ParserFlags::empty(), targets, true).map_err(fail)? + "\n" } else { css };
        Ok(UniwindCss { css, warnings: run.warnings() })
    }
}

/// The form of the CSS AST that `__parseCss` gives uniwind's build code in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CssAstForm {
    /// The Lightning CSS crate's own serde form: the web run, whose output was checked with it.
    Crate,
    /// The form of uniwind's `lightningcss` npm package (`npm_form`), which uniwind's native style compiler reads.
    Npm,
}

/// One run of uniwind's build code in the QuickJS sandbox: the bundle of an entry script with uniwind's source
/// and the shims, the host functions, and the files that the run wrote to memory. The web path and the native
/// path each start one for a CSS entry.
pub(crate) struct UniwindRun {
    host: Host,
    sandbox: Sandbox,
    /// `node_modules/uniwind`, canonical.
    package: PathBuf,
    /// `extraThemes` of the app's options, in order.
    extra_themes: Vec<String>,
    /// How `Self::tailwind` compiles, and which version `__tailwindDependencies` compiles as.
    settings: TailwindSettings,
}

impl UniwindRun {
    /// Bundles `entry_script` (the code of the entry module: it imports `virtual:uniwind-artifact`, which
    /// defines `__uniwindArtifact`, and defines the run's later functions) with uniwind's source, and loads it in
    /// a new sandbox with the host functions. `settings` is how the run compiles Tailwind; `css_ast` is the form of the
    /// CSS AST that the build code gets (the crate's for the web, the npm package's for uniwind's native compiler).
    ///
    /// The host functions that uniwind's build code gets in QuickJS, each a Rust function:
    /// `__readFile` (a file written in this run, else a read under `crate::sources::check_build_read`:
    /// the app, not its hidden files, and its `node_modules` packages; a refused read is a build error),
    /// `__writeFile`, `__renameFile` and `__removeFile` (in memory only, at most 16 MiB in all),
    /// `__parseCss` (the Lightning CSS AST as JSON, in the form `css_ast`), `__tailwindDependencies` (the stylesheets
    /// that Tailwind's compile of a CSS text loads), `__log` (console lines, which become warnings) and `__function`
    /// (the `Function` constructor that the bundle sees: a body is parsed on its own and runs only in a second sandbox,
    /// see `function.rs`).
    /// `process.cwd()` is the app directory, `process.pid` is 1, `crypto.randomBytes` gives zeros (uniwind
    /// names a temporary file with them, in memory). There is no network, no clock and no random source.
    ///
    /// # Errors
    ///
    /// The bundle fails (`BuildError::Uniwind`), or the sandbox or the script cannot start
    /// (`BuildError::BuildScript`).
    pub(crate) async fn start(
        uniwind: &Uniwind,
        app: &Path,
        entry_script: &'static str,
        settings: TailwindSettings,
        css_ast: CssAstForm,
    ) -> Result<Self, BuildError> {
        let script = bundle(app, &uniwind.package, entry_script).await?;
        let sandbox = Sandbox::new(SCRIPT_LIMIT).map_err(|source| BuildError::BuildScript { step: "start", source })?;
        // One deadline for the whole run, the build code's `Function` included.
        let host = Host::new(app, settings.version, css_ast, sandbox.deadline());
        let loaded = sandbox.with(|ctx| {
            host.install(ctx)?;
            // The bundle sees `__uniwindFunction` as `Function` (`function.rs`); the global stays without compilation.
            ctx.eval::<(), _>(format!("((Function) => {{\n{script}\n}})(globalThis.__uniwindFunction)"))
        });
        host.check()?;
        loaded.map_err(|source| BuildError::BuildScript { step: "loading uniwind's build code", source })?;
        Ok(Self { host, sandbox, package: uniwind.package.clone(), extra_themes: uniwind.extra_themes.clone(), settings })
    }

    /// uniwind's `uniwind.css` artifact (the theme variants of the CSS entry `css_entry`, a canonical file of the
    /// app), written to the run's memory: with the config of uniwind's Vite plugin when `platform` is `None`, else
    /// with the config of its Metro transformer for `platform`.
    ///
    /// # Errors
    ///
    /// A read is refused or a host function failed (`BuildError::Uniwind`), the script fails
    /// (`BuildError::BuildScript`), or uniwind's config has another platform than asked (`BuildError::Uniwind`).
    pub(crate) fn artifact(&self, css_entry: &Path, platform: Option<Platform>) -> Result<(), BuildError> {
        let artifact = self.package.join("uniwind.css");
        let entry_name = format!("./{}", display(&self.host.app, css_entry));
        let themes = serde_json::to_string(&self.extra_themes).unwrap_or_else(|_| "[]".into());
        let made = self.sandbox.with(|ctx| {
            let make: Function = ctx.globals().get("__uniwindArtifact")?;
            let promise: Promise = make.call((entry_name, themes, artifact.display().to_string(), platform.map(Platform::as_str)))?;
            promise.finish::<String>()
        });
        self.host.check()?;
        let chosen = made.map_err(|source| BuildError::BuildScript { step: "uniwind's theme artifact", source })?;
        let asked = platform.map_or("web", Platform::as_str);
        if chosen != asked {
            return Err(BuildError::Uniwind { reason: format!("uniwind's config is for the platform {chosen:?}, not {asked:?}") });
        }
        Ok(())
    }

    /// Tailwind's CSS of `entry` (a canonical file of the app) with the run's settings, before any optimize: the
    /// files that the run wrote (the artifact) come before the disk. `marks`: the web build's marks for the `url()`s
    /// of imported files; the native path gives none, and its `url()`s stay as written.
    ///
    /// # Errors
    ///
    /// As `tailwind::compile_entry`.
    #[cfg(test)]
    pub(crate) fn tailwind(&self, entry: &Path, marks: Option<&crate::css::UrlMarks>) -> Result<String, BuildError> {
        Ok(self.scan(entry, marks)?.build())
    }

    /// The Tailwind scan of `entry` in the run, before Tailwind makes the CSS (`EntryScan::build` makes it).
    ///
    /// # Errors
    ///
    /// As `tailwind::compile_entry`.
    pub(crate) fn scan(&self, entry: &Path, marks: Option<&crate::css::UrlMarks>) -> Result<tailwind::EntryScan, BuildError> {
        let overlay = self.host.written.borrow().clone();
        tailwind::scan_entry(&self.host.app, entry, &overlay, marks, &self.settings)
    }

    /// Calls the global function `function` of the entry script with one string, for its string result.
    ///
    /// # Errors
    ///
    /// A read is refused or a host function failed (`BuildError::Uniwind`: the cause, also when the script then
    /// threw), or the script fails (`BuildError::BuildScript` with `step`).
    pub(crate) fn call(&self, step: &'static str, function: &str, argument: String) -> Result<String, BuildError> {
        let result = self.sandbox.with(|ctx| {
            let function: Function = ctx.globals().get(function)?;
            function.call((argument,))
        });
        self.host.check()?;
        result.map_err(|source| BuildError::BuildScript { step, source })
    }

    /// The console lines of the run so far, each as a warning.
    pub(crate) fn warnings(&self) -> Vec<String> {
        self.host.log.borrow().iter().map(|line| format!("uniwind: {line}")).collect()
    }
}

/// The CSS that the adapter made for the CSS entry, and uniwind's console lines.
#[derive(Debug)]
pub(crate) struct UniwindCss {
    /// The CSS, as uniwind's Vite build writes it.
    pub(crate) css: String,
    /// One line for each console line of uniwind's build code (a theme that misses a variable, ...).
    pub(crate) warnings: Vec<String>,
}

/// Serves the entry script and the shims in place of the Node modules that uniwind's build code imports.
#[derive(Debug)]
struct Shims {
    /// The code of the entry module ([`ENTRY`]).
    entry: &'static str,
}

impl Shims {
    fn code(&self, name: &str) -> Option<&'static str> {
        if name == ENTRY {
            return Some(self.entry);
        }
        SHIMS.iter().find(|(n, _)| *n == name).map(|(_, code)| *code)
    }
}

impl Plugin for Shims {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:uniwind-shims".into()
    }

    async fn resolve_id(&self, _ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        let specifier = args.specifier.strip_prefix("node:").unwrap_or(args.specifier);
        if self.code(specifier).is_some() {
            return Ok(Some(HookResolveIdOutput::from_id(format!("\0shim:{specifier}"))));
        }
        Ok(None)
    }

    async fn load(&self, _ctx: SharedLoadPluginContext, args: &HookLoadArgs<'_>) -> HookLoadReturn {
        let Some(name) = args.id.strip_prefix("\0shim:") else { return Ok(None) };
        Ok(Some(HookLoadOutput { code: self.code(name).unwrap_or_default().into(), ..Default::default() }))
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId | HookUsage::Load
    }
}

/// The read rule for the modules of uniwind's build code: each module that a module of the bundle imports must be
/// inside the importer's own package root, or inside the root of a package that the import names (the build's read rule,
/// `sources::check_script`). A tampered uniwind cannot import `/abs/path/secret.json` or `../../.env.json`: its text
/// would enter the script that runs in the sandbox and could reach the theme CSS.
#[derive(Debug)]
struct ReadRule {
    app: PathBuf,
    /// The canonical root of uniwind's package: the entry module is virtual, and what it imports must lie inside.
    package: PathBuf,
}

impl Plugin for ReadRule {
    fn name(&self) -> Cow<'static, str> {
        "ferrobase:uniwind-read-rule".into()
    }

    async fn resolve_id(&self, ctx: &PluginContext, args: &HookResolveIdArgs<'_>) -> HookResolveIdReturn {
        let Some(importer) = args.importer else { return Ok(None) };
        if args.specifier.starts_with('\0') {
            return Ok(None);
        }
        let options = PluginContextResolveOptions { import_kind: args.kind, skip_self: true, ..Default::default() };
        let Ok(resolved) = ctx.resolve(args.specifier, Some(importer), Some(options)).await? else { return Ok(None) };
        if resolved.id.starts_with('\0') {
            return Ok(None);
        }
        if importer.starts_with('\0') {
            // The virtual entry has no file: what it imports must be a file inside uniwind's own package root.
            let inside = Path::new(resolved.id.as_str()).canonicalize().is_ok_and(|canonical| canonical.starts_with(&self.package));
            if !inside {
                return Err(anyhow::anyhow!(BuildError::Uniwind {
                    reason: format!(
                        "uniwind's build code imports {}, which is outside uniwind's package; build code may read nothing else",
                        crate::sources::display(&self.app, Path::new(resolved.id.as_str()))
                    )
                }));
            }
            return Ok(Some(HookResolveIdOutput::from_id(resolved.id.to_string())));
        }
        crate::sources::check_script(&self.app, Path::new(importer), args.specifier, false, Path::new(resolved.id.as_str())).map_err(
            |refusal| {
                anyhow::anyhow!(BuildError::Uniwind {
                    reason: format!("uniwind's build code imports {}, which {}", refusal.path, refusal.reason)
                })
            },
        )?;
        Ok(Some(HookResolveIdOutput::from_id(resolved.id.to_string())))
    }

    fn register_hook_usage(&self) -> HookUsage {
        HookUsage::ResolveId
    }
}

/// One script: `entry_script`, uniwind's build code from `<package>/src` and the shims, as an IIFE.
async fn bundle(app: &Path, package: &Path, entry_script: &'static str) -> Result<String, BuildError> {
    let fail = |reason: String| BuildError::Uniwind { reason: format!("cannot bundle uniwind's build code: {reason}") };
    let options = rolldown::BundlerOptions {
        input: Some(vec![rolldown::InputItem { name: Some("uniwind".into()), import: ENTRY.into() }]),
        cwd: Some(package.to_path_buf()),
        platform: Some(rolldown::Platform::Neutral),
        format: Some(rolldown::OutputFormat::Iife),
        resolve: Some(rolldown::ResolveOptions {
            alias: Some(vec![("@".to_string(), vec![Some(package.join("src").display().to_string())])]),
            // The resolver adds `import` for an import and `require` for a `require()`.
            condition_names: Some(["default"].map(String::from).to_vec()),
            main_fields: Some(["module", "main"].map(String::from).to_vec()),
            extensions: Some([".ts", ".tsx", ".mjs", ".js", ".json"].map(String::from).to_vec()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut bundler = rolldown::Bundler::with_plugins(
        options,
        vec![
            Arc::new(Pluginable::new(Shims { entry: entry_script })),
            Arc::new(Pluginable::new(ReadRule {
                app: app.to_path_buf(),
                package: package.canonicalize().unwrap_or_else(|_| package.to_path_buf()),
            })),
        ],
    )
    .map_err(|e| fail(format!("{e:?}")))?;
    let output = bundler.generate().await.map_err(|errors| {
        fail(
            errors
                .into_vec()
                .iter()
                .map(|d| d.to_message_with(&rolldown_error::DiagnosticOptions { cwd: package.to_path_buf() }))
                .collect::<Vec<_>>()
                .join("; "),
        )
    })?;
    if let Some(warning) = output.warnings.iter().find(|w| w.kind().to_string() == "UNRESOLVED_IMPORT") {
        return Err(fail(warning.to_message_with(&rolldown_error::DiagnosticOptions { cwd: package.to_path_buf() })));
    }
    output
        .assets
        .iter()
        .find_map(|asset| match asset {
            rolldown_common::Output::Chunk(chunk) => Some(chunk.code.clone()),
            rolldown_common::Output::Asset(_) => None,
        })
        .ok_or_else(|| fail("no chunk".into()))
}

/// The most console lines, and bytes of them, that a run keeps; a further line is dropped.
const MAX_LOG_LINES: usize = 1000;
const MAX_LOG_BYTES: usize = 256 * 1024;
/// The note that stands in the log where lines were dropped, once.
const LOG_LIMIT_NOTE: &str = "console output passed the limit of 1000 lines or 256 KiB; the lines after it are dropped";
/// The most refused reads that a run keeps (the first is the error; the rest only repeat it).
const MAX_REFUSED: usize = 64;

/// Adds `text` to `lines` unless the log holds `max_lines` lines or `max_bytes` bytes: then one note
/// is added, and every further line is dropped.
fn push_bounded(lines: &mut Vec<String>, text: String, max_lines: usize, max_bytes: usize) {
    if lines.last().is_some_and(|last| last == LOG_LIMIT_NOTE) {
        return;
    }
    let bytes: usize = lines.iter().map(String::len).sum();
    if lines.len() >= max_lines || bytes + text.len() > max_bytes {
        lines.push(LOG_LIMIT_NOTE.to_string());
    } else {
        lines.push(text);
    }
}

fn push_refusal(refused: &mut Vec<Refusal>, refusal: Refusal) {
    if refused.len() < MAX_REFUSED {
        refused.push(refusal);
    }
}

/// The state behind the host functions of one run.
struct Host {
    app: PathBuf,
    /// The Tailwind version that `__tailwindDependencies` compiles as.
    tailwind: tailwind::Version,
    /// The form of the AST that `__parseCss` gives.
    css_ast: CssAstForm,
    /// Files written in this run (path → text), never on disk.
    written: Rc<RefCell<BTreeMap<PathBuf, String>>>,
    /// Reads that the rule refused.
    refused: Rc<RefCell<Vec<Refusal>>>,
    /// A failure of a host function that the script may have caught.
    failure: Rc<RefCell<Option<String>>>,
    /// Console lines.
    log: Rc<RefCell<Vec<String>>>,
    /// The `Function` constructor of the build code (`function.rs`).
    functions: Rc<function::Functions>,
}

/// `console` and the Node globals that uniwind's build code reads. `Buffer.from` keeps a string a
/// string: every caller passes it to the `lightningcss` shim, which takes text.
const PRELUDE: &str = r"
(() => {
    const line = (...args) => __log(args.map((a) => (typeof a === 'string' ? a : JSON.stringify(a))).join(' '))
    globalThis.console = { log: line, info: line, warn: line, error: line, debug: line }
    globalThis.Buffer = { from: (value) => String(value) }
    globalThis.structuredClone = (value) => JSON.parse(JSON.stringify(value))
})()
";

impl Host {
    /// The host of a run whose sandbox has the deadline `deadline`: the build code's `Function` shares it.
    fn new(app: &Path, tailwind: tailwind::Version, css_ast: CssAstForm, deadline: std::time::Instant) -> Self {
        Self {
            app: app.to_path_buf(),
            tailwind,
            css_ast,
            written: Rc::default(),
            refused: Rc::default(),
            failure: Rc::default(),
            log: Rc::default(),
            functions: Rc::new(function::Functions::until(deadline)),
        }
    }

    /// A path from build code, absolute (relative paths are from the app, as `process.cwd()`).
    fn path(app: &Path, path: &str) -> PathBuf {
        normalize(&app.join(path))
    }

    /// The stylesheets that Tailwind's compile of `css` loads, with `base` (a path from build code) as its
    /// base directory, as the Tailwind version `version`: the paths of the files that it read.
    fn dependencies(
        app: &Path,
        overlay: &BTreeMap<PathBuf, String>,
        css: &str,
        base: &str,
        version: tailwind::Version,
    ) -> Result<Vec<String>, String> {
        let base = Self::path(app, base);
        // The base is a path from the script, so it gets the rule of `__readFile` before anything is opened.
        check_build_read(app, &base)
            .map_err(|refusal| format!("uniwind's build code gave a base directory that the build does not grant: {refusal}"))?;
        // Only the names of the files that Tailwind reads are used here, so no `url()` needs a mark.
        let stylesheets = tailwind::Stylesheets::new(app, overlay, None, version);
        stylesheets.compile(css, &base)?;
        Ok(stylesheets.files().iter().map(|f| f.display().to_string()).collect())
    }

    fn install(&self, ctx: &rquickjs::Ctx<'_>) -> rquickjs::Result<()> {
        let globals = ctx.globals();
        let process = rquickjs::Object::new(ctx.clone())?;
        let cwd = self.app.display().to_string();
        process.set("cwd", Function::new(ctx.clone(), move || cwd.clone())?)?;
        process.set("env", rquickjs::Object::new(ctx.clone())?)?;
        process.set("pid", 1)?;
        globals.set("process", process)?;

        let (app, written, refused) = (self.app.clone(), self.written.clone(), self.refused.clone());
        globals.set(
            "__readFile",
            Function::new(ctx.clone(), move |path: String| -> Option<String> {
                let path = Self::path(&app, &path);
                if let Some(text) = written.borrow().get(&path) {
                    return Some(text.clone());
                }
                match check_build_read(&app, &path) {
                    Ok(canonical) => std::fs::read_to_string(canonical).ok(),
                    Err(refusal) => {
                        // A missing file is no refusal: uniwind asks whether its artifact exists.
                        if refusal.reason != "does not exist" {
                            push_refusal(&mut refused.borrow_mut(), refusal);
                        }
                        None
                    }
                }
            })?,
        )?;
        let (app, written, failure) = (self.app.clone(), self.written.clone(), self.failure.clone());
        globals.set(
            "__writeFile",
            Function::new(ctx.clone(), move |path: String, text: String| {
                let mut files = written.borrow_mut();
                let total: usize = files.values().map(String::len).sum::<usize>() + text.len();
                if total > MAX_WRITTEN_BYTES {
                    failure.borrow_mut().get_or_insert_with(|| "build code wrote more than 16 MiB to memory".into());
                    return;
                }
                files.insert(Self::path(&app, &path), text);
            })?,
        )?;
        let (app, written) = (self.app.clone(), self.written.clone());
        globals.set(
            "__renameFile",
            Function::new(ctx.clone(), move |from: String, to: String| {
                let mut files = written.borrow_mut();
                if let Some(text) = files.remove(&Self::path(&app, &from)) {
                    files.insert(Self::path(&app, &to), text);
                }
            })?,
        )?;
        let (app, written) = (self.app.clone(), self.written.clone());
        globals.set(
            "__removeFile",
            Function::new(ctx.clone(), move |path: String| {
                written.borrow_mut().remove(&Self::path(&app, &path));
            })?,
        )?;
        let (form, failure) = (self.css_ast, self.failure.clone());
        globals.set("__parseCss", Function::new(ctx.clone(), move |code: String| parse_css(form, &code, &failure))?)?;
        let (app, written, failure, version) = (self.app.clone(), self.written.clone(), self.failure.clone(), self.tailwind);
        globals.set(
            "__tailwindDependencies",
            Function::new(ctx.clone(), move |css: String, base: String| -> String {
                let overlay = written.borrow().clone();
                match Self::dependencies(&app, &overlay, &css, &base, version) {
                    Ok(files) => serde_json::to_string(&files).unwrap_or_else(|_| "[]".into()),
                    Err(message) => {
                        failure.borrow_mut().get_or_insert(message);
                        "[]".into()
                    }
                }
            })?,
        )?;
        let log = self.log.clone();
        globals.set(
            "__log",
            Function::new(ctx.clone(), move |text: String| {
                push_bounded(&mut log.borrow_mut(), strip_ansi(&text), MAX_LOG_LINES, MAX_LOG_BYTES);
            })?,
        )?;
        let (functions, failure) = (self.functions.clone(), self.failure.clone());
        globals.set(
            "__function",
            Function::new(ctx.clone(), move |body: String, run: bool| -> String {
                functions.call(&body, run).unwrap_or_else(|message| {
                    failure.borrow_mut().get_or_insert(message);
                    r#"{"error":"the build stopped this Function"}"#.into()
                })
            })?,
        )?;
        ctx.eval::<(), _>(PRELUDE)?;
        ctx.eval::<(), _>(function::PRELUDE)
    }

    /// A refused read or a failed host function, as a build error.
    fn check(&self) -> Result<(), BuildError> {
        if let Some(refusal) = self.refused.borrow().first() {
            return Err(BuildError::Uniwind {
                reason: format!("uniwind's build code read a file that the build does not grant: {refusal}"),
            });
        }
        if let Some(failure) = self.failure.borrow().as_ref() {
            return Err(BuildError::Uniwind { reason: failure.clone() });
        }
        Ok(())
    }
}

/// `text` without ANSI colour codes (uniwind's logger colours its lines).
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The Lightning CSS AST of `code` as JSON in the run's `form`, or `{"error": ...}`. A node that the npm form does
/// not know is also the run's failure, so that the build fails even when the script catches the error.
fn parse_css(form: CssAstForm, code: &str, failure: &RefCell<Option<String>>) -> String {
    let error = |message: String| serde_json::json!({ "error": message }).to_string();
    match form {
        CssAstForm::Crate => match StyleSheet::parse(code, ParserOptions { filename: "uniwind.css".into(), ..ParserOptions::default() }) {
            Ok(stylesheet) => serde_json::to_string(&stylesheet).unwrap_or_else(|e| error(e.to_string())),
            Err(e) => error(e.to_string()),
        },
        CssAstForm::Npm => match npm_form::npm_form(code) {
            Ok(json) => json,
            Err(e @ NpmFormError::Parse(_)) => error(e.to_string()),
            Err(e @ (NpmFormError::Unknown(_) | NpmFormError::Unsupported(_))) => {
                failure.borrow_mut().get_or_insert_with(|| e.to_string());
                error(e.to_string())
            }
        },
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

/// The parsed rule at `path` (indexes through nested rule lists).
fn at_path<'i>(rules: &CssRuleList<'i>, path: &[serde_json::Value]) -> Result<CssRule<'i>, String> {
    let index = |step: &serde_json::Value| step.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or("a $keep path step is no index");
    let (first, rest) = path.split_first().ok_or("an empty $keep path")?;
    let mut rule = rules.0.get(index(first)?).ok_or("a $keep path out of range")?.clone();
    for step in rest {
        let children = children_mut(&mut rule).ok_or("a $keep path through a rule without children")?;
        rule = children.0.get(index(step)?).ok_or("a $keep path out of range")?.clone();
    }
    Ok(rule)
}

/// The rule list that the visitor gave: a `$keep` entry is the parsed rule at that path (with its
/// children rebuilt), any other entry a rule that a visitor returned, deserialized.
fn rebuild<'i>(entries: Vec<serde_json::Value>, parsed: &CssRuleList<'i>) -> Result<CssRuleList<'i>, String> {
    let mut rules = Vec::with_capacity(entries.len());
    for mut entry in entries {
        match entry.get("$keep").and_then(serde_json::Value::as_array).cloned() {
            Some(path) => {
                let mut rule = at_path(parsed, &path)?;
                if let Some(children) = entry.get_mut("rules").map(serde_json::Value::take) {
                    let children: Vec<serde_json::Value> = ferrobase_json::from_value(children).map_err(|e| e.to_string())?;
                    let rebuilt = rebuild(children, parsed)?;
                    *children_mut(&mut rule).ok_or("children for a rule without children")? = rebuilt;
                }
                rules.push(rule);
            }
            None => {
                let label = npm_form::rule_label(&entry);
                let rule = serde::Deserialize::deserialize(VisitedJson(entry)).map_err(|e| {
                    // Lightning CSS's own deserializer refuses the rule; its npm package does the same in Vite.
                    let rule = label.map_or_default(|label| format!(" (the rule {label})"));
                    format!(
                        "a rule from uniwind's visitor{rule}: {e}; Vite with uniwind fails on the same CSS (Lightning CSS cannot \
                         read the rule back), so change or remove the class"
                    )
                })?;
                rules.push(rule);
            }
        }
    }
    Ok(CssRuleList(rules))
}

const fn version(major: u32, minor: u32) -> Option<u32> {
    Some((major << 16) | (minor << 8))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_names_are_plain_identifiers() {
        assert!(valid_theme("ocean"));
        assert!(valid_theme("high-contrast_2"));
        assert!(!valid_theme("2x"));
        assert!(!valid_theme("a'b"));
        assert!(!valid_theme(""));
        assert!(!valid_theme("a b"));
    }

    const WEB: tailwind::Version = tailwind::WEB_VERSION;

    /// A stand-in uniwind package (canonical) in `<tmp>/node_modules/uniwind`, whose `@tailwindcss/node` (in
    /// `place`: `own` or `sibling`) depends on `tailwindcss` `dependency`; no `@tailwindcss/node` for `None`.
    fn uniwind_with_tailwind_node(place: &str, dependency: Option<&str>) -> (tempfile::TempDir, Uniwind) {
        let dir = ferrobase_testlog::private_tempdir();
        let modules = dir.path().canonicalize().unwrap().join("node_modules");
        let package = modules.join("uniwind");
        std::fs::create_dir_all(&package).unwrap();
        if let Some(dependency) = dependency {
            let node = if place == "own" { package.join("node_modules/@tailwindcss/node") } else { modules.join("@tailwindcss/node") };
            std::fs::create_dir_all(&node).unwrap();
            let manifest = format!("{{\"name\": \"@tailwindcss/node\", \"dependencies\": {{\"tailwindcss\": \"{dependency}\"}}}}");
            std::fs::write(node.join("package.json"), manifest).unwrap();
        }
        (dir, Uniwind { package, extra_themes: Vec::new() })
    }

    #[test]
    fn the_native_tailwind_version_is_the_exact_dependency_of_uniwinds_own_tailwind_node() {
        for place in ["own", "sibling"] {
            let (_dir, uniwind) = uniwind_with_tailwind_node(place, Some("4.3.3"));
            assert_eq!(uniwind.tailwind_version_for_native().unwrap(), tailwind::Version(4, 3, 3), "{place}");
            let settings = uniwind.native_tailwind_settings().unwrap();
            assert_eq!(settings, TailwindSettings { version: tailwind::Version(4, 3, 3), sources: ScanSources::EntryDirectory });
        }
        // A range, a version that the compiler cannot compile as, and no version are each refused. The cause is
        // uniwind's own dependency, so the error names it and gives no advice to install a tailwindcss in the app.
        for dependency in ["^4.3.3", "4.3.x", "5.0.0", "3.4.1", ""] {
            let (_dir, uniwind) = uniwind_with_tailwind_node("own", Some(dependency));
            let error = uniwind.tailwind_version_for_native().unwrap_err();
            assert!(matches!(&error, BuildError::Uniwind { .. }), "{dependency}: {error:?}");
            let text = error.to_string();
            for part in ["uniwind's own @tailwindcss/node", "tailwindcss", &format!("{dependency:?}"), "4.0.0 to 4.3.5", "uniwind 1.14.0"] {
                assert!(text.contains(part), "{dependency}: {part:?} is not in: {text}");
            }
            assert!(!text.contains("install"), "{dependency}: {text}");
        }
        let (_dir, uniwind) = uniwind_with_tailwind_node("own", None);
        let error = uniwind.tailwind_version_for_native().unwrap_err();
        assert!(matches!(&error, BuildError::PackageMissing { package } if package == "@tailwindcss/node"), "{error}");
    }

    /// The uniwind fixture (canonical) and its uniwind setup.
    fn fixture() -> (PathBuf, Uniwind) {
        let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind");
        assert!(app.join("node_modules/uniwind").is_dir(), "run `pnpm install --frozen-lockfile` in {}", app.display());
        let app = app.canonicalize().unwrap();
        let uniwind = Uniwind::detect(&app).unwrap().expect("the fixture lists uniwind");
        (app, uniwind)
    }

    #[tokio::test]
    async fn the_artifact_step_takes_the_config_of_the_vite_plugin_or_of_the_metro_transformer_for_a_platform() {
        let (app, uniwind) = fixture();
        let entry = app.join("global.css");
        for platform in [None, Some(Platform::Ios), Some(Platform::Android)] {
            let run = UniwindRun::start(&uniwind, &app, WEB_ENTRY, TailwindSettings::web(), CssAstForm::Crate).await.unwrap();
            run.artifact(&entry, platform).unwrap_or_else(|e| panic!("{platform:?}: {e}"));
            assert!(run.tailwind(&entry, None).unwrap().contains(".ocean"), "{platform:?}");
        }
        // An entry script whose config ignores the platform is caught.
        let ignores = "globalThis.__uniwindArtifact = async () => 'web'\n";
        let run = UniwindRun::start(&uniwind, &app, ignores, TailwindSettings::web(), CssAstForm::Crate).await.unwrap();
        run.artifact(&entry, None).unwrap();
        let error = run.artifact(&entry, Some(Platform::Ios)).unwrap_err();
        assert!(matches!(&error, BuildError::Uniwind { reason } if reason.contains("\"web\", not \"ios\"")), "{error}");
    }

    /// An entry script that parses a stylesheet through the `lightningcss` shim, as uniwind's native compiler does,
    /// and gives what the visitor read: the item count of a token list, an f32, an infinite and a NaN number.
    const PROBE: &str = r"
import { transform } from 'lightningcss'
globalThis.__probe = (css) => {
    let sheet
    transform({ filename: 'tailwind.css', code: css, visitor: { StyleSheet: (s) => { sheet = s } } })
    const d = sheet.rules[0].value.declarations.declarations
    return [d[0].value.value[0].value.arguments.length, d[1].value.value[0].value.value, d[2].value.topLeft[0].value.value, d[3].value.h]
        .map(String)
        .join(' ')
}
";
    const PROBE_CSS: &str = ".a { --x: calc(1 / 0.75); --t: -0.025em; border-radius: calc(infinity * 1px); color: oklch(50% 0.1 none) }";

    #[tokio::test]
    async fn the_css_ast_form_of_a_run_is_the_crates_or_the_npm_packages() {
        let (app, uniwind) = fixture();
        let probe = |form| {
            let (app, uniwind) = (app.clone(), uniwind.clone());
            async move {
                let run = UniwindRun::start(&uniwind, &app, PROBE, TailwindSettings::web(), form).await.unwrap();
                run.call("probe", "__probe", PROBE_CSS.into()).unwrap()
            }
        };
        // The web run keeps the crate's form (its output was checked in that form).
        assert_eq!(probe(CssAstForm::Crate).await, "5 -0.025 null null");
        // uniwind's npm package: no white space around `/`, the f32 as a double, Infinity and NaN.
        assert_eq!(probe(CssAstForm::Npm).await, "3 -0.02500000037252903 Infinity NaN");
        // A stylesheet that the npm package rejects fails the script with Lightning CSS's message.
        let run = UniwindRun::start(&uniwind, &app, PROBE, TailwindSettings::web(), CssAstForm::Npm).await.unwrap();
        let error = run.call("probe", "__probe", ".a { color: red }\n@import 'b.css';".into()).unwrap_err();
        assert!(matches!(&error, BuildError::BuildScript { step: "probe", source } if source.to_string().contains("@import")), "{error:?}");
    }

    #[tokio::test]
    async fn a_refused_host_call_is_the_error_even_when_the_script_then_throws_another() {
        let (app, uniwind) = fixture();
        let script =
            "globalThis.__refused = () => {\n    try { __readFile('/etc/hosts') } catch {}\n    throw new Error('another error')\n}\n";
        let run = UniwindRun::start(&uniwind, &app, script, TailwindSettings::web(), CssAstForm::Crate).await.unwrap();
        let error = run.call("refused", "__refused", String::new()).unwrap_err();
        assert!(matches!(&error, BuildError::Uniwind { reason } if reason.contains("does not grant")), "{error:?}");
    }

    /// A body of the build code's `Function` runs in the second sandbox: it sees no host function of the run, and what
    /// it changes in the base objects stays there. Bodies share that sandbox (as in Metro, where they share one realm
    /// with uniwind): a later body sees the change, the build code does not.
    const ISOLATION: &str = r#"
globalThis.__isolation = () => {
    const first = new Function(
        "Object.prototype.leaked = 1; Array.prototype.leaked = 2; return typeof __readFile + typeof __function + typeof __log + typeof __parseCss + typeof process"
    )()
    const next = new Function("return [({}).leaked, [].leaked]")()
    return JSON.stringify({ first, here: [({}).leaked ?? null, [].leaked ?? null], next })
}
"#;

    #[tokio::test]
    async fn a_body_of_the_build_codes_function_cannot_reach_the_run() {
        let (app, uniwind) = fixture();
        let run = UniwindRun::start(&uniwind, &app, ISOLATION, TailwindSettings::web(), CssAstForm::Npm).await.unwrap();
        let result: serde_json::Value = serde_json::from_str(&run.call("isolation", "__isolation", String::new()).unwrap()).unwrap();
        assert_eq!(
            result,
            serde_json::json!({ "first": "undefinedundefinedundefinedundefinedundefined", "here": [null, null], "next": [1, 2] })
        );
    }

    /// An app in `<tmp>/app` (canonical) with a hidden `.env` and a stylesheet; a file beside the app.
    fn app_with_secrets() -> (tempfile::TempDir, PathBuf) {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap().join("app");
        std::fs::create_dir_all(app.join("styles")).unwrap();
        std::fs::write(app.join(".env"), "TOKEN=abc").unwrap();
        std::fs::write(app.join("styles/ok.css"), ".ok { color: red }").unwrap();
        std::fs::write(app.parent().unwrap().join("outside.css"), ".outside { color: red }").unwrap();
        (dir, app)
    }

    #[test]
    fn the_tailwind_dependencies_host_function_refuses_a_base_outside_the_app() {
        let (_dir, app) = app_with_secrets();
        let none = BTreeMap::new();
        for base in ["..", "../..", "/", "/etc"] {
            let error = Host::dependencies(&app, &none, "@import './outside.css';", base, WEB).unwrap_err();
            assert!(error.contains("outside the app"), "{base}: {error}");
        }
        // A base inside the app works, and so does an import beside it.
        let files = Host::dependencies(&app, &none, "@import './ok.css';", "styles", WEB).unwrap();
        assert_eq!(files.len(), 1, "{files:?}");
    }

    #[test]
    fn the_tailwind_dependencies_host_function_refuses_a_hidden_file_of_the_app() {
        let (_dir, app) = app_with_secrets();
        let none = BTreeMap::new();
        for import in ["./.env", "./.env.css", "../.env", "/.env"] {
            let error = Host::dependencies(&app, &none, &format!("@import '{import}';"), "styles", WEB).unwrap_err();
            assert!(error.contains(".env"), "{import}: {error}");
        }
        let error = Host::dependencies(&app, &none, "@import './.env';", ".", WEB).unwrap_err();
        assert!(error.contains(".env") && error.contains("hidden"), "{error}");
    }

    #[test]
    fn console_lines_are_bounded_and_one_note_says_so() {
        let mut lines = Vec::new();
        for i in 0..10 {
            push_bounded(&mut lines, format!("line {i}"), 3, 1000);
        }
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(&lines[..3], ["line 0", "line 1", "line 2"]);
        assert_eq!(lines[3], LOG_LIMIT_NOTE);
        // The byte limit counts too.
        let mut lines = Vec::new();
        for _ in 0..10 {
            push_bounded(&mut lines, "x".repeat(40), 100, 100);
        }
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[2], LOG_LIMIT_NOTE);
    }

    #[test]
    fn refused_reads_are_bounded() {
        let mut refused = Vec::new();
        for i in 0..(MAX_REFUSED + 10) {
            push_refusal(&mut refused, Refusal { path: format!("f{i}"), reason: "x".into() });
        }
        assert_eq!(refused.len(), MAX_REFUSED);
        assert_eq!(refused[0].path, "f0");
    }

    #[test]
    fn ansi_codes_are_removed() {
        assert_eq!(strip_ansi("\u{1b}[91mUniwind Error - x\u{1b}[0m"), "Uniwind Error - x");
    }
}
