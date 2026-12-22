//! A copy of the native e2e fixture for the tests of the native dev build (`native_dev_facts.rs`, `native_dev.rs`).
use std::path::{Path, PathBuf};

use ferrobase_build::{BuildEnv, CompileWatch, NativeDevOptions, Platform, ReactCompiler};

/// The root of the repository.
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// `e2e-native/fixture`, with its `node_modules`.
pub fn fixture() -> PathBuf {
    let fixture = repo().join("e2e-native/fixture");
    assert!(
        fixture.join("node_modules").is_dir(),
        "the native fixture has no node_modules; run `pnpm install --frozen-lockfile` in e2e-native/fixture/"
    );
    fixture
}

/// Makes `to/node_modules` a directory with a link to each package of the fixture's `node_modules`, and a copy of
/// `uniwind` (with its own `node_modules` as a link): uniwind's build code reads `uniwind/uniwind.css`, and the read
/// rule grants only a file inside the app.
fn link_node_modules(fixture: &Path, to: &Path) {
    let modules = to.join("node_modules");
    std::fs::create_dir(&modules).unwrap();
    for entry in std::fs::read_dir(fixture.join("node_modules")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != "uniwind" {
            std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name())).unwrap();
        }
    }
    let uniwind = fixture.join("node_modules/uniwind");
    for entry in walkdir::WalkDir::new(&uniwind).into_iter().filter_entry(|entry| entry.path() != uniwind.join("node_modules")) {
        let entry = entry.unwrap();
        let target = modules.join("uniwind").join(entry.path().strip_prefix(&uniwind).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
    std::os::unix::fs::symlink(uniwind.join("node_modules"), modules.join("uniwind/node_modules")).unwrap();
}

/// A copy of the native e2e fixture (no `node_modules`, no native projects) in a temporary directory, by its canonical
/// path, with the packages of the fixture's `node_modules` (`link_node_modules`).
pub struct App {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
}

impl App {
    pub fn new() -> Self {
        let fixture = fixture();
        let dir = ferrobase_testlog::private_tempdir();
        for entry in walkdir::WalkDir::new(&fixture).into_iter().filter_entry(|entry| {
            let relative = entry.path().strip_prefix(&fixture).unwrap();
            !matches!(
                relative.components().next().map(|c| c.as_os_str().to_string_lossy()).as_deref(),
                Some("node_modules" | "ios" | "android")
            )
        }) {
            let entry = entry.unwrap();
            let target = dir.path().join(entry.path().strip_prefix(&fixture).unwrap());
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&target).unwrap();
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
        link_node_modules(&fixture, dir.path());
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }

    pub fn write(&self, relative: &str, text: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    pub fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.root.join(relative)).unwrap()
    }
}

/// The options of a native dev build of `platform`: no Fast Refresh, no maps, no cache, React Compiler by the app.
pub fn options(platform: Platform) -> NativeDevOptions {
    NativeDevOptions {
        platform,
        env: BuildEnv::new(),
        fast_refresh: false,
        react_compiler: ReactCompiler::FromApp,
        cache: None,
        maps: false,
        watch: CompileWatch::default(),
        engine: 1,
    }
}
