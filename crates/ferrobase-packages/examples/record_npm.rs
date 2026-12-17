//! Records real npm packages for the check of spec 24, risk 5 (plan 4g, Task 10, ruling 26). Not a test: it is the only
//! code of this crate that is run on purpose against a public registry, and `cargo test` only compiles it.
//!
//! `cargo run -p ferrobase-packages --example record_npm -- <out dir> <name@version>…` reads the abbreviated packument
//! of each name and writes it, as the registry served it, to `<out dir>/<url_part>.json`. For each listed version it
//! reads the tarball and writes it to `<out dir>/tarballs/<dir_part>-<version>.tgz`. A tarball is checked against the
//! `sha512` integrity of its packument entry; a version with no `sha512` (only `ms@0.1.0`) is checked against its
//! `shasum` (sha1) instead (pre-flight F34). The recorder never writes over a file: it stops with an error.
//!
//! One change is made to a packument: when it is longer than 512 KiB (a package that publishes a pre-release for each
//! commit, such as `use-sync-external-store` with 2 400 versions), each version that has a pre-release part and is not
//! listed is dropped, with each dist-tag that names one. The pick never takes such a version for a range that does not
//! name a pre-release, so the pick on the rest is the pick on the whole list.
//!
//! The registry is `https://registry.npmjs.org/`, with no token (read only).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use ferrobase_packages::npm::{HttpRegistry, NpmName, Packument, Registry, RegistrySettings, VersionMeta};
use serde_json::Value;
use sha1::{Digest, Sha1};

/// A packument longer than this is recorded with no unlisted pre-release version (the header says why).
const MAX_WHOLE_PACKUMENT: usize = 512 * 1024;

/// The public registry.
const REGISTRY: &str = "https://registry.npmjs.org/";
/// The most bytes of one tarball.
const MAX_TARBALL_BYTES: u64 = 64 * 1024 * 1024;

#[tokio::main]
async fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Err(message) = run(&arguments).await {
        eprintln!("record_npm: {message}");
        std::process::exit(1);
    }
}

async fn run(arguments: &[String]) -> Result<(), String> {
    let Some((out, specs)) = arguments.split_first() else {
        return Err("usage: record_npm <out dir> <name@version>...".to_owned());
    };
    if specs.is_empty() {
        return Err("no name@version is listed".to_owned());
    }
    let wanted = group(specs)?;
    let settings = RegistrySettings::new(REGISTRY, None, MAX_TARBALL_BYTES).map_err(|error| error.to_string())?;
    let registry = HttpRegistry::new(settings).map_err(|error| error.to_string())?;
    let out = Path::new(out);
    fs::create_dir_all(out.join("tarballs")).map_err(|error| format!("create {}: {error}", out.display()))?;
    for (name, versions) in &wanted {
        record_package(&registry, out, name, versions).await?;
    }
    Ok(())
}

/// The listed versions of each name, in name order.
fn group(specs: &[String]) -> Result<BTreeMap<NpmName, Vec<String>>, String> {
    let mut wanted: BTreeMap<NpmName, Vec<String>> = BTreeMap::new();
    for spec in specs {
        let (name, version) =
            spec.rsplit_once('@').filter(|(name, _)| !name.is_empty()).ok_or_else(|| format!("{spec} is not name@version"))?;
        let name = NpmName::parse(name).map_err(|error| error.to_string())?;
        wanted.entry(name).or_default().push(version.to_owned());
    }
    Ok(wanted)
}

async fn record_package(registry: &HttpRegistry, out: &Path, name: &NpmName, versions: &[String]) -> Result<(), String> {
    let served = registry.packument(name).await.map_err(|error| error.to_string())?;
    let bytes = if served.len() > MAX_WHOLE_PACKUMENT { drop_prereleases(&served, versions)? } else { served };
    let packument = Packument::parse(&bytes, name).map_err(|error| error.to_string())?;
    write_new(&out.join(format!("{}.json", name.url_part())), &bytes)?;
    println!("{}: packument, {} versions, {} bytes", name.as_str(), packument.versions.len(), bytes.len());
    for version in versions {
        let meta = packument.versions.get(version).ok_or_else(|| format!("{}@{version} is not in the packument", name.as_str()))?;
        let tarball = registry.tarball(name, &meta.tarball).await.map_err(|error| error.to_string())?;
        check(name, meta, &tarball)?;
        write_new(&out.join("tarballs").join(format!("{}-{version}.tgz", name.dir_part())), &tarball)?;
        println!("{}@{version}: tarball, {} bytes", name.as_str(), tarball.len());
    }
    Ok(())
}

/// `served` with no unlisted pre-release version and no dist-tag that names a dropped version.
fn drop_prereleases(served: &[u8], listed: &[String]) -> Result<Vec<u8>, String> {
    let mut root: Value = serde_json::from_slice(served).map_err(|error| format!("the packument is not JSON: {error}"))?;
    let dropped: Vec<String> = root
        .get("versions")
        .and_then(Value::as_object)
        .map(|versions| versions.keys().filter(|key| key.contains('-') && !listed.contains(key)).cloned().collect())
        .unwrap_or_default();
    if let Some(versions) = root.get_mut("versions").and_then(Value::as_object_mut) {
        versions.retain(|key, _| !dropped.contains(key));
    }
    if let Some(tags) = root.get_mut("dist-tags").and_then(Value::as_object_mut) {
        tags.retain(|_, version| version.as_str().is_none_or(|version| !dropped.iter().any(|gone| gone == version)));
    }
    serde_json::to_vec(&root).map_err(|error| format!("the packument is not written: {error}"))
}

/// Checks `tarball` against the `sha512` value of `meta`, or with none against its `shasum` (sha1).
fn check(name: &NpmName, meta: &VersionMeta, tarball: &[u8]) -> Result<(), String> {
    let label = format!("{}@{}", name.as_str(), meta.version.as_str());
    if meta.integrity.as_deref().is_some_and(|text| text.contains("sha512-")) {
        let integrity = meta.integrity(name).map_err(|error| error.to_string())?;
        return if integrity.matches(tarball) { Ok(()) } else { Err(format!("{label}: the tarball does not match its sha512 value")) };
    }
    let shasum = meta.shasum.as_deref().ok_or_else(|| format!("{label}: the packument has no sha512 value and no shasum"))?;
    let actual = data_encoding::HEXLOWER.encode(&Sha1::digest(tarball));
    if actual == shasum.to_ascii_lowercase() {
        println!("{label}: no sha512 value; checked against its shasum");
        Ok(())
    } else {
        Err(format!("{label}: the tarball does not match its shasum"))
    }
}

/// Writes `bytes` to a new file; an existing file is an error.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("{} is not written: {error}", path.display()))?;
    file.write_all(bytes).map_err(|error| format!("{}: {error}", path.display()))
}
