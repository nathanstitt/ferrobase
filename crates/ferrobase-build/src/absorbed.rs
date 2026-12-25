//! The npm packages that One absorbs: an app that does not list one of them gets One's own copy, on native and web.
//!
//! One's rule (One 2.24.0): a name is absorbed when it is not a key of the `dependencies` or `devDependencies` of the
//! app's `package.json`. One then sends each import of exactly that name, from every importer, to its own copy: in its
//! Metro resolver (`buildOneMetroResolverOverrides.ts:72-75`), its Vite config (`one.ts:366-376`) and `one build`
//! (`build.ts:1504`). The build does the same in the `resolve_id` hooks of `native` and `web` (`absorbed_target`).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use crate::{
    error::{BuildError, io},
    sources::{node_package_link, path_from},
};

/// Each npm name that One absorbs, with the directory of One's copy below `one/dist/esm/`.
///
/// One 2.24.0 lists these in `src/utils/absorbedPackages.ts:8-38` and aliases a name the app does not list to its own
/// copy; its `react-native-config.cjs:41-46` nulls the autolinking of the same names, so the binary has no native code
/// of the npm package and the JS must be One's.
const ABSORBED: &[(&str, &str)] = &[("react-native-safe-area-context", "safe-area-context")];

/// The build that reads the map: it selects the entry file of One's copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    /// The React Native bundle: `index.native.js`.
    Native,
    /// The web SPA: `index.mjs`.
    Web,
}

/// The absorbed names of an app, each with the canonical entry file of One's copy.
#[derive(Debug, Clone, Default)]
pub(crate) struct AbsorbedAliases(BTreeMap<String, PathBuf>);

impl AbsorbedAliases {
    /// The absorbed names of the app `app` for the build `side`.
    ///
    /// # Errors
    ///
    /// `BuildError::AppPackageJson` when `<app>/package.json` is not a JSON object; `BuildError::Io` when a file
    /// cannot be read for a reason other than not-found.
    pub(crate) fn of_app(app: &Path, side: Side) -> Result<Self, BuildError> {
        Self::of_app_within(app, side, None)
    }

    /// As [`Self::of_app`], but One counts only when its `node_modules` folder is in `stop` or below it. The build passes
    /// none (Node's walk-up, which a hoisted workspace needs); the tests pass their tempdir, so a `node_modules/one`
    /// above it on the host cannot change their result.
    fn of_app_within(app: &Path, side: Side, stop: Option<&Path>) -> Result<Self, BuildError> {
        // One reads the app's `package.json` first, so an invalid file fails also when One is not there.
        let listed = installed_names(app)?;
        let read = |(path, source): (PathBuf, std::io::Error)| io("read", path_from(app, &path))(source);
        let link = node_package_link(app, "one").map_err(read)?;
        let Some(link) = link.filter(|link| stop.is_none_or(|stop| link.starts_with(stop))) else {
            return Ok(Self::default());
        };
        let one = link.canonicalize().map_err(|error| read((link, error)))?;
        let entry = match side {
            Side::Native => "index.native.js",
            Side::Web => "index.mjs",
        };
        let mut aliases = BTreeMap::new();
        for (name, copy) in ABSORBED {
            if listed.contains(*name) {
                continue;
            }
            let target = one.join("dist/esm").join(copy).join(entry);
            match std::fs::metadata(&target) {
                Ok(found) if found.is_file() => {
                    aliases.insert((*name).to_owned(), target);
                }
                // Not a file (for example a directory): not One's copy, so no alias and the npm copy stays (R3).
                Ok(_) => {}
                Err(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {}
                Err(error) => return Err(io("read", path_from(app, &target))(error)),
            }
        }
        Ok(Self(aliases))
    }

    /// The file that the import `specifier` resolves to, when it is exactly an absorbed name.
    pub(crate) fn target(&self, specifier: &str) -> Option<&Path> {
        self.0.get(specifier).map(PathBuf::as_path)
    }
}

/// The keys of the `dependencies` and `devDependencies` objects of `<app>/package.json`, as One counts them
/// (`peerDependencies` does not count). A missing file declares nothing; a field that is not an object counts as empty.
fn installed_names(app: &Path) -> Result<BTreeSet<String>, BuildError> {
    let file = Path::new("package.json");
    let text = match std::fs::read_to_string(app.join(file)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(io("read", file)(error)),
    };
    let package: serde_json::Value =
        ferrobase_json::from_str(&text).map_err(|error| BuildError::AppPackageJson { reason: error.to_string() })?;
    let Some(package) = package.as_object() else {
        return Err(BuildError::AppPackageJson { reason: "the file is not a JSON object".to_owned() });
    };
    let names = ["dependencies", "devDependencies"]
        .into_iter()
        .filter_map(|field| package.get(field).and_then(serde_json::Value::as_object))
        .flat_map(|deps| deps.keys().cloned());
    Ok(names.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "react-native-safe-area-context";
    const BOTH: &[&str] = &["index.native.js", "index.mjs"];

    /// A private app dir with `package_json` (none for `None`), One 2.24.0 in its `node_modules`, and each file of
    /// `entries` in One's `dist/esm/safe-area-context/`.
    fn one_app(package_json: Option<&str>, entries: &[&str]) -> tempfile::TempDir {
        let dir = ferrobase_testlog::private_tempdir();
        if let Some(text) = package_json {
            std::fs::write(dir.path().join("package.json"), text).unwrap();
        }
        let one = dir.path().join("node_modules/one");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::write(one.join("package.json"), r#"{"name":"one","version":"2.24.0"}"#).unwrap();
        let copy = one.join("dist/esm/safe-area-context");
        std::fs::create_dir_all(&copy).unwrap();
        for entry in entries {
            std::fs::write(copy.join(entry), "export {}\n").unwrap();
        }
        dir
    }

    fn copy_entry(app: &Path, entry: &str) -> PathBuf {
        app.canonicalize().unwrap().join("node_modules/one/dist/esm/safe-area-context").join(entry)
    }

    /// The map of `app` with the One lookup bounded to `app`: a `node_modules/one` above the tempdir on the host
    /// cannot change a result.
    fn within(app: &Path, side: Side) -> Result<AbsorbedAliases, BuildError> {
        AbsorbedAliases::of_app_within(app, side, Some(app))
    }

    #[test]
    fn the_bounded_lookup_does_not_see_a_one_above_the_bound() {
        let root = one_app(None, BOTH);
        let app = root.path().join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join("package.json"), "{}").unwrap();
        assert_eq!(within(&app, Side::Native).unwrap().target(NAME), None);
        // The build's lookup walks up as Node does (a hoisted workspace), so it finds the same One.
        let walked = AbsorbedAliases::of_app(&app, Side::Native).unwrap();
        assert_eq!(walked.target(NAME), Some(copy_entry(root.path(), "index.native.js").as_path()));
    }

    #[test]
    fn an_unlisted_name_maps_to_ones_copy_on_each_side() {
        let app = one_app(Some(r#"{"dependencies":{"one":"2.24.0"}}"#), BOTH);
        let native = within(app.path(), Side::Native).unwrap();
        assert_eq!(native.target(NAME), Some(copy_entry(app.path(), "index.native.js").as_path()));
        let web = within(app.path(), Side::Web).unwrap();
        assert_eq!(web.target(NAME), Some(copy_entry(app.path(), "index.mjs").as_path()));
    }

    #[test]
    fn a_name_in_dependencies_or_dev_dependencies_is_not_absorbed() {
        for field in ["dependencies", "devDependencies"] {
            let app = one_app(Some(&format!(r#"{{"{field}":{{"one":"2.24.0","{NAME}":"5.4.0"}}}}"#)), BOTH);
            for side in [Side::Native, Side::Web] {
                assert_eq!(within(app.path(), side).unwrap().target(NAME), None, "{field} {side:?}");
            }
        }
    }

    #[test]
    fn a_name_only_in_peer_dependencies_is_absorbed() {
        let app = one_app(Some(&format!(r#"{{"peerDependencies":{{"{NAME}":"*"}}}}"#)), BOTH);
        let native = within(app.path(), Side::Native).unwrap();
        assert_eq!(native.target(NAME), Some(copy_entry(app.path(), "index.native.js").as_path()));
    }

    #[test]
    fn only_the_exact_name_matches() {
        let app = one_app(Some("{}"), BOTH);
        let aliases = within(app.path(), Side::Native).unwrap();
        for specifier in [&format!("{NAME}/x"), &format!("{NAME}x"), "one"] {
            assert_eq!(aliases.target(specifier), None, "{specifier}");
        }
    }

    #[test]
    fn no_one_or_no_copy_gives_no_alias() {
        let app = ferrobase_testlog::private_tempdir();
        std::fs::write(app.path().join("package.json"), "{}").unwrap();
        assert_eq!(within(app.path(), Side::Native).unwrap().target(NAME), None);
        let app = one_app(Some("{}"), &[]);
        for side in [Side::Native, Side::Web] {
            assert_eq!(within(app.path(), side).unwrap().target(NAME), None, "{side:?}");
        }
    }

    #[test]
    fn no_package_json_absorbs() {
        let app = one_app(None, BOTH);
        let native = within(app.path(), Side::Native).unwrap();
        assert_eq!(native.target(NAME), Some(copy_entry(app.path(), "index.native.js").as_path()));
    }

    #[test]
    fn an_invalid_package_json_fails() {
        for text in ["[1", "[]"] {
            let app = one_app(Some(text), BOTH);
            match within(app.path(), Side::Native) {
                Err(error) => assert_eq!(error.code(), "package_json_invalid", "{text}"),
                Ok(aliases) => panic!("{text}: expected an error, got {aliases:?}"),
            }
        }
    }

    /// One reads the app's `package.json` before it looks for its own copies, so an invalid file fails with no One too.
    #[test]
    fn an_invalid_package_json_fails_with_no_one() {
        for text in ["[1", "[]"] {
            let app = ferrobase_testlog::private_tempdir();
            std::fs::write(app.path().join("package.json"), text).unwrap();
            match within(app.path(), Side::Native) {
                Err(error) => assert_eq!(error.code(), "package_json_invalid", "{text}"),
                Ok(aliases) => panic!("{text}: expected an error, got {aliases:?}"),
            }
        }
    }

    #[test]
    fn a_field_that_is_not_an_object_counts_as_empty() {
        let app = one_app(Some(r#"{"dependencies":[]}"#), BOTH);
        let native = within(app.path(), Side::Native).unwrap();
        assert_eq!(native.target(NAME), Some(copy_entry(app.path(), "index.native.js").as_path()));
    }
}
