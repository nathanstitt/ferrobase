//! Q5 probe: the third-party `tailwind` crate (a Rust port of the Tailwind CSS 4 compiler), with no JS at all.
use std::path::Path;

use tailwind::{compile, CompileOptions, Stylesheet};

/// `package`: with `Some(node_modules/tailwindcss)`, `@import "tailwindcss"` reads the npm package's stylesheet,
/// so the output can be compared with the official compiler byte for byte. With `None`, the crate's own copy is used.
pub fn run(css_file: &Path, package: Option<&Path>, candidates: &[String]) -> anyhow::Result<String> {
    let css = std::fs::read_to_string(css_file)?;
    let loader = |id: &str, base: &str| match package {
        Some(package) if id == "tailwindcss" => {
            let path = package.join("index.css");
            Ok(Stylesheet {
                path: path.display().to_string(),
                base: package.display().to_string(),
                content: std::fs::read_to_string(&path).unwrap_or_default(),
            })
        }
        // Q6: the crate's own loader (feature `cli`) is off; a file next to `base` or in its node_modules.
        _ => {
            let path = if id.starts_with('.') {
                Path::new(base).join(id)
            } else {
                Path::new(base).join("node_modules").join(id).join("index.css")
            };
            let content = std::fs::read_to_string(&path).map_err(|e| tailwind::Error::new(format!("{}: {e}", path.display())))?;
            Ok(Stylesheet { base: path.parent().unwrap().display().to_string(), path: path.display().to_string(), content })
        }
    };
    let options = CompileOptions { load_stylesheet: Some(&loader), ..CompileOptions::default() };
    let mut compiler = compile(&css, options).map_err(|e| anyhow::anyhow!("tailwind crate: {e:?}"))?;
    Ok(compiler.build(candidates))
}
