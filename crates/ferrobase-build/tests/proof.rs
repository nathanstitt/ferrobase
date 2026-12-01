//! The proof app: a generated One app, built in process. The generator is deterministic; a 12-route app
//! builds, builds again to the same bytes, passes `read_manifest`, and holds no server code, no native
//! file and no private value. The browser tests (`e2e/generated-app.spec.ts`) serve the same app.
#[path = "support/generate_app.rs"]
mod generate_app;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use generate_app::{KIND_ROUTES, Spec, app_files, generate_app as write_app, link_node_modules};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every file under `dir`, by relative path.
fn read_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect()
}

/// The pages of the generated files: no layouts, no `+not-found`, no `.native` files.
fn page_count(spec: &Spec) -> usize {
    app_files(spec)
        .iter()
        .filter(|(p, _)| p.starts_with("app/") && p.ends_with(".tsx"))
        .filter(|(p, _)| {
            let name = p.rsplit('/').next().unwrap();
            !name.starts_with("_layout") && !name.starts_with("+not-found") && !name.ends_with(".native.tsx") && !name.ends_with(".web.tsx")
        })
        .count()
}

#[test]
fn the_same_seed_and_count_give_the_same_bytes_and_another_seed_does_not() {
    let spec = Spec { routes: 40, seed: 7 };
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    write_app(first.path(), &spec).unwrap();
    write_app(second.path(), &spec).unwrap();
    let tree = read_tree(first.path());
    assert_eq!(tree, read_tree(second.path()));
    assert_eq!(tree.len(), app_files(&spec).len());
    let other = tempfile::tempdir().unwrap();
    write_app(other.path(), &Spec { routes: 40, seed: 8 }).unwrap();
    assert_ne!(tree, read_tree(other.path()));
}

#[test]
fn the_app_has_the_asked_number_of_routes_and_every_kind() {
    for routes in [KIND_ROUTES, 13, 25, 300] {
        let spec = Spec { routes, seed: 1 };
        // `platform.tsx` is a page; its `.web` and `.native` files are the same route.
        assert_eq!(page_count(&spec), routes, "{routes} routes");
    }
    let files: Vec<String> = app_files(&Spec { routes: 300, seed: 1 }).into_iter().map(|(p, _)| p).collect();
    let has = |part: &str| files.iter().any(|p| p.contains(part));
    for part in [
        "app/_layout.tsx",
        "app/+not-found.tsx",
        "/(info)/",
        "app/users/_layout.tsx",
        "app/users/[id].tsx",
        "[...rest].tsx",
        "app/platform.web.tsx",
        "app/platform.native.tsx",
        "lib/components/c19.tsx",
        "lib/m09.ts",
        "public/hello.txt",
        "lib/media/fixture.woff2",
        "packages/notes/schema.ts",
        "app/(g3)/section-",
        "/[id].tsx",
        ".env",
        "global.css",
    ] {
        assert!(has(part), "no file has {part}");
    }
    assert_eq!(files.iter().filter(|p| p.starts_with("lib/components/c")).count(), generate_app::COMPONENTS);
    assert!(files.iter().filter(|p| p.ends_with("/_layout.tsx")).count() > 20);
}

#[test]
#[should_panic(expected = "at least 12 routes")]
fn fewer_routes_than_kinds_is_refused() {
    let _ = app_files(&Spec { routes: 11, seed: 1 });
}

/// Builds the generated app twice, into two output directories.
async fn build_twice(routes: usize) -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
    let work = tempfile::tempdir().unwrap();
    let app = work.path().join("app");
    write_app(&app, &Spec { routes, seed: 3 }).unwrap();
    link_node_modules(&app, &repo_root()).unwrap();
    let options = ferrobase_build::BuildOptions {
        minify: true,
        env: BTreeMap::from([("FERROBASE_PUBLIC_BUILD_TAG".to_string(), "from-the-options".to_string())]),
        ..Default::default()
    };
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    ferrobase_build::build_web(&app, first.path(), &options).await.unwrap();
    ferrobase_build::build_web(&app, second.path(), &options).await.unwrap();
    (work, first, second)
}

#[tokio::test]
async fn a_12_route_app_builds_to_the_same_bytes_with_a_manifest_that_verifies() {
    let (_work, first, second) = build_twice(KIND_ROUTES).await;
    let tree = read_tree(first.path());
    assert_eq!(tree, read_tree(second.path()));
    let manifest = ferrobase_build::read_manifest(first.path()).unwrap();
    // 12 pages, 3 layouts (root, users, docs), the not-found route: each has a chunk.
    for key in ["/index", "/users/[id]", "/docs/[slug]", "/files/[...rest]", "/platform", "/_layout", "/users/_layout", "/+not-found"] {
        assert!(manifest.routes.contains_key(key), "{key} is not in {:?}", manifest.routes.keys().collect::<Vec<_>>());
    }
    assert_eq!(manifest.styles.len(), 1);
    let all: String = tree.values().map(|b| String::from_utf8_lossy(b).into_owned()).collect::<Vec<_>>().join("\n");
    assert!(all.contains("MARKER_PLATFORM_WEB"));
    for absent in ["MARKER_PLATFORM_NATIVE", "MARKER_SERVER_ONLY", generate_app::PRIVATE_PREFIX] {
        assert!(!all.contains(absent), "{absent} is in the output");
    }
    assert!(all.contains("from-the-options"));
}

#[tokio::test]
async fn two_directories_with_different_names_give_the_same_bytes_when_package_json_has_no_name() {
    let mut trees = Vec::new();
    for name in ["first-directory", "another-name-2"] {
        let work = tempfile::tempdir().unwrap();
        let app = work.path().join(name);
        write_app(&app, &Spec { routes: KIND_ROUTES, seed: 3 }).unwrap();
        // The generated package.json has a name only to list uniwind: drop the name.
        let text = std::fs::read_to_string(app.join("package.json")).unwrap().replace("\"name\": \"generated-app\",", "");
        std::fs::write(app.join("package.json"), text).unwrap();
        // A page that reads the name, as One's runtime does.
        std::fs::write(app.join("app/name.tsx"), "export default function Name() { return String(process.env.ONE_APP_NAME) }\n").unwrap();
        link_node_modules(&app, &repo_root()).unwrap();
        let out = tempfile::tempdir().unwrap();
        let options = ferrobase_build::BuildOptions { minify: true, ..Default::default() };
        ferrobase_build::build_web(&app, out.path(), &options).await.unwrap();
        let tree = read_tree(out.path());
        assert!(tree.values().any(|b| b.windows(3).any(|w| w == b"app")), "the name is in the output");
        trees.push(tree);
    }
    assert_eq!(trees[0], trees[1]);
}
