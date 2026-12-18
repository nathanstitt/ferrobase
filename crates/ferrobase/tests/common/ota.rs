//! Build outputs of `build-native` made by the test, with real sizes and hashes in `native.json`: no app, no
//! bundler and no compiler.
use std::collections::BTreeMap;
use std::path::Path;

use ferrobase_build::{FileEntry, IosLinkSet, NATIVE_FORMAT_VERSION, NativeManifest};
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The asset path of the platform's one asset file.
pub fn asset_path(platform: &str) -> &'static str {
    if platform == "android" { "drawable-mdpi/a.png" } else { "assets/a.png" }
}

/// Writes `files` (path, bytes) and `native.json` into `dir`, and gives the manifest.
fn write_bundle(
    dir: &Path,
    platform: &str,
    fingerprint: Option<&str>,
    label: &str,
    launch: &str,
    bytecode_version: Option<u32>,
    files: &[(String, Vec<u8>)],
) -> NativeManifest {
    let mut entries = BTreeMap::new();
    for (path, bytes) in files {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        entries.insert(path.clone(), FileEntry { bytes: bytes.len() as u64, sha256: hex(&Sha256::digest(bytes)) });
    }
    let manifest = NativeManifest {
        bundle_id: hex(&Sha256::digest(label.as_bytes()))[..20].to_string(),
        bytecode_version,
        files: entries,
        fingerprint: fingerprint.map(String::from),
        format_version: NATIVE_FORMAT_VERSION,
        // An iOS build always records its link set; this bundle uses no group.
        ios_link_set: (platform == "ios").then(IosLinkSet::default),
        launch: launch.to_string(),
        native_modules: Vec::new(),
        platform: platform.to_string(),
    };
    std::fs::write(dir.join("native.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    manifest
}

/// A valid plain JavaScript build output in `dir`: `bundle.js` with the text `// <label>`, one asset, `native.json`.
pub fn plain_bundle(dir: &Path, platform: &str, fingerprint: Option<&str>, label: &str) -> NativeManifest {
    let files = [
        ("bundle.js".to_string(), format!("// {label}\n").into_bytes()),
        (asset_path(platform).to_string(), format!("png {label}").into_bytes()),
    ];
    write_bundle(dir, platform, fingerprint, label, "bundle.js", None, &files)
}

/// The same with `bundle.hbc`, whose bytes 8 to 11 are `version` (little-endian), and `bytecodeVersion` = `version`.
pub fn hbc_bundle(dir: &Path, platform: &str, fingerprint: Option<&str>, label: &str, version: u32) -> NativeManifest {
    let mut hbc = 0x1f19_03c1_03bc_1fc6_u64.to_le_bytes().to_vec();
    hbc.extend(version.to_le_bytes());
    hbc.extend(format!("// {label}\n").into_bytes());
    let files = [("bundle.hbc".to_string(), hbc), (asset_path(platform).to_string(), format!("png {label}").into_bytes())];
    write_bundle(dir, platform, fingerprint, label, "bundle.hbc", Some(version), &files)
}

/// Writes `native.json` of `dir` again for `manifest` (after a test changed the list).
pub fn write_manifest(dir: &Path, manifest: &NativeManifest) {
    std::fs::write(dir.join("native.json"), serde_json::to_string_pretty(manifest).unwrap()).unwrap();
}
