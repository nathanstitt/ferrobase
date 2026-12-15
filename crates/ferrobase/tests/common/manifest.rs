//! The `manifest.ts` of a test package.
use std::path::Path;

/// Writes `packages/<name>/manifest.ts` of `app`: a manifest of the name, the version `1.0.0` and the peers `peers`
/// (and `ferrobase: '*'` unless `peers` has a range of `ferrobase`), with no import, so a test app needs no
/// `node_modules`. The directory of the package is made when it is not there.
pub fn write_manifest(app: &Path, name: &str, peers: &[(&str, &str)]) {
    let directory = app.join("packages").join(name);
    std::fs::create_dir_all(&directory).unwrap();
    let mut entries: Vec<String> = Vec::new();
    if !peers.iter().any(|(peer, _)| *peer == "ferrobase") {
        entries.push("ferrobase: '*'".to_string());
    }
    entries.extend(peers.iter().map(|(peer, range)| format!("{peer}: '{range}'")));
    let versions = entries.join(", ");
    let text = format!(
        "export default {{ name: '{name}', version: '1.0.0', description: 'Test package {name}', peerVersions: {{ {versions} }} }}\n"
    );
    std::fs::write(directory.join("manifest.ts"), text).unwrap();
}
