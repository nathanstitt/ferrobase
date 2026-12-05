//! The output directory of a native build: the launch file (`bundle.js`, or `bundle.hbc` of Hermes
//! bytecode), the assets where React Native and One.Updates look for them (`super::assets`), and the
//! manifest `native.json`, written last. The directory is replaced as a whole with the safe write of the
//! web build (`crate::output::Destination`): a failed or cancelled build, a failed Hermes step too,
//! leaves the last good output as it was.
//!
//! **Bundle id.** SHA-256 over the pipeline version, the version of this crate, the platform, `minify`,
//! the bytecode tag (`plain-js` or [`HERMES_TAG`]), the fingerprint text when there is one, the SHA-256 of the plain
//! JavaScript of the bundle, and the path and SHA-256 of each asset file; the first 20 hex characters.
//! Bytecode is no input, so the id does not depend on the compiler binary of the host. Equal inputs give
//! equal ids; the id depends on no absolute path, no time and no machine.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tracing::Instrument;

use super::hermes::{self, BYTECODE_VERSION, HERMES_TAG, HermesCompiler};
use super::{NativeOptions, Platform, assets::NativeAsset, bundle_native};
use crate::diagnostic::Diagnostic;
use crate::error::{BuildError, io};
use crate::output::{
    Destination, FileEntry, MANIFEST_LIMIT, ManifestError, ManifestReader, PIPELINE_VERSION, digest_tree, hex, put, write_json,
};

/// The `formatVersion` of `native.json` that this crate writes and reads.
pub const NATIVE_FORMAT_VERSION: u32 = 1;

/// The name of the manifest, in the output root.
pub(crate) const NATIVE_MANIFEST_NAME: &str = "native.json";

/// What the launch file of a native bundle is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Bytecode {
    /// Plain JavaScript, `bundle.js`: no bytecode compiler.
    PlainJs,
    /// Hermes bytecode of [`BYTECODE_VERSION`], `bundle.hbc`, from this compiler of [`HERMES_TAG`].
    Hermes(HermesCompiler),
}

impl Bytecode {
    /// The tag that the bundle id takes for this kind of launch file.
    fn tag(&self) -> &'static str {
        match self {
            Bytecode::PlainJs => "plain-js",
            Bytecode::Hermes(_) => HERMES_TAG,
        }
    }

    /// The launch file, in the output root.
    fn launch(&self) -> &'static str {
        match self {
            Bytecode::PlainJs => "bundle.js",
            Bytecode::Hermes(_) => "bundle.hbc",
        }
    }

    /// The bytecode version of the launch file; none for plain JavaScript.
    fn version(&self) -> Option<u32> {
        match self {
            Bytecode::PlainJs => None,
            Bytecode::Hermes(_) => Some(BYTECODE_VERSION),
        }
    }
}

/// Writes the launch file to `path`: the plain JavaScript, or its bytecode. The compiler reads the plain
/// JavaScript from `bundle.js` in a new temporary directory outside the output (deleted after the step),
/// and only the bytecode goes to `path`.
fn write_launch(bytecode: &Bytecode, code: &str, path: &Path) -> Result<(), BuildError> {
    match bytecode {
        Bytecode::PlainJs => std::fs::write(path, code).map_err(io("write", path)),
        Bytecode::Hermes(compiler) => {
            let dir = tempfile::tempdir().map_err(io("create", std::env::temp_dir()))?;
            let js = dir.path().join("bundle.js");
            std::fs::write(&js, code).map_err(io("write", &js))?;
            compile_timed(compiler, &js, path)
        }
    }
}

/// The Hermes step, in a span that records its time.
fn compile_timed(compiler: &HermesCompiler, js: &Path, out: &Path) -> Result<(), BuildError> {
    let span = tracing::info_span!("hermes_compile", duration_ms = tracing::field::Empty);
    let _entered = span.enter();
    let started = std::time::Instant::now();
    let result = hermes::compile(compiler, js, out);
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    result
}

/// The manifest of a native output directory: `native.json`. The fields are in the order of the file,
/// which is the order of their names.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeManifest {
    /// The bundle id: 20 lower-case hex characters (see the module documentation of `native::output`).
    pub bundle_id: String,
    /// The Hermes bytecode version of the launch file; `null` for plain JavaScript.
    pub bytecode_version: Option<u32>,
    /// Every file of the output except `native.json`, by relative path with `/`.
    pub files: BTreeMap<String, FileEntry>,
    /// The fingerprint text that the build got, if any.
    pub fingerprint: Option<String>,
    /// The version of this format: [`NATIVE_FORMAT_VERSION`].
    pub format_version: u32,
    /// The file that the app runs, relative to the output: `bundle.js` or `bundle.hbc`.
    pub launch: String,
    /// The platform: `ios` or `android`.
    pub platform: String,
}

/// The result of [`build_native`].
#[derive(Debug, Clone)]
pub struct NativeOutput {
    /// Every file of the output, `native.json` included, by relative path with `/`, sorted.
    pub files: Vec<String>,
    /// The warnings that did not stop the build, with a stable code each.
    pub warnings: Vec<Diagnostic>,
    /// The manifest that was written to `native.json`.
    pub manifest: NativeManifest,
}

/// The manifest of `dir` when it has a `native.json` of the format that this crate reads.
pub(crate) fn known_native_manifest(dir: &Path) -> Option<NativeManifest> {
    let path = dir.join(NATIVE_MANIFEST_NAME);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MANIFEST_LIMIT {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    if value.get("formatVersion") != Some(&serde_json::json!(NATIVE_FORMAT_VERSION)) {
        return None;
    }
    serde_json::from_value(value).ok()
}

/// Builds the React Native bundle of the app at `app` for `options.platform` into the directory `out`:
/// the launch file (`bundle.js` for [`Bytecode::PlainJs`], `bundle.hbc` for [`Bytecode::Hermes`]), the
/// assets, and `native.json` (see [`NativeManifest`]).
///
/// The build writes into a new directory beside `out`, `native.json` last, and then replaces `out` as a
/// whole, so a failed or cancelled build leaves the last good output as it was. `out` must be absent,
/// empty, or a native build; any other directory (a web build too) is refused. The same app gives the
/// same bytes and the same bundle id, whatever the path of the app or of `out`.
///
/// # Errors
///
/// The errors of the bundle (see the native module), an asset that cannot be registered or two assets
/// with one file name (`BuildError::NativeAsset`), an output directory that is refused or cannot be
/// written (`OutputNotABuild`, `OutputDir`, `Io`), a failed Hermes step (`BuildError::Hermes`), or a
/// cancelled build (`BuildError::Cancelled`).
pub async fn build_native(app: &Path, out: &Path, options: &NativeOptions) -> Result<NativeOutput, BuildError> {
    let span = tracing::info_span!(
        "native_build",
        app = %app.display(),
        platform = options.platform.as_str(),
        duration_ms = tracing::field::Empty,
        warnings = tracing::field::Empty
    );
    let started = std::time::Instant::now();
    let result = build_native_in_span(app, out, options).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(output) = &result {
        span.record("warnings", output.warnings.len());
    }
    result
}

async fn build_native_in_span(app: &Path, out: &Path, options: &NativeOptions) -> Result<NativeOutput, BuildError> {
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    // The destination is refused before any work.
    let destination = Destination::native_output(out, &app)?;
    let bundle = bundle_native(&app, options).await?;
    let launch = options.bytecode.launch();
    let copies = asset_copies(&bundle.assets, options.platform)?;
    // From here on there is no await: the build is not dropped between the staging and the swap. A failed
    // step deletes the stage, so the output stays as it was.
    let stage = destination.stage()?;
    let dir = stage.path();
    write_launch(&options.bytecode, &bundle.code, &dir.join(launch))?;
    for (path, source) in &copies {
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io("create", parent))?;
        }
        std::fs::copy(source, &target).map_err(io("write", &target))?;
    }
    let files = digest_tree(dir)?;
    let manifest = NativeManifest {
        bundle_id: bundle_id(options, &bundle.code, &files, launch),
        bytecode_version: options.bytecode.version(),
        files,
        fingerprint: options.fingerprint.clone(),
        format_version: NATIVE_FORMAT_VERSION,
        launch: launch.to_string(),
        platform: options.platform.as_str().to_string(),
    };
    write_json(&dir.join(NATIVE_MANIFEST_NAME), &manifest)?;
    let mut files: Vec<String> = manifest.files.keys().cloned().collect();
    files.push(NATIVE_MANIFEST_NAME.into());
    files.sort();
    // The last step. The token is asked in the same synchronous section as the swap: a caller that has
    // cancelled has won, and nothing changes.
    if !options.cancel.commit() {
        return Err(BuildError::Cancelled);
    }
    destination.replace(stage)?;
    Ok(NativeOutput { files, warnings: bundle.warnings, manifest })
}

/// The file of each asset scale in the output, with its source. Two assets with one output path (two
/// equal Android resource names) are an error that names both.
fn asset_copies(assets: &[NativeAsset], platform: Platform) -> Result<BTreeMap<String, PathBuf>, BuildError> {
    let mut owners: BTreeMap<String, (&NativeAsset, usize)> = BTreeMap::new();
    for asset in assets {
        for (path, index) in asset.outputs(platform) {
            if let Some((other, other_index)) = owners.get(&path) {
                if other.files[*other_index] == asset.files[index] {
                    continue;
                }
                return Err(BuildError::NativeAsset {
                    file: other.shown[*other_index].clone(),
                    reason: format!(
                        "it and {} have one file name in the {platform} output, {path}; React Native names an asset by its directory and name with only [a-z0-9_] on Android, so rename one of them",
                        asset.shown[index]
                    ),
                });
            }
            owners.insert(path, (asset, index));
        }
    }
    Ok(owners.into_iter().map(|(path, (asset, index))| (path, asset.files[index].clone())).collect())
}

/// The bundle id: see the module documentation. `files` are the files of the output; the launch file is
/// not an input, `code` (the plain JavaScript) is.
fn bundle_id(options: &NativeOptions, code: &str, files: &BTreeMap<String, FileEntry>, launch: &str) -> String {
    let mut hasher = Sha256::new();
    put(&mut hasher, "ferrobase native bundle id");
    put(&mut hasher, &PIPELINE_VERSION.to_string());
    put(&mut hasher, env!("CARGO_PKG_VERSION"));
    put(&mut hasher, options.platform.as_str());
    put(&mut hasher, if options.minify { "minify" } else { "no minify" });
    put(&mut hasher, options.bytecode.tag());
    match &options.fingerprint {
        Some(text) => {
            put(&mut hasher, "fingerprint");
            put(&mut hasher, text);
        }
        None => put(&mut hasher, "no fingerprint"),
    }
    put(&mut hasher, &hex(&Sha256::digest(code.as_bytes())));
    let assets: Vec<(&String, &FileEntry)> = files.iter().filter(|(path, _)| path.as_str() != launch).collect();
    put(&mut hasher, &assets.len().to_string());
    for (path, entry) in assets {
        put(&mut hasher, path);
        put(&mut hasher, &entry.sha256);
    }
    hex(&hasher.finalize())[..20].to_string()
}

/// Reads `<dir>/native.json` and verifies the directory against it.
///
/// The checks: the manifest has the keys of [`NativeManifest`] and no other, and a `formatVersion` that
/// this version reads; the platform is `ios` or `android`; the bundle id has 20 lower-case hex
/// characters; every path is a clean relative path below the directory; the launch file is listed; every
/// listed file exists, is a regular file with no symlink above it, and has the listed size and SHA-256;
/// and no other file is in the directory. A web build (with `build.json` and no `native.json`) is
/// refused. Every error names the file.
///
/// # Errors
///
/// See [`ManifestError`].
pub fn read_native_manifest(dir: &Path) -> Result<NativeManifest, ManifestError> {
    let reader = ManifestReader { dir, name: NATIVE_MANIFEST_NAME };
    let manifest: NativeManifest = reader.parse(NATIVE_FORMAT_VERSION)?;
    let invalid = |reason: String| ManifestError::Invalid { manifest: NATIVE_MANIFEST_NAME, reason };
    if manifest.platform.parse::<Platform>().is_err() {
        return Err(invalid(format!("the platform {:?} is not ios or android", manifest.platform)));
    }
    if manifest.bundle_id.len() != 20 || !manifest.bundle_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(invalid(format!("the bundle id {:?} is not 20 lower-case hex characters", manifest.bundle_id)));
    }
    reader.check_files(&manifest.files)?;
    reader.listed(&manifest.files, &manifest.launch, "the launch file")?;
    reader.verify(&manifest.files)?;
    Ok(manifest)
}
