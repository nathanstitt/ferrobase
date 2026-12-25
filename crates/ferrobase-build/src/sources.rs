//! The one rule for every file whose bytes the web build copies or inlines: an asset import from code,
//! `?url`, `.json` and `.txt` modules, a CSS `@import`, a CSS `url()` target, and the file reads of
//! build code (Tailwind's `@import`s, and uniwind's build code in QuickJS: [`check_build_read`]).
//!
//! The path is made canonical (symlinks followed, the case on disk), then it must be:
//!
//! - for an importer that is app code (`crate::web::is_app_code`): inside the app directory, not
//!   under `node_modules`, and not a hidden file or in a hidden directory (`.env.local.json`);
//! - for an importer that is a package file (under `node_modules`, or a linked package whose real path
//!   is outside the app): inside the importer's own package root;
//! - for an import by a package specifier (`pkg/logo.png`, `@scope/pkg/x.css`), from any importer:
//!   inside the root of the package that the name finds from the importer (`<dir>/node_modules/<name>`,
//!   made canonical, so a linked package's real root counts).
//!
//! A package root is the directory below the last `node_modules` component (two levels for a
//! `@scope`); for a linked package, the nearest directory above the file whose `package.json` has a
//! `name`. Every refusal names the path relative to the app, or from its `node_modules` part, never as
//! an absolute path of the build machine.
//!
//! A file below a module tree (a directory with the file [`MODULE_TREE_MARKER`], the npm packages of the data
//! directory) has one more rule: a bare import must find its package below the tree, or through a link of its own
//! entry (an `app` edge). Node's walk would else go on above the tree, to a `node_modules` of the app when the data
//! directory is below the app, and reach a package that the importer does not declare.
use std::path::{Component, Path, PathBuf};

use crate::error::BuildError;

/// The empty file at the root of a module tree (`<data>/packages/modules/`). `ferrobase_packages::npm::Modules`
/// writes it; it has the same text.
pub const MODULE_TREE_MARKER: &str = ".ferrobase-module-tree";

/// Why a file may not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    /// The refused path, as [`display`] names it.
    pub(crate) path: String,
    /// Why, as the end of a sentence that starts with the path.
    pub(crate) reason: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the file {} {}", self.path, self.reason)
    }
}

/// A path as errors name it: relative to the app inside it (`app/logo.png`); from its last
/// `node_modules` component for a package (`node_modules/pkg/x.css`); else as a path from the app
/// (`../shared/x.png`). Never absolute.
pub(crate) fn display(app: &Path, path: &Path) -> String {
    let text = |p: &Path| p.to_string_lossy().replace('\\', "/");
    if let Ok(rest) = path.strip_prefix(app)
        && !has_node_modules(rest)
    {
        return text(rest);
    }
    let parts: Vec<_> = path.components().collect();
    if let Some(at) = parts.iter().rposition(|c| c.as_os_str() == "node_modules") {
        return text(&parts[at..].iter().collect::<PathBuf>());
    }
    path_from(app, path)
}

/// The canonical root of the package `name` as Node and the bundler find it from the directory `from`: the
/// first `<ancestor>/node_modules/<name>` with a `package.json` file. `None` when no ancestor has it.
///
/// # Errors
///
/// The path that cannot be read and the error, for an error other than not-found.
pub(crate) fn node_package_root(from: &Path, name: &str) -> Result<Option<PathBuf>, (PathBuf, std::io::Error)> {
    match node_package_link(from, name)? {
        Some(candidate) => candidate.canonicalize().map(Some).map_err(|error| (candidate, error)),
        None => Ok(None),
    }
}

/// As [`node_package_root`], but the place as the lookup found it: `<ancestor>/node_modules/<name>`, the link path, not
/// made canonical.
///
/// # Errors
///
/// The path that cannot be read and the error, for an error other than not-found.
pub(crate) fn node_package_link(from: &Path, name: &str) -> Result<Option<PathBuf>, (PathBuf, std::io::Error)> {
    for dir in from.ancestors() {
        let candidate = dir.join("node_modules").join(name);
        let manifest = candidate.join("package.json");
        match std::fs::metadata(&manifest) {
            Ok(found) if found.is_file() => return Ok(Some(candidate)),
            Ok(_) => {}
            Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {}
            Err(error) => return Err((manifest, error)),
        }
    }
    Ok(None)
}

/// `path` as a relative path from `app` (`../outside/x`), both normalized lexically.
pub(crate) fn path_from(app: &Path, path: &Path) -> String {
    let (app, path) = (normalize(app), normalize(path));
    let common = app.components().zip(path.components()).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); app.components().count() - common];
    parts.extend(path.components().skip(common).map(|c| c.as_os_str().to_string_lossy().into_owned()));
    if parts.is_empty() { ".".to_string() } else { parts.join("/") }
}

/// Removes `.` and `..` components without touching the file system.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn has_node_modules(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == "node_modules")
}

/// Whether `file` (canonical) is app code: inside the app with no `node_modules` component below it.
fn is_app_file(app: &Path, file: &Path) -> bool {
    file.strip_prefix(app).is_ok_and(|rest| !has_node_modules(rest))
}

/// The package name at the start of a bare specifier (`pkg`, `@scope/pkg`), or `None` for a relative
/// or absolute path.
pub(crate) fn package_name(specifier: &str) -> Option<&str> {
    if specifier.is_empty() || specifier.starts_with('.') || specifier.starts_with('/') || Path::new(specifier).is_absolute() {
        return None;
    }
    let mut parts = specifier.splitn(3, '/');
    let first = parts.next()?;
    let name_part = |part: &str| !part.is_empty() && part != "." && part != "..";
    if first.starts_with('@') {
        let second = parts.next()?;
        (first.len() > 1 && name_part(second)).then(|| &specifier[..first.len() + 1 + second.len()])
    } else {
        name_part(first).then_some(first)
    }
}

/// The packages of which a client build has one copy: React and its renderers, the sync client and TanStack DB. Two
/// copies of React break each hook of the code that imports the second one (its `useContext` has no renderer); two
/// copies of the client give two `FerrobaseContext`s (a package's `useFerrobase` does not see the shell's provider);
/// two copies of TanStack DB give collections that the queries of the other copy do not know. One copy is one root and
/// one file per entry (`OneCopyRoots`): two builds of one package (its CommonJS and its ESM file) are two copies too.
const ONE_COPY_PACKAGES: [&str; 6] = ["react", "react-dom", "react-native", "@ferrobase/client", "@tanstack/db", "@tanstack/react-db"];

/// The importer from which a build resolves `specifier`, so that it has one copy of each package of
/// [`ONE_COPY_PACKAGES`]: `<app>/package.json` for a bare import of one (or a path in one, `react/jsx-runtime`) from a
/// real file outside the app, or from a file of a client package (`package_file`: a package directory or a companion,
/// in the app or outside it). Such a file can have its own copy below it, as a dev dependency. A file of a module tree
/// (below a directory with [`MODULE_TREE_MARKER`]) counts as outside the app, also when the data directory is inside
/// it: the dependencies of an operator package from npm are no package files. `None` for each other import: it resolves
/// from its importer.
pub(crate) fn one_copy_origin(app: &Path, importer: &str, specifier: &str, package_file: bool) -> Option<String> {
    let file = importer.split_once('?').map_or(importer, |(file, _)| file);
    let real = !file.starts_with('\0') && Path::new(file).is_absolute();
    let one_copy = package_name(specifier).is_some_and(|name| ONE_COPY_PACKAGES.contains(&name));
    if !(real && one_copy) {
        return None;
    }
    let path = Path::new(file);
    let outside = !path.starts_with(app) || path.ancestors().skip(1).any(|dir| dir.join(MODULE_TREE_MARKER).is_file());
    (outside || package_file).then(|| app.join("package.json").display().to_string())
}

/// The backstop of the one-copy rule: the canonical root of each package of [`ONE_COPY_PACKAGES`] that a build
/// resolved, with its name in an error, and the file of each entry of such a package (the bare specifier with no
/// query: `@tanstack/db`, `react/jsx-runtime`). A second root of one name is `client_package_two_copies`: an npm package
/// that holds its own copy, or any other path that [`one_copy_origin`] does not cover. A second file of one entry is
/// too (G47): two builds of one package in one copy, as a `require()` and an `import` of a dual package give, or a
/// tsconfig alias to one of its files next to a bare import. The files are recorded while the build resolves, and
/// [`OneCopyRoots::report`] judges them when the build (or a dev compile) has ended, so that its message names every
/// file and importer whatever the order of resolution. Both maps are under one lock, so that two racing first imports
/// cannot both be first. A clone shares the maps: the plugin records, the code that ran the build reports.
#[derive(Debug, Default, Clone)]
pub(crate) struct OneCopyRoots(std::sync::Arc<std::sync::Mutex<OneCopyState>>);

/// The most importers of one file that the message of [`OneCopyRoots::report`] names; it counts the others.
const LISTED_IMPORTERS: usize = 5;

/// Entry specifier -> canonical file -> (label of the file, labels of its importers).
type OneCopyFiles = std::collections::BTreeMap<String, std::collections::BTreeMap<PathBuf, (String, std::collections::BTreeSet<String>)>>;

#[derive(Debug, Default)]
struct OneCopyState {
    /// Package name -> (canonical root, label of the copy).
    roots: std::collections::BTreeMap<String, (PathBuf, String)>,
    files: OneCopyFiles,
    /// While a [`OneCopyHold`] lives: `Some`, with the files of the first clear since it started.
    held: Option<Option<OneCopyFiles>>,
}

impl OneCopyRoots {
    /// Forgets each root, for a full build of a dev session, which resolves each import again. A partial scan keeps them:
    /// it resolves only the changed and new modules, and a new copy that it meets is judged against the roots of the
    /// session (a package root does not move while an engine lives: an install changes the app's `package.json` or lock
    /// file, which starts new engines).
    pub(crate) fn clear_roots(&self) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).roots.clear();
    }

    /// Forgets each file, at the start of each scan (full or partial), so that a package that changed in the session (a
    /// new entry file) is no second file of what it was. The first clear in a [`OneCopyHold`] keeps the files for it.
    pub(crate) fn clear_files(&self) {
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let files = std::mem::take(&mut state.files);
        if let Some(kept @ None) = &mut state.held {
            *kept = Some(files);
        }
    }

    /// Records the root of the package that `specifier` of `importer` resolved to (`resolved`, a module id), when the
    /// package is one of [`ONE_COPY_PACKAGES`], and the file of the entry `specifier` with its importer (a second file
    /// is judged by [`OneCopyRoots::report`]). `origin` is the importer from which the build resolved it.
    ///
    /// # Errors
    /// `BuildError::ClientPackageTwoCopies` when the build has resolved another root of the same name.
    pub(crate) fn check(&self, app: &Path, importer: &str, origin: &str, specifier: &str, resolved: &str) -> Result<(), BuildError> {
        let Some(name) = package_name(specifier).filter(|name| ONE_COPY_PACKAGES.contains(name)) else { return Ok(()) };
        let file = Path::new(resolved.split_once('?').map_or(resolved, |(file, _)| file));
        if resolved.starts_with('\0') || !file.is_absolute() {
            return Ok(());
        }
        let Ok(canonical) = file.canonicalize() else { return Ok(()) };
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.roots.get(name).is_some_and(|(root, _)| in_package_source(root, &canonical)) {
            // An alias (`react-native` to `react-native-web` on the web) resolves to a package of another name: no root.
            let Some(root) = canonical.ancestors().skip(1).find(|dir| package_json_name(dir).as_deref() == Some(name)) else {
                return Ok(());
            };
            let label = one_copy_label(app, origin, name);
            match state.roots.get(name) {
                None => {
                    state.roots.insert(name.to_string(), (root.to_path_buf(), label));
                }
                Some((known, _)) if known == root => {}
                Some((_, first)) => {
                    return Err(BuildError::ClientPackageTwoCopies {
                        package: name.to_string(),
                        copies: format!("{first} and {label}"),
                        importer: import_label(app, importer),
                    });
                }
            }
        }
        let entry = specifier.split_once('?').map_or(specifier, |(entry, _)| entry);
        let file_label = import_label(app, &canonical.to_string_lossy());
        let importer_label = import_label(app, importer);
        let files = state.files.entry(entry.to_string()).or_default();
        files.entry(canonical).or_insert_with(|| (file_label, std::collections::BTreeSet::new())).1.insert(importer_label);
        Ok(())
    }

    /// The judgment of the files that the build recorded, when it has ended: a build's `build_end`, and the code that
    /// takes the plugin's error after a build or a dev compile (which runs no `build_end`).
    ///
    /// # Errors
    /// `BuildError::ClientPackageTwoCopies` for the first entry (by name) with two or more files: each file by name, with
    /// its importers by name (at most [`LISTED_IMPORTERS`], then how many more), so that the text does not depend on the
    /// order in which the build resolved them.
    pub(crate) fn report(&self) -> Result<(), BuildError> {
        judge(&self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).files)
    }

    /// Holds the files that a lazy compile of a dev session records until [`OneCopyHold::report`] judges them. The
    /// compile queues a rebuild before its caller can judge them, and that rebuild's `build_start` can run first: while
    /// the hold lives, the first [`OneCopyRoots::clear_files`] keeps the files it forgets for the hold.
    pub(crate) fn hold(&self) -> OneCopyHold<'_> {
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.held = Some(None);
        OneCopyHold(self)
    }
}

/// See [`OneCopyRoots::hold`]. A drop without [`OneCopyHold::report`] ends the hold (a failed compile queues no rebuild).
pub(crate) struct OneCopyHold<'a>(&'a OneCopyRoots);

impl OneCopyHold<'_> {
    /// As [`OneCopyRoots::report`], for the files that the build had recorded when the hold started or a clear came:
    /// the files of the first clear since the hold, else the files now.
    ///
    /// # Errors
    /// As [`OneCopyRoots::report`].
    pub(crate) fn report(self) -> Result<(), BuildError> {
        let mut state = self.0.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match state.held.take().flatten() {
            Some(kept) => judge(&kept),
            None => judge(&state.files),
        }
    }
}

impl Drop for OneCopyHold<'_> {
    fn drop(&mut self) {
        self.0.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).held = None;
    }
}

/// The judgment of [`OneCopyRoots::report`] on `files`.
fn judge(files: &OneCopyFiles) -> Result<(), BuildError> {
    let Some((entry, files)) = files.iter().find(|(_, files)| files.len() > 1) else { return Ok(()) };
    let mut named: Vec<(&String, String)> = files.values().map(|(label, importers)| (label, importer_list(importers))).collect();
    named.sort();
    let Some((last, importer)) = named.pop() else { return Ok(()) };
    let mut copies: Vec<String> = named.into_iter().map(|(label, importers)| format!("{label} (imported by {importers})")).collect();
    copies.push(last.clone());
    Err(BuildError::ClientPackageTwoCopies {
        package: package_name(entry).unwrap_or(entry).to_string(),
        copies: copies.join(" and "),
        importer,
    })
}

/// The importers of a file for the message of [`OneCopyRoots::report`]: the first [`LISTED_IMPORTERS`] by name, then
/// how many more.
fn importer_list(importers: &std::collections::BTreeSet<String>) -> String {
    let listed: Vec<&str> = importers.iter().take(LISTED_IMPORTERS).map(String::as_str).collect();
    match importers.len().saturating_sub(LISTED_IMPORTERS) {
        0 => listed.join(", "),
        more => format!("{} and {more} more", listed.join(", ")),
    }
}

/// The name of the copy of `name` that Node's lookup finds from `origin` (a file): its link path relative to the app
/// (`node_modules/react`, `node_modules/x/node_modules/react`), or `<name> outside the app` when the lookup ends
/// outside the app. Never a path of this machine and never a path that climbs out of the app.
fn one_copy_label(app: &Path, origin: &str, name: &str) -> String {
    let dir = Path::new(origin).parent().unwrap_or(app);
    match node_package_link(dir, name) {
        Ok(Some(link)) if normalize(&link).starts_with(app) => path_from(app, &link),
        _ => format!("{name} outside the app"),
    }
}

/// The name of the importer `importer` in an error: relative to the app inside it, or by its package name and path
/// (`node_modules/<package>/<path>`) outside it.
pub(crate) fn import_label(app: &Path, importer: &str) -> String {
    let file = Path::new(importer.split_once('?').map_or(importer, |(file, _)| file));
    if file.starts_with(app) {
        return display(app, file);
    }
    file.canonicalize().ok().and_then(|real| linked_package_label(&real)).unwrap_or_else(|| "a file outside the app".to_string())
}

/// Why a client build refuses an import of a virtual module (`virtual_importer`).
pub(crate) const VIRTUAL_IMPORTER_REASON: &str =
    "an import inside a virtual module would skip the read rule; put the code in a file of the app and import it from there";

/// The name of a virtual importer (an id that starts with `\0`) for an error, or `None` for a real file. The read
/// rule judges an import by the importer's file, and a virtual module has none, so the web and native builds refuse
/// each import of one. The plugins handle their own entry first. The other virtual modules of these builds:
/// - `\0rolldown/runtime.js`: Rolldown's runtime helpers (CommonJS interop is one of them); on the browser and
///   neutral platforms it imports nothing, and Rolldown loads it with no resolve hook.
/// - `\0@oxc-project+runtime…/helpers/…`: Oxc's transform helpers. Rolldown's own plugin runs before the build's
///   plugin and resolves them and their imports (each one is `./<helper>.js`), so they never reach it.
/// - `\0rolldown/data-url:…`: the module of a `data:` import. A `data:` module that imports nothing is allowed; each
///   import inside one is refused here.
pub(crate) fn virtual_importer(importer: &str) -> Option<&str> {
    let id = importer.strip_prefix('\0')?;
    Some(if id.starts_with("rolldown/data-url:") { "a data: URL module" } else { id })
}

/// The package root of a package file (canonical): below its last `node_modules` component, else the
/// nearest directory above it whose `package.json` has a `name` (a linked package).
pub(crate) fn own_package_root(file: &Path) -> Option<PathBuf> {
    let parts: Vec<Component<'_>> = file.components().collect();
    if let Some(at) = parts.iter().rposition(|c| c.as_os_str() == "node_modules") {
        let scoped = parts.get(at + 1).is_some_and(|c| c.as_os_str().to_string_lossy().starts_with('@'));
        let end = at + if scoped { 3 } else { 2 };
        if end > parts.len() - 1 {
            return None;
        }
        return parts[..end].iter().collect::<PathBuf>().canonicalize().ok();
    }
    file.ancestors()
        .skip(1)
        .find(|dir| {
            std::fs::read_to_string(dir.join("package.json"))
                .ok()
                .and_then(|text| ferrobase_json::from_str::<serde_json::Value>(&text).ok())
                .is_some_and(|json| json.get("name").and_then(serde_json::Value::as_str).is_some_and(|n| !n.is_empty()))
        })
        .map(Path::to_path_buf)
}

/// A name for `file` (canonical) that is outside the app and under no `node_modules` (a package that the
/// app links, whose real path is elsewhere): `node_modules/<package name>/<path in the package>`, from the
/// nearest directory above it whose `package.json` has a `name`; `None` when there is none. It does not
/// depend on where the package is on this machine.
pub(crate) fn linked_package_label(file: &Path) -> Option<String> {
    let root = file.ancestors().skip(1).find(|dir| package_json_name(dir).is_some())?;
    let name = package_json_name(root)?;
    let rest = file.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
    Some(format!("node_modules/{name}/{rest}"))
}

fn package_json_name(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let json: serde_json::Value = ferrobase_json::from_str(&text).ok()?;
    json.get("name").and_then(serde_json::Value::as_str).filter(|n| !n.is_empty()).map(String::from)
}

/// The canonical root of the package `name` as Node finds it from `from` (a directory):
/// `<ancestor>/node_modules/<name>`.
pub(crate) fn named_package_root(from: &Path, name: &str) -> Option<PathBuf> {
    from.ancestors().map(|dir| dir.join("node_modules").join(name)).find(|dir| dir.is_dir()).and_then(|dir| dir.canonicalize().ok())
}

/// Checks that `importer` (a file) may read `target` (the path that an import of `specifier` resolved
/// to), and returns the canonical target.
///
/// # Errors
///
/// A [`Refusal`] that names the target when it cannot be made canonical or is outside what the rule
/// allows the importer.
pub(crate) fn check_read(app: &Path, importer: &Path, specifier: &str, target: &Path) -> Result<PathBuf, Refusal> {
    let canonical =
        target.canonicalize().map_err(|_| Refusal { path: display(app, &normalize(target)), reason: "does not exist".into() })?;
    let importer = importer.canonicalize().unwrap_or_else(|_| importer.to_path_buf());
    check_tree_import(app, &importer, specifier, &canonical)?;
    let from_app = is_app_file(app, &importer);
    if from_app && is_app_file(app, &canonical) {
        // A hidden file or directory of the app (`.env.local.json`, `.git/`) is never an import's data.
        check_not_hidden(app, &canonical)?;
        return Ok(canonical);
    }
    if !from_app && own_package_root(&importer).is_some_and(|root| canonical.starts_with(root)) {
        return Ok(canonical);
    }
    let dir = importer.parent().unwrap_or(app);
    if let Some(name) = package_name(specifier)
        && named_package_root(dir, name).is_some_and(|root| canonical.starts_with(root))
    {
        return Ok(canonical);
    }
    let reason = if from_app {
        "is outside the app directory or under node_modules; app code may read the app's own files, and a package's files by the package's name"
    } else {
        "is outside the importing package's root; a package may read its own files, and another package's files by that package's name"
    };
    Err(Refusal { path: display(app, &canonical), reason: reason.into() })
}

/// The rule of a module tree (see the module text): when `importer` (canonical) is below a module tree and
/// `specifier` is bare, Node's walk from the importer for the name of the specifier, or for the name of the package
/// of the target (the resolver's `alias` and `browser` map one name to another), must find a `<dir>/node_modules/<name>`
/// below the tree (a link of its entry, also one to the app's copy of a pin) whose real root holds the target.
///
/// # Errors
/// A [`Refusal`] that names the target.
fn check_tree_import(app: &Path, importer: &Path, specifier: &str, canonical: &Path) -> Result<(), Refusal> {
    let Some(name) = package_name(specifier) else { return Ok(()) };
    let Some(tree) = importer.ancestors().skip(1).find(|dir| dir.join(MODULE_TREE_MARKER).is_file()) else { return Ok(()) };
    let dir = importer.parent().unwrap_or(importer);
    let declared = |name: &str| {
        dir.ancestors()
            .find(|ancestor| ancestor.join("node_modules").join(name).exists())
            .filter(|ancestor| ancestor.starts_with(tree))
            .and_then(|ancestor| ancestor.join("node_modules").join(name).canonicalize().ok())
            .is_some_and(|root| canonical.starts_with(root))
    };
    if declared(name) || target_package_name(canonical).is_some_and(|target| declared(&target)) {
        return Ok(());
    }
    Err(Refusal {
        path: display(app, canonical),
        reason: format!(
            "is not a dependency of the importing package of the module tree: its entry has no node_modules/{name}; a package of the tree imports only the packages of its lock row"
        ),
    })
}

/// The package name of a file below a `node_modules` directory: the part after the last `node_modules` (two parts for
/// a `@scope`).
fn target_package_name(file: &Path) -> Option<String> {
    let parts: Vec<String> = file.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
    let at = parts.iter().rposition(|part| part == "node_modules")?;
    let first = parts.get(at + 1)?;
    if first.starts_with('@') { parts.get(at + 2).map(|second| format!("{first}/{second}")) } else { Some(first.clone()) }
}

/// Whether a module file is one that no import may load: a name that starts with a dot and has no
/// extension (`.env`, `.npmrc`, `.netrc`). Its text can be valid JavaScript, and it is never code.
pub(crate) fn is_hidden_without_extension(file: &Path) -> bool {
    file.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.starts_with('.') && Path::new(&*name).extension().is_none()
    })
}

/// Whether `canonical` (a canonical path) is a file of an installed package: below a directory that is a
/// package root (a directory with a `package.json` that has a `name`, directly under a `node_modules`
/// directory or a `@scope` directory of one; a dot-directory such as `node_modules/.cache` is no package),
/// or, for a package that the app links (its real path is outside any `node_modules`), below the nearest
/// directory with such a `package.json` when the app's `node_modules` finds a package of that name
/// whose real root is that directory.
pub(crate) fn in_installed_package(app: &Path, canonical: &Path) -> bool {
    let parts: Vec<Component<'_>> = canonical.components().collect();
    if let Some(at) = parts.iter().rposition(|c| c.as_os_str() == "node_modules") {
        let first = parts.get(at + 1).map(|c| c.as_os_str().to_string_lossy().into_owned());
        let Some(first) = first else { return false };
        let scoped = first.starts_with('@');
        if first.starts_with('.') || (scoped && first.len() == 1) {
            return false;
        }
        let end = at + if scoped { 3 } else { 2 };
        // The file is below the root, not the root itself.
        if end >= parts.len() || parts[at + 1..end].iter().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
            return false;
        }
        let root: PathBuf = parts[..end].iter().collect();
        return package_json_name(&root).is_some();
    }
    let Some(root) = canonical.ancestors().skip(1).find(|dir| package_json_name(dir).is_some()) else { return false };
    package_json_name(root).and_then(|name| named_package_root(app, &name)).is_some_and(|found| found == root)
}

/// Whether a specifier has a `.` or `..` part: it climbs, so it is no plain package path.
fn has_dot_part(specifier: &str) -> bool {
    specifier.split('/').any(|part| part == ".." || part == ".")
}

/// The read rule for a script that an import resolved to: [`check_read`], and a hidden file with no
/// extension is refused whoever imports it. An import by a tsconfig alias (`by_alias`) from app code is
/// allowed when the canonical target is a file of the app or of an installed package (the alias may climb
/// with `..` or have the key `*`: the target is judged, not the key). A bare specifier with no `.` or `..` part whose
/// target is a file of an installed package is also allowed when the package is not the one that the name
/// finds from the importer: the resolver's `alias` and `browser` map one package to another (`react-native`
/// to `react-native-web`).
///
/// # Errors
///
/// A [`Refusal`] that names the target.
pub(crate) fn check_script(app: &Path, importer: &Path, specifier: &str, by_alias: bool, target: &Path) -> Result<PathBuf, Refusal> {
    let canonical =
        target.canonicalize().map_err(|_| Refusal { path: display(app, &normalize(target)), reason: "does not exist".into() })?;
    if is_hidden_without_extension(&canonical) {
        return Err(Refusal {
            path: display(app, &canonical),
            reason: "is a hidden file with no extension; it is no script and no import may load it".into(),
        });
    }
    // Before the fallback below, which allows any installed package by a bare name.
    check_tree_import(app, &importer.canonicalize().unwrap_or_else(|_| importer.to_path_buf()), specifier, &canonical)?;
    // A tsconfig `paths` alias from app code: the canonical target must be an app file or a file of an
    // installed package (a package that the app links is the app's own choice).
    if by_alias && is_app_file(app, &importer.canonicalize().unwrap_or_else(|_| importer.to_path_buf())) {
        if is_app_file(app, &canonical) || in_installed_package(app, &canonical) {
            // A hidden file or directory of the app (`.git/`, `.private/`) is never an import's data, by an alias either.
            check_not_hidden(app, &canonical)?;
            return Ok(canonical);
        }
        return Err(Refusal {
            path: display(app, &canonical),
            reason: "is outside the app directory and is no file of an installed package; a tsconfig alias may name the app's own files and packages' files".into(),
        });
    }
    match check_read(app, importer, specifier, target) {
        Ok(path) => Ok(path),
        Err(refusal) => {
            if package_name(specifier).is_some() && !has_dot_part(specifier) && in_installed_package(app, &canonical) {
                Ok(canonical)
            } else {
                Err(refusal)
            }
        }
    }
}

/// A hidden file or directory of the app (`.env`, `.git/`) is never build input; pnpm's store directory
/// `.pnpm` is. `canonical` is a canonical path; one outside the app has no hidden part to judge here.
///
/// # Errors
///
/// A [`Refusal`] that names the path.
pub(crate) fn check_not_hidden(app: &Path, canonical: &Path) -> Result<(), Refusal> {
    let hidden = canonical.strip_prefix(app).is_ok_and(|rest| {
        rest.components().any(|c| {
            let name = c.as_os_str().to_string_lossy();
            name.starts_with('.') && name != ".pnpm"
        })
    });
    if hidden {
        return Err(Refusal { path: display(app, canonical), reason: "is a hidden file of the app; build code does not read it".into() });
    }
    Ok(())
}

/// The read rule for a file of the app that the build reads by its own choice (not by an import), as for
/// app code that imports a file by path: the canonical path must be inside the app, not under
/// `node_modules`, and not a hidden file or in a hidden directory. Returns the canonical path.
///
/// # Errors
///
/// A [`Refusal`] when the path does not exist or is elsewhere.
pub(crate) fn check_app_read(app: &Path, path: &Path) -> Result<PathBuf, Refusal> {
    let canonical = path.canonicalize().map_err(|_| Refusal { path: display(app, &normalize(path)), reason: "does not exist".into() })?;
    if !is_app_file(app, &canonical) {
        return Err(Refusal {
            path: display(app, &canonical),
            reason: "is outside the app directory or under node_modules; the build reads only the app's own files here".into(),
        });
    }
    check_not_hidden(app, &canonical)?;
    Ok(canonical)
}

/// The read rule for a file of a package of the app that the server build reads: the canonical path must be inside
/// `package_dir` (the canonical directory of the package, also when the app links it from outside the app), not under a
/// `node_modules` below it, not a hidden file with no extension, and not in a hidden directory of the package. Returns
/// the canonical path.
///
/// # Errors
///
/// A [`Refusal`] when the path does not exist or is elsewhere.
pub(crate) fn check_package_file(app: &Path, package_dir: &Path, path: &Path) -> Result<PathBuf, Refusal> {
    let canonical = path.canonicalize().map_err(|_| Refusal { path: display(app, &normalize(path)), reason: "does not exist".into() })?;
    if !in_package_source(package_dir, &canonical) {
        return Err(Refusal {
            path: display(app, &canonical),
            reason: "is outside the directory of its package or under node_modules; a package may read only its own files here".into(),
        });
    }
    if is_hidden_without_extension(&canonical) {
        return Err(Refusal {
            path: display(app, &canonical),
            reason: "is a hidden file with no extension; it is no script and no import may load it".into(),
        });
    }
    check_not_hidden(package_dir, &canonical).map_err(|refusal| Refusal { path: display(app, &canonical), reason: refusal.reason })?;
    Ok(canonical)
}

/// Whether `canonical` is a file below `package_dir` (both canonical) with no `node_modules` component between them.
pub(crate) fn in_package_source(package_dir: &Path, canonical: &Path) -> bool {
    canonical.strip_prefix(package_dir).is_ok_and(|rest| !has_node_modules(rest))
}

/// Checks a read that build code in QuickJS asks for (`crate::uniwind`): the canonical path must be
/// inside the app directory (not a hidden file or directory, except pnpm's `.pnpm`), or inside the root of a package of the app's `node_modules` (made
/// canonical, so a linked package's real root counts). Returns the canonical path.
///
/// # Errors
///
/// A [`Refusal`] when the path does not exist or is elsewhere.
pub(crate) fn check_build_read(app: &Path, path: &Path) -> Result<PathBuf, Refusal> {
    let canonical = path.canonicalize().map_err(|_| Refusal { path: display(app, &normalize(path)), reason: "does not exist".into() })?;
    check_not_hidden(app, &canonical)?;
    if canonical.starts_with(app) {
        return Ok(canonical);
    }
    // A linked package: the path through the app's node_modules names the package.
    let through_modules = normalize(path).strip_prefix(app.join("node_modules")).ok().and_then(|rest| {
        let name = rest.to_string_lossy().replace('\\', "/");
        package_name(&name).and_then(|name| named_package_root(app, name))
    });
    if through_modules.is_some_and(|root| canonical.starts_with(root)) {
        return Ok(canonical);
    }
    Err(Refusal {
        path: display(app, &canonical),
        reason: "is outside the app directory and its node_modules packages; build code may read nothing else".into(),
    })
}

/// The text of the file at `path`, and the canonical path of the file that was opened. The path comes from the open
/// file, not from a second look at `path`: a link that gets another target between the read and that look cannot give
/// the bytes of one file with the name of another (the digest of dev mode holds both).
///
/// # Errors
///
/// The file cannot be opened or read, or is not UTF-8.
pub(crate) fn read_with_target(path: &Path) -> std::io::Result<(String, PathBuf)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    // With no path of the open file on this system (no `/proc`), the target is the path made canonical now: a link
    // that changes between the read and this call is then not seen until its next change (a limit).
    let target = match opened_path(&file) {
        Some(target) => target,
        None => path.canonicalize()?,
    };
    Ok((text, target))
}

/// The path of an open file, as the system gives it for its descriptor: `/proc/self/fd/<fd>` on Linux, `F_GETPATH`
/// on macOS. `None` when the system gives none.
fn opened_path(file: &std::fs::File) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok().filter(|path| path.is_absolute())
    }
    #[cfg(target_os = "macos")]
    {
        let mut path = PathBuf::new();
        nix::fcntl::fcntl(file, nix::fcntl::FcntlArg::F_GETPATH(&mut path)).ok().map(|_| path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = file;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// G47, R3: files of one entry of a one-copy package are judged when the build has ended. The message names every
    /// file by name, each with its importers by name (at most `LISTED_IMPORTERS`, then how many more): each order of
    /// resolution of three files gives the same text.
    #[test]
    fn the_files_message_does_not_depend_on_the_order() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        let package = app.join("node_modules/@tanstack/db");
        std::fs::create_dir_all(package.join("dist")).unwrap();
        std::fs::write(app.join("package.json"), "{\"name\": \"tiny\"}").unwrap();
        std::fs::write(package.join("package.json"), "{\"name\": \"@tanstack/db\"}").unwrap();
        for file in ["dist/esm.js", "dist/cjs.cjs", "dist/umd.js"] {
            std::fs::write(package.join(file), "\n").unwrap();
        }
        let origin = app.join("package.json").display().to_string();
        let file = |name: &str| package.join(name).display().to_string();
        let importer = |name: &str| app.join(name).display().to_string();
        // (importer, file): seven importers of the ESM file (two past the cap), one of each other file.
        let mut imports: Vec<(String, String)> =
            ["app/e1.tsx", "app/e2.tsx", "app/e3.tsx", "app/e4.tsx", "app/e5.tsx", "app/e6.tsx", "app/e7.tsx"]
                .into_iter()
                .map(|name| (importer(name), file("dist/esm.js")))
                .collect();
        imports.push((importer("app/c.tsx"), file("dist/cjs.cjs")));
        imports.push((importer("app/u.tsx"), file("dist/umd.js")));
        let mut texts = std::collections::BTreeSet::new();
        for order in [imports.clone(), imports.iter().rev().cloned().collect()] {
            let roots = OneCopyRoots::default();
            for (from, to) in &order {
                assert!(roots.check(&app, from, &origin, "@tanstack/db", to).is_ok(), "check judged a file before the end");
            }
            texts.insert(roots.report().map_or_else(|error| error.to_string(), |()| "no error".to_string()));
        }
        assert_eq!(texts.len(), 1, "the orders gave other texts: {texts:#?}");
        let text = texts.into_iter().next().unwrap_or_default();
        let want = "node_modules/@tanstack/db/dist/cjs.cjs (imported by app/c.tsx) and node_modules/@tanstack/db/dist/esm.js \
                    (imported by app/e1.tsx, app/e2.tsx, app/e3.tsx, app/e4.tsx, app/e5.tsx and 2 more) and node_modules/@tanstack/db/dist/umd.js \
                    (imported by app/u.tsx)";
        assert!(text.contains(want), "{text}");
        assert!(!text.contains(app.to_str().unwrap()), "{text}");
        // Another entry of the package (`@tanstack/db/sub`) and the same file again are no second file.
        let one_file = OneCopyRoots::default();
        one_file.check(&app, &importer("app/e1.tsx"), &origin, "@tanstack/db", &file("dist/esm.js")).unwrap();
        one_file.check(&app, &importer("app/e2.tsx"), &origin, "@tanstack/db", &file("dist/esm.js")).unwrap();
        one_file.check(&app, &importer("app/e2.tsx"), &origin, "@tanstack/db/sub", &file("dist/cjs.cjs")).unwrap();
        one_file.report().unwrap();
    }

    /// A lazy compile of a dev session queues a rebuild before its caller judges the files that it recorded. The
    /// rebuild's `build_start` (a `clear`) can run first: the held files are still judged, and the files of that
    /// rebuild are not.
    #[test]
    fn a_held_compile_is_judged_after_a_clear() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        let package = app.join("node_modules/@tanstack/db");
        std::fs::create_dir_all(package.join("dist")).unwrap();
        std::fs::write(app.join("package.json"), "{\"name\": \"tiny\"}").unwrap();
        std::fs::write(package.join("package.json"), "{\"name\": \"@tanstack/db\"}").unwrap();
        for file in ["dist/esm.js", "dist/cjs.cjs"] {
            std::fs::write(package.join(file), "\n").unwrap();
        }
        let origin = app.join("package.json").display().to_string();
        let file = |name: &str| package.join(name).display().to_string();
        let importer = |name: &str| app.join(name).display().to_string();
        let roots = OneCopyRoots::default();
        let hold = roots.hold();
        roots.check(&app, &importer("app/a.tsx"), &origin, "@tanstack/db", &file("dist/esm.js")).unwrap();
        roots.check(&app, &importer("app/b.tsx"), &origin, "@tanstack/db", &file("dist/cjs.cjs")).unwrap();
        roots.clear_files();
        roots.check(&app, &importer("app/c.tsx"), &origin, "@tanstack/db", &file("dist/esm.js")).unwrap();
        let text = hold.report().map_or_else(|error| error.to_string(), |()| "no error".to_string());
        let want = "node_modules/@tanstack/db/dist/cjs.cjs (imported by app/b.tsx) and node_modules/@tanstack/db/dist/esm.js";
        assert!(text.contains(want), "{text}");
        assert!(!text.contains("app/c.tsx"), "{text}");
        // With the hold gone, a clear forgets each file, and a new hold starts from what the build records after it.
        roots.clear_files();
        roots.report().unwrap();
        let hold = roots.hold();
        roots.check(&app, &importer("app/c.tsx"), &origin, "@tanstack/db", &file("dist/esm.js")).unwrap();
        hold.report().unwrap();
    }

    /// The path of a file that was opened through a link is the target at the open: a new target of the link after
    /// the open does not change it (the race of the review of Task 18, concern 4).
    #[test]
    fn the_path_of_an_opened_file_is_the_target_at_the_open() {
        let dir = ferrobase_testlog::private_tempdir();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("one.css"), ".a {}\n").unwrap();
        std::fs::write(root.join("two.css"), ".a {}\n").unwrap();
        std::os::unix::fs::symlink(root.join("one.css"), root.join("entry.css")).unwrap();
        let file = std::fs::File::open(root.join("entry.css")).unwrap();
        std::fs::remove_file(root.join("entry.css")).unwrap();
        std::os::unix::fs::symlink(root.join("two.css"), root.join("entry.css")).unwrap();
        assert_eq!(opened_path(&file), Some(root.join("one.css")));
        let (text, target) = read_with_target(&root.join("entry.css")).unwrap();
        assert_eq!((text.as_str(), target), (".a {}\n", root.join("two.css")));
    }

    /// A file of a module tree below the app (`<app>/data/packages/modules/`): a bare import of a name that the entry
    /// links (also a link to the app's copy) passes the read rules of the web, native and server builds; a name that
    /// only the app's `node_modules` has is refused by both rules.
    #[test]
    fn a_bare_import_of_the_tree_stays_in_the_tree() {
        let dir = ferrobase_testlog::private_tempdir();
        let app = dir.path().canonicalize().unwrap();
        let write = |path: &Path, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        for name in ["phantom", "react"] {
            write(&app.join("node_modules").join(name).join("package.json"), &format!("{{\"name\":\"{name}\"}}"));
            write(&app.join("node_modules").join(name).join("index.js"), "export {}\n");
        }
        let tree = app.join("data/packages/modules");
        write(&tree.join(MODULE_TREE_MARKER), "");
        let crm = tree.join("crm@1.0.0/node_modules/crm");
        write(&crm.join("package.json"), "{\"name\":\"crm\"}");
        write(&crm.join("index.js"), "export {}\n");
        let dep = tree.join("dep@1.0.0/node_modules/dep");
        write(&dep.join("package.json"), "{\"name\":\"dep\"}");
        write(&dep.join("index.js"), "export {}\n");
        std::os::unix::fs::symlink("../../dep@1.0.0/node_modules/dep", tree.join("crm@1.0.0/node_modules/dep")).unwrap();
        std::os::unix::fs::symlink(app.join("node_modules/react"), tree.join("crm@1.0.0/node_modules/react")).unwrap();
        let importer = crm.join("index.js");
        for (specifier, target) in [("dep", dep.join("index.js")), ("react", app.join("node_modules/react/index.js"))] {
            assert_eq!(check_script(&app, &importer, specifier, false, &target), Ok(target.clone()), "{specifier}");
            assert_eq!(check_read(&app, &importer, specifier, &target), Ok(target.clone()), "{specifier}");
        }
        let phantom = app.join("node_modules/phantom/index.js");
        let script = check_script(&app, &importer, "phantom", false, &phantom).unwrap_err();
        assert_eq!(script.path, "node_modules/phantom/index.js");
        assert!(check_read(&app, &importer, "phantom", &phantom).is_err());
        // The twin: the same import from app code passes.
        write(&app.join("app/index.ts"), "export {}\n");
        assert_eq!(check_script(&app, &app.join("app/index.ts"), "phantom", false, &phantom), Ok(phantom.clone()));
    }

    #[test]
    fn package_names_of_specifiers() {
        assert_eq!(package_name("pkg"), Some("pkg"));
        assert_eq!(package_name("pkg/a/b.png"), Some("pkg"));
        assert_eq!(package_name("@s/pkg/a.png"), Some("@s/pkg"));
        assert_eq!(package_name("@s"), None);
        assert_eq!(package_name("./a.png"), None);
        assert_eq!(package_name("../a.png"), None);
        assert_eq!(package_name("/abs/a.png"), None);
        // `.` and `..` are no package names, also as the second part of a scope.
        assert_eq!(package_name("@babel/.."), None);
        assert_eq!(package_name("@babel/."), None);
        assert_eq!(package_name("@babel//x"), None);
        assert_eq!(package_name("@/x"), None);
        assert_eq!(package_name("pkg//x"), Some("pkg"));
    }

    #[test]
    fn paths_are_named_without_the_machine_part() {
        let app = Path::new("/work/app");
        assert_eq!(display(app, Path::new("/work/app/app/logo.png")), "app/logo.png");
        assert_eq!(display(app, Path::new("/work/app/node_modules/pkg/x.css")), "node_modules/pkg/x.css");
        assert_eq!(display(app, Path::new("/work/outside/x.png")), "../outside/x.png");
        assert_eq!(path_from(app, app), ".");
    }
}
