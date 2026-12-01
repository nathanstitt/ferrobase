//! Tailwind CSS v4 in the web build, with no JavaScript: the compile step is the `tailwind` crate (a
//! Rust port of Tailwind's compiler), the class scan the `tailwind-scanner` crate (a port of
//! `@tailwindcss/oxide`), and `optimize` the Lightning CSS crate with the options of `@tailwindcss/node`.
//! `tests/tailwind.rs` compares the result with the CSS of uniwind's own Vite build, byte for byte.
//!
//! A CSS file that the app imports and that holds `@import "tailwindcss"` is a Tailwind entry: this
//! module compiles it with the class names found in the app's sources, and the CSS step
//! (`crate::css`) puts the result at the place of that file in the one stylesheet.
//!
//! The sources of the class scan: `app/`, `lib/` and `packages/` of the app (those that exist), and each
//! directory or file that an `@source` of the entry names. `node_modules` is scanned only where an
//! `@source` names it. `@import "tailwindcss" source(none)` drops the three default directories;
//! `source("<dir>")` puts that directory in their place. Every source must be inside the app directory.
//! The candidates are sorted, so the order of the file system does not reach the output.
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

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

/// The directories of the app that the class scan reads when the entry does not say otherwise.
pub(crate) const DEFAULT_SOURCES: &[&str] = &["app", "lib", "packages"];

/// The version of the package `name` in the app's `node_modules`, and the package directory
/// (canonical); an error that names both versions when it is not `supported`.
pub(crate) fn check_version(app: &Path, name: &str, supported: &str) -> Result<PathBuf, BuildError> {
    let dir = app.join("node_modules").join(name);
    let manifest = dir.join("package.json");
    let text = std::fs::read_to_string(&manifest).map_err(|_| BuildError::PackageMissing { package: name.to_string() })?;
    let installed = serde_json::from_str::<serde_json::Value>(&text)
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
    marks: &'a crate::css::UrlMarks,
    resolver: Resolver,
    /// The files read, in order, and the first refusal or failure.
    read: RefCell<Vec<PathBuf>>,
    failure: RefCell<Option<String>>,
}

impl<'a> Stylesheets<'a> {
    /// A reader for the app, with `overlay` (canonical path → text) before the disk.
    pub(crate) fn new(app: &'a Path, overlay: &'a BTreeMap<PathBuf, String>, marks: &'a crate::css::UrlMarks) -> Self {
        // `@tailwindcss/node` resolves a stylesheet with the `style` condition and field, and `.css`.
        let resolver = Resolver::new(ResolveOptions {
            extensions: vec![".css".into()],
            condition_names: vec!["style".into()],
            main_fields: vec!["style".into()],
            ..ResolveOptions::default()
        });
        Self { app, overlay, marks, resolver, read: RefCell::new(Vec::new()), failure: RefCell::new(None) }
    }

    /// The files read so far.
    pub(crate) fn files(&self) -> Vec<PathBuf> {
        self.read.borrow().clone()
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
        let content = match self.overlay.get(&path) {
            Some(text) => text.clone(),
            None => {
                // The read rule of `crate::sources`, with the stylesheet in `base` as the importer: an app
                // file reads app files and packages by name, a package file its own package.
                let importer = Path::new(base).join("_");
                let canonical = check_read(self.app, &importer, id, &path).map_err(|refusal| format!("the @import \"{id}\": {refusal}"))?;
                check_not_hidden(self.app, &canonical).map_err(|refusal| format!("the @import \"{id}\": {refusal}"))?;
                let text =
                    std::fs::read_to_string(&canonical).map_err(|e| format!("cannot read {}: {e}", display(self.app, &canonical)))?;
                crate::css::check_no_marks(&text).map_err(|reason| format!("{}: {reason}", display(self.app, &canonical)))?;
                // The compiled entry holds this text: its relative `url()`s keep the file that they belong to.
                crate::css::rebase_urls(&text, self.marks, &canonical)
            }
        };
        self.read.borrow_mut().push(path.clone());
        let dir = path.parent().unwrap_or(self.app).display().to_string();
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
            version: Some(tailwind::Version(4, 3, 5)),
            ..tailwind::CompileOptions::default()
        };
        let result = tailwind::compile(css, options);
        if let Some(failure) = self.failure.borrow_mut().take() {
            return Err(failure);
        }
        result.map_err(|e| e.message)
    }
}

/// The scan sources of a compiled entry: the default directories (or the entry's `source(...)`) and its
/// `@source` rules. Each must be inside the app.
fn scan_sources(app: &Path, compiler: &tailwind::Compiler, file: &str) -> Result<Vec<tailwindcss_oxide::PublicSourceEntry>, BuildError> {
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
    Ok(entries)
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
/// sources, before `optimize`: what `@tailwindcss/node`'s compile and `build` give. `overlay` holds
/// files that exist only in memory (uniwind's artifact).
///
/// # Errors
///
/// `BuildError::Tailwind` for a CSS error, an `@import` that does not resolve or is outside what the
/// build reads, a plugin or `@config` (not supported), and a source outside the app.
pub(crate) fn compile_entry(
    app: &Path,
    entry: &Path,
    overlay: &BTreeMap<PathBuf, String>,
    marks: &crate::css::UrlMarks,
) -> Result<String, BuildError> {
    let file = display(app, entry);
    let fail = |reason: String| BuildError::Tailwind { file: file.clone(), reason };
    let css = std::fs::read_to_string(entry).map_err(io("read", entry))?;
    crate::css::check_no_marks(&css).map_err(fail)?;
    let stylesheets = Stylesheets::new(app, overlay, marks);
    let mut compiler = stylesheets.compile(&css, entry.parent().unwrap_or(app)).map_err(fail)?;
    if compiler.features & tailwind::FEATURES_JS_PLUGIN_COMPAT != 0 {
        return Err(fail("@plugin and @config are not supported in this version: they run JavaScript of a package".into()));
    }
    let sources = scan_sources(app, &compiler, &file)?;
    check_scanner_environment(std::env::var("DEBUG").ok().as_deref(), &file)?;
    let mut candidates = tailwindcss_oxide::Scanner::new(sources).scan();
    candidates.sort();
    candidates.dedup();
    Ok(compiler.build(&candidates))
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
    let compiled = compile_entry(app, entry, &BTreeMap::new(), marks)?;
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

    #[test]
    fn an_import_of_a_package_is_found_with_either_quote_and_not_in_a_comment() {
        assert!(imports_package("@import 'tailwindcss';", "tailwindcss"));
        assert!(imports_package("@import \"tailwindcss\" source(none);", "tailwindcss"));
        assert!(imports_package("a{}\n@import   'uniwind';", "uniwind"));
        assert!(!imports_package("/* @import 'uniwind'; */", "uniwind"));
        assert!(!imports_package("@import 'tailwindcss/theme.css';", "tailwindcss"));
        assert!(!imports_package(".a { color: red }", "tailwindcss"));
    }
}
