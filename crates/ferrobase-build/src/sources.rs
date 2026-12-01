//! The one rule for every file whose bytes the web build copies or inlines: an asset import from code,
//! `?url`, `.json` and `.txt` modules, a CSS `@import`, a CSS `url()` target, and the file reads of
//! build code (Tailwind's `@import`s, and uniwind's build code in QuickJS: [`check_build_read`]).
//!
//! The path is made canonical (symlinks followed, the case on disk), then it must be:
//!
//! - for an importer that is app code (`crate::web::is_app_code`): inside the app directory and not
//!   under `node_modules`;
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
use std::path::{Component, Path, PathBuf};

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
fn package_name(specifier: &str) -> Option<&str> {
    if specifier.is_empty() || specifier.starts_with('.') || specifier.starts_with('/') || Path::new(specifier).is_absolute() {
        return None;
    }
    let mut parts = specifier.splitn(3, '/');
    let first = parts.next()?;
    if first.starts_with('@') {
        let second = parts.next()?;
        Some(&specifier[..first.len() + 1 + second.len()])
    } else {
        Some(first)
    }
}

/// The package root of a package file (canonical): below its last `node_modules` component, else the
/// nearest directory above it whose `package.json` has a `name` (a linked package).
fn own_package_root(file: &Path) -> Option<PathBuf> {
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
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .is_some_and(|json| json.get("name").and_then(serde_json::Value::as_str).is_some_and(|n| !n.is_empty()))
        })
        .map(Path::to_path_buf)
}

/// The canonical root of the package `name` as Node finds it from `from` (a directory):
/// `<ancestor>/node_modules/<name>`.
fn named_package_root(from: &Path, name: &str) -> Option<PathBuf> {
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
    let from_app = is_app_file(app, &importer);
    if from_app && is_app_file(app, &canonical) {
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

/// Checks a read that build code in QuickJS asks for (`crate::uniwind`): the canonical path must be
/// inside the app directory (not a hidden file or directory, except pnpm's `.pnpm`), or inside the root of a package of the app's `node_modules` (made
/// canonical, so a linked package's real root counts). Returns the canonical path.
///
/// # Errors
///
/// A [`Refusal`] when the path does not exist or is elsewhere.
pub(crate) fn check_build_read(app: &Path, path: &Path) -> Result<PathBuf, Refusal> {
    let canonical = path.canonicalize().map_err(|_| Refusal { path: display(app, &normalize(path)), reason: "does not exist".into() })?;
    // A hidden file of the app (`.env`, `.git/`) is never build input; pnpm's store directory is.
    let hidden = canonical.strip_prefix(app).is_ok_and(|rest| {
        rest.components().any(|c| {
            let name = c.as_os_str().to_string_lossy();
            name.starts_with('.') && name != ".pnpm"
        })
    });
    if hidden {
        return Err(Refusal { path: display(app, &canonical), reason: "is a hidden file of the app; build code does not read it".into() });
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_of_specifiers() {
        assert_eq!(package_name("pkg"), Some("pkg"));
        assert_eq!(package_name("pkg/a/b.png"), Some("pkg"));
        assert_eq!(package_name("@s/pkg/a.png"), Some("@s/pkg"));
        assert_eq!(package_name("@s"), None);
        assert_eq!(package_name("./a.png"), None);
        assert_eq!(package_name("../a.png"), None);
        assert_eq!(package_name("/abs/a.png"), None);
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
