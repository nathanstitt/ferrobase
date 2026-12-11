//! The release of `serve` at start (spec section 9, steps 1 to 4): build the native bundle of each platform of
//! `--native` (or take the `--prebuilt-native` directory of the platform), import it into the update store and release
//! it, with the source `serve`, in one change of the store.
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

/// Steps 1 to 4 of section 9: builds or reads the bundle of each platform, imports it and releases it (source `serve`)
/// to the channel of `native` (`production` when none). `now` is the release time in seconds since 1970.
///
/// Each `--prebuilt-native` directory must verify (`read_native_manifest`), and only one may name a platform. Each
/// platform of `--native` with no such directory is built into `<data>/native/<platform>` with the compiler that the
/// binary embeds (installed in `<data>/hermes`), the fingerprint that the build computes after the bundle (for iOS with
/// the bundle's own link set, so the app needs no `ios/one-link-set.json`), the environment of the process, the React
/// Compiler cache `<data>/cache`, and the bytecode of the store's updates of the platform (a bundle id that the store
/// has runs no Hermes step). Each warning of a build is one `warn` line. Then each bundle goes through
/// [`Store::import_and_release`], which checks an iOS update against the link-set record of its fingerprint. A store
/// that is damaged (`ota_store_invalid`) is one `ERROR` line for the bundle, which is not released, and the start goes
/// on (review of Task 14, item 2); the result then has no entry for that platform.
///
/// # Errors
///
/// A prebuilt directory that does not verify (`ota_bundle_invalid`, with the directory and the reason), two prebuilt
/// directories of one platform, a binary with no compiler, a failed build (its code and message), or another error of
/// the import or the release (`ios_link_set_missing`, `ios_group_not_linked`, `plain_js_refused`, …).
pub async fn release_at_start(app: &Path, data: &Path, native: &NativeServe, now: u64) -> anyhow::Result<Vec<StartUpdate>> {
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
        bundles.push((platform, dir.clone()));
    }
    let mut to_build: Vec<Platform> = Vec::new();
    for platform in &native.platforms {
        if !to_build.contains(platform) && !bundles.iter().any(|(known, _)| known == platform) {
            to_build.push(*platform);
        }
    }
    if !to_build.is_empty() {
        let compiler = hermesc::install(data)
            .context("cannot install the embedded Hermes compiler")?
            .ok_or_else(|| anyhow::anyhow!("{NO_COMPILER}"))?;
        for platform in to_build {
            let known_bytecode = store.known_bytecode(platform).map_err(|error| start_error("the update store cannot be read", &error))?;
            let options = NativeOptions {
                platform,
                minify: true,
                bytecode: Bytecode::Hermes(compiler.clone()),
                fingerprint: Some(NativeFingerprint::OfApp),
                env: ferrobase_build::process_environment(),
                cancel: Cancel::new(),
                react_compiler: ReactCompiler::FromApp,
                cache: Some(data.join("cache")),
                watch: CompileWatch::default(),
                known_bytecode,
            };
            let out = data.join("native").join(platform.as_str());
            build(app, &out, options).await?;
            bundles.push((platform, out));
        }
    }
    let mut released = Vec::new();
    for (platform, dir) in bundles {
        let what = format!("the {platform} bundle in {} was not released", dir.display());
        let imported = match store.import_and_release(&dir, plain_js, &channel, Source::Serve, now) {
            Ok((imported, _)) => imported,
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
    serde_json::from_str::<Named>(&text).ok()?.platform.parse().ok()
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
        let work = tempfile::tempdir().unwrap();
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
