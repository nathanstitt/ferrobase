//! Unit tests of the importer rule of the module family (plan 4e, Task 7: fact C5's virtual importer rule for
//! `\0ferrobase:packages` and its help modules).
use super::*;

fn ids() -> PackageIds {
    let package = |help: Option<&str>, settings: &[(&str, &str)]| ModulePackage {
        dir: PathBuf::from("/app/packages/x"),
        companion: false,
        help: help.map(String::from),
        settings: settings.iter().map(|(id, component)| ((*id).to_string(), (*component).to_string())).collect(),
    };
    PackageIds {
        packages: [
            ("notes".to_string(), package(Some("docs/help"), &[("general", "settings/general")])),
            ("extra".to_string(), package(Some("help"), &[])),
        ]
        .into_iter()
        .collect(),
        help: ["notes/start".to_string(), "extra/intro".to_string()].into_iter().collect(),
    }
}

/// The request of a file: the list imports a settings component, the help module `notes/start` an image.
fn file(package: &str, path: &str, setting: Option<&str>) -> Option<Step> {
    let importer = if setting.is_some() { "ferrobase:packages" } else { "ferrobase:packages/help/notes/start" };
    Some(Step::File(FileRequest {
        importer: importer.into(),
        package: package.into(),
        path: path.into(),
        dir: PathBuf::from("/app/packages/x"),
        companion: false,
        setting: setting.map(String::from),
    }))
}

fn refused(step: Option<Step>) -> bool {
    matches!(step, Some(Step::Refused(_)))
}

#[test]
fn the_list_imports_settings_components_and_help_modules() {
    let ids = ids();
    let list = PACKAGES_RESOLVED;
    assert_eq!(ids.step(list, "ferrobase:packages/file/notes/settings/general"), file("notes", "settings/general", Some("general")));
    assert_eq!(ids.step(list, "ferrobase:packages/help/notes/start"), Some(Step::Id("\0ferrobase:packages/help/notes/start".into())));
    assert_eq!(ids.step(list, "ferrobase:packages/help/notes/none"), Some(Step::Unknown));
    for bad in [
        "ferrobase:packages/file/notes/settings/other",
        "ferrobase:packages/file/notes/server/index",
        "ferrobase:packages/file/notes/docs/help/images/a.png",
        "ferrobase:packages/file/none/settings/general",
        "ferrobase:packages/file/notes/settings/../settings/general",
        "./x",
        "react",
        "ferrobase:server",
        "ferrobase:packages",
    ] {
        assert!(refused(ids.step(list, bad)), "{bad}");
    }
}

#[test]
fn a_help_module_imports_only_images_below_its_own_help_directory() {
    let ids = ids();
    let help = "\0ferrobase:packages/help/notes/start";
    assert_eq!(ids.step(help, "ferrobase:packages/file/notes/docs/help/images/a.png"), file("notes", "docs/help/images/a.png", None));
    assert_eq!(ids.step(help, "ferrobase:packages/file/notes/docs/help/a.JPG"), file("notes", "docs/help/a.JPG", None));
    for bad in [
        "ferrobase:packages/file/notes/settings/general",
        "ferrobase:packages/file/notes/docs/help/start.md",
        "ferrobase:packages/file/notes/docs/helpx/a.png",
        "ferrobase:packages/file/notes/docs/help/../a.png",
        "ferrobase:packages/file/notes/docs/help/./a.png",
        "ferrobase:packages/file/extra/help/a.png",
        "ferrobase:packages/help/notes/start",
        "ferrobase:packages",
        "./a.png",
    ] {
        assert!(refused(ids.step(help, bad)), "{bad}");
    }
}

#[test]
fn other_code_imports_the_list_and_help_modules_but_no_file_id() {
    let ids = ids();
    let app = "/app/app/index.tsx";
    assert_eq!(ids.step(app, "ferrobase:packages"), Some(Step::Id(PACKAGES_RESOLVED.into())));
    assert_eq!(ids.step(app, "ferrobase:packages/help/extra/intro"), Some(Step::Id("\0ferrobase:packages/help/extra/intro".into())));
    assert_eq!(ids.step(app, "ferrobase:packages/help/extra/none"), Some(Step::Unknown));
    assert!(refused(ids.step(app, "ferrobase:packages/file/notes/settings/general")));
    assert_eq!(ids.step(app, "react"), None);
    assert_eq!(ids.step("\0other", "x"), None);
}

/// The dev page names the proxy of a help module with the escape `\0`; only that form of a help id is mapped.
#[test]
fn the_lazy_id_of_a_help_module_is_read_from_its_literal() {
    assert_eq!(
        lazy_virtual_id("\\0ferrobase:packages/help/notes/start?rolldown-lazy=1").as_deref(),
        Some("\0ferrobase:packages/help/notes/start?rolldown-lazy=1")
    );
    assert_eq!(lazy_virtual_id("\\0ferrobase:packages?rolldown-lazy=1").as_deref(), Some("\0ferrobase:packages?rolldown-lazy=1"));
    for other in [
        "\\0ferrobase:packagesx?rolldown-lazy=1",
        "\\0ferrobase:packages/file/notes/a.png?rolldown-lazy=1",
        "\\0ferrobase:packages/help/notes/start",
        "\\0ferrobase:packages/help/notes/../x?rolldown-lazy=1",
        "\\0ferrobase:packages/help/notes/a\\\"b?rolldown-lazy=1",
        "\\0other/help/x?rolldown-lazy=1",
        "/app/x.tsx?rolldown-lazy=1",
    ] {
        assert_eq!(lazy_virtual_id(other), None, "{other}");
    }
}

/// Final pass (Task 7): the cross-package refusal of a help image names the help module that imports it, and the
/// refusal of the settings component names `ferrobase:packages`. Twin: an image of the package's own help directory
/// passes.
#[test]
fn a_cross_package_refusal_names_the_importing_module() {
    let app = ferrobase_testlog::private_tempdir();
    let root = app.path().canonicalize().unwrap();
    for file in ["packages/notes/help/a.png", "packages/extra/help/b.png", "packages/extra/x.tsx"] {
        std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        std::fs::write(root.join(file), "x").unwrap();
    }
    let package = |name: &str| ClientPackage {
        name: name.into(),
        version: "1.0.0".into(),
        dir: root.join("packages").join(name),
        companion: None,
        companion_missing: None,
        routes: None,
        nav: None,
        settings: Vec::new(),
        help: Some("help".into()),
        native_modules: Vec::new(),
        schema: None,
        required_peers: Vec::new(),
        optional_peers: Vec::new(),
        slot_types: BTreeMap::new(),
        slots: Vec::new(),
        help_tokens: BTreeMap::new(),
        config_bools: Vec::new(),
    };
    let owners = ClientOwners::new(&root, &[package("notes"), package("extra")]).unwrap();
    let ids = ids();
    let request = |importer: &str, setting: Option<&str>| FileRequest {
        importer: importer.into(),
        package: "notes".into(),
        path: "help/a.png".into(),
        dir: root.join("packages/notes"),
        companion: false,
        setting: setting.map(String::from),
    };
    let help = request("ferrobase:packages/help/notes/start", None);
    let target = root.join("packages/extra/help/b.png").display().to_string();
    let Err(FileRefusal::Cross(error)) = ids.check(&root, &owners, &help, &target) else { panic!("the image of extra passed") };
    assert!(error.to_string().contains(": ferrobase:packages/help/notes/start (package notes) imports"), "{error}");
    let list = request("ferrobase:packages", Some("general"));
    let target = root.join("packages/extra/x.tsx").display().to_string();
    let Err(FileRefusal::Cross(error)) = ids.check(&root, &owners, &list, &target) else { panic!("the file of extra passed") };
    assert!(error.to_string().contains(": ferrobase:packages (package notes) imports"), "{error}");
    let own = root.join("packages/notes/help/a.png").display().to_string();
    assert!(ids.check(&root, &owners, &help, &own).is_ok());
}

#[test]
fn a_lazy_proxy_imports_the_module_that_it_stands_for() {
    let ids = ids();
    let help = "\0ferrobase:packages/help/notes/start";
    assert_eq!(ids.step(&format!("{help}{LAZY_PROXY_QUERY}"), help), Some(Step::Id(help.into())));
    let list = format!("{PACKAGES_RESOLVED}{LAZY_PROXY_QUERY}");
    assert_eq!(ids.step(&list, PACKAGES_RESOLVED), Some(Step::Id(PACKAGES_RESOLVED.into())));
    let unknown = "\0ferrobase:packages/help/notes/none";
    assert_eq!(ids.step(&format!("{unknown}{LAZY_PROXY_QUERY}"), unknown), None);
}
