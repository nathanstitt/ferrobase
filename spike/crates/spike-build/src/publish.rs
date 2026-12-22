//! Q6: writes an update in One.Updates format: `<out>/<platform>/<runtimeVersion>/manifest.json` and `assets/<hash>`.
use std::path::{Path, PathBuf};

use base64::Engine;
use sha2::{Digest, Sha256};

/// One names each asset by the SHA-256 of its content, base64url without padding.
fn store(out: &Path, bytes: &[u8]) -> anyhow::Result<String> {
    let hash = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(bytes));
    std::fs::create_dir_all(out.join("assets"))?;
    std::fs::write(out.join("assets").join(&hash), bytes)?;
    Ok(hash)
}

fn iso_now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z", rest / 3_600, rest % 3_600 / 60, rest % 60)
}

fn asset_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> =
        walkdir::WalkDir::new(dir).into_iter().filter_map(Result::ok).map(|e| e.into_path()).filter(|p| p.is_file()).collect();
    files.sort();
    files
}

pub struct Update<'a> {
    pub platform: &'a str,
    pub runtime_version: &'a str,
    pub bundle: &'a Path,
    /// A directory whose files go in the update with their relative paths (the native build's asset output).
    pub assets_dir: Option<&'a Path>,
    pub bundle_id: &'a str,
    /// Spike 2: the manifest id (default: a UUID from the content hash and the time) and createdAt (default: now).
    pub id: Option<&'a str>,
    pub created_at: Option<&'a str>,
}

pub fn publish(out_root: &Path, update: &Update) -> anyhow::Result<String> {
    let out = out_root.join(update.platform).join(update.runtime_version);
    if out.exists() {
        std::fs::remove_dir_all(&out)?;
    }
    std::fs::create_dir_all(&out)?;
    let bundle = std::fs::read(update.bundle)?;
    let launch_hash = store(&out, &bundle)?;
    let mut assets = vec![];
    if let Some(dir) = update.assets_dir {
        for file in asset_files(dir) {
            let hash = store(&out, &std::fs::read(&file)?)?;
            let path = file.strip_prefix(dir)?.display().to_string();
            assets.push(serde_json::json!({ "hash": hash, "url": format!("assets/{hash}"), "path": path }));
        }
    }
    // an id in UUID form, made from the content hash and the time
    let seed = Sha256::digest(format!("{launch_hash}{}", iso_now()).as_bytes());
    let hex: String = seed.iter().take(16).map(|b| format!("{b:02x}")).collect();
    let id = update
        .id
        .map(String::from)
        .unwrap_or_else(|| format!("{}-{}-4{}-a{}-{}", &hex[0..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..32]));
    let manifest = serde_json::json!({
        "id": id,
        "createdAt": update.created_at.map(String::from).unwrap_or_else(iso_now),
        "runtimeVersion": update.runtime_version,
        "launchAsset": { "hash": launch_hash, "url": format!("assets/{launch_hash}"), "path": "main.jsbundle" },
        "assets": assets,
        "metadata": { "bundleId": update.bundle_id },
    });
    std::fs::write(out.join("manifest.json"), serde_json::to_string_pretty(&manifest)?)?;
    Ok(id)
}
