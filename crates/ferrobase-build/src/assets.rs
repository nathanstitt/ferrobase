//! Hashed assets of the web build: the files that code imports (`import logo from './logo.png'`) and the
//! files that CSS names with `url()`.
//!
//! Each asset is copied to `<out>/assets/<name>-<hash>.<ext>`. `<hash>` is the first 16 hex characters of
//! the SHA-256 of the file's bytes, so the same bytes give the same name on every machine, the same file
//! imported from two places is one file, and two different files with one base name are two files.
//! `<name>` is the base name with every character outside `[A-Za-z0-9._-]` replaced by `_`: no path of
//! the build machine and no odd character reaches a URL. An SVG file is copied as it is; an SVG that a
//! browser opens directly from the app's origin can run script, which is a matter for the app's docs.
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Mutex, PoisonError},
};

use sha2::{Digest, Sha256};

use crate::error::{BuildError, io};

/// The file types that the build copies as assets, by extension (lower case): images, fonts, media and PDF.
/// Any other type that is no code and no CSS is an error when code imports it.
pub(crate) const ASSET_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "avif", "svg", "ico", // images
    "woff", "woff2", "ttf", "otf", "eot", // fonts
    "mp4", "webm", "mp3", "wav", "ogg", // media
    "pdf",
];

/// The types that Rolldown bundles as code: scripts, JSON and text (`.txt` is a string module).
pub(crate) const CODE_EXTENSIONS: &[&str] = &["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "json", "txt"];

/// The extension of `path`, in lower case, or an empty string.
pub(crate) fn extension(path: &str) -> String {
    Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase()
}

/// Whether `ext` (lower case) is a type that the build copies as an asset.
pub(crate) fn is_asset_extension(ext: &str) -> bool {
    ASSET_EXTENSIONS.contains(&ext)
}

/// The first 16 hex characters of the SHA-256 of `bytes`.
pub(crate) fn content_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// `<name>-<hash>.<ext>`, with the name restricted to `[A-Za-z0-9._-]`. A leading dot becomes `_`.
pub(crate) fn asset_file_name(stem: &str, ext: &str, bytes: &[u8]) -> String {
    let mut name: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    if name.is_empty() {
        name.push_str("asset");
    }
    if name.starts_with('.') {
        name.replace_range(0..1, "_");
    }
    format!("{name}-{}.{ext}", content_hash(bytes))
}

/// The assets that one build wrote to `<out>/assets`. Shared by the plugin (imports from code) and the
/// CSS step (`url()`); a file is written once whoever asks for it.
#[derive(Debug)]
pub(crate) struct AssetSink {
    out: std::path::PathBuf,
    written: Mutex<BTreeSet<String>>,
}

impl AssetSink {
    pub(crate) fn new(out: &Path) -> Self {
        Self { out: out.to_path_buf(), written: Mutex::new(BTreeSet::new()) }
    }

    /// Copies `file` to `assets/` under its hashed name and returns that name.
    pub(crate) fn emit(&self, file: &Path) -> Result<String, BuildError> {
        let bytes = std::fs::read(file).map_err(io("read", file))?;
        let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
        let ext = extension(&file.to_string_lossy());
        self.emit_bytes(stem, &ext, &bytes)
    }

    /// Writes `bytes` to `assets/<stem>-<hash>.<ext>` and returns that name.
    pub(crate) fn emit_bytes(&self, stem: &str, ext: &str, bytes: &[u8]) -> Result<String, BuildError> {
        let name = asset_file_name(stem, ext, bytes);
        self.emit_named(&name, bytes)?;
        Ok(name)
    }

    /// Writes `bytes` to `assets/<name>` (a name that the caller made) and returns the name.
    pub(crate) fn emit_named(&self, name: &str, bytes: &[u8]) -> Result<String, BuildError> {
        let name = name.to_string();
        // A poisoned set holds plain names, so it is still usable. The lock is held over the write so
        // that two files with one name (the same bytes) never write at the same time.
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if !written.contains(&name) {
            let dir = self.out.join("assets");
            std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
            let target = dir.join(&name);
            std::fs::write(&target, bytes).map_err(io("write", target))?;
            written.insert(name.clone());
        }
        Ok(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_names_have_name_hash_and_extension_and_follow_the_content() {
        let a = asset_file_name("logo", "png", b"one");
        assert_eq!(a, asset_file_name("logo", "png", b"one"));
        assert_ne!(a, asset_file_name("logo", "png", b"two"));
        let hash = a.strip_prefix("logo-").unwrap().strip_suffix(".png").unwrap();
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
        // SHA-256 of "one", first 8 bytes.
        assert_eq!(hash, "7692c3ad3540bb80");
    }

    #[test]
    fn names_are_restricted_to_safe_characters() {
        let name = asset_file_name("we ird&é/..", "png", b"x");
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')), "{name}");
        assert!(asset_file_name(".hidden", "png", b"x").starts_with("_hidden-"));
        assert!(asset_file_name("", "png", b"x").starts_with("asset-"));
    }

    #[test]
    fn the_sink_writes_a_file_once_and_lists_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("logo.svg");
        std::fs::write(&src, "<svg/>").unwrap();
        let sink = AssetSink::new(dir.path());
        let name = sink.emit(&src).unwrap();
        assert_eq!(sink.emit(&src).unwrap(), name);
        assert_eq!(std::fs::read(dir.path().join("assets").join(&name)).unwrap(), b"<svg/>");
        assert_eq!(std::fs::read_dir(dir.path().join("assets")).unwrap().count(), 1);
    }
}
