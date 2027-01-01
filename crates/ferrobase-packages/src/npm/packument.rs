//! The packument of the registry and npm's pick of a version (rulings 10, 11, 29).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::{Integrity, NpmError, NpmName, NpmRange, NpmVersion, Request, clip};

/// The most versions that one packument may hold (ruling 29).
const MAX_VERSIONS: usize = 10_000;
/// The range of an optional peer that only `peerDependenciesMeta` names (npm's reading).
const ANY_RANGE: &str = "*";

/// The platform of the server: `os` and `cpu` with npm's names (`linux`, `darwin`; `x64`, `arm64`), `libc` (`glibc`,
/// `musl`, or none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    /// `process.platform` of npm.
    pub os: String,
    /// `process.arch` of npm.
    pub cpu: String,
    /// The C library; none on a platform that is not Linux.
    pub libc: Option<String>,
}

impl Platform {
    /// The platform of this process (`std::env::consts` with the names of npm, and `musl` when built for musl).
    #[must_use]
    pub fn current() -> Platform {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            other => other,
        };
        let cpu = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            "x86" => "ia32",
            other => other,
        };
        let libc = match (os, cfg!(target_env = "musl")) {
            ("linux", true) => Some("musl"),
            ("linux", false) => Some("glibc"),
            _ => None,
        };
        Platform { os: os.to_owned(), cpu: cpu.to_owned(), libc: libc.map(str::to_owned) }
    }

    /// npm's rule for the `os`, `cpu` and `libc` lists of a version: an empty list matches; `!x` excludes `x`; else the
    /// value must be named. With no libc on this platform, the `libc` list is not checked (as npm does off Linux).
    #[must_use]
    pub fn matches(&self, meta: &VersionMeta) -> bool {
        self.matches_lists(&meta.os, &meta.cpu, &meta.libc)
    }

    /// The rule of `matches` for the lists alone (a lock row stores them).
    #[must_use]
    pub fn matches_lists(&self, os: &[String], cpu: &[String], libc: &[String]) -> bool {
        let libc_fits = self.libc.as_deref().is_none_or(|own| list_allows(libc, own));
        list_allows(os, &self.os) && list_allows(cpu, &self.cpu) && libc_fits
    }
}

/// True when `value` passes `list`: no listed `!value`, and either no value is named or `value` is named. A list of
/// the one item `any` matches all (old packages write it).
fn list_allows(list: &[String], value: &str) -> bool {
    if matches!(list, [only] if only == "any") {
        return true;
    }
    let excluded = list.iter().any(|item| item.strip_prefix('!') == Some(value));
    let mut named = list.iter().filter(|item| !item.starts_with('!')).peekable();
    let named_value = named.peek().is_none() || named.any(|item| item == value);
    !excluded && named_value
}

/// One version of a packument (the abbreviated fields; ruling 4).
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools, reason = "the fields of the packument, as the registry gives them")]
pub struct VersionMeta {
    /// The version.
    pub version: NpmVersion,
    /// `dependencies`.
    pub dependencies: BTreeMap<String, String>,
    /// `optionalDependencies`.
    pub optional_dependencies: BTreeMap<String, String>,
    /// `peerDependencies`; with each optional peer that only `peerDependenciesMeta` names, as range `*`.
    pub peer_dependencies: BTreeMap<String, String>,
    /// The peers that `peerDependenciesMeta` marks optional.
    pub optional_peers: BTreeSet<String>,
    /// The dependencies that the tarball bundles.
    pub bundled: BTreeSet<String>,
    /// `os`.
    pub os: Vec<String>,
    /// `cpu`.
    pub cpu: Vec<String>,
    /// `libc`.
    pub libc: Vec<String>,
    /// True when the version has a deprecation message.
    pub deprecated: bool,
    /// `hasInstallScript`.
    pub has_install_script: bool,
    /// `dist.tarball`.
    pub tarball: String,
    /// `dist.integrity`, as the registry gives it.
    pub integrity: Option<String>,
    /// `dist.shasum` (sha1).
    pub shasum: Option<String>,
}

impl VersionMeta {
    /// The `sha512` value of the tarball of this version of the package `name`.
    ///
    /// # Errors
    /// `npm_integrity_missing` when the version has no `sha512` value (also with only a sha1 value; the message names
    /// the package and the version), `npm_metadata` for a value that is not a `sha512` value.
    pub fn integrity(&self, name: &NpmName) -> Result<Integrity, NpmError> {
        let text = self.integrity.as_deref().unwrap_or_default();
        Integrity::parse(text)
            .map_err(|error| NpmError::new(error.code, format!("{}@{}: {}", name.as_str(), self.version.as_str(), error.message)))
    }

    /// True when the version has no pre-release part.
    fn is_release(&self) -> bool {
        !self.version.is_pre_release()
    }
}

/// The packument of one package.
#[derive(Debug, Clone)]
pub struct Packument {
    /// The name.
    pub name: NpmName,
    /// The dist-tags: tag to version text.
    pub dist_tags: BTreeMap<String, String>,
    /// The versions by their text.
    pub versions: BTreeMap<String, VersionMeta>,
}

impl Packument {
    /// Reads a packument. A version whose key is no version, or whose `version` differs from its key, is skipped.
    ///
    /// # Errors
    /// `npm_metadata` (not JSON, no `name`, a name that is not `expected`, a field of a wrong type); `npm_too_large`
    /// for more than 10 000 versions.
    pub fn parse(bytes: &[u8], expected: &NpmName) -> Result<Packument, NpmError> {
        let root: Value = ferrobase_json::from_slice(bytes)
            .map_err(|error| metadata(expected, format!("the packument is not JSON ({})", clip(&error.to_string()))))?;
        let root = root.as_object().ok_or_else(|| metadata(expected, "the packument is not an object"))?;
        let name = root.get("name").and_then(Value::as_str).ok_or_else(|| metadata(expected, "the packument has no name"))?;
        if name != expected.as_str() {
            return Err(metadata(expected, format!("the packument is of \"{}\"", clip(name))));
        }
        let dist_tags = string_map(root.get("dist-tags"), "dist-tags").map_err(|reason| metadata(expected, reason))?;
        let none = Map::new();
        let versions = match root.get("versions") {
            None | Some(Value::Null) => &none,
            Some(Value::Object(versions)) => versions,
            Some(_) => return Err(metadata(expected, "versions is not an object")),
        };
        if versions.len() > MAX_VERSIONS {
            return Err(NpmError::new(
                "npm_too_large",
                format!("the packument of {} has more than {MAX_VERSIONS} versions", expected.as_str()),
            ));
        }
        let mut kept = BTreeMap::new();
        for (key, entry) in versions {
            // npm tolerates an old entry that is malformed; it is not pickable, and the rest of the packument works.
            match read_version(key, entry) {
                Ok(Some(meta)) => {
                    kept.insert(key.clone(), meta);
                }
                Ok(None) => {}
                Err(reason) => {
                    tracing::warn!(package = expected.as_str(), version = %clip(key), %reason, "skipped a malformed version entry");
                }
            }
        }
        Ok(Packument { name: expected.clone(), dist_tags, versions: kept })
    }

    /// The version that `request` picks (ruling 10); `None` when none fits. A tag picks its version; a range picks the
    /// first of `candidates`.
    #[must_use]
    pub fn pick(&self, request: &Request) -> Option<&VersionMeta> {
        match request {
            Request::Tag(tag) => self.dist_tags.get(tag).and_then(|version| self.versions.get(version)),
            Request::Range(range) => self.candidates(Some(range)).into_iter().next(),
        }
    }

    /// Each version that satisfies `range` (none is `*`), in the order of ruling 10: the `latest` version when it
    /// satisfies, then the others that are not deprecated from the highest, then the deprecated ones from the highest. A
    /// pre-release is in the list only when the range names a pre-release of its `major.minor.patch`.
    #[must_use]
    pub fn candidates(&self, range: Option<&NpmRange>) -> Vec<&VersionMeta> {
        let fits = |meta: &&VersionMeta| range.map_or_else(|| meta.is_release(), |range| range.satisfies(&meta.version));
        // As npm-pick-manifest does, the range `*` takes `latest` even when it is a pre-release.
        let star = range.is_none_or(|range| matches!(range.as_str().trim(), "" | "*" | "x" | "X"));
        let latest = self.dist_tags.get("latest").and_then(|version| self.versions.get(version)).filter(|meta| star || fits(meta));
        let mut rest: Vec<&VersionMeta> =
            self.versions.values().filter(fits).filter(|meta| latest.is_none_or(|latest| !std::ptr::eq(*meta, latest))).collect();
        rest.sort_by(|left, right| right.version.cmp(&left.version));
        let (current, deprecated): (Vec<&VersionMeta>, Vec<&VersionMeta>) = rest.into_iter().partition(|meta| !meta.deprecated);
        latest.into_iter().chain(current).chain(deprecated).collect()
    }
}

fn metadata(name: &NpmName, reason: impl std::fmt::Display) -> NpmError {
    NpmError::new("npm_metadata", format!("the packument of {}: {reason}", name.as_str()))
}

/// One version entry, or `None` for an entry that is skipped.
fn read_version(key: &str, entry: &Value) -> Result<Option<VersionMeta>, String> {
    if NpmVersion::parse(key).is_err() {
        return Ok(None);
    }
    let entry = entry.as_object().ok_or("the entry is not an object")?;
    if entry.get("version").and_then(Value::as_str) != Some(key) {
        return Ok(None);
    }
    let dist = entry.get("dist").and_then(Value::as_object).ok_or("dist is missing")?;
    let tarball = dist.get("tarball").and_then(Value::as_str).ok_or("dist.tarball is missing")?.to_owned();
    let integrity = optional_string(dist.get("integrity"), "dist.integrity")?;
    let shasum = optional_string(dist.get("shasum"), "dist.shasum")?;
    let mut meta = read_fields(entry, tarball, integrity)?;
    meta.shasum = shasum;
    Ok(Some(meta))
}

impl VersionMeta {
    /// The fields of the `package.json` of a git tree. `resolved` is `git+https://<identity>`, `integrity` the tree
    /// value; the version must be a semver version. The name is not read here (the loader checks it).
    ///
    /// # Errors
    /// The reason: not JSON, not an object, no `version` or one that is no version, a field of a wrong type.
    pub fn from_package_json(bytes: &[u8], resolved: String, integrity: String) -> Result<VersionMeta, String> {
        let root: Value =
            ferrobase_json::from_slice(bytes).map_err(|error| format!("package.json is not JSON ({})", clip(&error.to_string())))?;
        let entry = root.as_object().ok_or("package.json is not an object")?;
        read_fields(entry, resolved, Some(integrity))
    }
}

/// The fields of one version entry of a packument, or of a `package.json`: all but `dist`, which the caller reads.
fn read_fields(entry: &Map<String, Value>, tarball: String, integrity: Option<String>) -> Result<VersionMeta, String> {
    let text = entry.get("version").and_then(Value::as_str).ok_or("version is missing or not a string")?;
    let version = NpmVersion::parse(text).map_err(|_| format!("the version \"{}\" is not a semver version", clip(text)))?;
    let dependencies = string_map(entry.get("dependencies"), "dependencies")?;
    let optional_dependencies = string_map(entry.get("optionalDependencies"), "optionalDependencies")?;
    let mut peer_dependencies = string_map(entry.get("peerDependencies"), "peerDependencies")?;
    let optional_peers = optional_peers(entry.get("peerDependenciesMeta"), &mut peer_dependencies)?;
    let bundled = bundled(entry, &dependencies)?;
    Ok(VersionMeta {
        version,
        dependencies,
        optional_dependencies,
        peer_dependencies,
        optional_peers,
        bundled,
        os: string_list(entry.get("os"), "os")?,
        cpu: string_list(entry.get("cpu"), "cpu")?,
        libc: string_list(entry.get("libc"), "libc")?,
        deprecated: deprecated(entry.get("deprecated"))?,
        has_install_script: boolean(entry.get("hasInstallScript"), "hasInstallScript")?,
        tarball,
        integrity,
        shasum: None,
    })
}

/// The optional peers; a name that is not in `peers` is added there with the range `*` (npm's reading).
fn optional_peers(meta: Option<&Value>, peers: &mut BTreeMap<String, String>) -> Result<BTreeSet<String>, String> {
    let mut optional = BTreeSet::new();
    let Some(meta) = object(meta, "peerDependenciesMeta")? else {
        return Ok(optional);
    };
    for (name, value) in meta {
        let value = value.as_object().ok_or("a value of peerDependenciesMeta is not an object")?;
        if boolean(value.get("optional"), "peerDependenciesMeta.optional")? {
            optional.insert(name.clone());
            peers.entry(name.clone()).or_insert_with(|| ANY_RANGE.to_owned());
        }
    }
    Ok(optional)
}

/// The bundled names: `bundleDependencies` (or `bundledDependencies`) as `true` (each dependency) or a list.
fn bundled(entry: &Map<String, Value>, dependencies: &BTreeMap<String, String>) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for key in ["bundleDependencies", "bundledDependencies"] {
        match entry.get(key) {
            None | Some(Value::Null | Value::Bool(false)) => {}
            Some(Value::Bool(true)) => names.extend(dependencies.keys().cloned()),
            Some(list) => names.extend(string_list(Some(list), key)?),
        }
    }
    Ok(names)
}

/// `deprecated` is a message (an empty one is none) or a flag.
fn deprecated(value: Option<&Value>) -> Result<bool, String> {
    match value {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(Value::String(message)) => Ok(!message.is_empty()),
        Some(_) => Err("deprecated is not a string".to_owned()),
    }
}

fn boolean(value: Option<&Value>, field: &str) -> Result<bool, String> {
    match value {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(format!("{field} is not a boolean")),
    }
}

fn optional_string(value: Option<&Value>, field: &str) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{field} is not a string")),
    }
}

fn object<'a>(value: Option<&'a Value>, field: &str) -> Result<Option<&'a Map<String, Value>>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(format!("{field} is not an object")),
    }
}

/// An object of text values; none is empty.
fn string_map(value: Option<&Value>, field: &str) -> Result<BTreeMap<String, String>, String> {
    let Some(map) = object(value, field)? else {
        return Ok(BTreeMap::new());
    };
    map.iter()
        .map(|(key, value)| match value.as_str() {
            Some(text) => Ok((key.clone(), text.to_owned())),
            None => Err(format!("a value of {field} is not a string")),
        })
        .collect()
}

/// A list of texts; a single text is a list of one (npm reads `"os": "linux"` so); none is empty.
fn string_list(value: Option<&Value>, field: &str) -> Result<Vec<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(text)) => Ok(vec![text.clone()]),
        Some(Value::Array(items)) => {
            items.iter().map(|item| item.as_str().map(str::to_owned).ok_or_else(|| format!("an item of {field} is not a string"))).collect()
        }
        Some(_) => Err(format!("{field} is not a list")),
    }
}
