//! The rules of `users` when the app declares extra fields in `users.ts` (ruling 4 of the plan of app fields on users):
//! the update rule "the user of the row, or a manager", the write rule of each extra field, no client write of a
//! built-in field, and the read rules of the extra fields, on a real database with the auth guard on.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use ferrobase_data::{
    CollectionName, Database, Direction, Expr, ExprError, Extent, Nulls, Op, Options, OrderTerm, QueryError, Row, Scalar, User, Value,
    WriteError, test_id,
};
use ferrobase_migrate::up;
use serde_json::json;

/// The compiled extension of `users` that this file's `users.ts` would give: `nickname` and `avatar_color` that the
/// user of the row writes, `avatar` that the user of the row or a manager writes (a text field: a file field comes in a
/// later task), `metadata` (json) and `phone` (text) that the user of the row or a manager reads and no client writes.
/// Each of the others is read by each user who is no guest.
const EXTENSION: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "users": {
            "fields": {
                "nickname": {"type": "text", "required": false, "read": {"_user": {"role": {"_neq": "guest"}}}, "write": {"id": {"_eq": {"_user": "id"}}}},
                "avatar_color": {"type": "text", "required": false, "read": {"_user": {"role": {"_neq": "guest"}}}, "write": {"id": {"_eq": {"_user": "id"}}}},
                "avatar": {
                    "type": "text",
                    "required": false,
                    "read": {"_user": {"role": {"_neq": "guest"}}},
                    "write": {"_or": [{"id": {"_eq": {"_user": "id"}}}, {"_user": {"role": {"_in": ["$managerRoles"]}}}]}
                },
                "metadata": {
                    "type": "json",
                    "required": false,
                    "read": {"_or": [{"id": {"_eq": {"_user": "id"}}}, {"_user": {"role": {"_in": ["$managerRoles"]}}}]}
                },
                "phone": {
                    "type": "text",
                    "required": false,
                    "read": {"_or": [{"id": {"_eq": {"_user": "id"}}}, {"_user": {"role": {"_in": ["$managerRoles"]}}}]}
                }
            },
            "indexes": [],
            "rules": {"read": null, "create": null, "update": null, "delete": null}
        }
    }
}"#;

const EXTRA_FIELDS: [&str; 5] = ["nickname", "avatar_color", "avatar", "metadata", "phone"];

/// The built-in fields of `users` that no client writes, each with a value that no user has.
fn builtin_values() -> [(&'static str, Value); 7] {
    [
        ("name", Value::Text("x".into())),
        ("role", Value::Text("owner".into())),
        ("email", Value::Text("x@example.com".into())),
        ("username", Value::Text("x".into())),
        ("email_verified", Value::Bool(true)),
        ("disabled", Value::Bool(true)),
        ("superuser", Value::Bool(true)),
    ]
}

fn roles(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

fn users() -> CollectionName {
    CollectionName::parse("users").expect("name")
}

/// The users of the database: name, role, superuser.
const PEOPLE: [(&str, &str, bool); 6] = [
    ("alice", "member", false),
    ("bob", "member", false),
    ("gil", "guest", false),
    ("olga", "owner", false),
    ("adam", "admin", false),
    ("sam", "member", true),
];

/// A database with the built-in schema and the extension (manager roles `owner` and `admin`), the built-in migrations,
/// the columns of the extra fields, the users of `PEOPLE` with `metadata` `{"k":1}`, and then the auth guard.
fn database(dir: &Path) -> Database {
    let schema = ferrobase::core_package::schema_with_users(&roles(&["owner", "admin"]), Some(EXTENSION)).expect("valid");
    let db = Database::open(dir, schema, Options::default()).expect("open");
    db.with_writer(|conn| up(conn, &[ferrobase::core_package::migrations()]).map(|_| ())).expect("writer").expect("migrations");
    db.with_writer(|conn| {
        // These columns stand for the app's migration file (`migrate generate --package app`).
        conn.execute_batch(
            r#"ALTER TABLE "users" ADD COLUMN "nickname" TEXT;
            ALTER TABLE "users" ADD COLUMN "avatar_color" TEXT;
            ALTER TABLE "users" ADD COLUMN "avatar" TEXT;
            ALTER TABLE "users" ADD COLUMN "metadata" TEXT CHECK (json_valid("metadata"));
            ALTER TABLE "users" ADD COLUMN "phone" TEXT;"#,
        )?;
        let mut insert = conn.prepare("INSERT INTO users (id, name, role, email, username, superuser) VALUES (?, ?, ?, ?, ?, ?)")?;
        for (name, role, superuser) in PEOPLE {
            insert.execute(rusqlite::params![test_id(name), name, role, format!("{name}@example.com"), name, superuser])?;
        }
        // A stored value in each row, so that a hidden value (null for the reader) is no stored null.
        // `phone` sorts by the user name, so that an order that read a hidden value would put `adam` before `alice`.
        conn.execute(r#"UPDATE users SET metadata = '{"k":1}', avatar_color = 'grey', phone = '555-' || name"#, [])?;
        Ok::<_, rusqlite::Error>(())
    })
    .expect("writer")
    .expect("users");
    // After the inserts: the guard refuses a write of `email` and `superuser` outside the auth scope, as on a server.
    ferrobase_auth::schema::install(&db).expect("auth guard");
    db
}

fn person(name: &str) -> User {
    let role = PEOPLE.iter().find(|(person, ..)| *person == name).map_or_else(|| panic!("no person {name}"), |(_, role, _)| *role);
    ferrobase_data::test_user(test_id(name), role)
}

fn update(target: &str, set: &[(&str, Value)]) -> Op {
    let set: Row = set.iter().map(|(field, value)| ((*field).to_string(), value.clone())).collect();
    Op::Update { collection: users(), id: test_id(target).into(), set }
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

/// The stored row of `name`, read with full authority.
fn stored(db: &Database, name: &str) -> Row {
    let id = test_id(name);
    db.with_writer(move |conn| {
        let mut statement = conn.prepare("SELECT nickname, avatar_color, avatar, metadata, email FROM users WHERE id = ?")?;
        statement.query_row([id], |row| {
            let text =
                |index: usize| -> rusqlite::Result<Value> { Ok(row.get::<_, Option<String>>(index)?.map_or(Value::Null, Value::Text)) };
            Ok(Row::from([
                ("nickname".to_string(), text(0)?),
                ("avatar_color".to_string(), text(1)?),
                ("avatar".to_string(), text(2)?),
                ("metadata".to_string(), text(3)?),
                ("email".to_string(), text(4)?),
            ]))
        })
    })
    .expect("writer")
    .expect("row")
}

fn field_denied(result: Result<u64, WriteError>, expected: &str, case: &str) {
    match result {
        Err(WriteError::FieldDenied { field, .. }) => assert_eq!(field, expected, "{case}"),
        other => panic!("{case}: {other:?}"),
    }
}

fn update_denied(result: Result<u64, WriteError>, case: &str) {
    match result {
        Err(WriteError::RuleDenied { op, .. }) => assert_eq!(op, "update", "{case}"),
        other => panic!("{case}: {other:?}"),
    }
}

#[test]
fn a_member_writes_the_own_extra_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = database(dir.path());
    db.write(&person("alice"), vec![update("alice", &[("nickname", text("Al")), ("avatar_color", text("teal"))])]).expect("written");
    let row = stored(&db, "alice");
    assert_eq!((&row["nickname"], &row["avatar_color"]), (&text("Al"), &text("teal")));
}

#[test]
fn a_write_with_a_builtin_field_is_refused_whole() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = database(dir.path());
    let before = stored(&db, "alice");
    for (field, value) in builtin_values() {
        let result = db.write(&person("alice"), vec![update("alice", &[("nickname", text("x")), (field, value.clone())])]);
        field_denied(result, field, &format!("{field} by alice"));
        // Not `nickname`: its rule is false for olga, and the field rules run in name order.
        let result = db.write(&person("olga"), vec![update("alice", &[("avatar", text("x")), (field, value)])]);
        field_denied(result, field, &format!("{field} by olga"));
    }
    let after = stored(&db, "alice");
    assert_eq!((&after["nickname"], &after["avatar"]), (&before["nickname"], &before["avatar"]));
    assert_eq!(after["nickname"], Value::Null);
    // Built-in fields with their stored values change nothing and are not assigned, so the guard lets the write through.
    let email = before["email"].clone();
    db.write(&person("alice"), vec![update("alice", &[("nickname", text("y")), ("superuser", Value::Bool(false)), ("email", email)])])
        .expect("written");
    assert_eq!(stored(&db, "alice")["nickname"], text("y"));
}

#[test]
fn a_field_with_no_write_rule_is_refused_for_each_client() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = database(dir.path());
    let metadata = Value::Json(json!({"k": 2}));
    for (writer, target) in [("alice", "alice"), ("olga", "olga"), ("olga", "bob"), ("sam", "sam")] {
        let result = db.write(&person(writer), vec![update(target, &[("metadata", metadata.clone())])]);
        field_denied(result, "metadata", &format!("metadata of {target} by {writer}"));
    }
    // The row rule comes first; the superuser flag gives no bypass.
    update_denied(db.write(&person("sam"), vec![update("bob", &[("metadata", metadata)])]), "metadata of bob by sam");
    for name in ["alice", "olga", "bob", "sam"] {
        assert_eq!(stored(&db, name)["metadata"], text(r#"{"k":1}"#), "{name}");
    }
}

#[test]
fn a_manager_writes_avatar_of_another_user_and_not_avatar_color() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = database(dir.path());
    db.write(&person("olga"), vec![update("bob", &[("avatar", text("b.png"))])]).expect("written");
    assert_eq!(stored(&db, "bob")["avatar"], text("b.png"));
    field_denied(db.write(&person("olga"), vec![update("bob", &[("avatar_color", text("red"))])]), "avatar_color", "avatar_color by olga");
    assert_eq!(stored(&db, "bob")["avatar_color"], text("grey"));
    // A manager writes the field of a user with a higher role (owner answer 7).
    db.write(&person("adam"), vec![update("olga", &[("avatar", text("o.png"))])]).expect("written");
    assert_eq!(stored(&db, "olga")["avatar"], text("o.png"));
}

#[test]
fn a_member_cannot_write_a_field_of_another_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = database(dir.path());
    for field in ["nickname", "avatar"] {
        update_denied(db.write(&person("alice"), vec![update("bob", &[(field, text("x"))])]), &format!("{field} of bob by alice"));
        assert_eq!(stored(&db, "bob")[field], Value::Null, "{field}");
    }
}

#[test]
fn no_client_inserts_or_deletes_a_user() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = database(dir.path());
    for writer in ["alice", "olga", "sam"] {
        let row: Row = [("id".to_string(), Value::Text(test_id("new"))), ("name".to_string(), text("new"))].into();
        match db.write(&person(writer), vec![Op::Insert { collection: users(), row }]) {
            Err(WriteError::RuleDenied { op, .. }) => assert_eq!(op, "create", "an insert by {writer}"),
            other => panic!("an insert by {writer}: {other:?}"),
        }
        match db.write(&person(writer), vec![Op::Delete { collection: users(), id: test_id("bob").into() }]) {
            Err(WriteError::RuleDenied { op, .. }) => assert_eq!(op, "delete", "a delete by {writer}"),
            other => panic!("a delete by {writer}: {other:?}"),
        }
    }
    let rows = db.query(&person("olga"), &users(), None).expect("query").rows;
    assert_eq!(rows.len(), PEOPLE.len());
}

/// The extra fields of each row that `user` reads, by the row's user name.
fn visible_extra(db: &Database, user: &User, filter: Option<&Expr>) -> BTreeMap<String, BTreeSet<String>> {
    let names: BTreeMap<String, &str> = PEOPLE.iter().map(|(name, ..)| (test_id(name), *name)).collect();
    let rows = db.query(user, &users(), filter).expect("query").rows;
    rows.into_iter()
        .map(|row| {
            let Some(Value::Text(id)) = row.get("id") else { panic!("a row with no id: {row:?}") };
            let extra = row.keys().filter(|key| EXTRA_FIELDS.contains(&key.as_str())).cloned().collect();
            (names[id].to_string(), extra)
        })
        .collect()
}

fn set_of(fields: &[&str]) -> BTreeSet<String> {
    fields.iter().map(|field| (*field).to_string()).collect()
}

#[test]
fn a_guest_and_a_member_do_not_read_private_extra_fields() {
    let dir = ferrobase_testlog::private_tempdir();
    let db = database(dir.path());
    let everyone: BTreeSet<String> = PEOPLE.iter().map(|(name, ..)| (*name).to_string()).collect();
    let public = set_of(&["nickname", "avatar_color", "avatar"]);
    let all = set_of(&EXTRA_FIELDS);
    // A guest reads `metadata` and `phone` of the own row only, and no other extra field.
    let seen = visible_extra(&db, &person("gil"), None);
    assert_eq!(seen.keys().cloned().collect::<BTreeSet<_>>(), everyone);
    for (name, fields) in &seen {
        assert_eq!(fields, &if name == "gil" { set_of(&["metadata", "phone"]) } else { BTreeSet::new() }, "gil reads {name}");
    }
    // A member reads `metadata` and `phone` of the own row only.
    let seen = visible_extra(&db, &person("alice"), None);
    assert_eq!(seen.keys().cloned().collect::<BTreeSet<_>>(), everyone);
    for (name, fields) in &seen {
        assert_eq!(fields, if name == "alice" { &all } else { &public }, "alice reads {name}");
    }
    // A manager reads each extra field of each row.
    let seen = visible_extra(&db, &person("olga"), None);
    assert_eq!(seen.keys().cloned().collect::<BTreeSet<_>>(), everyone);
    assert!(seen.values().all(|fields| *fields == all), "{seen:?}");
    // A filter reads no hidden value. No filter reads a json field (`metadata IS NULL` is an invalid expression for each
    // user), and a guest's filter on a field whose read rule is false for each row of a guest is refused whole.
    let is_null = |field: &str| Expr::IsNull(Box::new(Expr::Field(field.into())));
    for reader in ["alice", "olga"] {
        match db.query(&person(reader), &users(), Some(&is_null("metadata"))) {
            Err(QueryError::InvalidExpression(ExprError::JsonOperand { field })) => assert_eq!(field, "metadata"),
            other => panic!("a filter on metadata by {reader}: {other:?}"),
        }
    }
    match db.query(&person("gil"), &users(), Some(&is_null("avatar_color"))) {
        Err(QueryError::InvalidExpression(ExprError::HiddenField { field })) => assert_eq!(field, "avatar_color"),
        other => panic!("a filter on avatar_color by gil: {other:?}"),
    }
    // The positive control: each stored `avatar_color` is `grey`, and each reader who may read it matches each row.
    let grey = Expr::Eq(Box::new(Expr::Field("avatar_color".into())), Box::new(Expr::Value(Scalar::Text("grey".into()))));
    for reader in ["alice", "olga"] {
        let matched: BTreeSet<String> = visible_extra(&db, &person(reader), Some(&grey)).into_keys().collect();
        assert_eq!(matched, everyone, "{reader} reads each avatar_color");
    }
    // A hidden `phone` (a row-dependent read rule) is null for the reader: alice's filter matches each row but hers.
    let others: BTreeSet<String> = everyone.iter().filter(|name| *name != "alice").cloned().collect();
    let matched: BTreeSet<String> = visible_extra(&db, &person("alice"), Some(&is_null("phone"))).into_keys().collect();
    assert_eq!(matched, others);
    let matched: BTreeSet<String> = visible_extra(&db, &person("olga"), Some(&is_null("phone"))).into_keys().collect();
    assert!(matched.is_empty(), "the positive control: a manager reads each phone: {matched:?}");
    // An order on `phone` (nulls last) sorts a hidden value as null: alice's own row is first, though `555-adam` is less.
    assert_eq!(ordered_by_phone(&db, "alice").first().map(String::as_str), Some("alice"));
    assert_eq!(ordered_by_phone(&db, "olga"), ["adam", "alice", "bob", "gil", "olga", "sam"], "the positive control");
}

/// The user names of the rows that `reader` reads, in the order of `phone` (ascending, nulls last).
fn ordered_by_phone(db: &Database, reader: &str) -> Vec<String> {
    let names: BTreeMap<String, &str> = PEOPLE.iter().map(|(name, ..)| (test_id(name), *name)).collect();
    let order = [OrderTerm { field: "phone".into(), direction: Direction::Asc, nulls: Nulls::Last }];
    let rows = db.query_ordered(&person(reader), &users(), None, &order, &Extent::All).expect("ordered query").rows;
    rows.iter()
        .map(|row| match row.get("id") {
            Some(Value::Text(id)) => names[id].to_string(),
            _ => panic!("a row with no id: {row:?}"),
        })
        .collect()
}

#[test]
fn an_app_with_no_extension_has_the_builtin_text() {
    let r = roles(&["owner", "admin"]);
    let (text, fields) = ferrobase::core_package::compiled_schema_with_users(&r, None).expect("valid");
    assert_eq!(text, ferrobase::core_package::compiled_schema(&r).expect("valid"));
    assert!(fields.is_empty());
    let schema = ferrobase::core_package::schema_with_users(&r, None).expect("valid");
    assert!(schema.collections[&users()].rules.update.is_none());
    // The positive control: an extension gives the update rule.
    let schema = ferrobase::core_package::schema_with_users(&r, Some(EXTENSION)).expect("valid");
    assert!(schema.collections[&users()].rules.update.is_some());
}

#[test]
fn a_marker_in_a_wrong_place_of_users_ts_is_refused_with_the_file_name() {
    let extension = EXTENSION.replace(r#""phone": {"#, r#""phone": {"default": "$managerRoles","#);
    let error = ferrobase::core_package::compiled_schema_with_users(&roles(&["owner"]), Some(&extension)).expect_err("refused");
    let message = error.to_string();
    assert!(message.contains("users.ts: the marker \"$managerRoles\" is at collections.users.fields.phone.default"), "{message}");
}

// ---- the paths that make users, with the real binary ----

const PASSWORD: &str = "a long password of a cli user";

/// The `level` of the user with `email` in the database of `data`.
fn level_of(data: &Path, email: &str) -> Option<i64> {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open");
    conn.query_row("SELECT level FROM users WHERE email = ?1", [email], |row| row.get(0)).expect("the user")
}

/// `auth create-user` of `email` (role `member`), with a password or with `--invite`; through the control socket while a
/// server runs on `data`, else directly.
fn create_user(data: &Path, email: &str, invite: bool) {
    let mut args = vec!["create-user", "--email", email, "--role", "member"];
    args.push(if invite { "--invite" } else { "--password-stdin" });
    let answer = crate::common::auth_json(data, &args, &format!("{PASSWORD}\n"));
    assert_eq!(answer["ok"], true, "{email}: {answer}");
}

/// The setup token that `serve` writes to stderr while no superuser exists, and the URL of its ready line. The rest of
/// stderr is read on its own thread, so that the server never waits for a full pipe.
fn setup_token(child: &mut std::process::Child) -> (String, String) {
    use std::io::BufRead as _;
    let mut stderr = std::io::BufReader::new(child.stderr.take().expect("stderr"));
    let prefix = ferrobase_auth::setup::SETUP_LINE_PREFIX;
    let mut line = String::new();
    let token = loop {
        line.clear();
        assert!(stderr.read_line(&mut line).expect("a line") > 0, "no setup line");
        if let Some(rest) = line.trim_end().strip_prefix(prefix) {
            break rest.to_string();
        }
    };
    ferrobase_log::spawn_thread(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let mut ready = String::new();
    std::io::BufReader::new(child.stdout.take().expect("stdout")).read_line(&mut ready).expect("a line");
    let ready: serde_json::Value = serde_json::from_str(&ready).expect("the ready line");
    (token, ready["url"].as_str().expect("url").to_string())
}

/// Each path that makes a user (ruling 11: `create-user` beside a server and with no server, `--invite`, and the
/// first-owner setup) makes a user whose extra field has its default.
#[test]
fn setup_invite_and_create_user_make_users_with_extra_fields() {
    let app = crate::common::example_copy();
    std::fs::write(
        app.path().join("users.ts"),
        "import { and, extendUsers, int, text } from '@ferrobase/client/schema'\n\
         export default extendUsers({\n\
         \x20   fields: { nickname: text(), level: int({ default: 1 }) },\n\
         \x20   fieldRules: { nickname: { read: () => and() }, level: { read: () => and() } },\n\
         })\n",
    )
    .expect("users.ts");
    let generated = crate::common::guarded_output(&mut crate::common::ferrobase(&[
        "migrate",
        "generate",
        "--app",
        app.path().to_str().expect("path"),
        "--package",
        "app",
        "--name",
        "fields",
    ]));
    assert!(generated.status.success(), "{}", String::from_utf8_lossy(&generated.stderr));
    let settings = ["--set", "auth.roles=admin,member,guest", "--set", "auth.managerRoles=admin"];

    let data = ferrobase_testlog::private_tempdir();
    let server = crate::common::start_app_with(app.path(), data.path(), &settings);
    create_user(data.path(), "beside@example.test", false);
    assert_eq!(level_of(data.path(), "beside@example.test"), Some(1), "beside a server");
    drop(server);
    create_user(data.path(), "direct@example.test", false);
    assert_eq!(level_of(data.path(), "direct@example.test"), Some(1), "with no server");
    create_user(data.path(), "invited@example.test", true);
    assert_eq!(level_of(data.path(), "invited@example.test"), Some(1), "an invite");

    let fresh = ferrobase_testlog::private_tempdir();
    let child = crate::common::serve_command(app.path(), fresh.path())
        .args(settings)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("serve");
    // The guard stops the server (SIGTERM) when the test ends, also on a failed assert.
    let mut server = crate::common::Server { child, url: String::new() };
    let (token, url) = setup_token(&mut server.child);
    let body = json!({"token": token, "id": test_id("owner"), "email": "owner@example.test", "name": "Owner", "password": PASSWORD});
    let answer = ureq::post(&format!("{url}/api/auth/setup")).set("Content-Type", "application/json").send_string(&body.to_string());
    let status = match answer {
        Ok(response) => response.status(),
        Err(ureq::Error::Status(status, response)) => panic!("{status}: {}", response.into_string().unwrap_or_default()),
        Err(error) => panic!("{error}"),
    };
    assert_eq!(status, 200);
    assert_eq!(level_of(fresh.path(), "owner@example.test"), Some(1), "the first-owner setup");
    drop(server);
}

// ---- a file field on users ----

/// `users.ts` of the file tests: `avatar` (PNG only, at most 64 KiB) that each user reads and the user of the row or a
/// manager writes, and `private_avatar` (PNG, with one thumbnail size) that only the user of the row or a manager
/// reads and only the user of the row writes.
const FILE_FIELDS: &str = "import { and, eq, extendUsers, file, user, userOrManager } from '@ferrobase/client/schema'\n\
export default extendUsers({\n\
\x20   fields: {\n\
\x20       avatar: file({ types: ['image/png'], maxBytes: 65536 }),\n\
\x20       private_avatar: file({ types: ['image/png'], thumbs: ['64x64'] }),\n\
\x20   },\n\
\x20   fieldRules: {\n\
\x20       avatar: { read: () => and(), write: userOrManager },\n\
\x20       private_avatar: { read: userOrManager, write: (row) => eq(row.id, user.id) },\n\
\x20   },\n\
})\n";

/// The settings of a start with the roles of the file tests: `admin` is the one manager role.
const MANAGER_SETTINGS: [&str; 4] = ["--set", "auth.roles=admin,member,guest", "--set", "auth.managerRoles=admin"];

/// Runs `ferrobase migrate <command> --app <app> <more>` to its end.
fn migrate_app(command: &str, app: &Path, more: &[&str]) -> std::process::Output {
    let mut args = vec!["migrate", command, "--app", app.to_str().expect("path")];
    args.extend_from_slice(more);
    crate::common::guarded_output(&mut crate::common::ferrobase(&args))
}

/// Makes the user `name` with the role `admin` (a manager role of [`MANAGER_SETTINGS`]) through the control socket of
/// the server on `data`, and gives its token.
fn admin_token(data: &Path, name: &str) -> String {
    let (id, email) = (test_id(name), format!("{name}@example.test"));
    let created = crate::common::auth_json(
        data,
        &["create-user", "--id", &id, "--email", &email, "--role", "admin", "--password-stdin"],
        "a long password of a test admin\n",
    );
    assert_eq!(created["ok"], true, "{created}");
    crate::common::token_for(data, name)
}

/// Asserts that `output` ended with `code`, and gives its stdout and stderr.
fn ended_with(output: &std::process::Output, code: i32) -> (String, String) {
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned());
    assert_eq!(output.status.code(), Some(code), "stdout: {stdout}\nstderr: {stderr}");
    (stdout, stderr)
}

/// An 8 × 8 PNG of one colour, whose red part is `shade`.
fn png(shade: u8) -> Vec<u8> {
    let image = image::RgbImage::from_pixel(8, 8, image::Rgb([shade, 64, 128]));
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).expect("png");
    out.into_inner()
}

/// `POST /api/files` of `bytes` as `content_type` with the bearer `token`: the id of the new file.
fn upload(url: &str, token: &str, name: &str, content_type: &str, bytes: &[u8]) -> String {
    let response = ureq::post(&format!("{url}/api/files"))
        .set("authorization", &format!("Bearer {token}"))
        .set("x-file-name", name)
        .set("content-type", content_type)
        .send_bytes(bytes)
        .expect("upload");
    let body: serde_json::Value = serde_json::from_str(&response.into_string().expect("body")).expect("json");
    body["id"].as_str().unwrap_or_else(|| panic!("no id: {body}")).to_string()
}

/// `GET <path>` with the bearer `token` (none when `None`): the status and the bytes of the answer.
fn get(url: &str, path: &str, token: Option<&str>) -> (u16, Vec<u8>) {
    let mut request = ureq::get(&format!("{url}{path}"));
    if let Some(token) = token {
        request = request.set("authorization", &format!("Bearer {token}"));
    }
    let response = match request.call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("{path}: {error}"),
    };
    let status = response.status();
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes).expect("body");
    (status, bytes)
}

/// A row of `_file_refs`: (file, collection, record, field).
type FileRef = (String, String, String, String);

/// The `_file_refs` rows of the database of `data`, and the ids of `_files`, read on a read-only connection.
fn file_rows(data: &Path) -> (BTreeSet<FileRef>, BTreeSet<String>) {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open");
    let refs = conn
        .prepare("SELECT file, collection, record, field FROM _file_refs")
        .expect("refs")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .expect("refs")
        .map(Result::unwrap)
        .collect();
    let files =
        conn.prepare("SELECT id FROM _files").expect("files").query_map([], |row| row.get(0)).expect("files").map(Result::unwrap).collect();
    (refs, files)
}

/// The references of `data` of the field `field` of `users`, as (file, record).
fn users_refs(data: &Path, field: &str) -> BTreeSet<(String, String)> {
    file_rows(data)
        .0
        .into_iter()
        .filter(|(_, collection, _, name)| collection == "users" && name == field)
        .map(|(file, _, record, _)| (file, record))
        .collect()
}

/// The update of the row of `user` in `users` that sets `field` to `value`.
fn set_users_field(user: &str, field: &str, value: &str) -> serde_json::Value {
    json!([{"op": "update", "collection": "users", "id": test_id(user), "set": {field: value}}])
}

/// The whole path of a file field on `users`: alice uploads a PNG and writes it to her `avatar`; bob reads her row and
/// the file; a second file replaces the first, which is freed; a text file is refused by the type of the field; a file
/// of `private_avatar` is hidden from bob and from a request with no bearer; and `migrate down` of the app frees the
/// files of both fields.
#[tokio::test]
async fn an_avatar_file_on_users_is_uploaded_read_replaced_and_freed() {
    let app = crate::common::example_copy();
    std::fs::write(app.path().join("users.ts"), FILE_FIELDS).expect("users.ts");
    let (stdout, _) = ended_with(&migrate_app("generate", app.path(), &["--package", "app", "--name", "avatars"]), 0);
    assert_eq!(stdout, "migrations/0001_avatars.sql\n");
    let file = std::fs::read_to_string(app.path().join("migrations/0001_avatars.sql")).expect("file");
    let (_, down) = file.split_once("-- down").unwrap_or_else(|| panic!("no down section: {file}"));
    assert!(down.contains("-- This step frees the files of: users.avatar\n"), "{file}");
    assert!(down.contains("-- This step frees the files of: users.private_avatar\n"), "{file}");

    let data = ferrobase_testlog::private_tempdir();
    let server = crate::common::start_app_with(app.path(), data.path(), &MANAGER_SETTINGS);
    let url = server.url.clone();
    let (alice_token, bob_token) = (crate::common::token_for(data.path(), "alice"), crate::common::token_for(data.path(), "bob"));
    let (mut alice, _) = crate::common::connect_as(server.port(), data.path(), "alice", None).await;

    let first_bytes = png(1);
    let first = upload(&url, &alice_token, "a.png", "image/png", &first_bytes);
    let written = alice.write("w1", set_users_field("alice", "avatar", &first)).await;
    assert_eq!(written["ok"], true, "{written}");
    assert_eq!(users_refs(data.path(), "avatar"), BTreeSet::from([(first.clone(), test_id("alice"))]));

    let (mut bob, _) = crate::common::connect_as(server.port(), data.path(), "bob", None).await;
    bob.send(json!({"t": "sub", "id": "s1", "collection": "users", "where": null})).await;
    let rows = loop {
        let message = bob.next().await;
        if message["t"] == "snapshot" {
            break message["rows"].as_array().expect("rows").clone();
        }
    };
    let row = rows.iter().find(|row| row["id"] == test_id("alice")).unwrap_or_else(|| panic!("no alice: {rows:?}"));
    assert_eq!(row["avatar"], first.as_str(), "{row}");
    assert_eq!(get(&url, &format!("/api/files/{first}"), Some(&bob_token)), (200, first_bytes));

    // A second file replaces the first: the first has no reference and no row any more.
    let second = upload(&url, &alice_token, "b.png", "image/png", &png(2));
    let written = alice.write("w2", set_users_field("alice", "avatar", &second)).await;
    assert_eq!(written["ok"], true, "{written}");
    assert_eq!(users_refs(data.path(), "avatar"), BTreeSet::from([(second.clone(), test_id("alice"))]));
    let (refs, files) = file_rows(data.path());
    assert!(refs.iter().all(|(file, ..)| *file != first) && !files.contains(&first), "the first file is not freed: {refs:?} {files:?}");

    let text_file = upload(&url, &alice_token, "c.txt", "text/plain", b"not an image");
    let refused = alice.write("w3", set_users_field("alice", "avatar", &text_file)).await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["error"]["code"], "invalid_row", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("field \"avatar\": the type text/plain is not one of image/png"), "{refused}");
    assert_eq!(
        users_refs(data.path(), "avatar"),
        BTreeSet::from([(second.clone(), test_id("alice"))]),
        "the refused write changed the field"
    );

    // `private_avatar` is read only by the user of the row or a manager: bob (a member) and a request with no bearer get
    // 404 for the file and its thumbnail, as for a file that does not exist.
    let private_bytes = png(3);
    let private = upload(&url, &alice_token, "p.png", "image/png", &private_bytes);
    let written = alice.write("w4", set_users_field("alice", "private_avatar", &private)).await;
    assert_eq!(written["ok"], true, "{written}");
    let (file_path, thumb_path) = (format!("/api/files/{private}"), format!("/api/files/{private}/thumb/64x64"));
    assert_eq!(get(&url, &file_path, Some(&bob_token)).0, 404, "bob reads the private file");
    assert_eq!(get(&url, &thumb_path, Some(&bob_token)).0, 404, "bob reads the thumbnail of the private file");
    assert_eq!(get(&url, &file_path, None).0, 404, "no bearer reads the private file");
    assert_eq!(get(&url, &thumb_path, None).0, 404, "no bearer reads the thumbnail of the private file");
    assert_eq!(get(&url, &file_path, Some(&alice_token)), (200, private_bytes));
    assert_eq!(get(&url, &thumb_path, Some(&alice_token)).0, 200, "alice reads the thumbnail of her private file");

    // A manager (carol, an admin) reads the private file, but its write rule lets only the user of the row write it.
    let carol_token = admin_token(data.path(), "carol");
    assert_eq!(get(&url, &file_path, Some(&carol_token)), (200, png(3)), "a manager reads the private file");
    assert_eq!(get(&url, &thumb_path, Some(&carol_token)).0, 200, "a manager reads the thumbnail of the private file");
    let (mut carol, _) = crate::common::connect_as(server.port(), data.path(), "carol", None).await;
    let other = upload(&url, &carol_token, "o.png", "image/png", &png(5));
    let refused = carol.write("w5", set_users_field("alice", "private_avatar", &other)).await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["error"]["code"], "rule_denied", "{refused}");
    assert_eq!(
        users_refs(data.path(), "private_avatar"),
        BTreeSet::from([(private.clone(), test_id("alice"))]),
        "the refused write changed the field"
    );
    drop((alice, bob, carol, server));

    let down = migrate_app("down", app.path(), &["--data", data.path().to_str().expect("path"), "--package", "app", "--to", "none"]);
    let (stdout, _) = ended_with(&down, 0);
    assert_eq!(stdout, "reversed app/0001_avatars.sql\n");
    assert_eq!(users_refs(data.path(), "avatar"), BTreeSet::new(), "the down kept a reference of avatar");
    assert_eq!(users_refs(data.path(), "private_avatar"), BTreeSet::new(), "the down kept a reference of private_avatar");
    let (_, files) = file_rows(data.path());
    assert!(!files.contains(&second) && !files.contains(&private), "the down did not free the files: {files:?}");
}

/// The names of the columns of `users` in the database of `data`, and the value of `avatar` in the row of `user`
/// (`None` when the column does not exist).
fn avatar_column(data: &Path, user: &str) -> (BTreeSet<String>, Option<Option<String>>) {
    let conn =
        ferrobase_data::connection::open_with_flags(data.join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open");
    let columns: BTreeSet<String> = conn
        .prepare("SELECT name FROM pragma_table_info('users')")
        .expect("columns")
        .query_map([], |row| row.get(0))
        .expect("columns")
        .map(Result::unwrap)
        .collect();
    let value = columns
        .contains("avatar")
        .then(|| conn.query_row("SELECT avatar FROM users WHERE id = ?1", [test_id(user)], |row| row.get(0)).expect("the row"));
    (columns, value)
}

/// A file field removed from `users.ts`: `generate --package app --allow-drop users.avatar` writes an up part that frees
/// the files of the field and drops its column, and a down part that adds the column back with no file step. The start
/// runs the up part on a real data directory: the references of the field are gone and its files are freed (the sweep
/// of a start keeps a reference of a field that the schema does not name, so only the free step of the file can free
/// them). `migrate down` adds the column back, empty: the files stay freed, as the loss line of the up part says.
#[tokio::test]
async fn a_removed_avatar_file_field_frees_its_files() {
    let app = crate::common::example_copy();
    let header = "import { and, extendUsers, file, text, userOrManager } from '@ferrobase/client/schema'\n";
    let both = format!(
        "{header}export default extendUsers({{ fields: {{ nickname: text(), avatar: file({{ types: ['image/png'] }}) }}, \
         fieldRules: {{ nickname: {{ read: () => and() }}, avatar: {{ read: () => and(), write: userOrManager }} }} }})\n"
    );
    std::fs::write(app.path().join("users.ts"), both).expect("users.ts");
    ended_with(&migrate_app("generate", app.path(), &["--package", "app", "--name", "fields"]), 0);

    let data = ferrobase_testlog::private_tempdir();
    let server = crate::common::start_app_with(app.path(), data.path(), &MANAGER_SETTINGS);
    let token = crate::common::token_for(data.path(), "alice");
    let (mut alice, _) = crate::common::connect_as(server.port(), data.path(), "alice", None).await;
    let avatar = upload(&server.url, &token, "a.png", "image/png", &png(4));
    let written = alice.write("w1", set_users_field("alice", "avatar", &avatar)).await;
    assert_eq!(written["ok"], true, "{written}");
    drop((alice, server));
    assert_eq!(users_refs(data.path(), "avatar"), BTreeSet::from([(avatar.clone(), test_id("alice"))]));

    let only_nickname = format!(
        "{header}export default extendUsers({{ fields: {{ nickname: text() }}, fieldRules: {{ nickname: {{ read: () => and() }} }} }})\n"
    );
    std::fs::write(app.path().join("users.ts"), only_nickname).expect("users.ts");
    let (_, stderr) = ended_with(&migrate_app("generate", app.path(), &["--package", "app", "--name", "drop_avatar"]), 3);
    assert!(stderr.contains("--allow-drop users.avatar"), "{stderr}");
    let generated = migrate_app("generate", app.path(), &["--package", "app", "--name", "drop_avatar", "--allow-drop", "users.avatar"]);
    let (stdout, _) = ended_with(&generated, 0);
    assert_eq!(stdout, "migrations/0002_drop_avatar.sql\n");
    let file = std::fs::read_to_string(app.path().join("migrations/0002_drop_avatar.sql")).expect("file");
    let (up, down) = file.split_once("-- down").unwrap_or_else(|| panic!("no down section: {file}"));
    assert!(up.contains("-- This step loses the data of: users.avatar\n"), "{file}");
    assert!(up.contains("-- This step frees the files of: users.avatar\n"), "{file}");
    assert!(up.contains(r#"ALTER TABLE "users" DROP COLUMN "avatar";"#), "{file}");
    assert!(down.contains(r#"ALTER TABLE "users" ADD COLUMN "avatar" TEXT"#), "{file}");
    assert!(!down.contains("-- This step"), "the down part adds an empty column and has no step: {file}");
    ended_with(&migrate_app("check", app.path(), &[]), 0);

    drop(crate::common::start_app_with(app.path(), data.path(), &MANAGER_SETTINGS));
    let (columns, _) = avatar_column(data.path(), "alice");
    assert!(!columns.contains("avatar") && columns.contains("nickname"), "{columns:?}");
    assert_eq!(users_refs(data.path(), "avatar"), BTreeSet::new(), "the drop kept a reference of the field");
    let (refs, files) = file_rows(data.path());
    assert!(refs.iter().all(|(file, ..)| *file != avatar) && !files.contains(&avatar), "the file is not freed: {refs:?} {files:?}");

    let down = migrate_app("down", app.path(), &["--data", data.path().to_str().expect("path"), "--package", "app", "--to", "0001_fields"]);
    let (stdout, _) = ended_with(&down, 0);
    assert_eq!(stdout, "reversed app/0002_drop_avatar.sql\n");
    let (columns, value) = avatar_column(data.path(), "alice");
    assert!(columns.contains("avatar"), "{columns:?}");
    assert_eq!(value, Some(None), "the column comes back with no file");
    assert!(!file_rows(data.path()).1.contains(&avatar), "the down brought the freed file back");
}
