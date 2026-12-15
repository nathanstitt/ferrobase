//! The load cost of a bundle of several packages (plan 4a-2, fact B10; spec 23, item 13). Not a test: it measures, and no
//! test asserts its numbers.
//!
//! `packages_load_cost <packages> <registrations> <count>` loads a bundle of `packages` packages, each with `registrations`
//! registrations (half jobs, half guards), `count` times, one after the other, each in a new runtime on its own thread
//! (`RuntimeThread::start`: the runtime, the module `ferrobase:runtime`, then for each package its instance and its entry
//! module). It prints one line `RESULT` with the median and the 99th percentile of the microseconds of one load.
//!
//! Run it in a release build: `cargo run --release -p ferrobase-js --example packages_load_cost -- 8 20 50`.
use std::time::Instant;

use ferrobase_data::{PackageAccess, PackageName};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, RuntimeSettings, RuntimeThread, module_of};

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
fn bundle(count: usize, registrations: usize) -> Result<Bundle, String> {
    let names: Vec<PackageName> =
        (0..count).map(|index| PackageName::parse(&format!("pkg{index}")).map_err(|error| error.to_string())).collect::<Result<_, _>>()?;
    let modules =
        names.iter().map(|name| BundleModule { name: module_of(name), code: entry(name.as_str(), registrations), map: None }).collect();
    let packages = names.iter().map(|name| BundlePackage { package: name.clone(), entry: module_of(name) }).collect();
    let access = PackageAccess::new(names.iter().map(|name| (name.clone(), Default::default())).collect());
    Ok(Bundle { modules, packages, access, build_id: "packages-load-cost".to_string() })
}

fn main() {
    let arguments: Vec<usize> = std::env::args().skip(1).filter_map(|argument| argument.parse().ok()).collect();
    let [packages, registrations, count] = arguments[..] else {
        eprintln!("usage: packages_load_cost <packages> <registrations> <count>");
        std::process::exit(2);
    };
    let bundle = match bundle(packages, registrations) {
        Ok(bundle) => bundle,
        Err(error) => {
            eprintln!("the bundle does not build: {error}");
            std::process::exit(1);
        }
    };
    let mut micros = Vec::with_capacity(count);
    for _ in 0..count {
        let started = Instant::now();
        let loaded = RuntimeThread::start(&bundle, &RuntimeSettings::default());
        micros.push(started.elapsed().as_micros());
        match loaded {
            Ok((_runtime, raw)) if raw.len() == packages * registrations => {}
            Ok((_, raw)) => {
                eprintln!("the load gave {} registrations", raw.len());
                std::process::exit(1);
            }
            Err(error) => {
                eprintln!("the load failed: {error}");
                std::process::exit(1);
            }
        }
    }
    micros.sort_unstable();
    let at = |part: usize| micros.get((micros.len() * part / 100).min(micros.len().saturating_sub(1))).copied().unwrap_or(0);
    println!("RESULT packages={packages} registrations={registrations} count={count} median_us={} p99_us={}", at(50), at(99));
}
