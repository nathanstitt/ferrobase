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

/// What the session knows about the app's files, for the classes.
#[derive(Debug, Clone, Default)]
pub struct Layout {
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

/// The path of `change` as the app shows it (`packages/notes/schema.ts` also for a linked package), or `None` outside
/// the roots. The parts are joined with `/`.
#[must_use]
pub fn app_path(layout: &Layout, path: &Path) -> Option<String> {
    let (prefix, rest) = match path.strip_prefix(&layout.app) {
        Ok(rest) => (None, rest),
        Err(_) => {
            let (dir, name) = layout.linked.iter().find(|(dir, _)| path.starts_with(dir))?;
            (Some(name), path.strip_prefix(dir).ok()?)
        }
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(name) = prefix {
        parts.extend(["packages".to_string(), name.clone()]);
    }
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
    classes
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
    let migration = package && parts.len() >= 3 && folded[2] == "migrations";
    // Production's route walk reads each `.ts` and `.tsx` file under `app/`, also in a dot directory. A Delete can be
    // of a directory (also one with a dot in its name, `app/v1.2`) that held routes that no batch named.
    let route_name = name.ends_with(".ts") || name.ends_with(".tsx");
    let routes = top == "app" && parts.len() >= 2 && ((comes_or_goes && route_name) || change.kind == ChangeKind::Delete);
    // While the last load of the backend failed, a new file under `packages/` or beside a file that the bundles read
    // can be the file that an import by a package name or an alias did not find.
    let beside_server_read = layout.server_read.iter().any(|file| file.parent() == change.path.parent());
    let fix_of_failed_load =
        layout.backend_failed && change.kind == ChangeKind::Create && ((top == "packages" && parts.len() >= 2) || beside_server_read);
    // The mail templates of the app (plan 1e-3, fact B9): a file that changed is in `server_read`; a file that comes or
    // goes is not there yet (or no more), and it changes the templates that the backend loads.
    let mail = top == "mail";
    let server = (package && parts.len() == 3 && (name == "schema.ts" || name == "manifest.ts"))
        || server_code
        || migration
        || (mail && comes_or_goes)
        || (package && parts.len() == 2 && comes_or_goes)
        || (resolves && (parts.len() == 1 || package))
        || server_read
        || fix_of_failed_load;
    // The web build never reads a config file of the root, the server code (its guard refuses an import of it) or a
    // migration. A public file can be a module that web code imports: the engine ignores a path that is no module of
    // its graph.
    let web = !config && !server_code && !migration && !mail;
    // The class scan of Tailwind reads no CSS file; a CSS file is an input only when a stylesheet read it.
    let scanned = !name.ends_with(".css") && layout.scan_dirs.iter().any(|dir| strip_fs_prefix(&in_app, dir).is_some());
    let style = (web && scanned) || style_read;
    Classes { config, routes, public, server, web, style }
}

/// A name that is never a file of the app's code: a temporary name of an editor ([`is_editor_temporary`]), a hidden
/// name with no extension (`.env`, `.npmrc`: no import may load it, and `.env*` of the app root is config), or a path
/// under `node_modules` or `.git`. A dot directory is no reason: production's route walk and the read rule of the web
/// build read the files in it.
fn is_ignored(parts: &[&str]) -> bool {
    let name = fold(parts[parts.len() - 1]);
    let hidden = name.starts_with('.') && Path::new(&name).extension().is_none() && !(parts.len() == 1 && name.starts_with(".env"));
    is_editor_temporary(&name) || hidden || parts.iter().any(|part| matches!(fold(part).as_str(), "node_modules" | ".git" | ".ferrobase"))
}

/// A file that an editor writes beside the file that it edits:
/// - Vim: a backup `x~`, the test file `4913` (a write check), a swap file `.x.swp` (`.swo`, `.swx`);
/// - Emacs: a lock `.#x` (a link), an autosave `#x#`, a backup `x~`;
/// - JetBrains (safe write): `x___jb_tmp___`, `x___jb_old___`;
/// - a name that starts with `.~` (an editor's temporary copy, as `.~x`).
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
fn fold(name: &str) -> String {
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
            app: "/w/app".into(),
            linked: vec![("/w/linked/notes".into(), "notes".into())],
            inside: vec![],
            server_read: ["/w/app/lib/rules.ts"].map(PathBuf::from).into(),
            style_read: ["/w/app/lib/part.css"].map(PathBuf::from).into(),
            scan_dirs: ["/w/app/app", "/w/app/lib", "/w/app/packages"].map(PathBuf::from).into(),
            backend_failed: false,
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
            app: "/w/app".into(),
            linked: vec![],
            inside: vec![("/w/app/shared/notes".into(), "notes".into())],
            server_read: ["/w/app/lib/.gen/rules.ts"].map(PathBuf::from).into(),
            style_read: ["/w/app/public/bg.png", "/w/app/.fonts/a.woff2"].map(PathBuf::from).into(),
            scan_dirs: ["/w/app/app", "/w/app/lib", "/w/app/packages", "/w/app/shared/notes"].map(PathBuf::from).into(),
            backend_failed: false,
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
            app: "/w/app".into(),
            linked: vec![],
            inside: vec![("/w/app/shared/notes".into(), "notes".into())],
            server_read: ["/w/app/lib/.gen/rules.ts", "/w/app/package.json"].map(PathBuf::from).into(),
            style_read: ["/w/app/public/bg.png"].map(PathBuf::from).into(),
            scan_dirs: ["/w/app"].map(PathBuf::from).into(),
            backend_failed: false,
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

    /// On macOS the file system compares names with no case: `App/new.tsx` is a file of `app/`.
    #[test]
    fn the_names_of_the_app_compare_as_the_file_system_does() {
        let got = classify(&layout(), &FileChange { path: path_of("App/new.tsx"), kind: ChangeKind::Create });
        let expected = if cfg!(target_os = "macos") { classes("routes web style") } else { classes("web") };
        assert_eq!(got, expected);
        let got = classify(&layout(), &FileChange { path: path_of("Packages/notes/Schema.ts"), kind: ChangeKind::Update });
        let expected = if cfg!(target_os = "macos") { classes("server web style") } else { classes("web") };
        assert_eq!(got, expected);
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
