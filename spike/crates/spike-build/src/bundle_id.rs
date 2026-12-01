//! Spike 2, Task 5: the bundle id, a hash of the build inputs. The same inputs give the same id on any machine,
//! and the id is independent of the directory that holds the app (paths are relative, with `/`).
//! Inputs: every file of the app outside the excluded directories (sources, assets, global.css, package.json,
//! pnpm-lock.yaml, configs), the platform, the bytecode version, the Hermes compiler for it, and the build tool's version.
use std::path::Path;

use sha2::{Digest, Sha256};

const EXCLUDED: &[&str] = &["node_modules", "ios", "android", "dist", "e2e", "test-results", "build"];

pub fn compute(app: &Path, platform: &str, bytecode_version: u32) -> anyhow::Result<String> {
    let mut files: Vec<(String, std::path::PathBuf)> = walkdir::WalkDir::new(app)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0 || !(name.starts_with('.') || (e.depth() == 1 && EXCLUDED.contains(&name.as_ref())))
        })
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file() && !e.file_name().to_string_lossy().ends_with(".log"))
        .map(|e| (e.path().strip_prefix(app).unwrap().to_string_lossy().replace('\\', "/"), e.into_path()))
        .collect();
    files.sort();
    let mut hasher = Sha256::new();
    hasher.update(format!("spike-build {}\nplatform {platform}\nhbc {bytecode_version}\n", env!("CARGO_PKG_VERSION")));
    let compiler = crate::hermes::compiler_bytes(bytecode_version).ok_or(crate::hermes::UnknownVersion(bytecode_version))?;
    hasher.update(Sha256::digest(compiler));
    for (name, path) in &files {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(std::fs::read(path)?));
    }
    let digest = hasher.finalize();
    Ok(digest.iter().take(10).map(|b| format!("{b:02x}")).collect())
}
