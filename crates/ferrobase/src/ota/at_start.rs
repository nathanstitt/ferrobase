//! The release of `serve` at start (spec section 9, steps 1 to 4): build the native bundle of each platform of
//! `--native` (or take the `--prebuilt-native` directory of the platform), import it into the update store and release
//! it, with the source `serve`, in one change of the store. A package operation of `serve` (plan 4c, Task 14) uses the
//! two halves: [`build_native_for`] in its step 3 and [`release_built`] in its step 7.
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use ferrobase_build::{
    BuildError, Bytecode, Cancel, CompileWatch, NativeFingerprint, NativeOptions, Platform, ReactCompiler, read_native_manifest,
};

use super::{Channel, OtaError, PlainJs, Source, Store};
use crate::NativeServe;
use crate::build_command::printable;
use crate::hermesc::{self, NO_COMPILER};

/// An [`OtaError`] as the error of a start: its code and its message.
fn start_error(what: &str, error: &OtaError) -> anyhow::Error {
    anyhow::anyhow!("{what} ({}): {error}", error.code())
}

/// The fingerprint that the app gives a bundle of `platform` with the link set of `manifest` (iOS) — the value of a
/// `serve --native` build of the bundle — or the reason that it cannot be computed.
pub(crate) fn app_fingerprint(app: &Path, platform: Platform, manifest: &ferrobase_build::NativeManifest) -> Result<String, BuildError> {
    let version = ferrobase_build::BYTECODE_VERSION;
    match (platform, &manifest.ios_link_set) {
        (Platform::Ios, Some(set)) => ferrobase_build::update_fingerprint(app, platform, version, set),
        _ => ferrobase_build::fingerprint(app, platform, version),
    }
    .map(|found| found.value)
}

/// Review of Task 15, item 2: one `warn` line when a `--prebuilt-native` bundle has another fingerprint than the app of
/// this server gives such a bundle (a bundle of an older native tree, or of another app): binaries of the app then get
/// no update from it. The release goes on.
fn warn_of_another_fingerprint(app: &Path, dir: &Path, platform: Platform, manifest: &ferrobase_build::NativeManifest) {
    let given = manifest.fingerprint.as_deref().unwrap_or("none");
    match app_fingerprint(app, platform, manifest) {
        Ok(own) if own == given => {}
        Ok(own) => tracing::warn!(
            %platform,
            prebuilt = given,
            app = %own,
            "ota: the prebuilt {platform} bundle in {} has the fingerprint {given}, and this app's {platform} binary has {own}: the binaries of this app get no update from it",
            dir.display()
        ),
        Err(error) => tracing::warn!(
            %platform,
            prebuilt = given,
            code = error.code(),
            reason = %printable(&error.to_string()),
            "ota: the fingerprint of this app's {platform} binary is not known, so the prebuilt bundle in {} (fingerprint {given}) is not compared with it",
            dir.display()
        ),
    }
}

/// Review of Task 15, item 2: the text of a stop for an iOS bundle whose fingerprint has no record, when the app's
/// `ios/one-link-set.json` (what the binary links) is another set than the bundle's: the bundle's fingerprint is then
/// no binary's, so the text names the binary's fingerprint and the bundle's and says to build one of them again, not
/// to register a record under the bundle's value. None when the file is absent, does not read, or is the bundle's set.
fn link_set_file_differs(app: &Path, dir: &Path, bundle_fingerprint: &str) -> Option<String> {
    let used = read_native_manifest(dir).ok()?.ios_link_set?;
    let catalog = ferrobase_build::app_link_catalog(app).ok()??;
    let linked = ferrobase_build::app_ios_link_set(app, &catalog).ok()?;
    if linked == used {
        return None;
    }
    let binary = ferrobase_build::fingerprint(app, Platform::Ios, ferrobase_build::BYTECODE_VERSION).ok()?.value;
    let shown = |set: &ferrobase_build::IosLinkSet| ferrobase_build::LinkedSet::Set(set.clone()).to_json();
    Some(format!(
        "the bundle uses the link set {} and has the fingerprint {bundle_fingerprint}; the app's ios/one-link-set.json says that its binary links {}, so the binary has the fingerprint {binary}. No binary has the fingerprint {bundle_fingerprint}: build the binary again (`one prebuild --platform ios`, then the binary build, and register its record), or change the app's code back so that the bundle uses what the binary links",
        shown(&used),
        shown(&linked)
    ))
}

/// Steps 1 to 4 of section 9: builds or reads the bundle of each platform, imports it and releases it (source `serve`)
/// to the channel of `native` (`production` when none). `now` is the release time in seconds since 1970.
///
/// Each `--prebuilt-native` directory must verify (`read_native_manifest`), and only one may name a platform. Each
/// platform of `--native` with no such directory is built into `<data>/native/<platform>` with the compiler that the
/// binary embeds (installed in `<data>/hermes`), the fingerprint that the build computes after the bundle (for iOS with
/// the bundle's own link set, so the app needs no `ios/one-link-set.json`), the environment of the process, the React
/// Compiler cache `<data>/cache`, and the bytecode of the store's updates of the platform (a bundle id that the store
/// has runs no Hermes step): [`build_native_for`]. Each warning of a build is one `warn` line. Then each bundle goes
/// through [`release_built`] ([`Store::import_and_release`]), which checks an iOS update against the link-set record of
/// its fingerprint. A store
/// that is damaged (`ota_store_invalid`) is one `ERROR` line for the bundle, which is not released, and the start goes
/// on (review of Task 14, item 2); the result then has no entry for that platform.
///
/// # Errors
///
/// A prebuilt directory that does not verify (`ota_bundle_invalid`, with the directory and the reason), two prebuilt
/// directories of one platform, a binary with no compiler, a failed build (its code and message), or another error of
/// the import or the release (`ios_link_set_missing`, `ios_group_not_linked`, `plain_js_refused`, …).
///
/// `inputs`: the data directory, and what the caller loaded already for each build: the manifest `server` entries of the
/// app's packages (the guard), the client parts of the packages (ruling 2), the map of the imports between packages,
/// and the schema version of this server, which each bundle that this start builds defines for its client (a prebuilt
/// directory has what its builder gave).
pub async fn release_at_start(
    app: &Path,
    inputs: NativeBuildInputs<'_>,
    native: &NativeServe,
    now: u64,
) -> anyhow::Result<Vec<StartUpdate>> {
    let data = inputs.data;
    let channel = native.channel.clone().unwrap_or_else(Channel::production);
    let plain_js = if native.allow_plain_js { PlainJs::Allow } else { PlainJs::Refuse };
    let store = Store::open(data);
    let mut bundles: Vec<(Platform, PathBuf)> = Vec::new();
    for dir in &native.prebuilt {
        let manifest = read_native_manifest(dir).map_err(|error| {
            start_error("a prebuilt native directory", &OtaError::BundleInvalid { dir: dir.clone(), reason: error.to_string() })
        })?;
        let platform: Platform = manifest
            .platform
            .parse()
            .map_err(|reason| start_error("a prebuilt native directory", &OtaError::BundleInvalid { dir: dir.clone(), reason }))?;
        if let Some((_, other)) = bundles.iter().find(|(known, _)| *known == platform) {
            bail!(
                "the prebuilt native directories {} and {} are both bundles of {platform}: give one directory for each platform",
                other.display(),
                dir.display()
            );
        }
        warn_of_another_fingerprint(app, dir, platform, &manifest);
        bundles.push((platform, dir.clone()));
    }
    let mut to_build: Vec<Platform> = Vec::new();
    for platform in &native.platforms {
        if !to_build.contains(platform) && !bundles.iter().any(|(known, _)| known == platform) {
            to_build.push(*platform);
        }
    }
    let built = build_native_for(app, &to_build, &data.join("native"), inputs).await?;
    bundles.extend(built.into_iter().map(|bundle| (bundle.platform, bundle.dir)));
    let mut released = Vec::new();
    for (platform, dir) in bundles {
        let what = format!("the {platform} bundle in {} was not released", dir.display());
        let one = [BuiltNative { platform, dir: dir.clone() }];
        let imported = match release_built(&store, &channel, &one, plain_js, now).map(|mut released| released.pop()) {
            Ok(Some((imported, _))) => imported,
            Ok(None) => bail!("{what}: the release gave no update"),
            // A damaged store (a release that names a damaged update) does not stop the start (review of Task 14, item
            // 2: one bad OTA file must not stop the web app and sync). The store's load closes what is damaged.
            Err(error @ OtaError::StoreInvalid { .. }) => {
                tracing::error!(
                    code = error.code(),
                    reason = %printable(&error.to_string()),
                    "{}: the update store is damaged; the server starts without this release",
                    printable(&what)
                );
                continue;
            }
            Err(OtaError::IosRecordMissing { fingerprint }) if let Some(text) = link_set_file_differs(app, &dir, &fingerprint) => {
                bail!("{what} (ios_link_set_missing): {text}")
            }
            Err(error) => return Err(start_error(&what, &error)),
        };
        released.push(StartUpdate {
            platform,
            fingerprint: imported.fingerprint,
            update_id: imported.update_id,
            bundle_id: imported.bundle_id,
        });
    }
    Ok(released)
}

/// The native build of `serve`. A cache that the build refuses is one warning, and the build runs with no cache (as
/// the web build of `serve` does). Each warning of the build is one `warn` line.
async fn build(app: &Path, out: &Path, mut options: NativeOptions) -> anyhow::Result<()> {
    let platform = options.platform;
    let output = match ferrobase_build::build_native(app, out, &options).await {
        Err(error @ BuildError::CacheDir { .. }) => {
            tracing::warn!(
                code = %error.code(),
                reason = %printable(&error.to_string()),
                "the React Compiler cache is not used: the native build runs with no cache"
            );
            options.cache = None;
            ferrobase_build::build_native(app, out, &options).await
        }
        result => result,
    }
    .map_err(|error| anyhow::anyhow!("the native build of {platform} of {} failed ({}): {error}", app.display(), error.code()))?;
    for warning in &output.warnings {
        tracing::warn!(%platform, diagnostic = %printable(&warning.to_string()), code = %warning.code, "native build warning");
    }
    tracing::info!(
        %platform,
        bundle_id = %output.manifest.bundle_id,
        fingerprint = output.manifest.fingerprint.as_deref().unwrap_or(""),
        bytecode_reused = output.bytecode_reused,
        "native bundle ready"
    );
    Ok(())
}

/// What a native build of `serve` takes besides the app and the platforms.
#[derive(Debug, Clone, Copy)]
pub struct NativeBuildInputs<'a> {
    /// The data directory: the embedded compiler is installed in `<data>/hermes`, the React Compiler cache is
    /// `<data>/cache`, and the update store gives the bytecode of its updates.
    pub data: &'a Path,
    /// The manifest `server` entries of the app's packages, for the guard of each build.
    pub server_entries: &'a ferrobase_build::ServerEntries,
    /// The client parts of the app's packages, for the routes, the help and the read rule of each build (ruling 2).
    pub client_packages: &'a ferrobase_build::ClientPackages,
    /// The map of the imports between packages by npm name (plan package-imports).
    pub package_imports: &'a ferrobase_build::PackageImports,
    /// The build identity of the load of the app (plan G85): each bundle holds it in `ferrobase:packages`.
    pub build_identity: &'a ferrobase_data::BuildIdentity,
    /// The schema version of the set that the bundles are for: each bundle defines it for its client.
    pub schema_version: &'a str,
}

/// One native bundle that [`build_native_for`] built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltNative {
    /// The platform of the bundle.
    pub platform: Platform,
    /// The directory of the build output (`native.json` and its files).
    pub dir: PathBuf,
}

/// Builds the native bundle of each platform of `platforms` (once each, in order) into `<out_dir>/<platform>`, with the
/// compiler that the binary embeds, the fingerprint of the app, the environment of the process, the React Compiler
/// cache and the bytecode of the store's updates of the platform. Each warning of a build is one `warn` line.
///
/// # Errors
///
/// A binary with no compiler, a store that cannot be read, or a failed build (its code and message).
pub async fn build_native_for(
    app: &Path,
    platforms: &[Platform],
    out_dir: &Path,
    inputs: NativeBuildInputs<'_>,
) -> anyhow::Result<Vec<BuiltNative>> {
    let mut built: Vec<BuiltNative> = Vec::new();
    if platforms.is_empty() {
        return Ok(built);
    }
    let data = inputs.data.to_path_buf();
    let compiler = ferrobase_log::spawn_blocking(move || hermesc::install(&data))
        .await
        .context("the install of the embedded Hermes compiler stopped")?
        .context("cannot install the embedded Hermes compiler")?
        .ok_or_else(|| anyhow::anyhow!("{NO_COMPILER}"))?;
    for platform in platforms {
        if built.iter().any(|done| done.platform == *platform) {
            continue;
        }
        let (data, platform_now) = (inputs.data.to_path_buf(), *platform);
        let known_bytecode = ferrobase_log::spawn_blocking(move || Store::open(&data).known_bytecode(platform_now))
            .await
            .context("the read of the update store stopped")?
            .map_err(|error| start_error("the update store cannot be read", &error))?;
        let options = NativeOptions {
            platform: *platform,
            minify: true,
            bytecode: Bytecode::Hermes(compiler.clone()),
            fingerprint: Some(NativeFingerprint::OfApp),
            env: ferrobase_build::process_environment(),
            cancel: Cancel::new(),
            react_compiler: ReactCompiler::FromApp,
            cache: Some(inputs.data.join("cache")),
            watch: CompileWatch::default()
                .with_server_entries(inputs.server_entries.clone())
                .with_client_packages(inputs.client_packages.clone())
                .with_package_imports(inputs.package_imports.clone())
                .with_build_identity(inputs.build_identity.clone()),
            known_bytecode,
            schema_version: Some(inputs.schema_version.to_string()),
        };
        let out = out_dir.join(platform.as_str());
        build(app, &out, options).await?;
        built.push(BuiltNative { platform: *platform, dir: out });
    }
    Ok(built)
}

/// Imports each bundle of `built` into `store` and releases it to `channel` with the source `serve`, in order; each import
/// and its release are one change of the store. Gives, for each bundle, the update that the store holds and the line
/// after the release.
///
/// # Errors
///
/// The first error of an import or a release; the bundles before it stay released.
pub fn release_built(
    store: &Store,
    channel: &Channel,
    built: &[BuiltNative],
    plain_js: PlainJs,
    now: u64,
) -> Result<Vec<(super::Imported, super::Released)>, OtaError> {
    built.iter().map(|bundle| store.import_and_release(&bundle.dir, plain_js, channel, Source::Serve, now)).collect()
}

/// The platforms that the `--prebuilt-native` directories `dirs` name, from their `native.json` (a directory that does
/// not read names none). It reads files: a caller on an async worker runs it on a blocking thread.
#[must_use]
pub fn prebuilt_platforms(dirs: &[PathBuf]) -> Vec<Platform> {
    let mut platforms = Vec::new();
    for platform in dirs.iter().filter_map(|dir| prebuilt_platform(dir)) {
        if !platforms.contains(&platform) {
            platforms.push(platform);
        }
    }
    platforms
}

/// Imports each bundle of `built` into `store` (each import is one change of the store, and releases nothing). Gives
/// the result of each bundle: an import that fails does not stop the others. A later release of another process can
/// sweep an update that is imported and not released: its release by id then fails with `unknown_update`.
#[must_use]
pub fn import_built(store: &Store, built: &[BuiltNative], plain_js: PlainJs) -> Vec<(Platform, Result<super::Imported, OtaError>)> {
    built.iter().map(|bundle| (bundle.platform, store.import(&bundle.dir, plain_js))).collect()
}

/// One update that `serve` released, or found released, at start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartUpdate {
    /// The platform of the update.
    pub platform: Platform,
    /// The fingerprint of the line.
    pub fingerprint: String,
    /// The update id.
    pub update_id: String,
    /// The bundle id.
    pub bundle_id: String,
}

/// The platform that the `native.json` of `dir` names; none when it does not read.
fn prebuilt_platform(dir: &Path) -> Option<Platform> {
    #[derive(serde::Deserialize)]
    struct Named {
        platform: String,
    }
    let text = std::fs::read_to_string(dir.join("native.json")).ok()?;
    ferrobase_json::from_str::<Named>(&text).ok()?.platform.parse().ok()
}

/// The text of a start that needs the compiler and has none: [`NO_COMPILER`] when a platform of `--native` has no
/// `--prebuilt-native` directory and `embedded` is false. A prebuilt directory needs no compiler. A directory whose
/// `native.json` does not read is counted as a directory of each platform here: the start then stops with the more
/// exact `ota_bundle_invalid` of that directory.
#[must_use]
pub fn compiler_refusal(platforms: &[Platform], prebuilt: &[PathBuf], embedded: bool) -> Option<&'static str> {
    if embedded {
        return None;
    }
    let mut covered = Vec::new();
    for dir in prebuilt {
        covered.push(prebuilt_platform(dir)?);
    }
    platforms.iter().any(|platform| !covered.contains(platform)).then_some(NO_COMPILER)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory with a `native.json` of `platform` (only the field that the refusal reads).
    fn prebuilt(work: &Path, platform: &str) -> PathBuf {
        let dir = work.join(platform);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("native.json"), format!("{{\"platform\": \"{platform}\"}}")).unwrap();
        dir
    }

    #[test]
    fn a_native_platform_with_no_compiler_is_refused_and_a_prebuilt_one_is_not() {
        let work = ferrobase_testlog::private_tempdir();
        let ios = prebuilt(work.path(), "ios");
        let android = prebuilt(work.path(), "android");
        // A platform to build, and no compiler.
        assert_eq!(compiler_refusal(&[Platform::Ios], &[], false), Some(NO_COMPILER));
        assert_eq!(compiler_refusal(&[Platform::Ios, Platform::Android], std::slice::from_ref(&ios), false), Some(NO_COMPILER));
        assert_eq!(compiler_refusal(&[Platform::Ios], std::slice::from_ref(&android), false), Some(NO_COMPILER));
        // A prebuilt directory for each platform: nothing to compile.
        assert_eq!(compiler_refusal(&[Platform::Ios], std::slice::from_ref(&ios), false), None);
        assert_eq!(compiler_refusal(&[Platform::Ios, Platform::Android], &[ios.clone(), android], false), None);
        // A compiler.
        assert_eq!(compiler_refusal(&[Platform::Ios, Platform::Android], &[], true), None);
        // No platform to build.
        assert_eq!(compiler_refusal(&[], &[], false), None);
        assert_eq!(compiler_refusal(&[], &[ios], false), None);
    }
}
