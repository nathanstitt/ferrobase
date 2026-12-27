//! The classes of a changed path (spec, section 7, the second table): which work of the session a change asks for.
//! A pure function: no file system access.
//!
//! The function is conservative (ruling of the review of Task 17): a missed build shows old code, and an extra build
//! only costs time. So when a path can change the work of a class, it is in that class.
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

use ferrobase_data::PackageName;

use super::change::{ChangeKind, FileChange};

/// The client directories of one package, from its compiled manifest (ruling 16).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientDirs {
    /// The package name.
    pub package: String,
    /// `client.routes`, relative to the package directory.
    pub routes: Option<String>,
    /// `client.publicRoutes`, relative to the package directory: a route file there is a route as one of `routes` is.
    pub public_routes: Option<String>,
    /// `client.help`, relative to the package directory.
    pub help: Option<String>,
    /// Each settings `component` and each slot entry `module` (a module path in the package, no extension): a lazy import
    /// that a file which comes or goes resolves again.
    pub components: Vec<String>,
    /// The targets of the `exports` of its `package.json` (`./ui/*`, `./forms/index.ts`), in map order (spec 14.4.7).
    pub exports: Vec<String>,
}

/// A Rust companion that is a watched root (ruling 17): a link to a directory outside `node_modules`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompanionRoot {
    /// The real directory of the companion.
    pub dir: PathBuf,
    /// The link path where the build finds the companion (`<app>/node_modules/<npm>`, or above the app): the form of its
    /// files in the module ids of an engine.
    pub link: PathBuf,
    /// The npm name: the app shows the files as `node_modules/<npm>/…`.
    pub npm: String,
    /// The name of the package that the companion serves (its entry in [`Layout::client`]).
    pub package: String,
    /// The real directory is inside the app: the app watch has its files, so no root is added. Its files still get the
    /// client rules (a new route file is a Routes change), as those of a link to a place inside the app do
    /// ([`Layout::inside`]).
    pub inside: bool,
}

/// What the session knows about the app's files, for the classes.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// The client directories of each package with client parts, from the manifests of the last good load. A Rust
    /// companion that is a watched root has its entry here too.
    pub client: Vec<ClientDirs>,
    /// The Rust companions that are watched roots ([`CompanionRoot`]).
    pub companions: Vec<CompanionRoot>,
    /// The app directory, canonical.
    pub app: PathBuf,
    /// The real directory of each package that is a link to a place outside the app, with its name.
    pub linked: Vec<(PathBuf, String)>,
    /// The real directory of each package that is a link to a place inside the app, with its name
    /// (`WatchRoots::inside`). A file below it has the classes of its path in the app and of its path in the package.
    pub inside: Vec<(PathBuf, String)>,
    /// Each file that the last schema bundles and the last server bundle read, canonical, and each path that a relative
    /// import of them that found no file would have read (a Create of it can fix the import).
    pub server_read: BTreeSet<PathBuf>,
    /// Each file that the last stylesheet read (CSS files, `@import` and `url()` targets), as `DevStylesheet::read`
    /// gives them (canonical, and as written for a link of the app).
    pub style_read: BTreeSet<PathBuf>,
    /// The directories of the class scan of Tailwind, canonical.
    pub scan_dirs: Vec<PathBuf>,
    /// The last load of the backend failed. A Create under `packages/` or beside a file of `server_read` is then
    /// `server` too: it can be the file that an import by a package name or an alias did not find.
    pub backend_failed: bool,
    /// Each target of a key with more than one target: an `exports` key of a package of the map (an array, or conditions)
    /// and a tsconfig `paths` key of the app. Each is a directory (canonical) and the target relative to it. The builds
    /// try the targets in turn and take the first file that exists, so a new file of an earlier target changes the file of
    /// the import (final review M1 of plan package-imports).
    pub fallback_targets: Vec<(PathBuf, String)>,
}

/// The work that a change asks for (spec 7). A path can be in more than one class.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "one flag for each class of spec 7, which a path can have together")]
pub struct Classes {
    /// A config file of the app root: a new web engine, then a reload.
    pub config: bool,
    /// A route file that comes or goes: a full build, then a reload.
    pub routes: bool,
    /// A file under `public/`: the site reads `public/` again, then a reload.
    pub public: bool,
    /// A file of the backend (spec 15).
    pub server: bool,
    /// A file that the web engine gets.
    pub web: bool,
    /// An input of the stylesheet.
    pub style: bool,
}

impl Classes {
    /// Whether the path is in no class.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self == Classes::default()
    }

    /// The classes of both.
    #[must_use]
    pub fn union(self, other: Classes) -> Classes {
        Classes {
            config: self.config || other.config,
            routes: self.routes || other.routes,
            public: self.public || other.public,
            server: self.server || other.server,
            web: self.web || other.web,
            style: self.style || other.style,
        }
    }
}

/// The directories that a package brings from outside the app, each with the link path where the build finds it, and the
/// roots of the project: the app and each of those directories, canonical.
#[derive(Debug, Clone, Default)]
pub struct LinkMap {
    links: Vec<(PathBuf, PathBuf)>,
    roots: Vec<PathBuf>,
}

impl LinkMap {
    /// Whether the canonical path `real` is a root of the project or below one (plan nb-g40, R4).
    #[must_use]
    pub fn in_roots(&self, real: &Path) -> bool {
        self.roots.iter().any(|root| real.starts_with(root))
    }

    /// The path of the file `path` as an engine's graph names its module. A file that a package brings from a directory
    /// outside the app (a linked package, a companion that is a root) has the module id of its path through the link when
    /// the entry imports it, and its real path when another file of the package imports it by a relative path. A change
    /// event has the real path: each id in `modules` that names the file (a file can be a module under both ids, and both
    /// must change), else `path`.
    #[must_use]
    pub fn module_paths(&self, path: &Path, modules: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
        let mut ids: Vec<PathBuf> = self.forms(path).into_iter().filter(|id| modules.contains(id)).collect();
        if ids.is_empty() {
            ids.push(path.to_path_buf());
        }
        ids
    }

    /// The path `path` and each form of it through a link (plan nb-g40, R5): the real path first, then its path through
    /// each link whose directory holds it.
    #[must_use]
    pub fn forms(&self, path: &Path) -> Vec<PathBuf> {
        let through_links = self.links.iter().filter_map(|(dir, link)| path.strip_prefix(dir).ok().map(|rest| link.join(rest)));
        std::iter::once(path.to_path_buf()).chain(through_links).collect()
    }
}

impl Layout {
    /// The link paths of the linked packages and of the companions that are roots.
    #[must_use]
    pub fn link_map(&self) -> LinkMap {
        let packages = self.app.join("packages");
        let linked = self.linked.iter().map(|(dir, name)| (dir.clone(), packages.join(name)));
        let links: Vec<(PathBuf, PathBuf)> =
            linked.chain(self.companions.iter().map(|companion| (companion.dir.clone(), companion.link.clone()))).collect();
        let roots = std::iter::once(self.app.clone()).chain(links.iter().map(|(dir, _)| dir.clone())).collect();
        LinkMap { links, roots }
    }
}

/// The path of `change` as the app shows it (`packages/notes/schema.ts` also for a linked package), or `None` outside
/// the roots. The parts are joined with `/`.
#[must_use]
pub fn app_path(layout: &Layout, path: &Path) -> Option<String> {
    let (prefix, rest) = match path.strip_prefix(&layout.app) {
        Ok(rest) => (None, rest),
        Err(_) => match layout.linked.iter().find(|(dir, _)| path.starts_with(dir)) {
            Some((dir, name)) => (Some(vec!["packages".to_string(), name.clone()]), path.strip_prefix(dir).ok()?),
            None => {
                let companion = layout.companions.iter().find(|companion| path.starts_with(&companion.dir))?;
                (Some(vec!["node_modules".to_string(), companion.npm.clone()]), path.strip_prefix(&companion.dir).ok()?)
            }
        },
    };
    let mut parts: Vec<String> = prefix.unwrap_or_default();
    for component in rest.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            // A canonical path has no other component below a root.
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

/// The classes of `change` (spec 7, the second table). A file below a package that is a link to a place inside the
/// app has the classes of both of its paths.
#[must_use]
pub fn classify(layout: &Layout, change: &FileChange) -> Classes {
    let Some(relative) = app_path(layout, &change.path) else { return Classes::default() };
    let parts: Vec<&str> = relative.split('/').filter(|part| !part.is_empty()).collect();
    let mut classes = classes_of(layout, &parts, change);
    for (dir, name) in &layout.inside {
        if let Some(rest) = strip_fs_prefix(&change.path, dir) {
            let in_package: Vec<&str> = ["packages", name.as_str()].into_iter().chain(rest.iter().map(String::as_str)).collect();
            classes = classes.union(classes_of(layout, &in_package, change));
        }
    }
    for companion in &layout.companions {
        if let Some(rest) = strip_fs_prefix(&change.path, &companion.dir) {
            let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
            classes = classes.union(companion_classes(layout, &companion.package, &rest, change));
        }
    }
    classes
}

/// What a path of a client package adds to its classes (ruling 16): a route file that comes or goes, any change below the
/// help directory (`help_only`: the Tailwind scan reads no help file), and a settings component or a slot entry that comes
/// or goes.
#[derive(Debug, Clone, Copy, Default)]
struct ClientEffect {
    routes: bool,
    help_only: bool,
}

/// The effect of the file `rest` (parts below the package directory) of `package` on its classes.
fn client_effect(layout: &Layout, package: &str, rest: &[&str], kind: ChangeKind) -> ClientEffect {
    let Some(dirs) = layout.client.iter().find(|dirs| fold(&dirs.package) == fold(package)) else { return ClientEffect::default() };
    let folded: Vec<String> = rest.iter().map(|part| fold(part)).collect();
    let comes_or_goes = matches!(kind, ChangeKind::Create | ChangeKind::Delete);
    let below = |dir: &Option<String>| {
        dir.as_deref().is_some_and(|dir| {
            let dir: Vec<String> = dir.split('/').filter(|part| !part.is_empty() && *part != ".").map(fold).collect();
            !dir.is_empty() && folded.len() > dir.len() && folded.starts_with(&dir)
        })
    };
    let name = folded.last().map_or("", String::as_str);
    let is_route_file = name.ends_with(".ts") || name.ends_with(".tsx");
    let in_routes = below(&dirs.routes) || below(&dirs.public_routes);
    let in_help = below(&dirs.help);
    let path = folded.join("/");
    let component = comes_or_goes && dirs.components.iter().any(|component| component_matches(&path, component));
    let export = comes_or_goes && dirs.exports.iter().any(|target| export_matches(&path, target));
    ClientEffect {
        routes: (in_routes && ((comes_or_goes && is_route_file) || kind == ChangeKind::Delete)) || in_help || component || export,
        help_only: in_help,
    }
}

/// The source extensions of an entry file (spec 14.4.1).
const SOURCE_EXTENSIONS: [&str; 5] = ["tsx", "ts", "jsx", "js", "mjs"];

/// Whether `file` (a path below the package directory, folded) can be the file of the `exports` target `target`
/// (spec 14.4.7): for a target with a source extension, the named file itself, or a platform file of its stem with any
/// source extension (ruling 3: the platform file wins over the named file); for one with none, the path with no extension
/// and no platform part, or that path with no `/index`. A `*` of the target matches one or more bytes.
fn export_matches(file: &str, target: &str) -> bool {
    let target = fold(target.trim_start_matches("./"));
    let Some((stem, _)) = file.rsplit_once('.').filter(|(_, extension)| SOURCE_EXTENSIONS.contains(extension)) else {
        return false;
    };
    let platform_stem = ["web", "native", "ios", "android"].iter().find_map(|platform| stem.strip_suffix(&format!(".{platform}")));
    let plain = platform_stem.unwrap_or(stem);
    if let Some(target_stem) = SOURCE_EXTENSIONS.iter().find_map(|known| target.strip_suffix(&format!(".{known}"))) {
        return match platform_stem {
            Some(plain) => pattern_matches(target_stem, plain),
            None => pattern_matches(&target, file),
        };
    }
    pattern_matches(&target, plain) || plain.strip_suffix("/index").is_some_and(|directory| pattern_matches(&target, directory))
}

/// Whether `text` matches `pattern`, whose one `*` (if any) stands for one or more bytes.
fn pattern_matches(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        Some((prefix, suffix)) => text.len() > prefix.len() + suffix.len() && text.starts_with(prefix) && text.ends_with(suffix),
        None => pattern == text,
    }
}

/// Whether `file` (a path below the package directory) is the settings component `component`: the path without its
/// extension and without one platform part equals the component path.
fn component_matches(file: &str, component: &str) -> bool {
    let Some(stem) = ["ts", "tsx", "js", "jsx"].iter().find_map(|extension| file.strip_suffix(&format!(".{extension}"))) else {
        return false;
    };
    let plain = ["web", "native", "ios", "android"].iter().find_map(|platform| stem.strip_suffix(&format!(".{platform}"))).unwrap_or(stem);
    let component = component.trim_start_matches("./");
    plain == fold(component)
}

/// The classes of the file `rest` (parts below the directory) of a Rust companion that is a watched root. The app shows
/// the file as `node_modules/<npm>/…`, which no other rule reads. A client file is web code; the Tailwind scan may read
/// it, so an extra style build only costs time.
fn companion_classes(layout: &Layout, package: &str, rest: &[&str], change: &FileChange) -> Classes {
    if rest.is_empty() || is_ignored(rest) {
        return Classes::default();
    }
    let effect = client_effect(layout, package, rest, change.kind);
    let name = fold(rest[rest.len() - 1]);
    let style_read = layout.style_read.contains(&change.path);
    Classes { routes: effect.routes, web: true, style: style_read || (!effect.help_only && !name.ends_with(".css")), ..Classes::default() }
}

/// The classes of the path `parts` (relative to the app) of `change`.
fn classes_of(layout: &Layout, parts: &[&str], change: &FileChange) -> Classes {
    let server_read = layout.server_read.contains(&change.path);
    let style_read = layout.style_read.contains(&change.path);
    // A file that a bundle or the stylesheet read has its classes whatever its name.
    if parts.is_empty() || (!server_read && !style_read && is_ignored(parts)) {
        return Classes::default();
    }
    // The names as the file system compares them.
    let folded: Vec<String> = parts.iter().map(|part| fold(part)).collect();
    let name = folded[folded.len() - 1].as_str();
    let top = folded[0].as_str();
    let comes_or_goes = matches!(change.kind, ChangeKind::Create | ChangeKind::Delete);
    // The path below the app root, by which the scan directories (paths of the app) name it.
    let in_app = layout.app.join(parts.join("/"));
    // The files that resolve imports: a tsconfig (`paths`, and the files that it extends) and a `package.json`
    // (`imports`).
    let resolves = name == "package.json" || (name.starts_with("tsconfig") && name.ends_with(".json"));

    let config = parts.len() == 1 && (resolves || name == "pnpm-lock.yaml" || name.starts_with(".env"));
    let public = top == "public";
    // A directory of `packages/` is a package, or makes the load of the app fail when its name is no package name; a
    // file directly in `packages/` (a name with an extension that is no package name) is neither.
    let package = top == "packages"
        && (parts.len() >= 3 || (parts.len() == 2 && (PackageName::parse(parts[1]).is_ok() || Path::new(name).extension().is_none())));
    // The server code of a package: each file under `packages/<name>/server/`, the entry and what it imports there, and
    // the generated files of `ferrobase types`. A Create or a Delete there can be the entry. A `server/` of the app root
    // is refused by the build (`server_dir_removed`), so it is server code too: its change shows the error.
    // The seed of a package and its assets are read by the server build only (plan 4d, ruling 56).
    let seed = package && ((parts.len() == 3 && name == "seed.ts") || (parts.len() >= 3 && folded[2] == "seed-assets"));
    let server_code = top == "server" || (top == "packages" && parts.len() >= 3 && folded[2] == "server") || seed;
    // The migrations of a package, and the app's own (`<app>/migrations`, the extra fields of `users`).
    let migrations_dir = (package && parts.len() == 3 && folded[2] == "migrations") || (top == "migrations" && parts.len() == 1);
    // `mkdir` alone changes no schema: the Create of the file that follows does. A directory that is moved in with its
    // files can be the only change of the batch, so one with an entry, or one that cannot be read, is server code.
    if migrations_dir
        && change.kind == ChangeKind::Create
        && std::fs::read_dir(&change.path).is_ok_and(|mut entries| entries.next().is_none())
    {
        return Classes::default();
    }
    let migration = (package && parts.len() >= 3 && folded[2] == "migrations") || top == "migrations";
    // `<app>/users.ts` declares the extra fields of `users`. A new one is in no `server_read` yet (no bundle read it).
    let users_extension = parts.len() == 1 && name == ferrobase_build::USERS_FILE;
    // Production's route walk reads each `.ts` and `.tsx` file under `app/`, also in a dot directory. A Delete can be
    // of a directory (also one with a dot in its name, `app/v1.2`) that held routes that no batch named.
    let route_name = name.ends_with(".ts") || name.ends_with(".tsx");
    let routes = top == "app" && parts.len() >= 2 && ((comes_or_goes && route_name) || change.kind == ChangeKind::Delete);
    // While the last load of the backend failed, a new file under `packages/` or beside a file that the bundles read
    // can be the file that an import by a package name or an alias did not find.
    let beside_server_read = layout.server_read.iter().any(|file| file.parent() == change.path.parent());
    let fix_of_failed_load =
        layout.backend_failed && change.kind == ChangeKind::Create && ((top == "packages" && parts.len() >= 2) || beside_server_read);
    // Also while the last load passed, a new file can change the file of an import that it resolved (Task 10a of plan
    // package-imports).
    let new_resolution = change.kind == ChangeKind::Create && changes_a_resolution(&layout.server_read, &change.path);
    // A new file of a target of a key with more than one target can come before the file that the builds took: the
    // server and the client builds resolve again (a full build).
    let new_fallback = change.kind == ChangeKind::Create && is_fallback_target(&layout.fallback_targets, &change.path);
    // The mail templates of the app (plan 1e-3, fact B9): a file that changed is in `server_read`; a file that comes or
    // goes is not there yet (or no more), and it changes the templates that the backend loads.
    let mail = top == "mail";
    let server = (package && parts.len() == 3 && (name == "schema.ts" || name == "manifest.ts"))
        || server_code
        || migration
        || users_extension
        || (mail && comes_or_goes)
        || (package && parts.len() == 2 && comes_or_goes)
        || (resolves && (parts.len() == 1 || package))
        || server_read
        || fix_of_failed_load
        || new_resolution
        || new_fallback;
    // The web build never reads a config file of the root, the server code (its guard refuses an import of it) or a
    // migration. A public file can be a module that web code imports: the engine ignores a path that is no module of
    // its graph.
    let web = !config && !server_code && !migration && !mail;
    // The class scan of Tailwind reads no CSS file; a CSS file is an input only when a stylesheet read it.
    let scanned = !name.ends_with(".css") && layout.scan_dirs.iter().any(|dir| strip_fs_prefix(&in_app, dir).is_some());
    // A client file of a package (ruling 16). A help file is no input of the stylesheet scan.
    let client =
        if package && parts.len() >= 3 { client_effect(layout, parts[1], &parts[2..], change.kind) } else { ClientEffect::default() };
    let style = (web && scanned && !client.help_only) || style_read;
    Classes { config, routes: routes || client.routes || new_fallback, public, server, web, style }
}

/// Whether `path` can be the file of a target of `targets` (see [`Layout::fallback_targets`]), by the rule of
/// [`export_matches`]: the path below the directory of the target, as the file system compares names.
fn is_fallback_target(targets: &[(PathBuf, String)], path: &Path) -> bool {
    targets.iter().any(|(dir, target)| {
        strip_fs_prefix(path, dir)
            .is_some_and(|rest| export_matches(&rest.iter().map(|part| fold(part)).collect::<Vec<_>>().join("/"), target))
    })
}

/// Whether a new file at `path` can change the file of an import that the server build resolved to a file of `read`
/// (Task 10a of plan package-imports). The resolver tries the server extensions in order, and a file before the `index`
/// file of a directory (also an `exports` target with no extension). So the new file has a server extension, and its path
/// with no extension is the path with no extension of a file of `read` (`norm.ts` beside `norm.js`, `index.ts` beside
/// `index.js`), or a directory that holds a file of `read` (`norm.ts` beside `norm/index.ts`). The rule reads paths only:
/// it is the same for a file of the app, of a package, and of a peer that an import by npm name reaches, with or without
/// client parts. It can give an extra build (the import named the file in full); it misses none of these cases.
fn changes_a_resolution(read: &BTreeSet<PathBuf>, path: &Path) -> bool {
    let Some(extension) = path.extension() else { return false };
    let extension = fold(&extension.to_string_lossy());
    if !ferrobase_build::SERVER_EXTENSIONS.iter().any(|known| known.trim_start_matches('.') == extension) {
        return false;
    }
    let stem = path.with_extension("");
    read.iter().any(|file| file.with_extension("") == stem || file.parent() == Some(stem.as_path()))
}

/// A name that is never a file of the app's code: a temporary name of an editor ([`is_editor_temporary`]), a hidden
/// name with no extension (`.env`, `.npmrc`: no import may load it, and `.env*` of the app root is config), or a path
/// under a directory that no walk enters ([`ferrobase_build::walk::NEVER_WALKED`]: `node_modules`, `.git`,
/// `.ferrobase`). A dot directory is no reason: production's route walk and the read rule of the web build read the
/// files in it.
fn is_ignored(parts: &[&str]) -> bool {
    let name = fold(parts[parts.len() - 1]);
    let hidden = name.starts_with('.') && Path::new(&name).extension().is_none() && !(parts.len() == 1 && name.starts_with(".env"));
    is_editor_temporary(&name) || hidden || parts.iter().any(|part| ferrobase_build::walk::NEVER_WALKED.contains(&fold(part).as_str()))
}

/// A file that an editor writes beside the file that it edits:
/// - Vim: a backup `x~`, the test file `4913` (a write check), a swap file `.x.swp` (`.swo`, `.swx`);
/// - Emacs: a lock `.#x` (a link), an autosave `#x#`, a backup `x~`;
/// - JetBrains (safe write): `x___jb_tmp___`, `x___jb_old___`;
/// - a name that starts with `.~` (an editor's temporary copy, as `.~x`; also the temporary file of
///   `ferrobase migrate generate`).
fn is_editor_temporary(name: &str) -> bool {
    let swap = name.starts_with('.') && (name.ends_with(".swp") || name.ends_with(".swo") || name.ends_with(".swx"));
    let emacs_autosave = name.len() > 2 && name.starts_with('#') && name.ends_with('#');
    name.ends_with('~')
        || name == "4913"
        || swap
        || name.starts_with(".#")
        || emacs_autosave
        || name.ends_with("___jb_tmp___")
        || name.ends_with("___jb_old___")
        || name.starts_with(".~")
}

/// `name` as the file system of the app compares it: macOS (APFS, HFS+) ignores the case of a name by default, Linux
/// does not.
pub(super) fn fold(name: &str) -> String {
    if cfg!(target_os = "macos") { name.to_lowercase() } else { name.to_string() }
}

/// The parts of `path` below `dir`, when `path` is `dir` or below it, with names compared as [`fold`] does.
fn strip_fs_prefix(path: &Path, dir: &Path) -> Option<Vec<String>> {
    let mut parts = path.components();
    for expected in dir.components() {
        let part = parts.next()?;
        if fold(&part.as_os_str().to_string_lossy()) != fold(&expected.as_os_str().to_string_lossy()) {
            return None;
        }
    }
    Some(parts.map(|part| part.as_os_str().to_string_lossy().into_owned()).collect())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::dev::change::{ChangeKind, FileChange};

    fn layout() -> Layout {
        Layout {
            client: vec![ClientDirs {
                package: "notes".into(),
                routes: Some("routes".into()),
                public_routes: Some("public-routes".into()),
                help: Some("help".into()),
                components: vec!["settings/general".into()],
                exports: vec![],
            }],
            companions: vec![CompanionRoot {
                dir: "/w/companion/notes-client".into(),
                link: "/w/app/node_modules/@acme/notes-client".into(),
                npm: "@acme/notes-client".into(),
                package: "notes".into(),
                inside: false,
            }],
            app: "/w/app".into(),
            linked: vec![("/w/linked/notes".into(), "notes".into())],
            inside: vec![],
            server_read: ["/w/app/lib/rules.ts"].map(PathBuf::from).into(),
            style_read: ["/w/app/lib/part.css"].map(PathBuf::from).into(),
            scan_dirs: ["/w/app/app", "/w/app/lib", "/w/app/packages"].map(PathBuf::from).into(),
            backend_failed: false,
            fallback_targets: vec![],
        }
    }

    /// The classes of the names in `names` (a space between two names).
    fn classes(names: &str) -> Classes {
        let mut classes = Classes::default();
        for name in names.split_whitespace() {
            match name {
                "config" => classes.config = true,
                "routes" => classes.routes = true,
                "public" => classes.public = true,
                "server" => classes.server = true,
                "web" => classes.web = true,
                "style" => classes.style = true,
                other => panic!("no class {other}"),
            }
        }
        classes
    }

    /// The path `path` below `/w/app`, or `path` when it is absolute.
    fn path_of(path: &str) -> PathBuf {
        if path.starts_with('/') { PathBuf::from(path) } else { Path::new("/w/app").join(path) }
    }

    #[test]
    fn each_kind_of_path_has_its_classes() {
        use ChangeKind::{Create, Delete, Update};
        let rows: &[(&str, ChangeKind, &str)] = &[
            ("package.json", Update, "config server"),
            ("pnpm-lock.yaml", Update, "config"),
            ("tsconfig.json", Update, "config server"),
            (".env", Update, "config"),
            (".env.development.local", Update, "config"),
            ("lib/.env", Update, ""),
            ("app/new.tsx", Create, "routes web style"),
            ("app/new.tsx", Update, "web style"),
            ("app/old.ts", Delete, "routes web style"),
            ("app/style.css", Create, "web"),
            ("public/logo.png", Update, "public web"),
            ("public/.well-known/x", Update, "public web"),
            ("packages/notes/schema.ts", Update, "server web style"),
            // The manifest names the server entry and the peers: a change of it is a new base set for the backend.
            ("packages/notes/manifest.ts", Update, "server web style"),
            ("server/index.ts", Update, "server"),
            ("server/helpers/x.ts", Create, "server"),
            ("server/ferrobase-fields.ts", Update, "server"),
            ("server", Delete, "server"),
            ("packages/notes/server/index.ts", Update, "server"),
            ("packages/notes/server/helpers/x.ts", Create, "server"),
            ("packages/notes/server/ferrobase-fields.ts", Update, "server"),
            ("packages/notes/server", Delete, "server"),
            // The seed and its assets: a restart of the backend only. The web build never reads them (ruling 56).
            ("packages/notes/seed.ts", Create, "server"),
            ("packages/notes/seed.ts", Update, "server"),
            ("packages/notes/seed-assets/a.png", Update, "server"),
            // Only a directory `server/` of a package is server code: a `server.ts` is a file of the package.
            ("packages/notes/server.ts", Update, "web style"),
            ("packages/notes/migrations/0002_x.sql", Create, "server"),
            // The extra fields of `users` (`users.ts`, also a new one that no bundle read yet) and the app's migrations.
            ("users.ts", Create, "server web"),
            ("users.ts", Update, "server web"),
            ("users.ts", Delete, "server web"),
            ("migrations/0001_nickname.sql", Create, "server"),
            ("migrations/0001_nickname.sql", Update, "server"),
            ("lib/users.ts", Update, "web style"),
            ("/w/linked/notes/schema.ts", Update, "server web style"),
            // A package that is a link to a directory outside the app: its server code and its manifest are the app's.
            ("/w/linked/notes/server/index.ts", Update, "server"),
            ("/w/linked/notes/manifest.ts", Update, "server web style"),
            ("lib/rules.ts", Update, "server web style"),
            ("lib/part.css", Update, "web style"),
            ("lib/x.ts", Update, "web style"),
            ("README.md", Update, "web"),
            (".x.swp", Update, ""),
            ("lib/x.ts~", Update, ""),
            ("lib/4913", Update, ""),
            ("lib/.hidden.ts", Update, "web style"),
            (".git/HEAD", Update, ""),
            // The seed snapshots of `dev --seed` (plan 4d, ruling 15) are no code of the app.
            (".ferrobase/cache/seed/k/db", Create, ""),
            ("node_modules/a/index.js", Update, ""),
            ("/elsewhere/x.ts", Update, ""),
        ];
        let layout = layout();
        let wrong: Vec<String> = rows
            .iter()
            .filter_map(|(path, kind, names)| {
                let got = classify(&layout, &FileChange { path: path_of(path), kind: *kind });
                (got != classes(names)).then(|| format!("{path} {kind:?}: {got:?}, expected {names:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(classes("").is_empty() && !classes("web").is_empty());
        assert_eq!(classes("web").union(classes("style")), classes("web style"));
    }

    /// Ruling 16 (D1): the client files of a package have their classes: a route file that comes or goes, any change of
    /// a help file, and a settings component that comes or goes are Routes (a full build, then a reload).
    #[test]
    fn client_files_have_their_classes() {
        use ChangeKind::{Create, Delete, Update};
        let rows: &[(&str, ChangeKind, &str)] = &[
            ("packages/notes/routes/x.tsx", Create, "routes web style"),
            ("packages/notes/routes/x.tsx", Update, "web style"),
            ("packages/notes/routes/x.tsx", Delete, "routes web style"),
            // A public route file that comes or goes is a new route table, as one of `routes` is.
            ("packages/notes/public-routes/z.tsx", Create, "routes web style"),
            ("packages/notes/public-routes/z.tsx", Update, "web style"),
            ("packages/notes/public-routes/z.tsx", Delete, "routes web style"),
            ("packages/notes/help/a.md", Update, "routes web"),
            ("packages/notes/help/images/a.png", Create, "routes web"),
            ("packages/notes/settings/general.native.tsx", Create, "routes web style"),
            ("packages/notes/settings/general.native.tsx", Update, "web style"),
            ("packages/notes/settings/general.tsx", Delete, "routes web style"),
            ("packages/notes/settings/other.tsx", Create, "web style"),
            // A package with no client directories has the classes of any file of a package.
            ("packages/extra/routes/x.tsx", Create, "web style"),
            ("/w/linked/notes/routes/x.tsx", Create, "routes web style"),
            ("/w/linked/notes/help/a.md", Update, "routes web"),
            // The companion of a Rust package, a watched root: its files are shown as `node_modules/<npm>/…`.
            ("/w/companion/notes-client/routes/x.tsx", Create, "routes web style"),
            ("/w/companion/notes-client/routes/x.tsx", Update, "web style"),
            ("/w/companion/notes-client/help/a.md", Update, "routes web"),
            ("/w/companion/notes-client/settings/general.web.tsx", Create, "routes web style"),
            ("/w/companion/notes-client/settings/other.tsx", Create, "web style"),
            ("/w/companion/notes-client/node_modules/m/index.js", Update, ""),
        ];
        let wrong = wrong_rows(&layout(), rows);
        assert!(wrong.is_empty(), "{wrong:#?}");
        let layout = layout();
        assert_eq!(
            app_path(&layout, Path::new("/w/companion/notes-client/routes/x.tsx")).as_deref(),
            Some("node_modules/@acme/notes-client/routes/x.tsx")
        );
    }

    /// Spec 14.4.7: a file that comes or goes under a target of the `exports` of a package can change the file of an
    /// import by npm name, so it is a full build. A target with a source extension matches by the full path (with no
    /// platform part); one with none by the path with no extension, no platform part and no `/index`.
    #[test]
    fn a_new_export_target_is_a_full_build() {
        use ChangeKind::{Create, Delete, Update};
        let mut layout = layout();
        layout.client[0].exports = vec!["./ui/*".into(), "./forms/index".into(), "./lib/*.ts".into()];
        let rows: &[(&str, ChangeKind, &str)] = &[
            ("packages/notes/ui/x.tsx", Create, "routes web style"),
            ("packages/notes/ui/x.web.tsx", Create, "routes web style"),
            ("packages/notes/ui/card/index.tsx", Delete, "routes web style"),
            ("packages/notes/forms/index.ts", Delete, "routes web style"),
            ("packages/notes/lib/y.ts", Create, "routes web style"),
            ("packages/notes/lib/y.native.ts", Create, "routes web style"),
            // A platform file of the stem wins over the named file, with any source extension (ruling 3).
            ("packages/notes/lib/y.web.tsx", Create, "routes web style"),
            ("packages/notes/lib/y.ios.tsx", Delete, "routes web style"),
            // No platform file and another extension: no file of the target.
            ("packages/notes/lib/y.tsx", Create, "web style"),
            ("packages/notes/lib/y.css", Create, "web"),
            ("packages/notes/private/y.ts", Create, "web style"),
            ("packages/notes/ui/x.tsx", Update, "web style"),
            ("/w/linked/notes/ui/z.tsx", Create, "routes web style"),
        ];
        let wrong = wrong_rows(&layout, rows);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The classes of the Create of each `migrations` directory (a package's and the app's) in a new app, with the file
    /// `entry` in it when there is one.
    fn new_migrations_dirs(entry: Option<&str>) -> Vec<(&'static str, Classes)> {
        let root = ferrobase_testlog::private_tempdir();
        let layout = Layout { app: root.path().to_path_buf(), ..layout() };
        ["packages/notes/migrations", "migrations"]
            .map(|dir| {
                let path = root.path().join(dir);
                std::fs::create_dir_all(&path).unwrap();
                if let Some(entry) = entry {
                    std::fs::write(path.join(entry), "").unwrap();
                }
                (dir, classify(&layout, &FileChange { path, kind: ChangeKind::Create }))
            })
            .to_vec()
    }

    #[test]
    fn an_empty_new_migrations_dir_is_in_no_class() {
        for (dir, got) in new_migrations_dirs(None) {
            assert_eq!(got, classes(""), "{dir}");
        }
    }

    /// A directory that is moved in with its files: the watcher can name the directory alone.
    #[test]
    fn a_new_migrations_dir_with_a_file_is_server() {
        for (dir, got) in new_migrations_dirs(Some("0001_init.sql")) {
            assert!(got.server, "{dir}: {got:?}");
        }
    }

    /// The twins: a deleted `migrations` directory of a package and the one of the app.
    #[test]
    fn a_deleted_migrations_dir_is_server() {
        let layout = layout();
        for path in ["packages/notes/migrations", "migrations"] {
            assert!(classify(&layout, &FileChange { path: path_of(path), kind: ChangeKind::Delete }).server, "{path}");
        }
    }

    #[test]
    fn a_package_directory_that_is_added_or_removed_is_server() {
        let layout = layout();
        for (path, kind) in [
            ("packages/todo/schema.ts", ChangeKind::Create),
            ("packages/todo/schema.ts", ChangeKind::Delete),
            ("packages/todo/migrations", ChangeKind::Delete),
            ("packages/todo", ChangeKind::Create),
            ("packages/todo", ChangeKind::Delete),
        ] {
            assert!(classify(&layout, &FileChange { path: path_of(path), kind }).server, "{path} {kind:?}");
        }
    }

    /// The review of Task 17: `classify` is conservative. A missed build shows old code; an extra build only costs time.
    /// So a path goes to each class that it can change.
    #[test]
    fn a_path_goes_to_each_class_that_it_can_change() {
        use ChangeKind::{Create, Delete, Update};
        let layout = Layout {
            client: vec![],
            companions: vec![],
            app: "/w/app".into(),
            linked: vec![],
            inside: vec![("/w/app/shared/notes".into(), "notes".into())],
            server_read: ["/w/app/lib/.gen/rules.ts"].map(PathBuf::from).into(),
            style_read: ["/w/app/public/bg.png", "/w/app/.fonts/a.woff2"].map(PathBuf::from).into(),
            scan_dirs: ["/w/app/app", "/w/app/lib", "/w/app/packages", "/w/app/shared/notes"].map(PathBuf::from).into(),
            backend_failed: false,
            fallback_targets: vec![],
        };
        let rows: &[(&str, ChangeKind, &str)] = &[
            // Production's route walk reads dot directories and dot files under `app/` (`routes.rs`).
            ("app/.drafts/page.tsx", Create, "routes web style"),
            ("app/.page.tsx", Create, "routes web style"),
            // A file that a bundle or the stylesheet read has its class whatever its name.
            ("lib/.gen/rules.ts", Update, "server web style"),
            (".fonts/a.woff2", Update, "web style"),
            // A public file can be a `url()` target of the stylesheet, and web code can import it.
            ("public/bg.png", Update, "public web style"),
            ("public/logo.png", Update, "public web"),
            // A package that is a link to a place inside the app has the classes of a package.
            ("shared/notes/migrations/0002_x.sql", Create, "server web style"),
            ("shared/notes/schema.ts", Create, "server web style"),
            ("shared/notes/server.ts", Update, "web style"),
            // The files that resolve an import of server code.
            ("packages/notes/tsconfig.json", Update, "server web style"),
            ("packages/notes/package.json", Update, "server web style"),
            ("tsconfig.json", Update, "config server"),
            ("package.json", Update, "config server"),
            ("tsconfig.base.json", Update, "config server"),
            (".env.example", Update, "config"),
            // A directory under `app/` that goes can hold routes that nothing knew.
            ("app/sub", Delete, "routes web style"),
            // The directory cannot be read (this layout is on no disk): it can hold migrations, so it is server code.
            ("packages/notes/migrations", Create, "server"),
            // A file directly in `packages/` is no package.
            ("packages/README.md", Create, "web style"),
            // A hidden name with an extension can be a module that code imports; with none, it never is.
            ("lib/.hidden.ts", Update, "web style"),
            ("lib/.env", Update, ""),
            ("lib/.x.ts.swp", Update, ""),
        ];
        let wrong = wrong_rows(&layout, rows);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The rows whose classes are not the expected ones, as text.
    fn wrong_rows(layout: &Layout, rows: &[(&str, ChangeKind, &str)]) -> Vec<String> {
        rows.iter()
            .filter_map(|(path, kind, names)| {
                let got = classify(layout, &FileChange { path: path_of(path), kind: *kind });
                (got != classes(names)).then(|| format!("{path} {kind:?}: {got:?}, expected {names:?}"))
            })
            .collect()
    }

    /// The layout of the probes of the review of Task 18: a plain Tailwind entry in the app root scans the app root.
    fn layout_of_review_18() -> Layout {
        Layout {
            client: vec![],
            companions: vec![],
            app: "/w/app".into(),
            linked: vec![],
            inside: vec![("/w/app/shared/notes".into(), "notes".into())],
            server_read: ["/w/app/lib/.gen/rules.ts", "/w/app/package.json"].map(PathBuf::from).into(),
            style_read: ["/w/app/public/bg.png"].map(PathBuf::from).into(),
            scan_dirs: ["/w/app"].map(PathBuf::from).into(),
            backend_failed: false,
            fallback_targets: vec![],
        }
    }

    /// The probes q1 to q18 of the review of Task 18.
    #[test]
    fn the_cases_of_the_review_of_task_18_have_their_classes() {
        use ChangeKind::{Create, Delete, Update};
        let rows: &[(&str, ChangeKind, &str)] = &[
            ("package.json", Update, "config server"),
            (".expo/types/router.d.ts", Update, "web style"),
            ("lib/.cache/x.json", Create, "web style"),
            ("public/logo.png", Update, "public web style"),
            // Editor temporary files: an Emacs lock and an autosave, a JetBrains safe-write file.
            ("app/.#index.tsx", Create, ""),
            ("app/.#index.tsx", Delete, ""),
            ("app/#index.tsx#", Create, ""),
            ("app/index.tsx___jb_tmp___", Create, ""),
            ("tsconfig.tsbuildinfo", Update, "web style"),
            (".eslintcache", Update, ""),
            ("shared/notes/schema.ts", Update, "server web style"),
            ("shared/notes", Delete, "server web style"),
            (".history/app/index_20261210.tsx", Create, "web style"),
            // A directory that goes can have a dot in its name.
            ("app/v1.2", Delete, "routes web style"),
            // A directory under `packages/` with a name that is no package name makes the load of the app fail.
            ("packages/@x/schema.ts", Update, "server web style"),
            ("packages/Notes/schema.ts", Update, "server web style"),
            ("lib/.env.local", Update, "web style"),
            ("tsconfig.app.json", Update, "config server"),
            ("packages/notes/migrations/sub/x.sql", Create, "server"),
        ];
        let wrong = wrong_rows(&layout_of_review_18(), rows);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Each editor temporary name that the classes leave out (the review of Task 18 asked for these).
    #[test]
    fn the_temporary_files_of_editors_are_in_no_class() {
        let names = [
            "app/index.tsx~",
            "app/4913",
            "app/.index.tsx.swp",
            "app/.index.tsx.swo",
            "app/.index.tsx.swx",
            "app/.#index.tsx",
            "app/#index.tsx#",
            "app/index.tsx___jb_tmp___",
            "app/index.tsx___jb_old___",
            "app/.~index.tsx",
        ];
        for name in names {
            for kind in [ChangeKind::Create, ChangeKind::Update, ChangeKind::Delete] {
                let got = classify(&layout(), &FileChange { path: path_of(name), kind });
                assert!(got.is_empty(), "{name} {kind:?}: {got:?}");
            }
        }
    }

    /// `migrate generate` writes a temporary file and links it to the migration file: the watcher can deliver a batch
    /// for the temporary file before the link exists, which must not run the backend procedure (with the old migrations
    /// it says `pending` again). The twin: the migration file is `server`.
    #[test]
    fn the_temporary_file_of_migrate_generate_is_in_no_class() {
        for dir in ["packages/notes/migrations", "migrations"] {
            let name = format!("{dir}/{}", crate::migrate::temporary_name("0001_x.sql"));
            for kind in [ChangeKind::Create, ChangeKind::Update, ChangeKind::Delete] {
                let got = classify(&layout(), &FileChange { path: path_of(&name), kind });
                assert!(got.is_empty(), "{name} {kind:?}: {got:?}");
            }
            let written = FileChange { path: path_of(&format!("{dir}/0001_x.sql")), kind: ChangeKind::Create };
            assert_eq!(classify(&layout(), &written), classes("server"), "{dir}");
        }
    }

    /// Plan 1e-3, fact B9: a changed template is in `server_read` and restarts the backend; a new or a removed file under
    /// `mail/` does too, though it is not in `server_read`. None of them asks for a web build. The twin: a change of a
    /// file under another directory that the backend does not read is not `server`.
    #[test]
    fn a_new_or_removed_mail_file_is_server() {
        use ChangeKind::{Create, Delete, Update};
        let mut layout = layout();
        layout.server_read.insert("/w/app/mail/welcome.txt".into());
        let rows: &[(&str, ChangeKind, &str)] = &[
            ("mail/welcome.txt", Update, "server"),
            ("mail/new.txt", Create, "server"),
            ("mail/gone.html", Delete, "server"),
            ("mail/welcome.txt", Delete, "server"),
            ("docs/new.txt", Create, "web"),
            // The directory itself comes or goes (a rename of `mail/`): the watcher reports the directory only.
            ("mail", Create, "server"),
            ("mail", Delete, "server"),
            // The files that the loader skips are in no class: the dev backend does not watch them.
            ("mail/.welcome.txt.swp", Update, ""),
            ("mail/.welcome.txt.swp", Create, ""),
            ("mail/.DS_Store", Update, ""),
            ("mail/welcome.txt~", Update, ""),
        ];
        let wrong = wrong_rows(&layout, rows);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Review of Task 18: while the last load of the backend failed, a Create under `packages/` or beside a file that
    /// the bundles read is `server` (it can be the missing file of an import that a bare name or an alias names). A
    /// path that a missing relative import would have read is in `server_read`, so its Create is `server` always.
    #[test]
    fn a_create_while_the_backend_failed_is_server() {
        use ChangeKind::{Create, Update};
        let mut layout = layout_of_review_18();
        layout.server_read.insert("/w/app/packages/notes/missing.ts".into());
        let rows: &[(&str, ChangeKind, &str)] = &[
            ("packages/notes/missing.ts", Create, "server web style"),
            ("packages/notes/helpers/a.ts", Create, "web style"),
            ("lib/.gen/new.ts", Create, "web style"),
        ];
        let wrong = wrong_rows(&layout, rows);
        assert!(wrong.is_empty(), "{wrong:#?}");
        layout.backend_failed = true;
        let rows: &[(&str, ChangeKind, &str)] = &[
            ("packages/notes/missing.ts", Create, "server web style"),
            ("packages/notes/helpers/a.ts", Create, "server web style"),
            ("lib/.gen/new.ts", Create, "server web style"),
            // Not a Create, or not in a server path.
            ("packages/notes/helpers/a.ts", Update, "web style"),
            ("lib/new.ts", Create, "web style"),
        ];
        let wrong = wrong_rows(&layout, rows);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Task 10a of plan package-imports: a Create that can change the file of an import that the last server build
    /// resolved is `server`, also while that build passed. It is a file of the same path with another server extension
    /// (the resolver tries the extensions in order), or a file whose path with no extension is a directory that the build
    /// read a file of (a file comes before the `index` file of a directory). The same rule for the files of the app, of
    /// a package and of a peer that an import by npm name reaches: each is a path of `server_read`.
    #[test]
    fn a_create_that_can_change_a_server_resolution_is_server() {
        use ChangeKind::{Create, Update};
        let mut layout = layout();
        layout.server_read.extend(
            ["/w/app/packages/notes/lib/norm/index.ts", "/w/app/lib/data.json", "/w/linked/notes/shared/x/index.ts"].map(PathBuf::from),
        );
        let rows: &[(&str, ChangeKind, &str)] = &[
            ("packages/notes/lib/norm.ts", Create, "server web style"),
            ("packages/notes/lib/norm.mjs", Create, "server web style"),
            ("packages/notes/lib/norm/index.js", Create, "server web style"),
            ("lib/data.ts", Create, "server web style"),
            ("/w/linked/notes/shared/x.tsx", Create, "server web style"),
            // No server extension, a platform file (the server build has none), another stem, or no Create.
            ("packages/notes/lib/norm.md", Create, "web style"),
            ("packages/notes/lib/norm.css", Create, "web"),
            ("packages/notes/lib/norm.web.ts", Create, "web style"),
            ("packages/notes/lib/norm/other.ts", Create, "web style"),
            ("packages/notes/lib/other.ts", Create, "web style"),
            ("packages/notes/lib/norm.ts", Update, "web style"),
        ];
        let wrong = wrong_rows(&layout, rows);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// On macOS the file system compares names with no case: `App/new.tsx` is a file of `app/`.
    #[test]
    fn the_names_of_the_app_compare_as_the_file_system_does() {
        let got = classify(&layout(), &FileChange { path: path_of("App/new.tsx"), kind: ChangeKind::Create });
        let expected = if cfg!(target_os = "macos") { classes("routes web style") } else { classes("web") };
        assert_eq!(got, expected);
        let got = classify(&layout(), &FileChange { path: path_of("Packages/notes/Schema.ts"), kind: ChangeKind::Update });
        let expected = if cfg!(target_os = "macos") { classes("server web style") } else { classes("web") };
        assert_eq!(got, expected);
        let got = classify(&layout(), &FileChange { path: path_of("Users.ts"), kind: ChangeKind::Update });
        let expected = if cfg!(target_os = "macos") { classes("server web") } else { classes("web") };
        assert_eq!(got, expected);
        let got = classify(&layout(), &FileChange { path: path_of("Migrations/0001_x.sql"), kind: ChangeKind::Create });
        let expected = if cfg!(target_os = "macos") { classes("server") } else { classes("web") };
        assert_eq!(got, expected);
    }

    /// A file of a linked package or of a companion root can be a module under its real path or under its path through the
    /// link: a change event has the real path.
    #[test]
    fn a_module_path_is_the_id_that_the_engine_has() {
        let layout = layout().link_map();
        let real_route = PathBuf::from("/w/linked/notes/routes/x.tsx");
        let through_link = PathBuf::from("/w/app/packages/notes/routes/x.tsx");
        let by_link: BTreeSet<PathBuf> = [through_link.clone()].into();
        let by_real: BTreeSet<PathBuf> = [real_route.clone()].into();
        assert_eq!(layout.module_paths(&real_route, &by_link), std::slice::from_ref(&through_link));
        assert_eq!(layout.module_paths(&real_route, &by_real), std::slice::from_ref(&real_route));
        let both: BTreeSet<PathBuf> = [through_link.clone(), real_route.clone()].into();
        assert_eq!(layout.module_paths(&real_route, &both), [real_route.clone(), through_link], "both modules change");
        assert_eq!(layout.module_paths(&real_route, &BTreeSet::new()), [real_route], "no module: the path as it is");
        let companion = PathBuf::from("/w/companion/notes-client/routes/x.tsx");
        let linked_companion: BTreeSet<PathBuf> = [PathBuf::from("/w/app/node_modules/@acme/notes-client/routes/x.tsx")].into();
        assert_eq!(
            layout.module_paths(&companion, &linked_companion),
            [PathBuf::from("/w/app/node_modules/@acme/notes-client/routes/x.tsx")]
        );
        let elsewhere = PathBuf::from("/w/app/lib/a.ts");
        assert_eq!(layout.module_paths(&elsewhere, &by_link), [elsewhere]);
    }

    /// Plan nb-g40, Task 5 (R5): a file of a linked package or of a companion root has its real form and its form through
    /// the link; another file has its path only.
    #[test]
    fn forms_give_the_real_path_and_each_link_form() {
        let links = layout().link_map();
        let real = PathBuf::from("/w/linked/notes/lib/new.ts");
        assert_eq!(links.forms(&real), [real.clone(), PathBuf::from("/w/app/packages/notes/lib/new.ts")]);
        let companion = PathBuf::from("/w/companion/notes-client/lib/new.ts");
        assert_eq!(links.forms(&companion), [companion.clone(), PathBuf::from("/w/app/node_modules/@acme/notes-client/lib/new.ts")]);
        let elsewhere = PathBuf::from("/w/app/lib/a.ts");
        assert_eq!(links.forms(&elsewhere), std::slice::from_ref(&elsewhere));
    }

    #[test]
    fn app_path_names_a_linked_file_through_the_link() {
        let layout = layout();
        assert_eq!(app_path(&layout, Path::new("/w/linked/notes/lib/a.ts")).as_deref(), Some("packages/notes/lib/a.ts"));
        assert_eq!(app_path(&layout, Path::new("/w/app/lib/a.ts")).as_deref(), Some("lib/a.ts"));
        assert_eq!(app_path(&layout, Path::new("/w/elsewhere/a.ts")), None);
        assert_eq!(app_path(&layout, Path::new("/w/application/a.ts")), None);
    }
}
