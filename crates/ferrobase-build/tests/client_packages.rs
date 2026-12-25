//! The client packages that a build reads from its watch (plan 4e, Task 2).
use std::{collections::BTreeMap, path::PathBuf};

use ferrobase_build::{ClientNav, ClientPackage, CompileWatch};

fn package(name: &str) -> ClientPackage {
    ClientPackage {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        dir: PathBuf::from(format!("app/packages/{name}")),
        companion: None,
        companion_missing: None,
        routes: None,
        public_routes: None,
        nav: None,
        settings: Vec::new(),
        help: None,
        native_modules: Vec::new(),
        schema: None,
        required_peers: Vec::new(),
        optional_peers: Vec::new(),
        absent_optional_peers: Vec::new(),
        slot_types: BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: BTreeMap::new(),
        config_bools: Vec::new(),
    }
}

#[test]
fn the_watch_carries_the_client_packages() {
    let watch = CompileWatch::default();
    assert!(watch.client_packages().is_empty());

    let packages = vec![package("extra"), package("notes")];
    let watch = watch.with_client_packages(packages.clone());
    let clone = watch.clone();
    assert_eq!(clone.client_packages(), packages);

    // The clone is the same watch: one value.
    clone.set_client_packages(Vec::new());
    assert!(watch.client_packages().is_empty());
}

#[test]
fn a_package_with_client_parts_is_one_with_routes_nav_settings_or_help() {
    let mut native_only = package("keys");
    native_only.native_modules = vec!["react-native-keychain".to_string()];
    assert!(!native_only.has_client_parts());

    let mut with_nav = package("notes");
    with_nav.nav = Some(ClientNav { label: "Notes".to_string(), icon: "notebook".to_string(), order: 10 });
    assert!(with_nav.has_client_parts());

    let mut with_routes = package("a");
    with_routes.routes = Some("routes".to_string());
    assert!(with_routes.has_client_parts());

    let mut with_help = package("b");
    with_help.help = Some("help".to_string());
    assert!(with_help.has_client_parts());

    let mut with_settings = package("c");
    with_settings.settings = vec![ferrobase_build::ClientSettings {
        id: "general".to_string(),
        label: "General".to_string(),
        component: "settings/general".to_string(),
    }];
    assert!(with_settings.has_client_parts());
}
