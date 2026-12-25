//! `expand` and aggregates of `db.find` and `db.aggregate` of `ferrobase:server`, with full authority and as a user (plan of
//! part 3b, Task 10). The tests of the leak paths come first: a user must not learn about a row that it cannot read, not by
//! an expanded relation, not by a count, a sum, a minimum or a maximum, not by an error text, and not by a difference
//! between a missing and a null relation.
//!
//! Test rules: no sleep and no bound on elapsed time; `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::events;
use crate::support;

use std::sync::Arc;

use ferrobase_data::{
    AggregateFn, AggregateQuery, Authority, CollectionName, Database, Durability, Measure, Op, Options, PackageName, Row, Schema, User,
    Value, test_id,
};
use ferrobase_js::{CallError, Pool, PoolSettings};
use serde_json::{Value as Json, json};
use support::{TestTimer, bundle, tokio_runtime, within_guard};

/// Three collections. A row of each is readable when it is public or when the user owns it; `authors.secret` has a field
/// rule of its own. `comments.note` has an index, so that `comments_via_note` is a back relation of `notes`.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "authors": {
            "fields": {
                "name": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "secret": { "type": "text", "required": false, "read": { "owner": { "_eq": { "_user": "id" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "notes": {
            "fields": {
                "title": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "amount": { "type": "int", "required": false },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false }
            },
            "indexes": [{ "fields": ["author"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        },
        "boxes": {
            "fields": {
                "expand": { "type": "text", "required": false },
                "author": { "type": "relation", "target": "authors", "onDelete": "setNull", "required": false }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        },
        "comments": {
            "fields": {
                "body": { "type": "text", "required": true },
                "owner": { "type": "text", "required": true },
                "private": { "type": "bool", "required": true },
                "note": { "type": "relation", "target": "notes", "onDelete": "cascade", "required": false }
            },
            "indexes": [{ "fields": ["note"], "unique": false }],
            "rules": {
                "read": { "_or": [{ "private": { "_eq": false } }, { "owner": { "_eq": { "_user": "id" } } }] },
                "create": {}, "update": {}, "delete": {}
            }
        }
    }
}"#;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

fn collection(short: &str) -> CollectionName {
    CollectionName::parse(&format!("notes/{short}")).unwrap()
}

fn user(name: &str) -> User {
    ferrobase_data::test_user(test_id(name), "member")
}

fn row(fields: Vec<(&str, Value)>) -> Row {
    fields.into_iter().map(|(key, value)| (key.to_string(), value)).collect()
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn id(name: &str) -> Value {
    Value::Text(test_id(name))
}

fn insert(short: &str, fields: Vec<(&str, Value)>) -> Op {
    Op::Insert { collection: collection(short), row: row(fields) }
}

fn author(key: &str, name: &str, owner: &str, private: bool, secret: &str) -> Op {
    insert(
        "authors",
        vec![("id", id(key)), ("name", text(name)), ("owner", id(owner)), ("private", Value::Bool(private)), ("secret", text(secret))],
    )
}

fn note(key: &str, owner: &str, private: bool, author: Option<&str>, amount: i64) -> Op {
    let mut fields = vec![
        ("id", id(key)),
        ("title", text(key)),
        ("owner", id(owner)),
        ("private", Value::Bool(private)),
        ("amount", Value::Int(amount)),
    ];
    if let Some(author) = author {
        fields.push(("author", id(author)));
    }
    insert("notes", fields)
}

fn comment(key: &str, note: &str, owner: &str, private: bool) -> Op {
    insert(
        "comments",
        vec![("id", id(key)), ("body", text(key)), ("owner", id(owner)), ("private", Value::Bool(private)), ("note", id(note))],
    )
}

/// The data of the tests. `a2` and `n3` are private to bob; `c2` is private to bob; `c4` is a public comment on the private
/// note `n3`; `n4` has no author.
fn data() -> Vec<Op> {
    vec![
        author("a1", "A1", "alice", false, "s1"),
        author("a2", "A2", "bob", true, "s2"),
        note("n1", "alice", false, Some("a1"), 10),
        note("n2", "alice", false, Some("a2"), 20),
        note("n3", "bob", true, Some("a1"), 1000),
        note("n4", "alice", false, None, 5),
        comment("c1", "n1", "alice", false),
        comment("c2", "n1", "bob", true),
        comment("c3", "n1", "bob", false),
        comment("c4", "n3", "bob", false),
    ]
}

/// The payload of a call: the ids of the rows, and the two users.
fn payload() -> String {
    let ids: serde_json::Map<String, Json> =
        ["a1", "a2", "n1", "n2", "n3", "n4", "n9"].iter().map(|key| ((*key).to_string(), json!(test_id(key)))).collect();
    let user_json = |name: &str| json!({ "id": test_id(name), "role": "member" });
    json!({ "ids": ids, "alice": user_json("alice"), "bob": user_json("bob") }).to_string()
}

const PRELUDE: &str = "import { hooks, jobs, db } from 'ferrobase:server'
hooks.before('notes/notes', 'create', async () => {})
";

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
}

fn server(body: &str) -> Server {
    events::start();
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 4 * support::CALL_MEMORY,
        after_calls: 4,
        ..PoolSettings::default()
    };
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{body}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options {
        durability: Durability::Off,
        on_commit: Box::new(pool.after_listener()),
        hook_timer: timer.clone(),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    db.write_as(&Authority::Full, data()).unwrap();
    Server { _dir: dir, db, pool }
}

impl Server {
    /// The result of the job `name`, run with the standard payload, as JSON.
    fn ran(&self, name: &str) -> Result<Json, CallError> {
        let runtime = tokio_runtime();
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, name_text, payload) = (self.pool.clone(), name.to_string(), payload());
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_for_tests(&name_text, &payload).await);
        });
        within_guard(&receiver, &format!("the end of the job {name}")).map(|text| serde_json::from_str(&text).unwrap_or(Json::String(text)))
    }
}

/// The groups of an aggregate as `db.aggregate` gives them: `{ group, values }`.
fn groups_json(snapshot: &ferrobase_data::AggregateSnapshot) -> Json {
    Json::Array(snapshot.groups.iter().map(|group| json!({ "group": group.key, "values": group.values })).collect())
}

// ---- E1, E2: expand ----

#[test]
fn find_with_expand_gives_the_related_records_by_path() {
    let server = server(
        "jobs.define('e1', async ({ payload }) => {
    const notes = await db.find('notes/notes', { expand: ['author', 'comments_via_note'] })
    const out = {}
    for (const note of notes) {
        const e = note.expand
        out[note.title] = {
            author: e.author === undefined ? 'absent' : e.author.name,
            comments: e.comments_via_note.map((c) => c.body).sort(),
        }
    }
    const comments = await db.find('notes/comments', { where: { body: { _eq: 'c4' } }, expand: ['note.author'] })
    const nested = comments[0].expand.note
    out.nested = [nested.title, nested.expand.author.name]
    return out
})
",
    );
    assert_eq!(
        server.ran("e1"),
        Ok(json!({
            "n1": { "author": "A1", "comments": ["c1", "c2", "c3"] },
            "n2": { "author": "A2", "comments": [] },
            "n3": { "author": "A1", "comments": ["c4"] },
            "n4": { "author": "absent", "comments": [] },
            "nested": ["n3", "A1"],
        }))
    );
}

#[test]
fn a_user_does_not_see_a_related_record_that_its_rule_hides() {
    let server = server(
        "jobs.define('e2', async ({ payload }) => {
    const alice = db.as(payload.alice)
    const notes = await alice.find('notes/notes', { expand: ['author', 'comments_via_note'] })
    const by = {}
    for (const note of notes) by[note.title] = note
    const out = {}
    out.titles = notes.map((n) => n.title).sort()
    out.n1 = [by.n1.expand.author.name, by.n1.expand.comments_via_note.map((c) => c.body).sort()]
    // A hidden target and no link give the same `expand`.
    out.hiddenLooksLikeNone = JSON.stringify(by.n2.expand) === JSON.stringify(by.n4.expand)
    out.n2 = Object.keys(by.n2.expand).sort()
    const comments = await alice.find('notes/comments', { expand: ['note'] })
    const c4 = comments.find((c) => c.body === 'c4')
    out.c4 = [c4.expand.note === undefined, JSON.stringify(c4).includes('\"n3\"'), JSON.stringify(c4).includes('1000')]
    out.commentBodies = comments.map((c) => c.body).sort()
    // The field rules of a related record are those of the user.
    const bob = db.as(payload.bob)
    const [viaFind] = await bob.find('notes/notes', { where: { title: { _eq: 'n1' } }, expand: ['author'] })
    const direct = await bob.get('notes/authors', payload.ids.a1)
    out.bobAuthor = [JSON.stringify(viaFind.expand.author) === JSON.stringify(direct), JSON.stringify(viaFind.expand.author).includes('s1')]
    const [mine] = await alice.find('notes/notes', { where: { title: { _eq: 'n1' } }, expand: ['author'] })
    out.aliceSecret = mine.expand.author.secret
    return out
})
",
    );
    assert_eq!(
        server.ran("e2"),
        Ok(json!({
            "titles": ["n1", "n2", "n4"],
            "n1": ["A1", ["c1", "c3"]],
            "hiddenLooksLikeNone": true,
            "n2": ["comments_via_note"],
            "c4": [true, false, false],
            "commentBodies": ["c1", "c3", "c4"],
            "bobAuthor": [true, false],
            "aliceSecret": "s1",
        }))
    );
}

// ---- E3, E4 and the leak paths of aggregates ----

#[test]
fn aggregate_gives_the_groups_of_an_agg_frame_for_the_same_user() {
    let server = server(
        "jobs.define('e3', async ({ payload }) => {
    return await db.as(payload.alice).aggregate('notes/notes', {
        groupBy: ['owner'],
        measures: [{ fn: 'count', as: 'n' }, { fn: 'sum', field: 'amount', as: 'total' }],
    })
})
",
    );
    // The `agg` frame of a sync server calls `Database::query_aggregate` with this query and user.
    let query = AggregateQuery {
        group_by: vec!["owner".to_string()],
        measures: vec![
            Measure { function: AggregateFn::Count, field: None, name: "n".to_string() },
            Measure { function: AggregateFn::Sum, field: Some("amount".to_string()), name: "total".to_string() },
        ],
    };
    let frame = server.db.query_aggregate(&user("alice"), &collection("notes"), None, &query).unwrap();
    assert_eq!(groups_json(&frame), json!([{ "group": [test_id("alice")], "values": { "n": 3, "total": 35 } }]));
    assert_eq!(server.ran("e3"), Ok(groups_json(&frame)));
}

#[test]
fn aggregate_with_full_authority_counts_each_row() {
    let server = server(
        "jobs.define('e4', async () => {
    const all = await db.aggregate('notes/notes', {
        measures: [{ fn: 'count', as: 'n' }, { fn: 'sum', field: 'amount', as: 'total' }, { fn: 'min', field: 'amount', as: 'lo' }, { fn: 'max', field: 'amount', as: 'hi' }],
    })
    const private_ = await db.aggregate('notes/notes', { where: { private: { _eq: true } }, measures: [{ fn: 'count', as: 'n' }] })
    return [all, private_]
})
",
    );
    assert_eq!(
        server.ran("e4"),
        Ok(json!([
            [{ "group": [], "values": { "n": 4, "total": 1035, "lo": 5, "hi": 1000 } }],
            [{ "group": [], "values": { "n": 1 } }],
        ]))
    );
}

#[test]
fn a_user_aggregate_counts_only_the_rows_that_its_rule_lets_it_read() {
    let server = server(
        "jobs.define('leak', async ({ payload }) => {
    const alice = db.as(payload.alice)
    const bob = db.as(payload.bob)
    const stats = [{ fn: 'count', as: 'n' }, { fn: 'sum', field: 'amount', as: 'total' }, { fn: 'min', field: 'amount', as: 'lo' }, { fn: 'max', field: 'amount', as: 'hi' }]
    const out = {}
    out.alice = (await alice.aggregate('notes/notes', { measures: stats }))[0].values
    out.bob = (await bob.aggregate('notes/notes', { measures: stats }))[0].values
    // A group of a hidden row does not exist; a shared group does not count the hidden row.
    const byAuthor = await alice.aggregate('notes/notes', { groupBy: ['author'], measures: [{ fn: 'count', as: 'n' }] })
    out.byAuthor = byAuthor.map((g) => [g.group[0] === null ? null : g.group[0] === payload.ids.a1 ? 'a1' : 'a2', g.values.n])
    const byOwner = await alice.aggregate('notes/notes', { groupBy: ['owner'], measures: [{ fn: 'count', as: 'n' }] })
    out.owners = byOwner.length
    // A filter does not count a hidden row either.
    out.filtered = (await alice.aggregate('notes/notes', { where: { private: { _eq: true } }, measures: [{ fn: 'count', as: 'n' }, { fn: 'sum', field: 'amount', as: 'total' }] }))[0].values
    out.filteredFull = (await db.aggregate('notes/notes', { where: { private: { _eq: true } }, measures: [{ fn: 'count', as: 'n' }] }))[0].values
    // A collection of comments: a public comment on a hidden note counts, a private comment of another user does not.
    out.comments = (await alice.aggregate('notes/comments', { measures: [{ fn: 'count', as: 'n' }] }))[0].values
    return out
})
",
    );
    let by_author = json!([["a1", 1], ["a2", 1], [Json::Null, 1]]);
    let mut seen = server.ran("leak").unwrap();
    // The groups come in key order; the test sorts them by the name that it made, so that it does not depend on id order.
    if let Some(list) = seen.get_mut("byAuthor").and_then(Json::as_array_mut) {
        list.sort_by_key(ToString::to_string);
    }
    assert_eq!(
        seen,
        json!({
            "alice": { "n": 3, "total": 35, "lo": 5, "hi": 20 },
            "bob": { "n": 4, "total": 1035, "lo": 5, "hi": 1000 },
            "byAuthor": by_author,
            "owners": 1,
            "filtered": { "n": 0, "total": null },
            "filteredFull": { "n": 1 },
            "comments": { "n": 3 },
        })
    );
}

#[test]
fn an_error_of_an_aggregate_holds_no_value_of_a_row() {
    let server = server(
        "jobs.define('errors', async ({ payload }) => {
    const alice = db.as(payload.alice)
    const out = []
    for (const run of [
        () => alice.aggregate('notes/authors', { groupBy: ['secret'], measures: [{ fn: 'count', as: 'n' }] }),
        () => alice.aggregate('notes/authors', { measures: [{ fn: 'max', field: 'secret', as: 'm' }] }),
        () => alice.aggregate('notes/notes', { measures: [{ fn: 'sum', field: 'title', as: 'm' }] }),
    ]) {
        try { await run() } catch (error) { out.push([error.code, error.message]) }
    }
    return out
})
",
    );
    let seen = server.ran("errors").unwrap();
    let codes: Vec<&str> = seen.as_array().unwrap().iter().map(|error| error[0].as_str().unwrap()).collect();
    assert_eq!(codes, ["invalid_aggregate"; 3]);
    let all = seen.to_string();
    for value in ["s1", "s2", "A1", "A2", "1000", &test_id("alice"), &test_id("bob")] {
        assert!(!all.contains(value), "the error text holds {value}: {all}");
    }
}

#[test]
fn full_authority_groups_by_a_field_with_a_read_rule_and_a_user_is_refused() {
    let server = server(
        "jobs.define('hidden', async ({ payload }) => {
    const request = { groupBy: ['secret'], measures: [{ fn: 'count', as: 'n' }] }
    const refused = async (run) => {
        try { await run(); return 'none' } catch (error) { return error.code }
    }
    return {
        full: await db.aggregate('notes/authors', request),
        tx: await db.transaction(async (tx) => tx.aggregate('notes/authors', request)),
        max: (await db.aggregate('notes/authors', { measures: [{ fn: 'max', field: 'secret', as: 'm' }] }))[0].values.m,
        bob: await refused(() => db.as(payload.bob).aggregate('notes/authors', request)),
        txBob: await refused(() => db.transaction(async (tx) => tx.as(payload.bob).aggregate('notes/authors', request))),
    }
})
",
    );
    let groups = json!([{ "group": ["s1"], "values": { "n": 1 } }, { "group": ["s2"], "values": { "n": 1 } }]);
    assert_eq!(
        server.ran("hidden"),
        Ok(json!({ "full": groups, "tx": groups, "max": "s2", "bob": "invalid_aggregate", "txBob": "invalid_aggregate" }))
    );
}

// ---- E5: the open transaction ----

#[test]
fn expand_and_aggregate_work_inside_db_transaction_on_the_open_writes() {
    let server = server(
        "jobs.define('e5', async ({ payload }) => db.transaction(async (tx) => {
    await tx.create('notes/notes', { id: payload.ids.n9, title: 'n9', owner: payload.alice.id, private: true, author: payload.ids.a1, amount: 7 })
    const count = [{ fn: 'count', as: 'n' }]
    const found = await tx.find('notes/notes', { where: { title: { _eq: 'n9' } }, expand: ['author'] })
    const bobFound = await tx.as(payload.bob).find('notes/notes', { where: { title: { _eq: 'n9' } }, expand: ['author'] })
    return {
        full: (await tx.aggregate('notes/notes', { measures: count }))[0].values.n,
        alice: (await tx.as(payload.alice).aggregate('notes/notes', { measures: count }))[0].values.n,
        bob: (await tx.as(payload.bob).aggregate('notes/notes', { measures: count }))[0].values.n,
        author: found[0].expand.author.name,
        bobFound: bobFound.length,
    }
}))
jobs.define('after', async () => (await db.aggregate('notes/notes', { measures: [{ fn: 'count', as: 'n' }] }))[0].values.n)
",
    );
    assert_eq!(server.ran("e5"), Ok(json!({ "full": 5, "alice": 4, "bob": 4, "author": "A1", "bobFound": 0 })));
    assert_eq!(server.ran("after"), Ok(json!(5)));
}

// ---- E6: the codes of the frames ----

#[test]
fn a_bad_expand_or_aggregate_has_the_code_of_its_frame() {
    let server = server(
        "jobs.define('e6', async ({ payload }) => {
    const codes = []
    const attempt = async (run) => {
        try { await run(); codes.push('none') } catch (error) { codes.push(error instanceof TypeError ? 'TypeError' : error.code) }
    }
    const count = [{ fn: 'count', as: 'n' }]
    await attempt(() => db.find('notes/notes', { expand: ['nonsense'] }))
    await attempt(() => db.find('notes/notes', { expand: [] }))
    await attempt(() => db.find('notes/notes', { expand: Array(17).fill('author') }))
    await attempt(() => db.as(payload.alice).find('notes/notes', { expand: ['nonsense'] }))
    await attempt(() => db.find('notes/notes', { expand: 'author' }))
    await attempt(() => db.aggregate('notes/notes', { measures: [] }))
    await attempt(() => db.aggregate('notes/notes', {}))
    await attempt(() => db.aggregate('notes/notes', { groupBy: ['nope'], measures: count }))
    await attempt(() => db.aggregate('notes/notes', { measures: [{ fn: 'count', as: 'n', bogus: 1 }] }))
    await attempt(() => db.aggregate('notes/notes', { measures: [{ fn: 'median', as: 'n' }] }))
    await attempt(() => db.aggregate('notes/notes', { where: { nope: { _eq: 1 } }, measures: count }))
    await attempt(() => db.aggregate('nope/nope', { measures: count }))
    await attempt(() => db.aggregate('notes/notes', null))
    return codes
})
",
    );
    assert_eq!(
        server.ran("e6"),
        Ok(json!([
            "invalid_expand",
            "invalid_expand",
            "invalid_expand",
            "invalid_expand",
            "TypeError",
            "invalid_aggregate",
            "invalid_aggregate",
            "invalid_aggregate",
            "invalid_aggregate",
            "invalid_aggregate",
            "invalid_expression",
            "unknown_collection",
            "TypeError",
        ]))
    );
}

#[test]
fn a_collection_with_a_field_named_expand_is_refused_and_not_overwritten() {
    let server = server(
        "jobs.define('reserved', async ({ payload }) => {
    await db.create('notes/boxes', { id: payload.ids.n9, expand: 'stored', author: payload.ids.a1 })
    const plain = await db.find('notes/boxes')
    const out = [plain[0].expand]
    for (const run of [() => db.find('notes/boxes', { expand: ['author'] }), () => db.as(payload.alice).find('notes/boxes', { expand: ['author'] })]) {
        try { await run() } catch (error) { out.push(error.code) }
    }
    return out
})
",
    );
    assert_eq!(server.ran("reserved"), Ok(json!(["stored", "invalid_expand", "invalid_expand"])));
}

// ---- The options are read as own data, and a changed prototype does not rewrite them ----

#[test]
fn a_changed_prototype_changes_neither_the_options_nor_the_request() {
    let server = server(
        "jobs.define('tamper', async ({ payload }) => {
    const count = [{ fn: 'count', as: 'n' }]
    const has = (object, key) => Object.prototype.hasOwnProperty.call(object, key)
    let out
    Object.prototype.expand = ['author']
    Object.prototype.groupBy = ['owner']
    Object.prototype.measures = [{ fn: 'sum', field: 'amount', as: 'bad' }]
    Object.prototype.where = { title: { _eq: 'zzz' } }
    Object.prototype.limit = 1
    Object.prototype.orderBy = 5
    Object.prototype.field = 'amount'
    Object.prototype.toJSON = function () { return 'tampered' }
    Array.prototype.toJSON = function () { return 'tampered' }
    try {
        const plain = await db.find('notes/notes', {})
        const expanded = await db.find('notes/notes', { where: { title: { _eq: 'n1' } }, expand: ['author'] })
        const groups = await db.aggregate('notes/notes', { measures: count })
        const asUser = await db.as(payload.alice).aggregate('notes/notes', { measures: count })
        out = [plain.length, plain.some((r) => has(r, 'expand')), expanded[0].expand.author.name, groups.length, groups[0].group.length, groups[0].values.n, asUser[0].values.n]
    } finally {
        delete Object.prototype.expand
        delete Object.prototype.groupBy
        delete Object.prototype.measures
        delete Object.prototype.where
        delete Object.prototype.limit
        delete Object.prototype.orderBy
        delete Object.prototype.field
        delete Object.prototype.toJSON
        delete Array.prototype.toJSON
    }
    return out
})
",
    );
    assert_eq!(server.ran("tamper"), Ok(json!([4, false, "A1", 1, 0, 4, 3])));
}

// ---- g123: field lists ----

/// g123 R5, R6: an expand item `{ path, fields }` gives only the listed fields of the last node of its path (also a path
/// of depth 2: `note.author`, where `note` comes in full); a text item gives the full related rows; the root's link
/// field that drives `author` is not returned when it is not listed. A path with a list given twice is refused.
#[test]
fn expand_objects_give_the_fields_of_each_path() {
    let server = server(
        "const keys = (row) => Object.keys(row).sort().join(',')
jobs.define('objects', async () => {
    const notes = await db.find('notes/notes', { fields: ['title'], expand: [{ path: 'author', fields: ['name'] }, 'comments_via_note'] })
    const n1 = notes.find((n) => n.title === 'n1')
    const comments = n1.expand.comments_via_note
    return [keys(n1), keys(n1.expand.author), n1.expand.author.name, comments.map((c) => c.body).sort(), keys(comments[0])]
})
jobs.define('deep', async () => {
    const comments = await db.find('notes/comments', { expand: [{ path: 'note.author', fields: ['name'] }] })
    const c1 = comments.find((c) => c.body === 'c1')
    return [keys(c1.expand.note), keys(c1.expand.note.expand.author), c1.expand.note.expand.author.name]
})
jobs.define('twice', async () => {
    const tries = [
        () => db.find('notes/notes', { expand: ['author', { path: 'author', fields: ['name'] }] }),
        () => db.find('notes/notes', { expand: [{ path: 'author', fields: ['name'] }, { path: 'author', fields: ['id'] }] }),
        () => db.find('notes/notes', { expand: [{ path: 'author', fields: ['nope'] }] }),
    ]
    const out = []
    for (const run of tries) {
        try { await run(); out.push('ran') } catch (e) { out.push(e instanceof TypeError ? 'TypeError' : e.code) }
    }
    return out
})
",
    );
    assert_eq!(
        server.ran("objects"),
        Ok(json!(["_version,expand,id,title", "_version,id,name", "A1", ["c1", "c2", "c3"], "_version,body,id,note,owner,private"]))
    );
    assert_eq!(server.ran("deep"), Ok(json!(["_version,amount,author,expand,id,owner,private,title", "_version,id,name", "A1"])));
    assert_eq!(server.ran("twice"), Ok(json!(["invalid_request", "invalid_request", "invalid_request"])));
}

/// g123 fix round 2: an expand item that is a Proxy gives the request the values of its descriptors, read once: a `get`
/// that gives another list than the descriptor cannot widen the fields of the node.
#[test]
fn a_proxy_expand_item_gives_the_values_that_were_checked() {
    let server = server(
        "jobs.define('proxy', async () => {
    const item = new Proxy({ path: 'author', fields: ['name'] }, {
        get(target, key, receiver) { return key === 'fields' ? ['name', 'owner'] : Reflect.get(target, key, receiver) },
    })
    const notes = await db.find('notes/notes', { expand: [item] })
    const n1 = notes.find((n) => n.title === 'n1')
    return Object.keys(n1.expand.author).sort().join(',')
})
",
    );
    assert_eq!(server.ran("proxy"), Ok(json!("_version,id,name")));
}

/// g123 guard (R4): a user that lists a field with a field read rule sees it only where the rule lets it, as in a read
/// with no list; the rule's own column (`owner`) is read for the rule and is not returned.
#[test]
fn a_user_with_fields_does_not_see_a_hidden_field() {
    let server = server(
        "jobs.define('hidden', async ({ payload }) => {
    const rows = await db.as(payload.bob).find('notes/authors', { fields: ['secret'] })
    const out = {}
    for (const row of rows) out[row.id] = [Object.keys(row).sort().join(','), row.secret === undefined ? null : row.secret]
    return out
})
",
    );
    let mut expected = serde_json::Map::new();
    expected.insert(test_id("a1"), json!(["_version,id", null]));
    expected.insert(test_id("a2"), json!(["_version,id,secret", "s2"]));
    assert_eq!(server.ran("hidden"), Ok(Json::Object(expected)));
}
