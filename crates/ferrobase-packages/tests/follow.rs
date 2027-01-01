//! The follow handle of a context (plan mail-1b, Task 6, fix round 1: I2, M5, M6): `PackageContext::follow` follows the
//! package's own collections and the core groups, takes the collections again from the schema at each `next`, and gives
//! `CollectionsChanged` when an operation added or removed a followed collection.
//!
//! Test rules: no sleep, no poll, no time bound but `HANG_GUARD` on a failure path, no random input. Each statement is
//! static with bound values.
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{
    Authority, CollectionName, Database, Durability, FollowError, NextGeneration, Op, Options, PackageAccess, PackageName, Row, Schema,
    Value, test_id,
};
use ferrobase_js::{PackageSecretError, PackageSecrets};
use ferrobase_packages::package_handles::{ChangeBatch, Follow};
use ferrobase_packages::rust_package::PackageContext;
use zeroize::Zeroizing;

/// A wait for an event that does not come within this time is a hang: the test fails. It is not a limit of the code.
const HANG_GUARD: Duration = Duration::from_secs(60);

const ALL: &str = r#"{ "read": {}, "create": {}, "update": {}, "delete": {} }"#;

/// The core collections of the follow, and `users`.
fn core_schema() -> Schema {
    let json = format!(
        r#"{{
        "formatVersion": 7,
        "collections": {{
            "users": {{ "fields": {{ "name": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {ALL} }},
            "user_groups": {{ "fields": {{ "name": {{ "type": "text", "required": true }} }}, "indexes": [], "rules": {ALL} }},
            "group_members": {{
                "fields": {{
                    "group_id": {{ "type": "relation", "target": "user_groups", "onDelete": "cascade", "required": true }},
                    "user": {{ "type": "relation", "target": "users", "onDelete": "cascade", "required": true }}
                }},
                "indexes": [],
                "rules": {ALL}
            }}
        }}
    }}"#
    );
    Schema::from_compiled(&PackageName::builtin(), &json).unwrap()
}

/// The fields of a test collection: a text `title`.
const TITLE: &str = r#"{ "title": { "type": "text", "required": false } }"#;

/// The fields of a test collection after an operation added a field: a text `title` and a text `note`.
const TITLE_NOTE: &str = r#"{ "title": { "type": "text", "required": false }, "note": { "type": "text", "required": false } }"#;

/// The schema of one package with the collections `(short, fields)`.
fn package_schema_with(package: &str, collections: &[(&str, &str)]) -> Schema {
    let collections: Vec<String> = collections
        .iter()
        .map(|(short, fields)| format!(r#""{short}": {{ "fields": {fields}, "indexes": [], "rules": {ALL} }}"#))
        .collect();
    let json = format!(r#"{{ "formatVersion": 7, "collections": {{ {} }} }}"#, collections.join(", "));
    Schema::from_compiled(&PackageName::parse(package).unwrap(), &json).unwrap()
}

/// The schema of one package with the collections `shorts`, each with a text `title`.
fn package_schema(package: &str, shorts: &[&str]) -> Schema {
    let collections: Vec<(&str, &str)> = shorts.iter().map(|short| (*short, TITLE)).collect();
    package_schema_with(package, &collections)
}

/// Core, `fb` with `shorts`, and `fbx` with `fbx_shorts`.
fn schema(shorts: &[&str], fbx_shorts: &[&str]) -> Schema {
    let mut schema = core_schema();
    schema.merge(package_schema("fb", shorts)).unwrap();
    if !fbx_shorts.is_empty() {
        schema.merge(package_schema("fbx", fbx_shorts)).unwrap();
    }
    schema.validate().unwrap();
    schema
}

/// Core, and `fb/items` and `fbx/items` with the fields `fb_fields` and `fbx_fields`.
fn schema_fields(fb_fields: &str, fbx_fields: &str) -> Schema {
    let mut schema = core_schema();
    schema.merge(package_schema_with("fb", &[("items", fb_fields)])).unwrap();
    schema.merge(package_schema_with("fbx", &[("items", fbx_fields)])).unwrap();
    schema.validate().unwrap();
    schema
}

/// The DDL of the tables of `tables` in `schema`, from the production DDL.
fn ddl(schema: &Schema, tables: &[&str]) -> String {
    tables.iter().flat_map(|table| ferrobase_migrate::create_statements(schema, table).unwrap()).collect::<Vec<_>>().join("\n")
}

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

struct Fx {
    db: Arc<Database>,
    cx: PackageContext,
    _dir: tempfile::TempDir,
}

/// A database with core, `fb/items` and `fbx/items`, and a context of `fb` with the follow handle.
fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let schema = schema(&["items"], &["items"]);
    let db = Arc::new(
        Database::open(&dir.path().join("data"), schema.clone(), Options { durability: Durability::Off, ..Options::default() }).unwrap(),
    );
    let ddl = ddl(&schema, &["users", "user_groups", "group_members", "fb_items", "fbx_items"]);
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let fb = PackageName::parse("fb").unwrap();
    let scope = PackageScope { package: fb.clone(), private_tables: BTreeSet::new(), access: Arc::new(PackageAccess::default()) };
    let cx = PackageContext::new(
        fb,
        PackageDb::new(db.clone(), scope),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(NoSecrets),
        BTreeMap::new(),
    )
    .with_follow(db.clone());
    Fx { db, cx, _dir: dir }
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

fn item(collection: &str, short: &str) -> Op {
    let row: Row = [("id".to_string(), text(&test_id(short))), ("title".to_string(), text("t"))].into_iter().collect();
    Op::Insert { collection: CollectionName::parse(collection).unwrap(), row }
}

impl Fx {
    fn write(&self, ops: Vec<Op>) -> u64 {
        self.db.write_as(&Authority::Full, ops).unwrap()
    }

    fn follow(&self) -> Follow {
        self.cx.follow(self.db.seq().unwrap()).expect("the context has the follow handle")
    }

    /// Runs an operation with `ddl` that installs `next`.
    fn operation(&self, ddl: &'static str, next: Schema) {
        self.db
            .operation(
                move |conn| conn.execute_batch(ddl).map_err(|error| error.to_string()),
                NextGeneration { schema: next, access: None },
                || {},
            )
            .unwrap();
    }
}

async fn next(follow: &mut Follow) -> Result<ChangeBatch, FollowError> {
    tokio::time::timeout(HANG_GUARD, follow.next()).await.expect("next did not return")
}

fn addresses(batch: &ChangeBatch) -> Vec<String> {
    batch.changes.iter().map(|change| change.collection.to_string()).collect()
}

/// M6: the follow of `fb` has its own collection, the core groups and `users`; not `fbx/items`, whose package name starts
/// with `fb`.
#[tokio::test]
async fn the_follow_has_its_own_collections_and_the_groups_and_users() {
    let fx = open();
    let mut follow = fx.follow();
    let names: Vec<String> = follow.collections().iter().map(ToString::to_string).collect();
    assert_eq!(names, ["group_members", "user_groups", "users", "fb/items"]);
    let user: Row = [("id".to_string(), text(&test_id("u-1"))), ("name".to_string(), text("u"))].into_iter().collect();
    let user = Op::Insert { collection: CollectionName::parse("users").unwrap(), row: user };
    fx.write(vec![item("fbx/items", "x-1"), user, item("fb/items", "i-1")]);
    let batch = next(&mut follow).await.unwrap();
    let changed: BTreeSet<String> = addresses(&batch).into_iter().collect();
    assert_eq!(changed, BTreeSet::from(["fb/items".to_string(), "users".to_string()]));
}

/// I2: an operation that adds a collection of the package gives `CollectionsChanged` at the next `next`, also when a
/// followed collection has a new row. A new follow then has the new collection.
#[tokio::test]
async fn an_added_collection_changes_the_set() {
    let fx = open();
    let mut follow = fx.follow();
    let next_schema = schema(&["items", "notes"], &["items"]);
    fx.operation(
        r#"CREATE TABLE "fb_notes" ("id" TEXT PRIMARY KEY NOT NULL, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
           CREATE INDEX "ix_fb_notes:_seq" ON "fb_notes" ("_seq");"#,
        next_schema,
    );
    fx.write(vec![item("fb/items", "i-1")]);
    assert_eq!(next(&mut follow).await, Err(FollowError::CollectionsChanged));
    let names: Vec<String> = fx.follow().collections().iter().map(ToString::to_string).collect();
    assert_eq!(names, ["group_members", "user_groups", "users", "fb/items", "fb/notes"]);
}

/// I2: an operation that removes a followed collection gives `CollectionsChanged`, not a storage error.
#[tokio::test]
async fn a_removed_collection_changes_the_set() {
    let fx = open();
    fx.operation(
        r#"CREATE TABLE "fb_notes" ("id" TEXT PRIMARY KEY NOT NULL, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
           CREATE INDEX "ix_fb_notes:_seq" ON "fb_notes" ("_seq");"#,
        schema(&["items", "notes"], &["items"]),
    );
    let mut follow = fx.follow();
    fx.operation(r#"DROP TABLE "fb_notes";"#, schema(&["items"], &["items"]));
    fx.write(vec![item("fb/items", "i-1")]);
    assert_eq!(next(&mut follow).await, Err(FollowError::CollectionsChanged));
}

/// The twin of I2: an operation that changes only a collection of another package keeps the set, and the follow goes on.
#[tokio::test]
async fn another_package_keeps_the_set() {
    let fx = open();
    let mut follow = fx.follow();
    fx.operation(
        r#"CREATE TABLE "fbx_notes" ("id" TEXT PRIMARY KEY NOT NULL, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
           CREATE INDEX "ix_fbx_notes:_seq" ON "fbx_notes" ("_seq");"#,
        schema(&["items"], &["items", "notes"]),
    );
    fx.write(vec![item("fb/items", "i-1")]);
    let batch = next(&mut follow).await.unwrap();
    assert_eq!(addresses(&batch), ["fb/items"]);
}

/// Fix round 2 (b): an operation that adds a field to `fb/items` and backfills it (with no `_seq`, so no follow reads the
/// change) gives `CollectionsChanged` to a follower that is caught up, also when a later write of the collection has a
/// row to give.
#[tokio::test]
async fn a_changed_field_of_a_followed_collection_is_a_changed_set() {
    let fx = open();
    fx.write(vec![item("fb/items", "i-0")]);
    let mut follow = fx.follow();
    fx.operation(
        r#"ALTER TABLE "fb_items" ADD COLUMN "note" TEXT; UPDATE "fb_items" SET "note" = 'filled';"#,
        schema_fields(TITLE_NOTE, TITLE),
    );
    fx.write(vec![item("fb/items", "i-1")]);
    assert_eq!(next(&mut follow).await, Err(FollowError::CollectionsChanged));
}

/// The twin of (b): an operation that changes a field of a collection of another package gives no signal.
#[tokio::test]
async fn a_changed_field_of_another_package_keeps_the_follow() {
    let fx = open();
    let mut follow = fx.follow();
    fx.operation(
        r#"ALTER TABLE "fbx_items" ADD COLUMN "note" TEXT; UPDATE "fbx_items" SET "note" = 'filled';"#,
        schema_fields(TITLE, TITLE_NOTE),
    );
    fx.write(vec![item("fb/items", "i-1")]);
    let batch = next(&mut follow).await.unwrap();
    assert_eq!(addresses(&batch), ["fb/items"]);
}

/// Fix round 2 (c): a follow that waits in `next` gets `CollectionsChanged` after an operation that removes its collection,
/// with no other commit: the install wakes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_follow_wakes_at_an_install() {
    let fx = open();
    fx.operation(
        r#"CREATE TABLE "fb_notes" ("id" TEXT PRIMARY KEY NOT NULL, "title" TEXT, "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0) STRICT;
           CREATE INDEX "ix_fb_notes:_seq" ON "fb_notes" ("_seq");"#,
        schema(&["items", "notes"], &["items"]),
    );
    let mut follow = fx.follow();
    let mut waits = follow.waits();
    let task = ferrobase_spawn::spawn(async move { follow.next().await });
    tokio::time::timeout(HANG_GUARD, waits.wait_for(|count| *count >= 1)).await.expect("the follow did not wait").unwrap();
    let seq = fx.db.seq().unwrap();
    fx.operation(r#"DROP TABLE "fb_notes";"#, schema(&["items"], &["items"]));
    assert_eq!(fx.db.seq().unwrap(), seq, "the operation made no commit");
    let ended = tokio::time::timeout(HANG_GUARD, task).await.map(|joined| joined.unwrap());
    assert_eq!(ended, Ok(Err(FollowError::CollectionsChanged)));
}

/// Fix A: a follow that waits in `next` wakes after a `with_writer` change of a followed row (no `_seq`, no commit) and
/// gets `BelowHorizon` at the number after the change, so the package reads in full and does not miss it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_follow_wakes_at_a_raw_change_and_is_below_the_horizon() {
    let fx = open();
    let seq = fx.write(vec![item("fb/items", "i-1")]);
    let mut follow = fx.follow();
    let mut waits = follow.waits();
    let task = ferrobase_spawn::spawn(async move { follow.next().await });
    tokio::time::timeout(HANG_GUARD, waits.wait_for(|count| *count >= 1)).await.expect("the follow did not wait").unwrap();
    let id = test_id("i-1");
    fx.db.with_writer(move |conn| conn.execute(r#"UPDATE "fb_items" SET "title" = 'x' WHERE "id" = ?1"#, [id]).unwrap()).unwrap();
    let ended = tokio::time::timeout(HANG_GUARD, task).await.map(|joined| joined.unwrap());
    assert_eq!(ended, Ok(Err(FollowError::BelowHorizon { horizon: seq + 1 })));
}
