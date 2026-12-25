//! Tailwind CSS v4 in the web build, with no JavaScript: the compile step is the `tailwind` crate (a
//! Rust port of Tailwind's compiler), the class scan the `tailwind-scanner` crate (a port of
//! `@tailwindcss/oxide`), and `optimize` the Lightning CSS crate with the options of `@tailwindcss/node`.
//! `tests/tailwind.rs` compares the result with the CSS of uniwind's own Vite build, byte for byte.
//!
//! A CSS file that the app imports and that holds `@import "tailwindcss"` is a Tailwind entry: this
//! module compiles it with the class names found in the app's sources, and the CSS step
//! (`crate::css`) puts the result at the place of that file in the one stylesheet.
//!
//! The sources of the class scan ([`ScanSources`]): on the web, `app/`, `lib/` and `packages/` of the app
//! (those that exist), and each directory or file that an `@source` of the entry names. `node_modules` is
//! scanned only where an `@source` names it. `@import "tailwindcss" source(none)` drops the three default
//! directories; `source("<dir>")` puts that directory in their place. On native, the rule of uniwind's
//! Metro transformer: the entry's directory and the entry's `@source` rules. Every source must be inside
//! the app directory. The candidates are sorted, so the order of the file system does not reach the output.
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// A Tailwind CSS version that the compiler can compile as.
pub(crate) use ::tailwind::Version;
use lightningcss::{
    printer::PrinterOptions,
    stylesheet::{MinifyOptions, ParserFlags, ParserOptions, StyleSheet},
    targets::{Browsers, Features, Targets},
};
use oxc_resolver::{ResolveOptions, Resolver};

use crate::{
    error::{BuildError, io},
    sources::{check_not_hidden, check_read, display, normalize},
};

/// The Tailwind CSS version that this build was checked against (`tests/tailwind.rs`). An app with
/// another installed version is refused: the compile step follows this version's rules.
pub(crate) const TAILWIND_VERSION: &str = "4.3.5";

/// [`TAILWIND_VERSION`] as the compiler's version.
pub(crate) const WEB_VERSION: tailwind::Version = tailwind::Version(4, 3, 5);

/// Which files the class scan of a Tailwind entry reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanSources {
    /// The web rule: `app/`, `lib/` and `packages/` (or the entry's `source(...)`), and the entry's `@source` rules.
    Web,
    /// uniwind's native rule (`compileTailwind.ts`): the entry's `@source` rules and the entry's directory, `**/*`.
    /// The entry's `source(...)` option is not read.
    EntryDirectory,
}

/// How a Tailwind entry is compiled: as which Tailwind version, and with which scan sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TailwindSettings {
    /// The Tailwind version that the compiler follows.
    pub(crate) version: tailwind::Version,
    /// The files of the class scan.
    pub(crate) sources: ScanSources,
}

impl TailwindSettings {
    /// The settings of the web build: the app's Tailwind version ([`TAILWIND_VERSION`]) and the web scan.
    pub(crate) const fn web() -> Self {
        Self { version: WEB_VERSION, sources: ScanSources::Web }
    }
}

/// The directories of the app that the class scan reads when the entry does not say otherwise.
pub(crate) const DEFAULT_SOURCES: &[&str] = &["app", "lib", "packages"];

/// The version of the package `name` in the app's `node_modules`, and the package directory
/// (canonical); an error that names both versions when it is not `supported`.
pub(crate) fn check_version(app: &Path, name: &str, supported: &str) -> Result<PathBuf, BuildError> {
    let dir = app.join("node_modules").join(name);
    let manifest = dir.join("package.json");
    let text = std::fs::read_to_string(&manifest).map_err(|_| BuildError::PackageMissing { package: name.to_string() })?;
    let installed = ferrobase_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|json| json.get("version").and_then(serde_json::Value::as_str).map(String::from))
        .unwrap_or_default();
    if installed != supported {
        return Err(BuildError::UnsupportedVersion { package: name.to_string(), installed, supported: supported.to_string() });
    }
    dir.canonicalize().map_err(io("read", &dir))
}

/// The text of `css` without its comments, so that a commented-out `@import` does not count.
fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Whether `css` has `@import "<package>"` (or with `'`, or with options after the name).
pub(crate) fn imports_package(css: &str, package: &str) -> bool {
    let text = without_comments(css);
    text.match_indices("@import").any(|(at, _)| {
        let rest = text[at + "@import".len()..].trim_start();
        [format!("\"{package}\""), format!("'{package}'")].iter().any(|quoted| rest.starts_with(quoted.as_str()))
    })
}

/// Reads the stylesheets of `@import` for the compiler: in-memory files first (uniwind's artifact),
/// then the disk with the read rule of `crate::sources`. Records each file that it read.
pub(crate) struct Stylesheets<'a> {
    app: &'a Path,
    overlay: &'a BTreeMap<PathBuf, String>,
    /// The web build's marks for the `url()`s of imported files; with none, a `url()` stays as written.
    marks: Option<&'a crate::css::UrlMarks>,
    version: tailwind::Version,
    resolver: Resolver,
    /// The files read, in order, and the first refusal or failure.
    read: RefCell<Vec<PathBuf>>,
    failure: RefCell<Option<String>>,
    /// Each file read from disk, by its canonical path and by its resolved path, with its canonical path and its bytes
    /// as the compile read them (the digest of dev mode).
    bytes: RefCell<crate::css::Inputs>,
}

impl<'a> Stylesheets<'a> {
    /// A reader for the app, with `overlay` (canonical path → text) before the disk, for a compile as `version`. With
    /// `marks`, each relative `url()` of a file read from disk gets a mark of the web build's CSS step
    /// (`crate::css::rebase_urls`); without, it stays as written, as `@tailwindcss/node`'s `compile` without
    /// `shouldRewriteUrls` (uniwind's native path) leaves it.
    pub(crate) fn new(
        app: &'a Path,
        overlay: &'a BTreeMap<PathBuf, String>,
        marks: Option<&'a crate::css::UrlMarks>,
        version: tailwind::Version,
    ) -> Self {
        // `@tailwindcss/node` resolves a stylesheet with the `style` condition and field, and `.css`.
        let resolver = Resolver::new(ResolveOptions {
            extensions: vec![".css".into()],
            condition_names: vec!["style".into()],
            main_fields: vec!["style".into()],
            ..ResolveOptions::default()
        });
        Self {
            app,
            overlay,
            marks,
            version,
            resolver,
            read: RefCell::new(Vec::new()),
            failure: RefCell::new(None),
            bytes: RefCell::default(),
        }
    }

    /// The files read so far.
    pub(crate) fn files(&self) -> Vec<PathBuf> {
        self.read.borrow().clone()
    }

    /// Each file read from disk so far, by its canonical path and by its resolved path.
    pub(crate) fn inputs(&self) -> crate::css::Inputs {
        self.bytes.borrow().clone()
    }

    fn resolve(&self, id: &str, base: &Path) -> Result<PathBuf, String> {
        if id.starts_with('.') || id.starts_with('/') {
            let file = normalize(&base.join(id));
            let with_css = if file.extension().is_none() { file.with_extension("css") } else { file.clone() };
            return Ok(if file.is_file() || self.overlay.contains_key(&file) { file } else { with_css });
        }
        self.resolver.resolve(base, id).map(|r| r.full_path()).map_err(|e| format!("cannot resolve the @import \"{id}\": {e}"))
    }

    fn load(&self, id: &str, base: &str) -> Result<tailwind::Stylesheet, String> {
        let path = self.resolve(id, Path::new(base))?;
        // The file that was read: its directory is the base of its own imports (for a link, its target's, as in the
        // CSS step, `crate::css`).
        let (content, real) = match self.overlay.get(&path) {
            Some(text) => (text.clone(), path.clone()),
            None => {
                // The read rule of `crate::sources`, with the stylesheet in `base` as the importer: an app
                // file reads app files and packages by name, a package file its own package.
                let importer = Path::new(base).join("_");
                let canonical = check_read(self.app, &importer, id, &path).map_err(|refusal| format!("the @import \"{id}\": {refusal}"))?;
                check_not_hidden(self.app, &canonical).map_err(|refusal| format!("the @import \"{id}\": {refusal}"))?;
                let text =
                    std::fs::read_to_string(&canonical).map_err(|e| format!("cannot read {}: {e}", display(self.app, &canonical)))?;
                // By the resolved path too (a link of the app is not followed there): a link with another target is a
                // change for the digest of dev mode.
                let mut bytes = self.bytes.borrow_mut();
                bytes.entry(canonical.clone()).or_insert_with(|| (canonical.clone(), text.as_bytes().to_vec()));
                bytes.entry(path.clone()).or_insert_with(|| (canonical.clone(), text.as_bytes().to_vec()));
                drop(bytes);
                crate::css::check_no_marks(&text).map_err(|reason| format!("{}: {reason}", display(self.app, &canonical)))?;
                // The compiled entry holds this text: for the web's CSS step its relative `url()`s keep the file that
                // they belong to.
                let content = match self.marks {
                    Some(marks) => crate::css::rebase_urls(&text, marks, &canonical),
                    None => text,
                };
                (content, canonical)
            }
        };
        self.read.borrow_mut().push(path.clone());
        let dir = real.parent().unwrap_or(self.app).display().to_string();
        Ok(tailwind::Stylesheet { path: path.display().to_string(), base: dir, content })
    }

    /// Compiles `css` (the text of a file in `base`).
    pub(crate) fn compile(&self, css: &str, base: &Path) -> Result<tailwind::Compiler, String> {
        let loader = |id: &str, from: &str| {
            self.load(id, from).map_err(|message| {
                self.failure.borrow_mut().get_or_insert_with(|| message.clone());
                tailwind::Error::new(message)
            })
        };
        let options = tailwind::CompileOptions {
            base: base.display().to_string(),
            load_stylesheet: Some(&loader),
            version: Some(self.version),
            ..tailwind::CompileOptions::default()
        };
        let result = tailwind::compile(css, options);
        if let Some(failure) = self.failure.borrow_mut().take() {
            return Err(failure);
        }
        result.map_err(|e| e.message)
    }
}

/// The scan sources of the compiled entry `entry` by `rule`: the default directories (or the entry's `source(...)`) and
/// its `@source` rules, or its `@source` rules and its directory. Each must be inside the app.
fn scan_sources(
    app: &Path,
    entry: &Path,
    compiler: &tailwind::Compiler,
    rule: ScanSources,
    file: &str,
) -> Result<Vec<tailwindcss_oxide::PublicSourceEntry>, BuildError> {
    let mut entries = Vec::new();
    let mut add = |base: String, pattern: String, negated: bool| -> Result<(), BuildError> {
        // The part of the pattern before its first glob character, as a path from the base.
        let fixed: String = pattern.split(['*', '{', '[', '?']).next().unwrap_or_default().to_string();
        let target = normalize(&Path::new(&base).join(&fixed));
        let existing = target.ancestors().find(|p| p.exists()).map_or_else(|| target.clone(), Path::to_path_buf);
        let inside = existing.canonicalize().is_ok_and(|c| c.starts_with(app));
        if !inside {
            return Err(BuildError::Tailwind {
                file: file.to_string(),
                reason: format!("the source {} is outside the app directory; the class scan reads only the app", display(app, &target)),
            });
        }
        entries.push(tailwindcss_oxide::PublicSourceEntry { base, pattern, negated });
        Ok(())
    };
    match rule {
        ScanSources::Web => {
            match &compiler.root {
                tailwind::Root::Default => {
                    for dir in DEFAULT_SOURCES {
                        let path = app.join(dir);
                        if path.is_dir() {
                            add(path.display().to_string(), "**/*".into(), false)?;
                        }
                    }
                }
                tailwind::Root::None => {}
                tailwind::Root::Pattern { base, pattern } => add(base.clone(), pattern.clone(), false)?,
            }
            for source in &compiler.sources {
                add(source.base.clone(), source.pattern.clone(), source.negated)?;
            }
        }
        ScanSources::EntryDirectory => {
            // uniwind's order: the `@source` rules, then the entry's directory.
            for source in &compiler.sources {
                add(source.base.clone(), source.pattern.clone(), source.negated)?;
            }
            add(entry.parent().unwrap_or(app).display().to_string(), "**/*".into(), false)?;
        }
    }
    // The output of an earlier build in the app is no source: its bundle would add class names, and the next
    // build would differ from a build of a clean copy. A cache directory is none either: an entry holds the code of
    // an older text of a file, so a class that the app no longer uses would come back.
    for output in build_outputs(app).map_err(|error| BuildError::Tailwind { file: file.to_string(), reason: error })? {
        add(output.display().to_string(), "**/*".into(), true)?;
    }
    Ok(entries)
}

/// The directories in the app that the class scan must not read: each [`crate::walk::FERROBASE_DIR`], and each
/// directory that holds a Ferrobase build at its top (`native.json` or `build.json`) or that is a tagged cache
/// directory (`CACHEDIR.TAG`). The search does not go into such a directory or into one of
/// [`crate::walk::NEVER_WALKED`] (the scanner skips `node_modules` and `.git` itself, and an `@source` can name a
/// package in `node_modules`), and follows no link. A file or directory that goes during the search (another start
/// removes an old seed snapshot) is skipped; each other error of the search is an error.
fn build_outputs(app: &Path) -> Result<Vec<PathBuf>, String> {
    walk_outputs(app, |_| {})
}

/// [`build_outputs`], with `entered` called for each directory that the walk goes into, before the walk reads it.
fn walk_outputs(app: &Path, mut entered: impl FnMut(&Path)) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let mut walker = walkdir::WalkDir::new(app).follow_links(false).sort_by_file_name().into_iter();
    while let Some(entry) = walker.next() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if crate::walk::went_during_walk(&error) => continue,
            Err(error) => return Err(format!("cannot read the app directory for the class scan: {error}")),
        };
        if !entry.file_type().is_dir() {
            continue;
        }
        let path = entry.path();
        if entry.depth() > 0 && crate::walk::is_never_walked(entry.file_name()) {
            if entry.file_name() == crate::walk::FERROBASE_DIR {
                found.push(path.to_path_buf());
            }
            walker.skip_current_dir();
            continue;
        }
        if entry.depth() > 0
            && (["native.json", "build.json"].iter().any(|manifest| path.join(manifest).is_file())
                || crate::react_compiler::cache::is_tagged(path))
        {
            found.push(path.to_path_buf());
            walker.skip_current_dir();
            continue;
        }
        entered(path);
    }
    Ok(found)
}

/// Whether the class scanner writes debug logs for this `DEBUG` value: the rule of `tailwind-scanner`
/// (`SHOULD_TRACE`), which then creates `./.tailwindcss/logs` in the current directory.
fn scanner_writes_logs(debug: Option<&str>) -> bool {
    debug.is_some_and(|value| value == "*" || (value.contains("tailwindcss:oxide") && !value.contains("-tailwindcss:oxide")))
}

/// The scanner has no option to turn its logging off, and the build must not write outside its output,
/// so a `DEBUG` that turns the logs on is an error.
fn check_scanner_environment(debug: Option<&str>, file: &str) -> Result<(), BuildError> {
    if scanner_writes_logs(debug) {
        return Err(BuildError::Tailwind {
            file: file.to_string(),
            reason: "the environment variable DEBUG makes the class scanner write log files into the current directory; unset DEBUG for the build"
                .into(),
        });
    }
    Ok(())
}

/// The CSS of the Tailwind entry `entry` (a canonical file of the app) for the class names of the app's
/// sources, before `optimize`: what `@tailwindcss/node`'s compile and `build` give, as the Tailwind version and
/// with the scan sources of `settings`. `overlay` holds files that exist only in memory (uniwind's artifact); a
/// stylesheet that it does not hold is read from disk under the read rule. `marks`: see [`Stylesheets::new`].
///
/// # Errors
///
/// `BuildError::Tailwind` for a CSS error, an `@import` that does not resolve or is outside what the
/// build reads, a plugin or `@config` (not supported), and a source outside the app.
pub(crate) fn compile_entry(
    app: &Path,
    entry: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    marks: Option<&crate::css::UrlMarks>,
    settings: &TailwindSettings,
) -> Result<String, BuildError> {
    Ok(scan_entry(app, entry, overlay, marks, settings)?.build())
}

/// The class candidates of a Tailwind entry (sorted, each once), the files that its compile read, and the
/// directories of its class scan: the part of [`compile_entry`] before Tailwind makes the CSS. Dev mode compares the
/// candidates and the files with those of its last stylesheet, and builds only when they differ.
pub(crate) struct EntryScan {
    /// The class candidates of the scan, sorted, each once.
    pub(crate) candidates: Vec<String>,
    /// The base directories of the scan sources that are not negated, sorted, each once.
    pub(crate) scan_dirs: Vec<PathBuf>,
    /// Each file that the compile read from disk (the entry too), by its canonical path and by its resolved path, with
    /// its canonical path and its bytes as it read them.
    pub(crate) inputs: crate::css::Inputs,
    /// The scan sources of the class scan, for [`candidates_of`] at a later time.
    pub(crate) sources: Vec<tailwindcss_oxide::PublicSourceEntry>,
    compiler: tailwind::Compiler,
}

/// The class candidates of a scan of `sources` now, sorted, each once: as the scan of [`scan_entry`] gives them.
pub(crate) fn candidates_of(sources: &[tailwindcss_oxide::PublicSourceEntry]) -> Vec<String> {
    let mut candidates = tailwindcss_oxide::Scanner::new(sources.to_vec()).scan();
    candidates.sort();
    candidates.dedup();
    candidates
}

impl EntryScan {
    /// The CSS of the entry for its candidates, as [`compile_entry`] gives it.
    pub(crate) fn build(mut self) -> String {
        self.compiler.build(&self.candidates)
    }
}

/// The scan of the Tailwind entry `entry`; see [`compile_entry`].
///
/// # Errors
///
/// As [`compile_entry`].
pub(crate) fn scan_entry(
    app: &Path,
    entry: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    marks: Option<&crate::css::UrlMarks>,
    settings: &TailwindSettings,
) -> Result<EntryScan, BuildError> {
    let file = display(app, entry);
    let fail = |reason: String| BuildError::Tailwind { file: file.clone(), reason };
    // The target of the entry comes from the file that was read (a link of the entry can change during the scan).
    let (css, canonical) = crate::sources::read_with_target(entry).map_err(io("read", entry))?;
    crate::css::check_no_marks(&css).map_err(fail)?;
    let stylesheets = Stylesheets::new(app, overlay, marks, settings.version);
    // The imports of the entry resolve from the directory of the file that was read (for a link, its target's).
    let compiler = stylesheets.compile(&css, canonical.parent().unwrap_or(app)).map_err(fail)?;
    if compiler.features & tailwind::FEATURES_JS_PLUGIN_COMPAT != 0 {
        return Err(fail("@plugin and @config are not supported in this version: they run JavaScript of a package".into()));
    }
    let sources = scan_sources(app, entry, &compiler, settings.sources, &file)?;
    let mut scan_dirs: Vec<PathBuf> = sources
        .iter()
        .filter(|source| !source.negated)
        .map(|source| {
            let base = Path::new(&source.base);
            base.canonicalize().unwrap_or_else(|_| base.to_path_buf())
        })
        .collect();
    scan_dirs.sort();
    scan_dirs.dedup();
    check_scanner_environment(std::env::var("DEBUG").ok().as_deref(), &file)?;
    let candidates = candidates_of(&sources);
    let mut inputs = stylesheets.inputs();
    inputs.insert(canonical.clone(), (canonical.clone(), css.as_bytes().to_vec()));
    inputs.insert(entry.to_path_buf(), (canonical, css.into_bytes()));
    Ok(EntryScan { candidates, scan_dirs, inputs, sources, compiler })
}

const fn version(major: u32, minor: u32) -> Option<u32> {
    Some((major << 16) | (minor << 8))
}

/// Parse, minify with `targets` and print, as the `transform` of Lightning CSS's npm package does.
pub(crate) fn transform(css: &str, flags: ParserFlags, targets: Targets, minify: bool) -> Result<String, String> {
    let options = ParserOptions { filename: "tailwind.css".into(), flags, error_recovery: true, ..ParserOptions::default() };
    let mut stylesheet = StyleSheet::parse(css, options).map_err(|e| e.to_string())?;
    stylesheet.minify(MinifyOptions { targets, ..MinifyOptions::default() }).map_err(|e| e.to_string())?;
    stylesheet.to_css(PrinterOptions { minify, targets, ..PrinterOptions::default() }).map(|out| out.code).map_err(|e| e.to_string())
}

/// `optimize` of `@tailwindcss/node` 4.3.5: two passes of Lightning CSS with Tailwind's targets and
/// flags, then its fix of `@media not (`.
///
/// # Errors
///
/// Lightning CSS cannot parse or print the CSS (a message for `BuildError::Tailwind`).
pub(crate) fn optimize(css: &str, minify: bool) -> Result<String, String> {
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
    let once = transform(css, flags.clone(), targets, minify)?;
    Ok(transform(&once, flags, targets, minify)?.replace("@media not (", "@media not all and ("))
}

/// The CSS of a Tailwind entry of an app without uniwind: compile, then `optimize`.
///
/// # Errors
///
/// As [`compile_entry`]; a Lightning CSS failure is `BuildError::Tailwind` too.
pub(crate) fn plain_css(app: &Path, entry: &Path, minify: bool, marks: &crate::css::UrlMarks) -> Result<String, BuildError> {
    let compiled = compile_entry(app, entry, &BTreeMap::new(), Some(marks), &TailwindSettings::web())?;
    optimize(&compiled, minify).map_err(|reason| BuildError::Tailwind { file: display(app, entry), reason })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scanners_debug_logs_are_found_by_the_scanners_own_rule() {
        for (value, on) in [
            ("*", true),
            ("tailwindcss:oxide", true),
            ("a,tailwindcss:oxide:x", true),
            ("-tailwindcss:oxide", false),
            ("*,-tailwindcss:oxide", false),
            ("express:*", false),
            ("", false),
        ] {
            // The scanner's `SHOULD_TRACE`: `*`, or a value with the name and without its negation.
            assert_eq!(scanner_writes_logs(Some(value)), on, "{value}");
        }
        assert!(!scanner_writes_logs(None));
        let error = check_scanner_environment(Some("*"), "global.css").unwrap_err();
        assert!(
            matches!(&error, BuildError::Tailwind { file, reason } if file == "global.css" && reason.contains("unset DEBUG")),
            "{error}"
        );
        assert!(check_scanner_environment(Some("x"), "global.css").is_ok());
    }

    /// An app (canonical) with Tailwind linked from the uniwind fixture, the entry `styles/global.css`, and one
    /// class name in each of `styles/`, `app/` and `extra/`.
    fn app_with_entry_in_a_directory(entry: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        let tailwind = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind/node_modules/tailwindcss");
        assert!(tailwind.is_dir(), "run `pnpm install --frozen-lockfile` in tests/fixture-uniwind");
        std::fs::create_dir_all(app.join("node_modules")).unwrap();
        std::os::unix::fs::symlink(tailwind, app.join("node_modules/tailwindcss")).unwrap();
        for (file, text) in [
            ("styles/global.css", entry),
            ("styles/a.tsx", "export const a = 'italic'\n"),
            ("app/b.tsx", "export const b = 'underline'\n"),
            ("extra/c.tsx", "export const c = 'font-bold'\n"),
        ] {
            std::fs::create_dir_all(app.join(file).parent().unwrap()).unwrap();
            std::fs::write(app.join(file), text).unwrap();
        }
        (dir, app)
    }

    fn compiled(app: &Path, sources: ScanSources) -> Result<String, BuildError> {
        let settings = TailwindSettings { version: WEB_VERSION, sources };
        compile_entry(app, &app.join("styles/global.css"), &BTreeMap::new(), Some(&crate::css::UrlMarks::new()?), &settings)
    }

    #[test]
    fn the_web_scan_reads_the_app_directories_and_the_entry_directory_scan_reads_the_entrys_own() {
        let (_dir, app) = app_with_entry_in_a_directory("@import 'tailwindcss';\n");
        let web = compiled(&app, ScanSources::Web).unwrap();
        assert!(web.contains(".underline") && !web.contains(".italic"), "{web}");
        let native = compiled(&app, ScanSources::EntryDirectory).unwrap();
        assert!(native.contains(".italic") && !native.contains(".underline"), "{native}");
    }

    #[test]
    fn the_entry_directory_scan_adds_the_entrys_source_rules_and_ignores_its_source_option() {
        let (_dir, app) = app_with_entry_in_a_directory("@import 'tailwindcss' source(none);\n@source '../extra';\n");
        let native = compiled(&app, ScanSources::EntryDirectory).unwrap();
        assert!(native.contains(".italic") && native.contains(".font-bold") && !native.contains(".underline"), "{native}");
        // An `@source` outside the app is refused here too.
        std::fs::write(app.join("styles/global.css"), "@import 'tailwindcss';\n@source '../../elsewhere';\n").unwrap();
        let error = compiled(&app, ScanSources::EntryDirectory).unwrap_err();
        assert!(matches!(&error, BuildError::Tailwind { reason, .. } if reason.contains("outside the app")), "{error}");
    }

    #[test]
    fn the_entry_directory_scan_of_an_entry_at_the_app_root_skips_node_modules_and_gitignored_files() {
        // uniwind's native scan is `<entry dir>/**/*`: with the entry at the app root that is the whole app, as
        // Tailwind's scanner walks it (no node_modules, nothing that .gitignore names).
        let (_dir, app) = app_with_entry_in_a_directory("@import 'tailwindcss';\n");
        std::fs::rename(app.join("styles/global.css"), app.join("global.css")).unwrap();
        for (file, text) in [
            (".gitignore", "generated/\nsecret.tsx\n"),
            ("generated/d.tsx", "export const d = 'tracking-widest'\n"),
            ("secret.tsx", "export const e = 'line-through'\n"),
            ("node_modules/some-package/index.js", "export const f = 'font-extralight'\n"),
            ("node_modules/some-package/package.json", "{\"name\": \"some-package\"}\n"),
        ] {
            std::fs::create_dir_all(app.join(file).parent().unwrap()).unwrap();
            std::fs::write(app.join(file), text).unwrap();
        }
        let settings = TailwindSettings { version: WEB_VERSION, sources: ScanSources::EntryDirectory };
        let native =
            compile_entry(&app, &app.join("global.css"), &BTreeMap::new(), Some(&crate::css::UrlMarks::new().unwrap()), &settings).unwrap();
        // The scan ran: the app's own files are read, in every directory.
        for class in ["italic", "underline", "font-bold"] {
            assert!(native.contains(&format!(".{class}")), "{class} is missing:\n{native}");
        }
        for class in ["tracking-widest", "line-through", "font-extralight"] {
            assert!(!native.contains(&format!(".{class}")), "{class} was scanned:\n{native}");
        }
    }

    #[test]
    fn without_marks_a_url_of_an_imported_stylesheet_stays_as_written() {
        // uniwind's native compile (`@tailwindcss/node`'s `compile` without `shouldRewriteUrls`) keeps a `url()` of an
        // imported file as written; the web build marks it for its CSS step.
        let (_dir, app) = app_with_entry_in_a_directory("@import './parts.css';\n.x { background: url(./top.png) }\n");
        std::fs::write(app.join("styles/parts.css"), ".a { background: url(./a.png) }\n.b { background: url( 'b c.png' ) }\n").unwrap();
        let settings = TailwindSettings { version: WEB_VERSION, sources: ScanSources::EntryDirectory };
        let entry = app.join("styles/global.css");
        let native = compile_entry(&app, &entry, &BTreeMap::new(), None, &settings).unwrap();
        for written in ["url(./a.png)", "url( 'b c.png' )", "url(./top.png)"] {
            assert!(native.contains(written), "{written} is not in:\n{native}");
        }
        assert!(!native.contains("ferrobase-url"), "{native}");
        let marks = crate::css::UrlMarks::new().unwrap();
        let web = compile_entry(&app, &entry, &BTreeMap::new(), Some(&marks), &settings).unwrap();
        assert!(web.contains("ferrobase-url:") && !web.contains("url(./a.png)"), "{web}");
    }

    #[test]
    fn the_web_version_is_the_checked_tailwind_version() {
        assert_eq!(WEB_VERSION.to_string(), TAILWIND_VERSION);
        assert_eq!(TailwindSettings::web().version, WEB_VERSION);
        assert!(matches!(TailwindSettings::web().sources, ScanSources::Web));
    }

    #[test]
    fn an_import_of_a_package_is_found_with_either_quote_and_not_in_a_comment() {
        assert!(imports_package("@import 'tailwindcss';", "tailwindcss"));
        assert!(imports_package("@import \"tailwindcss\" source(none);", "tailwindcss"));
        assert!(imports_package("a{}\n@import   'uniwind';", "uniwind"));
        assert!(!imports_package("/* @import 'uniwind'; */", "uniwind"));
        assert!(!imports_package("@import 'tailwindcss/theme.css';", "tailwindcss"));
        assert!(!imports_package(".a { color: red }", "tailwindcss"));
    }

    /// A tempdir (0700) with the files `files` (empty text) below it.
    fn tree(files: &[&str]) -> tempfile::TempDir {
        let dir = ferrobase_testlog::private_tempdir();
        for file in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        dir
    }

    /// G83 (a): the walk does not go into `.ferrobase` (the seed snapshots) or another directory of the shared list,
    /// and gives `.ferrobase` as an output, so that the class scan does not read it either.
    #[test]
    fn the_walk_does_not_enter_the_directories_that_no_walk_enters() {
        let dir = tree(&[".ferrobase/cache/seed/k/db/data.db", ".git/config", "node_modules/x/index.js", "app/a.tsx", "lib/b.ts"]);
        let mut entered = std::collections::BTreeSet::new();
        let found = walk_outputs(dir.path(), |path| {
            entered.insert(path.strip_prefix(dir.path()).unwrap().to_path_buf());
        })
        .unwrap();
        let expected: std::collections::BTreeSet<PathBuf> = ["", "app", "lib"].into_iter().map(PathBuf::from).collect();
        assert_eq!(entered, expected);
        assert_eq!(found, vec![dir.path().join(".ferrobase")]);
    }

    /// G83 (b): a directory that goes between the listing of its parent and its own read is no error (another start
    /// removes an old seed snapshot); another error of the walk still fails it.
    #[test]
    fn a_directory_that_goes_during_the_walk_is_skipped_and_another_error_fails() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tree(&["a/gone/x.tsx", "a/gone/deep/y.tsx", "a/keep/z.tsx", "b/c.tsx"]);
        let mut entered = std::collections::BTreeSet::new();
        let found = walk_outputs(dir.path(), |path| {
            let rel = path.strip_prefix(dir.path()).unwrap().to_path_buf();
            if rel == Path::new("a") {
                // The listing of `a` is done; `a/gone` goes before the walk reads it.
                std::fs::remove_dir_all(dir.path().join("a/gone")).unwrap();
            }
            entered.insert(rel);
        });
        assert_eq!(found, Ok(vec![]));
        // `a/gone` was given to the hook before the read that found it gone; nothing below it was.
        let expected: std::collections::BTreeSet<PathBuf> = ["", "a", "a/gone", "a/keep", "b"].into_iter().map(PathBuf::from).collect();
        assert_eq!(entered, expected);

        let locked = dir.path().join("b/locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A user who can read the directory anyway (root) gets no permission error.
        let readable = std::fs::read_dir(&locked).is_ok();
        let result = build_outputs(dir.path());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        if !readable {
            let error = result.unwrap_err();
            assert!(error.contains("cannot read the app directory for the class scan") && error.contains("locked"), "{error}");
        }

        // The app directory itself is never skipped.
        let missing = dir.path().join("missing");
        assert!(build_outputs(&missing).is_err());
    }
}
