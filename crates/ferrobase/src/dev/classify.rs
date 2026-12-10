//! The classes of a changed path (spec, section 7, the second table): which work of the session a change asks for.
//! A pure function: no file system access.
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

use super::change::{ChangeKind, FileChange};

/// What the session knows about the app's files, for the classes.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// The app directory, canonical.
    pub app: PathBuf,
    /// The real directory of each package that is a link to a place outside the app, with its name.
    pub linked: Vec<(PathBuf, String)>,
    /// Each file that the last schema bundles and the last server bundle read, canonical.
    pub server_read: BTreeSet<PathBuf>,
    /// Each file that the last stylesheet read (CSS files, `@import` and `url()` targets), as `DevStylesheet::read`
    /// gives them (canonical, and as written for a link of the app).
    pub style_read: BTreeSet<PathBuf>,
    /// The directories of the class scan of Tailwind, canonical.
    pub scan_dirs: Vec<PathBuf>,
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

/// The classes of `change` (spec 7, the second table).
#[must_use]
pub fn classify(layout: &Layout, change: &FileChange) -> Classes {
    let Some(relative) = app_path(layout, &change.path) else { return Classes::default() };
    let parts: Vec<&str> = relative.split('/').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() || is_ignored(&parts) {
        return Classes::default();
    }
    let name = parts[parts.len() - 1];
    let comes_or_goes = matches!(change.kind, ChangeKind::Create | ChangeKind::Delete);
    // The path below the app root, by which the scan directories (paths of the app) name it.
    let in_app = layout.app.join(&relative);

    let config = parts.len() == 1 && (matches!(name, "package.json" | "pnpm-lock.yaml" | "tsconfig.json") || name.starts_with(".env"));
    let public = parts[0] == "public";
    let package = parts[0] == "packages" && parts.len() >= 2;
    let package_server = package && parts.len() == 3 && name == "server.ts";
    let migration = package && parts.len() >= 4 && parts[2] == "migrations";
    let routes = parts[0] == "app" && parts.len() >= 2 && comes_or_goes && (name.ends_with(".ts") || name.ends_with(".tsx"));
    let server = (package && parts.len() == 3 && matches!(name, "schema.ts" | "server.ts"))
        || migration
        || (package && parts.len() == 2 && comes_or_goes)
        || layout.server_read.contains(&change.path);
    // The web build never reads a config file, a public file, a package's `server.ts` or a migration.
    let web = !config && !public && !package_server && !migration;
    // The class scan of Tailwind reads no CSS file; a CSS file is an input only when a stylesheet read it.
    let scanned = !name.ends_with(".css") && layout.scan_dirs.iter().any(|dir| in_app.starts_with(dir));
    let style = web && (scanned || layout.style_read.contains(&change.path));
    Classes { config, routes, public, server, web, style }
}

/// A hidden path (a part that starts with `.`, but `.env*` in the app root and `.well-known` directly under
/// `public`), a temporary name of an editor (`x~`, `4913`), or a path under `node_modules` or `.git`.
fn is_ignored(parts: &[&str]) -> bool {
    let name = parts[parts.len() - 1];
    if name.ends_with('~') || name == "4913" {
        return true;
    }
    parts.iter().enumerate().any(|(index, part)| {
        let allowed_dot = (parts.len() == 1 && part.starts_with(".env")) || (index == 1 && parts[0] == "public" && *part == ".well-known");
        *part == "node_modules" || (part.starts_with('.') && !allowed_dot)
    })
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
            server_read: ["/w/app/lib/rules.ts"].map(PathBuf::from).into(),
            style_read: ["/w/app/lib/part.css"].map(PathBuf::from).into(),
            scan_dirs: ["/w/app/app", "/w/app/lib", "/w/app/packages"].map(PathBuf::from).into(),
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
            ("package.json", Update, "config"),
            ("pnpm-lock.yaml", Update, "config"),
            ("tsconfig.json", Update, "config"),
            (".env", Update, "config"),
            (".env.development.local", Update, "config"),
            ("lib/.env", Update, ""),
            ("app/new.tsx", Create, "routes web style"),
            ("app/new.tsx", Update, "web style"),
            ("app/old.ts", Delete, "routes web style"),
            ("app/style.css", Create, "web"),
            ("public/logo.png", Update, "public"),
            ("public/.well-known/x", Update, "public"),
            ("packages/notes/schema.ts", Update, "server web style"),
            ("packages/notes/server.ts", Update, "server"),
            ("packages/notes/migrations/0002_x.sql", Create, "server"),
            ("/w/linked/notes/schema.ts", Update, "server web style"),
            ("lib/rules.ts", Update, "server web style"),
            ("lib/part.css", Update, "web style"),
            ("lib/x.ts", Update, "web style"),
            ("README.md", Update, "web"),
            (".x.swp", Update, ""),
            ("lib/x.ts~", Update, ""),
            ("lib/4913", Update, ""),
            ("lib/.hidden.ts", Update, ""),
            (".git/HEAD", Update, ""),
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
            ("packages/todo/server.ts", ChangeKind::Delete),
            ("packages/todo", ChangeKind::Create),
            ("packages/todo", ChangeKind::Delete),
        ] {
            assert!(classify(&layout, &FileChange { path: path_of(path), kind }).server, "{path} {kind:?}");
        }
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
