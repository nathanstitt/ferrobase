//! The stylesheet of dev mode (spec, section 9): the one stylesheet of the CSS files that the code imports, with the
//! steps of the production build (Tailwind, uniwind's adapter, the CSS step), not minified and with its map.
//!
//! Each run first makes the cheap part: the class scan of each Tailwind entry (its candidates and the files that its
//! compile read). With those it makes a digest of every input of the stylesheet; when the digest is that of the last
//! good run, the stylesheet is the same and no more work is done. Only a good run keeps its digest, so a fix that
//! gives back the bytes of the last good stylesheet's inputs gives `Unchanged`: the last good stylesheet is right.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::assets::{AssetSink, asset_file_name};
use crate::css::{UrlMarks, bundle_css};
use crate::diagnostic::Diagnostic;
use crate::error::BuildError;
use crate::output::put;
use crate::sources::display;
use crate::tailwind::{EntryScan, TAILWIND_VERSION, TailwindSettings, check_version, optimize, scan_entry};
use crate::uniwind::{Uniwind, UniwindRun};
use crate::web::{imports_uniwind, tailwind_entries};

/// The stylesheet of one good run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevStylesheet {
    /// `app-<hash>.css`: the hash of the text without the comment that names the map.
    pub name: String,
    /// The text, with the comment that names the map.
    pub code: Vec<u8>,
    /// The name and the bytes of the map.
    pub map: Option<(String, Vec<u8>)>,
    /// The `url()` assets, by `assets/<name>`.
    pub assets: BTreeMap<String, Vec<u8>>,
    /// Each file on disk that the stylesheet read (the CSS files, `@import` targets, `url()` targets), sorted: by its
    /// canonical path, and also by the path as an `@import` or a `url()` wrote it (a link of the app).
    pub read: Vec<PathBuf>,
    /// The directories whose files the class scan reads, canonical, sorted.
    pub scan_dirs: Vec<PathBuf>,
    /// uniwind's console lines (`style_warning`).
    pub warnings: Vec<Diagnostic>,
}

/// What one run of [`DevStyles::run`] gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StyleStep {
    /// Equal digest: no work was done.
    Unchanged,
    /// The new stylesheet; `None` when there is no CSS file, or the files print to nothing.
    Changed(Option<DevStylesheet>),
}

/// The stylesheet step of a dev session: the digest of the last good run and the files that it read.
#[derive(Debug, Default)]
pub struct DevStyles {
    digest: Option<[u8; 32]>,
    read: Vec<PathBuf>,
    /// Runs after each build of a stylesheet, before the digest is made (a test hook).
    #[cfg(feature = "test-support")]
    on_built: Option<OnBuilt>,
}

/// The test hook of [`DevStyles::on_built`].
#[cfg(feature = "test-support")]
struct OnBuilt(Box<dyn Fn() + Send + Sync>);

#[cfg(feature = "test-support")]
impl std::fmt::Debug for OnBuilt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OnBuilt")
    }
}

#[cfg(feature = "test-support")]
impl DevStyles {
    /// Runs `hook` after each build of a stylesheet, before the digest is made: a test writes a file then.
    pub fn on_built(&mut self, hook: impl Fn() + Send + Sync + 'static) {
        self.on_built = Some(OnBuilt(Box::new(hook)));
    }
}

/// The Tailwind scans of one run.
struct Scans {
    /// uniwind's entry, its scan, and the run of uniwind's build code that made the scan.
    uniwind: Option<(PathBuf, EntryScan, UniwindRun)>,
    /// Each plain Tailwind entry and its scan.
    plain: Vec<(PathBuf, EntryScan)>,
}

impl Scans {
    /// The scans, entry by entry.
    fn each(&self) -> impl Iterator<Item = (&PathBuf, &EntryScan)> {
        self.uniwind.iter().map(|(entry, scan, _)| (entry, scan)).chain(self.plain.iter().map(|(entry, scan)| (entry, scan)))
    }
}

impl DevStyles {
    /// The stylesheet for `css_files` (canonical, in import order), or `Unchanged`.
    ///
    /// # Errors
    ///
    /// The errors of the production build's steps: `BuildError::AppDir`, the uniwind setup and its entry rule,
    /// `BuildError::Tailwind`, `BuildError::Css` (a syntax error, an `@import` or a `url()` that does not resolve), a
    /// version that is not supported. The digest of the last good run stays.
    pub async fn run(&mut self, app: &Path, css_files: &[PathBuf]) -> Result<StyleStep, BuildError> {
        let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
        let uniwind = Uniwind::detect(&app)?;
        // Dev mode loads each route file (layouts too) when a page opens it, so the build can have no CSS file yet, or
        // only files that are not uniwind's entry (a nested layout imports the entry): the production build, which reads
        // each route, has the entry. So the entry rule of uniwind waits for the route that imports the entry.
        let entry_loaded = css_files.iter().any(|file| imports_uniwind(file));
        let entries = tailwind_entries(&app, css_files, uniwind.as_ref().filter(|_| entry_loaded))?;
        let marks = UrlMarks::new()?;
        let uniwind_scan = match (&uniwind, entries.uniwind) {
            (Some(adapter), Some(entry)) => {
                let (scan, run) = adapter.web_scan(&app, &entry, &marks).await?;
                Some((entry, scan, run))
            }
            _ => None,
        };
        if !entries.plain.is_empty() {
            check_version(&app, "tailwindcss", TAILWIND_VERSION)?;
        }
        let plain = entries
            .plain
            .into_iter()
            .map(|entry| scan_entry(&app, &entry, &BTreeMap::new(), Some(&marks), &TailwindSettings::web()).map(|scan| (entry, scan)))
            .collect::<Result<Vec<_>, _>>()?;
        let scans = Scans { uniwind: uniwind_scan, plain };
        let candidates: Vec<(PathBuf, Vec<String>)> = scans.each().map(|(entry, scan)| (entry.clone(), scan.candidates.clone())).collect();

        // The files that the scans of this run read: they are inputs of this run's stylesheet.
        let mut inputs: crate::css::Inputs =
            scans.each().flat_map(|(_, scan)| scan.inputs.iter().map(|(path, input)| (path.clone(), input.clone()))).collect();
        // The files of the last good run and of this run's scans: when nothing changed, the same files as the last
        // good run read. A file that a scan read now is as the scan read it; any other file is as the disk has it now:
        // the file that its path leads to, and its bytes.
        let on_disk = |path: &Path| Some((path.canonicalize().ok()?, std::fs::read(path).ok()?));
        let last: BTreeMap<PathBuf, Option<(PathBuf, Vec<u8>)>> =
            self.read.iter().chain(inputs.keys()).map(|path| (path.clone(), inputs.get(path).cloned().or_else(|| on_disk(path)))).collect();
        if self.digest == Some(digest(&app, uniwind.as_ref(), css_files, &last, &candidates)) {
            return Ok(StyleStep::Unchanged);
        }
        let scan_dirs: BTreeSet<PathBuf> = scans.each().flat_map(|(_, scan)| scan.scan_dirs.iter().cloned()).collect();
        let mut compiled = BTreeMap::new();
        let mut warnings = Vec::new();
        if let Some((entry, scan, run)) = scans.uniwind {
            let css = Uniwind::web_finish(&app, &entry, &run, scan, false)?;
            warnings.extend(css.warnings.into_iter().map(|w| Diagnostic::new("style_warning", w)));
            compiled.insert(entry, css.css);
        }
        for (entry, scan) in scans.plain {
            let css = optimize(&scan.build(), false).map_err(|reason| BuildError::Tailwind { file: display(&app, &entry), reason })?;
            compiled.insert(entry, css);
        }
        let sink = AssetSink::memory();
        let sheet = bundle_css(&app, css_files, &compiled, &marks, false, true, &sink)?;
        let sheet = sheet.map(|sheet| {
            inputs.extend(sheet.inputs);
            let name = asset_file_name("app", "css", sheet.code.as_bytes());
            // As `SourceMaps::Served` of the production build: the file is named by its text without the comment.
            let map = sheet.map.map(|map| (format!("{name}.map"), map.into_bytes()));
            let code = match &map {
                Some((map_name, _)) => format!("{}\n/*# sourceMappingURL={map_name} */", sheet.code),
                None => sheet.code,
            };
            DevStylesheet {
                name,
                code: code.into_bytes(),
                map,
                assets: sink.files(),
                read: Vec::new(),
                scan_dirs: scan_dirs.into_iter().collect(),
                warnings,
            }
        });
        #[cfg(feature = "test-support")]
        if let Some(hook) = &self.on_built {
            (hook.0)();
        }
        // The digest that the next run compares with is of the bytes that this run read (the scans', the CSS step's
        // and the `url()` targets'), never of the disk after the build: a write after a read is then seen at the next
        // run. The next run makes its own from the same files. A file in memory only (uniwind's artifact) is no input.
        let built: BTreeMap<PathBuf, Option<(PathBuf, Vec<u8>)>> = inputs.into_iter().map(|(path, input)| (path, Some(input))).collect();
        self.digest = Some(digest(&app, uniwind.as_ref(), css_files, &built, &candidates));
        self.read = built.into_keys().collect();
        Ok(StyleStep::Changed(sheet.map(|sheet| DevStylesheet { read: self.read.clone(), ..sheet })))
    }
}

/// The digest of the inputs of a stylesheet: uniwind's options, the path of each CSS file of `css_files` (in order),
/// each file of `inputs` by its path in the app, the file that the path led to and its bytes (`None`: no file), and the
/// candidates of each Tailwind entry. The bytes of each CSS file of `css_files` are in `inputs`: the CSS step or a scan
/// read it. The file that a path led to is in the digest because the relative imports and `url()`s of a CSS file are
/// resolved from the directory of the file: a link that gets another target with the same bytes is a change.
fn digest(
    app: &Path,
    uniwind: Option<&Uniwind>,
    css_files: &[PathBuf],
    inputs: &BTreeMap<PathBuf, Option<(PathBuf, Vec<u8>)>>,
    candidates: &[(PathBuf, Vec<String>)],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    put(&mut hasher, "ferrobase dev styles");
    put(&mut hasher, &uniwind.map(Uniwind::stringified_themes).unwrap_or_default());
    put(&mut hasher, &css_files.len().to_string());
    for path in css_files {
        put(&mut hasher, &display(app, path));
    }
    put(&mut hasher, &inputs.len().to_string());
    for (path, input) in inputs {
        put(&mut hasher, &display(app, path));
        match input {
            Some((target, bytes)) => {
                put(&mut hasher, &display(app, target));
                hasher.update((bytes.len() as u64).to_be_bytes());
                hasher.update(bytes);
            }
            None => put(&mut hasher, "no file"),
        }
    }
    for (entry, candidates) in candidates {
        put(&mut hasher, &display(app, entry));
        put(&mut hasher, &candidates.len().to_string());
        for candidate in candidates {
            put(&mut hasher, candidate);
        }
    }
    hasher.finalize().into()
}
