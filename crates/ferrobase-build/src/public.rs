//! The `public/` directory of the app: every file in it is copied to the output root with the same
//! relative path and no hash (`public/favicon.ico` becomes `/favicon.ico`).
//!
//! Rules:
//! - The walk is sorted by path, so the copy and the list are the same on every machine.
//! - A name that starts with a dot is skipped with no warning (`.DS_Store`, `.gitkeep`), except the
//!   directory `.well-known` in the root of `public/`, which app links need.
//! - A symlink anywhere under `public/` (also `public` itself) is an error: it could copy a file from
//!   outside the app into the output.
//! - A file that the build itself writes is an error, with both sides named: `assets/` (all of it),
//!   `index.html`, `build.json`, `maps/` and `server/` (the server bundle).
//! - Two paths that differ only by case are an error: they would be one file on a case-insensitive
//!   file system. Case is compared with `output::fold_case`, which also folds non-ASCII forms (`ſ` is `s`).
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

use crate::{
    error::{BuildError, io},
    output::fold_case,
};

/// The names in the output root that the build owns. A public path whose first component matches one
/// of them (ignoring case, as `output::fold_case` compares it) collides with it.
const RESERVED: &[(&str, &str)] = &[
    ("assets", "the hashed files of the build under assets/"),
    ("index.html", "the build's index.html"),
    ("build.json", "the build's build.json"),
    ("maps", "the source maps of the build under maps/"),
    ("server", "the server bundle of the build under server/, which is never served"),
];

fn refuse(path: &str, reason: impl Into<String>) -> BuildError {
    BuildError::Public { path: path.to_string(), reason: reason.into() }
}

/// Copies `<app>/public` to `out`. Returns the paths written, relative to `out` with `/`, sorted.
/// An app with no `public/` copies nothing.
///
/// # Errors
///
/// A symlink, a path that collides with a file of the build or with another public path by case, a
/// name that is not valid UTF-8, or a failed read or write.
pub(crate) fn copy_public(app: &Path, out: &Path) -> Result<Vec<String>, BuildError> {
    let mut written = Vec::new();
    for (rel, source) in public_files(app)? {
        let target = out.join(&rel);
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).map_err(io("create", dir))?;
        }
        std::fs::copy(&source, &target).map_err(io("write", &target))?;
        written.push(rel);
    }
    Ok(written)
}

/// The files of `<app>/public` by their path in the output (relative, with `/`), with the rules of the copy above:
/// no symlink, no reserved name, no two paths that differ only by case, and no dot name but `.well-known` in the root.
/// An app with no `public/` has none.
///
/// # Errors
///
/// As [`copy_public`], with no write.
pub fn public_files(app: &Path) -> Result<BTreeMap<String, PathBuf>, BuildError> {
    let root = app.join("public");
    let meta = match std::fs::symlink_metadata(&root) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(io("read", &root)(e)),
    };
    if meta.file_type().is_symlink() {
        return Err(refuse("", "public is a symlink; the build does not follow symlinks"));
    }
    if !meta.is_dir() {
        return Ok(BTreeMap::new());
    }
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for entry in walkdir::WalkDir::new(&root).follow_links(false).sort_by_file_name().min_depth(1).into_iter().filter_entry(|e| {
        let name = e.file_name().to_string_lossy();
        // A dot name is skipped; `.well-known` in the root is not.
        !name.starts_with('.') || (e.depth() == 1 && name == ".well-known")
    }) {
        let entry = entry.map_err(|e| {
            let path = e.path().map_or_else(|| root.clone(), Path::to_path_buf);
            io("read", path)(e.into_io_error().unwrap_or_else(|| std::io::Error::other("cannot walk the directory")))
        })?;
        let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path());
        let rel_text = rel.to_str().ok_or_else(|| refuse(&rel.to_string_lossy(), "the name is not valid UTF-8"))?.replace('\\', "/");
        if entry.path_is_symlink() {
            return Err(refuse(&rel_text, "this is a symlink; the build does not follow symlinks under public/"));
        }
        if entry.file_type().is_file() {
            found.push((rel_text, entry.path().to_path_buf()));
        }
    }
    found.sort();
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for (rel, _) in &found {
        let first = Path::new(rel).components().find_map(|c| match c {
            Component::Normal(name) => name.to_str(),
            _ => None,
        });
        if let Some(first) = first
            && let Some((_, what)) = RESERVED.iter().find(|(name, _)| *name == fold_case(first))
        {
            return Err(refuse(rel, format!("collides with {what}; move or rename it")));
        }
        if let Some(other) = seen.insert(fold_case(rel), rel.clone()) {
            return Err(refuse(
                rel,
                format!("differs from public/{other} only by case; the two are one file on a case-insensitive file system"),
            ));
        }
    }
    Ok(found.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, relative).unwrap();
    }

    /// The list of `public_files` is what `copy_public` copies, with the same refusals (the dev site serves the files
    /// of the list).
    #[test]
    fn the_list_has_the_rules_of_the_copy() {
        let app = ferrobase_testlog::private_tempdir();
        let root = app.path();
        assert!(public_files(root).unwrap().is_empty(), "no public/ gives no file");
        for file in ["public/a.txt", "public/sub/b.txt", "public/.DS_Store", "public/.well-known/x", "public/sub/.hidden"] {
            write(root, file);
        }
        let files = public_files(root).unwrap();
        let expected: BTreeMap<String, std::path::PathBuf> =
            [".well-known/x", "a.txt", "sub/b.txt"].map(|rel| (rel.to_string(), root.join("public").join(rel))).into();
        assert_eq!(files, expected);
        // The copy writes the same list.
        let out = ferrobase_testlog::private_tempdir();
        assert_eq!(copy_public(root, out.path()).unwrap(), files.keys().cloned().collect::<Vec<_>>());

        write(root, "public/index.html");
        assert!(matches!(public_files(root), Err(BuildError::Public { path, .. }) if path == "index.html"));
        std::fs::remove_file(root.join("public/index.html")).unwrap();
        std::os::unix::fs::symlink(root.join("public/a.txt"), root.join("public/link.txt")).unwrap();
        assert!(matches!(public_files(root), Err(BuildError::Public { path, .. }) if path == "link.txt"));
    }
}
