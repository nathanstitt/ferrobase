//! Writes a generated proof app: `cargo run -p ferrobase-build --example generate_app -- <dir> <routes> <seed> [<repo>]`.
//!
//! The directory gets the sources and a `node_modules` that points at installed packages of the checkout `<repo>`
//! (see `link_node_modules` in `tests/support/generate_app.rs`); with no `<repo>`, the checkout that built it. The
//! browser tests in `e2e/` call it; CI runs a binary that another job built, in another directory.
#[path = "../tests/support/generate_app.rs"]
mod generate_app;

use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (dir, routes, seed, repo) = match args.as_slice() {
        [dir, routes, seed] => (dir, routes, seed, Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")),
        [dir, routes, seed, repo] => (dir, routes, seed, PathBuf::from(repo)),
        _ => return Err("usage: generate_app <dir> <routes> <seed> [<repo>]".into()),
    };
    let spec = generate_app::Spec { routes: routes.parse()?, seed: seed.parse()? };
    if spec.routes < generate_app::KIND_ROUTES {
        return Err(format!("<routes> must be at least {}", generate_app::KIND_ROUTES).into());
    }
    let dir = Path::new(dir);
    generate_app::generate_app(dir, &spec)?;
    generate_app::link_node_modules(dir, &repo)?;
    Ok(())
}
