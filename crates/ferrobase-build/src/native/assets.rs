//! The assets of a native bundle, as Metro and React Native name them.
//!
//! An import of an asset (`import logo from './logo.png'`) becomes a module that registers the asset with
//! React Native's registry (`react-native/asset-registry`), as Metro's asset module does:
//! `{ __packager_asset, name, type, scales, httpServerLocation, hash, width, height }`. The files are
//! copied to the place where React Native looks for them beside the bundle, which is also where
//! One.Updates puts them: iOS `assets/<directory in the app>/<name>[@<scale>x].<type>`, Android
//! `drawable-<density>/<resource name>.<type>` (or `raw/` for a type that is no drawable).
//!
//! The rules, with their sources (React Native 0.88, Metro 0.87.3, in `example/node_modules`):
//!
//! - The scales of an asset are the files beside it named `<name>@<scale>x.<type>`, and a file of the
//!   platform (`<name>[@<scale>x].ios.<type>`) wins over the plain files as a whole: Metro's
//!   `buildAssetMap` and `getAbsoluteAssetRecord` (`metro/src/Assets.js.flow` 96-176), with the file name
//!   rules of `AssetPaths.js.flow` 23-65 and `parsePlatformFilePath.js.flow` 21-43.
//! - An import resolves to the plain file or, when there is none, to the first scaled file of
//!   `1, 1.5, 2, 3, 4`; an import of a scaled file itself does not resolve: `metro-resolver/src/resolveAsset.js.flow`
//!   25-41 and `metro/src/node-haste/DependencyGraph/createModuleResolver.js.flow` 72-87, with the scales
//!   of `metro-config/src/defaults/defaults.js.flow` 53.
//! - `width` and `height` are the size of the first file (the smallest scale) over its scale, for the
//!   types that Metro treats as images; an empty image is an error: `Assets.js.flow` 56-85 and 231-245.
//!   The size is read from the file's header as Metro's `lib/imageSize.js.flow` reads it (PNG with
//!   Apple's `CgBI` chunk, GIF, JPEG, WebP; the parser of the type first, then the others).
//! - `httpServerLocation` is `/assets/<directory>`: `Assets.js.flow` 222-227.
//! - iOS files: `getAssetDestPathIOS.js` 11-18 (`@react-native/community-cli-plugin/dist/commands/bundle`),
//!   with the scales 1, 2 and 3 only (`filterPlatformAssetScales.js` 7-29); React Native reads them at
//!   `AssetSourceResolver.js` 38-43 and 169-177. Unlike Metro, the iOS module registers only the scales
//!   that are copied, so that React Native never picks a scale whose file is not in the output.
//! - Android files: `getAssetDestPathAndroid.js` 12-19, with `getAndroidResourceFolderName` and
//!   `getAndroidResourceIdentifier` of `@react-native/asset-utils/src/AndroidPathUtils.js` 23-87; React
//!   Native reads them at `AssetSourceResolver.js` 48-53 and 198-200. The resource name must be one that
//!   Android takes ([`android_name_problem`]).
//!
//! The directory of an asset is its directory in the app, or from its last `node_modules` component for
//! a package (`node_modules/pkg/img`), or `node_modules/<name>/...` for a linked package: no path of the
//! build machine. The hash is the first 16 hex characters of the SHA-256 of the bytes of the registered
//! files, in the order of the scales (Metro takes the MD5 of the same bytes).
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use super::Platform;
use crate::assets::is_asset_extension;
use crate::error::{BuildError, io};
use crate::sources::{check_read, display, linked_package_label};

/// Metro's default `assetResolutions`, in its order: the scales that an import of a missing plain file
/// may resolve to.
const RESOLUTIONS: [&str; 5] = ["1", "1.5", "2", "3", "4"];

/// The types that Metro treats as images (`isAssetTypeAnImage`): an image must have a size.
const IMAGE_TYPES: [&str; 10] = ["png", "jpg", "jpeg", "bmp", "gif", "webp", "psd", "svg", "tiff", "ktx"];

/// The types that Android loads as drawables (`drawableFileTypes`); any other type goes to `raw/`.
const DRAWABLE_TYPES: [&str; 9] = ["gif", "heic", "heif", "jpeg", "jpg", "ktx", "png", "webp", "xml"];

/// The scales that React Native's CLI copies for iOS (`ALLOWED_SCALES.ios`).
const IOS_SCALES: [f64; 3] = [1.0, 2.0, 3.0];

/// The types that a native build copies as assets beyond the web build's (`assets::ASSET_EXTENSIONS`): BMP is
/// an image of Metro's default `assetExts` that the web list does not have.
const NATIVE_ONLY_ASSET_EXTENSIONS: [&str; 1] = ["bmp"];

/// Whether `ext` (lower case) is a type that a native build copies as an asset.
pub(crate) fn is_native_asset_extension(ext: &str) -> bool {
    is_asset_extension(ext) || NATIVE_ONLY_ASSET_EXTENSIONS.contains(&ext)
}

/// One asset of a native bundle: a name, a type and the files of its scales.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NativeAsset {
    /// The directory in the app (`lib/media`, empty for the app root), or from `node_modules`.
    pub(crate) dir: String,
    /// The name without the scale, the platform and the extension (`logo`).
    pub(crate) name: String,
    /// The extension as the file has it (`png`).
    pub(crate) kind: String,
    /// The scales, from the smallest.
    pub(crate) scales: Vec<f64>,
    /// The canonical file of each scale.
    pub(crate) files: Vec<PathBuf>,
    /// Each file as the app shows it, for errors.
    pub(crate) shown: Vec<String>,
    /// The canonical directory of the import, where `asset_module` looks for the scale files (a scale file that is a
    /// link has its canonical file in `files`, which can be in another directory).
    pub(crate) source_dir: PathBuf,
}

impl NativeAsset {
    /// `httpServerLocation`: `/assets/<dir>`.
    fn http_server_location(&self) -> String {
        if self.dir.is_empty() { "/assets".to_string() } else { format!("/assets/{}", self.dir) }
    }

    /// The path of each file in the output, with the index of its file: the place where React Native
    /// looks for the scale beside the bundle.
    pub(crate) fn outputs(&self, platform: Platform) -> Vec<(String, usize)> {
        let location = self.http_server_location();
        let base = location.strip_prefix('/').unwrap_or(&location);
        match platform {
            Platform::Ios => {
                let kept = ios_scales(&self.scales);
                self.scales
                    .iter()
                    .enumerate()
                    .filter(|(_, scale)| kept.contains(scale))
                    .map(|(index, scale)| {
                        let suffix = if *scale == 1.0 { String::new() } else { format!("@{}x", js_number(*scale)) };
                        (format!("{base}/{}{suffix}.{}", self.name, self.kind), index)
                    })
                    .collect()
            }
            Platform::Android => {
                let (_, id) = self.android_resource();
                self.scales
                    .iter()
                    .enumerate()
                    .map(|(index, scale)| (format!("{}/{id}.{}", android_folder(&self.kind, *scale), self.kind), index))
                    .collect()
            }
        }
    }

    /// The path below `/assets/` at which a dev server serves each scale, with the index of its file: the URL that
    /// React Native's `AssetSourceResolver` asks a dev server for, `<httpServerLocation>/<name>@<scale>x.<type>` (no
    /// suffix for the scale 1), on both platforms. Each registered scale has one.
    pub(crate) fn served_paths(&self) -> Vec<(String, usize)> {
        let dir = if self.dir.is_empty() { String::new() } else { format!("{}/", self.dir) };
        self.scales
            .iter()
            .enumerate()
            .map(|(index, scale)| {
                let suffix = if *scale == 1.0 { String::new() } else { format!("@{}x", js_number(*scale)) };
                (format!("{dir}{}{suffix}.{}", self.name, self.kind), index)
            })
            .collect()
    }

    /// The Android resource of the asset, as aapt2 names it: the resource type (`drawable` or `raw`, as
    /// `getAndroidResourceFolderName` chooses the folder) and the resource name. Every scale of the asset
    /// is this one resource in another density.
    pub(crate) fn android_resource(&self) -> (&'static str, String) {
        let location = self.http_server_location();
        let base = location.strip_prefix('/').unwrap_or(&location);
        let kind = if DRAWABLE_TYPES.contains(&self.kind.as_str()) { "drawable" } else { "raw" };
        (kind, android_resource_identifier(base, &self.name))
    }
}

/// Java's keywords and literals, which `javax.lang.model.SourceVersion.isKeyword` refuses (with `_`, a
/// keyword since Java 9).
const JAVA_KEYWORDS: [&str; 54] = [
    "abstract",
    "assert",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "final",
    "finally",
    "float",
    "for",
    "goto",
    "if",
    "implements",
    "import",
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "try",
    "void",
    "volatile",
    "while",
    "true",
    "false",
    "null",
    "_",
];

/// Why Android refuses `name` as the name of a file-based resource, or `None`. The rules of the Android
/// Gradle plugin's resource merger (`com.android.ide.common.resources.FileResourceNameValidator`
/// `getErrorTextForNameWithoutExtension`, sdk-common 32.3.1): not empty, the first character a Java
/// identifier start (of `[a-z0-9_]`, which `android_resource_identifier` leaves: a letter or `_`), only
/// `[a-z0-9_]`, and no Java keyword.
pub(crate) fn android_name_problem(name: &str) -> Option<String> {
    let Some(first) = name.chars().next() else {
        return Some("the Android resource name is empty: the path and name have no character of a-z, 0-9 or _".into());
    };
    if !(first.is_ascii_lowercase() || first == '_') {
        return Some(format!("the Android resource name {name:?} does not start with a letter or _"));
    }
    if let Some(bad) = name.chars().find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')) {
        return Some(format!("the Android resource name {name:?} has the character {bad:?}; only a-z, 0-9 and _ are valid"));
    }
    JAVA_KEYWORDS.contains(&name).then(|| format!("the Android resource name {name:?} is a Java keyword"))
}

/// `filterPlatformAssetScales` for iOS: the scales 1, 2 and 3; when the asset has none of them, the
/// first scale above 3, or else its greatest scale.
fn ios_scales(scales: &[f64]) -> Vec<f64> {
    let mut kept: Vec<f64> = scales.iter().copied().filter(|s| IOS_SCALES.contains(s)).collect();
    if kept.is_empty()
        && let Some(last) = scales.last()
    {
        kept.push(scales.iter().copied().find(|s| *s > 3.0).unwrap_or(*last));
    }
    kept
}

/// `getAndroidResourceFolderName`: `drawable-<density>` for a drawable type, else `raw`.
fn android_folder(kind: &str, scale: f64) -> String {
    if !DRAWABLE_TYPES.contains(&kind) {
        return "raw".to_string();
    }
    let density = match scale {
        0.75 => "ldpi".to_string(),
        1.0 => "mdpi".to_string(),
        1.5 => "hdpi".to_string(),
        2.0 => "xhdpi".to_string(),
        3.0 => "xxhdpi".to_string(),
        4.0 => "xxxhdpi".to_string(),
        // `Math.round(scale * 160)`; a scale is finite and above 0 (`parse_scale`).
        other => format!("{}dpi", js_number((other * 160.0).round())),
    };
    format!("drawable-{density}")
}

/// `getAndroidResourceIdentifier`: `<base>/<name>` in lower case, `/` as `_`, every character outside
/// `[a-z0-9_]` removed, and a leading `assets_` (or `assetsunstable_path_`) removed.
pub(crate) fn android_resource_identifier(base: &str, name: &str) -> String {
    let id: String = format!("{base}/{name}")
        .to_lowercase()
        .replace('/', "_")
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
        .collect();
    for prefix in ["assets_", "assetsunstable_path_"] {
        if let Some(rest) = id.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    id
}

/// A number as JavaScript prints it, for the values that an asset has (scales and sizes).
fn js_number(value: f64) -> String {
    format!("{value}")
}

/// The key of an asset in its directory: `<name>.<type>` and the platform of the file name, if any.
type RecordKey = (String, Option<String>);

/// A file name of an asset as Metro reads it with the bundle's platform (`AssetPaths.tryParse`).
#[derive(Debug, Clone, PartialEq)]
struct AssetPath {
    /// `<name>.<type>`: the key of the asset in its directory.
    asset_name: String,
    name: String,
    platform: Option<String>,
    resolution: f64,
    kind: String,
}

/// `parsePlatformFilePath` and `parseBaseName`: `<base>[.<platform>].<type>`, then `<name>[@<scale>x]`.
/// `None` for a name with no extension.
fn parse_asset_name(file_name: &str, platform: Platform) -> Option<AssetPath> {
    let (stem, kind) = file_name.rsplit_once('.')?;
    if stem.is_empty() || kind.is_empty() {
        return None;
    }
    let (base, file_platform) = match stem.rsplit_once('.') {
        Some((base, candidate)) if !base.is_empty() && !candidate.is_empty() && candidate == platform.as_str() => {
            (base, Some(candidate.to_string()))
        }
        _ => (stem, None),
    };
    let (name, resolution) = parse_base_name(base);
    Some(AssetPath {
        asset_name: format!("{name}.{kind}"),
        name: name.to_string(),
        platform: file_platform,
        resolution,
        kind: kind.to_string(),
    })
}

/// `parseBaseName`: `(.+?)(@([\d.]+)x)?$`, with the scale read as `parseFloat` reads it (1 when it is no number).
fn parse_base_name(base: &str) -> (&str, f64) {
    if let Some((name, rest)) = base.rsplit_once('@')
        && !name.is_empty()
        && let Some(digits) = rest.strip_suffix('x')
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return (name, parse_float_prefix(digits).unwrap_or(1.0));
    }
    (base, 1.0)
}

/// JavaScript's `parseFloat` of a text of digits and dots: the longest prefix `\d*(\.\d*)?` with a digit.
fn parse_float_prefix(text: &str) -> Option<f64> {
    let mut end = 0;
    let mut dot = false;
    for (at, c) in text.char_indices() {
        match c {
            '0'..='9' => end = at + 1,
            '.' if !dot => dot = true,
            _ => break,
        }
    }
    text[..end].parse().ok()
}

/// Whether Metro's resolver refuses an import of this file name: one scale of an asset (`logo@2x.png`),
/// a name without its extension that matches `@\d+(?:\.\d+)?x$`.
pub(crate) fn is_one_scale(file_name: &str) -> bool {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(stem, _)| stem);
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    stem.rsplit_once('@').and_then(|(_, rest)| rest.strip_suffix('x')).is_some_and(|scale| match scale.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(scale),
    })
}

/// Metro's `resolveAsset` when the plain file `target` does not exist: the first scaled file of
/// `1, 1.5, 2, 3, 4` that does.
pub(crate) fn scaled_file(target: &Path) -> Option<PathBuf> {
    scale_candidates(target).into_iter().find(|path| path.is_file())
}

/// The scaled files that Metro's `resolveAsset` tries for the plain file `target`, in its order (`RESOLUTIONS`):
/// `<stem>@<scale>x.<ext>` beside it. Names only: no file is checked. Empty for a name with no extension.
pub(crate) fn scale_candidates(target: &Path) -> Vec<PathBuf> {
    let Some((stem, ext)) = target.file_name().and_then(|name| name.to_str()).and_then(|name| name.rsplit_once('.')) else {
        return Vec::new();
    };
    RESOLUTIONS.iter().map(|scale| target.with_file_name(format!("{stem}@{scale}x.{ext}"))).collect()
}

/// Whether a create, edit or delete of `path` can change the module of `asset` for `platform` (plan nb-g40, R12): `path`
/// is the real file of one of its scales (the target of a scale file that is a link), or it is in the directory of the
/// import and its name is a file of the asset by the rule of `asset_module` (`buildAssetMap`: the same name and type,
/// any `@<n>x` scale, with or without the platform). Names only: no file is read or checked.
pub(crate) fn is_file_of(asset: &NativeAsset, path: &Path, platform: Platform) -> bool {
    let real_file = asset.files.iter().any(|file| file == path);
    let named_beside_import = path.parent() == Some(asset.source_dir.as_path())
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| parse_asset_name(name, platform))
            .is_some_and(|parsed| parsed.name == asset.name && parsed.kind == asset.kind);
    real_file || named_beside_import
}

/// The module of the asset `file` (an import's resolved path) for `platform`, and the asset.
///
/// # Errors
///
/// A [`BuildError::NativeAsset`] for an image whose size cannot be read, that is empty or has no area,
/// or a file of the asset that the read rule refuses; a [`BuildError::Io`] for a file that cannot be read.
pub(crate) fn asset_module(app: &Path, file: &Path, platform: Platform) -> Result<(String, NativeAsset), BuildError> {
    let canonical = file.canonicalize().map_err(io("read", file))?;
    let shown = display(app, &canonical);
    let fail = |file: &str, reason: String| BuildError::NativeAsset { file: file.to_string(), reason };
    let dir_path = canonical.parent().unwrap_or(app);
    let requested = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|name| parse_asset_name(name, platform))
        .ok_or_else(|| fail(&shown, "an asset needs a file name with an extension".into()))?;

    // `buildAssetMap`: every asset file of the directory under `(asset name, platform)`, by scale.
    let mut names: Vec<String> = std::fs::read_dir(dir_path)
        .map_err(io("read", dir_path))?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(String::from))
        .collect();
    names.sort();
    let mut map: BTreeMap<RecordKey, Vec<(f64, PathBuf)>> = BTreeMap::new();
    for name in names {
        let path = dir_path.join(&name);
        let Some(parsed) = parse_asset_name(&name, platform) else { continue };
        if !path.is_file() {
            continue;
        }
        let record = map.entry((parsed.asset_name, parsed.platform)).or_default();
        let at = record.iter().position(|(scale, _)| parsed.resolution < *scale).unwrap_or(record.len());
        record.insert(at, (parsed.resolution, path));
    }
    let record = map
        .get(&(requested.asset_name.clone(), Some(platform.as_str().to_string())))
        .or_else(|| map.get(&(requested.asset_name.clone(), None)))
        .ok_or_else(|| fail(&shown, "the asset is not in its directory".into()))?;
    if let Some((scale, path)) = record.iter().find(|(scale, _)| !(scale.is_finite() && *scale > 0.0)) {
        return Err(fail(&display(app, path), format!("the scale {} of the file name is not a number above 0", js_number(*scale))));
    }
    // iOS gets the scales that React Native's CLI copies (`filterPlatformAssetScales`), and the module
    // registers only those, so that React Native never asks for a file that is not in the output.
    let kept: Vec<&(f64, PathBuf)> = match platform {
        Platform::Ios => {
            let scales: Vec<f64> = record.iter().map(|(scale, _)| *scale).collect();
            let kept = ios_scales(&scales);
            record.iter().filter(|(scale, _)| kept.contains(scale)).collect()
        }
        Platform::Android => record.iter().collect(),
    };

    let mut files = Vec::new();
    let mut shown_files = Vec::new();
    let mut contents = Vec::new();
    let mut hasher = Sha256::new();
    for (_, path) in &kept {
        let relative = format!("./{}", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default());
        let real = check_read(app, &canonical, &relative, path).map_err(|refusal| fail(&shown, refusal.to_string()))?;
        let bytes = std::fs::read(&real).map_err(io("read", &real))?;
        hasher.update(&bytes);
        shown_files.push(display(app, &real));
        files.push(real);
        contents.push(bytes);
    }
    let hash: String = hasher.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
    let scales: Vec<f64> = kept.iter().map(|(scale, _)| *scale).collect();

    let size = if IMAGE_TYPES.contains(&requested.kind.to_ascii_lowercase().as_str()) {
        let (first, bytes, scale) = (&shown_files[0], &contents[0], scales[0]);
        if bytes.is_empty() {
            return Err(fail(first, "the image is an empty file".into()));
        }
        let kind = requested.kind.to_ascii_lowercase();
        let (width, height) = image_size(&kind, bytes).ok_or_else(|| {
            let reason = if has_size_reader(&kind) {
                format!("cannot read the size of the image: it is no {SIZE_READ_TYPES} file that the build can read, and React Native needs the size to lay the image out")
            } else {
                format!(
                    "the image type {kind} is not supported on native: the build reads the size of {SIZE_READ_TYPES} files only, and React Native needs the size to lay the image out"
                )
            };
            fail(first, reason)
        })?;
        if width == 0 || height == 0 {
            return Err(fail(first, format!("the image has the size {width}×{height}; React Native would lay it out with no area")));
        }
        Some((f64::from(width) / scale, f64::from(height) / scale))
    } else {
        None
    };

    let asset = NativeAsset {
        dir: asset_dir(app, &canonical)?,
        name: requested.name,
        kind: requested.kind,
        scales,
        files,
        shown: shown_files,
        source_dir: dir_path.to_path_buf(),
    };
    let text = |value: &str| serde_json::Value::String(value.to_string()).to_string();
    let scales_text: Vec<String> = asset.scales.iter().map(|s| js_number(*s)).collect();
    let size_text = size.map_or_else(String::new, |(w, h)| format!(", width: {}, height: {}", js_number(w), js_number(h)));
    let code = format!(
        "module.exports = require(\"react-native/asset-registry\").registerAsset({{ __packager_asset: true, name: {}, type: {}, scales: [{}], httpServerLocation: {}, hash: {}{size_text} }});\n",
        text(&asset.name),
        text(&asset.kind),
        scales_text.join(", "),
        text(&asset.http_server_location()),
        text(&hash),
    );
    Ok((code, asset))
}

/// The directory of an asset with no path of the build machine: in the app, from the last
/// `node_modules` component, or `node_modules/<name>/...` for a linked package.
fn asset_dir(app: &Path, canonical: &Path) -> Result<String, BuildError> {
    let parent = canonical.parent().unwrap_or(app);
    let shown = display(app, parent);
    if !shown.starts_with("..") && !Path::new(&shown).is_absolute() {
        return Ok(shown);
    }
    let label = linked_package_label(canonical).ok_or_else(|| BuildError::NativeAsset {
        file: display(app, canonical),
        reason: "the asset is outside the app and in no package; the bundle cannot name its place".into(),
    })?;
    Ok(label.rsplit_once('/').map_or(label.clone(), |(dir, _)| dir.to_string()))
}

// The size of an image, as Metro's `lib/imageSize.js` reads it.

/// Reads the width and height of one image format from a file's bytes.
type SizeParser = fn(&[u8]) -> Option<(u32, u32)>;

/// The width and height of an image of the type `kind` (lower case): the parser of the type first,
/// then the others, as Metro does for a file whose extension does not match its format.
fn image_size(kind: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    let own = SIZE_PARSERS.iter().find(|(kinds, _)| kinds.contains(&kind)).map(|(_, parse)| *parse);
    own.and_then(|parse| parse(bytes))
        .or_else(|| SIZE_PARSERS.iter().filter(|(kinds, _)| !kinds.contains(&kind)).find_map(|(_, parse)| parse(bytes)))
}

/// The image types whose size the build reads, each with its reader.
const SIZE_PARSERS: [(&[&str], SizeParser); 5] =
    [(&["png"], png_size), (&["jpg", "jpeg"], jpeg_size), (&["gif"], gif_size), (&["webp"], webp_size), (&["bmp"], bmp_size)];

/// [`SIZE_PARSERS`] as the errors name them.
const SIZE_READ_TYPES: &str = "PNG, JPEG, GIF, WebP or BMP";

/// Whether the build has a size reader for the image type `kind` (lower case).
fn has_size_reader(kind: &str) -> bool {
    SIZE_PARSERS.iter().any(|(kinds, _)| kinds.contains(&kind))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at + 3)?;
    Some(u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16))
}

/// PNG: the IHDR chunk, first or after Apple's `CgBI` chunk.
fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let first_length = be32(bytes, 8)?;
    match bytes.get(12..16)? {
        b"IHDR" => (first_length == 13).then_some((be32(bytes, 16)?, be32(bytes, 20)?)),
        b"CgBI" => {
            let at = 8 + 12 + usize::try_from(first_length).ok()?;
            (bytes.len() >= at.checked_add(24)? && be32(bytes, at)? == 13 && bytes.get(at + 4..at + 8)? == b"IHDR")
                .then_some((be32(bytes, at + 8)?, be32(bytes, at + 12)?))
        }
        _ => None,
    }
}

/// BMP: the size in the DIB header after the 14-byte file header. The old BITMAPCOREHEADER (12 bytes) has 16-bit
/// sizes; the others have a signed 32-bit width and height (a negative height is a top-down image).
fn bmp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if !bytes.starts_with(b"BM") {
        return None;
    }
    if le32(bytes, 14)? == 12 {
        return Some((u32::from(le16(bytes, 18)?), u32::from(le16(bytes, 20)?)));
    }
    let signed = |at| le32(bytes, at).map(|v| i32::from_le_bytes(v.to_le_bytes()).unsigned_abs());
    Some((signed(18)?, signed(22)?))
}

/// GIF: the logical screen size after `GIF87a` or `GIF89a`.
fn gif_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    Some((u32::from(le16(bytes, 6)?), u32::from(le16(bytes, 8)?)))
}

/// JPEG: the first start-of-frame segment, before the start of scan.
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut at = 2;
    while at < bytes.len() {
        while at < bytes.len() && bytes[at] == 0xff {
            at += 1;
        }
        let marker = *bytes.get(at)?;
        at += 1;
        if marker == 0x00 {
            return None;
        }
        // A marker with no segment: TEM and RST0-RST7, SOI and EOI.
        if marker == 0x01 || (0xd0..=0xd9).contains(&marker) {
            if marker == 0xd9 {
                return None;
            }
            continue;
        }
        let length = usize::from(be16(bytes, at)?);
        if length < 2 || at + length > bytes.len() {
            return None;
        }
        if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            if length < 7 {
                return None;
            }
            return Some((u32::from(be16(bytes, at + 5)?), u32::from(be16(bytes, at + 3)?)));
        }
        if marker == 0xda {
            return None;
        }
        at += length;
    }
    None
}

/// WebP: the first `VP8X`, `VP8L` or `VP8 ` chunk of the RIFF file.
fn webp_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 20 || bytes.get(0..4)? != b"RIFF" || bytes.get(8..12)? != b"WEBP" {
        return None;
    }
    let mut at = 12usize;
    while at.checked_add(8)? <= bytes.len() {
        let chunk = bytes.get(at..at + 4)?;
        let length = usize::try_from(le32(bytes, at + 4)?).ok()?;
        let data = at + 8;
        if data.checked_add(length)? > bytes.len() {
            return None;
        }
        match chunk {
            b"VP8X" if length >= 10 => return Some((1 + le24(bytes, data + 4)?, 1 + le24(bytes, data + 7)?)),
            b"VP8L" if length >= 5 && bytes[data] == 0x2f => {
                let (b1, b2, b3, b4) =
                    (u32::from(bytes[data + 1]), u32::from(bytes[data + 2]), u32::from(bytes[data + 3]), u32::from(bytes[data + 4]));
                return Some((1 + (((b2 & 0x3f) << 8) | b1), 1 + (((b4 & 0x0f) << 10) | (b3 << 2) | ((b2 & 0xc0) >> 6))));
            }
            b"VP8 " if length >= 10 && bytes.get(data + 3..data + 6)? == [0x9d, 0x01, 0x2a] => {
                return Some((u32::from(le16(bytes, data + 6)? & 0x3fff), u32::from(le16(bytes, data + 8)? & 0x3fff)));
            }
            _ => {}
        }
        let next = data + length + (length % 2);
        if next <= at {
            return None;
        }
        at = next;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plan nb-g40, Task 2: the scale names of a plain asset path are the names of `RESOLUTIONS`, in its order.
    #[test]
    fn the_scale_candidates_of_an_asset_are_the_names_of_each_resolution() {
        let names: Vec<PathBuf> = ["1", "1.5", "2", "3", "4"].iter().map(|scale| PathBuf::from(format!("/a/fresh@{scale}x.png"))).collect();
        assert_eq!(scale_candidates(Path::new("/a/fresh.png")), names);
        assert_eq!(scale_candidates(Path::new("/a/fresh")), Vec::<PathBuf>::new());
    }

    /// Plan nb-g40, R12: a file of an asset is a file in the directory of the import with the name and type of the
    /// asset, any scale, with or without the platform; the directory of a linked scale file does not count.
    #[test]
    fn a_file_of_an_asset_is_any_scale_beside_the_import() {
        let asset = NativeAsset {
            dir: "assets".into(),
            name: "pixel".into(),
            kind: "png".into(),
            scales: vec![0.75, 1.0],
            files: vec![PathBuf::from("/app/shared/small.png"), PathBuf::from("/app/assets/pixel.png")],
            shown: Vec::new(),
            source_dir: PathBuf::from("/app/assets"),
        };
        for name in ["pixel.png", "pixel@2x.png", "pixel@0.75x.png", "pixel@2.5x.png", "pixel.ios.png", "pixel@3x.ios.png"] {
            assert!(is_file_of(&asset, &Path::new("/app/assets").join(name), Platform::Ios), "{name}");
        }
        // The real file of a scale that is a link: the watcher names an edit of it by this path.
        assert!(is_file_of(&asset, Path::new("/app/shared/small.png"), Platform::Ios));
        let others = [
            "/app/assets/pixel.jpg",
            "/app/assets/pixel.android.png",
            "/app/assets/pixels@2x.png",
            "/app/assets/pixel@2x.png.txt",
            "/app/shared/pixel@2x.png",
            "/app/assets/sub/pixel.png",
        ];
        for path in others {
            assert!(!is_file_of(&asset, Path::new(path), Platform::Ios), "{path}");
        }
    }

    /// A dev server serves each registered scale at the URL that React Native's `AssetSourceResolver` asks for, on
    /// both platforms: `/assets/<dir>/<name>@<scale>x.<type>`.
    #[test]
    fn the_served_path_of_each_scale_is_the_url_of_react_native() {
        let asset = |dir: &str, scales: Vec<f64>| NativeAsset {
            dir: dir.into(),
            name: "pixel".into(),
            kind: "png".into(),
            files: scales.iter().map(|s| PathBuf::from(format!("/a/{s}"))).collect(),
            shown: Vec::new(),
            source_dir: PathBuf::from("/a"),
            scales,
        };
        assert_eq!(
            asset("lib/media", vec![1.0, 1.5, 3.0]).served_paths(),
            [
                ("lib/media/pixel.png".to_string(), 0),
                ("lib/media/pixel@1.5x.png".to_string(), 1),
                ("lib/media/pixel@3x.png".to_string(), 2)
            ]
        );
        assert_eq!(asset("", vec![2.0]).served_paths(), [("pixel@2x.png".to_string(), 0)]);
    }

    #[test]
    fn file_names_are_read_as_metro_reads_them() {
        let parse = |name| parse_asset_name(name, Platform::Ios).map(|p| (p.asset_name, p.name, p.platform, p.resolution));
        assert_eq!(parse("logo.png"), Some(("logo.png".into(), "logo".into(), None, 1.0)));
        assert_eq!(parse("logo@2x.png"), Some(("logo.png".into(), "logo".into(), None, 2.0)));
        assert_eq!(parse("logo@1.5x.ios.png"), Some(("logo.png".into(), "logo".into(), Some("ios".into()), 1.5)));
        // Another platform's file is another asset; the scale comes before the platform.
        assert_eq!(parse("logo.android.png"), Some(("logo.android.png".into(), "logo.android".into(), None, 1.0)));
        assert_eq!(parse("logo.ios@2x.png"), Some(("logo.ios.png".into(), "logo.ios".into(), None, 2.0)));
        assert_eq!(parse("a.b.c.png").map(|p| p.1), Some("a.b.c".into()));
        assert_eq!(parse("@2x.png").map(|p| p.1), Some("@2x".into()));
        assert_eq!(parse("noext"), None);
        assert_eq!(parse(".png"), None);
        assert!(is_one_scale("logo@2x.png") && is_one_scale("logo@1.5x.png") && is_one_scale("@2x.png"));
        assert!(!is_one_scale("logo.png") && !is_one_scale("me@home.png") && !is_one_scale("a@1.x.png") && !is_one_scale("a@.5x.png"));
    }

    #[test]
    fn android_resource_names_follow_the_android_gradle_plugin() {
        for ok in ["a", "_icon", "lib_media_x2", "icon2x", "var", "record", "classes"] {
            assert_eq!(android_name_problem(ok), None, "{ok}");
        }
        for (bad, why) in [
            ("", "empty"),
            ("404", "letter"),
            ("2x_icon", "letter"),
            ("class", "keyword"),
            ("goto", "keyword"),
            ("null", "keyword"),
            ("_", "keyword"),
        ] {
            assert!(android_name_problem(bad).is_some_and(|p| p.contains(why)), "{bad}: {:?}", android_name_problem(bad));
        }
    }

    #[test]
    fn android_names_and_folders_follow_react_native() {
        assert_eq!(android_resource_identifier("assets/lib/My Images", "Big-Logo"), "lib_myimages_biglogo");
        assert_eq!(android_resource_identifier("assets", "logo"), "logo");
        assert_eq!(android_resource_identifier("assets/assets/img", "x"), "assets_img_x");
        assert_eq!(android_resource_identifier("assets/node_modules/@scope/pkg", "back-icon"), "node_modules_scope_pkg_backicon");
        assert_eq!(android_folder("png", 0.75), "drawable-ldpi");
        assert_eq!(android_folder("png", 1.0), "drawable-mdpi");
        assert_eq!(android_folder("png", 1.5), "drawable-hdpi");
        assert_eq!(android_folder("webp", 4.0), "drawable-xxxhdpi");
        assert_eq!(android_folder("png", 2.5), "drawable-400dpi");
        assert_eq!(android_folder("ttf", 1.0), "raw");
        assert_eq!(android_folder("PNG", 1.0), "raw");
    }

    #[test]
    fn ios_keeps_the_scales_that_react_natives_cli_copies() {
        assert_eq!(ios_scales(&[1.0, 1.5, 2.0, 3.0, 4.0]), [1.0, 2.0, 3.0]);
        assert_eq!(ios_scales(&[1.5, 4.0, 5.0]), [4.0]);
        assert_eq!(ios_scales(&[0.5, 1.5]), [1.5]);
        assert_eq!(ios_scales(&[]), Vec::<f64>::new());
    }

    #[test]
    fn sizes_are_read_from_the_headers() {
        assert_eq!(gif_size(b"GIF89a\x0c\x00\x09\x00\0\0"), Some((12, 9)));
        assert_eq!(gif_size(b"GIF90a\x0c\x00\x09\x00\0\0"), None);
        assert_eq!(png_size(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x03\0\0\0\x02"), Some((3, 2)));
        assert_eq!(png_size(b"\x89PNG\r\n\x1a\n\0\0\0\x0cIHDR\0\0\0\x03\0\0\0\x02"), None);
        // A PNG file with a JPEG extension is still read.
        assert_eq!(image_size("jpg", b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x03\0\0\0\x02"), Some((3, 2)));
        assert_eq!(image_size("png", b"plain text, no image"), None);
        assert_eq!(js_number(4.5), "4.5");
        assert_eq!(js_number(2.0), "2");
    }

    /// A BMP file header and a BITMAPINFOHEADER start (26 bytes) of `w` × `h`.
    fn bmp_info(w: i32, h: i32) -> Vec<u8> {
        [&b"BM"[..], &[0; 12], &40u32.to_le_bytes(), &w.to_le_bytes(), &h.to_le_bytes()].concat()
    }

    /// A BMP file header and a BITMAPCOREHEADER start (22 bytes) of `w` × `h`.
    fn bmp_core(w: u16, h: u16) -> Vec<u8> {
        [&b"BM"[..], &[0; 12], &12u32.to_le_bytes(), &w.to_le_bytes(), &h.to_le_bytes()].concat()
    }

    #[test]
    fn bmp_sizes_are_read_from_the_info_and_the_core_header() {
        assert_eq!(bmp_size(&bmp_info(16, 12)), Some((16, 12)));
        // A negative height is a top-down bitmap: the size is its absolute value, also for i32::MIN.
        assert_eq!(bmp_size(&bmp_info(16, -12)), Some((16, 12)));
        assert_eq!(bmp_size(&bmp_info(1, i32::MIN)), Some((1, 2_147_483_648)));
        assert_eq!(bmp_size(&bmp_core(7, 5)), Some((7, 5)));
        assert_eq!(image_size("bmp", &bmp_info(3, 2)), Some((3, 2)));
        // A BMP with another extension is still read.
        assert_eq!(image_size("png", &bmp_info(3, 2)), Some((3, 2)));
    }

    #[test]
    fn a_bmp_header_that_is_cut_short_or_has_no_magic_has_no_size() {
        let info = bmp_info(16, 12);
        for cut in 0..info.len() {
            assert_eq!(bmp_size(&info[..cut]), None, "the info header cut to {cut} bytes");
        }
        let core = bmp_core(7, 5);
        for cut in 0..core.len() {
            assert_eq!(bmp_size(&core[..cut]), None, "the core header cut to {cut} bytes");
        }
        assert_eq!(bmp_size(&info[1..]), None);
        assert_eq!(bmp_size(&[&b"MB"[..], &info[2..]].concat()), None);
    }
}
