//! The server build of an app with one package, `notes`: the form that the tests of one module use (plan 4a-2, ruling 17).
//! The code of the package is `packages/notes/server/index.ts`; the package has no entry file when that file does not exist.
#![allow(dead_code, reason = "each test binary that includes this file uses a part of it")]
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildError, Diagnostic, ServerBundle, ServerPackageInput, build_server_bundle_with_files};

/// The module of the package `notes`: what `build_one` built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct One {
    /// The text of `server/notes.js`, then the text of each chunk.
    pub code: String,
    /// The source map of `server/notes.js`.
    pub map: String,
    /// `server_install_script` and other warnings.
    pub warnings: Vec<Diagnostic>,
}

fn one_of(bundle: ServerBundle) -> One {
    let notes = bundle.modules.iter().find(|module| module.file == "server/notes.js").unwrap_or_else(|| {
        panic!("the build has no server/notes.js: {:?}", bundle.modules.iter().map(|m| m.file.as_str()).collect::<Vec<_>>())
    });
    // A literal `import()` makes a chunk of its own: the code of the package is the entry and then its chunks.
    let chunks = bundle.modules.iter().filter(|module| module.file != notes.file).map(|module| module.code.as_str());
    let code = std::iter::once(notes.code.as_str()).chain(chunks).collect::<Vec<_>>().join("\n");
    One { code, map: notes.map.clone(), warnings: bundle.warnings }
}

/// The build of the package `notes` of `app` with the text `fields_module` for its field module, and each file that the
/// build read.
pub async fn build_one_with_files(app: &Path, fields_module: Option<&str>, app_argument: &str) -> (Result<One, BuildError>, Vec<PathBuf>) {
    let dir = app.join("packages/notes");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    let entry = dir.join("server/index.ts").is_file().then_some("server/index.ts");
    let inputs = [ServerPackageInput { name: "notes", dir: &dir, entry, version: "1.0.0", fields_module, seed: None }];
    let (result, files) = build_server_bundle_with_files(app, &inputs, app_argument).await;
    (result.map(one_of), files)
}

/// The build of the package `notes` of `app`, with no check of its field module.
pub async fn build_one(app: &Path) -> Result<One, BuildError> {
    build_one_with_files(app, None, "app").await.0
}

/// As `build_one`, with the text that the field module of `notes` must have.
pub async fn build_one_with(app: &Path, fields_module: &str, app_argument: &str) -> Result<One, BuildError> {
    build_one_with_files(app, Some(fields_module), app_argument).await.0
}
