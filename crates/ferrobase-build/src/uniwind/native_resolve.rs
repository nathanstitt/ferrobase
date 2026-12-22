//! uniwind's resolver rules of a native build: a port of its Metro resolver (uniwind 1.14.0,
//! `src/bundler/adapters/metro/resolvers.ts` 12-108 `nativeResolver`, and `metro.ts` 31 and 55-76, the wrapper that
//! resolves each `uniwind` request from the project). React Native's components do not read `className`; uniwind's
//! wrappers of them do, so app code and packages get the wrappers in place of React Native's components:
//!
//! - `react-native` is `uniwind/components` (resolvers.ts 92-94);
//! - a file of `react-native/Libraries` named as one of [`SUPPORTED_COMPONENTS`] is `uniwind/components/<Name>`
//!   (resolvers.ts 96-105);
//! - neither applies to an import of uniwind itself, nor to an import of React Native outside its
//!   `Animated/components/` (resolvers.ts 84-90): the wrappers wrap React Native's own components, and
//!   `Animated.View` and the other Animated components get the wrappers;
//! - a request that does not resolve to a source file (an asset, an empty module) is kept (resolvers.ts 86);
//! - `uniwind` and `uniwind/*` resolve from the app's `package.json`, wherever the import is (metro.ts 31, 57-62).
//!
//! The rules apply only when the app lists uniwind (`Uniwind::detect`).
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::Uniwind;

/// uniwind's `SUPPORTED_COMPONENTS` (resolvers.ts 43-67), in its order: the React Native modules that uniwind wraps.
pub(crate) const SUPPORTED_COMPONENTS: &[&str] = &[
    "ActivityIndicator",
    "Button",
    "FlatList",
    "Image",
    "ImageBackground",
    "InputAccessoryView",
    "KeyboardAvoidingView",
    "Modal",
    "Pressable",
    "RefreshControl",
    "SafeAreaView",
    "ScrollView",
    "SectionList",
    "Switch",
    "Text",
    "TextInput",
    "TouchableHighlight",
    "TouchableNativeFeedback",
    "TouchableOpacity",
    "TouchableWithoutFeedback",
    "View",
    "VirtualizedList",
    "createOrderedCSSStyleSheet",
];

/// What uniwind's resolver does with one request that resolved to a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NativeRule {
    /// The request is none that uniwind changes.
    Pass,
    /// The request is one that uniwind changes for other importers, but this importer keeps it (uniwind itself, or
    /// React Native outside `Animated/components/`).
    Keep,
    /// The request is uniwind's module of this name (`uniwind/components` or `uniwind/components/<Name>`), resolved
    /// from the app ([`Uniwind::request_origin`]).
    Redirect(String),
}

/// The requests that the rules changed and kept in one build, each as `<importer> <request> -> <file>`, with the files
/// as errors name them (`crate::sources::display`). For the tests of the crate.
#[doc(hidden)]
#[derive(Debug, Default, Clone)]
pub struct UniwindResolutions {
    /// The requests that went to one of uniwind's components.
    pub redirected: Vec<String>,
    /// The requests that [`NativeRule::Keep`] kept.
    pub kept: Vec<String>,
}

/// The two lists of [`UniwindResolutions`] while a build runs: each line once, sorted.
#[derive(Debug, Default)]
pub(crate) struct ResolutionLog {
    pub redirected: BTreeSet<String>,
    pub kept: BTreeSet<String>,
}

impl ResolutionLog {
    pub(crate) fn finish(self) -> UniwindResolutions {
        UniwindResolutions { redirected: self.redirected.into_iter().collect(), kept: self.kept.into_iter().collect() }
    }
}

/// Whether uniwind's Metro wrapper resolves `specifier` from the project (`isUniwindRequest`, metro.ts 12).
pub(crate) fn is_uniwind_request(specifier: &str) -> bool {
    specifier == "uniwind" || specifier.starts_with("uniwind/")
}

impl Uniwind {
    /// The importer that a `uniwind` request resolves from: the app's `package.json` (`pinnedUniwindOrigin`,
    /// metro.ts 31). With the importer's own directory, an Animated component of React Native in a pnpm store would
    /// not find uniwind. uniwind's fallback for Expo's resolver (metro.ts 64-69) is not ported: this build resolves as
    /// Metro's own resolver does.
    pub(crate) fn request_origin(app: &Path) -> PathBuf {
        app.join("package.json")
    }

    /// Whether the module `id` is a file of the app's uniwind package (`isInternalOrigin`, resolvers.ts 14-41): its
    /// path, or its real path, is below the canonical package directory.
    fn is_internal(&self, id: &Path) -> bool {
        if id.starts_with(&self.package) {
            return true;
        }
        if !id.to_string_lossy().replace('\\', "/").contains("/node_modules/uniwind/") {
            return false;
        }
        id.canonicalize().is_ok_and(|real| real.starts_with(&self.package))
    }

    /// uniwind's `nativeResolver` (resolvers.ts 69-108) for the request `specifier` of `importer` (a module id), which
    /// resolved to the source file `resolved`.
    pub(crate) fn native_rule(&self, importer: &str, specifier: &str, resolved: &str) -> NativeRule {
        let Some(target) = component_request(specifier, resolved) else { return NativeRule::Pass };
        let origin = importer.replace('\\', "/");
        // resolvers.ts 78-82: the part after the last `node_modules` names the importer's package.
        let package_path = origin.rsplit("/node_modules/").next().unwrap_or_default();
        let from_node_modules = package_path.len() != origin.len();
        let from_react_native = package_path.starts_with("react-native/") || package_path.starts_with("@react-native/");
        let animated = origin.contains("/Animated/components/");
        // resolvers.ts 84-90.
        if self.is_internal(Path::new(importer)) || (from_react_native && from_node_modules && !animated) {
            return NativeRule::Keep;
        }
        NativeRule::Redirect(target)
    }
}

/// The uniwind module that replaces the request when the importer allows it, or `None` when uniwind never replaces it
/// (resolvers.ts 92-105): `react-native`, or a file of `react-native/Libraries` whose name up to its first dot is in
/// [`SUPPORTED_COMPONENTS`].
fn component_request(specifier: &str, resolved: &str) -> Option<String> {
    if specifier == "react-native" {
        return Some("uniwind/components".to_string());
    }
    let resolved = resolved.replace('\\', "/");
    if !resolved.contains("/react-native/Libraries/") {
        return None;
    }
    let file = resolved.rsplit('/').next().unwrap_or_default();
    let module = file.split('.').next().unwrap_or_default();
    SUPPORTED_COMPONENTS.contains(&module).then(|| format!("uniwind/components/{module}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uniwind() -> Uniwind {
        Uniwind { package: PathBuf::from("/w/app/node_modules/uniwind"), extra_themes: Vec::new() }
    }

    const VIEW: &str = "/w/app/node_modules/react-native/Libraries/Components/View/View.js";

    /// resolvers.ts 32-40: an importer below a `node_modules/uniwind/` link is uniwind's when its real path is.
    #[test]
    fn a_linked_uniwind_is_internal_by_its_real_path() {
        let work = ferrobase_testlog::private_tempdir();
        let root = work.path().canonicalize().unwrap();
        let real = root.join("store/uniwind");
        std::fs::create_dir_all(real.join("src")).unwrap();
        std::fs::write(real.join("src/View.tsx"), "").unwrap();
        let other = root.join("store/other");
        std::fs::create_dir_all(other.join("src")).unwrap();
        std::fs::write(other.join("src/View.tsx"), "").unwrap();
        let modules = root.join("app/node_modules");
        std::fs::create_dir_all(modules.join("x/node_modules")).unwrap();
        std::os::unix::fs::symlink(&real, modules.join("uniwind")).unwrap();
        std::os::unix::fs::symlink(&other, modules.join("x/node_modules/uniwind")).unwrap();
        let uniwind = Uniwind { package: real.clone(), extra_themes: Vec::new() };
        let linked = modules.join("uniwind/src/View.tsx");
        assert!(!linked.starts_with(&real), "the test path must not be below the package");
        assert!(uniwind.is_internal(&linked));
        assert_eq!(uniwind.native_rule(&linked.display().to_string(), "react-native", "/x/index.js"), NativeRule::Keep);
        // Another copy of uniwind (a link to another directory) is not the app's uniwind.
        let copy = modules.join("x/node_modules/uniwind/src/View.tsx");
        assert!(!uniwind.is_internal(&copy));
        assert_eq!(
            uniwind.native_rule(&copy.display().to_string(), "react-native", "/x/index.js"),
            NativeRule::Redirect("uniwind/components".into())
        );
    }

    #[test]
    fn app_code_gets_the_components() {
        let rule = uniwind().native_rule("/w/app/app/index.tsx", "react-native", "/w/app/node_modules/react-native/index.js");
        assert_eq!(rule, NativeRule::Redirect("uniwind/components".into()));
        let rule = uniwind().native_rule("/w/app/app/index.tsx", "react-native/Libraries/Components/View/View", VIEW);
        assert_eq!(rule, NativeRule::Redirect("uniwind/components/View".into()));
    }

    #[test]
    fn a_package_gets_the_components_also_inside_a_react_native_store_path() {
        // The last `node_modules` part names the package: a package below React Native's own directory is not React Native.
        let importer = "/w/app/node_modules/react-native/node_modules/pkg/index.js";
        assert_eq!(uniwind().native_rule(importer, "react-native", "/x/index.js"), NativeRule::Redirect("uniwind/components".into()));
        let store = "/w/app/node_modules/.pnpm/react-native@0.88.0/node_modules/react-native/Libraries/Lists/FlatList.js";
        assert_eq!(uniwind().native_rule(store, "../Components/View/View", VIEW), NativeRule::Keep);
    }

    #[test]
    fn react_native_keeps_its_own_components_except_in_animated() {
        let list = "/w/app/node_modules/react-native/Libraries/Lists/FlatList.js";
        assert_eq!(uniwind().native_rule(list, "../Components/View/View", VIEW), NativeRule::Keep);
        let lists = "/w/app/node_modules/@react-native/virtualized-lists/Lists/VirtualizedList.js";
        assert_eq!(uniwind().native_rule(lists, "react-native", "/x/index.js"), NativeRule::Keep);
        let animated = "/w/app/node_modules/react-native/Libraries/Animated/components/AnimatedView.js";
        assert_eq!(
            uniwind().native_rule(animated, "../../Components/View/View", VIEW),
            NativeRule::Redirect("uniwind/components/View".into())
        );
    }

    #[test]
    fn uniwind_keeps_react_native() {
        let own = "/w/app/node_modules/uniwind/src/components/native/View.tsx";
        assert_eq!(uniwind().native_rule(own, "react-native", "/x/index.js"), NativeRule::Keep);
    }

    #[test]
    fn other_files_and_names_pass() {
        let app = "/w/app/app/index.tsx";
        assert_eq!(uniwind().native_rule(app, "react", "/w/app/node_modules/react/index.js"), NativeRule::Pass);
        let other = "/w/app/node_modules/react-native/Libraries/Animated/Animated.js";
        assert_eq!(uniwind().native_rule(app, "react-native/Libraries/Animated/Animated", other), NativeRule::Pass);
        // A name outside `react-native/Libraries` is no React Native component.
        assert_eq!(uniwind().native_rule(app, "./View", "/w/app/app/View.tsx"), NativeRule::Pass);
        // The name up to the first dot: a platform file is its component.
        let image = "/w/app/node_modules/react-native/Libraries/Image/Image.ios.js";
        assert_eq!(
            uniwind().native_rule(app, "react-native/Libraries/Image/Image", image),
            NativeRule::Redirect("uniwind/components/Image".into())
        );
    }

    #[test]
    fn uniwind_requests_are_uniwind_and_its_subpaths() {
        assert!(is_uniwind_request("uniwind") && is_uniwind_request("uniwind/components"));
        assert!(!is_uniwind_request("uniwind-pro") && !is_uniwind_request("@x/uniwind"));
    }
}
