//! Spike 2, Task 6: the runtime fingerprint of a One app's native binary, computed in Rust from the project.
//!
//! fingerprint --app <dir> --bytecode-version <n> [--native-file <file>]... [--json]
//!
//! Inputs (each one a line in the hashed text, sorted):
//!   - the Hermes bytecode version that the binary runs (from the build tool, which owns the compilers);
//!   - React Native's version and the Hermes engine version it pins (sdks/hermes-engine/version.properties);
//!   - each autolinked native package: name, version, and the SHA-256 of its native files
//!     (root *.podspec, ios/, android/ without build output, cpp/, common/, nitrogen/);
//!   - the app's own native config: the SHA-256 of vite.config.ts (One writes Info.plist and AndroidManifest from it);
//!   - Task 8: each --native-file (a native file that the build adds and One's config cannot express, e.g. Android's
//!     network_security_config.xml): its file name and SHA-256.
//! Autolinked packages: the app's dependencies and devDependencies that have native code, plus the four packages that
//! One links for itself (read from one/react-native-config.cjs, `bundledNativePackages`).
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_json(path: &Path) -> anyhow::Result<serde_json::Value> {
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

/// The package directory as Node resolves it from `from` (walks up node_modules directories).
fn resolve_package(from: &Path, name: &str) -> Option<PathBuf> {
    let mut dir = Some(from);
    while let Some(d) = dir {
        let candidate = d.join("node_modules").join(name);
        if candidate.join("package.json").is_file() {
            return candidate.canonicalize().ok();
        }
        dir = d.parent();
    }
    None
}

fn has_native_code(pkg: &Path) -> bool {
    let podspec = std::fs::read_dir(pkg)
        .map(|entries| entries.filter_map(Result::ok).any(|e| e.path().extension().is_some_and(|x| x == "podspec")))
        .unwrap_or(false);
    podspec || pkg.join("android/build.gradle").is_file() || pkg.join("android/build.gradle.kts").is_file()
}

/// SHA-256 over the sorted relative paths and contents of a package's native files.
fn native_hash(pkg: &Path) -> anyhow::Result<(String, usize)> {
    let mut files: Vec<PathBuf> = vec![];
    for entry in std::fs::read_dir(pkg)? {
        let path = entry?.path();
        if path.extension().is_some_and(|x| x == "podspec") {
            files.push(path);
        }
    }
    for dir in ["ios", "android", "cpp", "common", "nitrogen"] {
        let root = pkg.join(dir);
        if !root.is_dir() {
            continue;
        }
        let walker = walkdir::WalkDir::new(&root).into_iter().filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(name.as_ref(), "build" | ".cxx" | ".gradle" | "node_modules") && !name.ends_with(".vxrn.original")
        });
        for entry in walker {
            let entry = entry?;
            if entry.file_type().is_file() {
                files.push(entry.into_path());
            }
        }
    }
    let mut rel: Vec<(String, PathBuf)> =
        files.into_iter().map(|p| (p.strip_prefix(pkg).unwrap().to_string_lossy().replace('\\', "/"), p)).collect();
    rel.sort();
    let mut hasher = Sha256::new();
    for (name, path) in &rel {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(std::fs::read(path)?));
    }
    Ok((hex(&hasher.finalize()), rel.len()))
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let app = PathBuf::from(arg("--app").ok_or_else(|| anyhow::anyhow!("--app <dir>"))?).canonicalize()?;
    let hbc = arg("--bytecode-version").ok_or_else(|| anyhow::anyhow!("--bytecode-version <n>"))?;
    let package = read_json(&app.join("package.json"))?;

    let mut inputs: BTreeSet<String> = BTreeSet::new();
    inputs.insert(format!("hermes-bytecode-version {hbc}"));
    let rn = resolve_package(&app, "react-native").ok_or_else(|| anyhow::anyhow!("react-native not installed"))?;
    inputs.insert(format!("react-native {}", read_json(&rn.join("package.json"))?["version"].as_str().unwrap_or("?")));
    if let Ok(props) = std::fs::read_to_string(rn.join("sdks/hermes-engine/version.properties")) {
        for line in props.lines().filter(|l| l.starts_with("HERMES_VERSION_NAME=")) {
            inputs.insert(format!("hermes-engine {}", &line["HERMES_VERSION_NAME=".len()..]));
        }
    }
    let config = app.join("vite.config.ts");
    if config.is_file() {
        inputs.insert(format!("app-config vite.config.ts {}", hex(&Sha256::digest(std::fs::read(&config)?))));
    }

    for (i, a) in args.iter().enumerate() {
        if a == "--native-file" {
            let file = PathBuf::from(args.get(i + 1).ok_or_else(|| anyhow::anyhow!("--native-file <file>"))?);
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            inputs.insert(format!("app-native-file {name} {}", hex(&Sha256::digest(std::fs::read(&file)?))));
        }
    }

    // (name, resolve-from) for each candidate package
    let mut candidates: Vec<(String, PathBuf)> = vec![];
    for field in ["dependencies", "devDependencies"] {
        if let Some(deps) = package[field].as_object() {
            for name in deps.keys() {
                candidates.push((name.clone(), app.clone()));
            }
        }
    }
    if let Some(one) = resolve_package(&app, "one") {
        let config = std::fs::read_to_string(one.join("react-native-config.cjs")).unwrap_or_default();
        if let Some(start) = config.find("bundledNativePackages = [") {
            let list = &config[start..config[start..].find(']').map(|e| start + e).unwrap_or(config.len())];
            for name in list.split('\'').skip(1).step_by(2) {
                candidates.push((name.to_string(), one.clone()));
            }
        }
    }
    let mut linked = vec![];
    for (name, from) in candidates {
        let Some(dir) = resolve_package(&from, &name) else { continue };
        if !has_native_code(&dir) {
            continue;
        }
        let version = read_json(&dir.join("package.json"))?["version"].as_str().unwrap_or("?").to_string();
        let (hash, count) = native_hash(&dir)?;
        inputs.insert(format!("native {name} {version} {hash}"));
        linked.push((name, version, count));
    }

    let text: String = inputs.iter().map(|l| format!("{l}\n")).collect();
    let fingerprint = hex(&Sha256::digest(text.as_bytes()))[..20].to_string();
    if args.iter().any(|a| a == "--json") {
        let packages: Vec<_> = linked.iter().map(|(n, v, c)| serde_json::json!({"name": n, "version": v, "nativeFiles": c})).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({"fingerprint": fingerprint, "inputs": inputs, "packages": packages}))?
        );
    } else {
        eprint!("{text}");
        println!("{fingerprint}");
    }
    Ok(())
}
