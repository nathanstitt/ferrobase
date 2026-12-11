//! `ota embed` (spec sections 6 and 12): the embedded manifest of a bundle for the binary build, and for an iOS binary
//! its link-set record, read from what the Release pod compiled.
use std::path::{Path, PathBuf};

use ferrobase_build::{IosLinkSet, LinkedSet, Platform, UpdateError};

use super::patch::{PatchError, check_installed};

/// The compiled build settings of One's pod, below the app (CocoaPods writes them at `pod install`).
const ONE_XCCONFIG: &str = "ios/Pods/Target Support Files/One/One.release.xcconfig";

/// The compiled build settings of One's SDK bindings pod; absent when the app links no SDK framework.
const SDK_XCCONFIG: &str = "ios/Pods/Target Support Files/OneSDKBindings/OneSDKBindings.release.xcconfig";

/// The build configuration of the binary that `ota embed` writes for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binary {
    /// A release binary: the record is the set that the Release pod compiled.
    Release,
    /// A debug binary: its pod compiles every group, so the record is `"all"` and no file is compared.
    Debug,
}

/// An error of `ota embed`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EmbedError {
    /// The arguments do not fit the bundle (exit 2).
    #[error("{0}")]
    Usage(String),
    /// The installed One does not have the patch (or cannot be read).
    #[error(transparent)]
    Patch(#[from] PatchError),
    /// The bundle does not verify against its `native.json`.
    #[error("the bundle in {dir} is not valid: {reason}")]
    BundleInvalid {
        /// The bundle directory.
        dir: PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// The bundle was built without `--fingerprint`.
    #[error("the bundle in {dir} has no fingerprint: build it with --fingerprint")]
    NoFingerprint {
        /// The bundle directory.
        dir: PathBuf,
    },
    /// The app has no compiled `One.release.xcconfig`: then One's pod links every group.
    #[error(
        "the app has no {ONE_XCCONFIG}, so what its Release pod compiled is not known (with no such file the pod links every group): run `pod install` (`one prebuild --platform ios`) first"
    )]
    CompiledMissing,
    /// The compiled set is not the set of `ios/one-link-set.json`, or the bundle's set is not the compiled set.
    #[error("{0}")]
    Mismatch(String),
    /// `ios/one-link-set.json`, One's catalog or One's SDK manifest cannot be read: the code and the message of
    /// `ferrobase_build`.
    #[error("{0}")]
    LinkSet(ferrobase_build::BuildError),
    /// The fingerprint of the app's binary cannot be computed: the code and the message of `ferrobase_build`.
    #[error("{0}")]
    Fingerprint(ferrobase_build::BuildError),
    /// The bundle's fingerprint is not the fingerprint of the binary (release, or debug with `--debug`).
    #[error(
        "the bundle has the fingerprint {bundle}, and the {configuration} binary of the app has {binary}: the launcher of that binary refuses the bundle that it embeds. Build the bundle with `build-native --fingerprint {binary}`"
    )]
    FingerprintMismatch {
        /// The fingerprint of the bundle (`native.json`).
        bundle: String,
        /// The fingerprint of the binary (`ferrobase fingerprint --configuration <configuration>`).
        binary: String,
        /// `release` or `debug`.
        configuration: &'static str,
    },
    /// A file operation failed.
    #[error("{action} {path}: {source}")]
    Io {
        /// What the command did.
        action: &'static str,
        /// The path.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
}

impl EmbedError {
    /// The stable code of the error (spec section 16); `usage` for a usage error (exit 2, no JSON).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            EmbedError::Usage(_) => "usage",
            EmbedError::Patch(error) => error.code(),
            EmbedError::BundleInvalid { .. } => "ota_bundle_invalid",
            EmbedError::NoFingerprint { .. } => "ota_no_fingerprint",
            EmbedError::CompiledMissing => "ios_link_set_missing",
            EmbedError::Mismatch(_) => "ios_link_set_mismatch",
            EmbedError::LinkSet(error) | EmbedError::Fingerprint(error) => error.code(),
            EmbedError::FingerprintMismatch { .. } => "ota_fingerprint_mismatch",
            EmbedError::Io { .. } => "io_error",
        }
    }
}

/// The JSON of a set in a message: `{"groups":[...],"frameworks":[...]}`.
fn shown(set: &IosLinkSet) -> String {
    LinkedSet::Set(set.clone()).to_json().to_string()
}

/// The embedded manifest of the bundle in `bundle`: `{"id", "createdAt", "runtimeVersion"}` as one JSON line with a line
/// feed. For an iOS bundle it also writes the binary's link-set record to `record_out` (spec section 6): `"all"` for a
/// debug binary, else the set that the Release pod compiled, after two checks: the compiled set is the set of the
/// app's `ios/one-link-set.json` (the file that the binary's fingerprint reads), and the bundle's `iosLinkSet` is the
/// compiled set (the embedded bundle fits the binary).
///
/// # Errors
///
/// [`EmbedError::Patch`] first, when the app's One has no patch ([`check_installed`]); then
/// [`EmbedError::BundleInvalid`], [`EmbedError::NoFingerprint`], [`EmbedError::Usage`] (an iOS bundle with no
/// `record_out`, or an Android bundle with `record_out` or [`Binary::Debug`]), [`EmbedError::CompiledMissing`],
/// [`EmbedError::Mismatch`], [`EmbedError::LinkSet`], [`EmbedError::Fingerprint`], [`EmbedError::FingerprintMismatch`]
/// (the bundle's fingerprint is not the binary's: `ferrobase fingerprint` of the app, release or debug as `binary`
/// says) and [`EmbedError::Io`]. Nothing is written on an error. `runtimeVersion` is the binary's fingerprint.
pub fn embed(app: &Path, bundle: &Path, binary: Binary, record_out: Option<&Path>) -> Result<String, EmbedError> {
    check_installed(app)?;
    let invalid = |reason: String| EmbedError::BundleInvalid { dir: bundle.to_path_buf(), reason };
    let native = ferrobase_build::read_native_manifest(bundle).map_err(|error| invalid(error.to_string()))?;
    let Some(fingerprint) = native.fingerprint.clone() else { return Err(EmbedError::NoFingerprint { dir: bundle.to_path_buf() }) };
    let id = ferrobase_build::update_id(&native).map_err(|error| match error {
        UpdateError::NoFingerprint => EmbedError::NoFingerprint { dir: bundle.to_path_buf() },
        other => invalid(other.to_string()),
    })?;
    let platform = native.platform.parse::<Platform>().map_err(invalid)?;
    let record = match (platform, record_out) {
        (Platform::Ios, None) => {
            return Err(EmbedError::Usage(
                "an iOS bundle needs --record-out <file>: the binary's link-set record (`ota register` reads it)".into(),
            ));
        }
        (Platform::Ios, Some(out)) => {
            let used = native.ios_link_set.as_ref().ok_or_else(|| invalid("its native.json has no iosLinkSet".into()))?;
            Some((out, binary_record(app, binary, used)?))
        }
        (_, Some(_)) => return Err(EmbedError::Usage(format!("a {platform} binary has no link-set record: leave out --record-out"))),
        (_, None) if binary == Binary::Debug => {
            return Err(EmbedError::Usage(format!("--debug is for an iOS binary; a {platform} binary has one fingerprint")));
        }
        (_, None) => None,
    };
    // Review of Task 16, item 1: the binary's launcher accepts only a bundle of its own runtime version.
    let version = ferrobase_build::BYTECODE_VERSION;
    let (binary_value, configuration) = match binary {
        Binary::Release => (ferrobase_build::fingerprint(app, platform, version), "release"),
        Binary::Debug => (ferrobase_build::debug_fingerprint(app, platform, version), "debug"),
    };
    let binary_value = binary_value.map_err(EmbedError::Fingerprint)?.value;
    if binary_value != fingerprint {
        return Err(EmbedError::FingerprintMismatch { bundle: fingerprint, binary: binary_value, configuration });
    }
    if let Some((out, record)) = record {
        let text = format!("{}\n", record.to_json());
        std::fs::write(out, text).map_err(|source| EmbedError::Io { action: "write", path: out.to_path_buf(), source })?;
    }
    let manifest = serde_json::json!({"id": id, "createdAt": ferrobase_build::UPDATE_CREATED_AT, "runtimeVersion": binary_value});
    Ok(format!("{manifest}\n"))
}

/// The link-set record of the binary (see [`embed`]).
fn binary_record(app: &Path, binary: Binary, used: &IosLinkSet) -> Result<LinkedSet, EmbedError> {
    if binary == Binary::Debug {
        return Ok(LinkedSet::All);
    }
    let read = |rel: &str| -> Result<Option<String>, EmbedError> {
        let path = app.join(rel);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(EmbedError::Io { action: "read", path, source }),
        }
    };
    let one = read(ONE_XCCONFIG)?.ok_or(EmbedError::CompiledMissing)?;
    let sdk = read(SDK_XCCONFIG)?;
    let catalog = ferrobase_build::app_link_catalog(app).map_err(EmbedError::LinkSet)?.ok_or_else(|| {
        EmbedError::LinkSet(ferrobase_build::BuildError::IosLinkSetInvalid {
            file: "node_modules/one/ios-link-set.json".into(),
            reason: "is missing: the app's One has no catalog of groups".into(),
        })
    })?;
    let compiled = ferrobase_build::compiled_link_set(&catalog, &one, sdk.as_deref());
    let file = ferrobase_build::app_ios_link_set(app, &catalog).map_err(EmbedError::LinkSet)?;
    if file != compiled {
        return Err(EmbedError::Mismatch(format!(
            "the Release pod compiled {} ({ONE_XCCONFIG} and OneSDKBindings.release.xcconfig), and the app's ios/one-link-set.json, which the binary's fingerprint reads, says {}: the fingerprint would not describe what the binary links. Run `pod install` (`one prebuild --platform ios`) again and build the binary again",
            shown(&compiled),
            shown(&file)
        )));
    }
    if *used != compiled {
        return Err(EmbedError::Mismatch(format!(
            "the bundle uses {}, and the Release pod compiled {}: the embedded bundle does not fit the binary. Build the bundle with `build-native --fingerprint` of this binary, or run `one prebuild --platform ios` and build the binary again",
            shown(used),
            shown(&compiled)
        )));
    }
    Ok(LinkedSet::Set(compiled))
}
