//! The module tree of the npm packages: `<data>/packages/modules/` (ruling 16). **\[hard\]**
//!
//! The entry of a lock row is `modules/<dir>@<version>/` (a git row: `modules/<dir>@<version>_git_<16 hex>/`,
//! `row_key::entry_dir_name`). `modules/<entry>/node_modules/<name>/` holds a hard link of each regular file of the
//! store entry of the row (a copy, mode 0444, when the hard link fails with `EXDEV` or `EPERM`); a symbolic link of the
//! store entry is made again with `symlink` (pre-flight F31). `modules/<entry>/node_modules/<key>` is a link for each
//! edge of the row: a relative link to the package directory of the target row, or an absolute link to the app's copy of a pin.
//! An entry is made in `modules/tmp/<ulid>/` and renamed into place; an entry that differs from its row is replaced by
//! rename (pre-flight F25). Each path is made from parsed names only: a name of a row or an edge that
//! `NpmName::parse` refuses never names a path.
//!
//! The tree never changes the mode of a file: its files are hard links of the store files, which share their inode,
//! so a mode change would change the store (Task 3). Its directories are 0700, so a delete needs no mode change.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ferrobase_data::package_lock::{GitIdentity, LockRow};
use ferrobase_data::{PackageName, UlidMaker};
use sha2::{Digest, Sha512};

use super::row_key::{RowId, edge_id, entry_dir_name, row_id, row_label};
use super::{Edge, EdgeTarget, NpmError, NpmName, NpmVersion, RowIntegrity, Store, clip, parse_edges};

/// The most tries to make a new directory in `tmp/` (each try takes the next ULID).
const MAX_TMP_TRIES: u32 = 16;
/// The directory of the entries that are made or removed, below `modules/`.
const TMP: &str = "tmp";
/// The empty file at the root of the module tree. The builds read it (`ferrobase_build::MODULE_TREE_MARKER`, the same
/// text): a bare import of a file below it must find its package below it, or through a link of its entry.
pub const MODULE_TREE_MARKER: &str = ".ferrobase-module-tree";

/// The function that makes a hard link (`std::fs::hard_link`; a test gives one that fails).
pub type LinkFn = fn(&Path, &Path) -> io::Result<()>;

/// The module tree of one data directory (`<data>/packages/modules/`, ruling 16). A value, never a global.
#[derive(Debug)]
pub struct Modules {
    /// `<data>/packages/modules`.
    root: PathBuf,
    /// `<data>/packages`.
    data: PathBuf,
    ids: Mutex<UlidMaker>,
    link: LinkFn,
}

/// A refusal or a failure of the module tree.
#[derive(Debug, thiserror::Error)]
pub enum ModulesError {
    /// Two names (of rows, or of the links of one entry) that differ only in case.
    #[error("npm_case_conflict: {0} and {1} have one directory name on a case-insensitive file system")]
    Case(String, String),
    /// A row whose store entry is not there: `<name>@<version>`, with ` from <identity>` for a git row.
    #[error("package_store_missing: {0} is in the lockfile and not in the store")]
    StoreMissing(String),
    /// An `app` edge whose pin the app does not have.
    #[error("npm_pin_missing: {0} is a pin of an edge and the app has no node_modules/{0}")]
    PinMissing(String),
    /// A row or an edge name that `NpmName::parse` refuses (a hand-edited database): code `npm_name`. Also a version
    /// (`npm_version`), an integrity value or an edge JSON (`npm_metadata`) of a row that the npm layer refuses.
    #[error("{0}")]
    Name(NpmError),
    /// An edge of the row `{0}` goes to `{1}`, which no row of the lockfile is: its link would go to nothing.
    #[error("npm_lock_edge: an edge of {0} goes to {1}, which is not in the lockfile")]
    EdgeMissing(String, String),
    /// Two rows of the lockfile with one `(name, version, git)`.
    #[error("npm_lock_duplicate: the lockfile has two rows for {0}")]
    Duplicate(String),
    /// The store entry of a row (`the tarball of <name>@<version>`, or `the tree of <name>@<version> from <identity>`
    /// for a git row) has no `package.json` that is a regular file.
    #[error("npm_not_a_package: {0} has no package.json that is a file")]
    NotAPackage(String),
    /// A write of the module tree failed.
    #[error("cannot write the module tree: {0}")]
    Io(String),
}

/// What one `materialize` did: the `<name>@<version>` (with ` from <identity>` for a git row) of each entry made (new or
/// replaced) and kept, sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaterializeReport {
    /// The entries made.
    pub made: Vec<String>,
    /// The entries kept.
    pub kept: Vec<String>,
}

/// One checked row: what its entry must hold.
struct Planned {
    /// `<name>@<version>`.
    label: String,
    /// The npm name.
    npm: NpmName,
    /// The version, for the log line of a copy.
    version: String,
    /// `<dir>@<version>`: the entry directory below `modules/`.
    dir: String,
    /// The path parts of the name below `node_modules/`.
    parts: Vec<String>,
    /// The store entry.
    store: PathBuf,
    /// The path parts of each edge key below `node_modules/`, and the target of its link.
    links: BTreeMap<Vec<String>, PathBuf>,
    /// The name of the row's store entry ([`stamp_of`]), written in the entry's stamp file.
    stamp: String,
}

/// The file of an entry (`modules/<dir>@<version>/.integrity`) that holds the integrity hex of the store entry it was
/// made from: an entry whose row has another integrity at the same name and version differs, also when its files are
/// copies with equal bytes.
const STAMP: &str = ".integrity";

/// The stamp text of the store entry `entry` of `integrity`: the hex of a tarball entry (the form of today), and
/// `ftree-sha512/<hex>` of a tree entry, so a stamp never names an entry of the other namespace.
fn stamp_of(integrity: &RowIntegrity, entry: &Path) -> String {
    let hex = entry.file_name().map_or_default(|hex| hex.to_string_lossy().into_owned());
    match integrity {
        RowIntegrity::Tarball(_) => hex,
        RowIntegrity::Tree(_) => format!("ftree-sha512/{hex}"),
    }
}

/// The one rule of `npm_case_conflict`, from the layout of the module tree; the resolver (`deps.rs`) and
/// [`Modules::materialize`] both call it, so a plan never accepts a set that the build refuses. Two names conflict when
/// they are different and equal after lower case, and are siblings in one directory:
///
/// - in `modules/`: the entry ([`entry_dir_name`]) of each row (one name at two versions, or a git row and a registry
///   row of one version, is two directories);
/// - in the entry's `node_modules/`: the row's own name and the key of each edge (a key equal to the own name, a
///   dependency on another version of itself, is one path too).
///
/// Returns each pair as the paths that would be one, sorted. A name, a key or an edge JSON that does not parse is
/// skipped: the parse of each refuses it.
pub(crate) fn case_conflicts(rows: &[LockRow]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut entries: BTreeMap<String, String> = BTreeMap::new();
    for row in rows {
        let Ok(name) = NpmName::parse(&row.name) else { continue };
        let label = row_label(&row.name, &row.version, row.git.as_ref());
        let folded = entry_dir_name(&name, &row.version, row.git.as_ref()).to_ascii_lowercase();
        match entries.get(&folded) {
            Some(first) if *first != label => found.push((first.clone(), label.clone())),
            Some(_) => {}
            None => {
                entries.insert(folded, label.clone());
            }
        }
        let mut keys = BTreeSet::new();
        for text in [&row.dependencies, &row.peers] {
            if let Ok(edges) = parse_edges(text) {
                keys.extend(edges.into_keys());
            }
        }
        let mut names: BTreeMap<String, String> = BTreeMap::from([(name.case_key(), row.name.clone())]);
        for key in keys {
            let Ok(key_name) = NpmName::parse(&key) else { continue };
            if let Some(first) = names.insert(key_name.case_key(), key.clone()) {
                found.push((format!("{label}/node_modules/{first}"), format!("{label}/node_modules/{key}")));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn io_error(error: &io::Error) -> ModulesError {
    ModulesError::Io(error.to_string())
}

fn private_dirs() -> DirBuilder {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
}

fn owned_parts(name: &NpmName) -> Vec<String> {
    name.path_parts().into_iter().map(str::to_owned).collect()
}

fn join_parts(base: &Path, parts: &[String]) -> PathBuf {
    let mut path = base.to_path_buf();
    for part in parts {
        path.push(part);
    }
    path
}

/// The version of a row: an npm version whose text is safe as a part of a directory name.
fn checked_version(text: &str) -> Result<NpmVersion, ModulesError> {
    let version = NpmVersion::parse(text).map_err(ModulesError::Name)?;
    if !text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte)) {
        return Err(ModulesError::Name(NpmError::new(
            "npm_version",
            format!("\"{}\" is not safe as a part of a directory name", clip(text)),
        )));
    }
    Ok(version)
}

/// The edges of an edge JSON text. Each key and each alias `name` is parsed with `NpmName::parse` first, so a name
/// that is a path is `npm_name`.
fn checked_edges(text: &str) -> Result<BTreeMap<String, Edge>, ModulesError> {
    if let Ok(serde_json::Value::Object(edges)) = ferrobase_json::from_str::<serde_json::Value>(text) {
        for (key, edge) in &edges {
            NpmName::parse(key).map_err(ModulesError::Name)?;
            if let Some(serde_json::Value::String(name)) = edge.get("name") {
                NpmName::parse(name).map_err(ModulesError::Name)?;
            }
        }
    }
    parse_edges(text).map_err(ModulesError::Name)
}

/// `std::fs::hard_link` as a [`LinkFn`].
fn hard_link(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)
}

/// True when the error of a hard link means "copy instead": another file system, or a file system that refuses links.
fn needs_copy(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::CrossesDevices | io::ErrorKind::PermissionDenied)
}

/// Deletes `path`: a directory with what it holds (links are not followed), else the file or the link itself.
fn remove_any(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.file_type().is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

fn remove_quietly(path: &Path) {
    if let Err(error) = remove_any(path) {
        tracing::warn!(path = %path.display(), error = %error, "cannot delete a directory of the npm module tree tmp");
    }
}

fn remove_if_empty(dir: &Path) -> io::Result<()> {
    if fs::read_dir(dir)?.next().is_none() {
        fs::remove_dir(dir)?;
    }
    Ok(())
}

/// True when `file` of the tree is the same file as `held` of the store: the same inode (a hard link), or the same
/// bytes (a copy).
fn same_file(file: &Path, held: &Path) -> bool {
    let (Ok(tree), Ok(store)) = (fs::symlink_metadata(file), fs::symlink_metadata(held)) else { return false };
    if !tree.file_type().is_file() || !store.file_type().is_file() {
        return false;
    }
    if (tree.dev(), tree.ino()) == (store.dev(), store.ino()) {
        return true;
    }
    tree.len() == store.len() && matches!((fs::read(file), fs::read(held)), (Ok(a), Ok(b)) if a == b)
}

/// Copies the store entry `from` into `to` (which exists): a hard link of each regular file (a copy with mode 0444 when
/// the link fails with `EXDEV` or `EPERM`), a new directory (0700) for each directory, `symlink` with the same target for
/// each link. `link` makes a hard link (`std::fs::hard_link`). Returns true when a file was copied.
fn copy_entry(from: &Path, to: &Path, link: LinkFn) -> io::Result<bool> {
    let mut copied = false;
    for item in fs::read_dir(from)? {
        let item = item?;
        let kind = item.file_type()?;
        let source = item.path();
        let target = to.join(item.file_name());
        if kind.is_dir() {
            DirBuilder::new().mode(0o700).create(&target)?;
            copied |= copy_entry(&source, &target, link)?;
        } else if kind.is_symlink() {
            symlink(fs::read_link(&source)?, &target)?;
        } else if kind.is_file() {
            match link(&source, &target) {
                Ok(()) => {}
                Err(error) if needs_copy(&error) => {
                    fs::copy(&source, &target)?;
                    fs::set_permissions(&target, Permissions::from_mode(0o444))?;
                    copied = true;
                }
                Err(error) => return Err(error),
            }
        } else {
            return Err(io::Error::other(format!("{} is not a file, a directory or a link", source.display())));
        }
    }
    Ok(copied)
}

impl Modules {
    /// Opens the module tree of the data directory `data`: makes `packages/modules/tmp` and `packages/sources`, mode
    /// 0700, and the marker file `packages/modules/.ferrobase-module-tree` that keeps the builds' walk in the tree.
    ///
    /// # Errors
    /// An I/O error.
    pub fn open(data: &Path) -> io::Result<Modules> {
        Self::open_with_link(data, hard_link)
    }

    /// `open` with a link function that a test gives (a hard link that fails with `EXDEV`).
    ///
    /// # Errors
    /// An I/O error.
    #[cfg(feature = "test-support")]
    pub fn open_with_link_for_tests(data: &Path, link: LinkFn) -> io::Result<Modules> {
        Self::open_with_link(data, link)
    }

    fn open_with_link(data: &Path, link: LinkFn) -> io::Result<Modules> {
        let data = data.join("packages");
        let root = data.join("modules");
        private_dirs().create(root.join(TMP))?;
        private_dirs().create(data.join("sources"))?;
        fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(root.join(MODULE_TREE_MARKER))?;
        Ok(Modules { root, data, ids: Mutex::new(UlidMaker::default()), link })
    }

    /// `modules/<entry>/node_modules/<name>`, where `<entry>` is the [`entry_dir_name`] of the row (`git` for a git row).
    #[must_use]
    pub fn package_dir(&self, name: &NpmName, version: &NpmVersion, git: Option<&GitIdentity>) -> PathBuf {
        let parts = owned_parts(name);
        join_parts(&self.root.join(entry_dir_name(name, version.as_str(), git)).join("node_modules"), &parts)
    }

    /// True when the entry of `row` is there and was made from the row's store entry: its stamp `.integrity` names that
    /// entry and its `package.json` is the store's. The links are not compared, so an entry with the files of the row and
    /// other edges (a scratch entry, the live entry) gives true; an entry of other bytes at the same name and version (a
    /// republished version) gives false. A row that the npm layer refuses gives false.
    #[must_use]
    pub fn has_files_of(&self, store: &Store, row: &LockRow) -> bool {
        let (Ok(name), Ok(version), Ok(integrity)) =
            (NpmName::parse(&row.name), NpmVersion::parse(&row.version), RowIntegrity::of_row(row))
        else {
            return false;
        };
        let entry = store.entry_of(&integrity);
        let stamp = stamp_of(&integrity, &entry);
        self.has_stamped_files(&entry_dir_name(&name, version.as_str(), row.git.as_ref()), &owned_parts(&name), &entry, &stamp)
    }

    /// True when the entry `dir` has the stamp `stamp` and the `package.json` of the store entry `store` as its package
    /// `parts`.
    fn has_stamped_files(&self, dir: &str, parts: &[String], store: &Path, stamp: &str) -> bool {
        let package = join_parts(&self.root.join(dir).join("node_modules"), parts);
        fs::read_to_string(self.root.join(dir).join(STAMP)).is_ok_and(|text| text == stamp)
            && same_file(&package.join("package.json"), &store.join("package.json"))
    }

    /// Makes an entry for each row (hard links of the store's regular files, `symlink` again for its links, a link for
    /// each edge; `app` edges to `<app>/node_modules/<name>`), keeps each entry that equals its row, replaces by rename
    /// one that differs. Each row is checked before any entry is written.
    ///
    /// An entry equals its row when its stamp file `.integrity` names the row's store entry, its
    /// `node_modules/<name>/package.json` is the store's, and its links are exactly the edges of the row, each with its
    /// target.
    ///
    /// The caller holds the one-run mutex, or the data-directory lock with no server: a trim at the same time deletes
    /// `modules/tmp/*` of this call, and two calls at once can replace one entry twice.
    ///
    /// # Errors
    /// [`ModulesError`]: `Name` for a name, a version, an integrity or an edge JSON that the npm layer refuses; `Case`
    /// for two siblings of one directory with one lower-case form (`case_conflicts`, the rule of the resolver too);
    /// `Duplicate` for two rows with one [`RowId`] (one name and version, or one name and git identity); `EdgeMissing`
    /// for an edge whose `(to, git)` names no row; `StoreMissing` for a row whose store entry is not there;
    /// `NotAPackage` for a store entry whose `package.json` is not a regular file; `PinMissing` for an `app` edge whose
    /// `<app>/node_modules/<name>` is not there; `Io` for a failed write.
    pub fn materialize(&self, store: &Store, rows: &[LockRow], app: &Path) -> Result<MaterializeReport, ModulesError> {
        if let Some((first, second)) = case_conflicts(rows).into_iter().next() {
            return Err(ModulesError::Case(first, second));
        }
        let mut planned: BTreeMap<RowId, Planned> = BTreeMap::new();
        // A git key holds no version, so the map keeps it: an edge must name the version of the row of its key.
        let keys: BTreeMap<RowId, &str> = rows.iter().map(|row| (row_id(row), row.version.as_str())).collect();
        for row in rows {
            let next = Self::plan(store, row, app, &keys)?;
            let id = row_id(row);
            if planned.contains_key(&id) {
                return Err(ModulesError::Duplicate(next.label));
            }
            planned.insert(id, next);
        }
        private_dirs().create(self.root.join(TMP)).map_err(|error| io_error(&error))?;
        let mut report = MaterializeReport::default();
        for entry in planned.into_values() {
            if self.is_complete(&entry) {
                report.kept.push(entry.label);
            } else {
                self.make(&entry)?;
                report.made.push(entry.label);
            }
        }
        report.made.sort();
        report.kept.sort();
        Ok(report)
    }

    /// Checks one row and computes its entry. `keys` holds the [`RowId`] of each row of the set, with its version.
    fn plan(store: &Store, row: &LockRow, app: &Path, keys: &BTreeMap<RowId, &str>) -> Result<Planned, ModulesError> {
        let name = NpmName::parse(&row.name).map_err(ModulesError::Name)?;
        let version = checked_version(&row.version)?;
        let integrity = RowIntegrity::of_row(row).map_err(ModulesError::Name)?;
        let mut edges = checked_edges(&row.dependencies)?;
        for (key, edge) in checked_edges(&row.peers)? {
            edges.entry(key).or_insert(edge);
        }
        // `case_conflicts` (in `materialize`) made sure that each link and the package itself are other paths.
        let mut links = BTreeMap::new();
        for (key, edge) in &edges {
            let key_name = NpmName::parse(key).map_err(ModulesError::Name)?;
            let target_name = NpmName::parse(edge.target(key)).map_err(ModulesError::Name)?;
            let target_parts = owned_parts(&target_name);
            let target = match &edge.to {
                EdgeTarget::Version(to) => {
                    let to = checked_version(to)?;
                    if !edge_id(key, edge).is_some_and(|id| keys.get(&id).is_some_and(|found| *found == to.as_str())) {
                        return Err(ModulesError::EdgeMissing(
                            row_label(name.as_str(), version.as_str(), row.git.as_ref()),
                            row_label(target_name.as_str(), to.as_str(), edge.git.as_ref()),
                        ));
                    }
                    // From `node_modules/<key>` (one more level for a scope) up to `modules/`.
                    let mut target = PathBuf::new();
                    for _ in 0..=key_name.path_parts().len() {
                        target.push("..");
                    }
                    let dir = entry_dir_name(&target_name, to.as_str(), edge.git.as_ref());
                    join_parts(&target.join(dir).join("node_modules"), &target_parts)
                }
                EdgeTarget::App => join_parts(&app.join("node_modules"), &target_parts)
                    .canonicalize()
                    .map_err(|_| ModulesError::PinMissing(target_name.as_str().to_owned()))?,
            };
            links.insert(owned_parts(&key_name), target);
        }
        let label = row_label(name.as_str(), version.as_str(), row.git.as_ref());
        if !store.contains_of(&integrity) {
            return Err(ModulesError::StoreMissing(label));
        }
        // An entry is complete by its `package.json`; one that is a link, or none, could never be, and the entry would
        // be made again at each start.
        let entry = store.entry_of(&integrity);
        if !fs::symlink_metadata(entry.join("package.json")).is_ok_and(|metadata| metadata.file_type().is_file()) {
            // The text of npm before git: `the tarball of <name>@<version>`.
            let what = if row.git.is_some() { "the tree of" } else { "the tarball of" };
            return Err(ModulesError::NotAPackage(format!("{what} {label}")));
        }
        Ok(Planned {
            label,
            version: version.as_str().to_owned(),
            dir: entry_dir_name(&name, version.as_str(), row.git.as_ref()),
            parts: owned_parts(&name),
            stamp: stamp_of(&integrity, &entry),
            store: entry,
            links,
            npm: name,
        })
    }

    /// True when the entry of `planned` is there and equals its row: the stamp names its store entry, its
    /// `package.json` is the store's, and its links are the row's edges.
    fn is_complete(&self, planned: &Planned) -> bool {
        let modules = self.root.join(&planned.dir).join("node_modules");
        if !self.has_stamped_files(&planned.dir, &planned.parts, &planned.store, &planned.stamp) {
            return false;
        }
        let Ok(found) = Self::links_in(&modules, &planned.parts) else { return false };
        found.len() == planned.links.len()
            && found.iter().all(|parts| {
                planned.links.get(parts).is_some_and(|target| {
                    let path = join_parts(&modules, parts);
                    fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink())
                        && fs::read_link(&path).is_ok_and(|link| &link == target)
                })
            })
    }

    /// The path parts of each item of `modules` (an entry's `node_modules/`) other than the package `own`: each item,
    /// and each item of a `@scope` directory.
    fn links_in(modules: &Path, own: &[String]) -> io::Result<BTreeSet<Vec<String>>> {
        let mut found = BTreeSet::new();
        for item in fs::read_dir(modules)? {
            let item = item?;
            let first = item.file_name().to_string_lossy().into_owned();
            if first.starts_with('@') && item.file_type()?.is_dir() {
                for inner in fs::read_dir(item.path())? {
                    let parts = vec![first.clone(), inner?.file_name().to_string_lossy().into_owned()];
                    if parts != own {
                        found.insert(parts);
                    }
                }
            } else if std::slice::from_ref(&first) != own {
                found.insert(vec![first]);
            }
        }
        Ok(found)
    }

    /// Makes the entry of `planned` in `tmp/` and renames it into place; an old entry is renamed into `tmp/` first and
    /// then removed.
    fn make(&self, planned: &Planned) -> Result<(), ModulesError> {
        let tmp = self.new_tmp("").map_err(|error| io_error(&error))?;
        if let Err(error) = Self::fill(&tmp, planned, self.link) {
            remove_quietly(&tmp);
            return Err(io_error(&error));
        }
        let place = self.root.join(&planned.dir);
        if fs::symlink_metadata(&place).is_err() {
            if let Err(error) = fs::rename(&tmp, &place) {
                remove_quietly(&tmp);
                return Err(io_error(&error));
            }
            return Ok(());
        }
        let old = match self.new_tmp("-old") {
            Ok(old) => old,
            Err(error) => {
                remove_quietly(&tmp);
                return Err(io_error(&error));
            }
        };
        // `new_tmp` made the directory so that its name is taken; a rename onto an empty directory replaces it.
        let moved = fs::remove_dir(&old).and_then(|()| fs::rename(&place, &old));
        if let Err(error) = moved {
            remove_quietly(&tmp);
            return Err(io_error(&error));
        }
        if let Err(error) = fs::rename(&tmp, &place) {
            // The old entry goes back, so that a failure leaves the tree as it was.
            if let Err(back) = fs::rename(&old, &place) {
                tracing::warn!(entry = %planned.label, error = %back, "cannot put an old npm module entry back");
            }
            remove_quietly(&tmp);
            return Err(io_error(&error));
        }
        remove_quietly(&old);
        Ok(())
    }

    /// Writes the stamp, the files and the links of `planned` into `tmp`.
    fn fill(tmp: &Path, planned: &Planned, link: LinkFn) -> io::Result<()> {
        fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(tmp.join(STAMP))?.write_all(planned.stamp.as_bytes())?;
        let modules = tmp.join("node_modules");
        let package = join_parts(&modules, &planned.parts);
        private_dirs().create(&package)?;
        if copy_entry(&planned.store, &package, link)? {
            tracing::info!(name = %planned.npm.as_str(), version = %planned.version, "npm_module_copy");
        }
        for (parts, target) in &planned.links {
            let link = join_parts(&modules, parts);
            if let Some(parent) = link.parent() {
                private_dirs().create(parent)?;
            }
            symlink(target, &link)?;
        }
        Ok(())
    }

    /// A new directory `tmp/<ulid><suffix>` (mode 0700).
    fn new_tmp(&self, suffix: &str) -> io::Result<PathBuf> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let now_ms = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        let mut last_error = None;
        for _ in 0..MAX_TMP_TRIES {
            // The random part needs no secret: `create` refuses a name that is there, and the next try takes the next
            // ULID.
            let id = self.ids.lock().unwrap_or_else(PoisonError::into_inner).next(now_ms, |random| {
                let mut hasher = Sha512::new();
                hasher.update(now.as_nanos().to_be_bytes());
                hasher.update(std::process::id().to_be_bytes());
                let digest = hasher.finalize();
                for (byte, value) in random.iter_mut().zip(digest.iter()) {
                    *byte = *value;
                }
            });
            let dir = self.root.join(TMP).join(format!("{id}{suffix}"));
            match builder.create(&dir) {
                Ok(()) => return Ok(dir),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => last_error = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| io::Error::other("no free name in modules/tmp")))
    }

    /// `<data>/packages/sources/<package>/<link>` → `package_dir`, where `link` is a [`super::source_link_name`] (the
    /// version, or for a package from git the version and its commit); replaces a link that points elsewhere. `dir` is a
    /// directory below `modules/` (a `package_dir`), so a source link never leaves the tree. The caller holds the one-run
    /// mutex, or the data-directory lock with no server.
    ///
    /// # Errors
    /// `InvalidInput` for a link name that `source_link_name` does not give, or a `dir` that is not below `modules/` (also
    /// one with a `.` or `..` part); `AlreadyExists` when the path is not a link; else an I/O error.
    pub fn link_source(&self, package: &PackageName, name: &str, dir: &Path) -> io::Result<PathBuf> {
        if !super::is_source_link_name(name) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("\"{}\" is not a source link name", clip(name))));
        }
        let below = dir.strip_prefix(&self.root).is_ok_and(|rest| {
            rest.components().next().is_some() && rest.components().all(|part| matches!(part, std::path::Component::Normal(_)))
        });
        if !below {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a directory of the module tree", dir.display())));
        }
        let parent = self.data.join("sources").join(package.as_str());
        private_dirs().create(&parent)?;
        let link = parent.join(name);
        match fs::symlink_metadata(&link) {
            Ok(metadata) if !metadata.file_type().is_symlink() => {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is not a link", link.display())));
            }
            Ok(_) if fs::read_link(&link)? == dir => return Ok(link),
            _ => {}
        }
        // A new link renamed over the old one, so the path always names a package directory. `<name>.new` is no
        // link name, so a trim deletes one that a stop left.
        let new = parent.join(format!("{name}.new"));
        if fs::symlink_metadata(&new).is_ok() {
            fs::remove_file(&new)?;
        }
        symlink(dir, &new)?;
        fs::rename(&new, &link)?;
        Ok(link)
    }

    /// Deletes each entry that no row names, each `sources/` link that `keep_sources` (`(package, link name)`, the names of
    /// `link_source`) lacks, and `modules/tmp`. Returns the directory name of each deleted entry and
    /// `sources/<package>/<link name>` of each deleted link, sorted.
    ///
    /// The trim never changes a mode: the files of an entry are hard links of the store files. The caller first makes
    /// the tree of the lock rows that the database holds with `materialize` (pre-flight F25), so that after a failed
    /// operation the tree of the last good state comes back before the delete. The caller holds the one-run mutex, or
    /// the data-directory lock with no server, from that `materialize` to the end of the trim: the trim deletes
    /// `modules/tmp/*` of any `materialize` at the same time.
    ///
    /// # Errors
    /// An I/O error.
    pub fn trim(&self, rows: &[LockRow], keep_sources: &[(String, String)]) -> io::Result<Vec<String>> {
        let keep: BTreeSet<String> = rows
            .iter()
            .filter_map(|row| NpmName::parse(&row.name).ok().map(|name| entry_dir_name(&name, &row.version, row.git.as_ref())))
            .collect();
        let mut removed = Vec::new();
        for item in fs::read_dir(&self.root)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if name == TMP || name == MODULE_TREE_MARKER || keep.contains(&name) {
                continue;
            }
            remove_any(&item.path())?;
            removed.push(name);
        }
        for item in fs::read_dir(self.root.join(TMP))? {
            remove_any(&item?.path())?;
        }
        let keep_sources: BTreeSet<(&str, &str)> =
            keep_sources.iter().map(|(package, version)| (package.as_str(), version.as_str())).collect();
        let sources = self.data.join("sources");
        for package in fs::read_dir(&sources)? {
            let package = package?;
            let package_name = package.file_name().to_string_lossy().into_owned();
            if !package.file_type()?.is_dir() {
                remove_any(&package.path())?;
                removed.push(format!("sources/{package_name}"));
                continue;
            }
            for version in fs::read_dir(package.path())? {
                let version = version?;
                let version_name = version.file_name().to_string_lossy().into_owned();
                if keep_sources.contains(&(package_name.as_str(), version_name.as_str())) {
                    continue;
                }
                remove_any(&version.path())?;
                removed.push(format!("sources/{package_name}/{version_name}"));
            }
            remove_if_empty(&package.path())?;
        }
        removed.sort();
        Ok(removed)
    }
}
