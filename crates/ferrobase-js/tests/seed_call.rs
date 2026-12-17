//! The registration of a seed (plan 4d, Task 3): the hidden `__registerSeed` of `ferrobase:server`, which the generated
//! entry of a package with a `seed.ts` calls. Only `Pool::run_seed` calls the registered function (Task 4).
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

use ferrobase_data::{PackageAccess, PackageName, Schema};
use ferrobase_js::{Bundle, BundleModule, BundlePackage, LoadError, Registrations, RuntimeSettings, RuntimeThread};

fn name(text: &str) -> PackageName {
    PackageName::parse(text).unwrap()
}

/// A bundle of the packages `entries` (the bundle order), each with the text of its entry module.
fn bundle(entries: &[(&str, &str)]) -> Bundle {
    Bundle {
        modules: entries
            .iter()
            .map(|(package, code)| BundleModule { name: format!("server/{package}.js"), code: (*code).to_string(), map: None })
            .collect(),
        packages: entries
            .iter()
            .map(|(package, _)| BundlePackage { package: name(package), entry: format!("server/{package}.js") })
            .collect(),
        access: PackageAccess::new(entries.iter().map(|(package, _)| (name(package), ferrobase_data::Peers::default())).collect()),
        build_id: "seed".to_string(),
    }
}

const REGISTER: &str = "import { __registerSeed } from 'ferrobase:server'\n";

/// The table of the load of `bundle`, or the error of the load or of the check.
fn table(bundle: &Bundle) -> Result<Registrations, LoadError> {
    let (_runtime, raw) = RuntimeThread::start(bundle, &RuntimeSettings::default())?;
    Registrations::check(raw, &Schema::default(), &bundle.access)
}

/// L1: each package registers its seed, a second one of a package is `seed_twice`, and a seed that is no function throws.
#[test]
fn a_seed_registers_by_package() {
    let one = format!("{REGISTER}__registerSeed(async () => {{}})\n");
    let both = bundle(&[("demo", &one), ("extra", &one)]);
    let registrations = table(&both).unwrap_or_else(|error| panic!("the load failed: {error}"));
    let demo = registrations.seeds.get(&name("demo")).copied();
    let extra = registrations.seeds.get(&name("extra")).copied();
    assert_eq!(registrations.seeds.len(), 2, "{:?}", registrations.seeds);
    assert!(demo.is_some() && extra.is_some() && demo != extra, "{demo:?} {extra:?}");

    let twice = format!("{REGISTER}__registerSeed(async () => {{}})\n__registerSeed(async () => {{}})\n");
    match table(&bundle(&[("demo", &twice)])) {
        Err(LoadError::Registration { code, message, .. }) => {
            assert_eq!(code, "seed_twice");
            assert!(message.contains("demo"), "{message}");
        }
        other => panic!("a second seed must be refused with seed_twice: {other:?}"),
    }

    // The package of a registration is the one that loads the code: a name that the call gives is not read, and a package
    // that registers nothing has no seed.
    let named = format!("{REGISTER}__registerSeed(async () => {{}}, 'extra')\n");
    let loaded = table(&bundle(&[("demo", &named), ("extra", "export {}\n")])).unwrap_or_else(|error| panic!("the load failed: {error}"));
    let owners: Vec<&PackageName> = loaded.seeds.keys().collect();
    assert_eq!(owners, [&name("demo")], "{:?}", loaded.seeds);

    let not_a_function = format!("{REGISTER}__registerSeed(3)\n");
    match table(&bundle(&[("demo", &not_a_function)])) {
        Err(error) => assert!(error.to_string().contains("TypeError"), "{error}"),
        Ok(table) => panic!("a seed that is no function must fail the load: {:?}", table.seeds),
    }
}
