//! Writes a generated proof app: `cargo run -p ferrobase-build --example generate_app -- <dir> <routes> <seed>`.
//!
//! The directory gets the sources and a `node_modules` that points at installed packages (see
//! `link_node_modules` in `tests/support/generate_app.rs`). The browser tests in `e2e/` call it.
#[path = "../tests/support/generate_app.rs"]
mod generate_app;

use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, routes, seed] = args.as_slice() else {
        return Err("usage: generate_app <dir> <routes> <seed>".into());
    };
    let spec = generate_app::Spec { routes: routes.parse()?, seed: seed.parse()? };
    if spec.routes < generate_app::KIND_ROUTES {
        return Err(format!("<routes> must be at least {}", generate_app::KIND_ROUTES).into());
    }
    let dir = Path::new(dir);
    generate_app::generate_app(dir, &spec)?;
    generate_app::link_node_modules(dir, &Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?;
    Ok(())
}
