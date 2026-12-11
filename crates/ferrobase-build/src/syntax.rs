//! How the client builds (web and native) read a script. Rolldown reads a file by its extension. Both builds
//! read `.js` with JSX, because React Native apps and packages write JSX in `.js` files (Metro reads them so).
//! `.mjs` and `.cjs` stay JavaScript with no JSX, as Rolldown reads them by default. In JavaScript, JSX only adds
//! syntax (an expression does not start with `<`), so a `.js` file with no JSX gives the same program.
//!
//! A step that parses a module before Rolldown (the env scan) reads it with [`source_type`], so that it sees the
//! syntax that Rolldown sees. React Compiler reads the extensions of [`COMPILED_EXTENSIONS`], with its option
//! `jsx_in_js` set to [`JSX_IN_JS`] (`Build::options`); the compiler crate gives JSX to `.js` only with that option,
//! as Rolldown does with [`module_types`].
use oxc::span::SourceType;
use rolldown::ModuleType;

/// Whether both client builds read `.js` with JSX.
pub(crate) const JSX_IN_JS: bool = true;

/// The extensions of the scripts that React Compiler reads (app and package source).
pub(crate) const COMPILED_EXTENSIONS: [&str; 4] = ["ts", "tsx", "js", "jsx"];

/// The `module_types` of the Rolldown options of a client build: `.js` is JSX ([`JSX_IN_JS`]).
pub(crate) fn module_types<T: FromIterator<(String, ModuleType)>>() -> T {
    JSX_IN_JS.then(|| (".js".to_string(), ModuleType::Jsx)).into_iter().collect()
}

/// The syntax of the script `path` in a client build, or `None` for an extension that is no script.
pub(crate) fn source_type(path: &str) -> Option<SourceType> {
    let source_type = SourceType::from_path(path).ok()?;
    let js = JSX_IN_JS && std::path::Path::new(path).extension().is_some_and(|e| e == "js");
    Some(if js { source_type.with_jsx(true) } else { source_type })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_js_gains_jsx() {
        let jsx = |path| source_type(path).map(SourceType::is_jsx);
        assert_eq!(jsx("app/a.js"), Some(true));
        assert_eq!(jsx("app/a.jsx"), Some(true));
        assert_eq!(jsx("app/a.tsx"), Some(true));
        assert_eq!(jsx("app/a.mjs"), Some(false));
        assert_eq!(jsx("app/a.cjs"), Some(false));
        assert_eq!(jsx("app/a.ts"), Some(false));
        assert_eq!(jsx("app/a.css"), None);
        let types: std::collections::HashMap<String, ModuleType> = module_types();
        assert_eq!(types.len(), 1);
        assert!(matches!(types.get(".js"), Some(ModuleType::Jsx)));
    }

    /// React Compiler reads each script extension with the syntax that the bundlers read: for every extension that
    /// Oxc knows (a superset of those that the step reads, so that a new one in the step's list is covered), in both
    /// builds, a component with JSX is compiled where the bundler reads JSX, and is the compiler's parse failure where
    /// it does not.
    #[test]
    fn the_compiler_and_the_bundlers_read_jsx_in_the_same_extensions() {
        use crate::react_compiler::Build;
        use ferrobase_react_compiler::{Input, Outcome, compile};
        let source = "export function Hello({ name }) {\n    return <p>{name}</p>\n}\n";
        for ext in ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"] {
            let name = format!("app/hello.{ext}");
            let Some(bundler) = source_type(&name).map(SourceType::is_jsx) else { panic!("{ext}: no script") };
            for build in [Build::Web, Build::Native] {
                let outcome = compile(&Input { name: &name, source, map: false, options: build.options() });
                let agrees = if bundler {
                    matches!(outcome, Outcome::Compiled { .. })
                } else {
                    matches!(&outcome, Outcome::Failed { reason } if reason.starts_with("cannot parse"))
                };
                assert!(agrees, "{ext} {build:?}: the bundler reads JSX: {bundler}; the compiler: {outcome:?}");
            }
        }
        // The step reads only extensions of this list.
        for ext in COMPILED_EXTENSIONS {
            assert!(source_type(&format!("app/a.{ext}")).is_some(), "{ext}");
        }
    }
}
