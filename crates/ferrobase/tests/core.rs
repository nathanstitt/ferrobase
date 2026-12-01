//! The checked-in files that the binary embeds or serves: the compiled core schema and the core
//! migrations, and the example's generated migration. Each must equal what the source and the
//! generator give now (a released core migration is compared with what the generator gives from the
//! files before it). Set `FERROBASE_BLESS=1` to write them again; review the diff by eye.
use std::path::Path;

use ferrobase_data::{PackageName, Schema};
use ferrobase_migrate::{Decisions, MigrationFile, PackageMigrations, Shape, compare, generate, read_shape, render, up, wanted_shape};

const CORE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/core");
const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");

fn bless() -> bool {
    std::env::var_os("FERROBASE_BLESS").is_some()
}

/// Asserts that the file at `path` holds `text`, or writes it when blessing.
fn assert_file(path: &Path, text: &str, refresh: &str) {
    if bless() {
        std::fs::write(path, text).expect("write");
        return;
    }
    let found = std::fs::read_to_string(path).unwrap_or_default();
    assert!(found == text, "{} is not what the generator gives now; {refresh}\n--- now:\n{text}", path.display());
}

fn generated_from_nothing(schema: &Schema, package: &PackageName) -> String {
    let migration = generate(&Shape::default(), schema, package, &Decisions::default()).expect("generate").expect("a migration");
    render(&migration)
}

#[tokio::test]
async fn core_schema_ts_evaluates_to_the_checked_in_compiled_schema() {
    // The core is not in an app: the builder resolves through the example's node_modules.
    let bundle = ferrobase_build::build_schema_bundle_at(&Path::new(CORE).join("schema.ts"), Path::new(EXAMPLE)).await.expect("bundle");
    let compiled = ferrobase_js::evaluate_pure(&bundle, ferrobase_js::LOAD_LIMIT).expect("evaluate");
    let now: serde_json::Value = serde_json::from_str(&compiled).expect("json");
    let path = Path::new(CORE).join("schema.compiled.json");
    if bless() {
        std::fs::write(&path, format!("{}\n", serde_json::to_string_pretty(&now).expect("pretty"))).expect("write");
        return;
    }
    let checked_in: serde_json::Value = serde_json::from_str(ferrobase::core_package::COMPILED_SCHEMA).expect("checked-in json");
    assert!(
        checked_in == now,
        "crates/ferrobase/core/schema.compiled.json is not what core/schema.ts gives; refresh it with `ferrobase schema print --core > crates/ferrobase/core/schema.compiled.json`\n--- now:\n{compiled}"
    );
}

#[test]
fn the_core_schema_has_users_with_a_role_that_a_user_reads_alone_and_no_client_writes() {
    let schema = ferrobase::core_package::schema().expect("valid");
    let users = &schema.collections[&ferrobase_data::CollectionName::parse("users").expect("name")];
    assert_eq!(users.fields.keys().collect::<Vec<_>>(), ["id", "role"]);
    let role = &users.fields["role"];
    assert!(role.required, "a role is never null");
    assert_eq!(role.default, Some(ferrobase_data::Value::Text("member".into())));
    assert!(users.rules.read.is_some());
    assert!(users.rules.create.is_none() && users.rules.update.is_none() && users.rules.delete.is_none());
}

/// The core migrations, in order, as the binary embeds them.
fn core_files() -> Vec<MigrationFile> {
    ferrobase::core_package::migrations().files
}

/// The shape that the first `count` core migrations make, through the runner.
fn shape_after(count: usize) -> Shape {
    let mut conn = rusqlite::Connection::open_in_memory().expect("database");
    let first = PackageMigrations { package: PackageName::core(), files: core_files().into_iter().take(count).collect() };
    up(&mut conn, &[first]).expect("the core migrations run");
    read_shape(&conn).expect("shape")
}

/// A core migration is history once it is released: `0001_users.sql` was written from the core schema
/// of its time and is never written again. Each later file is checked step by step: the generator,
/// given the shape that the files before it make, writes exactly that file for the current schema.
/// The last file is the one that `FERROBASE_BLESS=1` writes; an older file is compared only.
#[test]
fn each_core_migration_after_the_first_is_what_the_generator_gives_from_the_files_before_it() {
    let schema = ferrobase::core_package::schema().expect("valid");
    let files = core_files();
    assert_eq!(files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(), ["0001_users.sql", "0002_role.sql"]);
    let before_last = shape_after(files.len() - 1);
    let migration = generate(&before_last, &schema, &PackageName::core(), &Decisions::default()).expect("generate");
    let text = migration.map(|migration| render(&migration)).unwrap_or_default();
    let refresh = "run the tests with FERROBASE_BLESS=1 to write it again";
    assert_file(&Path::new(CORE).join("migrations/0002_role.sql"), &text, refresh);
}

#[test]
fn the_core_migrations_make_the_tables_that_the_core_schema_wants() {
    let schema = ferrobase::core_package::schema().expect("valid");
    let made = shape_after(core_files().len());
    let wanted = wanted_shape(&schema).expect("wanted shape");
    let differences = compare(&made.for_package(&schema, &PackageName::core()), &wanted.for_package(&schema, &PackageName::core()));
    assert!(differences.is_empty(), "{differences:?}");
}

#[tokio::test]
async fn the_example_migration_is_what_the_generator_gives() {
    let schema = ferrobase::load_schema(Path::new(EXAMPLE)).await.expect("schema");
    let text = generated_from_nothing(&schema, &PackageName::parse("notes").expect("package"));
    let refresh = "run the tests with FERROBASE_BLESS=1 to write it again (tests/migrate.rs checks that `ferrobase migrate generate` writes the same bytes)";
    assert_file(&Path::new(EXAMPLE).join("packages/notes/migrations/0001_init.sql"), &text, refresh);
}

#[test]
fn the_core_schema_of_the_sync_test_server_is_the_core_schema() {
    let test_server: serde_json::Value = serde_json::from_str(ferrobase_sync::test_support::CORE_SCHEMA).expect("json");
    let core: serde_json::Value = serde_json::from_str(ferrobase::core_package::COMPILED_SCHEMA).expect("json");
    assert_eq!(test_server, core);
}
