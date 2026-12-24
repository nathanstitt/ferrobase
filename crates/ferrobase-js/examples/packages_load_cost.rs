//! The load cost of a bundle of several packages (plan 4a-2, fact B10; spec 23, item 13). Not a test: it measures, and no
//! test asserts its numbers.
//!
//! One load is `RuntimeThread::start` in a new runtime on its own thread: the runtime, the module `ferrobase:runtime`, then
//! for each package its instance and its entry module (and the shared chunks that the entries import). Each case does 50
//! loads, one after the other, and prints one line: `case=<name> median_ms=<x> p99_ms=<y>`.
//!
//! - `case=fixture_8x20`: 8 packages with 20 registrations each (half jobs, half guards), made by hand in memory.
//! - `case=real_build`: the server bundle of a real build output (the entries, the shared chunks, the `export *` of the
//!   entries, as Task 2 writes them), read from `server/` of a build directory through its `build.json`. It runs only
//!   when you give the build directory.
//!
//! Run it in a release build, from the root of the repository:
//!
//! ```text
//! cargo build --release -p ferrobase
//! ./target/release/ferrobase build --app example --out /tmp/packages-load-cost-build
//! cargo run --release -p ferrobase-js --example packages_load_cost -- /tmp/packages-load-cost-build
//! ```
//!
//! The first two commands make the build output of the example app (the `--out` directory must be absent or empty). The
//! last command takes that directory as its one argument. With no argument, only the case `fixture_8x20` runs.
use std::path::Path;
use std::time::Instant;

use ferrobase_data::{PackageAccess, PackageName};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, RuntimeSettings, RuntimeThread, module_of};

/// The number of packages of the fixture.
const FIXTURE_PACKAGES: usize = 8;
/// The number of registrations of each package of the fixture.
const FIXTURE_REGISTRATIONS: usize = 20;
/// The number of loads of each case.
const LOADS: usize = 50;

/// The entry module of one package: `registrations` registrations, half jobs and half guards.
fn entry(package: &str, registrations: usize) -> String {
    let mut code = String::from("import { jobs, hooks } from 'ferrobase:server'\n");
    for index in 0..registrations {
        if index % 2 == 0 {
            code.push_str(&format!("jobs.define('job_{package}_{index}', async () => 'done')\n"));
        } else {
            code.push_str(&format!("hooks.guard('{package}/items', 'create', () => {{}})\n"));
        }
    }
    code
}

/// The bundle of `count` packages named `pkg0`, `pkg1`, and so on.
fn fixture(count: usize, registrations: usize) -> Result<Bundle, String> {
    let names: Vec<PackageName> =
        (0..count).map(|index| PackageName::parse(&format!("pkg{index}")).map_err(|error| error.to_string())).collect::<Result<_, _>>()?;
    let modules =
        names.iter().map(|name| BundleModule { name: module_of(name), code: entry(name.as_str(), registrations), map: None }).collect();
    let packages = names.iter().map(|name| BundlePackage { package: name.clone(), entry: module_of(name) }).collect();
    let access = PackageAccess::new(names.iter().map(|name| (name.clone(), Default::default())).collect());
    Ok(Bundle {
        modules,
        packages,
        access,
        grants: Default::default(),
        build_id: "packages-load-cost".to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    })
}

/// The text of the file `relative` of the build `dir`.
fn read(dir: &Path, relative: &str) -> Result<String, String> {
    std::fs::read_to_string(dir.join(relative)).map_err(|error| format!("{relative}: {error}"))
}

/// The text at `key` of the JSON object `value`.
fn text<'a>(value: &'a serde_json::Value, key: &str) -> Result<&'a str, String> {
    value.get(key).and_then(serde_json::Value::as_str).ok_or_else(|| format!("build.json: no text \"{key}\""))
}

/// The server bundle of the build in `dir`, as `serve --prebuilt` reads it: the entry and the map of each package, then
/// the chunks. The access has each package with no peers; a load does not read the peers.
fn real_build(dir: &Path) -> Result<Bundle, String> {
    let manifest: serde_json::Value = serde_json::from_str(&read(dir, "build.json")?).map_err(|error| format!("build.json: {error}"))?;
    let server = manifest.get("server").ok_or("build.json: no \"server\"")?;
    let listed =
        |key: &str| server.get(key).and_then(serde_json::Value::as_array).ok_or_else(|| format!("build.json: no \"server.{key}\""));
    let module = |file: &str, map: &str| -> Result<BundleModule, String> {
        Ok(BundleModule { name: file.to_string(), code: read(dir, file)?, map: Some(read(dir, map)?) })
    };
    let (mut modules, mut packages, mut names) = (Vec::new(), Vec::new(), Vec::new());
    for package in listed("packages")? {
        let entry = text(package, "entry")?;
        let name = PackageName::parse(text(package, "name")?).map_err(|error| error.to_string())?;
        modules.push(module(entry, text(package, "map")?)?);
        packages.push(BundlePackage { package: name.clone(), entry: entry.to_string() });
        names.push(name);
    }
    for chunk in listed("modules")? {
        modules.push(module(text(chunk, "file")?, text(chunk, "map")?)?);
    }
    let access = PackageAccess::new(names.into_iter().map(|name| (name, Default::default())).collect());
    Ok(Bundle {
        modules,
        packages,
        access,
        grants: Default::default(),
        build_id: text(&manifest, "buildId")?.to_string(),
        build: ferrobase_data::BuildIdentity::unknown(),
        step_modules: Default::default(),
        route_memory: Default::default(),
    })
}

/// Loads `bundle` `LOADS` times and prints the line of the case. Each load must work, and give `registrations`
/// registrations when that is known.
fn measure(case: &str, bundle: &Bundle, registrations: Option<usize>) -> Result<(), String> {
    let mut micros = Vec::with_capacity(LOADS);
    for _ in 0..LOADS {
        let started = Instant::now();
        let loaded = RuntimeThread::start(bundle, &RuntimeSettings::default());
        micros.push(started.elapsed().as_micros());
        let (_runtime, raw) = loaded.map_err(|error| format!("the load of {case} failed: {error}"))?;
        if registrations.is_some_and(|expected| expected != raw.len()) {
            return Err(format!("the load of {case} gave {} registrations", raw.len()));
        }
    }
    micros.sort_unstable();
    let at = |part: usize| micros.get((micros.len() * part / 100).min(micros.len().saturating_sub(1))).copied().unwrap_or(0);
    // Milliseconds with two decimals, from whole microseconds (no float).
    let ms = |micros: u128| format!("{}.{:02}", micros / 1000, micros % 1000 / 10);
    println!("case={case} median_ms={} p99_ms={}", ms(at(50)), ms(at(99)));
    Ok(())
}

fn run() -> Result<(), String> {
    let mut arguments = std::env::args().skip(1);
    let build = arguments.next();
    if arguments.next().is_some() {
        return Err("usage: packages_load_cost [<build directory>]".to_string());
    }
    let fixture = fixture(FIXTURE_PACKAGES, FIXTURE_REGISTRATIONS)?;
    measure("fixture_8x20", &fixture, Some(FIXTURE_PACKAGES * FIXTURE_REGISTRATIONS))?;
    if let Some(build) = build {
        measure("real_build", &real_build(Path::new(&build))?, None)?;
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}
