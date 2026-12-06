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

use crate::env::ClientTarget;
use crate::error::{BuildError, io};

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
    /// The file that the web loads, relative to the app directory with `/`: `app/notes/[id].tsx`.
    pub file: PathBuf,
    /// Page, layout or not-found.
    pub kind: RouteKind,
    /// The layouts that wrap this route, outermost first, relative to the app directory.
    pub layouts: Vec<PathBuf>,
    /// For a file with a platform suffix (`.web` on the web; `.native`, `.ios` or `.android` in a native
    /// build), the file without the suffix beside it. One's router needs its key too, but the client
    /// never loads it.
    pub fallback: Option<PathBuf>,
}

/// The routes of an app and the files that the scan left out with a warning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteScan {
    /// The routes, sorted by pattern (bytes), then kind, then file.
    pub routes: Vec<Route>,
    /// One line for each file under `app/` that the web build ignores, sorted: `<file>: <why>`.
    pub warnings: Vec<String>,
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

/// A route file as One's `getFileMeta` sees it.
struct Candidate {
    /// Relative to the app, with `/`.
    file: String,
    /// The route of One's directory tree: the path under `app/` without the extension, the
    /// render-mode suffixes and the platform suffix (`notes/[id]`, `(tabs)/_layout`).
    route: String,
    /// One's specificity (`getFileMeta`): 0 for a file with no platform suffix; on the web 1 for `.web`;
    /// on native 1 for `.native` and 2 for the platform's own suffix (`.ios`, `.android`).
    specificity: usize,
    kind: RouteKind,
}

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

/// Reads one file under `app/`: `Ok(None)` for a file that is not a route of `target`, with a warning
/// when the build ignores what One's server would use.
fn candidate(target: ClientTarget, file: String, warnings: &mut Vec<String>) -> Result<Option<Candidate>, BuildError> {
    let under_app = file.strip_prefix("app/").unwrap_or(&file);
    let parts: Vec<&str> = under_app.split('/').collect();
    let (name, dirs) = parts.split_last().expect("a path has a file name");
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
    let platform = bare.split('.').nth(1).filter(|p| PLATFORMS.contains(p));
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
    let mut route: Vec<&str> = dirs.iter().map(|d| render_mode(d).map_or(*d, |(rest, _)| rest)).collect();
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
    Ok(Some(Candidate { file, route, specificity, kind }))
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

/// The files under `<app>/app` that One's web glob takes, as paths relative to the app, sorted.
fn route_glob(app: &Path) -> Result<Vec<String>, BuildError> {
    let root = app.join("app");
    // The route tree is the app's own files. A link (to a file, to a directory, to an ancestor) could put
    // any file of the machine into the bundle as app code, or make the walk run for ever, so no link to a directory or to a script is followed.
    let refuse = |path: &Path| BuildError::InvalidRouteFile {
        file: relative(app, path),
        reason:
            "a route cannot be a link; a link could lead out of the app's route directory, so a route file or directory must be a real one"
                .into(),
    };
    if std::fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(refuse(&root));
    }
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(&root).follow_links(false) {
        let entry = entry.map_err(|e| {
            let path = e.path().map_or_else(|| root.clone(), Path::to_path_buf);
            io("read", path)(e.into())
        })?;
        let name = entry.file_name().to_string_lossy();
        // A link that could be a route (a `.ts` or `.tsx` name, or a directory that the walk would enter) is refused. Any
        // other link is no route; the read rule judges it if code imports it.
        if entry.path_is_symlink() {
            if entry.path().is_dir() || name.ends_with(".ts") || name.ends_with(".tsx") {
                return Err(refuse(entry.path()));
            }
            continue;
        }
        if entry.file_type().is_file() && (name.ends_with(".ts") || name.ends_with(".tsx")) {
            files.push(relative(app, entry.path()));
        }
    }
    files.sort();
    Ok(files)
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
    let mut warnings = Vec::new();
    // By One's route and kind: the file of each specificity (plain, then `.web` or `.native`, then the platform's own).
    let mut by_route: BTreeMap<(String, RouteKind), [Option<String>; 3]> = BTreeMap::new();
    for file in route_glob(app)? {
        let Some(found) = candidate(target, file, &mut warnings)? else { continue };
        let slot = by_route.entry((found.route.clone(), found.kind)).or_default();
        if let Some(first) = slot[found.specificity].replace(found.file.clone()) {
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
            (Some(file), _) => Some((file, 2)),
            (None, Some(file)) => Some((file, 1)),
            (None, None) => None,
        };
        let (file, fallback) = match (plain, most_specific) {
            (Some(plain), None) => (plain, None),
            (Some(plain), Some((file, _))) => (file, Some(plain)),
            (None, Some((file, specificity))) => {
                let (dir, name) = file.rsplit_once('/').unwrap_or(("", &file));
                let fallback = format!("{dir}/{}", name.replacen(&format!(".{}.", suffix(target, specificity)), ".", 1));
                return Err(BuildError::MissingPlatformFallback { file, fallback });
            }
            (None, None) => unreachable!("an entry has a file"),
        };
        if kind == RouteKind::Layout {
            layouts.insert(layout_dir(&route).to_string(), PathBuf::from(&file));
        }
        chosen.push((route, kind, file, fallback));
    }

    let mut routes = Vec::new();
    for (route, kind, file, fallback) in chosen {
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
        routes.push(Route { pattern, route, file: PathBuf::from(file), kind, layouts: wrapping, fallback: fallback.map(PathBuf::from) });
    }
    routes.sort_by(|a, b| (a.pattern.as_bytes(), a.kind, &a.file).cmp(&(b.pattern.as_bytes(), b.kind, &b.file)));
    check_screens(&routes)?;
    warnings.extend(shared_url_warnings(&routes));
    Ok(RouteScan { routes, warnings })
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

/// The keys of One's route table: `/<file>` for each route file and each `.web` file's plain
/// sibling, with the file relative to the app, sorted.
pub(crate) fn route_table_files(routes: &[Route]) -> Vec<String> {
    let mut files: Vec<String> =
        routes.iter().flat_map(|r| std::iter::once(&r.file).chain(&r.fallback)).map(|f| f.to_string_lossy().replace('\\', "/")).collect();
    files.sort();
    files
}

/// Ports One's `virtual:one-entry` for a web SPA: the route table and the `createApp` call. The
/// table has the form of One's lazy `import.meta.glob`: a key `/app/<file>` and a function that
/// returns `import("./app/<file>")` for each route file, so that each route is its own chunk. The
/// import paths are relative to the app directory (the web build resolves them there). Every path
/// enters the code as a JSON string literal. The same routes give the same text.
#[must_use]
pub fn route_table_module(routes: &[Route]) -> String {
    let table: String = route_table_files(routes)
        .iter()
        .map(|file| format!("  {}: () => import({}),\n", json_string(&format!("/{file}")), json_string(&format!("./{file}"))))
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
        Route { pattern: pattern.into(), route: String::new(), file: PathBuf::new(), kind, layouts: Vec::new(), fallback: None }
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
        let dir = tempfile::tempdir().unwrap();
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
}
