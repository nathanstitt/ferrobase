//! The checked-in files that the binary embeds or serves: the compiled core schema and the core
//! migrations, and the example's generated migrations. The last migration of core and of the example
//! must equal what the generator gives now from the shape that the files before it make; an older
//! file is released history and is not written again. Set `FERROBASE_BLESS=1` to write the last
//! files again; review the diff by eye.
//!
//! It also holds the rules of the core `users` collection (spec 1c, section 5.1) on a real database.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use ferrobase_data::{
    CollectionName, Database, Expr, FieldType, Op, Options, PackageName, Row, RowRule, Scalar, Schema, User, Value, test_id,
};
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

/// The file that the generator writes for `package` from `shape`, or "" when it sees no change.
fn generated_from(shape: &Shape, schema: &Schema, package: &PackageName) -> String {
    let migration = generate(shape, schema, package, &Decisions::default()).expect("generate");
    migration.map(|migration| render(&migration)).unwrap_or_default()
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

/// The fields of `users` whose read rule is "the user, or a manager" (spec 5.1).
const PRIVATE_FIELDS: [&str; 6] = ["role", "email", "username", "email_verified", "disabled", "superuser"];

fn roles(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

fn users_name() -> CollectionName {
    CollectionName::parse("users").expect("name")
}

/// The read rule of a private field with `roles` (a JSON list) as the manager roles.
fn private_rule(roles: &str) -> Expr {
    serde_json::from_str(&format!(r#"{{"_or":[{{"id":{{"_eq":{{"_user":"id"}}}}}},{{"_user":{{"role":{{"_in":{roles}}}}}}}]}}"#))
        .expect("rule")
}

#[test]
fn the_core_schema_has_users_with_the_auth_fields_that_no_client_writes() {
    let schema = ferrobase::core_package::schema(&roles(&["owner", "admin"])).expect("valid");
    let users = &schema.collections[&users_name()];
    let names: BTreeSet<&str> = users.fields.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = ["id", "name", "role", "email", "username", "email_verified", "disabled", "superuser"].into();
    assert_eq!(names, expected);
    let field = |name: &str| &users.fields[name];
    assert!(field("name").required && field("name").read.is_none(), "each signed-in user reads the name");
    assert_eq!(field("name").default, Some(Value::Text(String::new())));
    assert!(field("id").read.is_none());
    assert!(field("role").required, "a role is never null");
    assert_eq!(field("role").default, Some(Value::Text("member".into())));
    for name in ["email", "username"] {
        assert!(field(name).nullable(), "{name} can be null");
        assert_eq!(field(name).field_type, FieldType::Text, "{name}");
    }
    for name in ["email_verified", "disabled", "superuser"] {
        assert_eq!((field(name).field_type.clone(), field(name).required), (FieldType::Bool, true), "{name}");
        assert_eq!(field(name).default, Some(Value::Bool(false)), "{name}");
    }
    for name in PRIVATE_FIELDS {
        assert_eq!(field(name).read, Some(private_rule(r#"["owner","admin"]"#)), "{name}");
        assert!(field(name).write.is_none(), "{name}");
    }
    // Each signed-in user reads each row; no client creates, changes or deletes one.
    assert_eq!(users.rules.read, Some(RowRule::Pure(Expr::And(vec![]))));
    assert!(users.rules.create.is_none() && users.rules.update.is_none() && users.rules.delete.is_none());
    assert!(users.indexes.is_empty(), "a field with a read rule cannot be in a unique index");
}

#[test]
fn manager_roles_fill_the_marker() {
    use ferrobase::core_package::{COMPILED_SCHEMA, MANAGER_ROLES_MARKER, compiled_schema, fill_manager_roles, schema};
    assert_eq!(MANAGER_ROLES_MARKER, "$managerRoles");
    assert_eq!(COMPILED_SCHEMA.matches(MANAGER_ROLES_MARKER).count(), PRIVATE_FIELDS.len(), "one marker in each private field's rule");
    let filled = compiled_schema(&roles(&["owner", "admin"])).expect("filled");
    assert!(!filled.contains(MANAGER_ROLES_MARKER), "{filled}");
    let users = &schema(&roles(&["owner", "admin"])).expect("valid").collections[&users_name()];
    for name in PRIVATE_FIELDS {
        assert_eq!(users.fields[name].read, Some(private_rule(r#"["owner","admin"]"#)), "{name}");
    }
    // No manager roles: the second part of each rule is false.
    let users = &schema(&[]).expect("valid").collections[&users_name()];
    for name in PRIVATE_FIELDS {
        assert_eq!(users.fields[name].read, Some(private_rule("[]")), "{name}");
    }
    // A compiled text with no marker, or with the marker in another place, stops the start.
    let refused = |text: &str| fill_manager_roles(text, &roles(&["owner"])).expect_err("refused").to_string();
    let with_role = |role: &str| {
        format!(
            r#"{{"formatVersion":6,"collections":{{"users":{{"fields":{{"role":{role}}},"indexes":[],"rules":{{"read":{{}},"create":null,"update":null,"delete":null}}}}}}}}"#
        )
    };
    let field = r#"{"type":"text","required":true,"default":"member""#;
    let no_marker = with_role(&format!(r#"{field},"read":{{"id":{{"_eq":{{"_user":"id"}}}}}}}}"#));
    let error = refused(&no_marker);
    assert!(error.contains(MANAGER_ROLES_MARKER), "{error}");
    let as_default = with_role(r#"{"type":"text","required":true,"default":"$managerRoles"}"#);
    let on_a_field = with_role(&format!(r#"{field},"read":{{"role":{{"_in":["$managerRoles"]}}}}}}"#));
    let on_the_user_id = with_role(&format!(r#"{field},"read":{{"_user":{{"id":{{"_in":["$managerRoles"]}}}}}}}}"#));
    let with_another_role = with_role(&format!(r#"{field},"read":{{"_user":{{"role":{{"_in":["$managerRoles","x"]}}}}}}}}"#));
    for text in [&as_default, &on_a_field, &on_the_user_id, &with_another_role] {
        let error = refused(text);
        assert!(error.contains(MANAGER_ROLES_MARKER) && error.contains("users"), "{text}: {error}");
    }
    // The positive control: the marker in its place is filled.
    let in_place = with_role(&format!(r#"{field},"read":{{"_user":{{"role":{{"_in":["$managerRoles"]}}}}}}}}"#));
    let filled = fill_manager_roles(&in_place, &roles(&["owner"])).expect("filled");
    assert!(filled.contains(r#"{"_in":["owner"]}"#) && !filled.contains(MANAGER_ROLES_MARKER), "{filled}");
}

/// A database with the core schema (manager roles `owner` and `admin`), the core migrations and four users:
/// `alice` and `bob` (members), `olga` (an owner: a manager) and `sam` (a superuser whose role is `member`).
fn users_database(dir: &Path) -> Database {
    let schema = ferrobase::core_package::schema(&roles(&["owner", "admin"])).expect("valid");
    let db = Database::open(dir, schema, Options::default()).expect("open");
    db.with_writer(|conn| up(conn, &[ferrobase::core_package::migrations()]).map(|_| ())).expect("writer").expect("migrations");
    db.with_writer(|conn| {
        let mut insert = conn.prepare("INSERT INTO users (id, name, role, email, username, superuser) VALUES (?, ?, ?, ?, ?, ?)")?;
        for (name, role, superuser) in
            [("alice", "member", false), ("bob", "member", false), ("olga", "owner", false), ("sam", "member", true)]
        {
            insert.execute(rusqlite::params![test_id(name), name, role, format!("{name}@example.com"), name, superuser])?;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .expect("writer")
    .expect("users");
    db
}

fn person(name: &str, role: &str) -> User {
    ferrobase_data::test_user(test_id(name), role)
}

/// The field names (but `_version`) of each row that `user` reads, by the row's user name.
fn visible_fields(db: &Database, user: &User, filter: Option<&Expr>) -> BTreeMap<String, BTreeSet<String>> {
    let names: BTreeMap<String, &str> = ["alice", "bob", "olga", "sam"].into_iter().map(|name| (test_id(name), name)).collect();
    let rows = db.query(user, &users_name(), filter).expect("query").rows;
    rows.into_iter()
        .map(|row| {
            let Some(Value::Text(id)) = row.get("id") else { panic!("a row with no id: {row:?}") };
            let name = names[id].to_string();
            (name, row.keys().filter(|key| *key != "_version").cloned().collect())
        })
        .collect()
}

#[test]
fn users_field_rules() {
    let dir = tempfile::tempdir().expect("dir");
    let db = users_database(dir.path());
    let all: BTreeSet<String> =
        ["id", "name", "role", "email", "username", "email_verified", "disabled", "superuser"].map(String::from).into();
    let public: BTreeSet<String> = ["id", "name"].map(String::from).into();
    // A member reads each row: the own row whole, another user's `id` and `name` only.
    let seen = visible_fields(&db, &person("alice", "member"), None);
    assert_eq!(seen.keys().map(String::as_str).collect::<Vec<_>>(), ["alice", "bob", "olga", "sam"]);
    for (name, fields) in &seen {
        assert_eq!(fields, if name == "alice" { &all } else { &public }, "{name}");
    }
    // A manager reads each field of each row.
    let seen = visible_fields(&db, &person("olga", "owner"), None);
    assert_eq!(seen.len(), 4);
    assert!(seen.values().all(|fields| *fields == all), "{seen:?}");
    // A superuser whose role is no manager role reads as a member (route R39 is the superuser's path).
    let seen = visible_fields(&db, &person("sam", "member"), None);
    assert_eq!((&seen["sam"], &seen["bob"]), (&all, &public));
    // A member's filter on `email` sees another user's email as null.
    let email_is =
        |name: &str| Expr::Eq(Box::new(Expr::Field("email".into())), Box::new(Expr::Value(Scalar::Text(format!("{name}@example.com")))));
    let matched = |user: &User, filter: &Expr| visible_fields(&db, user, Some(filter)).into_keys().collect::<Vec<_>>();
    assert!(matched(&person("alice", "member"), &email_is("bob")).is_empty());
    assert_eq!(matched(&person("alice", "member"), &email_is("alice")), ["alice"], "the positive control: the own email matches");
    assert_eq!(matched(&person("olga", "owner"), &email_is("bob")), ["bob"], "the positive control: a manager's filter reads it");
    let email_is_null = Expr::IsNull(Box::new(Expr::Field("email".into())));
    assert_eq!(matched(&person("alice", "member"), &email_is_null), ["bob", "olga", "sam"]);
}

#[test]
fn users_not_writable() {
    let dir = tempfile::tempdir().expect("dir");
    let db = users_database(dir.path());
    // `superuser` and `role` first (spec 28).
    let values = [
        ("superuser", Value::Bool(true)),
        ("role", Value::Text("owner".into())),
        ("name", Value::Text("x".into())),
        ("email", Value::Text("x@example.com".into())),
        ("username", Value::Text("x".into())),
        ("email_verified", Value::Bool(true)),
        ("disabled", Value::Bool(true)),
    ];
    let users = users_name();
    let mut tried = 0;
    for user in [person("alice", "member"), person("olga", "owner"), person("sam", "member")] {
        let own = user.id.to_string();
        for target in [own, test_id("bob")] {
            for (field, value) in &values {
                let set: Row = [((*field).to_string(), value.clone())].into();
                let op = Op::Update { collection: users.clone(), id: target.clone().into(), set };
                let error = db.write(&user, vec![op]).expect_err("refused");
                assert_eq!(error.code(), "rule_denied", "{field} of {target} by {}", user.id);
                tried += 1;
            }
            let error = db.write(&user, vec![Op::Delete { collection: users.clone(), id: target.clone().into() }]).expect_err("refused");
            assert_eq!(error.code(), "rule_denied", "a delete of {target} by {}", user.id);
        }
        let row: Row = [("id".to_string(), Value::Text(test_id("new"))), ("name".to_string(), Value::Text("new".into()))].into();
        let error = db.write(&user, vec![Op::Insert { collection: users.clone(), row }]).expect_err("refused");
        assert_eq!(error.code(), "rule_denied", "an insert by {}", user.id);
    }
    assert_eq!(tried, 3 * 2 * values.len());
    // Nothing changed: only sam is a superuser, and no name is `x`.
    let rows = db.query(&person("olga", "owner"), &users, None).expect("query").rows;
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(row["superuser"], Value::Bool(row["id"] == Value::Text(test_id("sam"))), "{row:?}");
        assert_ne!(row["name"], Value::Text("x".into()), "{row:?}");
    }
}

/// The core migrations, in order, as the binary embeds them.
fn core_files() -> Vec<MigrationFile> {
    ferrobase::core_package::migrations().files
}

/// The shape that the first `count` core migrations make, through the runner.
fn shape_after(count: usize) -> Shape {
    let mut conn = ferrobase_data::connection::open_in_memory().expect("database");
    let first =
        PackageMigrations { package: PackageName::core(), files: core_files().into_iter().take(count).collect(), private_tables: None };
    up(&mut conn, &[first]).expect("the core migrations run");
    read_shape(&conn).expect("shape")
}

/// A core migration is history once it is released: each file was written by the generator of its
/// time, from the shape that the files before it make, and is never written again. The last file is
/// checked: the generator of now, given the shape that the files before it make, writes exactly that
/// file for the current schema. `FERROBASE_BLESS=1` writes it.
#[test]
fn the_last_core_migration_is_what_the_generator_gives_from_the_files_before_it() {
    // The rules do not change the tables: any list of manager roles gives the same migration.
    let schema = ferrobase::core_package::schema(&[]).expect("valid");
    let files = core_files();
    assert_eq!(
        files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(),
        ["0001_users.sql", "0002_role.sql", "0003_seq.sql", "0004_users_auth.sql"]
    );
    let text = generated_from(&shape_after(files.len() - 1), &schema, &PackageName::core());
    let refresh = "run the tests with FERROBASE_BLESS=1 to write it again";
    assert_file(&Path::new(CORE).join("migrations/0004_users_auth.sql"), &text, refresh);
}

#[test]
fn the_users_auth_migration_of_core_adds_the_auth_columns() {
    let files = core_files();
    let file = files.iter().find(|file| file.name == "0004_users_auth.sql").expect("the core has 0004_users_auth.sql");
    let text = String::from_utf8_lossy(&file.bytes);
    for column in ["name", "email", "username", "email_verified", "disabled", "superuser"] {
        let added = format!(r#"ALTER TABLE "users" ADD COLUMN "{column}" "#);
        assert!(text.contains(&added), "{column}\n{text}");
    }
    // A rebuild of `users` would drop its triggers (fact B7); the up part only adds columns.
    let up_part = text.split("-- down").next().unwrap_or_default();
    assert!(!up_part.contains("_new_users"), "{text}");
}

#[test]
fn the_seq_migration_of_core_adds_the_column_and_its_index() {
    let text = ferrobase::core_package::MIGRATIONS[2].1;
    assert!(text.contains(r#"ALTER TABLE "users" ADD COLUMN "_seq" INTEGER NOT NULL DEFAULT 0;"#), "{text}");
    assert!(text.contains(r#"CREATE INDEX "ix_users:_seq" ON "users" ("_seq");"#), "{text}");
}

#[test]
fn the_core_migrations_make_the_tables_that_the_core_schema_wants() {
    let schema = ferrobase::core_package::schema(&[]).expect("valid");
    let made = shape_after(core_files().len());
    let wanted = wanted_shape(&schema).expect("wanted shape");
    let differences = compare(&made.for_package(&schema, &PackageName::core()), &wanted.for_package(&schema, &PackageName::core()));
    assert!(differences.is_empty(), "{differences:?}");
}

/// `0001_init.sql` to `0004_search.sql` of the example are released history; its last file,
/// `0005_author_note_count.sql` (plan 2 of part 3a, Task 8), is what the generator gives from the shape that core's
/// files and the files before it make.
#[tokio::test]
async fn the_last_example_migration_is_what_the_generator_gives_from_the_files_before_it() {
    let schema = ferrobase::load_schema(Path::new(EXAMPLE)).await.expect("schema");
    let package = PackageName::parse("notes").expect("package");
    let dir = Path::new(EXAMPLE).join("packages/notes/migrations");
    let notes = PackageMigrations::from_dir(package.clone(), &dir).expect("files");
    assert_eq!(
        notes.files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(),
        ["0001_init.sql", "0002_seq.sql", "0003_authors.sql", "0004_search.sql", "0005_author_note_count.sql"]
    );
    let mut conn = ferrobase_data::connection::open_in_memory().expect("database");
    let before = PackageMigrations { package: package.clone(), files: notes.files[..4].to_vec(), private_tables: None };
    up(&mut conn, &[ferrobase::core_package::migrations(), before]).expect("the migrations run");
    let text = generated_from(&read_shape(&conn).expect("shape"), &schema, &package);
    let refresh = "run the tests with FERROBASE_BLESS=1 to write it again (tests/migrate.rs checks that `ferrobase migrate generate` writes the same bytes)";
    assert_file(&dir.join("0005_author_note_count.sql"), &text, refresh);
}

#[test]
fn the_core_schema_of_the_sync_test_server_is_the_core_schema() {
    let test_server: serde_json::Value = serde_json::from_str(ferrobase_sync::test_support::CORE_SCHEMA).expect("json");
    let core: serde_json::Value = serde_json::from_str(ferrobase::core_package::COMPILED_SCHEMA).expect("json");
    assert_eq!(test_server, core);
}
