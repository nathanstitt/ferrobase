//! One's file routes for the web build: which files under `app/` are routes, the pattern of each, and
//! the route table module that One's router reads at start.
//!
//! The scanner does not match URLs: One's router does that at run time from the keys of the table.
//! Its job is to give the router the keys that One's own Vite build gives it, to name each route
//! (chunk names, errors, the manifest), and to refuse early what One would refuse late. One 2.24.0's
//! rules, and what the scanner does with each:
//!
//! - Which files: One's web entry globs `/app/**/*.{ts,tsx}` with `{ exhaustive: true }` (also dot
//!   directories and `node_modules`), minus `**/*.native.*`, `**/*.ios.*` and `**/*.android.*`
//!   (`one/src/vite/plugins/virtualEntryPlugin.ts`, lines 138 and 225 to 229, and
//!   `one/src/router/glob-patterns.ts`). Each key is `/app/<file>`. The scanner walks the same files.
//!   Every such file is a route: `_helpers.ts` is the page `/_helpers` and `Component.test.tsx` the
//!   page `/Component.test`; One has no other rule for "not a route" files (only the app's
//!   `router.ignoredRouteFiles` option, which Ferrobase does not read). Put code that is not a route
//!   outside `app/`.
//! - Files the router ignores (`one/src/router/getRoutes.ts`, `getDirectoryTree`, lines 81 to 91):
//!   a root `+html` file, `.d.ts` files and `+api` files. One's glob keeps them as keys; the scanner
//!   leaves them out of the table, which gives the same route tree and keeps their code out of the
//!   web build. A `+api` file, or a file in a directory with the `+api` suffix, gives the warning
//!   "api routes are not supported; the file is ignored"; a root `+html` file gives a warning too.
//! - `_middleware` files (`getFileMeta`, line 541) run on One's server only: left out with a warning.
//! - Platform files (`getFileMeta`, lines 614 to 647): the second dot part of the name, if it is
//!   `android`, `ios`, `linux`, `macos`, `native` or `web`, is a platform. On web, `.web` wins over
//!   the plain file; the others are not routes. The key keeps the `.web` suffix and the router strips
//!   it from the route. The router needs the plain file beside a `.web` file (`getMostSpecific`,
//!   line 674, throws without it), so the table has both keys and a missing plain file is a build error.
//! - Render-mode suffixes `+spa`, `+ssg`, `+ssr` on files and directories (`matchers.ts`,
//!   `removeSupportedExtensions`, `matchFileRenderMode`, `matchDirectoryRenderMode`): the key keeps
//!   them and the route does not have them. In an SPA build they do not change what the client loads,
//!   so the scanner keeps such files as routes with the suffix removed from the pattern.
//! - `_layout` (any file whose name starts with `_layout`) is the layout of its directory; `+not-found`
//!   is the not-found route of its directory. Another file that starts with `+` is an error in One
//!   (`getFileMeta`, line 576), and so is a file named as a group, `(name).tsx` (line 565).
//! - Groups `(name)` and the array form `(a,b)` are not in the URL (`matchers.ts`, `matchGroupName`,
//!   `stripGroupSegmentsFromPath`); `index` as the last part is the directory's own route; `[name]` is a
//!   dynamic segment and `[...name]` a catch-all (`matchDynamicName`). Slot (`@name`) and intercept
//!   (`(.)name`) segments are kept as written in the pattern; One resolves them at run time.
//! - One route of One's router is the path under `app/` with its groups, without the extension and
//!   the render-mode suffixes (`getFileMeta`, `removeSupportedExtensions`). Two files for one route
//!   with one platform specificity (`x.ts` and `x.tsx`, `about.tsx` and `about+ssg.tsx`, `_layout.tsx`
//!   and `_layout+ssg.tsx`) are an error in One's development mode and "the first one wins" in
//!   production (`getDirectoryTree`, lines 236 to 298). The scanner refuses them always
//!   (`BuildError::RouteConflict`), as One's development mode does.
//! - A page beside a directory of the same name that has an index page (`notes.tsx` and
//!   `notes/index.tsx`) or a layout (`notes.tsx` and `notes/_layout.tsx`) builds with One, but One's
//!   router throws on every page at run time ("Found conflicting screens with the same pattern",
//!   `one/src/fork/getStateFromPath.ts`, line 345; "A navigator cannot contain multiple 'Screen'
//!   components with the same name"; both seen in a browser). The scanner refuses them
//!   (`BuildError::RouteConflict`). `notes.tsx` beside `notes/other.tsx` is two URLs and is accepted.
//! - Different routes for the same URLs are accepted, as One accepts them, and each file has its own
//!   chunk: one name in two groups (`(a)/x.tsx` and `(b)/x.tsx`), a `+not-found` in a group beside the
//!   root one, two dynamic names in one place (`[id].tsx` and `[slug].tsx`). Their keys are in the
//!   table in the order of One's glob (Vite sorts the files), so One's router decides which one a URL
//!   opens; with One 2.24.0 a URL opens the first file of the pair in that order, and
//!   `e2e/routes.spec.ts` pins that. The other file is never opened by a URL, so each pair gives a
//!   warning that names both. `Route::route` tells such routes apart.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use crate::client_packages::ClientPackage;
use crate::env::ClientTarget;
use crate::error::{BuildError, io};
use crate::packages_module::FILE_PREFIX;
use crate::sources::{check_package_file, in_package_source};

/// What a route file is to One's router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum RouteKind {
    /// A `_layout` file: it wraps the routes of its directory and the directories below.
    Layout,
    /// A page.
    Page,
    /// A `+not-found` file: the page for a URL that no other route of its directory matches.
    NotFound,
}

/// One route file of the web build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// The URL pattern, with `/` first: `/`, `/notes/[id]`, `/files/[...rest]`, `/+not-found`.
    /// Groups, `index`, the extension and the render-mode and platform suffixes are not in it.
    /// A layout's pattern is its directory and keeps its groups: `/`, `/notes`, `/(tabs)`.
    pub pattern: String,
    /// One's name of the route, unique in the app: the path under `app/` with its groups, without
    /// the extension and the render-mode and platform suffixes, with `/` first: `/(a)/x`,
    /// `/notes/index`, `/notes/[id]`, `/notes/_layout`. Several routes may share a `pattern`
    /// (`/(a)/x` and `/(b)/x` are both `/x`); this key tells them apart, for the manifest too.
    pub route: String,
    /// The file that the client loads, as the route table imports it: relative to the app directory with `/`
    /// (`app/notes/[id].tsx`, `packages/notes/routes/index.tsx`, `node_modules/<npm>/routes/index.tsx`), or the
    /// `ferrobase:packages/file/<package>/<path>` name of a route file of a package outside the app (an operator
    /// package, ruling 49 of plan 4e), which holds no path of the machine.
    pub file: PathBuf,
    /// One's key of the route in the table, without the first `/`: `app/notes/[id].tsx` (spec 14.1). For a route of
    /// the shell it equals `file`; for a route of a package it is `app/<package>/<path under its routes directory>`, or
    /// with `ferrobase.packageRoutes` `app/<dir>/<package>/…` and, for a public route, `app/<publicDir>/<package>/…`.
    pub key: String,
    /// Page, layout or not-found.
    pub kind: RouteKind,
    /// The layouts that wrap this route, outermost first, relative to the app directory.
    pub layouts: Vec<PathBuf>,
    /// For a file with a platform suffix (`.web` on the web; `.native`, `.ios` or `.android` in a native
    /// build), the file without the suffix beside it. One's router needs its key too, but the client
    /// never loads it.
    pub fallback: Option<PathBuf>,
    /// The key of `fallback` (the plain file beside a platform file), when there is one.
    pub fallback_key: Option<String>,
}

/// The routes of an app and the files that the scan left out with a warning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteScan {
    /// The routes, sorted by pattern (bytes), then kind, then file.
    pub routes: Vec<Route>,
    /// One line for each file under `app/` that the web build ignores, sorted: `<file>: <why>`.
    pub warnings: Vec<String>,
    /// The directory (a link path) of each package whose directory is not below the app (an operator package, ruling 49
    /// of plan 4e): the files of its routes are `ferrobase:packages/file/<package>/<path>`, never an absolute path.
    pub(crate) outside: BTreeMap<String, PathBuf>,
    /// Where the routes of the packages mount (`ferrobase.packageRoutes`), read once by the scan: the route keys, the
    /// mounts of `ferrobase:packages` and the entry's check of each route file all follow this one read.
    pub(crate) mounts: PackageMounts,
}

impl RouteScan {
    /// The source file of the route file `file` of the table (see [`Route::file`]): `<app>/<file>`, or for a file of a
    /// package outside the app (`ferrobase:packages/file/<package>/<path>`), `<package directory>/<path>`. It is the
    /// module id that the entry's import of the file resolves to.
    #[must_use]
    pub fn source_of(&self, app: &Path, file: &Path) -> PathBuf {
        route_source(app, &self.outside, file)
    }
}

/// The source of the route file `file` of a table whose packages outside the app are `outside` (see
/// [`RouteScan::source_of`]).
pub(crate) fn route_source(app: &Path, outside: &BTreeMap<String, PathBuf>, file: &Path) -> PathBuf {
    outside_source(outside, file).unwrap_or_else(|| app.join(file))
}

/// The source of a route file `ferrobase:packages/file/<package>/<path>` of a package of `outside`; `None` for any other
/// file.
fn outside_source(outside: &BTreeMap<String, PathBuf>, file: &Path) -> Option<PathBuf> {
    let (name, path) = file.to_str()?.strip_prefix(FILE_PREFIX)?.split_once('/')?;
    Some(outside.get(name)?.join(path))
}

/// The text of the import of the route file `file` in the route table: `./<file>` (relative to the app), or the
/// `ferrobase:packages/file/…` id of a file of a package outside the app as it is.
pub(crate) fn route_import(file: &str) -> String {
    if file.starts_with(FILE_PREFIX) { file.to_string() } else { format!("./{file}") }
}

/// The route file that the entry's import `specifier` names: the text after `./`, or a `ferrobase:packages/file/…` id as
/// it is (see [`route_import`]).
pub(crate) fn entry_route_file(specifier: &str) -> Option<&str> {
    specifier.strip_prefix("./").or_else(|| specifier.starts_with(FILE_PREFIX).then_some(specifier))
}

/// One's platform names (`getRoutes.ts`, `validPlatforms`).
const PLATFORMS: &[&str] = &["android", "ios", "linux", "macos", "native", "web"];
/// One's render-mode suffixes.
const RENDER_MODES: &[&str] = &["api", "spa", "ssg", "ssr"];

/// A file name without `+<mode>` and the extension: One's `removeSupportedExtensions` for `.ts`/`.tsx`.
fn without_extension(name: &str) -> &str {
    let stem = name.strip_suffix(".tsx").or_else(|| name.strip_suffix(".ts")).unwrap_or(name);
    render_mode(stem).map_or(stem, |(rest, _)| rest)
}

/// `name+mode` → `(name, mode)` for One's render modes.
fn render_mode(name: &str) -> Option<(&str, &str)> {
    let (rest, mode) = name.rsplit_once('+')?;
    RENDER_MODES.contains(&mode).then_some((rest, mode))
}

/// The render mode of a file: its own suffix (`x+ssg.tsx`, `x+spa.web.tsx`), else the last directory with one.
fn file_render_mode<'a>(dirs: &[&'a str], name: &'a str) -> Option<&'a str> {
    let stem = name.strip_suffix(".tsx").or_else(|| name.strip_suffix(".ts")).unwrap_or(name);
    let own = stem.split_once('.').map_or(stem, |(before, _)| before);
    render_mode(own).map(|(_, mode)| mode).or_else(|| dirs.iter().rev().find_map(|d| render_mode(d).map(|(_, mode)| mode)))
}

fn is_group(segment: &str) -> bool {
    segment.len() > 2 && segment.starts_with('(') && segment.ends_with(')')
}

/// The route params that React Navigation reads as its own: a nested navigator's `screen` and `params`, and
/// `initial`, `state`, `path` and `pop` (`@react-navigation/core` `getActionFromState.js` and
/// `getStateFromRouteParams.js`; One's `findRouteNode.mjs`). A dynamic segment with one of these names loses its
/// value: a link to `/settings/notes/[screen]` opens `/settings/notes/undefined`.
const RESERVED_PARAMS: [&str; 6] = ["screen", "params", "initial", "state", "path", "pop"];

/// The reserved param name of a dynamic segment (`[x]`, `[...x]`, `[[...x]]`), if it has one.
fn reserved_param(segment: &str) -> Option<&'static str> {
    let inner = segment.strip_prefix("[[").and_then(|s| s.strip_suffix("]]"));
    let inner = inner.or_else(|| segment.strip_prefix('[').and_then(|s| s.strip_suffix(']')))?;
    let name = inner.strip_prefix("...").unwrap_or(inner);
    RESERVED_PARAMS.into_iter().find(|reserved| *reserved == name)
}

/// A route file as One's `getFileMeta` sees it.
struct Candidate {
    /// One's key of the route in the table, without the first `/`: `app/notes/[id].tsx`.
    key: String,
    /// The source file, relative to the app, with `/`.
    file: String,
    /// The route of One's directory tree: the path under `app/` without the extension, the
    /// render-mode suffixes and the platform suffix (`notes/[id]`, `(tabs)/_layout`).
    route: String,
    /// One's specificity (`getFileMeta`): 0 for a file with no platform suffix; on the web 1 for `.web`;
    /// on native 1 for `.native` and 2 for the platform's own suffix (`.ios`, `.android`).
    specificity: usize,
    kind: RouteKind,
}

/// A route file as `(key, source file)`.
type Source = (String, String);

/// The specificity of a platform suffix for `target`, or `None` when the file is not a route of it.
fn specificity(target: ClientTarget, platform: &str) -> Option<usize> {
    match target {
        ClientTarget::Web => (platform == "web").then_some(1),
        ClientTarget::Native(own) if platform == own.as_str() => Some(2),
        ClientTarget::Native(_) => (platform == "native").then_some(1),
    }
}

fn relative(app: &Path, file: &Path) -> String {
    file.strip_prefix(app).unwrap_or(file).to_string_lossy().replace('\\', "/")
}

/// Reads one route file: `key` is its path in One's table (`app/<path>`) and `file` its source, relative to the app. It
/// is `Ok(None)` for a file that is not a route of `target`, with a warning when the build ignores what One's server
/// would use.
fn candidate(target: ClientTarget, key: String, file: String, warnings: &mut Vec<String>) -> Result<Option<Candidate>, BuildError> {
    let under_app = key.strip_prefix("app/").unwrap_or(&key);
    let parts: Vec<&str> = under_app.split('/').collect();
    let Some((name, dirs)) = parts.split_last() else {
        return Err(BuildError::InvalidRouteFile { file, reason: "a route file has no name".into() });
    };
    if name.ends_with(".d.ts") {
        return Ok(None);
    }
    if under_app == "+html.tsx" || under_app == "+html.ts" {
        warnings.push(format!("{file}: a custom HTML file is not supported; the file is ignored"));
        return Ok(None);
    }
    let mode = file_render_mode(dirs, name);
    if mode == Some("api") {
        warnings.push(format!("{file}: api routes are not supported; the file is ignored"));
        return Ok(None);
    }
    let bare = without_extension(name);
    if bare.starts_with("_middleware") {
        warnings.push(format!("{file}: middleware is not supported; the file is ignored"));
        return Ok(None);
    }
    // The last dot part: a catch-all segment has dots of its own (`[...slug].web`).
    let platform = bare.rsplit_once('.').map(|(_, p)| p).filter(|p| PLATFORMS.contains(p));
    let specificity = match platform {
        None => 0,
        Some(p) => match specificity(target, p) {
            Some(s) => s,
            None => return Ok(None),
        },
    };
    if is_group(bare) {
        return Err(BuildError::InvalidRouteFile { file, reason: "a route file cannot be named as a (group)".into() });
    }
    if name.starts_with('+') && bare != "+not-found" {
        return Err(BuildError::InvalidRouteFile {
            file,
            reason: "a route file name cannot start with '+' (only +not-found, +html and +api files may)".into(),
        });
    }
    let stem = platform.map_or(bare, |p| bare.strip_suffix(&format!(".{p}")).unwrap_or(bare));
    // A render mode before the platform suffix is still on the stem (`[id]+spa.web` → `[id]+spa`): the route
    // and the reserved-name check use the name without it, as for `[id].web+spa`.
    let stem = render_mode(stem).map_or(stem, |(rest, _)| rest);
    let mut route: Vec<&str> = dirs.iter().map(|d| render_mode(d).map_or(*d, |(rest, _)| rest)).collect();
    if let Some(name) = route.iter().chain([&stem]).find_map(|segment| reserved_param(segment)) {
        return Err(BuildError::InvalidRouteFile {
            file,
            reason: format!(
                "the dynamic segment uses the param name `{name}`, which React Navigation reserves ({}); rename the segment",
                RESERVED_PARAMS.join(", ")
            ),
        });
    }
    let kind = if stem.starts_with("_layout") {
        RouteKind::Layout
    } else if stem == "+not-found" {
        RouteKind::NotFound
    } else {
        RouteKind::Page
    };
    // Every `_layout*` file of a directory is its layout, so two of them are one route.
    route.push(if kind == RouteKind::Layout { "_layout" } else { stem });
    let route = route.join("/");
    Ok(Some(Candidate { key, file, route, specificity, kind }))
}

/// The URL pattern of a page or not-found route: groups and a last `index` left out.
fn page_pattern(route: &str) -> String {
    let mut segments: Vec<&str> = route.split('/').filter(|s| !is_group(s)).collect();
    if segments.last() == Some(&"index") {
        segments.pop();
    }
    format!("/{}", segments.join("/"))
}

/// The directory of a layout route, `""` for the root.
fn layout_dir(route: &str) -> &str {
    route.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// A pattern with each dynamic name left out: `/notes/[id]` and `/notes/[slug]` give the same shape.
fn shape(pattern: &str) -> String {
    pattern
        .split('/')
        .map(|s| match s.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            Some(name) if name.starts_with("...") => "[...]",
            Some(_) => "[]",
            None => s,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn refused_link(label: &str) -> BuildError {
    BuildError::InvalidRouteFile {
        file: label.to_string(),
        reason:
            "a route cannot be a link; a link could lead out of the app's route directory, so a route file or directory must be a real one"
                .into(),
    }
}

/// Whether a file or directory name is hidden or is `node_modules`: such an entry of a package is no route (ruling 31).
fn is_hidden_or_modules(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules"
}

/// The `.ts` and `.tsx` files below `root`, as paths relative to `root` with `/`, sorted. `label` is the name of
/// `root` in a message (relative to the app). The route tree is real files: a link (to a file, to a directory, to an
/// ancestor) could put any file of the machine into the bundle as app code, or make the walk run for ever, so no link to
/// a directory or to a script is followed. With `skipped`, a hidden entry and each `node_modules` is left out and
/// gets one line there; without it each entry is a candidate (the shell's `app/`, where One takes every file).
fn walk_route_files(root: &Path, label: &str, mut skipped: Option<&mut Vec<String>>) -> Result<Vec<String>, BuildError> {
    let mut files = Vec::new();
    let mut walk = walkdir::WalkDir::new(root).follow_links(false).min_depth(1).into_iter();
    while let Some(entry) = walk.next() {
        let entry = entry.map_err(|e| {
            // The label, not the canonical path: a companion in a store has a path of the machine.
            let path = match e.path().map(|p| relative(root, p)) {
                Some(rel) if !rel.is_empty() && Path::new(&rel).is_relative() => format!("{label}/{rel}"),
                _ => label.to_string(),
            };
            io("read", path)(e.into())
        })?;
        let name = entry.file_name().to_string_lossy();
        let rel = relative(root, entry.path());
        let is_script = name.ends_with(".ts") || name.ends_with(".tsx");
        if let Some(skipped) = skipped.as_deref_mut()
            && is_hidden_or_modules(&name)
        {
            let is_dir = entry.file_type().is_dir();
            if is_dir {
                walk.skip_current_dir();
            }
            skipped.push(format!(
                "{label}/{rel}: route_file_ignored: a hidden file or directory and a node_modules directory are no routes; it is ignored"
            ));
            continue;
        }
        // A link that could be a route (a `.ts` or `.tsx` name, or a directory that the walk would enter) is refused. Any
        // other link is no route; the read rule judges it if code imports it.
        if entry.path_is_symlink() {
            if entry.path().is_dir() || is_script {
                return Err(refused_link(&format!("{label}/{rel}")));
            }
            continue;
        }
        if entry.file_type().is_file() && is_script {
            files.push(rel);
        }
    }
    files.sort();
    Ok(files)
}

/// The files under `<app>/app` that One's web glob takes, as paths relative to the app, sorted.
fn route_glob(app: &Path) -> Result<Vec<String>, BuildError> {
    let root = app.join("app");
    if std::fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(refused_link("app"));
    }
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    Ok(walk_route_files(&root, "app", None)?.into_iter().map(|file| format!("app/{file}")).collect())
}

/// Where the route files of the packages must be: the check that the entry of a build makes for each file that its
/// route table imports (rulings 31 and 32).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RouteMounts {
    /// The mount of each route file of a package, by its file as the table imports it: relative to the app, or the
    /// `ferrobase:packages/file/…` name of a file of a package outside the app.
    files: BTreeMap<String, Mount>,
    /// The directory of each package outside the app, as [`RouteScan`] has it.
    outside: BTreeMap<String, PathBuf>,
}

/// The package of a mounted route file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    package: String,
    /// The canonical directory of the package.
    package_dir: PathBuf,
    /// The canonical route directory of the mount: the package's `routes` or its `publicRoutes` (ruling 8 of plan
    /// package-mounts).
    routes_dir: PathBuf,
    /// Which route directory `routes_dir` is, for the text of a refusal.
    kind: DirKind,
}

/// Why the entry's import of a route file is refused.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EntryRefusal {
    /// The file is server code: the build reports `server_code_imported`.
    Server,
    /// The file is not where a route file of its kind must be: the text is the reason of the build's `file_refused` error (it follows "the file `<route file>`").
    Outside(String),
}

/// The identity of a real file: its device and inode on unix, so a file by two names (a link, a hard link, or one
/// directory by two names on a file system that folds case) is one file whatever `realpath` gives (Minor 1 of the review
/// of Task 2 of plan package-mounts). Other targets compare the canonical path.
#[cfg(unix)]
type FileIdentity = (u64, u64);
#[cfg(not(unix))]
type FileIdentity = PathBuf;

#[cfg(unix)]
fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    path.canonicalize()
}

impl RouteMounts {
    /// The mounts of the package route files in `routes`.
    ///
    /// # Errors
    ///
    /// `BuildError::Io` when the directory of a package with routes cannot be made canonical; `BuildError::InvalidRouteFile`
    /// for a file that is in two mounts as one real file (device and inode on unix); `BuildError::RoutePublicDirMissing` for public routes with no
    /// `publicDir` in `mounts`.
    pub(crate) fn of(app: &Path, routes: &[Route], packages: &[ClientPackage], mounts: &PackageMounts) -> Result<Self, BuildError> {
        let mut files = BTreeMap::new();
        let mut outside = BTreeMap::new();
        // One `Mount` for each route directory of a package (ruling 8 of plan package-mounts): a file is checked against
        // the directory of its own mount, so a public route cannot be a file of `routes`, nor the reverse.
        for PackageDir { package, dir: routes_dir, key_prefix, kind, .. } in package_dirs(packages, mounts)? {
            let package_label = package_label(app, package);
            let routes_label = format!("{package_label}/{}", routes_dir.trim_end_matches('/'));
            let label = format!("{routes_label}/");
            if label.starts_with(FILE_PREFIX) {
                outside.insert(package.name.clone(), package.dir.clone());
            }
            let key_prefix = format!("{key_prefix}/");
            let mounted: Vec<String> = routes
                .iter()
                .filter(|route| route.key.starts_with(&key_prefix))
                .flat_map(|route| std::iter::once(&route.file).chain(&route.fallback))
                .map(|file| slash(file))
                .filter(|file| file.starts_with(&label))
                .collect();
            if mounted.is_empty() {
                continue;
            }
            // The labels, not the paths of the machine (Global Constraints: no absolute path in an error).
            let package_dir = package.dir.canonicalize().map_err(io("read", package_label.as_str()))?;
            let routes_dir = package.dir.join(routes_dir).canonicalize().map_err(io("read", routes_label.as_str()))?;
            for file in mounted {
                files.insert(
                    file,
                    Mount { package: package.name.clone(), package_dir: package_dir.clone(), routes_dir: routes_dir.clone(), kind },
                );
            }
        }
        // Fail closed (M2 of the review of Task 1 of plan package-mounts): a file that is in two mounts as one real file (a
        // directory that is a link to the other, a hard link, or one directory by two names on a file system that folds
        // case) would be checked against only one of them. A file that cannot be read now is refused by `check` at its
        // import.
        let mut real: BTreeMap<FileIdentity, &str> = BTreeMap::new();
        for file in files.keys() {
            let Ok(identity) = file_identity(&route_source(app, &outside, Path::new(file))) else { continue };
            if let Some(first) = real.insert(identity, file) {
                return Err(BuildError::InvalidRouteFile {
                    file: file.clone(),
                    reason: format!(
                        "is the file {first} too: a route file is in one route directory of its package (routes or publicRoutes), or a page could open at two mounts"
                    ),
                });
            }
        }
        Ok(Self { files, outside })
    }

    /// The module id of the route file `file` (as the route table writes it: relative to the app, or the
    /// `ferrobase:packages/file/…` name of a file of a package outside the app) for the entry's import. The guard of
    /// server code speaks first, before any rule of place (ruling 32). A file of a package must be a file of its routes
    /// directory that `check_package_file` takes (not hidden, no `node_modules` below the package); a
    /// `ferrobase:packages/file/…` name that the table does not mount is refused; any other file must be inside
    /// `<app>/app` with no `node_modules` below it. `is_server` judges an id.
    ///
    /// # Errors
    ///
    /// [`EntryRefusal`].
    pub(crate) fn check(&self, app: &Path, file: &str, is_server: impl Fn(&str) -> bool) -> Result<String, EntryRefusal> {
        let target = route_source(app, &self.outside, Path::new(file));
        let id = target.display().to_string();
        if is_server(&id) {
            return Err(EntryRefusal::Server);
        }
        // `directory` names the route directory of the package: `the routes directory of package notes`, or `the
        // public routes directory of …` for a file of a `publicRoutes` mount (M6 of the final review of plan
        // package-mounts).
        let outside = |directory: &str, why: Option<String>| {
            let place = format!("is not a file inside the route directory app/ or {directory}");
            EntryRefusal::Outside(why.map_or(place.clone(), |why| format!("{place}: {why}")))
        };
        let Some(mount) = self.files.get(file) else {
            if file.starts_with(FILE_PREFIX) {
                return Err(outside("the routes directory of a package", Some("the name names no route file of the table".to_string())));
            }
            // A route file of the shell: a real file inside `<app>/app`, not under `node_modules`.
            let root = app.join("app").canonicalize();
            let inside = target.canonicalize().ok().zip(root.ok()).is_some_and(|(found, root)| {
                found.strip_prefix(&root).is_ok_and(|rest| !rest.components().any(|c| c.as_os_str() == "node_modules"))
            });
            return if inside {
                Ok(id)
            } else {
                Err(outside("the routes directory of a package (a route cannot be a link to another place)", None))
            };
        };
        let package = format!("the {} directory of package {}", mount.kind.text(), mount.package);
        let canonical = check_package_file(app, &mount.package_dir, &target).map_err(|refusal| outside(&package, Some(refusal.reason)))?;
        if !in_package_source(&mount.routes_dir, &canonical) {
            return Err(outside(&package, None));
        }
        Ok(id)
    }
}

/// What a route directory of a package holds: its `routes` (pages under the shell's `dir`) or its `publicRoutes` (pages
/// under the shell's `publicDir`, with no session layout).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirKind {
    Routes,
    Public,
}

impl DirKind {
    /// The name of the kind in a message.
    fn text(self) -> &'static str {
        match self {
            DirKind::Routes => "routes",
            DirKind::Public => "public routes",
        }
    }
}

/// One route directory of a package and where it mounts (rulings 5 and 8 of plan package-mounts): each is its own mount,
/// with its own key prefix and its own directory.
struct PackageDir<'a> {
    package: &'a ClientPackage,
    /// The directory, relative to the package (`client.routes` or `client.publicRoutes`).
    dir: &'a str,
    kind: DirKind,
    /// The key prefix of its files in the route table, with no last `/`: `app/a/(app)/notes`.
    key_prefix: String,
    /// Its URL path: `/a/notes`.
    mount: String,
}

/// The route directories of `packages`, in package order, the routes before the public routes of a package.
///
/// # Errors
///
/// [`BuildError::RoutePublicDirMissing`] for a package with `publicRoutes` in an app with no `publicDir` (ruling 3): a
/// public page must not get the session layouts by accident.
fn package_dirs<'a>(packages: &'a [ClientPackage], mounts: &PackageMounts) -> Result<Vec<PackageDir<'a>>, BuildError> {
    let mut dirs = Vec::new();
    for package in packages {
        let name = package.name.as_str();
        if let Some(dir) = &package.routes {
            dirs.push(PackageDir { package, dir, kind: DirKind::Routes, key_prefix: mounts.key_prefix(name), mount: mounts.mount(name) });
        }
        if let Some(dir) = &package.public_routes {
            let (Some(key_prefix), Some(mount)) = (mounts.public_key_prefix(name), mounts.public_mount(name)) else {
                return Err(BuildError::RoutePublicDirMissing { package: package.name.clone() });
            };
            dirs.push(PackageDir { package, dir, kind: DirKind::Public, key_prefix, mount });
        }
    }
    Ok(dirs)
}

/// The routes directory of a package, relative to the app through the package's link path: `packages/notes/routes`
/// (see [`crate::client_packages::dir_under_app`]). The companion of a Rust package may be in a `node_modules` above the
/// app, where Node's lookup finds it: `../node_modules/<npm>/routes` (see [`crate::client_packages::dir_label`]).
fn routes_label(app: &Path, package: &ClientPackage, routes: &str) -> String {
    format!("{}/{}", package_label(app, package), routes.trim_end_matches('/'))
}

/// The directory of a package, relative to the app through its link path, or the `ferrobase:packages/file/<name>`
/// name of a package outside the app (see [`routes_label`]).
fn package_label(app: &Path, package: &ClientPackage) -> String {
    match crate::client_packages::dir_under_app(app, &package.dir) {
        Some(under) => under.to_string_lossy().replace('\\', "/"),
        None if package.companion.is_some() => crate::client_packages::dir_label(app, &package.dir),
        // A package outside the app (an operator package, ruling 49 of plan 4e): the table imports its files by their
        // `ferrobase:packages/file/…` id, which holds no path of this machine.
        None => format!("{FILE_PREFIX}{}", package.name),
    }
}

/// The route files of one route directory `routes` of a package, as `(key, source file)`: the key is `<key_prefix>/<path
/// under the directory>` (`app/a/(app)/notes/x.tsx`, ruling 5 of plan package-mounts), the source is relative to the app
/// through the package's link path (ruling 38). The walk starts at the canonical form of the directory, so a package that
/// is a link (or a companion in a store) is read, and a link inside it is refused (fact C1).
fn package_route_files(
    app: &Path,
    package: &ClientPackage,
    routes: &str,
    key_prefix: &str,
    warnings: &mut Vec<String>,
) -> Result<Vec<(String, String)>, BuildError> {
    let label = routes_label(app, package, routes);
    let root = match package.dir.join(routes).canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io("read", label.as_str())(error)),
    };
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    // The package directory may be a link (ruling 38), but `routes` may not lead out of it: a link at `routes`, or at a
    // part of it, would put files of another place into the bundle under this package's label (ruling 5).
    let inside = package.dir.canonicalize().is_ok_and(|dir| root.starts_with(dir));
    if !inside {
        return Err(refused_link(&label));
    }
    Ok(walk_route_files(&root, &label, Some(warnings))?
        .into_iter()
        .map(|rel| (format!("{key_prefix}/{rel}"), format!("{label}/{rel}")))
        .collect())
}

/// The first names of the paths that the core (or dev) answers before any route: a package of these names cannot mount
/// routes (ruling 58). The names are the ones of `CORE_PATH_PREFIXES` in the `ferrobase` crate that a route of the app can
/// meet, and `index`, the home of the shell.
pub const RESERVED_MOUNTS: &[&str] = &["index", "status", "message", "hot", "symbolicate"];

/// The first segment of each path of `CORE_PATH_PREFIXES` in the `ferrobase` crate (a test there checks that the two
/// lists agree): a `dir` or `publicDir` of `ferrobase.packageRoutes` cannot start with one, or the core would hide the
/// pages of every package (ruling 4 of plan package-mounts).
pub const CORE_PATH_FIRST_SEGMENTS: &[&str] = &[
    "api",
    "ws",
    "ota",
    ".well-known",
    "__ferrobase",
    "assets",
    "index.html",
    "manifest.json",
    "status",
    "message",
    "hot",
    "symbolicate",
    "_one",
];

/// Where the routes of the packages mount: `ferrobase.packageRoutes` of the app's `package.json`, checked (ruling 4 of
/// plan package-mounts). Each directory is a route directory of the shell, below `app/`; no `dir` is the mount
/// `/<package>`, no `publicDir` is no mount for public routes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageMounts {
    /// The shell route directory of the routes of each package (`a/(app)`).
    pub dir: Option<String>,
    /// The shell route directory of the public routes of each package (`p`).
    pub public_dir: Option<String>,
}

/// The field of the app key, and of each of its two keys.
const MOUNTS_FIELD: &str = "ferrobase.packageRoutes";
const DIR_FIELD: &str = "ferrobase.packageRoutes.dir";
const PUBLIC_DIR_FIELD: &str = "ferrobase.packageRoutes.publicDir";
/// The most parts of a mount directory, and the most characters of a name in a part (a group has 2 more).
const MAX_MOUNT_PARTS: usize = 8;
const MAX_MOUNT_NAME_CHARS: usize = 32;

/// The URL path of the route directory `dir`: `/<segment>` for each part that is not a group; `""` for none.
fn url_of(dir: &str) -> String {
    dir.split('/').filter(|part| !is_group(part)).map(|part| format!("/{part}")).collect()
}

impl PackageMounts {
    /// `/<dir path>/<package>` (groups removed), or `/<package>` with no `dir`.
    #[must_use]
    pub fn mount(&self, package: &str) -> String {
        format!("{}/{package}", self.dir.as_deref().map_or_else(String::new, url_of))
    }

    /// `Some("/<publicDir path>/<package>")`, or `None` with no `publicDir`.
    #[must_use]
    pub fn public_mount(&self, package: &str) -> Option<String> {
        self.public_dir.as_deref().map(|dir| format!("{}/{package}", url_of(dir)))
    }

    /// The key prefix of the routes of `package` in the route table: `app/<dir>/<package>`, or `app/<package>` with no
    /// `dir` (ruling 5 of plan package-mounts).
    pub(crate) fn key_prefix(&self, package: &str) -> String {
        match self.dir.as_deref() {
            Some(dir) => format!("app/{dir}/{package}"),
            None => format!("app/{package}"),
        }
    }

    /// The key prefix of the public routes of `package`: `app/<publicDir>/<package>`, or `None` with no `publicDir`.
    pub(crate) fn public_key_prefix(&self, package: &str) -> Option<String> {
        self.public_dir.as_deref().map(|dir| format!("app/{dir}/{package}"))
    }

    /// The URL path (groups removed) of each directory that has one, with its field: the paths that the load compares
    /// with the declared paths of the Rust packages. A `dir` of groups only has none: its mounts are `/<package>`.
    #[must_use]
    pub fn url_paths(&self) -> Vec<(&'static str, String)> {
        [(DIR_FIELD, &self.dir), (PUBLIC_DIR_FIELD, &self.public_dir)]
            .into_iter()
            .filter_map(|(field, dir)| Some((field, url_of(dir.as_deref()?))).filter(|(_, path)| !path.is_empty()))
            .collect()
    }
}

/// At most 40 characters of `text`, escaped: the form in which an error repeats a value of the app.
fn shown(text: &str) -> String {
    text.chars().take(40).flat_map(char::escape_debug).collect()
}

fn mount_error(field: &str, reason: String) -> BuildError {
    BuildError::AppPackageRoutes { field: field.to_string(), reason }
}

/// A name of a part of a mount directory: 1 to 32 bytes of `a-z`, `0-9` and `-`.
fn is_mount_name(text: &str) -> bool {
    (1..=MAX_MOUNT_NAME_CHARS).contains(&text.len()) && text.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// The URL segments of the mount directory `dir` of `field` (groups removed), after the rules of ruling 4: 1 to 8 parts,
/// each a name or a group `(<name>)`, and a first segment that is no path of the core.
fn mount_segments<'a>(field: &str, dir: &'a str) -> Result<Vec<&'a str>, BuildError> {
    let parts: Vec<&str> = dir.split('/').collect();
    if parts.len() > MAX_MOUNT_PARTS {
        return Err(mount_error(field, format!("{field} has {} parts; a route directory has 1 to {MAX_MOUNT_PARTS}", parts.len())));
    }
    let mut segments = Vec::new();
    for part in parts {
        let group = part.strip_prefix('(').and_then(|rest| rest.strip_suffix(')'));
        if !group.map_or_else(|| is_mount_name(part), is_mount_name) {
            let reason = format!(
                "{field} has the part \"{}\"; a part is a name of a-z, 0-9 and - (1 to {MAX_MOUNT_NAME_CHARS} characters) or a group (<name>)",
                shown(part)
            );
            return Err(mount_error(field, reason));
        }
        if group.is_none() {
            segments.push(part);
        }
    }
    if let Some(first) = segments.first()
        && (RESERVED_MOUNTS.contains(first) || CORE_PATH_FIRST_SEGMENTS.contains(first))
    {
        return Err(mount_error(field, format!("{field} starts at /{first}, a path of the core; take another directory")));
    }
    Ok(segments)
}

/// Reads and checks `ferrobase.packageRoutes` of `<app>/package.json` (ruling 4 of plan package-mounts). No file, no
/// key or `null` is no mount directory.
///
/// # Errors
///
/// [`BuildError::AppPackageRoutes`]; [`BuildError::Io`] for a file that cannot be read, and
/// [`BuildError::AppPackageJson`] for one that is not JSON.
pub fn package_mounts(app: &Path) -> Result<PackageMounts, BuildError> {
    let text = match std::fs::read_to_string(app.join("package.json")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(PackageMounts::default()),
        Err(error) => return Err(io("read", "package.json")(error)),
    };
    let json: serde_json::Value =
        ferrobase_json::from_str(&text).map_err(|error| BuildError::AppPackageJson { reason: error.to_string() })?;
    package_mounts_of(&json)
}

/// Checks `ferrobase.packageRoutes` of the parsed `package.json` of the app `json`, as [`package_mounts`] does: for a
/// caller that has read the file already, so that one load reads it once.
///
/// # Errors
///
/// [`BuildError::AppPackageRoutes`].
pub fn package_mounts_of(json: &serde_json::Value) -> Result<PackageMounts, BuildError> {
    // A `ferrobase` that is not an object names no mount here; the other readers of the app's options refuse it.
    let Ok(Some(value)) = ferrobase_config::app_key(json, ferrobase_config::AppKey::PackageRoutes) else {
        return Ok(PackageMounts::default());
    };
    if value.is_null() {
        return Ok(PackageMounts::default());
    }
    let Some(keys) = value.as_object() else {
        let reason =
            format!("{MOUNTS_FIELD} must be an object of shell route directories ({{\"dir\": \"a/(app)\", \"publicDir\": \"p\"}})");
        return Err(mount_error(MOUNTS_FIELD, reason));
    };
    if let Some(unknown) = keys.keys().find(|key| !matches!(key.as_str(), "dir" | "publicDir")) {
        let reason = format!("{MOUNTS_FIELD} has the key \"{}\"; its keys are dir and publicDir", shown(unknown));
        return Err(mount_error(MOUNTS_FIELD, reason));
    }
    let text_of = |key: &str, field: &str| match keys.get(key) {
        None => Ok(None),
        Some(serde_json::Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(mount_error(field, format!("{field} must be a text: a route directory of the shell"))),
    };
    let mounts = PackageMounts { dir: text_of("dir", DIR_FIELD)?, public_dir: text_of("publicDir", PUBLIC_DIR_FIELD)? };
    let dir = mounts.dir.as_deref().map(|dir| mount_segments(DIR_FIELD, dir)).transpose()?;
    let Some(public) = mounts.public_dir.as_deref().map(|dir| mount_segments(PUBLIC_DIR_FIELD, dir)).transpose()? else {
        return Ok(mounts);
    };
    if public.is_empty() {
        let reason = format!("{PUBLIC_DIR_FIELD} has only groups; the public pages need a path of their own (\"p\")");
        return Err(mount_error(PUBLIC_DIR_FIELD, reason));
    }
    // A `dir` of groups only mounts each package at `/<package>`, as no `dir` does: there is no path to compare.
    if let Some(dir) = dir.filter(|dir| !dir.is_empty())
        && (dir.starts_with(&public) || public.starts_with(&dir))
    {
        let reason = format!(
            "{PUBLIC_DIR_FIELD} is at /{}, and {DIR_FIELD} at /{}: the two paths must differ, and neither may be below the other",
            public.join("/"),
            dir.join("/")
        );
        return Err(mount_error(PUBLIC_DIR_FIELD, reason));
    }
    Ok(mounts)
}

/// The targets whose route files count for ruling 6: a file that is a route of one of them is at its mount.
const MOUNT_TARGETS: [ClientTarget; 3] =
    [ClientTarget::Web, ClientTarget::Native(crate::native::Platform::Ios), ClientTarget::Native(crate::native::Platform::Android)];

/// The segments of a URL path: `/a/notes` → `["a", "notes"]`.
fn url_segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|segment| !segment.is_empty()).collect()
}

/// Whether one of two URL paths is the other or below it, by whole segments.
fn mounts_overlap(a: &[&str], b: &[&str]) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// The mounts of the route directories `dirs` (each with its label) against the files of the shell and against each other
/// (rulings 6 and 58 of plan 4e, ruling 5 of plan package-mounts): the first conflict, by key order. The check compares
/// URL paths, groups left out: a shell route at the mount path or below it is a conflict.
fn check_mounts(shell: &[Candidate], dirs: &[(PackageDir, String)]) -> Result<(), BuildError> {
    for (dir, label) in dirs {
        let first = url_segments(&dir.mount).first().copied().unwrap_or_default();
        if RESERVED_MOUNTS.contains(&first) {
            let (name, kind) = (&dir.package.name, dir.kind.text());
            return Err(BuildError::RouteConflictPackage {
                package: name.clone(),
                file: label.clone(),
                reason: format!(
                    "is the {kind} directory of the package {name}, but /{first} is a path of the core; rename the package or remove its {kind}"
                ),
            });
        }
    }
    // A mount of routes over a mount of public routes (M1 of the review of Task 1): with no `dir` a package `p` mounts at
    // `/p`, which holds the public pages `/p/<package>` of every package.
    for (routes, label) in dirs.iter().filter(|(dir, _)| dir.kind == DirKind::Routes) {
        let at = url_segments(&routes.mount);
        if let Some((public, _)) =
            dirs.iter().find(|(dir, _)| dir.kind == DirKind::Public && mounts_overlap(&at, &url_segments(&dir.mount)))
        {
            return Err(BuildError::RouteConflictPackage {
                package: routes.package.name.clone(),
                file: label.clone(),
                reason: format!(
                    "is the routes directory of the package {}, at {}, and the public routes of the package {} are at {}: one mount cannot hold another; rename the package or take another publicDir",
                    routes.package.name, routes.mount, public.package.name, public.mount
                ),
            });
        }
    }
    let mut shell: Vec<&Candidate> = shell.iter().collect();
    shell.sort_by(|a, b| a.key.cmp(&b.key));
    for found in shell {
        let path: Vec<&str> = found.route.split('/').filter(|segment| !is_group(segment)).collect();
        if let Some((dir, _)) = dirs.iter().find(|(dir, _)| path.starts_with(&url_segments(&dir.mount))) {
            let (name, kind) = (&dir.package.name, dir.kind.text());
            return Err(BuildError::RouteConflictPackage {
                package: name.clone(),
                file: found.file.clone(),
                reason: format!("is a route of the shell at {}, where the package {name} mounts its {kind}; move the file", dir.mount),
            });
        }
    }
    Ok(())
}

/// Finds the routes of the app in `app` by One's file-route rules (see the module documentation).
/// The result does not depend on the order of the directory listing.
///
/// # Errors
///
/// `app/` that cannot be read (`BuildError::Io`); a file that One refuses
/// (`BuildError::InvalidRouteFile`); two files for one route of One's router
/// (`BuildError::RouteConflict`); a `.web` file without its plain sibling
/// (`BuildError::MissingPlatformFallback`).
pub fn scan_routes(app: &Path) -> Result<RouteScan, BuildError> {
    scan_routes_for(app, ClientTarget::Web)
}

/// The platform suffix of a file of `target` with `specificity` (1 or 2).
fn suffix(target: ClientTarget, specificity: usize) -> &'static str {
    match (target, specificity) {
        (ClientTarget::Web, _) => "web",
        (ClientTarget::Native(own), 2) => own.as_str(),
        (ClientTarget::Native(_), _) => "native",
    }
}

/// [`scan_routes`] for a client target. On the web, a `.web` file wins over the plain file and the
/// other platform files are no routes. On native (One's `getFileMeta` with the platform), the
/// platform's own file (`.ios`, `.android`) wins over a `.native` file, which wins over the plain
/// file; `.web` files and the other platforms' files are no routes. A route whose chosen file has a
/// platform suffix keeps the plain file as its `fallback`: One's router needs its key.
///
/// # Errors
///
/// As [`scan_routes`].
pub(crate) fn scan_routes_for(app: &Path, target: ClientTarget) -> Result<RouteScan, BuildError> {
    scan_routes_with(app, target, &[])
}

/// The routes of the shell's `app/` and of each package of `packages` that has `routes` or `publicRoutes`, for `target`
/// (ruling 5 of plan 4e), at the mounts of `ferrobase.packageRoutes` (rulings 3 and 5 of plan package-mounts).
pub(crate) fn scan_routes_with(app: &Path, target: ClientTarget, packages: &[ClientPackage]) -> Result<RouteScan, BuildError> {
    let mut warnings = Vec::new();
    let mut shell = Vec::new();
    let mut every_target = Vec::new();
    for file in route_glob(app)? {
        if let Some(found) = candidate(target, file.clone(), file.clone(), &mut warnings)? {
            shell.push(found);
        }
        // Ruling 6 is about the key, which exists on each target: `app/notes.ios.tsx` is at the mount of `notes` on
        // the web too. Errors and warnings of a file are the ones of `target` above.
        for other in MOUNT_TARGETS {
            if let Ok(Some(found)) = candidate(other, file.clone(), file.clone(), &mut Vec::new()) {
                every_target.push(found);
            }
        }
    }
    // The one read of `ferrobase.packageRoutes` in this build (C1 of plan package-mounts). With no package that mounts
    // routes there is nothing to place, so an app with no packages does not read its `package.json` here.
    let app_mounts = if packages.iter().any(|package| package.routes.is_some() || package.public_routes.is_some()) {
        package_mounts(app)?
    } else {
        PackageMounts::default()
    };
    let dirs: Vec<(PackageDir, String)> = package_dirs(packages, &app_mounts)?
        .into_iter()
        .map(|dir| {
            let label = routes_label(app, dir.package, dir.dir);
            (dir, label)
        })
        .collect();
    check_mounts(&every_target, &dirs)?;
    let outside: BTreeMap<String, PathBuf> = dirs
        .iter()
        .filter(|(_, label)| label.starts_with(FILE_PREFIX))
        .map(|(dir, _)| (dir.package.name.clone(), dir.package.dir.clone()))
        .collect();
    let mut found_all = shell;
    for (dir, _) in &dirs {
        for (key, file) in package_route_files(app, dir.package, dir.dir, &dir.key_prefix, &mut warnings)? {
            if let Some(found) = candidate(target, key, file, &mut warnings)? {
                found_all.push(found);
            }
        }
    }
    // By One's route and kind: the key and file of each specificity (plain, then `.web` or `.native`, then the
    // platform's own).
    let mut by_route: BTreeMap<(String, RouteKind), [Option<Source>; 3]> = BTreeMap::new();
    for found in found_all {
        let slot = by_route.entry((found.route.clone(), found.kind)).or_default();
        if let Some((_, first)) = slot[found.specificity].replace((found.key, found.file.clone())) {
            let pattern =
                if found.kind == RouteKind::Layout { format!("/{}", layout_dir(&found.route)) } else { page_pattern(&found.route) };
            return Err(BuildError::RouteConflict { pattern, first, second: found.file });
        }
    }
    warnings.sort();

    let mut layouts: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut chosen = Vec::new();
    for ((route, kind), [plain, specific, own]) in by_route {
        let most_specific = match (own, specific) {
            (Some(found), _) => Some((found, 2)),
            (None, Some(found)) => Some((found, 1)),
            (None, None) => None,
        };
        let ((key, file), fallback) = match (plain, most_specific) {
            (Some(plain), None) => (plain, None),
            (Some(plain), Some((found, _))) => (found, Some(plain)),
            (None, Some(((_, file), specificity))) => {
                let (dir, name) = file.rsplit_once('/').unwrap_or(("", &file));
                let fallback = format!("{dir}/{}", name.replacen(&format!(".{}.", suffix(target, specificity)), ".", 1));
                return Err(BuildError::MissingPlatformFallback { file, fallback });
            }
            // A slot is made when it gets a file, so this one does not happen.
            (None, None) => continue,
        };
        if kind == RouteKind::Layout {
            layouts.insert(layout_dir(&route).to_string(), PathBuf::from(&file));
        }
        chosen.push((route, kind, key, file, fallback));
    }

    let mut routes = Vec::new();
    for (route, kind, key, file, fallback) in chosen {
        let (pattern, dir) = match kind {
            RouteKind::Layout => (format!("/{}", layout_dir(&route)), layout_dir(&route)),
            _ => (page_pattern(&route), layout_dir(&route)),
        };
        // The layouts of the directories that hold the file, outermost first; a layout is not its own.
        let mut wrapping = Vec::new();
        let mut prefix = String::new();
        let mut ancestors = vec![String::new()];
        for segment in dir.split('/').filter(|s| !s.is_empty()) {
            prefix = if prefix.is_empty() { segment.to_string() } else { format!("{prefix}/{segment}") };
            ancestors.push(prefix.clone());
        }
        if kind == RouteKind::Layout {
            ancestors.pop();
        }
        for ancestor in &ancestors {
            if let Some(layout) = layouts.get(ancestor) {
                wrapping.push(layout.clone());
            }
        }
        let route = format!("/{route}");
        let (fallback_key, fallback_file) = match fallback {
            Some((key, file)) => (Some(key), Some(file)),
            None => (None, None),
        };
        routes.push(Route {
            pattern,
            route,
            key,
            file: PathBuf::from(file),
            kind,
            layouts: wrapping,
            fallback_key,
            fallback: fallback_file.map(PathBuf::from),
        });
    }
    routes.sort_by(|a, b| (a.pattern.as_bytes(), a.kind, &a.file).cmp(&(b.pattern.as_bytes(), b.kind, &b.file)));
    check_screens(&routes)?;
    warnings.extend(shared_url_warnings(&routes));
    Ok(RouteScan { routes, warnings, outside, mounts: app_mounts })
}

/// The name of a route's screen in its navigator, as One gives it: a page's route key without a
/// last `/index`, a layout's directory. Groups stay: `(a)/x` and `(b)/x` are two screens.
fn screen(route: &Route) -> &str {
    let key = route.route.as_str();
    let key = if route.kind == RouteKind::Layout { key.strip_suffix("_layout").unwrap_or(key) } else { key };
    let key = key.strip_suffix("index").filter(|k| k.ends_with('/')).unwrap_or(key);
    if key.len() > 1 { key.strip_suffix('/').unwrap_or(key) } else { key }
}

/// Files that One's router refuses at run time, on every page (checked in a browser with One
/// 2.24.0): a page beside a directory with an index page, `notes.tsx` and `notes/index.tsx` ("Found
/// conflicting screens with the same pattern", `one/src/fork/getStateFromPath.ts`, line 345), and a
/// page beside a directory with a layout, `notes.tsx` and `notes/_layout.tsx` ("A navigator cannot
/// contain multiple 'Screen' components with the same name", React Navigation).
fn check_screens(routes: &[Route]) -> Result<(), BuildError> {
    let mut pages: BTreeMap<&str, &Route> = BTreeMap::new();
    for route in routes.iter().filter(|r| r.kind != RouteKind::Layout) {
        if let Some(first) = pages.insert(screen(route), route) {
            return Err(conflict(first, route));
        }
    }
    for layout in routes.iter().filter(|r| r.kind == RouteKind::Layout) {
        // The index page of the layout's own directory is its child, not a second screen.
        if let Some(page) = pages.get(screen(layout)).filter(|p| !p.route.ends_with("/index")) {
            return Err(conflict(layout, page));
        }
    }
    Ok(())
}

fn conflict(first: &Route, second: &Route) -> BuildError {
    let pattern = if second.kind == RouteKind::Layout { first.pattern.clone() } else { second.pattern.clone() };
    BuildError::RouteConflict { pattern, first: first.file.display().to_string(), second: second.file.display().to_string() }
}

/// A warning for each two pages (or not-found routes) that match the same URLs: the same pattern
/// in two groups (`(a)/x` and `(b)/x`), or patterns that differ only in the names of their dynamic
/// segments (`/notes/[id]` and `/notes/[slug]`). One accepts both, and a URL always opens the same
/// one of them (`e2e/routes.spec.ts` pins which).
fn shared_url_warnings(routes: &[Route]) -> Vec<String> {
    let mut by_shape: BTreeMap<(RouteKind, String), Vec<&Route>> = BTreeMap::new();
    for route in routes.iter().filter(|r| r.kind != RouteKind::Layout) {
        by_shape.entry((route.kind, shape(&route.pattern))).or_default().push(route);
    }
    let mut warnings = Vec::new();
    for mut group in by_shape.into_values() {
        group.sort_by(|a, b| a.file.cmp(&b.file));
        let Some((first, rest)) = group.split_first() else { continue };
        for other in rest {
            warnings.push(format!(
                "{} and {}: both match the URLs of {}; a URL opens only one of them",
                first.file.display(),
                other.file.display(),
                first.pattern
            ));
        }
    }
    warnings
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

fn slash(file: &Path) -> String {
    file.to_string_lossy().replace('\\', "/")
}

/// The source files of One's route table: each route file and each platform file's plain sibling, relative to the
/// app, sorted. It is the list of the lazy routes of dev.
pub(crate) fn route_table_files(routes: &[Route]) -> Vec<String> {
    let mut files: Vec<String> = routes.iter().flat_map(|r| std::iter::once(&r.file).chain(&r.fallback)).map(|f| slash(f)).collect();
    files.sort();
    files
}

/// The entries of One's route table, sorted by key: `(key, Some(file))` for a route file and `(fallback key, None)` for
/// a plain file that One's router needs a key for (the client never loads it). A key has no first `/`.
pub(crate) fn route_table_entries(routes: &[Route]) -> Vec<(String, Option<String>)> {
    table_rows(routes).into_iter().map(|(key, file, is_fallback)| (key, (!is_fallback).then_some(file))).collect()
}

/// `(key, file, is a fallback)` for each key of the table, sorted by key: the one place that knows which keys a route
/// gives. A fallback's file is the plain file beside the platform file.
fn table_rows(routes: &[Route]) -> Vec<(String, String, bool)> {
    let mut rows = Vec::new();
    for route in routes {
        rows.push((route.key.clone(), slash(&route.file), false));
        if let (Some(key), Some(file)) = (&route.fallback_key, &route.fallback) {
            rows.push((key.clone(), slash(file), true));
        }
    }
    rows.sort();
    rows
}

/// Ports One's `virtual:one-entry` for a web SPA: the route table and the `createApp` call. The
/// table has the form of One's lazy `import.meta.glob`: a key `/app/<file>` and a function that
/// returns `import("./app/<file>")` for each route file, so that each route is its own chunk. The
/// import paths are relative to the app directory (the web build resolves them there). Every path
/// enters the code as a JSON string literal. The same routes give the same text.
#[must_use]
pub fn route_table_module(routes: &[Route]) -> String {
    // The web build loads the plain file of a `.web` route too, as it always did: its key maps to its own file.
    let table: String = table_rows(routes)
        .iter()
        .map(|(key, file, _)| format!("  {}: () => import({}),\n", json_string(&format!("/{key}")), json_string(&route_import(file))))
        .collect();
    format!(
        "import {{ createApp, registerPreloadedRoute as _registerPreloadedRoute }} from 'one'\n\
         export function registerPreloadedRoute(key, module) {{ return _registerPreloadedRoute(key, module) }}\n\
         if (typeof window !== 'undefined') {{ window.__oneRegisterPreloadedRoute = registerPreloadedRoute }}\n\
         export default createApp({{ routes: {{\n{table}}}, routerRoot: \"app\", flags: {{}} }})\n"
    )
}

/// The part of a chunk name for a route: its pattern in file-name characters, segments joined by
/// `-`. `/` → `index`, `/notes/[id]` → `notes-id`, `/files/[...rest]` → `files-rest`, a layout of
/// `/notes` → `notes-layout`, of `/(tabs)` → `tabs-layout`, `/+not-found` → `not-found`. Two routes
/// may get the same name; their chunks then differ by the hash.
pub(crate) fn chunk_name(route: &Route) -> String {
    let mut segments: Vec<String> = route
        .pattern
        .split('/')
        .map(|s| s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect::<String>())
        .map(|s| s.trim_matches('-').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if route.kind == RouteKind::Layout {
        segments.push("layout".into());
    }
    if segments.is_empty() { "index".into() } else { segments.join("-") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(pattern: &str, kind: RouteKind) -> Route {
        Route {
            pattern: pattern.into(),
            route: String::new(),
            key: String::new(),
            file: PathBuf::new(),
            kind,
            layouts: Vec::new(),
            fallback: None,
            fallback_key: None,
        }
    }

    #[test]
    fn chunk_names_are_the_pattern_in_file_name_characters() {
        for (pattern, kind, name) in [
            ("/", RouteKind::Page, "index"),
            ("/notes/[id]", RouteKind::Page, "notes-id"),
            ("/files/[...rest]", RouteKind::Page, "files-rest"),
            ("/", RouteKind::Layout, "layout"),
            ("/notes", RouteKind::Layout, "notes-layout"),
            ("/(tabs)", RouteKind::Layout, "tabs-layout"),
            ("/+not-found", RouteKind::NotFound, "not-found"),
            ("/notes/+not-found", RouteKind::NotFound, "notes-not-found"),
            ("/it's \"here\"/page", RouteKind::Page, "itshere-page"),
            ("/über", RouteKind::Page, "ber"),
        ] {
            assert_eq!(chunk_name(&route(pattern, kind)), name, "{pattern}");
        }
    }

    fn app_with(files: &[&str]) -> tempfile::TempDir {
        let dir = ferrobase_testlog::private_tempdir();
        for file in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "export default function P() { return null }\n").unwrap();
        }
        dir
    }

    /// `(file, fallback)` of each route, by its One route.
    fn chosen(scan: &RouteScan) -> Vec<(String, String, Option<String>)> {
        scan.routes
            .iter()
            .map(|r| (r.route.clone(), r.file.display().to_string(), r.fallback.as_ref().map(|f| f.display().to_string())))
            .collect()
    }

    #[test]
    fn a_native_scan_takes_the_platforms_own_file_then_native_then_plain() {
        use crate::native::Platform;
        let app = app_with(&[
            "app/a.tsx",
            "app/a.web.tsx",
            "app/a.native.tsx",
            "app/b.tsx",
            "app/b.native.tsx",
            "app/b.ios.tsx",
            "app/c.tsx",
            "app/c.android.tsx",
            "app/hello+api.ts",
        ]);
        let plain = |s: &str| Some(format!("app/{s}.tsx"));
        let ios = scan_routes_for(app.path(), ClientTarget::Native(Platform::Ios)).unwrap();
        assert_eq!(
            chosen(&ios),
            [
                ("/a".into(), "app/a.native.tsx".into(), plain("a")),
                ("/b".into(), "app/b.ios.tsx".into(), plain("b")),
                ("/c".into(), "app/c.tsx".into(), None),
            ]
        );
        assert!(ios.warnings.iter().any(|w| w.starts_with("app/hello+api.ts")));
        let android = scan_routes_for(app.path(), ClientTarget::Native(Platform::Android)).unwrap();
        assert_eq!(
            chosen(&android),
            [
                ("/a".into(), "app/a.native.tsx".into(), plain("a")),
                ("/b".into(), "app/b.native.tsx".into(), plain("b")),
                ("/c".into(), "app/c.android.tsx".into(), plain("c")),
            ]
        );
        // The web scan is as it was: `.web` wins, the native files are no routes.
        assert_eq!(
            chosen(&scan_routes(app.path()).unwrap()),
            [
                ("/a".into(), "app/a.web.tsx".into(), plain("a")),
                ("/b".into(), "app/b.tsx".into(), None),
                ("/c".into(), "app/c.tsx".into(), None),
            ]
        );
    }

    #[test]
    fn a_native_file_without_its_plain_file_is_refused() {
        use crate::native::Platform;
        let app = app_with(&["app/only.ios.tsx", "app/x.web.tsx"]);
        let error = scan_routes_for(app.path(), ClientTarget::Native(Platform::Ios)).unwrap_err();
        assert!(
            matches!(&error, BuildError::MissingPlatformFallback { file, fallback } if file == "app/only.ios.tsx" && fallback == "app/only.tsx"),
            "{error:?}"
        );
        // The `.web` file is no native route, so it needs no plain file there.
        let app = app_with(&["app/x.web.tsx"]);
        assert!(scan_routes_for(app.path(), ClientTarget::Native(Platform::Android)).unwrap().routes.is_empty());
    }

    /// A package at `<app>/packages/<name>` with no client part but the given routes directory.
    fn package(app: &Path, name: &str, routes: Option<&str>) -> ClientPackage {
        ClientPackage {
            name: name.into(),
            version: "1.0.0".into(),
            dir: app.join("packages").join(name),
            companion: None,
            companion_missing: None,
            routes: routes.map(Into::into),
            public_routes: None,
            nav: None,
            settings: Vec::new(),
            help: None,
            native_modules: Vec::new(),
            schema: None,
            required_peers: Vec::new(),
            optional_peers: Vec::new(),
            absent_optional_peers: Vec::new(),
            slot_types: BTreeMap::new(),
            slots: Vec::new(),
            help_tokens: BTreeMap::new(),
            config_bools: Vec::new(),
        }
    }

    fn files_of(scan: &RouteScan) -> Vec<(&str, &str)> {
        scan.routes.iter().map(|r| (r.key.as_str(), r.file.to_str().unwrap_or_default())).collect()
    }

    /// A dynamic segment whose param name React Navigation reserves is refused, in the shell and in a package, as a
    /// file name and as a directory name, in each form (`[x]`, `[...x]`, `[[...x]]`). A near name is a route.
    #[test]
    fn a_dynamic_segment_with_a_reserved_param_name_is_refused() {
        for name in ["screen", "params", "initial", "state", "path", "pop"] {
            for form in [format!("[{name}]"), format!("[...{name}]"), format!("[[...{name}]]")] {
                for (file, packages) in [
                    (format!("app/{form}.tsx"), false),
                    (format!("app/a/{form}/index.tsx"), false),
                    (format!("app/a/{form}+ssg/index.tsx"), false),
                    // A render mode and a platform suffix, in both orders.
                    (format!("app/{form}+spa.web.tsx"), false),
                    (format!("app/{form}.web+spa.tsx"), false),
                    (format!("packages/notes/routes/{form}+ssr.web.tsx"), true),
                    (format!("packages/notes/routes/{form}.tsx"), true),
                    (format!("packages/notes/routes/{form}/edit.tsx"), true),
                ] {
                    let app = app_with(&["app/index.tsx", &file]);
                    let mounted = if packages { vec![package(app.path(), "notes", Some("routes"))] } else { Vec::new() };
                    let error = scan_routes_with(app.path(), ClientTarget::Web, &mounted).unwrap_err();
                    let BuildError::InvalidRouteFile { file: refused, reason } = &error else { panic!("{file}: {error:?}") };
                    assert_eq!(refused, &file);
                    assert!(reason.contains(&format!("`{name}`")) && reason.contains("React Navigation"), "{file}: {reason}");
                }
            }
        }
        let app = app_with(&[
            "app/index.tsx",
            "app/[screenId].tsx",
            "app/[paths]/x.tsx",
            "app/[initials]+spa.web.tsx",
            "app/[initials]+spa.tsx",
            "packages/notes/routes/[stateful].tsx",
        ]);
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap();
        // `[initials]+spa.web.tsx` and its plain file are one route; the web build takes the `.web` file.
        assert_eq!(scan.routes.len(), 5, "{:?}", files_of(&scan));
        assert!(files_of(&scan).iter().any(|(_, file)| *file == "app/[initials]+spa.web.tsx"), "{:?}", files_of(&scan));
    }

    /// R1.
    #[test]
    fn r1_a_package_mounts_its_routes() {
        let app = app_with(&[
            "app/_layout.tsx",
            "app/index.tsx",
            "packages/notes/routes/_layout.tsx",
            "packages/notes/routes/index.tsx",
            "packages/notes/routes/[id].tsx",
            "packages/notes/routes/(tabs)/list.tsx",
            "packages/notes/routes/+not-found.tsx",
        ]);
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap();
        let mut mounted: Vec<_> = files_of(&scan).into_iter().filter(|(key, _)| key.starts_with("app/notes/")).collect();
        mounted.sort_unstable();
        assert_eq!(
            mounted,
            [
                ("app/notes/(tabs)/list.tsx", "packages/notes/routes/(tabs)/list.tsx"),
                ("app/notes/+not-found.tsx", "packages/notes/routes/+not-found.tsx"),
                ("app/notes/[id].tsx", "packages/notes/routes/[id].tsx"),
                ("app/notes/_layout.tsx", "packages/notes/routes/_layout.tsx"),
                ("app/notes/index.tsx", "packages/notes/routes/index.tsx"),
            ]
        );
        let mut patterns: Vec<&str> = scan.routes.iter().filter(|r| r.kind != RouteKind::Layout).map(|r| r.pattern.as_str()).collect();
        patterns.sort_unstable();
        assert_eq!(patterns, ["/", "/notes", "/notes/+not-found", "/notes/[id]", "/notes/list"]);
        let id = scan.routes.iter().find(|r| r.pattern == "/notes/[id]").unwrap();
        let layouts: Vec<_> = id.layouts.iter().map(|l| l.to_str().unwrap_or_default()).collect();
        assert_eq!(layouts, ["app/_layout.tsx", "packages/notes/routes/_layout.tsx"]);
    }

    /// R2.
    #[test]
    fn r2_the_table_maps_each_key_to_its_file() {
        let app = app_with(&["app/index.tsx", "packages/notes/routes/[id].tsx"]);
        let packages = [package(app.path(), "notes", Some("routes"))];
        let table = route_table_module(&scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap().routes);
        assert!(table.contains("\"/app/notes/[id].tsx\": () => import(\"./packages/notes/routes/[id].tsx\")"), "{table}");
        assert!(table.contains("\"/app/index.tsx\": () => import(\"./app/index.tsx\")"), "{table}");
        let again = route_table_module(&scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap().routes);
        assert_eq!(table, again);
    }

    /// R3.
    #[test]
    fn r3_a_native_scan_mounts_the_platform_files() {
        use crate::native::{NativeMode, Platform, entry::entry_module};
        let app = app_with(&["packages/notes/routes/a.tsx", "packages/notes/routes/a.ios.tsx"]);
        let packages = [package(app.path(), "notes", Some("routes"))];
        let ios = scan_routes_with(app.path(), ClientTarget::Native(Platform::Ios), &packages).unwrap();
        let route = ios.routes.first().unwrap();
        assert_eq!(route.key, "app/notes/a.ios.tsx");
        assert_eq!(route.file, Path::new("packages/notes/routes/a.ios.tsx"));
        assert_eq!(route.fallback_key.as_deref(), Some("app/notes/a.tsx"));
        assert_eq!(route.fallback.as_deref(), Some(Path::new("packages/notes/routes/a.tsx")));
        let entry = entry_module(&ios.routes, NativeMode::Production);
        assert!(entry.contains("\"/app/notes/a.tsx\": () => Promise.resolve({})"), "{entry}");
        assert!(entry.contains("\"/app/notes/a.ios.tsx\": () => import(\"./packages/notes/routes/a.ios.tsx\")"), "{entry}");
        let web = scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap();
        assert_eq!(files_of(&web), [("app/notes/a.tsx", "packages/notes/routes/a.tsx")]);
        assert!(web.routes.iter().all(|r| r.fallback_key.is_none()));
    }

    /// R4.
    #[test]
    fn r4_a_shell_route_at_a_mount_is_refused() {
        for shell in ["app/notes.tsx", "app/notes/x.tsx", "app/(g)/notes/_layout.tsx"] {
            let app = app_with(&[shell, "packages/notes/routes/index.tsx"]);
            let error = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap_err();
            assert_eq!(error.code(), "route_conflict_package", "{shell}: {error}");
            assert!(
                matches!(&error, BuildError::RouteConflictPackage { package, file, .. } if package == "notes" && file == shell),
                "{shell}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "route_conflict_package: {shell} is a route of the shell at /notes, where the package notes mounts its routes; move the file"
                )
            );
            // Twin: a package with no routes reserves nothing.
            let app = app_with(&[shell]);
            let scan = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", None)]).unwrap();
            assert_eq!(scan.routes.len(), 1, "{shell}");
        }
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture-routes");
        let scan = scan_routes_with(&fixture, ClientTarget::Web, &[package(&fixture, "notes", None)]).unwrap();
        assert!(scan.routes.iter().any(|r| r.key == "app/notes/[id].tsx"));
        assert_eq!(scan.routes, scan_routes(&fixture).unwrap().routes);
    }

    /// R5, with the twins of ruling 38 and 31.
    #[test]
    fn r5_a_link_inside_a_package_routes_directory_is_refused() {
        let outside = ferrobase_testlog::private_tempdir();
        std::fs::write(outside.path().join("secret.tsx"), "export default function S() { return null }\n").unwrap();
        let app = app_with(&["packages/notes/routes/index.tsx"]);
        std::os::unix::fs::symlink(outside.path().join("secret.tsx"), app.path().join("packages/notes/routes/x.tsx")).unwrap();
        let error = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap_err();
        assert!(
            matches!(&error, BuildError::InvalidRouteFile { file, reason } if file == "packages/notes/routes/x.tsx" && reason.contains("link")),
            "{error:?}"
        );

        // Twin: the package directory itself is a link to a directory outside the app.
        let store = app_with(&["routes/index.tsx", "routes/[id].tsx"]);
        let linked = app_with(&[]);
        std::fs::create_dir_all(linked.path().join("packages")).unwrap();
        std::os::unix::fs::symlink(store.path(), linked.path().join("packages/notes")).unwrap();
        let scan = scan_routes_with(linked.path(), ClientTarget::Web, &[package(linked.path(), "notes", Some("routes"))]).unwrap();
        assert_eq!(
            files_of(&scan),
            [("app/notes/index.tsx", "packages/notes/routes/index.tsx"), ("app/notes/[id].tsx", "packages/notes/routes/[id].tsx")]
        );

        // Twin: a companion that is a link into a store: no store path in a file.
        let pnpm = app_with(&["routes/x.tsx"]);
        let app = app_with(&[]);
        std::fs::create_dir_all(app.path().join("node_modules/@acme")).unwrap();
        std::os::unix::fs::symlink(pnpm.path(), app.path().join("node_modules/@acme/x-client")).unwrap();
        let mut companion = package(app.path(), "x", Some("routes"));
        companion.dir = app.path().join("node_modules/@acme/x-client");
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &[companion]).unwrap();
        assert_eq!(files_of(&scan), [("app/x/x.tsx", "node_modules/@acme/x-client/routes/x.tsx")]);
    }

    /// R5, second twin (ruling 31).
    #[test]
    fn r5_hidden_files_and_node_modules_are_no_routes() {
        let app = app_with(&[
            "packages/notes/routes/index.tsx",
            "packages/notes/routes/.hidden.tsx",
            "packages/notes/routes/.private/x.tsx",
            "packages/notes/routes/node_modules/y/index.tsx",
            "packages/notes/routes/.DS_Store",
        ]);
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap();
        assert_eq!(files_of(&scan), [("app/notes/index.tsx", "packages/notes/routes/index.tsx")]);
        let ignored: Vec<_> = scan.warnings.iter().filter(|w| w.contains("route_file_ignored")).collect();
        assert_eq!(ignored.len(), 4, "{:?}", scan.warnings);
        for path in ["routes/.hidden.tsx", "routes/.private", "routes/node_modules", "routes/.DS_Store"] {
            let expected = format!("packages/notes/{path}: route_file_ignored");
            assert_eq!(ignored.iter().filter(|w| w.starts_with(&expected)).count(), 1, "{path}: {ignored:?}");
        }
    }

    /// Fix round 1, issue 1: a link at `routes`, or at a part of it, leads out of the package.
    #[test]
    fn r5_a_routes_directory_that_is_a_link_out_of_the_package_is_refused() {
        let outside = app_with(&["x.tsx", "b/y.tsx"]);
        let app = app_with(&["packages/notes/other/index.tsx"]);
        std::os::unix::fs::symlink(outside.path(), app.path().join("packages/notes/routes")).unwrap();
        let error = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap_err();
        assert!(
            matches!(&error, BuildError::InvalidRouteFile { file, reason } if file == "packages/notes/routes" && reason.contains("link")),
            "{error:?}"
        );
        // A link at a part of a longer `routes`.
        std::os::unix::fs::symlink(outside.path(), app.path().join("packages/notes/a")).unwrap();
        let error = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("a/b"))]).unwrap_err();
        assert!(matches!(&error, BuildError::InvalidRouteFile { file, .. } if file == "packages/notes/a/b"), "{error:?}");
        // Twin: a link that stays inside the package is no escape.
        let app = app_with(&["packages/notes/real/index.tsx"]);
        std::os::unix::fs::symlink(app.path().join("packages/notes/real"), app.path().join("packages/notes/routes")).unwrap();
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap();
        assert_eq!(files_of(&scan), [("app/notes/index.tsx", "packages/notes/routes/index.tsx")]);
    }

    /// Fix round 1, issue 2: ruling 6 is about the key, which exists on every target.
    #[test]
    fn r4_a_platform_file_of_the_shell_at_a_mount_is_refused_on_every_target() {
        use crate::native::Platform;
        // The first file in key order is reported: `.ios` and `.native` sort before `.tsx`, `.web` after it.
        for (shell, first) in [
            ("app/notes.ios.tsx", "app/notes.ios.tsx"),
            ("app/notes.web.tsx", "app/notes.tsx"),
            ("app/notes.native.tsx", "app/notes.native.tsx"),
        ] {
            let app = app_with(&[shell, "app/notes.tsx", "packages/notes/routes/index.tsx"]);
            let packages = [package(app.path(), "notes", Some("routes"))];
            for target in [ClientTarget::Web, ClientTarget::Native(Platform::Ios), ClientTarget::Native(Platform::Android)] {
                let error = scan_routes_with(app.path(), target, &packages).unwrap_err();
                assert!(
                    matches!(&error, BuildError::RouteConflictPackage { package, file, .. } if package == "notes" && file == first),
                    "{shell} {target:?}: {error:?}"
                );
            }
        }
        // A platform file with no plain file is no route of the web, and it is still a file at the mount.
        let app = app_with(&["app/notes.ios.tsx", "packages/notes/routes/index.tsx"]);
        let error = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap_err();
        assert!(matches!(&error, BuildError::RouteConflictPackage { file, .. } if file == "app/notes.ios.tsx"), "{error:?}");
    }

    /// Fix round 1: the first conflict in key order is the one that is reported.
    #[test]
    fn r4_the_first_conflict_in_key_order_is_reported() {
        let app = app_with(&["app/notes/z.tsx", "app/notes/a.tsx", "app/(g)/notes/b.tsx", "packages/notes/routes/index.tsx"]);
        let error = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap_err();
        assert!(matches!(&error, BuildError::RouteConflictPackage { file, .. } if file == "app/(g)/notes/b.tsx"), "{error:?}");
    }

    /// Fix round 1: a routes directory that is missing or is a file gives no routes; a package directory that is not
    /// below the app is refused.
    #[test]
    fn a_missing_routes_directory_gives_no_routes_and_a_foreign_package_directory_is_virtual() {
        let app = app_with(&["app/index.tsx", "packages/notes/routes"]);
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "notes", Some("routes"))]).unwrap();
        assert_eq!(files_of(&scan), [("app/index.tsx", "app/index.tsx")]);
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "other", Some("routes"))]).unwrap();
        assert_eq!(files_of(&scan), [("app/index.tsx", "app/index.tsx")]);
        let elsewhere = app_with(&["routes/index.tsx"]);
        let mut foreign = package(app.path(), "notes", Some("routes"));
        foreign.dir = elsewhere.path().to_path_buf();
        // Ruling 49 of plan 4e: the files of a package outside the app (an operator package) have a virtual name that
        // holds no path of this machine, and the scan maps it to the file.
        let scan = scan_routes_with(app.path(), ClientTarget::Web, std::slice::from_ref(&foreign)).unwrap();
        let virtual_file = "ferrobase:packages/file/notes/routes/index.tsx";
        assert_eq!(files_of(&scan), [("app/index.tsx", "app/index.tsx"), ("app/notes/index.tsx", virtual_file)]);
        assert_eq!(scan.source_of(app.path(), Path::new(virtual_file)), elsewhere.path().join("routes/index.tsx"));
        assert_eq!(scan.source_of(app.path(), Path::new("app/index.tsx")), app.path().join("app/index.tsx"));
        assert_eq!(route_import(virtual_file), virtual_file);
        assert_eq!(route_import("app/index.tsx"), "./app/index.tsx");
        let mounts = RouteMounts::of(app.path(), &scan.routes, &[foreign], &scan.mounts).unwrap();
        let checked = mounts.check(app.path(), virtual_file, |_| false).unwrap();
        assert_eq!(Path::new(&checked), elsewhere.path().join("routes/index.tsx"));
    }

    /// Fix round 1: a read error names a path relative to the app, never the canonical one.
    #[test]
    fn a_read_error_in_a_package_walk_names_a_path_relative_to_the_app() {
        use std::os::unix::fs::PermissionsExt as _;
        let store = app_with(&["routes/sub/x.tsx"]);
        let app = app_with(&[]);
        std::fs::create_dir_all(app.path().join("node_modules/@acme")).unwrap();
        std::os::unix::fs::symlink(store.path(), app.path().join("node_modules/@acme/x-client")).unwrap();
        let sub = store.path().join("routes/sub");
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut companion = package(app.path(), "x", Some("routes"));
        companion.dir = app.path().join("node_modules/@acme/x-client");
        let result = scan_routes_with(app.path(), ClientTarget::Web, &[companion]);
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        let error = result.unwrap_err();
        assert!(matches!(&error, BuildError::Io { path, .. } if path == Path::new("node_modules/@acme/x-client/routes/sub")), "{error:?}");
    }

    /// Final pass (Task 4): the mounts name a package directory that is gone by its path relative to the app.
    #[test]
    fn a_read_error_of_the_mounts_names_a_path_relative_to_the_app() {
        let app = app_with(&["app/index.tsx", "packages/notes/routes/index.tsx"]);
        let packages = [package(app.path(), "notes", Some("routes"))];
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap();
        std::fs::remove_dir_all(app.path().join("packages/notes/routes")).unwrap();
        let error = RouteMounts::of(app.path(), &scan.routes, &packages, &scan.mounts).unwrap_err();
        assert!(matches!(&error, BuildError::Io { path, .. } if path == Path::new("packages/notes/routes")), "{error:?}");
        std::fs::remove_dir_all(app.path().join("packages/notes")).unwrap();
        let error = RouteMounts::of(app.path(), &scan.routes, &packages, &scan.mounts).unwrap_err();
        assert!(matches!(&error, BuildError::Io { path, .. } if path == Path::new("packages/notes")), "{error:?}");
    }

    /// R6 (ruling 58).
    #[test]
    fn r6_a_mount_cannot_hide_a_core_path() {
        for name in ["index", "status", "message", "hot", "symbolicate"] {
            let app = app_with(&[&format!("packages/{name}/routes/index.tsx")]);
            let error = scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), name, Some("routes"))]).unwrap_err();
            assert_eq!(error.code(), "route_conflict_package", "{name}: {error}");
            assert!(
                matches!(&error, BuildError::RouteConflictPackage { package, reason, .. } if package == name && reason.contains("core")),
                "{name}: {error:?}"
            );
            // Twin: the same package with no routes scans.
            assert!(scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), name, None)]).is_ok(), "{name}");
        }
    }

    /// Writes `{"ferrobase": {"packageRoutes": <routes>}}` as the `package.json` of `app`.
    fn with_package_routes(app: &Path, routes: &serde_json::Value) {
        let json = serde_json::json!({ "ferrobase": { "packageRoutes": routes } });
        std::fs::write(app.join("package.json"), json.to_string()).unwrap();
    }

    /// The package `notes` with `routes/` and `public-routes/`.
    fn notes_with_public(app: &Path) -> ClientPackage {
        ClientPackage { public_routes: Some("public-routes".into()), ..package(app, "notes", Some("routes")) }
    }

    /// Review Focus 1 and ruling 5 of plan package-mounts: the mount check compares URL paths with the groups left out,
    /// for the routes and for the public routes. A shell route at the old mount `/notes` is no conflict once `dir` is set.
    #[test]
    fn a_shell_route_at_a_mount_is_a_conflict() {
        let mounts = serde_json::json!({ "dir": "a/(app)", "publicDir": "p" });
        let package_files = ["packages/notes/routes/x.tsx", "packages/notes/public-routes/share/[id].tsx"];
        for (shell, mount, kind) in [
            ("app/a/(other)/notes.tsx", "/a/notes", "routes"),
            ("app/a/(app)/notes/y.tsx", "/a/notes", "routes"),
            ("app/a/notes/_layout.tsx", "/a/notes", "routes"),
            ("app/p/notes/y.tsx", "/p/notes", "public routes"),
            ("app/(g)/p/notes.tsx", "/p/notes", "public routes"),
        ] {
            let app = app_with(&[&[shell][..], &package_files[..]].concat());
            with_package_routes(app.path(), &mounts);
            let error = scan_routes_with(app.path(), ClientTarget::Web, &[notes_with_public(app.path())]).unwrap_err();
            assert!(
                matches!(&error, BuildError::RouteConflictPackage { package, file, .. } if package == "notes" && file == shell),
                "{shell}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "route_conflict_package: {shell} is a route of the shell at {mount}, where the package notes mounts its {kind}; move the file"
                )
            );
        }
        let app = app_with(
            &[
                &["app/notes.tsx", "app/a/notesx.tsx", "app/a/_layout.tsx", "app/a/(app)/_layout.tsx", "app/a/(app)/home.tsx"][..],
                &["app/p/index.tsx", "app/p/_layout.tsx"][..],
                &package_files[..],
            ]
            .concat(),
        );
        with_package_routes(app.path(), &mounts);
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &[notes_with_public(app.path())]).unwrap();
        let keys: std::collections::BTreeSet<&str> = scan.routes.iter().map(|route| route.key.as_str()).collect();
        assert!(keys.contains("app/notes.tsx") && keys.contains("app/a/(app)/notes/x.tsx"), "{keys:?}");
        assert!(keys.contains("app/p/notes/share/[id].tsx"), "{keys:?}");
        assert_eq!(scan.mounts, PackageMounts { dir: Some("a/(app)".into()), public_dir: Some("p".into()) });
    }

    /// M1 of the review of Task 1: with no `dir` (or a `dir` of groups only) a package mounts at `/<name>`; a name that
    /// is the first segment of `publicDir` would hold the public pages of every package below its own mount.
    #[test]
    fn a_mount_above_the_public_mounts_is_a_conflict() {
        for dir in [None, Some("(app)")] {
            let app = app_with(&["packages/p/routes/x.tsx", "packages/notes/public-routes/y.tsx"]);
            let mounts = match dir {
                None => serde_json::json!({ "publicDir": "p" }),
                Some(dir) => serde_json::json!({ "dir": dir, "publicDir": "p" }),
            };
            with_package_routes(app.path(), &mounts);
            let public = ClientPackage { public_routes: Some("public-routes".into()), ..package(app.path(), "notes", None) };
            let packages = [package(app.path(), "p", Some("routes")), public.clone()];
            let error = scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap_err();
            assert!(
                matches!(&error, BuildError::RouteConflictPackage { package, file, reason }
                    if package == "p" && file == "packages/p/routes" && reason.contains("/p/notes")),
                "{dir:?}: {error:?}"
            );
            // Twin: another name mounts beside the public pages.
            let app = app_with(&["packages/q/routes/x.tsx", "packages/notes/public-routes/y.tsx"]);
            with_package_routes(app.path(), &mounts);
            let public = ClientPackage { dir: app.path().join("packages/notes"), ..public };
            assert!(scan_routes_with(app.path(), ClientTarget::Web, &[package(app.path(), "q", Some("routes")), public]).is_ok());
        }
    }

    /// Ruling 3: public routes in an app with no `publicDir` stop the build; they never mount with the session layouts.
    #[test]
    fn public_routes_need_a_public_dir() {
        for mounts in [None, Some(serde_json::json!({ "dir": "a/(app)" }))] {
            let app = app_with(&["packages/notes/routes/x.tsx", "packages/notes/public-routes/y.tsx"]);
            if let Some(mounts) = &mounts {
                with_package_routes(app.path(), mounts);
            }
            let error = scan_routes_with(app.path(), ClientTarget::Web, &[notes_with_public(app.path())]).unwrap_err();
            assert_eq!(error.code(), "route_public_dir_missing", "{mounts:?}: {error}");
            let text = error.to_string();
            assert!(text.contains("notes") && text.contains("ferrobase.packageRoutes.publicDir"), "{text}");
            // Twin: with a `publicDir` the same package scans.
            with_package_routes(app.path(), &serde_json::json!({ "publicDir": "p" }));
            let scan = scan_routes_with(app.path(), ClientTarget::Web, &[notes_with_public(app.path())]).unwrap();
            let keys: std::collections::BTreeSet<&str> = scan.routes.iter().map(|route| route.key.as_str()).collect();
            let expected: std::collections::BTreeSet<&str> = ["app/notes/x.tsx", "app/p/notes/y.tsx"].into();
            assert_eq!(keys, expected, "{mounts:?}");
        }
    }

    /// Ruling 8: each route directory of a package is its own mount. A public route file that became a link to a file of
    /// `routes/` is outside the directory of its mount; the file of `routes/` itself is not.
    #[test]
    fn a_public_route_file_is_checked_against_its_own_directory() {
        let app = app_with(&["packages/notes/routes/x.tsx", "packages/notes/public-routes/y.tsx"]);
        with_package_routes(app.path(), &serde_json::json!({ "publicDir": "p" }));
        let packages = [notes_with_public(app.path())];
        let mounts = mounts_of(app.path(), &packages);
        mounts.check(app.path(), "packages/notes/public-routes/y.tsx", not_server).unwrap();
        mounts.check(app.path(), "packages/notes/routes/x.tsx", not_server).unwrap();
        let public = app.path().join("packages/notes/public-routes/y.tsx");
        std::fs::remove_file(&public).unwrap();
        std::os::unix::fs::symlink(app.path().join("packages/notes/routes/x.tsx"), &public).unwrap();
        let text = refusal_text(mounts.check(app.path(), "packages/notes/public-routes/y.tsx", not_server));
        // M6 of the final review: the text names the directory of the mount of the file.
        assert!(
            text.starts_with("is not a file inside the route directory app/ or the public routes directory of package notes"),
            "{text}"
        );
    }

    /// M2 of the review of Task 1: a file in two mounts (`public` a link to `routes`, or one directory by two names on a
    /// file system that folds case) is refused, by its real path: else the last mount wins, and a page could open as a
    /// public page with no session layout.
    #[test]
    fn a_file_in_two_mounts_is_refused() {
        let app = app_with(&["packages/notes/routes/x.tsx"]);
        std::os::unix::fs::symlink(app.path().join("packages/notes/routes"), app.path().join("packages/notes/public")).unwrap();
        with_package_routes(app.path(), &serde_json::json!({ "dir": "a/(app)", "publicDir": "p" }));
        let packages = [ClientPackage { public_routes: Some("public".into()), ..package(app.path(), "notes", Some("routes")) }];
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap();
        let error = RouteMounts::of(app.path(), &scan.routes, &packages, &scan.mounts).unwrap_err();
        assert!(
            matches!(&error, BuildError::InvalidRouteFile { file, reason }
                if file == "packages/notes/routes/x.tsx" && reason.contains("packages/notes/public/x.tsx")),
            "{error:?}"
        );
        // Twin: two directories apart.
        let app = app_with(&["packages/notes/routes/x.tsx", "packages/notes/public-routes/x.tsx"]);
        with_package_routes(app.path(), &serde_json::json!({ "dir": "a/(app)", "publicDir": "p" }));
        let packages = [notes_with_public(app.path())];
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap();
        RouteMounts::of(app.path(), &scan.routes, &packages, &scan.mounts).unwrap();
    }

    /// Minor 1 of the review of Task 2: the real file is compared by its device and inode, not by its canonical path. A hard
    /// link has two canonical paths but is one file; so is one directory by two names on a file system that folds case
    /// (that row runs only where the file system of the tempdir folds case).
    #[test]
    fn one_file_by_two_names_is_in_one_mount() {
        let app = app_with(&["packages/notes/routes/x.tsx"]);
        std::fs::create_dir_all(app.path().join("packages/notes/public")).unwrap();
        std::fs::hard_link(app.path().join("packages/notes/routes/x.tsx"), app.path().join("packages/notes/public/x.tsx")).unwrap();
        with_package_routes(app.path(), &serde_json::json!({ "dir": "a/(app)", "publicDir": "p" }));
        let packages = [ClientPackage { public_routes: Some("public".into()), ..package(app.path(), "notes", Some("routes")) }];
        let scan = scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap();
        let result = RouteMounts::of(app.path(), &scan.routes, &packages, &scan.mounts);
        assert!(
            matches!(&result, Err(BuildError::InvalidRouteFile { file, reason })
                if file == "packages/notes/routes/x.tsx" && reason.contains("packages/notes/public/x.tsx")),
            "a hard link in two mounts must be invalid_route_file: {result:?}"
        );
        // Case: `Routes` is `routes` where the file system folds case.
        let app = app_with(&["packages/notes/routes/x.tsx"]);
        if app.path().join("packages/notes/Routes").exists() {
            with_package_routes(app.path(), &serde_json::json!({ "dir": "a/(app)", "publicDir": "p" }));
            let packages = [ClientPackage { public_routes: Some("Routes".into()), ..package(app.path(), "notes", Some("routes")) }];
            let scan = scan_routes_with(app.path(), ClientTarget::Web, &packages).unwrap();
            let result = RouteMounts::of(app.path(), &scan.routes, &packages, &scan.mounts);
            assert!(
                matches!(&result, Err(BuildError::InvalidRouteFile { .. })),
                "one directory by two names must be invalid_route_file: {result:?}"
            );
        } else {
            eprintln!("SKIPPED (part): this file system keeps names of another case apart (case-sensitive), so Routes is not routes");
        }
    }

    /// The mounts of the routes of `app` for the packages `packages`.
    fn mounts_of(app: &Path, packages: &[ClientPackage]) -> RouteMounts {
        let scan = scan_routes_with(app, ClientTarget::Web, packages).unwrap();
        RouteMounts::of(app, &scan.routes, packages, &scan.mounts).unwrap()
    }

    fn not_server(_: &str) -> bool {
        false
    }

    fn refusal_text(result: Result<String, EntryRefusal>) -> String {
        match result {
            Err(EntryRefusal::Outside(text)) => text,
            other => panic!("the file must be refused as outside: {other:?}"),
        }
    }

    /// E4b: a route file of the shell must be inside `<app>/app`, and a route file of a package inside the routes
    /// directory of its package; each twin passes.
    #[test]
    fn e4b_the_entry_branch_checks_the_directory() {
        let app = app_with(&[
            "app/index.tsx",
            "lib/outside.tsx",
            "packages/notes/lib/own.tsx",
            "packages/notes/routes/index.tsx",
            "packages/notes/routes/sub/[id].tsx",
        ]);
        let mounts = mounts_of(app.path(), &[package(app.path(), "notes", Some("routes"))]);
        let id = |file: &str| app.path().join(file).display().to_string();
        for file in ["app/index.tsx", "packages/notes/routes/index.tsx", "packages/notes/routes/sub/[id].tsx"] {
            assert_eq!(mounts.check(app.path(), file, not_server), Ok(id(file)), "{file}");
        }

        // A file of the table that is not under `app/` and that no package mounts.
        let text = refusal_text(mounts.check(app.path(), "lib/outside.tsx", not_server));
        assert!(text.starts_with("is not a file inside the route directory app/ or the routes directory of"), "{text}");
        // A route file of the shell that became a link to a file outside `app/`.
        std::fs::remove_file(app.path().join("app/index.tsx")).unwrap();
        std::os::unix::fs::symlink(app.path().join("lib/outside.tsx"), app.path().join("app/index.tsx")).unwrap();
        refusal_text(mounts.check(app.path(), "app/index.tsx", not_server));
        // A route file of the package that became a link to a file of the shell, or to another file of the package:
        // the canonical target is not inside the routes directory, whatever name the table has for it.
        for target in ["lib/outside.tsx", "packages/notes/lib/own.tsx"] {
            std::fs::remove_file(app.path().join("packages/notes/routes/index.tsx")).ok();
            std::os::unix::fs::symlink(app.path().join(target), app.path().join("packages/notes/routes/index.tsx")).unwrap();
            let text = refusal_text(mounts.check(app.path(), "packages/notes/routes/index.tsx", not_server));
            assert!(
                text.starts_with("is not a file inside the route directory app/ or the routes directory of package notes"),
                "{target}: {text}"
            );
            // The text names no path of the machine.
            assert!(!text.contains(app.path().to_str().unwrap()), "{text}");
        }
        // A file that is gone.
        refusal_text(mounts.check(app.path(), "packages/notes/routes/missing.tsx", not_server));
    }

    /// The caller reads the packages from the app path as the user wrote it, and a build makes the app canonical: a
    /// package directory below a link to the app (macOS `/var` is a link to `/private/var`) is still below the app.
    #[test]
    fn a_package_directory_below_a_link_to_the_app_is_below_the_app() {
        let app = app_with(&["app/index.tsx", "packages/notes/routes/index.tsx"]);
        let canonical = app.path().canonicalize().unwrap();
        let via = ferrobase_testlog::private_tempdir();
        let linked = via.path().join("linked-app");
        std::os::unix::fs::symlink(&canonical, &linked).unwrap();
        let packages = [package(&linked, "notes", Some("routes"))];
        let scan = scan_routes_with(&canonical, ClientTarget::Web, &packages).unwrap();
        assert_eq!(files_of(&scan).into_iter().filter(|(key, _)| key.starts_with("app/notes/")).count(), 1, "{:?}", scan.routes);
        let mounts = RouteMounts::of(&canonical, &scan.routes, &packages, &scan.mounts).unwrap();
        assert!(mounts.check(&canonical, "packages/notes/routes/index.tsx", not_server).is_ok());
        // The twin: a directory that is not below the app gets the virtual name of a package outside the app (ruling 49
        // of plan 4e), not a name relative to the app.
        let elsewhere = app_with(&["packages/notes/routes/index.tsx"]);
        let outside = [package(elsewhere.path(), "notes", Some("routes"))];
        let scan = scan_routes_with(&canonical, ClientTarget::Web, &outside).unwrap();
        let notes: Vec<_> = files_of(&scan).into_iter().filter(|(key, _)| key.starts_with("app/notes/")).collect();
        assert_eq!(notes, [("app/notes/index.tsx", "ferrobase:packages/file/notes/routes/index.tsx")]);
    }

    /// Ruling 32: the guard of server code speaks first, also for a file that the rule of place refuses.
    #[test]
    fn the_entry_guard_of_server_code_speaks_before_the_rule_of_place() {
        let app = app_with(&["app/index.tsx", "packages/notes/server/index.tsx"]);
        let mounts = mounts_of(app.path(), &[package(app.path(), "notes", Some("server"))]);
        let file = "packages/notes/server/index.tsx";
        // The twin: where no guard knows the file, it passes.
        assert!(mounts.check(app.path(), file, not_server).is_ok());
        let id = app.path().join(file).display().to_string();
        assert_eq!(mounts.check(app.path(), file, |judged| judged == id), Err(EntryRefusal::Server));
        assert_eq!(mounts.check(app.path(), "lib/outside.tsx", |_| true), Err(EntryRefusal::Server));
    }

    /// Ruling 49 of plan 4e (M2 of the review of Task 15): a `ferrobase:packages/file/…` name that the route table does
    /// not mount is refused, also when it names a real file: an unknown package, a name with `..`, and a file of the
    /// package outside its routes directory. The twin: the mounted name passes.
    #[test]
    fn a_virtual_name_that_the_table_does_not_mount_is_refused() {
        let app = app_with(&["app/index.tsx"]);
        let elsewhere = app_with(&["packages/notes/routes/index.tsx", "packages/notes/secret.tsx", "packages/ghost/routes/index.tsx"]);
        let foreign = package(elsewhere.path(), "notes", Some("routes"));
        let scan = scan_routes_with(app.path(), ClientTarget::Web, std::slice::from_ref(&foreign)).unwrap();
        let mounts = RouteMounts::of(app.path(), &scan.routes, &[foreign], &scan.mounts).unwrap();
        assert!(mounts.check(app.path(), "ferrobase:packages/file/notes/routes/index.tsx", not_server).is_ok());
        for name in [
            "ferrobase:packages/file/ghost/routes/index.tsx",
            "ferrobase:packages/file/notes/routes/../secret.tsx",
            "ferrobase:packages/file/notes/secret.tsx",
        ] {
            let text = refusal_text(mounts.check(app.path(), name, not_server));
            assert!(text.contains("names no route file of the table"), "{name}: {text}");
        }
    }

    /// Ruling 31 (E4 twin): a routes directory that is hidden (`.r`) is refused by the rule of the package's files,
    /// though its files are inside it; the directory is no `compile_js` product, so the test names it by a
    /// `ClientPackage`.
    #[test]
    fn a_hidden_routes_directory_is_refused_by_the_package_file_rule() {
        let app = app_with(&["app/index.tsx", "packages/notes/.r/index.tsx", "packages/notes/routes/index.tsx"]);
        let mounts = mounts_of(app.path(), &[package(app.path(), "notes", Some(".r"))]);
        let text = refusal_text(mounts.check(app.path(), "packages/notes/.r/index.tsx", not_server));
        assert!(text.contains("hidden"), "{text}");
        // The twin: the same file in a plain directory passes.
        let mounts = mounts_of(app.path(), &[package(app.path(), "notes", Some("routes"))]);
        assert!(mounts.check(app.path(), "packages/notes/routes/index.tsx", not_server).is_ok());
    }

    #[test]
    fn render_modes_and_platforms_are_read_as_one_reads_them() {
        assert_eq!(without_extension("index+ssg.tsx"), "index");
        assert_eq!(without_extension("feed+spa.web.tsx"), "feed+spa.web");
        assert_eq!(without_extension("a+b.tsx"), "a+b");
        assert_eq!(file_render_mode(&[], "feed+spa.web.tsx"), Some("spa"));
        assert_eq!(file_render_mode(&["api+api"], "users.ts"), Some("api"));
        assert_eq!(file_render_mode(&["a+ssr", "b"], "x.tsx"), Some("ssr"));
        assert_eq!(file_render_mode(&[], "x.tsx"), None);
    }

    /// The mounts of an app whose `package.json` is `json`.
    fn app_mounts_of(json: &serde_json::Value) -> Result<PackageMounts, BuildError> {
        let app = app_with(&[]);
        std::fs::write(app.path().join("package.json"), json.to_string()).unwrap();
        package_mounts(app.path())
    }

    /// Ruling 4 of plan package-mounts: `ferrobase.packageRoutes` names the shell route directories of the mounts.
    #[test]
    fn the_mounts_of_the_app() {
        let none = app_mounts_of(&serde_json::json!({ "ferrobase": {} })).unwrap();
        assert_eq!((none.mount("notes"), none.public_mount("notes")), ("/notes".to_string(), None));
        assert_eq!(none, PackageMounts::default());
        assert_eq!(package_mounts(app_with(&[]).path()).unwrap(), PackageMounts::default(), "no package.json");
        let null = app_mounts_of(&serde_json::json!({ "ferrobase": { "packageRoutes": null } })).unwrap();
        assert_eq!(null, PackageMounts::default());

        let both = app_mounts_of(&serde_json::json!({ "ferrobase": { "packageRoutes": { "dir": "a/(app)", "publicDir": "p" } } })).unwrap();
        assert_eq!((both.mount("notes"), both.public_mount("notes")), ("/a/notes".to_string(), Some("/p/notes".to_string())));
        let expected: BTreeMap<&str, String> =
            [("ferrobase.packageRoutes.dir", "/a".to_string()), ("ferrobase.packageRoutes.publicDir", "/p".to_string())].into();
        assert_eq!(both.url_paths().into_iter().collect::<BTreeMap<_, _>>(), expected);
        // A group adds no segment, and a `dir` of groups only is the mount of no `dir`.
        let groups =
            app_mounts_of(&serde_json::json!({ "ferrobase": { "packageRoutes": { "dir": "(app)", "publicDir": "(x)/share/(y)/p" } } }))
                .unwrap();
        assert_eq!((groups.mount("notes"), groups.public_mount("drive")), ("/notes".to_string(), Some("/share/p/drive".to_string())));
        assert_eq!(groups.url_paths(), [("ferrobase.packageRoutes.publicDir", "/share/p".to_string())]);
        let most = format!("{}/x", ["a"; 7].join("/"));
        let long = "b".repeat(32);
        let dir = app_mounts_of(
            &serde_json::json!({ "ferrobase": { "packageRoutes": { "dir": most, "publicDir": format!("({long})/{long}") } } }),
        );
        assert_eq!(dir.unwrap().public_mount("n"), Some(format!("/{long}/n")));

        let nine = ["a"; 9].join("/");
        let part = "c".repeat(33);
        for value in [
            serde_json::json!({ "dir": "[x]" }),
            serde_json::json!({ "dir": "a/.b" }),
            serde_json::json!({ "dir": "_a" }),
            serde_json::json!({ "dir": "api" }),
            serde_json::json!({ "dir": "status/x" }),
            serde_json::json!({ "dir": "index" }),
            serde_json::json!({ "dir": "A" }),
            serde_json::json!({ "dir": "a+ssg" }),
            serde_json::json!({ "dir": "a//b" }),
            serde_json::json!({ "dir": "" }),
            serde_json::json!({ "dir": "()" }),
            serde_json::json!({ "dir": 3 }),
            serde_json::json!({ "dir": null }),
            serde_json::json!({ "publicDir": "(g)" }),
            serde_json::json!({ "dir": "a/(app)", "publicDir": "a/share" }),
            serde_json::json!({ "dir": "a/share", "publicDir": "(x)/a" }),
            serde_json::json!({ "dir": "a", "publicDir": "a" }),
            serde_json::json!({ "dir": nine }),
            serde_json::json!({ "dir": part }),
            serde_json::json!({ "dir": format!("({part})") }),
            serde_json::json!({ "publicdir": "p" }),
            serde_json::json!("a"),
            serde_json::json!(["a"]),
        ] {
            let error = app_mounts_of(&serde_json::json!({ "ferrobase": { "packageRoutes": value } })).unwrap_err();
            assert_eq!(error.code(), "app_package_routes", "{value}: {error}");
            assert!(error.to_string().len() < 400, "{value}: {error}");
        }
        // The twin of the prefix rows: a path that only starts with the same letters is apart.
        let apart = app_mounts_of(&serde_json::json!({ "ferrobase": { "packageRoutes": { "dir": "a", "publicDir": "ab" } } })).unwrap();
        assert_eq!((apart.mount("n"), apart.public_mount("n")), ("/a/n".to_string(), Some("/ab/n".to_string())));
        // A bad part is repeated escaped and cut.
        let error = app_mounts_of(&serde_json::json!({ "ferrobase": { "packageRoutes": { "dir": format!("\"{}", "x".repeat(100)) } } }))
            .unwrap_err();
        let text = error.to_string();
        assert!(text.contains(&format!("\\\"{}", "x".repeat(39))) && !text.contains(&"x".repeat(40)), "{text}");
        assert!(matches!(&error, BuildError::AppPackageRoutes { field, .. } if field == "ferrobase.packageRoutes.dir"), "{error:?}");
    }
}
