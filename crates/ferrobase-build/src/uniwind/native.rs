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
use std::path::Path;

use sha2::{Digest as _, Sha256};

use super::{CssAstForm, Uniwind, UniwindRun};
use crate::{error::BuildError, native::Platform, sources::display};

/// The entry script of the native run: the artifact step, then uniwind's native style compiler (`__uniwindNative`).
const NATIVE_ENTRY: &str = include_str!("native_entry.js");

/// uniwind's native style module of a CSS entry, and uniwind's console lines.
#[derive(Debug)]
pub(crate) struct NativeStyles {
    /// The JavaScript module that the CSS entry becomes.
    pub module: String,
    /// One line for each console line of uniwind's build code.
    pub warnings: Vec<String>,
}

impl Uniwind {
    /// The native style module of the CSS entry `entry` (a canonical file of `app`, which is canonical) for
    /// `platform`.
    ///
    /// # Errors
    ///
    /// uniwind's own `@tailwindcss/node` is missing or not supported, the bundle or the script of uniwind's build code
    /// fails (`BuildError::Uniwind`, `BuildError::BuildScript`), a read is refused, Tailwind fails
    /// (`BuildError::Tailwind`), or the CSS has a shape that uniwind's Lightning CSS cannot read: the error names the
    /// entry, the shape and its rule.
    pub(crate) async fn native_module(&self, app: &Path, entry: &Path, platform: Platform) -> Result<NativeStyles, BuildError> {
        let in_entry = |error: BuildError| match error {
            BuildError::Uniwind { reason } => {
                BuildError::Uniwind { reason: format!("the native styles of {}: {reason}", display(app, entry)) }
            }
            other => other,
        };
        let run = UniwindRun::start(self, app, NATIVE_ENTRY, self.native_tailwind_settings()?, CssAstForm::Npm).await.map_err(in_entry)?;
        run.artifact(entry, Some(platform)).map_err(in_entry)?;
        self.module_of(&run, entry).map_err(in_entry)
    }

    /// Steps 2 to 4 of a run whose artifact step ran.
    fn module_of(&self, run: &UniwindRun, entry: &Path) -> Result<NativeStyles, BuildError> {
        let css = run.tailwind(entry, None)?;
        let code = run.call("uniwind's native styles", "__uniwindNative", css)?;
        let themes = self.stringified_themes();
        // The transformer's `nativeStylesFingerprint`: SHA-256 of the code, a NUL and the themes.
        let mut hash = Sha256::new();
        hash.update(code.as_bytes());
        hash.update(b"\0");
        hash.update(themes.as_bytes());
        let fingerprint: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let module = format!("const {{ Uniwind }} = require('uniwind');Uniwind.__reinit(rt => {code}, {themes}, '{fingerprint}');");
        Ok(NativeStyles { module, warnings: run.warnings() })
    }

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
        let dir = tempfile::tempdir().unwrap();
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
        let module = uniwind.module_of(&run, &entry).unwrap().module;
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

    #[test]
    fn the_themes_are_written_as_uniwind_writes_them() {
        let uniwind = Uniwind { package: PathBuf::from("/x"), extra_themes: vec!["ocean".into(), "dark".into(), "sunset".into()] };
        assert_eq!(uniwind.stringified_themes(), "['light', 'dark', 'ocean', 'sunset']");
    }
}
