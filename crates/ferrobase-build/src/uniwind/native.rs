//! uniwind's native style module: what uniwind's Metro transformer (`src/bundler/adapters/metro/transformer.ts`)
//! gives for the CSS entry of a native build, byte for byte (`tests/uniwind_native.rs` compares it with the real
//! transformer's output).
//!
//! The steps, in one [`UniwindRun`]:
//! 1. uniwind writes its `uniwind.css` artifact with the config of its Metro transformer for the platform, to memory.
//!    When the file on disk already has the same text, uniwind writes nothing (`artifacts/css/index.ts` 23-25), and
//!    Tailwind reads the disk file under the read rule. The disk file is never written.
//! 2. Tailwind compiles the CSS entry as uniwind's own `@tailwindcss/node` does (`compileTailwind.ts`): its Tailwind
//!    version, its scan sources, no `optimize`, and each `url()` as written (no rebase marks).
//! 3. uniwind's `compileNativeCSS` runs in QuickJS on the AST in the form of its own `lightningcss` npm package.
//! 4. The module text and its fingerprint are made here, as the transformer makes them.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use super::{CssAstForm, Uniwind, UniwindRun};
use crate::{error::BuildError, native::Platform, sources::display};

/// The entry script of the native run: the artifact step, then uniwind's native style compiler (`__uniwindNative`).
const NATIVE_ENTRY: &str = include_str!("native_entry.js");

/// How the style module is made: as uniwind's Metro transformer makes it for a production build or for a dev build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StyleMode {
    /// A production build.
    Production,
    /// A dev build: the `require` lines of Metro's dev mode. With `hot`, the module accepts itself, so a new text of it
    /// is a refresh and not a reload (Fast Refresh).
    Dev {
        /// Whether the module ends with the `accept` call.
        hot: bool,
    },
}

/// The last statement of a hot style module. uniwind's store takes a second registration (`__reinit` of Metro's dev
/// mode), so the module that runs again gives the store its new styles.
const ACCEPT: &str = "import.meta.hot.accept();";

/// uniwind's native style module of a CSS entry, and uniwind's console lines.
#[derive(Debug)]
pub(crate) struct NativeStyles {
    /// The JavaScript module that the CSS entry becomes.
    pub module: String,
    /// One line for each console line of uniwind's build code.
    pub warnings: Vec<String>,
    /// What the module was made from: the CSS entry, each file that Tailwind read for it, and each directory of its
    /// class scan. A dev build names each as a watch path of the module.
    pub inputs: Vec<PathBuf>,
    /// The class candidates of the scan, sorted, each once.
    pub candidates: Vec<String>,
    /// The scan sources of the class scan: a dev build scans them again to see if the candidates changed.
    pub sources: Vec<tailwindcss_oxide::PublicSourceEntry>,
    /// Each stylesheet that Tailwind read from disk for the module (the CSS entry too), with its bytes as read. Not
    /// uniwind's artifact, which the run makes in memory from the settings of the app.
    pub read: Vec<(PathBuf, Vec<u8>)>,
}

impl NativeStyles {
    /// Whether a module made now would be this one (dev mode, Review 11 item 2): each stylesheet that it read has the
    /// same bytes on disk, and a scan of its sources gives the same candidates. Then Tailwind and uniwind need not run.
    pub(crate) fn still_current(&self) -> bool {
        is_current(&self.read, &self.candidates, &self.sources)
    }

    /// A copy of what [`NativeStyles::still_current`] compares, for a check with no lock held (plan nb-g40, R6).
    pub(crate) fn inputs_of_current(&self) -> StyleCheck {
        StyleCheck { read: self.read.clone(), candidates: self.candidates.clone(), sources: self.sources.clone() }
    }
}

/// What decides whether a native style module is still current: the stylesheets read with their bytes, the class
/// candidates, and the scan sources.
#[derive(Debug, Clone)]
pub(crate) struct StyleCheck {
    read: Vec<(PathBuf, Vec<u8>)>,
    candidates: Vec<String>,
    sources: Vec<tailwindcss_oxide::PublicSourceEntry>,
}

impl StyleCheck {
    /// As [`NativeStyles::still_current`].
    pub(crate) fn is_current(&self) -> bool {
        is_current(&self.read, &self.candidates, &self.sources)
    }

    /// Whether a change of `path` can change the module: `path` is a stylesheet that Tailwind read for it (an `@import`
    /// target, which is no module of the engine when it has no `.css` name or is outside the scan), or it is below the
    /// base of a scan source that is not negated.
    pub(crate) fn covers(&self, path: &Path) -> bool {
        self.read.iter().any(|(read, _)| read == path)
            || self.sources.iter().any(|source| !source.negated && path.starts_with(&source.base))
    }
}

/// Each stylesheet of `read` has the same bytes on disk, and a scan of `sources` gives `candidates`.
fn is_current(read: &[(PathBuf, Vec<u8>)], candidates: &[String], sources: &[tailwindcss_oxide::PublicSourceEntry]) -> bool {
    read.iter().all(|(path, bytes)| std::fs::read(path).is_ok_and(|now| now == *bytes))
        && crate::tailwind::candidates_of(sources) == candidates
}

impl Uniwind {
    /// The native style module of the CSS entry `entry` (a canonical file of `app`, which is canonical) for
    /// `platform`. With `dev`, the module that the transformer gives in Metro's dev mode: it first requires each
    /// stylesheet that the entry imports from the app.
    ///
    /// # Errors
    ///
    /// uniwind's own `@tailwindcss/node` is missing or not supported, the bundle or the script of uniwind's build code
    /// fails (`BuildError::Uniwind`, `BuildError::BuildScript`), a read is refused, Tailwind fails
    /// (`BuildError::Tailwind`), or the CSS has a shape that uniwind's Lightning CSS cannot read: the error names the
    /// entry, the shape and its rule.
    pub(crate) async fn native_module(
        &self,
        app: &Path,
        entry: &Path,
        platform: Platform,
        mode: StyleMode,
    ) -> Result<NativeStyles, BuildError> {
        let in_entry = |error: BuildError| match error {
            BuildError::Uniwind { reason } => {
                BuildError::Uniwind { reason: format!("the native styles of {}: {reason}", display(app, entry)) }
            }
            other => other,
        };
        let run = UniwindRun::start(self, app, NATIVE_ENTRY, self.native_tailwind_settings()?, CssAstForm::Npm).await.map_err(in_entry)?;
        run.artifact(entry, Some(platform)).map_err(in_entry)?;
        self.module_of(&run, entry, mode).map_err(in_entry)
    }

    /// Steps 2 to 4 of a run whose artifact step ran.
    fn module_of(&self, run: &UniwindRun, entry: &Path, mode: StyleMode) -> Result<NativeStyles, BuildError> {
        let dev = mode != StyleMode::Production;
        let scan = run.scan(entry, None).map_err(|error| with_place(entry, error))?;
        let mut inputs: BTreeSet<PathBuf> = scan.inputs.keys().cloned().collect();
        inputs.extend(scan.scan_dirs.iter().cloned());
        inputs.insert(entry.to_path_buf());
        let requires = if dev { self.stylesheet_requires(entry, &scan.inputs) } else { String::new() };
        let artifact = self.package.join("uniwind.css");
        let artifact = artifact.canonicalize().unwrap_or(artifact);
        let read = scan
            .inputs
            .iter()
            .filter(|(path, (canonical, _))| **path != artifact && *canonical != artifact)
            .map(|(path, (_, bytes))| (path.clone(), bytes.clone()))
            .collect();
        let (candidates, sources) = (scan.candidates.clone(), scan.sources.clone());
        let css = scan.build();
        let code = run.call("uniwind's native styles", "__uniwindNative", css)?;
        let themes = self.stringified_themes();
        // The transformer's `nativeStylesFingerprint`: SHA-256 of the code, a NUL and the themes.
        let mut hash = Sha256::new();
        hash.update(code.as_bytes());
        hash.update(b"\0");
        hash.update(themes.as_bytes());
        let fingerprint: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let accept = if mode == (StyleMode::Dev { hot: true }) { ACCEPT } else { "" };
        let module = format!(
            "{requires}const {{ Uniwind }} = require('uniwind');Uniwind.__reinit(rt => {code}, {themes}, '{fingerprint}');{accept}"
        );
        Ok(NativeStyles { module, warnings: run.warnings(), inputs: inputs.into_iter().collect(), candidates, sources, read })
    }

    /// The first lines of the module in Metro's dev mode (`transformer.ts`): a `require` of each stylesheet that the
    /// compile of `entry` loaded (Tailwind's `onDependency`), sorted by its absolute path as a text, by its path from the
    /// directory of `entry`. Not `entry` itself, not a file of `node_modules`, not uniwind's artifact
    /// (`isImportedStylesheet`).
    fn stylesheet_requires(&self, entry: &Path, inputs: &crate::css::Inputs) -> String {
        let artifact = self.package.join("uniwind.css");
        let artifact = artifact.canonicalize().unwrap_or(artifact);
        let entry_canonical = entry.canonicalize().unwrap_or_else(|_| entry.to_path_buf());
        let mut sheets: Vec<String> = inputs
            .values()
            .map(|(canonical, _)| canonical)
            .filter(|file| **file != entry_canonical && **file != artifact)
            .filter(|file| file.extension().is_some_and(|e| e == "css"))
            .filter(|file| !file.components().any(|c| c.as_os_str() == "node_modules"))
            .map(|file| file.to_string_lossy().into_owned())
            .collect();
        sheets.sort();
        sheets.dedup();
        let base = entry_canonical.parent().unwrap_or(Path::new("/"));
        sheets
            .iter()
            .map(|sheet| {
                let relative = crate::sources::path_from(base, Path::new(sheet));
                let relative = if relative.starts_with("../") { relative } else { format!("./{relative}") };
                format!("require({});", serde_json::Value::String(relative))
            })
            .collect()
    }
}

/// A Tailwind error of the CSS entry `entry` with its place. uniwind's Tailwind compile has no file name (`from`), so its
/// syntax error has no line; when the text of the entry does not parse, the error is a [`BuildError::Css`] with the
/// line and the column of the parser. Any other error (also a syntax error of an imported file) stays as it is.
fn with_place(entry: &Path, error: BuildError) -> BuildError {
    let BuildError::Tailwind { file, reason } = error else { return error };
    let place = std::fs::read_to_string(entry).ok().and_then(|css| {
        let failure = tailwind::css_parser::parse_with_source(&css, Some(&file)).err()?;
        let loc = failure.loc?;
        let start = tailwind::source_maps::LineTable::new(&loc.source.code).find(loc.start);
        Some((start.line, start.column + 1))
    });
    match place {
        Some((line, column)) => BuildError::Css { file, line, column, message: reason },
        None => BuildError::Tailwind { file, reason },
    }
}

impl Uniwind {
    /// uniwind's `stringifiedThemes`: `['light', 'dark', ...]` (the names were checked to be plain identifiers).
    pub(crate) fn stringified_themes(&self) -> String {
        let themes: Vec<String> = self.themes().iter().map(|t| format!("'{t}'")).collect();
        format!("[{}]", themes.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn fixture() -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind");
        assert!(dir.join("node_modules/uniwind").is_dir(), "run `pnpm install --frozen-lockfile` in {}", dir.display());
        dir
    }

    fn expected(file: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-uniwind-expected").join(file);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// A copy (canonical) of the fixture's sources with links to its packages and a copy of uniwind, whose
    /// `uniwind.css` on disk the test may change.
    fn fixture_copy() -> (tempfile::TempDir, PathBuf) {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap().join("app");
        let source = fixture();
        for entry in walkdir::WalkDir::new(&source).into_iter().filter_entry(|e| e.file_name() != "node_modules") {
            let entry = entry.unwrap();
            let target = app.join(entry.path().strip_prefix(&source).unwrap());
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&target).unwrap();
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
        let modules = source.join("node_modules");
        std::fs::create_dir_all(app.join("node_modules/uniwind")).unwrap();
        for entry in std::fs::read_dir(&modules).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name() != "uniwind" {
                std::os::unix::fs::symlink(entry.path(), app.join("node_modules").join(entry.file_name())).unwrap();
            }
        }
        for entry in walkdir::WalkDir::new(modules.join("uniwind")).into_iter().filter_entry(|e| e.file_name() != "node_modules") {
            let entry = entry.unwrap();
            let target = app.join("node_modules/uniwind").join(entry.path().strip_prefix(modules.join("uniwind")).unwrap());
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&target).unwrap();
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
        std::os::unix::fs::symlink(modules.join("uniwind/node_modules"), app.join("node_modules/uniwind/node_modules")).unwrap();
        (dir, app)
    }

    /// The artifact step's result and the module, for a `uniwind.css` on disk with `disk`.
    async fn run_with_disk_artifact(disk: &str) -> (bool, String, String) {
        let (_dir, app) = fixture_copy();
        let uniwind = Uniwind::detect(&app).unwrap().unwrap();
        let artifact = uniwind.package.join("uniwind.css");
        std::fs::write(&artifact, disk).unwrap();
        let entry = app.join("global.css");
        let run =
            UniwindRun::start(&uniwind, &app, NATIVE_ENTRY, uniwind.native_tailwind_settings().unwrap(), CssAstForm::Npm).await.unwrap();
        run.artifact(&entry, Some(Platform::Ios)).unwrap();
        let in_memory = run.host.written.borrow().get(&artifact).cloned();
        let module = uniwind.module_of(&run, &entry, StyleMode::Production).unwrap().module;
        assert_eq!(std::fs::read_to_string(&artifact).unwrap(), disk, "the disk file changed");
        (in_memory.is_some(), in_memory.unwrap_or_default(), module)
    }

    #[tokio::test]
    async fn with_an_equal_artifact_on_disk_uniwind_writes_nothing_and_tailwind_reads_the_disk_file() {
        let fresh = expected("native.uniwind.css");
        let (written, _, module) = run_with_disk_artifact(&fresh).await;
        // The step ran: uniwind wrote nothing, so Tailwind's `@import 'uniwind'` read the file on disk.
        assert!(!written, "uniwind wrote the artifact although the disk file is equal");
        assert!(module == expected("native.ios.js"), "the module differs from Metro's with the artifact read from disk");
    }

    #[tokio::test]
    async fn with_a_stale_artifact_on_disk_uniwind_writes_to_memory_and_tailwind_reads_memory() {
        let stale = expected("native.uniwind.css").replace("@custom-variant sunset (&:where(.sunset, .sunset *));", "");
        let (written, text, module) = run_with_disk_artifact(&stale).await;
        assert!(written, "uniwind did not write the artifact for a stale disk file");
        assert!(text == expected("native.uniwind.css"), "the artifact in memory differs from Metro's");
        assert!(module == expected("native.ios.js"), "the module differs from Metro's");
    }

    /// The rule of the transformer in Metro's dev mode (`transformer.ts`, `isImportedStylesheet`): a `require` of each
    /// stylesheet that the entry imports, by its path from the entry's directory, sorted by its absolute path; not a
    /// stylesheet of `node_modules`, not uniwind's artifact. The rest of the module is the module of production. The
    /// fixture of the Metro reference imports no stylesheet of the app, so this case is here.
    #[tokio::test]
    async fn the_dev_module_requires_each_stylesheet_of_the_app_that_the_entry_imports() {
        let (_dir, app) = fixture_copy();
        std::fs::create_dir_all(app.join("styles")).unwrap();
        std::fs::write(app.join("styles/b-extra.css"), "@import './nested.css';\n@utility gap-extra {\n    gap: 3px;\n}\n").unwrap();
        std::fs::write(app.join("styles/nested.css"), "@utility gap-nested {\n    gap: 4px;\n}\n").unwrap();
        std::fs::write(app.join("a-first.css"), "@utility gap-first {\n    gap: 5px;\n}\n").unwrap();
        let entry = app.join("global.css");
        let css = std::fs::read_to_string(&entry).unwrap();
        let css = css.replacen("@import 'uniwind';", "@import 'uniwind';\n@import './styles/b-extra.css';\n@import './a-first.css';", 1);
        std::fs::write(&entry, css).unwrap();
        let uniwind = Uniwind::detect(&app).unwrap().unwrap();
        let production = uniwind.native_module(&app, &entry, Platform::Ios, StyleMode::Production).await.unwrap();
        let dev = uniwind.native_module(&app, &entry, Platform::Ios, StyleMode::Dev { hot: false }).await.unwrap();
        let requires = r#"require("./a-first.css");require("./styles/b-extra.css");require("./styles/nested.css");"#;
        let head = &dev.module[..dev.module.find("const { Uniwind }").unwrap_or(0)];
        assert_eq!(head, requires);
        assert!(dev.module[head.len()..] == production.module, "after the requires, the dev module is not the module of production");
        for input in [entry.clone(), app.join("styles/nested.css"), app.join("a-first.css"), app.clone()] {
            assert!(dev.inputs.contains(&input), "{} is not an input: {:?}", input.display(), dev.inputs);
        }
    }

    #[test]
    fn the_themes_are_written_as_uniwind_writes_them() {
        let uniwind = Uniwind { package: PathBuf::from("/x"), extra_themes: vec!["ocean".into(), "dark".into(), "sunset".into()] };
        assert_eq!(uniwind.stringified_themes(), "['light', 'dark', 'ocean', 'sunset']");
    }
}
