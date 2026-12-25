//! The output directory of a native build: the launch file (`bundle.js`, or `bundle.hbc` of Hermes
//! bytecode), the assets where React Native and One.Updates look for them (`super::assets`), and the
//! manifest `native.json`, written last. The directory is replaced as a whole with the safe write of the
//! web build (`crate::output::Destination`): a failed or cancelled build, a failed Hermes step too,
//! leaves the last good output as it was.
//!
//! **Bundle id.** SHA-256 over the pipeline version, the version of this crate, the platform, `minify`,
//! the bytecode tag (`plain-js` or [`HERMES_TAG`]), the React Compiler text (`no react compiler`, or the
//! compiler's name, version and options: see `ReactCompilerReport::id_text`), the fingerprint text when there is one,
//! the native modules of the packages when there are any (the name `native-modules` and the names joined by `,`),
//! the SHA-256 of the plain JavaScript of the bundle, and the path and SHA-256 of each asset file; the first 20 hex characters.
//! Bytecode is no input, so the id does not depend on the compiler binary of the host. Equal inputs give
//! equal ids; the id depends on no absolute path, no time and no machine.
//!
//! **Known bytecode.** The build computes the bundle id before it writes the launch file. With Hermes, when
//! `NativeOptions::known_bytecode` has a file of that id, the build copies it and runs no compiler (see
//! [`KnownBytecode`]).
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tracing::Instrument;

use super::hermes::{self, BYTECODE_VERSION, HERMES_TAG, HermesCompiler};
use super::{
    NativeFingerprint, NativeOptions, Platform,
    assets::{NativeAsset, android_name_problem},
    bundle_native,
};
use crate::diagnostic::Diagnostic;
use crate::error::{BuildError, Collected, FailedBuild, io};
use crate::output::{
    Destination, FileEntry, MANIFEST_LIMIT, ManifestError, ManifestReader, PIPELINE_VERSION, digest_file, digest_tree, hex, put, write_json,
};
use crate::react_compiler::{Build, ReactCompilerReport};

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

/// The bytecode of a bundle that was compiled before, by its bundle id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownBytecode {
    /// The bundle id of the build that compiled the file.
    pub bundle_id: String,
    /// The bytecode file.
    pub file: PathBuf,
    /// The size and the SHA-256 that the file must have (its entry in the `native.json` of that build).
    pub entry: FileEntry,
}

/// Writes the launch file to `path`: the plain JavaScript, or its bytecode, and tells whether the bytecode is a copy
/// of a [`KnownBytecode`] file of `bundle_id`. The compiler reads the plain JavaScript from `bundle.js` in a second
/// directory beside the output (`destination.stage()`, deleted after the step, and removed by the next build's
/// leftover cleanup if the process dies), and only the bytecode goes to `path`.
///
/// A known file is used only when its copy has the size and the SHA-256 of its entry, bytecode version
/// [`BYTECODE_VERSION`], and in its header the source hash of this build's plain JavaScript (Hermes writes the SHA-1
/// of its input at bytes 12 to 31): so a file of another bundle, given under this bundle id, is not used. Each known
/// file of the id is tried in order. Else the build logs why for each and compiles.
async fn write_launch(
    destination: &Destination,
    options: &NativeOptions,
    bundle_id: &str,
    code: &str,
    path: &Path,
) -> Result<bool, BuildError> {
    match &options.bytecode {
        Bytecode::PlainJs => std::fs::write(path, code).map_err(io("write", path)).map(|()| false),
        Bytecode::Hermes(compiler) => {
            let source_hash: [u8; 20] = sha1::Sha1::digest(code.as_bytes()).into();
            for known in options.known_bytecode.iter().filter(|known| known.bundle_id == bundle_id) {
                match copy_known(known, &source_hash, path) {
                    Ok(()) => {
                        tracing::info!(bundle_id, "bytecode reused");
                        return Ok(true);
                    }
                    Err(reason) => {
                        tracing::warn!(bundle_id, file = %known.file.display(), %reason, "known bytecode is not usable");
                        // The compiler writes the file again; a part copy must not stay if it does not start.
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
            let work = destination.stage()?;
            let js = work.path().join("bundle.js");
            std::fs::write(&js, code).map_err(io("write", &js))?;
            compile_timed(compiler, &js, path, options).await.map(|()| false)
        }
    }
}

/// Copies the known bytecode to `path` and checks the copy (its entry, its bytecode version, and `source_hash`, the
/// SHA-1 of this build's plain JavaScript, in its header), or gives the reason why it is not usable.
fn copy_known(known: &KnownBytecode, source_hash: &[u8; 20], path: &Path) -> Result<(), String> {
    std::fs::copy(&known.file, path).map_err(|error| format!("cannot copy it: {error}"))?;
    let copy = digest_file(path).map_err(|error| format!("cannot read the copy: {error}"))?;
    if copy != known.entry {
        return Err(format!(
            "it has {} bytes and the SHA-256 {}, not {} bytes and {}",
            copy.bytes, copy.sha256, known.entry.bytes, known.entry.sha256
        ));
    }
    match hermes::bytecode_version(path) {
        Ok(BYTECODE_VERSION) => {}
        Ok(version) => return Err(format!("it has bytecode version {version}, not {BYTECODE_VERSION}")),
        Err(error) => return Err(error.to_string()),
    }
    let bytes = std::fs::read(path).map_err(|error| format!("cannot read the copy: {error}"))?;
    if bytes.get(12..32) != Some(&source_hash[..]) {
        return Err("its source hash is not the SHA-1 of this build's plain JavaScript: it is the bytecode of another bundle".into());
    }
    Ok(())
}

/// The Hermes step, in a span that records its time.
async fn compile_timed(compiler: &HermesCompiler, js: &Path, out: &Path, options: &NativeOptions) -> Result<(), BuildError> {
    let span = tracing::info_span!("hermes_compile", duration_ms = tracing::field::Empty);
    let started = std::time::Instant::now();
    let result = hermes::compile(compiler, js, out, &options.cancel).instrument(span.clone()).await;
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
    /// iOS: the link set of the bundle (One's feature groups and SDK frameworks that its JavaScript uses;
    /// `native::link_set`). Absent for Android.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ios_link_set: Option<super::link_set::IosLinkSet>,
    /// The file that the app runs, relative to the output: `bundle.js` or `bundle.hbc`.
    pub launch: String,
    /// The native modules that the packages of the set need (spec 14.3), sorted; absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_modules: Vec<String>,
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
    /// What React Compiler did in the build (the same form as `WebOutput::react_compiler`).
    pub react_compiler: ReactCompilerReport,
    /// True when the launch file is a copy of a `known_bytecode` file.
    pub bytecode_reused: bool,
}

/// The manifest of `dir` when it has a `native.json` of the format that this crate reads.
pub(crate) fn known_native_manifest(dir: &Path) -> Option<NativeManifest> {
    let path = dir.join(NATIVE_MANIFEST_NAME);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MANIFEST_LIMIT {
        return None;
    }
    let value: serde_json::Value = ferrobase_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    if value.get("formatVersion") != Some(&serde_json::json!(NATIVE_FORMAT_VERSION)) {
        return None;
    }
    ferrobase_json::from_value(value).ok()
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
    build_native_with_report(app, out, options).await.map_err(|failed| failed.error)
}

/// [`build_native`], and on a failure also the warnings and the React Compiler report that the build had before the
/// error ([`FailedBuild`]): a bundle run or a Hermes step that fails after the compiler ran keeps the compiler's
/// report.
///
/// # Errors
///
/// As [`build_native`].
pub async fn build_native_with_report(app: &Path, out: &Path, options: &NativeOptions) -> Result<NativeOutput, Box<FailedBuild>> {
    let span = tracing::info_span!(
        "native_build",
        app = %app.display(),
        platform = options.platform.as_str(),
        duration_ms = tracing::field::Empty,
        warnings = tracing::field::Empty
    );
    let started = std::time::Instant::now();
    let mut collected = Collected::default();
    let result = build_native_in_span(app, out, options, &mut collected).instrument(span.clone()).await;
    span.record("duration_ms", u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if let Ok(output) = &result {
        span.record("warnings", output.warnings.len());
    }
    result.map_err(|error| collected.fail(error))
}

async fn build_native_in_span(
    app: &Path,
    out: &Path,
    options: &NativeOptions,
    collected: &mut Collected,
) -> Result<NativeOutput, BuildError> {
    let app = app.canonicalize().map_err(|source| BuildError::AppDir { path: app.to_path_buf(), source })?;
    // The destination is refused before any work; `bundle_native` refuses the cache first.
    let destination = Destination::native_output(out, &app)?;
    let bundle = bundle_native(&app, options, &[out], collected).await?;
    let fingerprint = bundle_fingerprint(&app, options, bundle.ios_link_set.as_ref())?;
    let launch = options.bytecode.launch();
    let copies = asset_copies(&bundle.assets, options.platform)?;
    // A failed step deletes the stage, so the output stays as it was. The one await from here on is the
    // Hermes step: when the build future is dropped there, the guards delete the stage and the plain
    // JavaScript, and the compiler is killed. The swap itself is in one synchronous section.
    let stage = destination.stage()?;
    let dir = stage.path();
    for (path, source) in &copies {
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io("create", parent))?;
        }
        std::fs::copy(source, &target).map_err(io("write", &target))?;
    }
    // The bundle id comes before the launch file, which is no input of it: a known bundle id gives its bytecode.
    let mut files = digest_tree(dir)?;
    let id = bundle_id(
        options,
        fingerprint.as_deref(),
        &bundle.react_compiler.id_text(Build::Native),
        &bundle.native_modules,
        &bundle.code,
        &files,
        launch,
    );
    let launch_path = dir.join(launch);
    let bytecode_reused = write_launch(&destination, options, &id, &bundle.code, &launch_path).await?;
    files.insert(launch.to_string(), digest_file(&launch_path).map_err(io("read", &launch_path))?);
    let manifest = NativeManifest {
        bundle_id: id,
        bytecode_version: options.bytecode.version(),
        files,
        fingerprint,
        format_version: NATIVE_FORMAT_VERSION,
        ios_link_set: bundle.ios_link_set.clone(),
        launch: launch.to_string(),
        native_modules: bundle.native_modules.clone(),
        platform: options.platform.as_str().to_string(),
    };
    // A build with a fingerprint is an update: one that breaks the grammar of the update id fails here, before the
    // swap, so the last good output stays.
    if manifest.fingerprint.is_some() {
        super::update::update_manifest(&manifest).map_err(BuildError::Update)?;
    }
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
    Ok(NativeOutput {
        files,
        warnings: std::mem::take(&mut collected.warnings),
        manifest,
        react_compiler: bundle.react_compiler,
        bytecode_reused,
    })
}

/// The fingerprint of the build, after the bundle (`link_set` is the bundle's iOS link set; none for Android).
///
/// An iOS build with a given fingerprint is an update of the binaries of that value: the value must be the fingerprint
/// of the app's native tree with the link set of this bundle (spec F18). So a bundle that uses a group that the binary
/// does not link is refused here, before any file is written. [`NativeFingerprint::OfApp`] is that computed value (for
/// Android, the fingerprint of the app), so it needs no `ios/one-link-set.json`.
///
/// # Errors
///
/// A [`BuildError::FingerprintMismatch`], or the error of [`crate::fingerprint::update_fingerprint`] or
/// [`crate::fingerprint::fingerprint`].
fn bundle_fingerprint(
    app: &Path,
    options: &NativeOptions,
    link_set: Option<&super::link_set::IosLinkSet>,
) -> Result<Option<String>, BuildError> {
    let computed = || match link_set {
        Some(link_set) => crate::fingerprint::update_fingerprint(app, options.platform, BYTECODE_VERSION, link_set),
        None => crate::fingerprint::fingerprint(app, options.platform, BYTECODE_VERSION),
    };
    match &options.fingerprint {
        None => Ok(None),
        Some(NativeFingerprint::OfApp) => computed().map(|found| Some(found.value)),
        Some(NativeFingerprint::Given(given)) => {
            let Some(link_set) = link_set else { return Ok(Some(given.clone())) };
            let computed = computed()?;
            if computed.value == *given {
                return Ok(Some(given.clone()));
            }
            Err(BuildError::FingerprintMismatch { given: given.clone(), computed: computed.value, link_set: link_set.fingerprint_line() })
        }
    }
}

/// The file of each asset scale in the output, with its source.
///
/// # Errors
///
/// A [`BuildError::NativeAsset`] that names both files for two assets with one output path, also when
/// the paths differ only by letter case (one file on a case-insensitive file system, and the manifest
/// reader refuses such a pair); on Android, for two assets with one resource (type `drawable` or `raw`,
/// and name: `a.png` and `a.jpg` are one resource for aapt2, and React Native finds an embedded asset by
/// its name only), and for a resource name that Android refuses (`assets::android_name_problem`).
fn asset_copies(assets: &[NativeAsset], platform: Platform) -> Result<BTreeMap<String, PathBuf>, BuildError> {
    let conflict = |first: &str, second: &str, what: String| BuildError::NativeAsset {
        file: first.to_string(),
        reason: format!("it and {second} have one {what} in the {platform} output; rename one of them"),
    };
    let same_asset = |a: &NativeAsset, b: &NativeAsset| (&a.dir, &a.name, &a.kind) == (&b.dir, &b.name, &b.kind);
    if platform == Platform::Android {
        let mut resources: BTreeMap<(&'static str, String), &NativeAsset> = BTreeMap::new();
        for asset in assets {
            let (kind, name) = asset.android_resource();
            if let Some(problem) = android_name_problem(&name) {
                return Err(BuildError::NativeAsset { file: asset.shown[0].clone(), reason: problem });
            }
            if let Some(other) = resources.get(&(kind, name.clone()))
                && !same_asset(other, asset)
            {
                return Err(conflict(&other.shown[0], &asset.shown[0], format!("Android resource, {kind}/{name}")));
            }
            resources.insert((kind, name), asset);
        }
    }
    let mut owners: BTreeMap<String, (&NativeAsset, usize)> = BTreeMap::new();
    let mut folded: BTreeMap<String, (&NativeAsset, usize)> = BTreeMap::new();
    for asset in assets {
        for (path, index) in asset.outputs(platform) {
            if let Some((other, other_index)) = folded.get(&path.to_lowercase()) {
                if other.files[*other_index] == asset.files[index] {
                    continue;
                }
                return Err(conflict(
                    &other.shown[*other_index],
                    &asset.shown[index],
                    format!("file name (when letter case does not count), {path}"),
                ));
            }
            folded.insert(path.to_lowercase(), (asset, index));
            owners.insert(path, (asset, index));
        }
    }
    Ok(owners.into_iter().map(|(path, (asset, index))| (path, asset.files[index].clone())).collect())
}

/// The bundle id: see the module documentation. `fingerprint` is the fingerprint text of the build. `files` are the
/// files of the output; the launch file is not an input, `code` (the plain JavaScript) is. `react_compiler` is the
/// React Compiler text of the build. `native_modules` (sorted) is an input only when it is not empty, so a build with
/// no native module keeps its id.
fn bundle_id(
    options: &NativeOptions,
    fingerprint: Option<&str>,
    react_compiler: &str,
    native_modules: &[String],
    code: &str,
    files: &BTreeMap<String, FileEntry>,
    launch: &str,
) -> String {
    let mut hasher = Sha256::new();
    put(&mut hasher, "ferrobase native bundle id");
    put(&mut hasher, &PIPELINE_VERSION.to_string());
    put(&mut hasher, env!("CARGO_PKG_VERSION"));
    put(&mut hasher, options.platform.as_str());
    put(&mut hasher, if options.minify { "minify" } else { "no minify" });
    put(&mut hasher, options.bytecode.tag());
    put(&mut hasher, react_compiler);
    match fingerprint {
        Some(text) => {
            put(&mut hasher, "fingerprint");
            put(&mut hasher, text);
        }
        None => put(&mut hasher, "no fingerprint"),
    }
    if !native_modules.is_empty() {
        put(&mut hasher, "native-modules");
        put(&mut hasher, &native_modules.join(","));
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
    read_native_manifest_allowing(dir, &[])
}

/// [`read_native_manifest`], with the regular files `extra` (names directly in `dir`, such as the `manifest.json` of
/// an update in the store) permitted beside the listed files. A file of such a name below a subdirectory is not
/// permitted.
///
/// # Errors
///
/// See [`ManifestError`].
pub fn read_native_manifest_allowing(dir: &Path, extra: &[&str]) -> Result<NativeManifest, ManifestError> {
    let invalid = |reason: String| ManifestError::Invalid { manifest: NATIVE_MANIFEST_NAME, reason };
    // An extra file is a plain name directly in the directory.
    if let Some(name) = extra.iter().find(|name| matches!(**name, "" | "." | "..") || name.contains(['/', '\\'])) {
        return Err(invalid(format!("the extra file {name:?} is not a plain file name")));
    }
    let reader = ManifestReader { dir, name: NATIVE_MANIFEST_NAME };
    let manifest: NativeManifest = reader.parse(NATIVE_FORMAT_VERSION)?;
    if manifest.platform.parse::<Platform>().is_err() {
        return Err(invalid(format!("the platform {:?} is not ios or android", manifest.platform)));
    }
    if manifest.bundle_id.len() != 20 || !manifest.bundle_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(invalid(format!("the bundle id {:?} is not 20 lower-case hex characters", manifest.bundle_id)));
    }
    reader.check_files(&manifest.files)?;
    reader.listed(&manifest.files, &manifest.launch, "the launch file")?;
    reader.verify(&manifest.files, extra)?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{env::BuildEnv, output::Cancel};

    fn options() -> NativeOptions {
        NativeOptions {
            platform: Platform::Ios,
            minify: false,
            bytecode: Bytecode::PlainJs,
            fingerprint: None,
            env: BuildEnv::new(),
            cancel: Cancel::new(),
            react_compiler: crate::output::ReactCompiler::FromApp,
            cache: None,
            watch: crate::CompileWatch::default(),
            known_bytecode: Vec::new(),
            schema_version: None,
        }
    }

    fn asset(dir: &str, name: &str, kind: &str) -> NativeAsset {
        NativeAsset {
            dir: dir.into(),
            name: name.into(),
            kind: kind.into(),
            scales: vec![1.0],
            files: vec![PathBuf::from(format!("/src/{dir}/{name}.{kind}"))],
            shown: vec![format!("{dir}/{name}.{kind}")],
            source_dir: PathBuf::from(format!("/src/{dir}")),
        }
    }

    fn entry(sha: char) -> FileEntry {
        FileEntry { bytes: 1, sha256: sha.to_string().repeat(64) }
    }

    #[test]
    fn the_asset_files_are_an_input_of_the_id_besides_the_code() {
        // Every asset module carries the hash of its copied files, so in a build the code changes with
        // them; the id takes the files as an input of their own all the same.
        let code = "the same plain JavaScript";
        let files = |sha| BTreeMap::from([("bundle.js".to_string(), entry('0')), ("assets/a.png".to_string(), entry(sha))]);
        let id = |files: &BTreeMap<String, FileEntry>| bundle_id(&options(), None, "no react compiler", &[], code, files, "bundle.js");
        assert_ne!(id(&files('a')), id(&files('b')));
        let renamed = BTreeMap::from([("bundle.js".to_string(), entry('0')), ("assets/b.png".to_string(), entry('a'))]);
        assert_ne!(id(&files('a')), id(&renamed));
        // The launch file is no input: the bytecode of one source must not change the id.
        let launch = BTreeMap::from([("bundle.js".to_string(), entry('9')), ("assets/a.png".to_string(), entry('a'))]);
        assert_eq!(id(&files('a')), id(&launch));
    }

    #[test]
    fn the_react_compiler_text_is_an_input_of_the_id() {
        let files = BTreeMap::new();
        let id = |text: &str| bundle_id(&options(), None, text, &[], "code", &files, "bundle.js");
        let on = crate::react_compiler::ReactCompilerReport { state: "on".into(), ..Default::default() };
        let off = crate::react_compiler::off_report("off (option)");
        assert_ne!(id(&on.id_text(Build::Native)), id(&off.id_text(Build::Native)));
        assert_eq!(id(&off.id_text(Build::Native)), id(&crate::react_compiler::off_report("off (package.json)").id_text(Build::Native)));
        // The native step's options are its own (no function outlining): its text is not the web text. Both read JSX in
        // `.js` and write the worklet directives before the compiler.
        let native = on.id_text(Build::Native);
        assert!(native.ends_with(" jsx-in-js=on outlining=off worklet-directives=on"), "{native}");
        let web = on.id_text(Build::Web);
        assert!(web.ends_with(" jsx-in-js=on outlining=on worklet-directives=on"), "{web}");
        assert_ne!(id(&on.id_text(Build::Native)), id(&on.id_text(Build::Web)));
    }

    #[test]
    fn no_fingerprint_and_an_empty_fingerprint_are_two_ids() {
        let files = BTreeMap::new();
        let id = |fingerprint| bundle_id(&options(), fingerprint, "no react compiler", &[], "code", &files, "bundle.js");
        assert_ne!(id(None), id(Some("")));
        assert_ne!(id(Some("")), id(Some("no fingerprint")));
    }

    #[test]
    fn two_output_paths_that_differ_only_by_case_are_an_error_on_both_platforms() {
        // iOS keeps the directory and the name as they are.
        let error = asset_copies(&[asset("lib/Img", "x", "png"), asset("lib/img", "x", "png")], Platform::Ios).unwrap_err();
        assert_eq!(error.code(), "native_asset");
        assert!(error.to_string().contains("lib/Img/x.png") && error.to_string().contains("lib/img/x.png"), "{error}");
        // Android: the type keeps its case (`MP3` and `mp3` are both raw files).
        let error = asset_copies(&[asset("lib", "s", "MP3"), asset("lib", "s", "mp3")], Platform::Android).unwrap_err();
        assert_eq!(error.code(), "native_asset");
        // Different names are no conflict.
        asset_copies(&[asset("lib", "x", "png"), asset("lib", "y", "png")], Platform::Ios).unwrap();
    }

    #[test]
    fn the_scales_of_one_asset_share_one_android_name() {
        let mut icon = asset("lib", "icon", "png");
        icon.scales = vec![1.0, 2.0, 3.0];
        icon.files = vec!["/s/icon.png".into(), "/s/icon@2x.png".into(), "/s/icon@3x.png".into()];
        icon.shown = vec!["lib/icon.png".into(), "lib/icon@2x.png".into(), "lib/icon@3x.png".into()];
        let copies = asset_copies(&[icon], Platform::Android).unwrap();
        assert_eq!(copies.len(), 3);
        // Another asset with that name in another density is still a conflict.
        let mut big = asset("lib", "icon", "jpg");
        big.scales = vec![4.0];
        let mut icon = asset("lib", "icon", "png");
        icon.scales = vec![2.0];
        assert!(asset_copies(&[icon, big], Platform::Android).is_err());
    }
}
