//! How the client builds (web and native) read a script. Rolldown reads a file by its extension. Both builds
//! read `.js` with JSX, because React Native apps and packages write JSX in `.js` files (Metro reads them so).
//! `.mjs` and `.cjs` stay JavaScript with no JSX, as Rolldown reads them by default. In JavaScript, JSX only adds
//! syntax (an expression does not start with `<`), so a `.js` file with no JSX gives the same program.
//!
//! A step that parses a module before Rolldown (the env scan) reads it with [`source_type`], so that it sees the
//! syntax that Rolldown sees. React Compiler reads it with its option `jsx_in_js` (`Build::options`).
use oxc::span::SourceType;
use rolldown::ModuleType;

/// The `module_types` of the Rolldown options of a client build: `.js` is JSX.
pub(crate) fn module_types<T: FromIterator<(String, ModuleType)>>() -> T {
    [(".js".to_string(), ModuleType::Jsx)].into_iter().collect()
}

/// The syntax of the script `path` in a client build, or `None` for an extension that is no script.
pub(crate) fn source_type(path: &str) -> Option<SourceType> {
    let source_type = SourceType::from_path(path).ok()?;
    let js = std::path::Path::new(path).extension().is_some_and(|e| e == "js");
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
}
