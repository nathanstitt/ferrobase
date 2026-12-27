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
    sync::{Arc, Mutex},
};

use ferrobase_data::{
    Authority, CollectionName, Commit, Database, Expr, FieldType, OldRow, Op, Options, PackageName, Row, RowRule, Scalar, Schema, User,
    Value, test_id,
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
    migration.map_or_default(|migration| render(&migration))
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
const PRIVATE_FIELDS: [&str; 7] = ["role", "email", "username", "email_verified", "disabled", "superuser", "demo_package"];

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
    let expected: BTreeSet<&str> =
        ["id", "name", "role", "email", "username", "email_verified", "disabled", "superuser", "deleted", "demo_package"].into();
    assert_eq!(names, expected);
    let field = |name: &str| &users.fields[name];
    assert!(field("name").required && field("name").read.is_none(), "each signed-in user reads the name");
    assert_eq!(field("name").default, Some(Value::Text(String::new())));
    assert!(field("id").read.is_none());
    assert!(field("role").required, "a role is never null");
    assert_eq!(field("role").default, Some(Value::Text("member".into())));
    for name in ["email", "username", "demo_package"] {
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
    // A plain index can hold `role`: only a unique index refuses a field with a read rule.
    assert_eq!(users.indexes, [ferrobase_data::Index { fields: vec!["role".into(), "id".into()], unique: false }]);
}

/// Spec 1c, section 6a (Q1): `users.deleted` is a required bool, false by default, with no field rule, so each signed-in
/// user reads it with `id` and `name`. The core migration 0007 adds its column to the table.
#[test]
fn the_core_schema_has_a_deleted_flag_that_each_user_reads() {
    let schema = ferrobase::core_package::schema(&roles(&["owner", "admin"])).expect("valid");
    let users = &schema.collections[&users_name()];
    let deleted = users.fields.get("deleted").expect("users has deleted");
    assert_eq!((deleted.field_type.clone(), deleted.required), (FieldType::Bool, true));
    assert_eq!(deleted.default, Some(Value::Bool(false)));
    assert!(deleted.read.is_none() && deleted.write.is_none(), "deleted has no field rule");
    let made = shape_after(core_files().len());
    let columns: Vec<&str> = made.tables["users"].columns.iter().map(|column| column.name.as_str()).collect();
    assert!(columns.contains(&"deleted"), "the core migrations make the column: {columns:?}");
    let text = ferrobase::core_package::MIGRATIONS.iter().find(|(name, _)| *name == "0007_users_deleted.sql").expect("0007").1;
    assert!(text.contains(r#"ALTER TABLE "users" ADD COLUMN "deleted" "#), "{text}");
}

/// The package-sessions design, R10 and T3: `users.demo_package` is an optional text with the read rule of `role` (the
/// user, or a manager). The core migration 0009 adds its column to the table.
#[test]
fn the_core_schema_has_a_demo_package_that_the_user_or_a_manager_reads() {
    let schema = ferrobase::core_package::schema(&roles(&["owner", "admin"])).expect("valid");
    let users = &schema.collections[&users_name()];
    let demo = users.fields.get("demo_package").expect("users has demo_package");
    assert_eq!((demo.field_type.clone(), demo.required, demo.default.clone()), (FieldType::Text, false, None));
    assert_eq!(demo.read, users.fields["role"].read, "the read rule of role");
    assert!(demo.read.is_some() && demo.write.is_none());
    let made = shape_after(core_files().len());
    let columns: Vec<&str> = made.tables["users"].columns.iter().map(|column| column.name.as_str()).collect();
    assert!(columns.contains(&"demo_package"), "the core migrations make the column: {columns:?}");
    let text = ferrobase::core_package::MIGRATIONS.iter().find(|(name, _)| *name == "0009_users_demo_package.sql").expect("0009").1;
    assert!(text.contains(r#"ALTER TABLE "users" ADD COLUMN "demo_package" "#), "{text}");
}

/// C1 (plan dav-1a, ruling 10): the core collection `app_passwords` has the five fields of the ruling, its owner reads
/// and deletes a row, and no client creates or updates one. The core migrations make its table.
#[test]
fn the_core_schema_has_app_passwords_that_no_client_writes() {
    let schema = ferrobase::core_package::schema(&roles(&["owner", "admin"])).expect("valid");
    let name = CollectionName::parse("app_passwords").expect("name");
    let collection = schema.collections.get(&name).expect("the core schema has app_passwords");
    let names: BTreeSet<&str> = collection.fields.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = ["id", "user", "name", "scopes", "created", "last_used"].into();
    assert_eq!(names, expected);
    let field = |name: &str| &collection.fields[name];
    let user = field("user");
    assert_eq!(user.field_type, FieldType::Relation { target: users_name(), on_delete: ferrobase_data::OnDelete::Cascade });
    assert!(user.required);
    for name in ["name", "scopes"] {
        assert_eq!((field(name).field_type.clone(), field(name).required), (FieldType::Text, true), "{name}");
    }
    assert_eq!((field("created").field_type.clone(), field("created").required), (FieldType::Date, true));
    assert_eq!(field("last_used").field_type, FieldType::Date);
    assert!(field("last_used").nullable(), "last_used is null until the first use");
    for (name, field) in &collection.fields {
        assert!(field.read.is_none() && field.write.is_none(), "{name} has no field rule");
        assert!(field.default.is_none(), "{name} has no default");
    }
    // The owner reads and deletes; a missing rule denies each client create and update.
    let own: Expr = serde_json::from_str(r#"{"user":{"_eq":{"_user":"id"}}}"#).expect("rule");
    assert_eq!(collection.rules.read, Some(RowRule::Pure(own.clone())));
    assert_eq!(collection.rules.delete, Some(RowRule::Pure(own)));
    assert!(collection.rules.create.is_none() && collection.rules.update.is_none());
    // Each read rule, the cap count and the list of one user filter on `user`.
    assert_eq!(collection.indexes, [ferrobase_data::Index { fields: vec!["user".into()], unique: false }]);
    let made = shape_after(core_files().len());
    let table = made.tables.get("app_passwords").expect("the core migrations make the table");
    let indexed: Vec<&[String]> = table.indexes.iter().map(|index| index.columns.as_slice()).collect();
    assert!(indexed.contains(&["user".to_string()].as_slice()), "the migration makes the index on user: {indexed:?}");
}

#[test]
fn manager_roles_fill_the_marker() {
    use ferrobase::core_package::{COMPILED_SCHEMA, MANAGER_ROLES_MARKER, compiled_schema, fill_manager_roles, schema};
    assert_eq!(MANAGER_ROLES_MARKER, "$managerRoles");
    // One marker in each private field's rule, and one in each of the 3 write rules of the 2 group collections.
    assert_eq!(COMPILED_SCHEMA.matches(MANAGER_ROLES_MARKER).count(), PRIVATE_FIELDS.len() + 2 * 3);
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
            r#"{{"formatVersion":7,"collections":{{"users":{{"fields":{{"role":{role}}},"indexes":[],"rules":{{"read":{{}},"create":null,"update":null,"delete":null}}}}}}}}"#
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
    let dir = ferrobase_testlog::private_tempdir();
    let db = users_database(dir.path());
    let all: BTreeSet<String> =
        ["id", "name", "role", "email", "username", "email_verified", "disabled", "superuser", "deleted", "demo_package"]
            .map(String::from)
            .into();
    let public: BTreeSet<String> = ["id", "name", "deleted"].map(String::from).into();
    // A member reads each row: the own row whole, another user's `id`, `name` and `deleted` only.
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
    let dir = ferrobase_testlog::private_tempdir();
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
        ("deleted", Value::Bool(true)),
        ("demo_package", Value::Text("demo".into())),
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
        PackageMigrations { package: PackageName::builtin(), files: core_files().into_iter().take(count).collect(), private_tables: None };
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
        [
            "0001_users.sql",
            "0002_role.sql",
            "0003_seq.sql",
            "0004_users_auth.sql",
            "0005_groups.sql",
            "0006_app_passwords.sql",
            "0007_users_deleted.sql",
            "0008_audit.sql",
            "0009_users_demo_package.sql",
            "0010_users_role_id.sql"
        ]
    );
    let text = generated_from(&shape_after(files.len() - 1), &schema, &PackageName::builtin());
    let refresh = "run the tests with FERROBASE_BLESS=1 to write it again";
    assert_file(&Path::new(CORE).join("migrations/0010_users_role_id.sql"), &text, refresh);
}

/// The lower-case name of the table at `at`, after an `IF [NOT] EXISTS` and a schema name.
fn table_name_at(tokens: &[ferrobase_migrate::lex::Token<'_>], mut at: usize) -> Option<String> {
    if tokens.get(at).is_some_and(|token| token.is_word("IF")) {
        at += if tokens.get(at + 1).is_some_and(|token| token.is_word("NOT")) { 3 } else { 2 };
    }
    if tokens.get(at + 1).is_some_and(|token| token.kind == ferrobase_migrate::lex::TokenKind::Dot) {
        at += 2;
    }
    tokens.get(at).and_then(ferrobase_migrate::lex::Token::name).map(|name| name.to_ascii_lowercase())
}

/// The table that a `CREATE TABLE`, `ALTER TABLE`, `DROP TABLE` or `CREATE [UNIQUE] INDEX` statement is on.
fn statement_table(tokens: &[ferrobase_migrate::lex::Token<'_>]) -> Option<String> {
    let first = tokens.first()?;
    let second = tokens.get(1)?;
    if (first.is_word("CREATE") || first.is_word("ALTER") || first.is_word("DROP")) && second.is_word("TABLE") {
        return table_name_at(tokens, 2);
    }
    let index_at = if second.is_word("UNIQUE") { 2 } else { 1 };
    if first.is_word("CREATE") && tokens.get(index_at).is_some_and(|token| token.is_word("INDEX")) {
        let on = tokens.iter().position(|token| token.is_word("ON"))?;
        return table_name_at(tokens, on + 1);
    }
    None
}

/// A rebuild of `users` drops its auth triggers and each column that it does not copy (an app column too, ruling 9 of
/// app-user-fields): no built-in up part drops `users`, renames a table to `users` or makes `_new_users`. The files whose
/// up part changes `users` are a known set; a new one needs a look by eye.
#[test]
fn no_builtin_up_part_rebuilds_or_drops_users() {
    let mut touching = BTreeSet::new();
    for (name, text) in ferrobase::core_package::MIGRATIONS {
        for statement in ferrobase_migrate::parse(text).expect("parse").up {
            let tokens = ferrobase_migrate::lex::tokenize(&statement).expect("tokens");
            let names: Vec<String> = tokens.iter().filter_map(ferrobase_migrate::lex::Token::name).collect();
            assert!(!names.iter().any(|word| word.eq_ignore_ascii_case("_new_users")), "{name}: {statement}");
            let is_drop =
                tokens.first().is_some_and(|token| token.is_word("DROP")) && tokens.get(1).is_some_and(|token| token.is_word("TABLE"));
            let table = statement_table(&tokens);
            assert!(!(is_drop && table.as_deref() == Some("users")), "{name}: {statement}");
            let rename_to = tokens.windows(2).position(|pair| pair[0].is_word("RENAME") && pair[1].is_word("TO"));
            if let Some(at) = rename_to {
                assert_ne!(table_name_at(&tokens, at + 2).as_deref(), Some("users"), "{name}: {statement}");
            }
            if table.as_deref() == Some("users") {
                touching.insert(name.to_string());
            }
        }
    }
    // 0007 adds the column `deleted` (spec 1c, section 6a) and 0009 the column `demo_package` (the package-sessions design,
    // R10), each with `ALTER TABLE ADD COLUMN`: no rebuild. 0010 adds the index `(role, id)`: no rebuild.
    let expected: BTreeSet<String> = [
        "0001_users.sql",
        "0002_role.sql",
        "0003_seq.sql",
        "0004_users_auth.sql",
        "0007_users_deleted.sql",
        "0009_users_demo_package.sql",
        "0010_users_role_id.sql",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(touching, expected);
    let auth = ferrobase::core_package::MIGRATIONS.iter().find(|(name, _)| *name == "0004_users_auth.sql").expect("0004").1;
    for column in ["name", "email", "username", "email_verified", "disabled", "superuser"] {
        assert!(auth.contains(&format!(r#"ALTER TABLE "users" ADD COLUMN "{column}" "#)), "{column}\n{auth}");
    }
}

#[test]
fn the_seq_migration_of_core_adds_the_column_and_its_index() {
    let text = ferrobase::core_package::MIGRATIONS[2].1;
    assert!(text.contains(r#"ALTER TABLE "users" ADD COLUMN "_seq" INTEGER NOT NULL DEFAULT 0;"#), "{text}");
    assert!(text.contains(r#"CREATE INDEX "ix_users:_seq" ON "users" ("_seq");"#), "{text}");
}

/// G124: a filter of `role` with a cursor over `id` reads through `(role, id)`. With no such index, SQLite after
/// `ANALYZE` reads by the index of `id` and takes each row.
#[test]
fn the_users_role_index_serves_a_role_read_with_an_id_range() {
    let mut conn = ferrobase_data::connection::open_in_memory().expect("database");
    up(&mut conn, &[ferrobase::core_package::migrations()]).expect("the core migrations run");
    let tx = conn.transaction().expect("transaction");
    {
        let mut insert = tx.prepare("INSERT INTO users (id, role) VALUES (?1, ?2)").expect("insert");
        for n in 0..20_000 {
            let role = ["member", "admin", "owner", "guest"][n % 4];
            insert.execute(rusqlite::params![test_id(&format!("user{n}")), role]).expect("user");
        }
    }
    tx.commit().expect("commit");
    conn.execute_batch("ANALYZE").expect("analyze");
    let mut explain =
        conn.prepare("EXPLAIN QUERY PLAN SELECT id, name FROM users WHERE role = ?1 AND id > ?2 ORDER BY id LIMIT ?3").expect("explain");
    let plan: Vec<String> = explain
        .query_map(rusqlite::params!["admin", test_id("user1"), 100], |row| row.get(3))
        .expect("plan")
        .collect::<Result<_, _>>()
        .expect("steps");
    assert!(plan.iter().any(|step| step.contains("USING INDEX ix_users:role,id (role=? AND id>?)")), "{plan:?}");
}

#[test]
fn the_core_migrations_make_the_tables_that_the_core_schema_wants() {
    let schema = ferrobase::core_package::schema(&[]).expect("valid");
    let made = shape_after(core_files().len());
    let wanted = wanted_shape(&schema).expect("wanted shape");
    let differences = compare(&made.for_package(&schema, &PackageName::builtin()), &wanted.for_package(&schema, &PackageName::builtin()));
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

fn groups_name() -> CollectionName {
    CollectionName::parse("user_groups").expect("name")
}

fn members_name() -> CollectionName {
    CollectionName::parse("group_members").expect("name")
}

fn rule(json: &str) -> Option<RowRule> {
    Some(RowRule::Pure(serde_json::from_str(json).expect("rule")))
}

const NOT_GUEST: &str = r#"{"_user":{"role":{"_neq":"guest"}}}"#;

fn managers(list: &str) -> String {
    format!(r#"{{"_user":{{"role":{{"_in":{list}}}}}}}"#)
}

/// B1 and G1: the compiled core schema has `groups` and `group_members` with their fields, indexes and rules; the
/// marker is in each write rule, and the roles of the setting replace it.
#[test]
fn the_core_schema_has_groups_and_members() {
    use ferrobase::core_package::{COMPILED_SCHEMA, MANAGER_ROLES_MARKER, schema};
    let schema_with = |list: &[&str]| schema(&roles(list)).expect("valid");
    let filled = schema_with(&["owner", "admin"]);

    let groups = &filled.collections[&groups_name()];
    let names: BTreeSet<&str> = groups.fields.keys().map(String::as_str).collect();
    assert_eq!(names, BTreeSet::from(["id", "name", "description"]));
    assert_eq!((groups.fields["name"].field_type.clone(), groups.fields["name"].required), (FieldType::Text, true));
    assert_eq!((groups.fields["description"].field_type.clone(), groups.fields["description"].nullable()), (FieldType::Text, true));
    let unique = |fields: &[&str]| ferrobase_data::Index { fields: fields.iter().map(|name| (*name).to_string()).collect(), unique: true };
    assert_eq!(groups.indexes, [unique(&["name"])]);

    let members = &filled.collections[&members_name()];
    let names: BTreeSet<&str> = members.fields.keys().map(String::as_str).collect();
    assert_eq!(names, BTreeSet::from(["id", "group_id", "user"]));
    for (field, target) in [("group_id", "user_groups"), ("user", "users")] {
        let found = &members.fields[field];
        let expected =
            FieldType::Relation { target: CollectionName::parse(target).expect("name"), on_delete: ferrobase_data::OnDelete::Cascade };
        assert_eq!((found.field_type.clone(), found.required), (expected, true), "{field}");
    }
    assert_eq!(members.indexes, [unique(&["group_id", "user"]), ferrobase_data::Index { fields: vec!["user".into()], unique: false }]);

    // The read rule is "not a guest"; each write rule holds the marker in the compiled text.
    let compiled: serde_json::Value = serde_json::from_str(COMPILED_SCHEMA).expect("json");
    let marker_rule: serde_json::Value = serde_json::from_str(&managers(&format!(r#"["{MANAGER_ROLES_MARKER}"]"#))).expect("json");
    let not_guest: serde_json::Value = serde_json::from_str(NOT_GUEST).expect("json");
    for name in ["user_groups", "group_members"] {
        let rules = &compiled["collections"][name]["rules"];
        assert_eq!(rules["read"], not_guest, "{name}");
        for kind in ["create", "update", "delete"] {
            assert_eq!(rules[kind], marker_rule, "{name} {kind}");
        }
    }
    // The roles of the setting fill it; the empty setting gives the empty list.
    for (list, json) in [(vec!["owner", "admin"], r#"["owner","admin"]"#), (vec!["lead"], r#"["lead"]"#), (vec![], "[]")] {
        let schema = schema_with(&list);
        for name in [groups_name(), members_name()] {
            let rules = &schema.collections[&name].rules;
            assert_eq!(rules.read, rule(NOT_GUEST), "{name}");
            for found in [&rules.create, &rules.update, &rules.delete] {
                assert_eq!(*found, rule(&managers(json)), "{name} {json}");
            }
        }
    }
}

const GROUP_ROLES: [&str; 5] = ["owner", "admin", "lead", "member", "guest"];

/// A database with the core schema and migrations, `managers` as the manager roles, one user for each role in
/// `GROUP_ROLES` (named by the role), and the group `g0` with the member `m0` (the user `member`). The commits go to
/// `commits`.
fn groups_database(dir: &Path, managers: &[&str], commits: Arc<Mutex<Vec<Arc<Commit>>>>) -> Database {
    let schema = ferrobase::core_package::schema(&roles(managers)).expect("valid");
    let on_commit = Box::new(move |commit: Arc<Commit>| commits.lock().expect("lock").push(commit));
    let db = Database::open(dir, schema, Options { on_commit, ..Options::default() }).expect("open");
    db.with_writer(|conn| up(conn, &[ferrobase::core_package::migrations()]).map(|_| ())).expect("writer").expect("migrations");
    let ops = GROUP_ROLES
        .iter()
        .map(|role| Op::Insert { collection: users_name(), row: user_row(role, role) })
        .chain([insert_group("g0", "seed"), insert_member("m0", "g0", "member")])
        .collect();
    db.write_as(&Authority::Full, ops).expect("seed");
    db
}

fn user_row(name: &str, role: &str) -> Row {
    [
        ("id", Value::Text(test_id(name))),
        ("name", Value::Text(name.into())),
        ("role", Value::Text(role.into())),
        ("email", Value::Null),
        ("username", Value::Null),
        ("email_verified", Value::Bool(false)),
        ("disabled", Value::Bool(false)),
        ("superuser", Value::Bool(false)),
    ]
    .map(|(key, value)| (key.to_string(), value))
    .into()
}

fn insert_group(id: &str, name: &str) -> Op {
    let row = [("id", Value::Text(test_id(id))), ("name", Value::Text(name.into())), ("description", Value::Null)]
        .map(|(key, value)| (key.to_string(), value))
        .into();
    Op::Insert { collection: groups_name(), row }
}

fn insert_member(id: &str, group: &str, user: &str) -> Op {
    let row = [("id", Value::Text(test_id(id))), ("group_id", Value::Text(test_id(group))), ("user", Value::Text(test_id(user)))]
        .map(|(key, value)| (key.to_string(), value))
        .into();
    Op::Insert { collection: members_name(), row }
}

fn set(collection: CollectionName, id: &str, field: &str, value: Value) -> Op {
    Op::Update { collection, id: test_id(id).into(), set: [(field.to_string(), value)].into() }
}

fn delete(collection: CollectionName, id: &str) -> Op {
    Op::Delete { collection, id: test_id(id).into() }
}

/// The ids of the rows of `groups` and of `group_members`, read with full authority (raw SQL).
fn stored(db: &Database) -> (Vec<String>, Vec<String>) {
    db.with_writer(|conn| {
        let ids = |sql: &str| -> rusqlite::Result<Vec<String>> { conn.prepare(sql)?.query_map([], |row| row.get(0))?.collect() };
        Ok::<_, rusqlite::Error>((ids("SELECT id FROM user_groups ORDER BY id")?, ids("SELECT id FROM group_members ORDER BY id")?))
    })
    .expect("writer")
    .expect("rows")
}

/// The writes of G2, each a batch of its own: a manager passes them in this order, so each is valid when it runs.
fn group_writes() -> Vec<(&'static str, Op)> {
    vec![
        ("insert group", insert_group("gx", "extra")),
        ("insert member", insert_member("mx", "g0", "lead")),
        ("update group", set(groups_name(), "g0", "description", Value::Text("changed".into()))),
        ("update member", set(members_name(), "m0", "user", Value::Text(test_id("guest")))),
        ("delete member", delete(members_name(), "m0")),
        ("delete group", delete(groups_name(), "g0")),
    ]
}

/// G2: only a user whose role is in the manager roles writes `groups` and `group_members`.
#[test]
fn only_managers_write_groups() {
    let seeded = (vec![test_id("g0")], vec![test_id("m0")]);
    let mut done = 0;
    // (the manager roles, the roles that write)
    let cases: [(&[&str], &[&str]); 3] = [(&["lead"], &["lead"]), (&["owner", "admin"], &["owner", "admin"]), (&[], &[])];
    for (managers, writers) in cases {
        for role in GROUP_ROLES {
            let dir = ferrobase_testlog::private_tempdir();
            let db = groups_database(dir.path(), managers, Arc::default());
            for (label, op) in group_writes() {
                let result = db.write(&person(role, role), vec![op]);
                if writers.contains(&role) {
                    result.unwrap_or_else(|error| panic!("{role} {label} with managers {managers:?}: {error}"));
                } else {
                    let error = result.expect_err("refused");
                    // A guest cannot read the stored row, so its update or delete finds no row: `not_found`, which
                    // reveals nothing that the guest could not read, and changes nothing.
                    let finds_no_row = role == "guest" && (label.starts_with("update") || label.starts_with("delete"));
                    let code = if finds_no_row { "not_found" } else { "rule_denied" };
                    assert_eq!(error.code(), code, "{role} {label} with managers {managers:?}");
                }
                done += 1;
            }
            let after = stored(&db);
            if writers.contains(&role) {
                // `g0` is deleted last, and its delete takes `mx` with it.
                assert_eq!(after, (vec![test_id("gx")], Vec::<String>::new()), "{role} with managers {managers:?}");
            } else {
                assert_eq!(after, seeded, "{role} with managers {managers:?}");
            }
        }
    }
    assert_eq!(done, cases.len() * GROUP_ROLES.len() * group_writes().len());
}

/// G3: a guest reads no row of either collection; a member reads each row (the twin).
#[test]
fn guests_do_not_read_groups() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = groups_database(dir.path(), &["owner", "admin"], Arc::default());
    for name in [groups_name(), members_name()] {
        let member = db.query(&person("member", "member"), &name, None).expect("query").rows;
        assert_eq!(member.len(), 1, "{name}: a member reads the seeded row");
        let guest = db.query(&person("guest", "guest"), &name, None).expect("query").rows;
        assert!(guest.is_empty(), "{name}: {guest:?}");
    }
}

/// The `group_members` ids that a commit deleted, and the other collections of its changes.
fn deleted_members(commit: &Commit) -> Vec<String> {
    let mut ids: Vec<String> = commit
        .changes
        .iter()
        .filter(|change| change.collection == members_name() && change.new.is_none())
        .filter_map(|change| match &change.old {
            OldRow::Row(row) => match row.get("id") {
                Some(Value::Text(id)) => Some(id.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    ids.sort();
    ids
}

/// B4 and G4: a deleted user, and a deleted group, take their membership rows in the same commit.
#[test]
fn a_deleted_user_or_group_leaves_no_member_row() {
    let dir = ferrobase_testlog::private_tempdir();
    let commits: Arc<Mutex<Vec<Arc<Commit>>>> = Arc::default();
    let db = groups_database(dir.path(), &["owner", "admin"], commits.clone());
    // `lead` is in `g0` (as `member` is) and in a second group `g1`; `guest` is in `g1` only.
    let setup = vec![
        insert_group("g1", "second"),
        insert_member("m1", "g0", "lead"),
        insert_member("m2", "g1", "lead"),
        insert_member("m3", "g1", "guest"),
    ];
    db.write_as(&Authority::Full, setup).expect("setup");
    let before = commits.lock().expect("lock").len();
    db.write_as(&Authority::Full, vec![delete(users_name(), "lead")]).expect("delete user");
    {
        let commits = commits.lock().expect("lock");
        assert_eq!(commits.len(), before + 1, "one commit");
        let last = commits.last().expect("commit");
        assert_eq!(deleted_members(last), [test_id("m1"), test_id("m2")], "both rows of the user go in the commit");
    }
    let (groups, members) = stored(&db);
    assert_eq!(groups, [test_id("g0"), test_id("g1")]);
    assert_eq!(members, [test_id("m0"), test_id("m3")], "the rows of the other users stay");

    // A group with three members: `g2`.
    let setup = vec![
        insert_group("g2", "third"),
        insert_member("n1", "g2", "owner"),
        insert_member("n2", "g2", "admin"),
        insert_member("n3", "g2", "member"),
    ];
    db.write_as(&Authority::Full, setup).expect("setup");
    let before = commits.lock().expect("lock").len();
    db.write_as(&Authority::Full, vec![delete(groups_name(), "g2")]).expect("delete group");
    {
        let commits = commits.lock().expect("lock");
        assert_eq!(commits.len(), before + 1, "one commit");
        let last = commits.last().expect("commit");
        assert_eq!(deleted_members(last), [test_id("n1"), test_id("n2"), test_id("n3")]);
    }
    let (groups, members) = stored(&db);
    assert_eq!(groups, [test_id("g0"), test_id("g1")]);
    assert_eq!(members, [test_id("m0"), test_id("m3")], "the rows of the other groups stay");
}

/// G5: a group name is unique (by bytes), and so is a (`group`, `user`) pair.
#[test]
fn a_name_and_a_pair_are_unique() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = groups_database(dir.path(), &["owner", "admin"], Arc::default());
    db.write(&person("owner", "owner"), vec![insert_group("t1", "team")]).expect("first");
    let taken = |error: ferrobase_data::WriteError, collection: CollectionName, fields: &[&str]| {
        let expected = ferrobase_data::WriteError::Taken { collection, fields: fields.iter().map(|name| (*name).to_string()).collect() };
        assert_eq!(error, expected);
        assert_eq!(error.code(), "conflict");
    };
    let error = db.write(&person("owner", "owner"), vec![insert_group("t2", "team")]).expect_err("taken");
    taken(error, groups_name(), &["name"]);
    db.write(&person("owner", "owner"), vec![insert_group("t3", "Team")]).expect("a name with another case is another name");
    // `m0` is the pair (`g0`, `member`); the same pair under a new id is refused, another user passes.
    let error = db.write(&person("owner", "owner"), vec![insert_member("m9", "g0", "member")]).expect_err("taken");
    taken(error, members_name(), &["group_id", "user"]);
    db.write(&person("owner", "owner"), vec![insert_member("m8", "g0", "lead")]).expect("another user in the same group");
}
