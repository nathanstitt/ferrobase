//! `exists` in rule SQL: `RowRule::to_sql` (a query over the collection's table, alias `r`) and
//! `RowRule::to_candidate_sql` (one row that is not in the table: its fields are bound values).
//!
//! The tables are `STRICT`, from the test DDL helper. Foreign keys are off on these connections, so a
//! relation can hold any text: the SQL compares values, it does not follow keys.
use std::collections::BTreeMap;

use ferrobase_data::{
    CollectionName, Exists, Expr, Operand, PackageName, Row, RowRule, RuleTree, Scalar, Schema, User, UserValue, Value, test_id,
};
use proptest::prelude::*;
use rusqlite::Connection;

use crate::support;
use crate::two_valued;

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "projects": { "fields": { "name": { "type": "text", "required": false } }, "indexes": [], "rules": {} },
        "members": {
            "fields": {
                "user": { "type": "text", "required": false },
                "project": { "type": "relation", "target": "projects", "onDelete": "restrict", "required": false },
                "level": { "type": "int", "required": false },
                "score": { "type": "real", "required": false },
                "admin": { "type": "bool", "required": false }
            },
            "indexes": [],
            "rules": {}
        },
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": false },
                "project": { "type": "relation", "target": "projects", "onDelete": "restrict", "required": false },
                "rank": { "type": "int", "required": false },
                "weight": { "type": "real", "required": false },
                "flag": { "type": "bool", "required": false },
                "parent": { "type": "relation", "target": "notes", "onDelete": "setNull", "required": false }
            },
            "indexes": [],
            "rules": {}
        },
        "tags": { "fields": { "name": { "type": "text", "required": false } }, "indexes": [], "rules": {} }
    }
}"#;

fn schema() -> Schema {
    let mut schema = Schema::from_compiled(&PackageName::parse("t").unwrap(), SCHEMA).unwrap();
    schema.validate().unwrap();
    schema
}

fn name(short: &str) -> CollectionName {
    CollectionName::parse(&format!("t/{short}")).unwrap()
}

/// The collection of the rules under test.
fn notes() -> CollectionName {
    name("notes")
}

/// An in-memory database with the schema's tables, foreign keys off.
fn open(schema: &Schema) -> Connection {
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    // The bundled SQLite turns foreign keys on by default.
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    conn.execute_batch(&support::ddl(schema)).unwrap();
    conn
}

/// For each collection: the columns that a row can give, and the static `INSERT` of all of them. A column that a row
/// does not give is null, as in a table whose fields have no default.
const INSERTS: &[(&str, &[&str], &str)] = &[
    ("projects", &["id", "name"], r#"INSERT INTO "t_projects" ("id", "name") VALUES (?, ?)"#),
    (
        "members",
        &["id", "user", "project", "level", "score", "admin"],
        r#"INSERT INTO "t_members" ("id", "user", "project", "level", "score", "admin") VALUES (?, ?, ?, ?, ?, ?)"#,
    ),
    (
        "notes",
        &["id", "owner", "project", "rank", "weight", "flag", "parent"],
        r#"INSERT INTO "t_notes" ("id", "owner", "project", "rank", "weight", "flag", "parent") VALUES (?, ?, ?, ?, ?, ?, ?)"#,
    ),
    ("tags", &["id", "name"], r#"INSERT INTO "t_tags" ("id", "name") VALUES (?, ?)"#),
];

fn insert(conn: &Connection, collection: &str, cells: &[(&str, Scalar)]) {
    let (_, columns, sql) = INSERTS.iter().find(|(name, _, _)| *name == collection).expect("a collection with an insert");
    assert!(cells.iter().all(|(cell, _)| columns.contains(cell)), "a cell of {collection} that is not a column: {cells:?}");
    let values: Vec<Scalar> = columns
        .iter()
        .map(|column| cells.iter().find(|(cell, _)| cell == column).map_or(Scalar::Null, |(_, value)| value.clone()))
        .collect();
    conn.execute(sql, rusqlite::params_from_iter(values.iter())).unwrap();
}

fn text(value: &str) -> Scalar {
    Scalar::Text(value.into())
}

fn user(id: &str, role: &str) -> User {
    ferrobase_data::test_user(id, role)
}

fn alice() -> User {
    user(&test_id("alice"), "member")
}

fn field(name: &str) -> Operand {
    Operand::Field(name.into())
}

fn literal(value: Scalar) -> Operand {
    Operand::Value(value)
}

fn exists(collection: &str, pairs: Vec<(&str, Operand)>) -> RuleTree {
    RuleTree::Exists(Exists {
        collection: name(collection),
        pairs: pairs.into_iter().map(|(other, operand)| (other.to_string(), operand)).collect(),
        through: None,
    })
}

fn condition(expr: Expr) -> RuleTree {
    RuleTree::Condition(expr)
}

fn eq(a: Expr, b: Expr) -> Expr {
    Expr::Eq(Box::new(a), Box::new(b))
}

fn rule(tree: RuleTree) -> RowRule {
    let rule = RowRule::new(tree);
    assert!(rule.pure().is_none(), "the test rule has an exists");
    rule
}

/// The ids of the notes for which the rule's SQL is 1. Panics when the condition is not 0 or 1 for a row.
fn matching(conn: &Connection, schema: &Schema, rule: &RowRule, user: &User) -> Vec<String> {
    let (condition, params) = rule.to_sql(schema, &notes(), user);
    let sql = format!("SELECT \"id\", {condition} FROM \"{}\" AS r ORDER BY \"id\"", name("notes").table());
    let mut statement = conn.prepare(&sql).unwrap();
    let rows = statement
        .query_map(rusqlite::params_from_iter(params.iter()), |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)))
        .unwrap();
    let mut ids = Vec::new();
    for row in rows {
        let (id, value) = row.unwrap();
        // A condition part is 1, 0 or NULL (unknown); only 1 keeps the row.
        match value {
            Some(1) => ids.push(id),
            Some(0) | None => {}
            other => panic!("the condition gave {other:?} for {id}: {condition}"),
        }
    }
    ids
}

// Allowed text built from a variable in this file: the statements below that embed `condition` run the SQL that the
// rule compiler under test generates, as the product runs it.

/// The fixture of the fixed tests.
///
/// members: m1 (alice, p1, level 1, score 1.0, admin), m2 (bob, p2, null, null, not admin), m3 (all null but level 2, score 2.5).
/// notes: n1 (alice, p1, rank 1, weight 1.0, flag, no parent), n2 (bob, p2, 2, 2.0, not flag, parent n1),
/// n3 (all null, parent n2), n4 (carol, p3, 3, 0.5, not flag, parent n1). projects: p1, p2. tags: none.
fn fixture() -> (Schema, Connection) {
    let schema = schema();
    let conn = open(&schema);
    let null = || Scalar::Null;
    for name in ["p1", "p2"] {
        insert(&conn, "projects", &[("id", text(&test_id(name)))]);
    }
    let member = |id: &str, user: Scalar, project: Scalar, level: Scalar, score: Scalar, admin: Scalar| {
        insert(
            &conn,
            "members",
            &[("id", text(id)), ("user", user), ("project", project), ("level", level), ("score", score), ("admin", admin)],
        );
    };
    member(&test_id("m1"), text(&test_id("alice")), text(&test_id("p1")), Scalar::Int(1), Scalar::Real(1.0), Scalar::Bool(true));
    member(&test_id("m2"), text(&test_id("bob")), text(&test_id("p2")), null(), null(), Scalar::Bool(false));
    member(&test_id("m3"), null(), null(), Scalar::Int(2), Scalar::Real(2.5), null());
    let note = |id: &str, owner: Scalar, project: Scalar, rank: Scalar, weight: Scalar, flag: Scalar, parent: Scalar| {
        let cells = [
            ("id", text(id)),
            ("owner", owner),
            ("project", project),
            ("rank", rank),
            ("weight", weight),
            ("flag", flag),
            ("parent", parent),
        ];
        insert(&conn, "notes", &cells);
    };
    note(&test_id("n1"), text(&test_id("alice")), text(&test_id("p1")), Scalar::Int(1), Scalar::Real(1.0), Scalar::Bool(true), null());
    note(
        &test_id("n2"),
        text(&test_id("bob")),
        text(&test_id("p2")),
        Scalar::Int(2),
        Scalar::Real(2.0),
        Scalar::Bool(false),
        text(&test_id("n1")),
    );
    note(&test_id("n3"), null(), null(), null(), null(), null(), text(&test_id("n2")));
    note(
        &test_id("n4"),
        text(&test_id("carol")),
        text(&test_id("p3")),
        Scalar::Int(3),
        Scalar::Real(0.5),
        Scalar::Bool(false),
        text(&test_id("n1")),
    );
    (schema, conn)
}

/// The ids of the names in `list`: each is `test_id` of its name.
fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| test_id(name)).collect()
}

#[test]
fn a_pair_against_the_user_id_or_role_reads_no_field_of_the_row() {
    let (schema, conn) = fixture();
    let by_id = rule(exists("members", vec![("user", Operand::User(UserValue::Id))]));
    assert_eq!(matching(&conn, &schema, &by_id, &alice()), ids(&["n1", "n2", "n3", "n4"]));
    assert_eq!(matching(&conn, &schema, &by_id, &user(&test_id("carol"), "member")), ids(&[]));
    let by_role = rule(exists("members", vec![("user", Operand::User(UserValue::Role))]));
    assert_eq!(matching(&conn, &schema, &by_role, &user(&test_id("carol"), &test_id("bob"))), ids(&["n1", "n2", "n3", "n4"]));
    assert_eq!(matching(&conn, &schema, &by_role, &user(&test_id("bob"), "admin")), ids(&[]));
}

#[test]
fn a_pair_against_a_row_field_and_the_user() {
    let (schema, conn) = fixture();
    let member_of_project = rule(exists("members", vec![("project", field("project")), ("user", Operand::User(UserValue::Id))]));
    assert_eq!(matching(&conn, &schema, &member_of_project, &alice()), ids(&["n1"]));
    assert_eq!(matching(&conn, &schema, &member_of_project, &user(&test_id("bob"), "member")), ids(&["n2"]));
}

#[test]
fn a_pair_against_a_literal() {
    let (schema, conn) = fixture();
    let level = |value: Scalar| rule(exists("members", vec![("level", literal(value))]));
    assert_eq!(matching(&conn, &schema, &level(Scalar::Int(2)), &alice()), ids(&["n1", "n2", "n3", "n4"]));
    assert_eq!(matching(&conn, &schema, &level(Scalar::Int(5)), &alice()), ids(&[]));
    let injection = rule(exists("members", vec![("user", literal(text("x' OR 1=1; DROP TABLE t_members;--")))]));
    let (sql, params) = injection.to_sql(&schema, &notes(), &alice());
    assert!(!sql.contains("DROP") && params.contains(&text("x' OR 1=1; DROP TABLE t_members;--")), "{sql}");
    assert_eq!(matching(&conn, &schema, &injection, &alice()), ids(&[]));
}

#[test]
fn null_equals_null_on_either_side_and_on_both() {
    let (schema, conn) = fixture();
    // n3's project is null and m3's project is null: they match. n4's p3 has no member.
    let same_project = rule(exists("members", vec![("project", field("project"))]));
    assert_eq!(matching(&conn, &schema, &same_project, &alice()), ids(&["n1", "n2", "n3"]));
    // a null on the other side only does not match a value: n4's rank 3 is not m2's null level.
    let same_rank = rule(exists("members", vec![("level", field("rank"))]));
    assert_eq!(matching(&conn, &schema, &same_rank, &alice()), ids(&["n1", "n2", "n3"]));
    // a null literal in a pair is refused (`RowRule::check`, which `Schema::validate` runs)
    let mut refused = schema.clone();
    let notes_collection = refused.collections.get_mut(&notes()).expect("the notes collection");
    notes_collection.rules.read = Some(RowRule::new(exists("members", vec![("admin", literal(Scalar::Null))])));
    let error = refused.validate().unwrap_err().to_string();
    assert!(error.contains(r#"a pair of "_on" cannot hold a null literal"#), "{error}");
    // a null on the row side only: n3's owner is null, and every member with a null user (m3) matches it
    let same_user = rule(exists("members", vec![("user", field("owner"))]));
    assert_eq!(matching(&conn, &schema, &same_user, &alice()), ids(&["n1", "n2", "n3"]));
}

/// SQLite binds a NaN as NULL, so a NaN literal in a pair would match a null column: `RowRule::check` refuses
/// it, and the SQL fails closed for a tree built in code.
#[test]
fn a_nan_literal_in_a_pair_is_refused_and_fails_closed() {
    let (schema, conn) = fixture();
    let nan = || exists("members", vec![("score", literal(Scalar::Real(f64::NAN)))]);
    let mut refused = schema.clone();
    let notes_collection = refused.collections.get_mut(&notes()).expect("the notes collection");
    notes_collection.rules.read = Some(RowRule::new(nan()));
    let error = refused.validate().unwrap_err().to_string();
    assert!(error.contains("a number literal cannot be NaN"), "{error}");
    for tree in [nan(), RuleTree::Not(Box::new(nan()))] {
        assert_eq!(rule(tree.clone()).to_sql(&schema, &notes(), &alice()), ("(0)".to_string(), vec![]), "{tree:?}");
        assert_eq!(matching(&conn, &schema, &rule(tree), &alice()), ids(&[]));
    }
}

/// As `eq` has it: an integer literal against a real column is the nearest double (ties to even), so a whole
/// number at or above 2^53 that the client sends as a double matches the real it was read from. An integer
/// column and a real literal still compare exactly.
#[test]
fn an_integer_literal_in_a_pair_compares_with_a_real_column_as_its_nearest_double() {
    let (schema, conn) = fixture();
    let two_53 = 9_007_199_254_740_992.0;
    insert(&conn, "members", &[("id", text(&test_id("m9"))), ("score", Scalar::Real(two_53)), ("level", Scalar::Int(1))]);
    let score = |value: i64| rule(exists("members", vec![("score", literal(Scalar::Int(value)))]));
    let all = ids(&["n1", "n2", "n3", "n4"]);
    // 2^53 + 1 is a tie between 2^53 and 2^53 + 2: it rounds to the even 2^53
    assert_eq!(matching(&conn, &schema, &score(9_007_199_254_740_993), &alice()), all);
    assert_eq!(matching(&conn, &schema, &score(9_007_199_254_740_992), &alice()), all);
    assert_eq!(matching(&conn, &schema, &score(9_007_199_254_740_995), &alice()), ids(&[]), "2^53 + 4");
    let row = row(&[("id", Value::Text(test_id("c")))]);
    assert!(candidate(&conn, &schema, &score(9_007_199_254_740_993), &alice(), &row), "the write path");
    assert!(!candidate(&conn, &schema, &score(9_007_199_254_740_995), &alice(), &row));
    // a real literal and an integer column stay exact
    let exact = rule(exists("members", vec![("level", literal(Scalar::Real(1.0))), ("score", literal(Scalar::Real(two_53)))]));
    assert_eq!(matching(&conn, &schema, &exact, &alice()), all);
    let level_big = rule(exists("members", vec![("level", literal(Scalar::Int(9_007_199_254_740_993)))]));
    assert_eq!(matching(&conn, &schema, &level_big, &alice()), ids(&[]));
}

#[test]
fn values_of_different_kinds_are_never_equal() {
    let (schema, conn) = fixture();
    let text_with_int = rule(exists("members", vec![("user", field("rank"))]));
    assert_eq!(matching(&conn, &schema, &text_with_int, &alice()), ids(&["n3"]), "only null against null");
    let int_with_text = rule(exists("members", vec![("level", literal(text("1")))]));
    assert_eq!(matching(&conn, &schema, &int_with_text, &alice()), ids(&[]));
}

#[test]
fn int_and_real_compare_as_numbers_and_a_bool_is_zero_or_one() {
    let (schema, conn) = fixture();
    // n1 1.0 = m1 1; n2 2.0 = m3 2; n3 null = m2 null; n4 0.5 matches no level
    let level_is_weight = rule(exists("members", vec![("level", field("weight"))]));
    assert_eq!(matching(&conn, &schema, &level_is_weight, &alice()), ids(&["n1", "n2", "n3"]));
    let level_real = rule(exists("members", vec![("level", literal(Scalar::Real(2.0)))]));
    assert_eq!(matching(&conn, &schema, &level_real, &alice()), ids(&["n1", "n2", "n3", "n4"]));
    let score_int = rule(exists("members", vec![("score", literal(Scalar::Int(1)))]));
    assert_eq!(matching(&conn, &schema, &score_int, &alice()), ids(&["n1", "n2", "n3", "n4"]));
    // as `eq` has it: a bool is the number 0 or 1
    let admin_one = rule(exists("members", vec![("admin", literal(Scalar::Int(1)))]));
    assert_eq!(matching(&conn, &schema, &admin_one, &alice()), ids(&["n1", "n2", "n3", "n4"]));
    let admin_is_flag = rule(exists("members", vec![("admin", field("flag")), ("user", literal(text(&test_id("bob"))))]));
    assert_eq!(matching(&conn, &schema, &admin_is_flag, &alice()), ids(&["n2", "n4"]));
    assert!(
        eq(Expr::Value(Scalar::Bool(true)), Expr::Value(Scalar::Int(1))).eval(&Row::new(), &alice()),
        "the in-memory eq agrees: a bool equals the integer 1"
    );
}

#[test]
fn a_self_reference_reads_the_same_table_under_another_alias() {
    let (schema, conn) = fixture();
    let has_child = rule(exists("notes", vec![("parent", field("id"))]));
    let (sql, _) = has_child.to_sql(&schema, &notes(), &alice());
    assert!(sql.contains("FROM \"t_notes\" AS o0") && sql.contains("o0.\"parent\"") && sql.contains("r.\"id\""), "{sql}");
    // a relation and the id are both text columns: the plain, index-friendly form
    assert_eq!(sql, "(EXISTS (SELECT 1 FROM \"t_notes\" AS o0 WHERE (o0.\"parent\" COLLATE BINARY IS r.\"id\")))");
    assert_eq!(matching(&conn, &schema, &has_child, &alice()), ids(&["n1", "n2"]));
    let leaf = rule(RuleTree::Not(Box::new(exists("notes", vec![("parent", field("id"))]))));
    assert_eq!(matching(&conn, &schema, &leaf, &alice()), ids(&["n3", "n4"]));
}

#[test]
fn a_relation_field_against_the_id_of_the_other_table() {
    let (schema, conn) = fixture();
    let parent_exists = rule(exists("notes", vec![("id", field("parent"))]));
    assert_eq!(matching(&conn, &schema, &parent_exists, &alice()), ids(&["n2", "n3", "n4"]));
    let project_exists = rule(exists("projects", vec![("id", field("project"))]));
    assert_eq!(matching(&conn, &schema, &project_exists, &alice()), ids(&["n1", "n2"]));
}

#[test]
fn two_exists_in_one_rule() {
    let (schema, conn) = fixture();
    let both = rule(RuleTree::And(vec![
        exists("members", vec![("user", Operand::User(UserValue::Id))]),
        exists("notes", vec![("id", field("parent"))]),
    ]));
    let (sql, _) = both.to_sql(&schema, &notes(), &alice());
    assert!(sql.contains("AS o0") && sql.contains("AS o1"), "{sql}");
    assert_eq!(matching(&conn, &schema, &both, &alice()), ids(&["n2", "n3", "n4"]));
    assert_eq!(matching(&conn, &schema, &both, &user(&test_id("carol"), "member")), ids(&[]));
}

#[test]
fn exists_under_not_and_under_or_with_a_plain_comparison() {
    let (schema, conn) = fixture();
    let no_member = rule(RuleTree::Not(Box::new(exists("members", vec![("project", field("project"))]))));
    assert_eq!(matching(&conn, &schema, &no_member, &alice()), ids(&["n4"]));
    let carol_or_member = rule(RuleTree::Or(vec![
        condition(eq(Expr::Field("owner".into()), Expr::Value(text(&test_id("carol"))))),
        exists("members", vec![("project", field("project")), ("user", Operand::User(UserValue::Id))]),
    ]));
    assert_eq!(matching(&conn, &schema, &carol_or_member, &alice()), ids(&["n1", "n4"]));
    let not_both = rule(RuleTree::Not(Box::new(RuleTree::And(vec![
        condition(eq(Expr::Field("flag".into()), Expr::Value(Scalar::Bool(false)))),
        exists("members", vec![("project", field("project"))]),
    ]))));
    // n3's flag is null: `flag = false` is unknown, the exists is true (null project matches m3), so `_and` is
    // unknown and `_not` of it stays unknown (spec 3.1): n3 is not kept.
    assert_eq!(matching(&conn, &schema, &not_both, &alice()), ids(&["n1", "n4"]));
}

#[test]
fn an_exists_on_an_empty_table_is_false() {
    let (schema, conn) = fixture();
    let any_tag = rule(exists("tags", vec![("name", literal(Scalar::Null))]));
    assert_eq!(matching(&conn, &schema, &any_tag, &alice()), ids(&[]));
    let no_tag = rule(RuleTree::Not(Box::new(exists("tags", vec![("id", field("id"))]))));
    assert_eq!(matching(&conn, &schema, &no_tag, &alice()), ids(&["n1", "n2", "n3", "n4"]));
}

#[test]
fn an_exists_on_a_collection_or_field_that_the_schema_lacks_fails_closed() {
    let (schema, conn) = fixture();
    let unknown_collection = rule(exists("nowhere", vec![("id", field("id"))]));
    assert_eq!(unknown_collection.to_sql(&schema, &notes(), &alice()), ("(0)".to_string(), vec![]));
    let unknown_field = rule(RuleTree::Not(Box::new(exists("members", vec![("nope", field("id"))]))));
    assert_eq!(unknown_field.to_sql(&schema, &notes(), &alice()), ("(0)".to_string(), vec![]));
    let unknown_row_field = rule(RuleTree::Not(Box::new(exists("members", vec![("user", field("nope"))]))));
    assert_eq!(unknown_row_field.to_sql(&schema, &notes(), &alice()), ("(0)".to_string(), vec![]));
    let not_a_note = rule(RuleTree::Not(Box::new(exists("members", vec![("user", field("id"))]))));
    assert_eq!(not_a_note.to_sql(&schema, &name("nowhere"), &alice()), ("(0)".to_string(), vec![]));
    let no_pairs = rule(RuleTree::Not(Box::new(exists("members", vec![]))));
    assert_eq!(no_pairs.to_sql(&schema, &notes(), &alice()), ("(0)".to_string(), vec![]));
    assert_eq!(matching(&conn, &schema, &no_pairs, &alice()), ids(&[]));
}

#[test]
fn a_pure_rule_compiles_with_the_alias_too() {
    let (schema, conn) = fixture();
    let mine = RowRule::new(condition(eq(Expr::Field("owner".into()), Expr::User("id".into()))));
    assert!(mine.pure().is_some());
    let (sql, params) = mine.to_sql(&schema, &notes(), &alice());
    assert!(sql.contains("r.\"owner\""), "{sql}");
    assert_eq!(params.iter().filter(|value| **value == text(&test_id("alice"))).count(), 3, "the user id is bound: {params:?}");
    assert_eq!(matching(&conn, &schema, &mine, &alice()), ids(&["n1"]));
}

// ---- The two forms of a pair: plain `IS` where the storage classes match, the guarded `eq` elsewhere ----

/// The text of the one pair of a rule with one exists, between `WHERE ` and the closing parentheses.
fn pair_text(sql: &str) -> &str {
    let start = sql.find("WHERE ").expect("an exists") + "WHERE ".len();
    &sql[start..sql.len() - 2]
}

#[test]
fn a_pair_of_one_storage_class_is_plain_is_and_another_pair_is_guarded_or_false() {
    let (schema, _) = fixture();
    let sql = |pairs: Vec<(&str, Operand)>| rule(exists("members", pairs)).to_sql(&schema, &notes(), &alice());
    let candidate =
        |pairs: Vec<(&str, Operand)>, row: Row| rule(exists("members", pairs)).to_candidate_sql(&schema, &notes(), &alice(), &row, None);
    let plain = |(text, params): (String, Vec<Scalar>), expected: &str, bound: usize| {
        assert_eq!(pair_text(&text), expected, "{text}");
        assert_eq!(params.len(), bound, "{text} {params:?}");
    };
    // column against column of one class: text (relation, text, id), integer (int, bool), real
    plain(sql(vec![("project", field("project"))]), "(o0.\"project\" COLLATE BINARY IS r.\"project\")", 0);
    plain(sql(vec![("user", field("id"))]), "(o0.\"user\" COLLATE BINARY IS r.\"id\")", 0);
    plain(sql(vec![("level", field("rank"))]), "(o0.\"level\" COLLATE BINARY IS r.\"rank\")", 0);
    plain(sql(vec![("admin", field("flag"))]), "(o0.\"admin\" COLLATE BINARY IS r.\"flag\")", 0);
    plain(sql(vec![("level", field("flag"))]), "(o0.\"level\" COLLATE BINARY IS r.\"flag\")", 0);
    plain(sql(vec![("score", field("weight"))]), "(o0.\"score\" COLLATE BINARY IS r.\"weight\")", 0);
    // column against a bound value of its class, or null: the user values are text
    plain(sql(vec![("user", Operand::User(UserValue::Id))]), "(o0.\"user\" COLLATE BINARY IS ?)", 1);
    plain(sql(vec![("user", Operand::User(UserValue::Role))]), "(o0.\"user\" COLLATE BINARY IS ?)", 1);
    plain(sql(vec![("level", literal(Scalar::Int(2)))]), "(o0.\"level\" COLLATE BINARY IS ?)", 1);
    plain(sql(vec![("admin", literal(Scalar::Bool(true)))]), "(o0.\"admin\" COLLATE BINARY IS ?)", 1);
    plain(sql(vec![("score", literal(Scalar::Real(1.5)))]), "(o0.\"score\" COLLATE BINARY IS ?)", 1);
    plain(sql(vec![("score", literal(Scalar::Null))]), "(o0.\"score\" COLLATE BINARY IS ?)", 1);
    // an integer literal against a real column binds its nearest double
    let (big, params) = sql(vec![("score", literal(Scalar::Int(9_007_199_254_740_993)))]);
    assert_eq!(pair_text(&big), "(o0.\"score\" COLLATE BINARY IS ?)", "{big}");
    assert_eq!(params, vec![Scalar::Real(9_007_199_254_740_992.0)]);
    // a candidate field binds its value, with the value's class
    let project = |value: Value| row(&[("project", value)]);
    plain(candidate(vec![("project", field("project"))], project(Value::Text(test_id("p1")))), "(o0.\"project\" COLLATE BINARY IS ?)", 1);
    plain(candidate(vec![("project", field("project"))], project(Value::Null)), "(o0.\"project\" COLLATE BINARY IS ?)", 1);
    plain(candidate(vec![("project", field("project"))], Row::new()), "(o0.\"project\" COLLATE BINARY IS ?)", 1);
    // a bound value of another class can never equal the column: false
    plain(sql(vec![("user", literal(Scalar::Int(1)))]), "(0)", 0);
    plain(sql(vec![("level", literal(text("1")))]), "(0)", 0);
    plain(candidate(vec![("project", field("project"))], project(Value::Int(1))), "(0)", 0);
    // a field or a real literal against a column of the other number class, and two columns of different
    // classes (both can be null): the guarded form. A field compares exactly, also when it is bound.
    for guarded in [
        sql(vec![("level", field("weight"))]),
        sql(vec![("score", field("rank"))]),
        candidate(vec![("score", field("rank"))], row(&[("rank", Value::Int(9_007_199_254_740_993))])),
        sql(vec![("level", literal(Scalar::Real(2.0)))]),
        sql(vec![("user", field("rank"))]),
        candidate(vec![("level", field("weight"))], row(&[("weight", Value::Real(1.0))])),
    ] {
        assert!(pair_text(&guarded.0).contains("CASE typeof(o0."), "{}", guarded.0);
    }
}

/// The detail column of `EXPLAIN QUERY PLAN` for a query.
fn plan(conn: &Connection, sql: &str, params: &[Scalar]) -> Vec<String> {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    statement.query_map(rusqlite::params_from_iter(params.iter()), |row| row.get::<_, String>(3)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn a_plain_pair_lets_the_exists_use_an_index_of_the_other_table() {
    let (schema, conn) = fixture();
    conn.execute_batch("CREATE INDEX members_project ON \"t_members\" (\"project\");").unwrap();
    let member = rule(exists("members", vec![("project", field("project")), ("user", Operand::User(UserValue::Id))]));
    let uses_index =
        |details: &[String]| details.iter().any(|detail| detail.starts_with("SEARCH o0 USING") && detail.contains("INDEX members_project"));
    let (condition, params) = member.to_sql(&schema, &notes(), &alice());
    let query = format!("SELECT \"id\" FROM \"t_notes\" AS r WHERE {condition}");
    let details = plan(&conn, &query, &params);
    assert!(uses_index(&details), "{details:#?}");
    let (condition, params) = member.to_candidate_sql(&schema, &notes(), &alice(), &row(&[("project", Value::Text(test_id("p1")))]), None);
    let details = plan(&conn, &format!("SELECT {condition}"), &params);
    assert!(uses_index(&details), "{details:#?}");
    // the guarded form scans, and it is still correct: n1 1.0 = m1 1, n2 2.0 = m3 2, n3 null = m2 null
    let guarded = rule(exists("members", vec![("level", field("weight"))]));
    assert_eq!(matching(&conn, &schema, &guarded, &alice()), ids(&["n1", "n2", "n3"]));
    // the result with the index is the result without it
    assert_eq!(matching(&conn, &schema, &member, &alice()), ids(&["n1"]));
    assert_eq!(matching(&conn, &schema, &member, &user(&test_id("bob"), "member")), ids(&["n2"]));
}

#[test]
fn a_nocase_column_still_compares_by_bytes_in_a_plain_pair() {
    let (schema, _) = fixture();
    // as in tests/database.rs: a table whose columns a migration declared NOCASE
    let conn = ferrobase_data::connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE t_members (id TEXT PRIMARY KEY, user TEXT COLLATE NOCASE, project TEXT, level INTEGER, score REAL, admin INTEGER, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0) STRICT;
         CREATE TABLE t_notes (id TEXT PRIMARY KEY, owner TEXT COLLATE NOCASE, project TEXT, rank INTEGER, weight REAL, flag INTEGER, parent TEXT, _version INTEGER NOT NULL DEFAULT 1, _seq INTEGER NOT NULL DEFAULT 0) STRICT;
",
    )
    .unwrap();
    // The member's user is alice's id in lower case: NOCASE would match it, the comparison by bytes does not.
    conn.execute("INSERT INTO t_members (id, user) VALUES (?1, ?2)", (test_id("m1"), test_id("alice").to_lowercase())).unwrap();
    conn.execute("INSERT INTO t_notes (id, owner) VALUES (?1, ?2)", (test_id("n1"), test_id("alice"))).unwrap();
    assert_eq!(matching(&conn, &schema, &rule(exists("members", vec![("user", Operand::User(UserValue::Id))])), &alice()), ids(&[]));
    assert_eq!(matching(&conn, &schema, &rule(exists("members", vec![("user", field("owner"))])), &alice()), ids(&[]));
}

// ---- Candidate rows ----

/// A value that SQLite gave for a rule: 1, 0 or NULL (unknown). Panics for another value.
fn sql_truth(value: Option<i64>, condition: &str) -> Option<bool> {
    match value {
        None => None,
        Some(value @ (0 | 1)) => Some(value == 1),
        other => panic!("the condition gave {other:?}: {condition}"),
    }
}

/// The rule's candidate SQL for `row`, on `conn`: true, false or unknown (`None`).
fn candidate_truth(conn: &Connection, schema: &Schema, rule: &RowRule, user: &User, row: &Row) -> Option<bool> {
    let (condition, params) = rule.to_candidate_sql(schema, &notes(), user, row, None);
    let value: Option<i64> =
        conn.query_row(&format!("SELECT {condition}"), rusqlite::params_from_iter(params.iter()), |r| r.get(0)).unwrap();
    sql_truth(value, &condition)
}

/// The rule's candidate SQL for `row`, on `conn`: true only when the SQL gives 1.
fn candidate(conn: &Connection, schema: &Schema, rule: &RowRule, user: &User, row: &Row) -> bool {
    candidate_truth(conn, schema, rule, user, row) == Some(true)
}

fn row(cells: &[(&str, Value)]) -> Row {
    cells.iter().map(|(name, value)| (name.to_string(), value.clone())).collect()
}

/// A client can send a number for a text field; the create rule sees it before the type check.
#[test]
fn a_candidate_value_of_another_kind_never_equals_the_other_column() {
    let (schema, conn) = fixture();
    insert(&conn, "members", &[("id", text(&test_id("m9"))), ("project", text("1")), ("level", Scalar::Int(1))]);
    let same_project = rule(exists("members", vec![("project", field("project"))]));
    assert!(candidate(&conn, &schema, &same_project, &alice(), &row(&[("project", Value::Text("1".into()))])));
    assert!(!candidate(&conn, &schema, &same_project, &alice(), &row(&[("project", Value::Int(1))])));
    assert!(!candidate(&conn, &schema, &same_project, &alice(), &row(&[("project", Value::Bool(true))])));
    // a text for an integer column is not the number either
    let same_level = rule(exists("members", vec![("level", field("rank"))]));
    assert!(candidate(&conn, &schema, &same_level, &alice(), &row(&[("rank", Value::Int(1))])));
    assert!(candidate(&conn, &schema, &same_level, &alice(), &row(&[("rank", Value::Real(1.0))])));
    assert!(!candidate(&conn, &schema, &same_level, &alice(), &row(&[("rank", Value::Text("1".into()))])));
}

#[test]
fn a_candidate_binds_its_fields_and_reads_the_other_table() {
    let (schema, conn) = fixture();
    let member_of_project = rule(exists("members", vec![("project", field("project")), ("user", Operand::User(UserValue::Id))]));
    let (sql, params) = member_of_project.to_candidate_sql(
        &schema,
        &notes(),
        &alice(),
        &row(&[("id", Value::Text(test_id("c"))), ("project", Value::Text(test_id("p1")))]),
        None,
    );
    assert!(!sql.contains("r.") && sql.contains("FROM \"t_members\" AS o0"), "{sql}");
    assert!(params.contains(&text(&test_id("p1"))) && params.contains(&text(&test_id("alice"))), "{params:?}");
    let in_project = |project: Value| row(&[("id", Value::Text(test_id("c"))), ("project", project)]);
    assert!(candidate(&conn, &schema, &member_of_project, &alice(), &in_project(Value::Text(test_id("p1")))));
    assert!(!candidate(&conn, &schema, &member_of_project, &alice(), &in_project(Value::Text(test_id("p2")))));
    // a missing key and a null bind null: m3 has a null project and a null user
    let null_project = rule(exists("members", vec![("project", field("project")), ("user", field("owner"))]));
    assert!(candidate(&conn, &schema, &null_project, &alice(), &row(&[("id", Value::Text(test_id("c")))])));
    assert!(candidate(&conn, &schema, &null_project, &alice(), &in_project(Value::Null)));
    // a bool binds as the integer that a stored bool is
    let admin_flag = rule(exists("members", vec![("admin", field("flag")), ("user", literal(text(&test_id("alice"))))]));
    assert!(candidate(&conn, &schema, &admin_flag, &alice(), &row(&[("flag", Value::Bool(true))])));
    assert!(!candidate(&conn, &schema, &admin_flag, &alice(), &row(&[("flag", Value::Bool(false))])));
}

#[test]
fn a_candidate_with_a_json_value_in_a_field_that_the_rule_reads_fails_closed() {
    let (schema, conn) = fixture();
    let not_member = rule(RuleTree::Not(Box::new(exists("members", vec![("project", field("project"))]))));
    let json = row(&[("project", Value::Json(serde_json::json!({"a": 1})))]);
    assert_eq!(not_member.to_candidate_sql(&schema, &notes(), &alice(), &json, None), ("(0)".to_string(), vec![]));
    assert!(!candidate(&conn, &schema, &not_member, &alice(), &json));
    // a json value in a field that the rule does not read changes nothing
    let other = row(&[("project", Value::Text(test_id("p3"))), ("owner", Value::Json(serde_json::json!([1])))]);
    assert!(candidate(&conn, &schema, &not_member, &alice(), &other));
}

/// An `in` of texts only in a rule with `exists` (one kind guard and SQL's `IN`): the candidate form binds the row's
/// value, and gives what the stored form gives. A null value is unknown, a value of another kind is false.
#[test]
fn an_in_of_texts_in_a_candidate_rule() {
    let (schema, conn) = fixture();
    let owners = vec![text(&test_id("alice")), text(&test_id("carol"))];
    let owned = rule(RuleTree::And(vec![
        condition(Expr::In(Box::new(Expr::Field("owner".into())), owners)),
        exists("members", vec![("project", field("project"))]),
    ]));
    // n1 (alice, p1 with m1) is kept; n4 (carol) has the project p3, with no member; n2 is bob's
    assert_eq!(matching(&conn, &schema, &owned, &alice()), ids(&["n1"]));
    let candidate_of = |owner: Value| row(&[("id", Value::Text(test_id("c"))), ("owner", owner), ("project", Value::Text(test_id("p1")))]);
    let truth = |owner: Value| candidate_truth(&conn, &schema, &owned, &alice(), &candidate_of(owner));
    assert_eq!(truth(Value::Text(test_id("alice"))), Some(true));
    assert_eq!(truth(Value::Text(test_id("carol"))), Some(true));
    assert_eq!(truth(Value::Text(test_id("bob"))), Some(false));
    assert_eq!(truth(Value::Text(test_id("alice").to_lowercase())), Some(false), "by bytes: the other case does not match");
    assert_eq!(truth(Value::Int(1)), Some(false), "a value of another kind");
    assert_eq!(truth(Value::Null), None, "a null value is unknown");
}

#[test]
fn a_self_referencing_candidate_does_not_see_itself() {
    let (schema, conn) = fixture();
    // "a row with my id exists": a stored row sees itself, a candidate does not
    let itself = rule(exists("notes", vec![("id", field("id"))]));
    let new = row(&[("id", Value::Text(test_id("n9")))]);
    assert!(!candidate(&conn, &schema, &itself, &alice(), &new), "the candidate is not in the table yet");
    insert(&conn, "notes", &[("id", text(&test_id("n9")))]);
    assert!(matching(&conn, &schema, &itself, &alice()).contains(&test_id("n9")), "the stored row sees itself");
    assert!(candidate(&conn, &schema, &itself, &alice(), &new), "once stored, the candidate form reads it from the table");
    // a stored row as a candidate gives the stored answer: n1 has children, n4 has none
    let has_child = rule(exists("notes", vec![("parent", field("id"))]));
    assert!(candidate(&conn, &schema, &has_child, &alice(), &row(&[("id", Value::Text(test_id("n1")))])));
    assert!(!candidate(&conn, &schema, &has_child, &alice(), &row(&[("id", Value::Text(test_id("n4")))])));
}

/// The update checks pass the id of the row being updated: an `exists` on the rule's own collection
/// leaves that row out, and an `exists` on another collection is unchanged.
#[test]
fn a_candidate_with_an_excluded_id_leaves_that_row_out_of_an_exists_on_its_own_collection() {
    let (schema, conn) = fixture();
    insert(&conn, "notes", &[("id", text(&test_id("n9")))]);
    let itself = rule(exists("notes", vec![("id", field("id"))]));
    let n9 = row(&[("id", Value::Text(test_id("n9")))]);
    let excluded = |rule: &RowRule, row: &Row, id: &str| {
        let id = ferrobase_data::RowId::from(id);
        let (condition, params) = rule.to_candidate_sql(&schema, &notes(), &alice(), row, Some(&id));
        let value: i64 = conn.query_row(&format!("SELECT {condition}"), rusqlite::params_from_iter(params.iter()), |r| r.get(0)).unwrap();
        (condition, params, value == 1)
    };
    let (sql, params, found) = excluded(&itself, &n9, &test_id("n9"));
    assert!(!found, "n9 is left out: {sql}");
    assert!(sql.contains("o0.\"id\" IS NOT ?") && params.last() == Some(&text(&test_id("n9"))), "{sql} {params:?}");
    assert!(candidate(&conn, &schema, &itself, &alice(), &n9), "without the exclusion n9 sees itself");
    // another id is excluded: n9 is found
    assert!(excluded(&itself, &n9, &test_id("n1")).2);
    // n1 has children (other rows): excluding n1 itself changes nothing
    let has_child = rule(exists("notes", vec![("parent", field("id"))]));
    assert!(excluded(&has_child, &row(&[("id", Value::Text(test_id("n1")))]), &test_id("n1")).2);
    // an exists on another collection gets no exclusion
    let member = rule(exists("members", vec![("user", Operand::User(UserValue::Id))]));
    let (sql, _, _) = excluded(&member, &n9, &test_id("n9"));
    assert!(!sql.contains("IS NOT ?"), "{sql}");
}

// ---- Differential: the SQL against a model that scans the other table in Rust ----

const NOTE_COLUMNS: &[&str] = &["id", "owner", "project", "rank", "weight", "flag", "parent"];
const MEMBER_COLUMNS: &[&str] = &["id", "user", "project", "level", "score", "admin"];
const PROJECT_COLUMNS: &[&str] = &["id", "name"];
/// The columns of type `real` of the three collections.
const REAL_COLUMNS: &[&str] = &["score", "weight"];

/// The texts of the user and owner columns: ids of users and of rows, and three texts that are not ids
/// (one of them a role).
fn texts() -> Vec<String> {
    let mut texts: Vec<String> = ["alice", "bob", "p1", "p2", "n1"].into_iter().map(test_id).collect();
    texts.extend(["1", "", "admin"].map(String::from));
    texts
}

fn user_ids() -> Vec<String> {
    ["alice", "bob", "nobody"].into_iter().map(test_id).collect()
}

/// The roles: one of them is the id of a user, so that a pair with the role can match a user column.
fn roles() -> Vec<String> {
    vec!["admin".into(), "member".into(), test_id("alice")]
}

/// The `test_id` of each name.
fn id_pool(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| test_id(name)).collect()
}
const REALS: &[f64] = &[0.0, -0.0, 1.0, 1.5, 2.0, 9_007_199_254_740_992.0];

fn columns(collection: &str) -> &'static [&'static str] {
    match collection {
        "members" => MEMBER_COLUMNS,
        "notes" => NOTE_COLUMNS,
        _ => PROJECT_COLUMNS,
    }
}

/// A value of the column's type, never null: a literal of a pair cannot be null.
fn value_of(column: &str) -> BoxedStrategy<Scalar> {
    match column {
        "user" | "owner" | "name" => proptest::sample::select(texts()).prop_map(|value| text(&value)).boxed(),
        "project" => proptest::sample::select(id_pool(&["p1", "p2", "p3"])).prop_map(|value| text(&value)).boxed(),
        "parent" => proptest::sample::select(id_pool(&["n0", "n1", "n2", "c"])).prop_map(|value| text(&value)).boxed(),
        "level" | "rank" => (-1i64..3).prop_map(Scalar::Int).boxed(),
        "score" | "weight" => proptest::sample::select(REALS).prop_map(Scalar::Real).boxed(),
        _ => any::<bool>().prop_map(Scalar::Bool).boxed(),
    }
}

/// A value of the column's type, or null.
fn cell(column: &str) -> BoxedStrategy<Scalar> {
    prop_oneof![1 => Just(Scalar::Null), 2 => value_of(column)].boxed()
}

/// A row of the collection: its id is set by the caller.
fn cells(collection: &'static str) -> impl Strategy<Value = Vec<Scalar>> {
    columns(collection)[1..].iter().map(|column| cell(column)).collect::<Vec<_>>()
}

/// One row: column to value.
type Cells = BTreeMap<String, Scalar>;

type Table = Vec<Cells>;

fn table(collection: &'static str, prefix: &'static str, rows: std::ops::RangeInclusive<usize>) -> impl Strategy<Value = Table> {
    proptest::collection::vec(cells(collection), rows).prop_map(move |rows| {
        rows.into_iter()
            .enumerate()
            .map(|(index, cells)| {
                let mut row = BTreeMap::from([("id".to_string(), text(&test_id(&format!("{prefix}{index}"))))]);
                row.extend(columns(collection)[1..].iter().map(ToString::to_string).zip(cells));
                row
            })
            .collect()
    })
}

/// A literal of a pair or of a pure comparison: never null, which `RowRule::check` and `Expr::check` refuse.
fn scalar() -> impl Strategy<Value = Scalar> {
    prop_oneof![
        any::<bool>().prop_map(Scalar::Bool),
        (-1i64..3).prop_map(Scalar::Int),
        proptest::sample::select(REALS).prop_map(Scalar::Real),
        proptest::sample::select(texts()).prop_map(|value| text(&value)),
        proptest::sample::select([id_pool(&["p1", "n1", "m1", "nobody"]), vec!["member".to_string()]].concat())
            .prop_map(|value| text(&value)),
    ]
}

fn operand() -> impl Strategy<Value = Operand> {
    prop_oneof![
        3 => proptest::sample::select(NOTE_COLUMNS).prop_map(field),
        1 => Just(Operand::User(UserValue::Id)),
        1 => Just(Operand::User(UserValue::Role)),
        2 => scalar().prop_map(literal),
        // whole numbers at and above 2^53, which a real column holds only as their nearest double
        1 => proptest::sample::select(BIG_INTS).prop_map(|value| literal(Scalar::Int(value))),
    ]
}

/// 2^53, 2^53 + 1 (nearest double 2^53) and 2^53 + 3 (nearest double 2^53 + 4). Only pair literals: a pure
/// condition with them is the subject of `expr_differential`.
const BIG_INTS: &[i64] = &[9_007_199_254_740_992, 9_007_199_254_740_993, 9_007_199_254_740_995];

/// The note column whose values come from the same pool as the column of `target`: a pair of the two
/// is often true.
fn partner(target: &str, column: &str) -> Option<&'static str> {
    match (target, column) {
        ("members" | "notes", "user" | "owner") | ("projects", "name") => Some("owner"),
        ("members" | "notes", "project") | ("projects", "id") => Some("project"),
        ("members", "level") | ("notes", "rank") => Some("rank"),
        ("members", "score") | ("notes", "weight") => Some("weight"),
        ("members", "admin") | ("notes", "flag") => Some("flag"),
        ("notes", "id") => Some("parent"),
        ("notes", "parent") => Some("id"),
        _ => None,
    }
}

/// A pair that a row of `target` often satisfies: a column with a partner, against the partner (or,
/// for a number, the note column of the other numeric kind), a value of the column's own pool, or (for
/// a text column of users) the user's id.
fn matching_pair(target: &'static str) -> impl Strategy<Value = (&'static str, Operand)> {
    let paired: Vec<&'static str> = columns(target).iter().copied().filter(|column| partner(target, column).is_some()).collect();
    proptest::sample::select(paired).prop_flat_map(move |column| {
        let own = partner(target, column).expect("a column with a partner");
        let user_id = u32::from(own == "owner");
        // an integer column against a real one, and the reverse: a guarded pair that is often true
        let (cross, numeric) = match own {
            "rank" => ("weight", 4),
            "weight" => ("rank", 4),
            _ => (own, 0),
        };
        // a whole number at or above 2^53 against a real column: often equal to its 2^53 as the nearest double
        let big = 2 * u32::from(own == "weight");
        prop_oneof![
            3 => Just(field(own)),
            numeric => Just(field(cross)),
            2 => value_of(column).prop_map(literal),
            user_id => Just(Operand::User(UserValue::Id)),
            big => proptest::sample::select(BIG_INTS).prop_map(|value| literal(Scalar::Int(value))),
        ]
        .prop_map(move |operand| (column, operand))
    })
}

/// An exists on one of `targets`: a third of them with 1 to 3 pairs over random columns and operands,
/// the others with 1 pair (or, for a third of them, 2) that rows often satisfy (`matching_pair`), so that an exists is often true.
fn exists_node(targets: &'static [&'static str]) -> impl Strategy<Value = RuleTree> {
    proptest::sample::select(targets).prop_flat_map(|target| {
        let random = proptest::collection::vec((proptest::sample::select(columns(target)), operand()), 1..=3).boxed();
        let matching = prop_oneof![
            2 => proptest::collection::vec(matching_pair(target), 1..=1),
            1 => proptest::collection::vec(matching_pair(target), 2..=2),
        ]
        .boxed();
        prop_oneof![1 => random, 2 => matching].prop_map(move |pairs| exists(target, pairs))
    })
}

/// A pure comparison on a note column.
fn pure() -> impl Strategy<Value = RuleTree> {
    let operand = prop_oneof![
        proptest::sample::select(NOTE_COLUMNS).prop_map(|column| Expr::Field(column.to_string())),
        Just(Expr::User("id".into())),
        scalar().prop_map(Expr::Value),
    ];
    (proptest::sample::select(NOTE_COLUMNS), operand, 0u8..3).prop_map(|(column, other, op)| {
        let (a, b) = (Box::new(Expr::Field(column.to_string())), Box::new(other));
        condition(match op {
            0 => Expr::Eq(a, b),
            1 => Expr::Ne(a, b),
            _ => Expr::Lt(a, b),
        })
    })
}

/// 1 to 2 exists on `targets` and 0 to 2 pure comparisons, in random order, joined by and/or/not.
fn rule_tree(targets: &'static [&'static str]) -> impl Strategy<Value = RuleTree> {
    (proptest::collection::vec(exists_node(targets), 1..=2), proptest::collection::vec(pure(), 0..=2))
        .prop_flat_map(|(nodes, pures)| {
            let leaves: Vec<RuleTree> = nodes.into_iter().chain(pures).collect();
            let count = leaves.len();
            (Just(leaves).prop_shuffle(), proptest::collection::vec(0u8..5, count))
        })
        .prop_map(|(leaves, ops)| {
            let mut leaves = leaves.into_iter();
            let mut tree = leaves.next().expect("at least one exists");
            for (leaf, op) in leaves.zip(ops.iter().skip(1)) {
                tree = match op {
                    0 => RuleTree::And(vec![tree, leaf]),
                    1 => RuleTree::Or(vec![tree, leaf]),
                    2 => RuleTree::And(vec![RuleTree::Not(Box::new(tree)), leaf]),
                    _ => RuleTree::Or(vec![leaf, RuleTree::Not(Box::new(tree))]),
                };
            }
            if ops[0] == 4 { RuleTree::Not(Box::new(tree)) } else { tree }
        })
}

fn calling_user() -> impl Strategy<Value = User> {
    (proptest::sample::select(user_ids()), proptest::sample::select(roles())).prop_map(|(id, role)| user(&id, &role))
}

/// The equality of a pair: null-safe. Two nulls are the same; else `eq` of the two literals by the two-valued
/// evaluator of before the change (`support/two_valued.rs`), which is apart from the code under test: so
/// `model_before` does not follow a change of `Expr::eval`.
fn same(a: &Scalar, b: &Scalar, user: &User) -> bool {
    match (a, b) {
        (Scalar::Null, Scalar::Null) => true,
        _ => two_valued::eval_two_valued(&eq(Expr::Value(a.clone()), Expr::Value(b.clone())), &Row::new(), user),
    }
}

fn to_row(cells: &Cells) -> Row {
    cells.iter().map(|(name, value)| (name.clone(), Value::from(value.clone()))).collect()
}

/// The model: an exists scans the other table's rows in Rust. `None` is unknown. `condition` gives the value of
/// a pure condition. An exists is never unknown, and its pairs are null-safe (`same`).
fn model_with(
    tree: &RuleTree,
    row: &Cells,
    tables: &BTreeMap<&str, &[Cells]>,
    user: &User,
    condition: &dyn Fn(&Expr, &Row, &User) -> Option<bool>,
) -> Option<bool> {
    let part = |item: &RuleTree| model_with(item, row, tables, user, condition);
    match tree {
        RuleTree::Condition(expr) => condition(expr, &to_row(row), user),
        RuleTree::Exists(node) => {
            let operand = |operand: &Operand| match operand {
                Operand::Field(name) => row.get(name).cloned().unwrap_or(Scalar::Null),
                Operand::User(UserValue::Id) => text(user.id.as_str()),
                Operand::User(UserValue::Role) => text(&user.role),
                Operand::Value(value) => value.clone(),
            };
            // an integer literal against a real column is its nearest double (ties to even)
            #[expect(clippy::cast_precision_loss, reason = "the nearest double is the rule")]
            let paired = |column: &str, op: &Operand| match op {
                Operand::Value(Scalar::Int(int)) if REAL_COLUMNS.contains(&column) => Scalar::Real(*int as f64),
                _ => operand(op),
            };
            Some(tables[node.collection.short()].iter().any(|other| {
                node.pairs.iter().all(|(column, op)| same(other.get(column).unwrap_or(&Scalar::Null), &paired(column, op), user))
            }))
        }
        RuleTree::And(items) => {
            let parts: Vec<_> = items.iter().map(part).collect();
            if parts.contains(&Some(false)) {
                Some(false)
            } else if parts.contains(&None) {
                None
            } else {
                Some(true)
            }
        }
        RuleTree::Or(items) => {
            let parts: Vec<_> = items.iter().map(part).collect();
            if parts.contains(&Some(true)) {
                Some(true)
            } else if parts.contains(&None) {
                None
            } else {
                Some(false)
            }
        }
        RuleTree::Not(inner) => part(inner).map(|value| !value),
        RuleTree::AuditTarget => panic!("the model has no audit target"),
    }
}

/// The three values of a pure condition, read through the public `eval`.
fn truth(expr: &Expr, row: &Row, user: &User) -> Option<bool> {
    match (expr.eval(row, user), Expr::Not(Box::new(expr.clone())).eval(row, user)) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
        (true, true) => panic!("a condition and its negation are both true: {expr:?}"),
    }
}

/// The rule's value with three-valued conditions: what the server gives now.
fn model(tree: &RuleTree, row: &Cells, tables: &BTreeMap<&str, &[Cells]>, user: &User) -> Option<bool> {
    model_with(tree, row, tables, user, &truth)
}

/// The rule's value before the change: two-valued conditions, and the same exists.
fn model_before(tree: &RuleTree, row: &Cells, tables: &BTreeMap<&str, &[Cells]>, user: &User) -> bool {
    model_with(tree, row, tables, user, &|expr, row, user| Some(two_valued::eval_two_valued(expr, row, user))) == Some(true)
}

fn store(conn: &Connection, collection: &str, table: &[Cells]) {
    for row in table {
        let cells: Vec<(&str, Scalar)> = row.iter().map(|(column, value)| (column.as_str(), value.clone())).collect();
        insert(conn, collection, &cells);
    }
}

/// A database with the three tables stored.
fn populated(members: &[Cells], notes: &[Cells], projects: &[Cells]) -> (Schema, Connection) {
    let schema = schema();
    let conn = open(&schema);
    store(&conn, "members", members);
    store(&conn, "notes", notes);
    store(&conn, "projects", projects);
    (schema, conn)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    /// For every stored note, the SQL of the rule equals the model.
    #[test]
    fn the_sql_of_exists_agrees_with_a_model_that_scans_the_other_table(
        tree in rule_tree(&["members", "notes", "projects"]),
        user in calling_user(),
        members in table("members", "m", 0..=4),
        notes in table("notes", "n", 1..=4),
        projects in table("projects", "p", 0..=2),
    ) {
        let (schema, conn) = populated(&members, &notes, &projects);
        let rule = rule(tree.clone());
        let tables = BTreeMap::from([("members", members.as_slice()), ("notes", notes.as_slice()), ("projects", projects.as_slice())]);
        let expected: Vec<String> = notes
            .iter()
            .filter(|row| model(&tree, row, &tables, &user) == Some(true))
            .map(|row| match &row["id"] { Scalar::Text(id) => id.clone(), other => panic!("{other:?}") })
            .collect();
        prop_assert_eq!(matching(&conn, &schema, &rule, &user), expected, "tree: {:?}", tree);
    }

    /// The candidate form gives the answer that the stored form gives for that row once it is stored.
    /// The exists targets are other tables: a self-reference does not see the candidate (see the fixed tests).
    #[test]
    fn a_candidate_gives_the_answer_of_the_stored_row(
        tree in rule_tree(&["members", "projects"]),
        user in calling_user(),
        members in table("members", "m", 0..=4),
        notes in table("notes", "n", 0..=3),
        projects in table("projects", "p", 0..=2),
        new in cells("notes"),
    ) {
        let (schema, conn) = populated(&members, &notes, &projects);
        let rule = rule(tree.clone());
        let mut cells = BTreeMap::from([("id".to_string(), text(&test_id("c")))]);
        cells.extend(NOTE_COLUMNS[1..].iter().map(ToString::to_string).zip(new));
        let before = candidate_truth(&conn, &schema, &rule, &user, &to_row(&cells));
        store(&conn, "notes", std::slice::from_ref(&cells));
        let (condition, params) = rule.to_sql(&schema, &name("notes"), &user);
        let sql = format!("SELECT {condition} FROM \"{}\" AS r WHERE r.\"id\" = ?", name("notes").table());
        let bound = params.iter().cloned().chain([text(&test_id("c"))]);
        let stored: Option<i64> = conn.query_row(&sql, rusqlite::params_from_iter(bound), |r| r.get(0)).unwrap();
        prop_assert_eq!(before, sql_truth(stored, &condition), "tree: {:?}", tree);
        let tables = BTreeMap::from([("members", members.as_slice()), ("notes", notes.as_slice()), ("projects", projects.as_slice())]);
        prop_assert_eq!(before, model(&tree, &cells, &tables, &user), "tree: {:?}", tree);
    }

    /// A client's candidate row can hold a value of another kind than its field (a number for a text
    /// relation): the create rule runs before the type check. Such a row cannot be stored, so the
    /// candidate form is compared with the model only: by `eq`, values of different kinds are never equal.
    #[test]
    fn a_candidate_with_values_of_another_kind_gives_the_answer_of_the_model(
        tree in rule_tree(&["members", "notes", "projects"]),
        user in calling_user(),
        members in table("members", "m", 0..=4),
        notes in table("notes", "n", 0..=3),
        projects in table("projects", "p", 0..=2),
        new in any_cells("notes"),
    ) {
        let (schema, conn) = populated(&members, &notes, &projects);
        let rule = rule(tree.clone());
        let mut cells = BTreeMap::from([("id".to_string(), text(&test_id("c")))]);
        cells.extend(NOTE_COLUMNS[1..].iter().map(ToString::to_string).zip(new));
        let answer = candidate_truth(&conn, &schema, &rule, &user, &to_row(&cells));
        let tables = BTreeMap::from([("members", members.as_slice()), ("notes", notes.as_slice()), ("projects", projects.as_slice())]);
        prop_assert_eq!(answer, model(&tree, &cells, &tables, &user), "tree: {:?}, row: {:?}", tree, cells);
    }

    /// Spec 3.3 for a row rule with `_exists`, and with `_not` over `_exists`: each note that the rule lets the
    /// user read now, it let the user read before. So does the candidate form, for a new row, and for a stored row
    /// with its own id left out (the two checks of an update): an exists on `notes`, the rule's own collection, is
    /// the bookings shape, and it then sees only the other notes.
    #[test]
    fn a_rule_with_exists_never_allows_more(
        tree in rule_tree(&["members", "notes", "projects"]),
        user in calling_user(),
        members in table("members", "m", 0..=4),
        notes in table("notes", "n", 1..=4),
        projects in table("projects", "p", 0..=2),
        new in cells("notes"),
    ) {
        let (schema, conn) = populated(&members, &notes, &projects);
        let rule = rule(tree.clone());
        let tables = BTreeMap::from([("members", members.as_slice()), ("notes", notes.as_slice()), ("projects", projects.as_slice())]);
        let allowed_before: Vec<String> = notes
            .iter()
            .filter(|row| model_before(&tree, row, &tables, &user))
            .map(|row| match &row["id"] { Scalar::Text(id) => id.clone(), other => panic!("{other:?}") })
            .collect();
        for id in matching(&conn, &schema, &rule, &user) {
            prop_assert!(allowed_before.contains(&id), "allowed only after the change: {} by {:?}", id, tree);
        }
        let mut cells = BTreeMap::from([("id".to_string(), text(&test_id("c")))]);
        cells.extend(NOTE_COLUMNS[1..].iter().map(ToString::to_string).zip(new));
        if candidate(&conn, &schema, &rule, &user, &to_row(&cells)) {
            prop_assert!(model_before(&tree, &cells, &tables, &user), "a new row allowed only after the change: {:?}", tree);
        }
        for row in &notes {
            let others: Vec<Cells> = notes.iter().filter(|other| other["id"] != row["id"]).cloned().collect();
            let without = BTreeMap::from([("members", members.as_slice()), ("notes", others.as_slice()), ("projects", projects.as_slice())]);
            let now = excluded_truth(&conn, &schema, &rule, &user, row);
            prop_assert_eq!(now, model(&tree, row, &without, &user), "tree: {:?}, row: {:?}", tree, row);
            if now == Some(true) {
                prop_assert!(model_before(&tree, row, &without, &user), "an update allowed only after the change: {:?}", tree);
            }
        }
    }
}

/// The rule's candidate SQL for the stored note `row` with its own id left out, as the two checks of an update
/// run it: true, false or unknown (`None`).
fn excluded_truth(conn: &Connection, schema: &Schema, rule: &RowRule, user: &User, row: &Cells) -> Option<bool> {
    let Some(Scalar::Text(id)) = row.get("id") else { panic!("a stored note has a text id: {row:?}") };
    let id = ferrobase_data::RowId::from(id.as_str());
    let (condition, params) = rule.to_candidate_sql(schema, &notes(), user, &to_row(row), Some(&id));
    let value: Option<i64> =
        conn.query_row(&format!("SELECT {condition}"), rusqlite::params_from_iter(params.iter()), |r| r.get(0)).unwrap();
    sql_truth(value, &condition)
}

/// True when an exists of `tree` reads `notes`, the rule's own collection.
fn has_self_exists(tree: &RuleTree) -> bool {
    exists_of(tree).iter().any(|node| node.collection.short() == "notes")
}

/// True when a `Not` of `tree` has an `Exists` below it.
fn has_not_over_exists(tree: &RuleTree) -> bool {
    match tree {
        RuleTree::Condition(_) | RuleTree::Exists(_) | RuleTree::AuditTarget => false,
        RuleTree::And(items) | RuleTree::Or(items) => items.iter().any(has_not_over_exists),
        RuleTree::Not(inner) => !exists_of(inner).is_empty(),
    }
}

/// True when a pair of an exists of `tree` compares a null field of `row` with a null column of a row of the
/// other table: the null-safe match that the pair keeps.
fn has_null_pair(tree: &RuleTree, row: &Cells, tables: &BTreeMap<&str, &[Cells]>) -> bool {
    exists_of(tree).iter().any(|node| {
        node.pairs.iter().any(|(column, operand)| {
            let Operand::Field(name) = operand else { return false };
            row.get(name).is_none_or(|value| *value == Scalar::Null)
                && tables[node.collection.short()].iter().any(|other| other.get(column).is_none_or(|value| *value == Scalar::Null))
        })
    })
}

/// The draws of `a_rule_with_exists_never_allows_more` reach the cases of spec 3.3: `_not` over `_exists`, a
/// pair whose two values are null, a rule that is unknown now and was true before, an exists on the rule's own
/// collection, and a stored row whose result changes when its own id is left out (the update checks).
#[test]
fn the_exists_proof_reaches_not_over_exists_and_null_pairs() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let strategy = (
        rule_tree(&["members", "notes", "projects"]),
        calling_user(),
        table("members", "m", 0..=4),
        table("notes", "n", 1..=4),
        table("projects", "p", 0..=2),
    );
    let (mut negated, mut null_pairs, mut lost, mut own, mut excluded) = (0_usize, 0_usize, 0_usize, 0_usize, 0_usize);
    for _ in 0..500 {
        let (tree, user, members, notes, projects) = strategy.new_tree(&mut runner).unwrap().current();
        let tables = BTreeMap::from([("members", members.as_slice()), ("notes", notes.as_slice()), ("projects", projects.as_slice())]);
        negated += usize::from(has_not_over_exists(&tree));
        null_pairs += usize::from(notes.iter().any(|row| has_null_pair(&tree, row, &tables)));
        lost +=
            usize::from(notes.iter().any(|row| model(&tree, row, &tables, &user).is_none() && model_before(&tree, row, &tables, &user)));
        own += usize::from(has_self_exists(&tree));
        excluded += usize::from(notes.iter().any(|row| {
            let others: Vec<Cells> = notes.iter().filter(|other| other["id"] != row["id"]).cloned().collect();
            let without =
                BTreeMap::from([("members", members.as_slice()), ("notes", others.as_slice()), ("projects", projects.as_slice())]);
            model(&tree, row, &without, &user) != model(&tree, row, &tables, &user)
        }));
    }
    eprintln!(
        "in 500 draws: {negated} with not over exists, {null_pairs} with a null pair, {lost} unknown now and true before, \
         {own} with an exists on notes, {excluded} where leaving the row out changes the result"
    );
    assert!(
        negated >= 10 && null_pairs >= 10 && lost >= 10 && own >= 50 && excluded >= 10,
        "{negated} not over exists, {null_pairs} null pairs, {lost} lost, {own} own, {excluded} excluded"
    );
}

/// The bookings example of spec 3.3: the create rule "no stored row has the same room and hour", as
/// `not(exists(members, _on {project, level}))` with `project` as the room and `level` (`rank` of the note) as
/// the hour. A stored row with a null hour denies a second row with the same room and a null hour, before
/// the change and after it: a pair stays null-safe.
#[test]
fn bookings_with_a_null_hour_stay_denied() {
    let free = RuleTree::Not(Box::new(exists("members", vec![("project", field("project")), ("level", field("rank"))])));
    let stored = BTreeMap::from([
        ("id".to_string(), text(&test_id("m1"))),
        ("project".to_string(), text(&test_id("p1"))),
        ("level".to_string(), Scalar::Null),
    ]);
    let members = vec![stored];
    let (schema, conn) = populated(&members, &[], &[]);
    let tables = BTreeMap::from([("members", members.as_slice()), ("notes", &[][..]), ("projects", &[][..])]);
    let booking = |rank: Scalar| {
        BTreeMap::from([("id".to_string(), text(&test_id("c"))), ("project".to_string(), text(&test_id("p1"))), ("rank".to_string(), rank)])
    };
    let same_hour = booking(Scalar::Null);
    assert!(!candidate(&conn, &schema, &rule(free.clone()), &alice(), &to_row(&same_hour)), "denied after the change");
    assert!(!model_before(&free, &same_hour, &tables, &alice()), "denied before the change");
    let other_hour = booking(Scalar::Int(2));
    assert!(candidate(&conn, &schema, &rule(free.clone()), &alice(), &to_row(&other_hour)));
    assert!(model_before(&free, &other_hour, &tables, &alice()));
}

/// The ban list of spec section 9: the read rule "the user has no ban for the note's project", as
/// `not(exists(members, _on {user, project}))`. A ban with a null project denies the note with a null project,
/// before the change and after it.
#[test]
fn a_ban_with_a_null_pair_value_denies_before_and_after() {
    let not_banned =
        RuleTree::Not(Box::new(exists("members", vec![("user", Operand::User(UserValue::Id)), ("project", field("project"))])));
    let ban = BTreeMap::from([
        ("id".to_string(), text(&test_id("m1"))),
        ("user".to_string(), text(&test_id("alice"))),
        ("project".to_string(), Scalar::Null),
    ]);
    let note = |id: &str, project: Scalar| BTreeMap::from([("id".to_string(), text(&test_id(id))), ("project".to_string(), project)]);
    let (null_note, p1_note) = (note("n1", Scalar::Null), note("n2", text(&test_id("p1"))));
    let members = vec![ban];
    let notes = vec![null_note.clone(), p1_note.clone()];
    let (schema, conn) = populated(&members, &notes, &[]);
    let tables = BTreeMap::from([("members", members.as_slice()), ("notes", notes.as_slice()), ("projects", &[][..])]);
    let banned = rule(not_banned.clone());
    assert_eq!(matching(&conn, &schema, &banned, &alice()), ids(&["n2"]));
    assert!(!model_before(&not_banned, &null_note, &tables, &alice()), "denied before the change");
    assert!(model_before(&not_banned, &p1_note, &tables, &alice()));
    let mut both = ids(&["n1", "n2"]);
    both.sort();
    assert_eq!(matching(&conn, &schema, &banned, &user(&test_id("bob"), "member")), both);
}

/// A candidate row of the collection whose values are, for a quarter of the fields, any scalar: often
/// of another kind than the field.
fn any_cells(collection: &'static str) -> impl Strategy<Value = Vec<Scalar>> {
    columns(collection)[1..].iter().map(|column| prop_oneof![3 => cell(column), 1 => scalar().boxed()].boxed()).collect::<Vec<_>>()
}

/// The share of each pair form in 1000 rules of the differential strategy: both forms, and the false
/// form, must be well represented, so that the properties above test each of them.
#[test]
fn the_rule_strategy_gives_plain_guarded_and_false_pairs() {
    use proptest::strategy::ValueTree;
    let schema = schema();
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let strategy = rule_tree(&["members", "notes", "projects"]);
    let (mut plain, mut guarded, mut never) = (0, 0, 0);
    for _ in 0..1000 {
        let tree = strategy.new_tree(&mut runner).unwrap().current();
        let (sql, _) = rule(tree).to_sql(&schema, &notes(), &alice());
        // a plain pair starts with the other column; a guarded one with the kind of the other column
        plain += sql.matches("WHERE (o").count() + sql.matches(" AND (o").count();
        guarded += sql.matches("CASE typeof(o").count();
        never += sql.matches(" WHERE (0)").count() + sql.matches(" AND (0)").count();
    }
    eprintln!("pairs in 1000 rules: {plain} plain, {guarded} guarded, {never} false");
    assert!(plain >= 300 && guarded >= 300 && never >= 100, "{plain} plain, {guarded} guarded, {never} false");
}

/// The `exists` nodes of a tree.
fn exists_of(tree: &RuleTree) -> Vec<&Exists> {
    match tree {
        RuleTree::Condition(_) | RuleTree::AuditTarget => Vec::new(),
        RuleTree::Exists(node) => vec![node],
        RuleTree::And(items) | RuleTree::Or(items) => items.iter().flat_map(exists_of).collect(),
        RuleTree::Not(inner) => exists_of(inner),
    }
}

/// The share of true `exists` in the cases of the differential property: over 1000 generated cases,
/// each (note, exists node) pair is evaluated with the model. Both outcomes must be common, or the
/// property checks little.
#[test]
fn the_differential_strategy_makes_an_exists_true_and_false_often() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let strategy = (
        rule_tree(&["members", "notes", "projects"]),
        calling_user(),
        table("members", "m", 0..=4),
        table("notes", "n", 1..=4),
        table("projects", "p", 0..=2),
    );
    let (mut yes, mut no) = (0_usize, 0_usize);
    for _ in 0..1000 {
        let (tree, user, members, notes, projects) = strategy.new_tree(&mut runner).unwrap().current();
        let tables = BTreeMap::from([("members", members.as_slice()), ("notes", notes.as_slice()), ("projects", projects.as_slice())]);
        for node in exists_of(&tree) {
            for row in &notes {
                if model(&RuleTree::Exists(node.clone()), row, &tables, &user) == Some(true) {
                    yes += 1;
                } else {
                    no += 1;
                }
            }
        }
    }
    let total = yes + no;
    eprintln!("exists evaluations: {yes} true, {no} false");
    assert!(yes * 100 >= total * 15 && no * 100 >= total * 15, "{yes} true, {no} false");
}

// ---- One join step (`_through`; Task 1e and ruling 49 of plan mail-2) ----

/// The membership of ruling 8 of plan mail-2, by group: a `members` row of the note's mailbox, joined to a
/// `group_members` row of its group for the user.
const BY_GROUP: &str = r#"{"_exists": {"_collection": "members", "_on": {"mailbox": {"_field": "mailbox"}},
    "_through": {"_collection": "group_members", "_on": {"group_id": {"_other": "group_id"}, "user": {"_user": "id"}}}}}"#;

/// The direct membership of ruling 8: a `members` row of the note's mailbox for the user.
const DIRECT: &str = r#"{"_exists": {"_collection": "members", "_on": {"mailbox": {"_field": "mailbox"}, "user": {"_user": "id"}}}}"#;

/// The schema of the join tests, package `j`, with `read` as the read rule of `notes`. `group_members.group_id` is
/// required (NOT NULL), and `members.group_id` is null for a direct member. `wide` has the fields `f0` to `f8`.
fn join_schema(read: &str) -> Result<Schema, ferrobase_data::SchemaError> {
    let wide = (0..9).map(|n| format!(r#""f{n}": {{ "type": "text", "required": false }}"#)).collect::<Vec<_>>().join(", ");
    let json = format!(
        r#"{{
        "formatVersion": 7,
        "collections": {{
            "mailboxes": {{ "fields": {{ "name": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {{}} }},
            "user_groups": {{ "fields": {{ "name": {{ "type": "text", "required": false }} }}, "indexes": [], "rules": {{}} }},
            "group_members": {{
                "fields": {{
                    "group_id": {{ "type": "relation", "target": "user_groups", "onDelete": "cascade", "required": true }},
                    "user": {{ "type": "text", "required": true }}
                }},
                "indexes": [], "rules": {{}}
            }},
            "members": {{
                "fields": {{
                    "mailbox": {{ "type": "relation", "target": "mailboxes", "onDelete": "cascade", "required": true }},
                    "user": {{ "type": "text", "required": false }},
                    "group_id": {{ "type": "relation", "target": "user_groups", "onDelete": "cascade", "required": false }},
                    "role": {{ "type": "text", "required": false }}
                }},
                "indexes": [], "rules": {{}}
            }},
            "wide": {{ "fields": {{ {wide} }}, "indexes": [], "rules": {{}} }},
            "notes": {{
                "fields": {{
                    "mailbox": {{ "type": "relation", "target": "mailboxes", "onDelete": "cascade", "required": true }},
                    "title": {{ "type": "text", "required": false }}
                }},
                "indexes": [], "rules": {{ "read": {read} }}
            }}
        }}
    }}"#
    );
    let mut schema = Schema::from_compiled(&PackageName::parse("j").unwrap(), &json)?;
    schema.validate()?;
    Ok(schema)
}

fn jname(short: &str) -> CollectionName {
    CollectionName::parse(&format!("j/{short}")).unwrap()
}

/// The read rule of `notes` in a join schema.
fn read_rule_of(schema: &Schema) -> RowRule {
    schema.collections[&jname("notes")].rules.read.clone().expect("a read rule")
}

/// The ids of the notes of the join fixture for which the rule's SQL is 1.
fn join_matching(conn: &Connection, schema: &Schema, rule: &RowRule, user: &User) -> Vec<String> {
    let (condition, params) = rule.to_sql(schema, &jname("notes"), user);
    let sql = format!("SELECT \"id\", {condition} FROM \"{}\" AS r ORDER BY \"id\"", jname("notes").table());
    let mut statement = conn.prepare(&sql).unwrap();
    let rows = statement
        .query_map(rusqlite::params_from_iter(params.iter()), |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)))
        .unwrap();
    let mut ids = Vec::new();
    for row in rows {
        let (id, value) = row.unwrap();
        match value {
            Some(1) => ids.push(id),
            Some(0) | None => {}
            other => panic!("the condition gave {other:?} for {id}: {condition}"),
        }
    }
    ids
}

const INSERT_GROUP_MEMBER: &str = r#"INSERT INTO "j_group_members" ("id", "group_id", "user") VALUES (?, ?, ?)"#;
const INSERT_MEMBER: &str = r#"INSERT INTO "j_members" ("id", "mailbox", "user", "group_id", "role") VALUES (?, ?, ?, ?, ?)"#;
const INSERT_NOTE: &str = r#"INSERT INTO "j_notes" ("id", "mailbox", "title") VALUES (?, ?, ?)"#;

/// The join fixture, with the rule `read` on `notes`.
///
/// group_members: gm1 (g1, alice), gm2 (g2, bob). members: m1 (b1, group g1), m2 (b2, group g2), m3 (b3, alice, no
/// group: a direct member), m4 (b4, no user, no group). notes: n1 in b1, n2 in b2, n3 in b3, n4 in b4.
fn join_fixture(read: &str) -> (Schema, Connection) {
    let schema = join_schema(read).unwrap();
    let conn = open(&schema);
    let id = |name: &str| text(&test_id(name));
    for (row, group, member) in [("gm1", "g1", "alice"), ("gm2", "g2", "bob")] {
        conn.execute(INSERT_GROUP_MEMBER, rusqlite::params_from_iter([id(row), id(group), id(member)])).unwrap();
    }
    let members = [
        ("m1", "b1", Scalar::Null, id("g1")),
        ("m2", "b2", Scalar::Null, id("g2")),
        ("m3", "b3", id("alice"), Scalar::Null),
        ("m4", "b4", Scalar::Null, Scalar::Null),
    ];
    for (row, mailbox, member, group) in members {
        conn.execute(INSERT_MEMBER, rusqlite::params_from_iter([id(row), id(mailbox), member, group, text("member")])).unwrap();
    }
    for (row, mailbox) in [("n1", "b1"), ("n2", "b2"), ("n3", "b3"), ("n4", "b4")] {
        conn.execute(INSERT_NOTE, rusqlite::params_from_iter([id(row), id(mailbox), text("t")])).unwrap();
    }
    (schema, conn)
}

/// J1: the join step gives the notes of the user's groups only. A direct member row (`group_id` NULL) does not match
/// the join pair: `group_members.group_id` cannot be null, so the null-safe pair never matches null to null.
#[test]
fn a_join_finds_a_group_member() {
    let (schema, conn) = join_fixture(BY_GROUP);
    let rule = read_rule_of(&schema);
    assert_eq!(join_matching(&conn, &schema, &rule, &alice()), ids(&["n1"]));
    assert_eq!(join_matching(&conn, &schema, &rule, &user(&test_id("bob"), "member")), ids(&["n2"]));
    assert_eq!(join_matching(&conn, &schema, &rule, &user(&test_id("carol"), "member")), ids(&[]));
    // The NOT NULL side of the join pair: the table refuses a group member row with no group.
    let no_group = [text(&test_id("gm9")), Scalar::Null, text(&test_id("alice"))];
    assert!(conn.execute(INSERT_GROUP_MEMBER, rusqlite::params_from_iter(no_group)).is_err());
    // The twin: the direct rule finds alice's direct row, and ruling 8's two rules together give both notes.
    let (schema, conn) = join_fixture(DIRECT);
    assert_eq!(join_matching(&conn, &schema, &read_rule_of(&schema), &alice()), ids(&["n3"]));
    let (schema, conn) = join_fixture(&format!(r#"{{"_or": [{DIRECT}, {BY_GROUP}]}}"#));
    assert_eq!(join_matching(&conn, &schema, &read_rule_of(&schema), &alice()), ids(&["n1", "n3"]));
}

/// J2: the SQL of a join holds no value of the user, of the row or of a literal: each is a bound parameter.
#[test]
fn join_pairs_are_bound() {
    let (schema, conn) = join_fixture(BY_GROUP);
    let rule = read_rule_of(&schema);
    let alice_id = test_id("alice");
    let (sql, params) = rule.to_sql(&schema, &jname("notes"), &alice());
    assert!(!sql.contains(&alice_id), "{sql}");
    assert!(params.contains(&text(&alice_id)), "{params:?}");
    assert!(sql.contains(r#" JOIN "j_group_members" AS o1 ON "#) && sql.contains(" IS "), "one join with null-safe pairs: {sql}");
    let note = row(&[("id", Value::Text(test_id("n9"))), ("mailbox", Value::Text(test_id("b1")))]);
    let (candidate, values) = rule.to_candidate_sql(&schema, &jname("notes"), &alice(), &note, None);
    assert!(!candidate.contains(&test_id("b1")) && !candidate.contains(&alice_id), "{candidate}");
    assert!(values.contains(&text(&test_id("b1"))) && values.contains(&text(&alice_id)), "{values:?}");
    let truth = |user: &User| {
        let (condition, params) = rule.to_candidate_sql(&schema, &jname("notes"), user, &note, None);
        let value: Option<i64> =
            conn.query_row(&format!("SELECT {condition}"), rusqlite::params_from_iter(params.iter()), |r| r.get(0)).unwrap();
        sql_truth(value, &condition)
    };
    assert_eq!(truth(&alice()), Some(true));
    assert_eq!(truth(&user(&test_id("bob"), "member")), Some(false));
    let injection = "x' OR 1=1; DROP TABLE j_members;--";
    let literal = format!(
        r#"{{"_exists": {{"_collection": "members", "_on": {{"mailbox": {{"_field": "mailbox"}}}},
        "_through": {{"_collection": "group_members", "_on": {{"group_id": {{"_other": "group_id"}}, "user": "{injection}"}}}}}}}}"#
    );
    let (schema, conn) = join_fixture(&literal);
    let rule = read_rule_of(&schema);
    let (sql, params) = rule.to_sql(&schema, &jname("notes"), &alice());
    assert!(!sql.contains("DROP") && params.contains(&text(injection)), "{sql}");
    assert_eq!(join_matching(&conn, &schema, &rule, &alice()), ids(&[]));
}

/// J3: an `exists` with a join step counts 2 against `MAX_EXISTS` (8); `_through._on` takes 1 to 8 pairs; a join step
/// on a collection that the schema lacks, or on the rule's own collection, is refused and fails closed.
#[test]
fn the_check_counts_a_join_as_two() {
    let refusal = |read: &str| match join_schema(read) {
        Ok(_) => panic!("the schema accepted the rule {read}"),
        Err(error) => error.to_string(),
    };
    let and = |parts: &[&str]| format!(r#"{{"_and": [{}]}}"#, parts.join(", "));
    assert!(join_schema(&and(&[BY_GROUP; 4])).is_ok(), "4 with a join step count 8");
    let error = refusal(&and(&[BY_GROUP; 5]));
    assert!(error.contains(r#"the rule has 10 "_exists" (one with "_through" counts 2); at most 8"#), "{error}");
    let error = refusal(&and(&[BY_GROUP, BY_GROUP, BY_GROUP, BY_GROUP, DIRECT]));
    assert!(error.contains(r#"the rule has 9 "_exists""#), "{error}");
    assert!(join_schema(&and(&[BY_GROUP, BY_GROUP, BY_GROUP, DIRECT, DIRECT])).is_ok(), "3 with a join step and 2 count 8");

    let wide = |count: usize| {
        let pairs = (0..count)
            .map(|n| if n == 0 { r#""f0": {"_other": "mailbox"}"#.to_string() } else { format!(r#""f{n}": "x""#) })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            r#"{{"_exists": {{"_collection": "members", "_on": {{"mailbox": {{"_field": "mailbox"}}}}, "_through": {{"_collection": "wide", "_on": {{{pairs}}}}}}}}}"#
        )
    };
    assert!(join_schema(&wide(8)).is_ok());
    let error = refusal(&wide(9));
    assert!(error.contains(r#""_on" of "_through" takes 1 to 8 pairs"#), "{error}");

    let step = |collection: &str, on: &str| {
        format!(
            r#"{{"_exists": {{"_collection": "members", "_on": {{"mailbox": {{"_field": "mailbox"}}}}, "_through": {{"_collection": "{collection}", "_on": {on}}}}}}}"#
        )
    };
    let refused = |read: String, message: &str| {
        let error = refusal(&read);
        assert!(error.contains(message), "{read}: {error}");
    };
    refused(step("nowhere", r#"{"user": {"_other": "user"}}"#), r#""_through" names the collection "j/nowhere", which does not exist"#);
    refused(step("notes", r#"{"mailbox": {"_other": "mailbox"}}"#), r#"the collection of "_through" is the rule's own collection"#);
    refused(step("group_members", r#"{"user": {"_user": "id"}}"#), r#"a "_through" needs a pair whose value is {"_other": name}"#);
    refused(step("group_members", r#"{"group_id": {"_other": "nope"}}"#), r#"names the field "nope" of collection "j/members""#);
    refused(step("group_members", r#"{"nope": {"_other": "group_id"}}"#), r#"names the field "nope" of collection "j/group_members""#);
    refused(step("group_members", r#"{"group_id": {"_other": "Group"}}"#), r#"the value of "_other" is not a field name"#);
    refused(step("group_members", r#"{"group_id": {"_other": "group_id"}, "user": null}"#), "cannot hold a null literal");
    refused(step("group_members", "{}"), r#""_on" of "_through" takes 1 to 8 pairs"#);
    let outside = r#"{"_exists": {"_collection": "members", "_on": {"mailbox": {"_other": "mailbox"}}}}"#;
    refused(outside.to_string(), "an operand is a literal");
    let twin = step("group_members", r#"{"group_id": {"_other": "group_id"}}"#);
    assert!(join_schema(&twin).is_ok(), "{twin}");

    // A tree built in code that the schema would refuse fails closed.
    let (schema, _conn) = join_fixture(BY_GROUP);
    let tree = |join: &str, field: &str| {
        rule(RuleTree::Exists(Exists {
            collection: jname("members"),
            pairs: vec![("mailbox".into(), Operand::Field("mailbox".into()))],
            through: Some(ferrobase_data::Through {
                collection: jname(join),
                pairs: vec![(field.into(), ferrobase_data::ThroughOperand::Other(field.into()))],
            }),
        }))
    };
    let closed = ("(0)".to_string(), vec![]);
    assert_eq!(tree("nowhere", "group_id").to_sql(&schema, &jname("notes"), &alice()), closed);
    assert_eq!(tree("notes", "mailbox").to_sql(&schema, &jname("notes"), &alice()), closed);
    assert_ne!(tree("group_members", "group_id").to_sql(&schema, &jname("notes"), &alice()), closed, "the twin compiles");
    let no_other = rule(RuleTree::Exists(Exists {
        collection: jname("members"),
        pairs: vec![("mailbox".into(), Operand::Field("mailbox".into()))],
        through: Some(ferrobase_data::Through {
            collection: jname("group_members"),
            pairs: vec![("user".into(), ferrobase_data::ThroughOperand::Operand(Operand::User(UserValue::Id)))],
        }),
    }));
    assert_eq!(no_other.to_sql(&schema, &jname("notes"), &alice()), closed);
}

/// J6: a pair of a join step with `_other` has a side that cannot be null (a `required` field or `id`). With two
/// optional sides, a row with null on each side would match (`NULL IS NULL`) and grant the rows: the schema refuses
/// it, and a tree built in code fails closed. The twins with one required side pass.
#[test]
fn a_join_pair_needs_a_side_that_cannot_be_null() {
    let step = |collection: &str, on: &str| {
        format!(
            r#"{{"_exists": {{"_collection": "members", "_on": {{"mailbox": {{"_field": "mailbox"}}}}, "_through": {{"_collection": "{collection}", "_on": {on}}}}}}}"#
        )
    };
    let message = r#"neither is required; one side must be required, so that null never matches null"#;
    for (collection, on) in
        [("wide", r#"{"f0": {"_other": "role"}}"#), ("wide", r#"{"f0": {"_other": "group_id"}, "f1": {"_other": "mailbox"}}"#)]
    {
        match join_schema(&step(collection, on)) {
            Ok(_) => panic!("the schema accepted the step {on}"),
            Err(error) => assert!(error.to_string().contains(message), "{on}: {error}"),
        }
    }
    // The twins: a required field of the `exists` collection, a required field of the join collection, and `id`.
    for (collection, on) in [
        ("wide", r#"{"f0": {"_other": "mailbox"}}"#),
        ("group_members", r#"{"user": {"_other": "user"}}"#),
        ("wide", r#"{"f0": {"_other": "id"}}"#),
    ] {
        assert!(join_schema(&step(collection, on)).is_ok(), "{on}");
    }
    let (schema, _conn) = join_fixture(BY_GROUP);
    let tree = |other: &str| {
        rule(RuleTree::Exists(Exists {
            collection: jname("members"),
            pairs: vec![("mailbox".into(), Operand::Field("mailbox".into()))],
            through: Some(ferrobase_data::Through {
                collection: jname("wide"),
                pairs: vec![("f0".into(), ferrobase_data::ThroughOperand::Other(other.into()))],
            }),
        }))
    };
    let closed = ("(0)".to_string(), vec![]);
    assert_eq!(tree("role").to_sql(&schema, &jname("notes"), &alice()), closed);
    assert_ne!(tree("mailbox").to_sql(&schema, &jname("notes"), &alice()), closed, "the twin compiles");
}
