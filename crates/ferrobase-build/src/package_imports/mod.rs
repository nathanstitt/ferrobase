//! Imports between packages by npm name (spec 14.4, plan package-imports): the map of each installed package (its npm
//! name, the `exports` of its `package.json`, its peers and `peerSources`) and the shell's `optionalPackages`, and the
//! rule that judges one import by it before the `node_modules` resolution.
pub(crate) mod exports_list;
mod exports_map;
pub(crate) mod optional;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(crate) use exports_list::MemberCheck;
pub use exports_map::{ExportsError, PackageExports, parse_exports};
pub(crate) use exports_map::{match_export, path_is_inside};
use optional::MemberUse;
pub use optional::{QUERY as OPTIONAL_QUERY, optional_specifiers};
use rolldown::plugin::{PluginContext, PluginContextResolveOptions};
use rolldown_common::ResolvedId;

use crate::error::{BuildError, ExportMissing, PackageImportFacts};
use crate::sources::in_package_source;

/// One installed package as the imports between packages see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportingPackage {
    /// The package name.
    pub name: String,
    /// The npm name: the npm source of an npm package, the `name` of the `package.json` of a local package, or the
    /// companion of a Rust package. `None`: the package cannot be imported by name.
    pub npm: Option<String>,
    /// The canonical package directory.
    pub dir: PathBuf,
    /// The manifest `schema` path, relative to `dir`: the implicit client entry `./schema` (ruling 8).
    pub schema: Option<String>,
    /// The `exports` of its `package.json`.
    pub exports: PackageExports,
    /// The required peers (the keys of `peerVersions` that are not in `optionalPeers`, `ferrobase` left out).
    pub required_peers: Vec<String>,
    /// The optional peers.
    pub optional_peers: Vec<String>,
    /// The npm name of each peer, by package name (`peerSources`).
    pub peer_sources: BTreeMap<String, String>,
    /// The client-only folders of the manifest (`client.only`), relative to `dir`, with no trailing `/`: server code may
    /// not import a file in one.
    pub client_only: Vec<String>,
}

/// The map of the installed packages for imports by npm name, and the shell's `ferrobase.optionalPackages`. A build
/// reads it once at its start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageImports {
    /// The packages, in name order.
    packages: Vec<ImportingPackage>,
    /// The npm name of each package that the shell imports with `?optional`, by package name.
    shell_optional: BTreeMap<String, String>,
    /// The client-only folders of the app (`ferrobase.clientOnly`), relative to the app, with no trailing `/`: server
    /// code may not import a file in one.
    shell_client_only: Vec<String>,
}

/// A package of a map. Only the map gives one ([`PackageImports::owner_of`]), so the importer of a judgement is always
/// a package that the map has: a package file whose package the map lacks cannot be judged by the old rules in
/// silence (fail closed by construction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MapPackage<'a>(&'a ImportingPackage);

impl<'a> MapPackage<'a> {
    /// The package.
    pub(crate) fn package(self) -> &'a ImportingPackage {
        self.0
    }
}

/// The file that imports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Importer<'a> {
    /// A file of the package `package`; `label` names the file in an error.
    Package { package: MapPackage<'a>, label: &'a str },
    /// A file of the app outside `packages/`.
    Shell { label: &'a str },
}

/// The build that judges the import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    /// A web, native or dev client build.
    Client,
    /// The server build.
    Server,
}

/// What an import by npm name names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Judged {
    /// The entry of an installed package: its targets in the order to try, relative to `dir`.
    Entry { package: String, dir: PathBuf, targets: Vec<String>, optional: bool },
    /// A `?optional` import of a package that is not installed: the value is `undefined`.
    Absent,
}

impl PackageImports {
    /// The map of `packages`, of the shell's `shell_optional` (package name → npm name) and of the app's client-only
    /// folders `shell_client_only` (the checked `ferrobase.clientOnly`, relative to the app, with no trailing `/`).
    ///
    /// # Errors
    ///
    /// `PackageNpmNameTaken`: two packages with one npm name; a shell entry whose package is installed with another npm
    /// name, or whose npm name another installed package has.
    pub fn new(
        mut packages: Vec<ImportingPackage>,
        shell_optional: BTreeMap<String, String>,
        shell_client_only: Vec<String>,
    ) -> Result<Self, BuildError> {
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        for (index, package) in packages.iter().enumerate() {
            let Some(npm) = &package.npm else { continue };
            if let Some(earlier) = packages[..index].iter().find(|earlier| earlier.npm.as_ref() == Some(npm)) {
                return Err(BuildError::PackageNpmNameTaken {
                    npm: npm.clone(),
                    first: format!("the package {} has it", earlier.name),
                    second: format!("the package {} has it too", package.name),
                });
            }
        }
        for (name, npm) in &shell_optional {
            let claim = || format!("ferrobase.optionalPackages gives it to the package {name}");
            if let Some(installed) = packages.iter().find(|package| &package.name == name).and_then(|package| package.npm.as_ref())
                && installed != npm
            {
                return Err(BuildError::PackageNpmNameTaken {
                    npm: npm.clone(),
                    first: claim(),
                    second: format!("the package {name} is installed with the npm name {installed}"),
                });
            }
            if let Some(other) = packages.iter().find(|package| &package.name != name && package.npm.as_ref() == Some(npm)) {
                return Err(BuildError::PackageNpmNameTaken {
                    npm: npm.clone(),
                    first: claim(),
                    second: format!("the installed package {} has it", other.name),
                });
            }
        }
        Ok(Self { packages, shell_optional, shell_client_only })
    }

    /// The client-only folders of the app (`ferrobase.clientOnly`), relative to the app, with no trailing `/`.
    #[must_use]
    pub fn shell_client_only(&self) -> &[String] {
        &self.shell_client_only
    }

    /// The packages, in name order.
    #[must_use]
    pub fn packages(&self) -> &[ImportingPackage] {
        &self.packages
    }

    /// The npm name of each package that the shell imports with `?optional`, by package name.
    #[must_use]
    pub fn shell_optional(&self) -> &BTreeMap<String, String> {
        &self.shell_optional
    }

    /// The package `name`.
    fn package(&self, name: &str) -> Option<&ImportingPackage> {
        self.packages.iter().find(|package| package.name == name)
    }

    /// The package whose directory holds the canonical file `canonical` (the deepest directory, for a package inside
    /// another one), not under a `node_modules` below it: a file there is an npm file.
    ///
    /// Two packages with one directory (a Rust companion whose link leads to the directory of a JS package) own no file:
    /// the owner would be a guess, so the caller refuses the import (fail closed). Each client build refuses that layout
    /// before it resolves an import (`rust_client_dir`).
    pub(crate) fn owner_of(&self, canonical: &Path) -> Option<MapPackage<'_>> {
        let owners: Vec<&ImportingPackage> =
            self.packages.iter().filter(|package| package.dir.is_absolute() && in_package_source(&package.dir, canonical)).collect();
        let depth = owners.iter().map(|package| package.dir.components().count()).max()?;
        match owners.iter().filter(|package| package.dir.components().count() == depth).collect::<Vec<_>>().as_slice() {
            [one] => Some(MapPackage(one)),
            _ => None,
        }
    }

    /// The package whose npm name is `npm`.
    pub(crate) fn by_npm(&self, npm: &str) -> Option<&ImportingPackage> {
        self.packages.iter().find(|package| package.npm.as_deref() == Some(npm))
    }

    /// Whether `npm` names a package of the map: an installed package, a `peerSources` entry of one, or an entry of the
    /// shell's `optionalPackages` (an absent optional peer has only the last two). The type-only drop of ruling 18
    /// blanks an import of such a name.
    pub(crate) fn names_package(&self, npm: &str) -> bool {
        self.by_npm(npm).is_some()
            || self.packages.iter().any(|package| package.peer_sources.values().any(|source| source == npm))
            || self.shell_optional.values().any(|listed| listed == npm)
    }

    /// Whether the module text `code` may need the `?optional` step (ruling 10): it has a `?optional` import, or it names
    /// a package of the map (a type-only import of it is dropped, ruling 18), or, for the server build, it may name a
    /// fixed client module or the last part of a client-only folder (a type-only import of it is dropped, ruling 8 of
    /// plan wrong-side-imports). A cheap test before the parse.
    pub(crate) fn wants_optional_step(&self, code: &str, side: Side) -> bool {
        if code.contains(optional::QUERY) || (side == Side::Server && self.may_name_client_code(code)) {
            return true;
        }
        let named = |npm: &str| code.contains(npm);
        self.packages
            .iter()
            .any(|package| package.npm.as_deref().is_some_and(named) || package.peer_sources.values().any(|source| named(source)))
            || self.shell_optional.values().any(|listed| named(listed))
    }

    /// Whether `code` may name client code of the server build: a fixed client module, or the last part of a client-only
    /// folder of a package of the map or of the app.
    fn may_name_client_code(&self, code: &str) -> bool {
        crate::server_module::names_client_module(code)
            || self
                .packages
                .iter()
                .flat_map(|package| &package.client_only)
                .chain(&self.shell_client_only)
                .any(|folder| folder.rsplit('/').next().is_some_and(|last| !last.is_empty() && code.contains(last)))
    }

    /// The judgement of the import `specifier` of `importer` (spec 14.4.3, rulings 6-8). `None`: the import names no
    /// package of the map, and resolves as before (ruling 6); the shell's plain imports too (ruling 9).
    pub(crate) fn judge(&self, importer: Importer<'_>, specifier: &str, side: Side) -> Option<Result<Judged, BuildError>> {
        let (bare, optional) = specifier.strip_suffix("?optional").map_or((specifier, false), |bare| (bare, true));
        let npm = crate::sources::package_name(bare)?;
        let entry = match &bare[npm.len()..] {
            "" => ".".to_string(),
            rest => format!(".{rest}"),
        };
        let ask = Ask { label: importer.label(), specifier, entry: &entry, side };
        match importer {
            Importer::Shell { .. } => {
                if !optional {
                    // A package of `optionalPackages` is imported with `?optional` only, installed or not: a plain
                    // import would resolve a package of `node_modules` with its npm name (review I2).
                    let (name, _) = self.shell_optional.iter().find(|(_, listed)| listed.as_str() == npm)?;
                    return Some(Err(BuildError::PackageImportOptional(Box::new(ask.facts("the app", name)))));
                }
                let Some((name, _)) = self.shell_optional.iter().find(|(_, listed)| listed.as_str() == npm) else {
                    return Some(Err(ask.unknown("the app", npm)));
                };
                Some(self.optional_entry(&ask, "the app", name, npm))
            }
            Importer::Package { package, .. } => {
                let me = package.package();
                let name = me.name.as_str();
                if optional {
                    let peer = me.optional_peers.iter().find(|peer| me.peer_sources.get(peer.as_str()).is_some_and(|source| source == npm));
                    let Some(peer) = peer else { return Some(Err(ask.unknown(name, npm))) };
                    return Some(self.optional_entry(&ask, name, peer, npm));
                }
                if me.npm.as_deref() == Some(npm) {
                    return Some(ask.own_file(me));
                }
                // An optional peer by its `peerSources` name, installed or not: an absent one would otherwise resolve a
                // package of `node_modules` with its npm name, a dev dependency (review I2).
                let optional_peer =
                    me.optional_peers.iter().find(|peer| me.peer_sources.get(peer.as_str()).is_some_and(|source| source == npm));
                if let Some(peer) = optional_peer {
                    return Some(Err(BuildError::PackageImportOptional(Box::new(ask.facts(name, peer)))));
                }
                let peer = self.packages.iter().find(|package| package.npm.as_deref() == Some(npm))?;
                if me.required_peers.contains(&peer.name) {
                    return Some(ask.entry(peer, false));
                }
                let facts = Box::new(ask.facts(name, &peer.name));
                if me.optional_peers.contains(&peer.name) {
                    return Some(Err(BuildError::PackageImportOptional(facts)));
                }
                Some(Err(BuildError::PackageNotAPeer(facts)))
            }
        }
    }

    /// The `?optional` import of the package `peer` with the npm name `npm`: its entry when it is installed with that
    /// npm name, `Absent` when it is not installed.
    fn optional_entry(&self, ask: &Ask<'_>, importer_package: &str, peer: &str, npm: &str) -> Result<Judged, BuildError> {
        match self.package(peer) {
            None => Ok(Judged::Absent),
            Some(package) if package.npm.as_deref() == Some(npm) => ask.entry(package, true),
            Some(_) => Err(ask.unknown(importer_package, npm)),
        }
    }
}

impl Importer<'_> {
    fn label(&self) -> &str {
        match self {
            Importer::Package { label, .. } | Importer::Shell { label } => label,
        }
    }
}

/// One import that [`PackageImports::judge`] judges.
struct Ask<'a> {
    label: &'a str,
    specifier: &'a str,
    entry: &'a str,
    side: Side,
}

impl Ask<'_> {
    fn facts(&self, package: &str, peer: &str) -> PackageImportFacts {
        PackageImportFacts {
            importer: self.label.to_string(),
            import: self.specifier.to_string(),
            package: package.to_string(),
            peer: peer.to_string(),
        }
    }

    fn unknown(&self, package: &str, npm: &str) -> BuildError {
        BuildError::PackageImportUnknown(Box::new(self.facts(package, npm)))
    }

    fn missing(&self, peer: &str) -> BuildError {
        BuildError::PackageExportMissing(Box::new(ExportMissing {
            importer: self.label.to_string(),
            import: self.specifier.to_string(),
            peer: peer.to_string(),
            entry: self.entry.to_string(),
            member: None,
            at: None,
        }))
    }

    /// The entry of `package` that the import asks for: the implicit client entry `./schema` (ruling 8) unless the map
    /// has the key, else the map.
    fn entry(&self, package: &ImportingPackage, optional: bool) -> Result<Judged, BuildError> {
        let schema = package
            .schema
            .as_deref()
            .filter(|_| self.side == Side::Client && self.entry == "./schema")
            .filter(|_| !package.exports.entries.iter().any(|(key, _)| key == "./schema"))
            .map(schema_target)
            .filter(|target| path_is_inside(target));
        let targets = match schema {
            Some(target) => vec![target],
            None => match_export(&package.exports, self.entry).ok_or_else(|| self.missing(&package.name))?,
        };
        Ok(Judged::Entry { package: package.name.clone(), dir: package.dir.clone(), targets, optional })
    }

    /// A self-import (ruling 7): any own file by its path, with no `exports`; the package itself is its `.` key.
    fn own_file(&self, package: &ImportingPackage) -> Result<Judged, BuildError> {
        if self.entry == "." {
            return self.entry(package, false);
        }
        if !path_is_inside(self.entry) {
            return Err(self.missing(&package.name));
        }
        Ok(Judged::Entry {
            package: package.name.clone(),
            dir: package.dir.clone(),
            targets: vec![self.entry.to_string()],
            optional: false,
        })
    }
}

/// The source extensions of a target that names its file (ruling 3).
const SOURCE_EXTENSIONS: [&str; 5] = [".tsx", ".ts", ".jsx", ".js", ".mjs"];

/// Why a `?optional` import of a package that is not installed has no file. The transform of each build gives the
/// binding `undefined` before the import resolves (ruling 10), so the resolve step sees no such import.
pub(crate) const ABSENT_OPTIONAL: &str =
    "the package is not installed, so the import has no file; a ?optional import gives its default binding as `undefined`";

/// The platform files of a build among its resolve `extensions` (`.web.tsx`, `.ios.ts`, `.native.tsx`, …), in its
/// order: an extension with a platform part and a source extension (ruling 3).
pub(crate) fn platform_files<S: AsRef<str>>(extensions: &[S]) -> Vec<String> {
    extensions
        .iter()
        .map(AsRef::as_ref)
        .filter(|extension| {
            let parts: Vec<&str> = extension.trim_start_matches('.').split('.').collect();
            matches!(parts.as_slice(), [platform, source] if !platform.is_empty() && SOURCE_EXTENSIONS.contains(&format!(".{source}").as_str()))
        })
        .map(str::to_string)
        .collect()
}

/// The error of an import `specifier` of `label` whose entry of the package `package` resolves to no file of it.
pub(crate) fn entry_missing(label: &str, specifier: &str, package: &str) -> BuildError {
    BuildError::PackageExportMissing(Box::new(ExportMissing {
        importer: label.to_string(),
        import: specifier.to_string(),
        peer: package.to_string(),
        entry: entry_text(specifier),
        member: None,
        at: None,
    }))
}

/// The error of the member `used` of the import `specifier` of `label`, which the entry of the package `package` does
/// not export (spec 14.4.4, the member check).
pub(crate) fn member_missing(label: &str, specifier: &str, package: &str, used: &MemberUse) -> BuildError {
    BuildError::PackageExportMissing(Box::new(ExportMissing {
        importer: label.to_string(),
        import: specifier.to_string(),
        peer: package.to_string(),
        entry: entry_text(specifier),
        member: Some(used.member.clone()),
        at: Some((used.line, used.column)),
    }))
}

/// The entry that an import by npm name asks for: `.` or `./…` (its query left out).
fn entry_text(specifier: &str) -> String {
    let bare = specifier.strip_suffix("?optional").unwrap_or(specifier);
    let rest = crate::sources::package_name(bare).map_or("", |npm| &bare[npm.len()..]);
    if rest.is_empty() { ".".to_string() } else { format!(".{rest}") }
}

/// The file of an entry (ruling 3): each target of `targets` in turn, relative to the canonical package directory
/// `dir`. A target with a source extension names that file, and on the client a platform file of its stem wins: each
/// of `platform_files` (`.web.tsx`, …, in the order of the build) after the stem, then the file itself. A target with no
/// source extension resolves from `dir` with the extension and `index` rules of the build. The first target that
/// resolves wins; its canonical file must be inside `dir` (no `node_modules` part below it), else the import has no
/// file. Returns the resolution and the canonical file; `None`: no file, `package_export_missing` for the caller.
///
/// # Errors
///
/// The error of a plugin that the resolution runs.
pub(crate) async fn resolve_entry(
    ctx: &PluginContext,
    dir: &Path,
    targets: &[String],
    platform_files: &[String],
) -> anyhow::Result<Option<(ResolvedId, PathBuf)>> {
    let origin = dir.join("package.json").display().to_string();
    // A plain import: the inner resolve must not be a dynamic import, which dev mode would make a lazy proxy.
    let options =
        || PluginContextResolveOptions { import_kind: rolldown_common::ImportKind::Import, skip_self: true, ..Default::default() };
    for target in targets {
        let relative = target.strip_prefix("./").unwrap_or(target);
        let request = match SOURCE_EXTENSIONS.iter().find_map(|extension| relative.strip_suffix(extension)) {
            Some(stem) => {
                let named = platform_files.iter().map(|platform| dir.join(format!("{stem}{platform}"))).chain([dir.join(relative)]);
                let Some(file) = named.into_iter().find(|file| file.is_file()) else { continue };
                file.display().to_string()
            }
            None => format!("./{relative}"),
        };
        let Ok(resolved) = ctx.resolve(&request, Some(&origin), Some(options())).await? else { continue };
        if resolved.id.starts_with('\0') {
            return Ok(None);
        }
        let file = crate::web::split_query(resolved.id.as_str()).0;
        let Ok(canonical) = Path::new(file).canonicalize() else { return Ok(None) };
        // A file that a target names and that leads out of the package (a link) is no file of the entry: the import
        // fails, and no later target is tried in its place.
        if !in_package_source(dir, &canonical) {
            return Ok(None);
        }
        return Ok(Some((resolved, canonical)));
    }
    Ok(None)
}

/// The npm name at the start of a bare import (`pkg`, `@scope/pkg`), or `None` for a relative or absolute path.
pub fn import_package_name(specifier: &str) -> Option<&str> {
    crate::sources::package_name(specifier)
}

/// The target that `ferrobase types` gives a `null` key (spec 14.4.1): a file that no package has. TypeScript takes the
/// `paths` pattern with the longest prefix, as the build takes the key, so the private path resolves to this missing file
/// and `tsc` reports "Cannot find module" instead of reading the file through a wider pattern. The build never reads it.
pub const NOT_EXPORTED: &str = "./__ferrobase_not_exported__.ts";

/// The entries of `package` that a peer can import, for `ferrobase types` (spec 14.4.6): each key of its `exports` as
/// the import that names it (`<npm>` for `.`, `<npm>/<path>` for `./<path>`) with its targets in order (a `null` key:
/// `NOT_EXPORTED`), then the implicit
/// client entry `<npm>/schema` (ruling 8) when no key is `./schema`. None for a package with no npm name.
pub fn type_entries(package: &ImportingPackage) -> Vec<(String, Vec<String>)> {
    let Some(npm) = &package.npm else { return Vec::new() };
    let import = |key: &str| if key == "." { npm.clone() } else { format!("{npm}/{}", key.trim_start_matches("./")) };
    let mut entries: Vec<(String, Vec<String>)> = package
        .exports
        .entries
        .iter()
        .map(|(key, targets)| {
            // A key with no target keeps its `types` target, which a type-only import needs (the build erases that
            // import). With none, a `null` key keeps its exact path or its pattern: TypeScript then refuses what the
            // build refuses.
            let types = package.exports.type_targets.iter().find(|(typed, _)| typed == key).map(|(_, types)| types.clone());
            let targets = match types {
                _ if !targets.is_empty() => targets.clone(),
                Some(types) => types,
                None => vec![NOT_EXPORTED.to_string()],
            };
            (import(key), targets)
        })
        .collect();
    if let Some(schema) = &package.schema
        && !package.exports.entries.iter().any(|(key, _)| key == "./schema")
    {
        entries.push((import("./schema"), vec![schema_target(schema)]));
    }
    entries
}

/// The target of the manifest `schema` path: `./<path>` with no source extension.
fn schema_target(schema: &str) -> String {
    let path = schema.strip_prefix("./").unwrap_or(schema);
    let stem = [".tsx", ".ts", ".jsx", ".js", ".mjs"].iter().find_map(|extension| path.strip_suffix(extension)).unwrap_or(path);
    format!("./{stem}")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn package(name: &str, exports: serde_json::Value, required: &[&str], optional: &[&str], sources: &[(&str, &str)]) -> ImportingPackage {
        ImportingPackage {
            name: name.to_string(),
            npm: Some(format!("@t/{name}")),
            dir: PathBuf::from(format!("/app/packages/{name}")),
            schema: None,
            exports: if exports.is_null() { PackageExports::default() } else { parse_exports(&exports).unwrap() },
            required_peers: required.iter().map(|peer| (*peer).to_string()).collect(),
            optional_peers: optional.iter().map(|peer| (*peer).to_string()).collect(),
            peer_sources: sources.iter().map(|(peer, npm)| ((*peer).to_string(), (*npm).to_string())).collect(),
            client_only: Vec::new(),
        }
    }

    fn the_set(extra_sources: &[(&str, &str)]) -> Vec<ImportingPackage> {
        let mut notes = package("notes", json!({"./ui/*": "./ui/*", "./forms": "./forms/index"}), &[], &[], &[]);
        notes.schema = Some("schema.ts".to_string());
        vec![
            notes,
            package("cal", json!({"./api": "./api"}), &[], &[], &[]),
            package("bare", json!(null), &[], &[], &[]),
            package("extra", json!(null), &["notes", "bare"], &["cal", "gone"], extra_sources),
            package("lone", json!(null), &[], &[], &[]),
            package("core", json!(null), &[], &[], &[]),
        ]
    }

    /// What a judgement should be.
    #[derive(Debug)]
    enum Want {
        No,
        Entry(&'static str, &'static [&'static str], bool),
        Absent,
        Code(&'static str),
    }

    /// The importer of the file `label` (below `/app`), as the map gives its package.
    fn importer<'a>(imports: &'a PackageImports, label: &'a str) -> Importer<'a> {
        let file = Path::new("/app").join(label);
        let package = imports.owner_of(&file).unwrap_or_else(|| panic!("{label} is no file of a package of the map"));
        Importer::Package { package, label }
    }

    /// Spec 14.4.6: the entries that `ferrobase types` maps, by the import that names each; the implicit schema entry
    /// only when no key is `./schema`; none with no npm name.
    #[test]
    fn the_type_entries_of_a_package() {
        let set = the_set(&[]);
        let entries = |package: &ImportingPackage| -> Vec<(String, Vec<String>)> { type_entries(package) };
        let owned = |rows: &[(&str, &[&str])]| -> Vec<(String, Vec<String>)> {
            rows.iter().map(|(key, targets)| ((*key).to_string(), targets.iter().map(|t| (*t).to_string()).collect())).collect()
        };
        assert_eq!(
            entries(&set[0]),
            owned(&[("@t/notes/ui/*", &["./ui/*"]), ("@t/notes/forms", &["./forms/index"]), ("@t/notes/schema", &["./schema"])])
        );
        let mut root = package("root", json!({".": ["./main.ts", "./alt"], "./schema": "./own-schema.ts"}), &[], &[], &[]);
        root.schema = Some("./schema.ts".to_string());
        assert_eq!(entries(&root), owned(&[("@t/root", &["./main.ts", "./alt"]), ("@t/root/schema", &["./own-schema.ts"])]));
        // Fix round 1 of Task 8b: a `null` key maps to a file that never exists, so `tsc` refuses the private path (its
        // longest prefix wins over the wider pattern, as in the build).
        // Fix round 2: a key with only a `types` target keeps it (a type-only import is erased, so the build never sees
        // it); a key with no target of any kind gets `NOT_EXPORTED`.
        let private = package(
            "private",
            json!({
                "./client/*": "./client/*",
                "./client/internal/*": null,
                "./client/secret": null,
                "./n": {"require": "./n.cjs"},
                "./t": {"types": "./t.d.ts"},
                "./w/*": {"types": "./w/*.d.ts"},
            }),
            &[],
            &[],
            &[],
        );
        assert_eq!(
            entries(&private),
            owned(&[
                ("@t/private/client/*", &["./client/*"]),
                ("@t/private/client/internal/*", &[NOT_EXPORTED]),
                ("@t/private/client/secret", &[NOT_EXPORTED]),
                ("@t/private/n", &[NOT_EXPORTED]),
                ("@t/private/t", &["./t.d.ts"]),
                ("@t/private/w/*", &["./w/*.d.ts"]),
            ])
        );
        let mut nameless = set[0].clone();
        nameless.npm = None;
        assert_eq!(entries(&nameless), owned(&[]));
        assert_eq!(import_package_name("@t/cal/api?optional"), Some("@t/cal"));
        assert_eq!(import_package_name("./x"), None);
    }

    /// Ruling of the review of Task 1: an importer package always comes from the map (`MapPackage` has no other
    /// constructor), so a file of a package that the map lacks has no package importer at all.
    #[test]
    fn an_importer_package_comes_from_the_map() {
        let imports = PackageImports::new(the_set(&[]), BTreeMap::new(), Vec::new()).unwrap();
        let extra = importer(&imports, "packages/extra/routes/index.tsx");
        let Importer::Package { package, .. } = extra else { panic!("{extra:?}") };
        assert_eq!(package.package().name, "extra");
        check(&imports, extra, "@t/notes/forms", Side::Client, &Want::Entry("notes", &["./forms/index"], false));
        assert_eq!(imports.owner_of(Path::new("/app/packages/missing/routes/index.tsx")), None);
        assert_eq!(PackageImports::default().owner_of(Path::new("/app/packages/extra/routes/index.tsx")), None);
    }

    fn check(imports: &PackageImports, importer: Importer<'_>, specifier: &str, side: Side, want: &Want) {
        let got = imports.judge(importer, specifier, side);
        let what = format!("{importer:?} {specifier} {side:?}: want {want:?}, got {got:?}");
        match (want, got) {
            (Want::No, None) | (Want::Absent, Some(Ok(Judged::Absent))) => {}
            (Want::Entry(name, targets, optional), Some(Ok(Judged::Entry { package, dir, targets: found, optional: is_optional }))) => {
                let found: Vec<&str> = found.iter().map(String::as_str).collect();
                assert_eq!((package.as_str(), found.as_slice(), is_optional), (*name, *targets, *optional), "{what}");
                assert_eq!(dir, PathBuf::from(format!("/app/packages/{name}")), "{what}");
            }
            (Want::Code(code), Some(Err(error))) => {
                assert_eq!(error.code(), *code, "{what}");
                assert!(error.to_string().contains(specifier), "{what}: {error}");
            }
            _ => panic!("{what}"),
        }
    }

    #[test]
    fn the_rule_of_each_import() {
        let sources = [("cal", "@t/cal"), ("gone", "@t/gone")];
        let imports = PackageImports::new(the_set(&sources), BTreeMap::new(), Vec::new()).unwrap();
        let extra = importer(&imports, "packages/extra/routes/index.tsx");
        let lone = importer(&imports, "packages/lone/routes/index.tsx");
        let core = importer(&imports, "packages/core/lib/emoji/index.ts");
        let shell = Importer::Shell { label: "app/index.tsx" };
        let schema: &[&str] = &["./schema"];
        let rows: Vec<(Importer<'_>, &str, Side, Want)> = vec![
            (extra, "@t/notes/ui/card/row", Side::Client, Want::Entry("notes", &["./ui/card/row"], false)),
            (extra, "@t/notes/ui/card/row", Side::Server, Want::Entry("notes", &["./ui/card/row"], false)),
            (extra, "@t/notes/forms", Side::Client, Want::Entry("notes", &["./forms/index"], false)),
            (extra, "@t/notes", Side::Client, Want::Code("package_export_missing")),
            (extra, "@t/bare/x", Side::Client, Want::Code("package_export_missing")),
            (extra, "@t/notes/schema", Side::Client, Want::Entry("notes", schema, false)),
            (extra, "@t/notes/schema", Side::Server, Want::Code("package_export_missing")),
            (extra, "@t/notes/nope", Side::Client, Want::Code("package_export_missing")),
            (extra, "@t/cal/api", Side::Client, Want::Code("package_import_optional")),
            (extra, "@t/cal/api?optional", Side::Client, Want::Entry("cal", &["./api"], true)),
            (extra, "@t/cal/api?optional", Side::Server, Want::Entry("cal", &["./api"], true)),
            (extra, "@t/gone/api?optional", Side::Client, Want::Absent),
            (extra, "@t/notes/ui/x?optional", Side::Client, Want::Code("package_import_unknown")),
            (extra, "@t/notes/ui/../server/x", Side::Client, Want::Code("package_export_missing")),
            (extra, "left-pad/x", Side::Client, Want::No),
            (extra, "./local", Side::Client, Want::No),
            (lone, "@t/notes/forms", Side::Client, Want::Code("package_not_a_peer")),
            (lone, "@t/cal/api?optional", Side::Client, Want::Code("package_import_unknown")),
            (core, "@t/core/lib/emoji/parse", Side::Client, Want::Entry("core", &["./lib/emoji/parse"], false)),
            (core, "@t/core/lib/emoji/parse", Side::Server, Want::Entry("core", &["./lib/emoji/parse"], false)),
            (core, "@t/core/lib/../x", Side::Client, Want::Code("package_export_missing")),
            (shell, "@t/notes/forms", Side::Client, Want::No),
            (shell, "@t/cal/api?optional", Side::Client, Want::Code("package_import_unknown")),
        ];
        for (importer, specifier, side, want) in &rows {
            check(&imports, *importer, specifier, *side, want);
        }

        let declared = BTreeMap::from([("cal".to_string(), "@t/cal".to_string()), ("gone".to_string(), "@t/gone".to_string())]);
        let with_shell = PackageImports::new(the_set(&sources), declared, Vec::new()).unwrap();
        check(&with_shell, shell, "@t/cal/api?optional", Side::Client, &Want::Entry("cal", &["./api"], true));
        check(&with_shell, shell, "@t/gone/x?optional", Side::Client, &Want::Absent);
        check(&with_shell, shell, "@t/lone/x?optional", Side::Client, &Want::Code("package_import_unknown"));
        check(&with_shell, shell, "@t/notes/forms", Side::Client, &Want::No);
        // A package of `optionalPackages` is imported with `?optional` only, also when it is installed.
        for side in [Side::Client, Side::Server] {
            check(&with_shell, shell, "@t/cal/api", side, &Want::Code("package_import_optional"));
            check(&with_shell, shell, "@t/gone/x", side, &Want::Code("package_import_optional"));
        }

        // Review Focus 4: an installed optional peer with no `peerSources` entry is unknown.
        let twin = PackageImports::new(the_set(&[("gone", "@t/gone")]), BTreeMap::new(), Vec::new()).unwrap();
        let extra = importer(&twin, "packages/extra/routes/index.tsx");
        check(&twin, extra, "@t/cal/api?optional", Side::Client, &Want::Code("package_import_unknown"));
        check(&twin, extra, "@t/gone/api?optional", Side::Client, &Want::Absent);
    }

    #[test]
    fn two_packages_with_one_npm_name_are_refused() {
        let mut set = the_set(&[]);
        let mut new = package("new", json!(null), &[], &[], &[]);
        new.npm = Some("@t/notes".to_string());
        set.push(new);
        let error = PackageImports::new(set, BTreeMap::new(), Vec::new()).err().unwrap();
        let message = error.to_string();
        assert_eq!(error.code(), "package_npm_name_taken", "{message}");
        for word in ["@t/notes", "the package notes", "the package new"] {
            assert!(message.contains(word), "{word}: {message}");
        }

        let shell = BTreeMap::from([("cal".to_string(), "@t/other".to_string())]);
        let error = PackageImports::new(the_set(&[]), shell, Vec::new()).err().unwrap();
        let message = error.to_string();
        assert_eq!(error.code(), "package_npm_name_taken", "{message}");
        assert!(message.contains("@t/other") && message.contains("@t/cal"), "{message}");

        let claimed = BTreeMap::from([("cal".to_string(), "@t/notes".to_string())]);
        assert_eq!(PackageImports::new(the_set(&[]), claimed, Vec::new()).err().unwrap().code(), "package_npm_name_taken");

        // The positive control: a shell entry that agrees, and one of a package that is not installed.
        let agrees = BTreeMap::from([("cal".to_string(), "@t/cal".to_string()), ("gone".to_string(), "@t/gone".to_string())]);
        assert!(PackageImports::new(the_set(&[]), agrees, Vec::new()).is_ok());
    }

    #[test]
    fn the_owner_of_a_file_is_the_deepest_package_directory() {
        let mut set = the_set(&[]);
        let mut inner = package("inner", json!(null), &[], &[], &[]);
        inner.dir = PathBuf::from("/app/packages/notes/vendor/inner");
        set.push(inner);
        let imports = PackageImports::new(set, BTreeMap::new(), Vec::new()).unwrap();
        let owner = |path: &str| imports.owner_of(Path::new(path)).map(|package| package.package().name.clone());
        assert_eq!(owner("/app/packages/notes/ui/card.tsx").as_deref(), Some("notes"));
        assert_eq!(owner("/app/packages/notes/vendor/inner/a.ts").as_deref(), Some("inner"));
        assert_eq!(owner("/app/packages/notesx/a.ts"), None);
        assert_eq!(owner("/app/app/index.tsx"), None);
        // An npm file below a package is no file of the package.
        assert_eq!(owner("/app/packages/notes/node_modules/dep/index.js"), None);
    }

    /// The ruling of Task 2 (item 5 of its brief): a Rust companion whose link leads to the directory of a JS package
    /// makes two packages with one directory. Neither owns a file of it, so no import there is judged as one of them.
    #[test]
    fn two_packages_with_one_directory_own_no_file() {
        let mut set = the_set(&[]);
        let mut companion = package("fbclient", json!(null), &[], &[], &[]);
        companion.dir = PathBuf::from("/app/packages/notes");
        set.push(companion);
        let imports = PackageImports::new(set, BTreeMap::new(), Vec::new()).unwrap();
        assert_eq!(imports.owner_of(Path::new("/app/packages/notes/ui/card.tsx")), None);
        assert_eq!(imports.owner_of(Path::new("/app/packages/extra/routes/index.tsx")).map(|p| p.package().name.as_str()), Some("extra"));
    }
}
