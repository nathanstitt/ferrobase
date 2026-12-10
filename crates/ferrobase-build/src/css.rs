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
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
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
    /// The bytes of each file read from disk, by its canonical path, as the bundle first read them.
    read_bytes: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    /// For each canonical path that a relative `@import` resolved to, the paths as the imports wrote them (in the
    /// importer's directory, not canonical): a link of the app can get another target, and the digest of dev mode
    /// must see that.
    written: Mutex<BTreeMap<PathBuf, BTreeSet<PathBuf>>>,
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
        let text = self.disk.read(&canonical).map_err(|e| ProviderError(format!("cannot read {}: {e}", name_of(self.app, &canonical))))?;
        check_no_marks(text).map_err(|reason| ProviderError(format!("{}: {reason}", name_of(self.app, &canonical))))?;
        // A CSS file that code imports is also an input by its own path: it can be a link that gets another target.
        if self.files.iter().any(|entry| entry == file) {
            self.written.lock().unwrap_or_else(PoisonError::into_inner).entry(canonical.clone()).or_default().insert(file.to_path_buf());
        }
        self.read_bytes.lock().unwrap_or_else(PoisonError::into_inner).entry(canonical).or_insert_with(|| text.as_bytes().to_vec());
        Ok(text)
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
        // The imports of a file resolve from the directory of the file that was read: for a CSS file that code imports
        // and that is a link, its target's, as for every other file here (`from` is canonical) and as in Tailwind's
        // step (`tailwind::Stylesheets::load`).
        let real = if self.files.iter().any(|entry| entry == from) {
            from.canonicalize().map_err(|e| ProviderError(format!("cannot read {}: {e}", name_of(self.app, from))))?
        } else {
            from.to_path_buf()
        };
        let dir = real.parent().unwrap_or(Path::new("."));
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
            let resolved = checked(&relative, &format!("./{}", specifier.trim_start_matches("./")))?;
            if let ResolveResult::File(canonical) = &resolved {
                self.written
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entry(canonical.clone())
                    .or_default()
                    .insert(as_read(&relative));
            }
            return Ok(resolved);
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

/// The scheme of a `url()` that Tailwind's compile inlined from another file:
/// `ferrobase-url:<nonce>:<index>:<the URL as written>`. The nonce is random for one build and the index
/// names the canonical file in the build's [`UrlMarks`]; no path is in the mark. See [`rebase_urls`].
const REBASE_SCHEME: &str = "ferrobase-url:";

/// The marks of one build: a random nonce, and the canonical files that the marked `url()`s belong to.
/// The nonce never reaches the output (a test builds one app at two paths and compares every byte), so the output stays the same from build to build.
pub(crate) struct UrlMarks {
    nonce: String,
    files: std::sync::Mutex<Vec<PathBuf>>,
}

impl UrlMarks {
    /// A table with a new random nonce: 16 bytes (128 bits) from the operating system's random source
    /// (the `getrandom` crate), as 32 hex characters.
    pub(crate) fn new() -> Result<Self, crate::BuildError> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|source| crate::BuildError::Random { source })?;
        let nonce = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self { nonce, files: std::sync::Mutex::new(Vec::new()) })
    }

    fn files(&self) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
        self.files.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `<nonce>:<index>` for `file` (a canonical path).
    fn tag(&self, file: &Path) -> String {
        let mut files = self.files();
        let index = files.iter().position(|f| f == file).unwrap_or_else(|| {
            files.push(file.to_path_buf());
            files.len() - 1
        });
        format!("{}:{index}", self.nonce)
    }

    fn origin(&self, nonce: &str, index: &str) -> Option<PathBuf> {
        if nonce != self.nonce {
            return None;
        }
        self.files().get(index.parse::<usize>().ok()?).cloned()
    }
}

/// Refuses a stylesheet source that holds the text of the mark scheme (in any letter case): the mark is the
/// build's own, so a source that has it is a forgery or a mistake.
pub(crate) fn check_no_marks(text: &str) -> Result<(), String> {
    if text.to_ascii_lowercase().contains(REBASE_SCHEME) {
        return Err(format!("it holds the text {REBASE_SCHEME}, which the build uses inside; remove it"));
    }
    Ok(())
}

/// The text of the stylesheet `file` (a canonical path) for Tailwind's compile to inline into another
/// file: each relative `url()` becomes `url("ferrobase-url:<nonce>:<index>:<url>")`, so that the CSS step,
/// which sees the compiled entry only, still knows which file the URL is relative to and applies the read
/// rule with that file as the importer (`@tailwindcss/node` rebases such URLs for the same reason). `url()`
/// in comments and strings, `@import url(...)`, and URLs that stay as they are (`data:`, `https:`, `/x`, `#x`)
/// are not touched. The caller has refused a text that already holds the scheme ([`check_no_marks`]).
pub(crate) fn rebase_urls(css: &str, marks: &UrlMarks, file: &Path) -> String {
    let tag = marks.tag(file);
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let (mut i, mut copied) = (0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = css[i + 2..].find("*/").map_or(bytes.len(), |end| i + 2 + end + 2);
            }
            quote @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote && bytes[i] != b'\n' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'u' | b'U'
                if bytes[i..].len() > 4
                    && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
                    && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'-' | b'_'))) =>
            {
                let skip = |mut at: usize| {
                    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                        at += 1;
                    }
                    at
                };
                let start = skip(i + 4);
                let (value, end) = match bytes.get(start) {
                    Some(&quote @ (b'"' | b'\'')) => {
                        let mut at = start + 1;
                        while at < bytes.len() && bytes[at] != quote && bytes[at] != b'\n' {
                            at += if bytes[at] == b'\\' { 2 } else { 1 };
                        }
                        (css.get(start + 1..at), skip(at + 1))
                    }
                    Some(_) => {
                        let at = css[start..].find(')').map_or(bytes.len(), |n| start + n);
                        (css.get(start..at).map(str::trim_end), at)
                    }
                    None => (None, start),
                };
                let before = css[..i].trim_end().as_bytes();
                let is_import = before.len() >= 7 && before[before.len() - 7..].eq_ignore_ascii_case(b"@import");
                match value {
                    Some(value) if bytes.get(end) == Some(&b')') && !value.is_empty() && !leaves_alone(value) && !is_import => {
                        out.push_str(&css[copied..i]);
                        out.push_str(&format!("url(\"{REBASE_SCHEME}{tag}:{}\")", css_escape(value)));
                        i = end + 1;
                        copied = i;
                    }
                    _ => i += 4,
                }
            }
            _ => i += 1,
        }
    }
    out.push_str(&css[copied.min(css.len())..]);
    out
}

/// The file and the URL of a `url()` that [`rebase_urls`] marked, else `css_file` and `url` as given. A
/// `url()` that has the scheme is honoured only in a compiled Tailwind entry (`in_compiled`), with this
/// build's nonce and a known index; any other use of the scheme is an error.
fn unrebase<'a>(
    url: &'a str,
    css_file: &'a str,
    marks: &UrlMarks,
    in_compiled: bool,
) -> Result<(std::borrow::Cow<'a, str>, &'a str), String> {
    let has_scheme =
        url.len() >= REBASE_SCHEME.len() && url.as_bytes()[..REBASE_SCHEME.len()].eq_ignore_ascii_case(REBASE_SCHEME.as_bytes());
    if !has_scheme {
        return Ok((css_file.into(), url));
    }
    let forged = || format!("url({url}) uses {REBASE_SCHEME}, which the build uses inside and no stylesheet may write");
    if !in_compiled {
        return Err(forged());
    }
    let rest = &url[REBASE_SCHEME.len()..];
    let (nonce, rest) = rest.split_once(':').ok_or_else(forged)?;
    let (index, relative) = rest.split_once(':').ok_or_else(forged)?;
    let origin = marks.origin(nonce, index).ok_or_else(forged)?;
    Ok((origin.to_string_lossy().into_owned().into(), relative))
}

fn error_at(app: &Path, file: &str, line: usize, column: usize, message: impl Into<String>) -> BuildError {
    BuildError::Css { file: name_of(app, Path::new(file)), line, column, message: message.into() }
}

/// What the CSS step made: the stylesheet text, and its source map (JSON) when one was asked for.
pub(crate) struct Stylesheet {
    pub(crate) code: String,
    pub(crate) map: Option<String>,
    /// Each file that the step read from disk (the CSS files of the bundle that are not compiled, and the `url()`
    /// targets), as the step read it (the digest of dev mode): by its canonical path, and also by the path as a relative
    /// `@import` or a `url()` wrote it, so that a link of the app that gets another target is a change.
    pub(crate) inputs: Inputs,
}

/// The files that a step of the stylesheet read, for the digest of dev mode: each path that the step read (canonical,
/// or as an import wrote it), with the canonical file that the path led to when the step read it, and its bytes. A
/// link that gets another target is a change also when the two targets have the same bytes: the relative imports and
/// `url()`s of the target are resolved from the target's directory.
pub(crate) type Inputs = BTreeMap<PathBuf, (PathBuf, Vec<u8>)>;

/// Replaces each occurrence of `from` in `code` with `to`, and shifts the columns of the map after it on
/// its line, so that the map stays right for the new text.
fn replace_with_map(code: &mut String, from: &str, to: &str, mut map: Option<&mut parcel_sourcemap::SourceMap>) {
    let delta = i64::try_from(to.len()).unwrap_or(0) - i64::try_from(from.len()).unwrap_or(0);
    let mut search = 0;
    while let Some(found) = code[search..].find(from) {
        let at = search + found;
        if let Some(map) = map.as_deref_mut() {
            let line = code[..at].matches('\n').count();
            let column = at - code[..at].rfind('\n').map_or(0, |n| n + 1);
            // Mappings from the end of the replaced text on: the text before them changed in length.
            let _ =
                map.offset_columns(u32::try_from(line).unwrap_or(u32::MAX), u32::try_from(column + from.len()).unwrap_or(u32::MAX), delta);
        }
        code.replace_range(at..at + from.len(), to);
        search = at + to.len();
    }
}

/// `text` with each mark of [`rebase_urls`] taken out: `ferrobase-url:<nonce>:<index>:` is removed, which
/// leaves the `url()` as it was written (quoted, or unquoted after the compile's minify). The text of a
/// file goes into a source map as it is, and a mark holds the nonce of this build.
fn strip_rebase_marks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(REBASE_SCHEME) {
        out.push_str(&rest[..at]);
        let after = &rest[at + REBASE_SCHEME.len()..];
        let body = after.split_once(':').and_then(|(_, tail)| tail.split_once(':')).map(|(_, body)| body);
        match body {
            Some(body) => rest = body,
            None => {
                // Not a mark of ours: leave the text, the check of the printed CSS refuses what remains.
                out.push_str(REBASE_SCHEME);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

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
    marks: &UrlMarks,
    minify: bool,
    source_map: bool,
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
        read_bytes: Mutex::default(),
        written: Mutex::default(),
    };
    let mut url_targets = BTreeMap::new();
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
    // The sources of the map are the files of the bundle, in its order, so that the printer's indexes fit.
    let mut map = source_map.then(|| parcel_sourcemap::SourceMap::new("/"));
    if let Some(map) = map.as_mut() {
        map.add_sources(sheet.sources.clone());
    }
    let printed = sheet
        .to_css(PrinterOptions {
            minify,
            targets,
            analyze_dependencies: Some(DependencyOptions { remove_imports: false }),
            source_map: map.as_mut(),
            ..PrinterOptions::default()
        })
        .map_err(|e| error_at(app, &files[0].to_string_lossy(), 1, 1, e.kind.to_string()))?;
    let mut code = printed.code;
    for dependency in printed.dependencies.unwrap_or_default() {
        match dependency {
            Dependency::Import(import) => {
                // A remote `@import` that the bundler kept.
                let to = format!("\"{}\"", css_escape(&import.url));
                replace_with_map(&mut code, &format!("\"{}\"", import.placeholder), &to, map.as_mut());
            }
            Dependency::Url(url) => {
                let in_compiled = compiled.contains_key(Path::new(&url.loc.file_path));
                let (value, target) = rewrite_url(
                    app,
                    sink,
                    marks,
                    in_compiled,
                    &url.url,
                    &url.loc.file_path,
                    (url.loc.start.line as usize, url.loc.start.column as usize),
                )?;
                if let Some((written, file, bytes)) = target {
                    url_targets.entry(written).or_insert_with(|| (file.clone(), bytes.clone()));
                    url_targets.entry(file.clone()).or_insert((file, bytes));
                }
                let replacement = if plain_url(&value) { format!("url({value})") } else { format!("url(\"{}\")", css_escape(&value)) };
                replace_with_map(&mut code, &format!("url(\"{}\")", url.placeholder), &replacement, map.as_mut());
                replace_with_map(&mut code, &format!("url({})", url.placeholder), &replacement, map.as_mut());
            }
        }
    }
    // A `url()` that the printer did not report (in a custom property or an unknown rule) still has its mark.
    if code.to_ascii_lowercase().contains(REBASE_SCHEME) {
        return Err(error_at(
            app,
            &files[0].to_string_lossy(),
            1,
            1,
            "a url() in a custom property or an unknown rule of a stylesheet that Tailwind inlined cannot be judged and rewritten; write it in a rule of a known property",
        ));
    }
    if code.trim().is_empty() {
        return Ok(None);
    }
    let map = match map {
        Some(mut map) => Some(source_map_json(app, &provider, &sheet.sources, &mut map)?),
        None => None,
    };
    let read = std::mem::take(&mut *provider.read_bytes.lock().unwrap_or_else(PoisonError::into_inner));
    let mut inputs: Inputs = read.into_iter().map(|(canonical, bytes)| (canonical.clone(), (canonical, bytes))).collect();
    // Each file also by the paths that the imports wrote, with its target and the bytes of its target.
    let written = std::mem::take(&mut *provider.written.lock().unwrap_or_else(PoisonError::into_inner));
    let aliases: Vec<(PathBuf, (PathBuf, Vec<u8>))> = written
        .into_iter()
        .filter_map(|(canonical, paths)| inputs.get(&canonical).cloned().map(|input| (paths, input)))
        .flat_map(|(paths, input)| paths.into_iter().map(move |path| (path, input.clone())))
        .collect();
    inputs.extend(aliases);
    inputs.extend(url_targets);
    Ok(Some(Stylesheet { code, map, inputs }))
}

/// The source map as JSON text: the printer's mappings, the files named as the app names them (relative to
/// the app, or from `node_modules`; never an absolute path), and the text of each file.
fn source_map_json(
    app: &Path,
    provider: &Provider<'_>,
    sources: &[String],
    map: &mut parcel_sourcemap::SourceMap,
) -> Result<String, BuildError> {
    let fail = |message: String| error_at(app, &sources.first().cloned().unwrap_or_default(), 1, 1, message);
    let mut mappings = Vec::new();
    map.write_vlq(&mut mappings).map_err(|e| fail(format!("cannot write the source map: {e:?}")))?;
    let mut names = Vec::new();
    let mut contents = Vec::new();
    for source in sources {
        names.push(name_of(app, Path::new(source)));
        let text = provider.read(Path::new(source)).map_err(|e| fail(e.to_string()))?;
        contents.push(strip_rebase_marks(text));
    }
    let json = serde_json::json!({
        "version": 3,
        "sources": names,
        "sourcesContent": contents,
        "names": map.get_names(),
        "mappings": String::from_utf8_lossy(&mappings),
    });
    serde_json::to_string(&json).map_err(|e| fail(e.to_string()))
}

/// A file that a `url()` names: the path as the `url()` wrote it (in the directory of its CSS file, not canonical), the
/// canonical target, and the bytes that its asset got.
type UrlTarget = (PathBuf, PathBuf, Vec<u8>);

/// The URL that a `url()` of `css_file` gets in the output, and the target when it is a file.
fn rewrite_url(
    app: &Path,
    sink: &AssetSink,
    marks: &UrlMarks,
    in_compiled: bool,
    url: &str,
    css_file: &str,
    (line, column): (usize, usize),
) -> Result<(String, Option<UrlTarget>), BuildError> {
    let (css_file, url) = unrebase(url, css_file, marks, in_compiled).map_err(|message| error_at(app, css_file, line, column, message))?;
    let css_file = css_file.as_ref();
    if leaves_alone(url) {
        return Ok((url.to_string(), None));
    }
    let split = url.find(['?', '#']).unwrap_or(url.len());
    let (path_part, suffix) = url.split_at(split);
    if path_part.is_empty() {
        return Ok((url.to_string(), None));
    }
    let fail = |message: String| error_at(app, css_file, line, column, message);
    // From the directory of the file that was read: for a CSS file that is a link, its target's (as an `@import`).
    let real = Path::new(css_file).canonicalize().unwrap_or_else(|_| PathBuf::from(css_file));
    let from = real.parent().unwrap_or(Path::new("."));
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
    let (name, bytes) = sink.emit_read(&target)?;
    Ok((format!("/assets/{name}{suffix}"), Some((as_read(&written), target, bytes))))
}

/// `path` with no `.` part, and its `..` parts kept: the path as the file system reads it. Removing `dir/..` would
/// give another file when `dir` is a link (the file system goes to the parent of the link's target).
fn as_read(path: &Path) -> PathBuf {
    path.components().filter(|part| !matches!(part, std::path::Component::CurDir)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_marks_relative_urls_only_and_the_mark_reads_back_for_this_build_only() {
        let file = Path::new("/p/node_modules/kit/theme.css");
        let marks = UrlMarks::new().unwrap();
        let tag = marks.tag(file);
        let css = "@import url(./x.css);\n/* url(./c.png) */ .a { content: 'url(./s.png)'; background: URL( './a.png' ), url(data:x), url(/r.png), url(\"https://h/x\"), url(b/c.png?v=1) }\n.b{--my-url(: 1}";
        let out = rebase_urls(css, &marks, file);
        assert_eq!(out.matches(REBASE_SCHEME).count(), 2, "{out}");
        assert!(out.contains(&format!("url(\"{REBASE_SCHEME}{tag}:./a.png\")")), "{out}");
        assert!(out.contains(&format!("url(\"{REBASE_SCHEME}{tag}:b/c.png?v=1\")")), "{out}");
        assert!(!out.contains("p/node_modules"), "no path in a mark: {out}");
        assert!(out.starts_with("@import url(./x.css);") && out.contains("/* url(./c.png) */") && out.contains("'url(./s.png)'"));
        let marked = format!("{REBASE_SCHEME}{tag}:./a.png");
        let (found, url) = unrebase(&marked, "/entry.css", &marks, true).unwrap();
        assert_eq!((found.as_ref(), url), ("/p/node_modules/kit/theme.css", "./a.png"));
        assert_eq!(unrebase("./a.png", "/entry.css", &marks, false).unwrap().1, "./a.png");
        // Not in a compiled entry, with another build's nonce, with an unknown index, in another letter case, with a hex path.
        assert!(unrebase(&marked, "/entry.css", &marks, false).is_err());
        assert!(unrebase(&marked, "/entry.css", &UrlMarks::new().unwrap(), true).is_err());
        assert!(unrebase(&format!("{REBASE_SCHEME}{}:99:./a.png", marks.nonce), "/e.css", &marks, true).is_err());
        assert!(unrebase(&marked.to_ascii_uppercase(), "/e.css", &marks, false).is_err());
        assert!(unrebase("ferrobase-url:78:../x", "/e.css", &marks, true).is_err());
        assert_eq!(rebase_urls("", &marks, file), "");
        assert!(check_no_marks(".a{}").is_ok() && check_no_marks("url(FERROBASE-URL:x)").is_err());
    }
}
