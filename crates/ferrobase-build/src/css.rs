//! Plain CSS in the web build: bundled and minified with Lightning CSS into one stylesheet.
//!
//! Rolldown has no CSS support at the pinned version (a `.css` module is an error), so the web plugin
//! takes every CSS import out of the JS graph (it loads an empty module) and records the file. After
//! the bundle, this module gets the files in import order (see `web.rs`, `css_order`) and:
//!
//! 1. builds one entry that `@import`s each file in that order, and bundles it with Lightning CSS
//!    (`@import` of relative files and of package files, resolved from the importing file; a remote
//!    `@import` stays as it is). A file that two `@import`s reach is in the output once, at its last
//!    place, as Lightning CSS and esbuild do;
//! 2. prefixes and lowers for [`TARGETS`], and minifies when the build minifies. A syntax error is an
//!    error, never a dropped rule;
//! 3. rewrites each `url()`: a relative target is resolved from the CSS file that holds it, copied to
//!    `assets/` with a content hash and named by its absolute URL; `http:`, `https:`, `//`, `data:`,
//!    `#fragment` and root-absolute (`/logo.png`: a file of `public/`) stay as they are.
//!
//! A file that the CSS reads (`@import`, `url()`) must be inside the app directory or under a
//! `node_modules` directory: the build never copies other files of the machine into the output.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use lightningcss::{
    bundler::{Bundler, FileProvider, ResolveResult, SourceProvider},
    dependencies::{Dependency, DependencyOptions},
    stylesheet::{MinifyOptions, ParserOptions, PrinterOptions},
    targets::{Browsers, Targets},
};
use oxc_resolver::{ResolveOptions, Resolver};

use crate::{
    assets::{ASSET_EXTENSIONS, AssetSink, extension},
    error::BuildError,
    sources::{check_read, display},
};

/// A browser version, as Lightning CSS stores it: `major << 16 | minor << 8`.
const fn version(major: u32, minor: u32) -> Option<u32> {
    Some((major << 16) | (minor << 8))
}

/// The browsers that the CSS is written for: the evergreen browsers of the two years before this
/// release (Chrome and Edge 120, Firefox 120, Safari and iOS Safari 17, Opera 106, Android 120,
/// Samsung Internet 23). The JS build sets no target (Rolldown's default, the latest ECMAScript), so the
/// CSS floor is this one constant. Vendor prefixes and syntax lowering follow it.
pub(crate) const TARGETS: Browsers = Browsers {
    chrome: version(120, 0),
    edge: version(120, 0),
    firefox: version(120, 0),
    safari: version(17, 0),
    ios_saf: version(17, 0),
    opera: version(106, 0),
    android: version(120, 0),
    samsung: version(23, 0),
    ie: None,
};

/// The name of the one entry that imports every file. It is never read from disk.
const ENTRY_NAME: &str = ".ferrobase-styles.css";
/// The scheme of the specifiers in the entry: `ferrobase-css:<index>`.
const ENTRY_SCHEME: &str = "ferrobase-css:";

/// A path for an error message (`crate::sources::display`): never absolute.
fn name_of(app: &Path, file: &Path) -> String {
    display(app, file)
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct ProviderError(String);

/// Where Lightning CSS reads files: the disk, with the rules above, and the entry in memory.
struct Provider<'a> {
    app: &'a Path,
    entry_path: PathBuf,
    entry_source: String,
    files: &'a [PathBuf],
    /// Files whose text the build made (a compiled Tailwind entry), served in place of the disk.
    compiled: &'a BTreeMap<PathBuf, String>,
    disk: FileProvider,
    packages: Resolver,
}

impl SourceProvider for Provider<'_> {
    type Error = ProviderError;

    fn read<'a>(&'a self, file: &Path) -> Result<&'a str, ProviderError> {
        if file == self.entry_path {
            return Ok(&self.entry_source);
        }
        if let Some(text) = self.compiled.get(file) {
            return Ok(text);
        }
        // Every path here came from `resolve`, which applied the read rule; the entry's files were checked
        // when code imported them.
        let canonical = file.canonicalize().map_err(|e| ProviderError(format!("cannot read {}: {e}", name_of(self.app, file))))?;
        self.disk.read(&canonical).map_err(|e| ProviderError(format!("cannot read {}: {e}", name_of(self.app, &canonical))))
    }

    fn resolve(&self, specifier: &str, from: &Path) -> Result<ResolveResult, ProviderError> {
        if from == self.entry_path {
            let index: usize =
                specifier.strip_prefix(ENTRY_SCHEME).and_then(|i| i.parse().ok()).ok_or_else(|| ProviderError("bad entry".into()))?;
            return Ok(ResolveResult::File(self.files[index].clone()));
        }
        let lower = specifier.to_ascii_lowercase();
        if lower.starts_with("http:") || lower.starts_with("https:") || specifier.starts_with("//") {
            return Ok(ResolveResult::External(specifier.to_string()));
        }
        if specifier.starts_with('/') {
            return Err(ProviderError(format!("the @import {specifier} is root-absolute; use a relative path or a package name")));
        }
        let dir = from.parent().unwrap_or(Path::new("."));
        let relative = dir.join(specifier);
        let explicit = specifier.starts_with("./") || specifier.starts_with("../");
        let checked = |target: &Path, as_written: &str| {
            check_read(self.app, from, as_written, target).map(ResolveResult::File).map_err(|refusal| ProviderError(refusal.to_string()))
        };
        if explicit || relative.is_file() {
            if !relative.exists() {
                return Err(ProviderError(format!("cannot find the @import {specifier}")));
            }
            // A bare name that is a file beside the importer is a relative path, not a package.
            return checked(&relative, &format!("./{}", specifier.trim_start_matches("./")));
        }
        match self.packages.resolve(dir, specifier) {
            Ok(resolution) => checked(&resolution.full_path(), specifier),
            Err(_) => {
                Err(ProviderError(format!("cannot resolve the @import {specifier}, as a file or as a package file from node_modules")))
            }
        }
    }
}

/// CSS text of a string, as `"..."` content: `\`, `"` and line breaks escaped.
fn css_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\a "),
            '\r' => out.push_str("\\d "),
            c => out.push(c),
        }
    }
    out
}

/// Whether `url` can stand in `url(...)` with no quotes.
fn plain_url(url: &str) -> bool {
    !url.is_empty()
        && url.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '/' | '.' | '_' | '-' | '~' | ':' | '%' | '?' | '#' | '&' | '=' | '@' | '+' | ',' | ';')
        })
}

/// Whether a `url()` value is left as it is: it has a scheme, starts with `//`, `/` or `#`.
fn leaves_alone(url: &str) -> bool {
    if url.starts_with('/') || url.starts_with('#') {
        return true;
    }
    let scheme_end = url.find(':');
    scheme_end.is_some_and(|at| {
        let scheme = &url[..at];
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

fn error_at(app: &Path, file: &str, line: usize, column: usize, message: impl Into<String>) -> BuildError {
    BuildError::Css { file: name_of(app, Path::new(file)), line, column, message: message.into() }
}

/// What the CSS step made: the stylesheet text, or `None` when the files hold no rule.
pub(crate) struct Stylesheet(pub(crate) String);

/// Bundles `files` (canonical paths, in import order) into one stylesheet. A file in `compiled` (a
/// Tailwind entry) gives its compiled CSS in place of its text, at its place; `url()` and minification
/// then apply to it as to any file. Returns `None` for no
/// files, or for files that print to nothing.
///
/// # Errors
///
/// `BuildError::Css` for a syntax error, an `@import` that does not resolve and a `url()` that names a
/// missing file, a file outside the app or a type that is no asset.
pub(crate) fn bundle_css(
    app: &Path,
    files: &[PathBuf],
    compiled: &BTreeMap<PathBuf, String>,
    minify: bool,
    sink: &AssetSink,
) -> Result<Option<Stylesheet>, BuildError> {
    if files.is_empty() {
        return Ok(None);
    }
    let entry_source: String = (0..files.len()).map(|i| format!("@import \"{ENTRY_SCHEME}{i}\";\n")).collect();
    let provider = Provider {
        app,
        entry_path: app.join(ENTRY_NAME),
        entry_source,
        files,
        compiled,
        disk: FileProvider::new(),
        packages: Resolver::new(ResolveOptions {
            extensions: vec![".css".into()],
            condition_names: vec!["style".into(), "import".into(), "default".into()],
            main_fields: vec!["style".into()],
            ..ResolveOptions::default()
        }),
    };
    let mut bundler = Bundler::new(&provider, None, ParserOptions::default());
    let mut sheet = bundler.bundle(&provider.entry_path).map_err(|e| {
        let (file, line, column) =
            e.loc.as_ref().map_or((String::new(), 0, 0), |l| (l.filename.clone(), l.line as usize + 1, l.column as usize));
        // An error in the entry itself would be a bug; name the first file then.
        let file = if file.is_empty() || Path::new(&file) == provider.entry_path { files[0].to_string_lossy().into_owned() } else { file };
        error_at(app, &file, line, column, e.kind.to_string())
    })?;
    let targets = Targets::from(TARGETS);
    sheet.minify(MinifyOptions { targets, ..MinifyOptions::default() }).map_err(|e| {
        error_at(app, &files[0].to_string_lossy(), e.loc.as_ref().map_or(1, |l| l.line as usize + 1), 1, e.kind.to_string())
    })?;
    let printed = sheet
        .to_css(PrinterOptions {
            minify,
            targets,
            analyze_dependencies: Some(DependencyOptions { remove_imports: false }),
            ..PrinterOptions::default()
        })
        .map_err(|e| error_at(app, &files[0].to_string_lossy(), 1, 1, e.kind.to_string()))?;
    let mut code = printed.code;
    for dependency in printed.dependencies.unwrap_or_default() {
        match dependency {
            Dependency::Import(import) => {
                // A remote `@import` that the bundler kept.
                code = code.replace(&format!("\"{}\"", import.placeholder), &format!("\"{}\"", css_escape(&import.url)));
            }
            Dependency::Url(url) => {
                let value =
                    rewrite_url(app, sink, &url.url, &url.loc.file_path, url.loc.start.line as usize, url.loc.start.column as usize)?;
                let replacement = if plain_url(&value) { format!("url({value})") } else { format!("url(\"{}\")", css_escape(&value)) };
                code = code
                    .replace(&format!("url(\"{}\")", url.placeholder), &replacement)
                    .replace(&format!("url({})", url.placeholder), &replacement);
            }
        }
    }
    if code.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(Stylesheet(code)))
}

/// The URL that a `url()` of `css_file` gets in the output.
fn rewrite_url(app: &Path, sink: &AssetSink, url: &str, css_file: &str, line: usize, column: usize) -> Result<String, BuildError> {
    if leaves_alone(url) {
        return Ok(url.to_string());
    }
    let split = url.find(['?', '#']).unwrap_or(url.len());
    let (path_part, suffix) = url.split_at(split);
    if path_part.is_empty() {
        return Ok(url.to_string());
    }
    let fail = |message: String| error_at(app, css_file, line, column, message);
    let from = Path::new(css_file).parent().unwrap_or(Path::new("."));
    let written = from.join(path_part);
    if !written.exists() {
        return Err(fail(format!("url({url}) names a file that does not exist")));
    }
    // A `url()` is relative to its CSS file, never a package name.
    let as_written =
        if path_part.starts_with("./") || path_part.starts_with("../") { path_part.to_string() } else { format!("./{path_part}") };
    let target = check_read(app, Path::new(css_file), &as_written, &written).map_err(|refusal| fail(format!("url({url}): {refusal}")))?;
    if !target.is_file() {
        return Err(fail(format!("url({url}) names a directory, not a file")));
    }
    // The type of the file on disk: a symlink with an asset name cannot copy another type.
    let ext = extension(&target.to_string_lossy());
    if !ASSET_EXTENSIONS.contains(&ext.as_str()) {
        return Err(fail(format!(
            "url({url}) names the file {} of the type .{ext}, which the build does not copy; the types are {}",
            name_of(app, &target),
            ASSET_EXTENSIONS.join(", ")
        )));
    }
    let name = sink.emit(&target)?;
    Ok(format!("/assets/{name}{suffix}"))
}
