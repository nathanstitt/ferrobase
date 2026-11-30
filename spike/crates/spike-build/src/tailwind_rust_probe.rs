//! Q5 probe: the third-party `tailwind` crate (a Rust port of the Tailwind CSS 4 compiler), with no JS at all.
use std::path::Path;

use tailwind::{at_import::Stylesheet, cli::resolve::load_stylesheet, compile, CompileOptions};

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
        _ => load_stylesheet(id, base, None, &mut |_| {}),
    };
    let options = CompileOptions { load_stylesheet: Some(&loader), ..CompileOptions::default() };
    let mut compiler = compile(&css, options).map_err(|e| anyhow::anyhow!("tailwind crate: {e:?}"))?;
    Ok(compiler.build(candidates))
}
