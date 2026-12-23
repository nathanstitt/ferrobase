//! The session values in rules (1c spec section 22a): `session.mfa` and `session.kind` are fixed for the life of a
//! connection, come from the identity of its token, and reach the row rules, the write rules and the field rules. Server
//! code that acts as a user has the kind `server`, which no connection has.
use ferrobase_data::{SessionKindValue, SessionValues, User, UserId};
use ferrobase_sync::{
    auth::SessionKind,
    test_support::{Client, TestAuthenticator, TestServer, start, test_id},
};
use serde_json::{Value, json};

/// `docs`: a row is readable and writable by its owner in a session that proved a second factor. `notes`: a row is
/// readable and writable by its owner; its `secret` is hidden from an API token. `marks`: one readable row for each
/// session kind (`kind` names it), so a read shows the kind that the rule saw; `proved` reads with `mfa`.
const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "docs": {
            "fields": { "owner": { "type": "text", "required": true }, "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } }, "_session": { "mfa": { "_eq": true } } },
                "create": { "owner": { "_eq": { "_user": "id" } }, "_session": { "mfa": { "_eq": true } } },
                "update": { "owner": { "_eq": { "_user": "id" } }, "_session": { "mfa": { "_eq": true } } },
                "delete": { "owner": { "_eq": { "_user": "id" } }, "_session": { "mfa": { "_eq": true } } }
            }
        },
        "notes": {
            "fields": {
                "owner": { "type": "text", "required": true },
                "secret": { "type": "text", "required": false, "read": { "_session": { "kind": { "_neq": "api_token" } } } }
            },
            "indexes": [],
            "rules": {
                "read": { "owner": { "_eq": { "_user": "id" } } },
                "create": { "owner": { "_eq": { "_user": "id" } } },
                "update": null,
                "delete": null
            }
        },
        "marks": {
            "fields": { "kind": { "type": "text", "required": true } },
            "indexes": [],
            "rules": {
                "read": { "kind": { "_eq": { "_session": "kind" } } },
                "create": { "_session": { "kind": { "_eq": "server" } } },
                "update": null,
                "delete": null
            }
        },
        "proved": {
            "fields": { "kind": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "_session": { "mfa": { "_eq": true } } }, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

fn alice() -> String {
    test_id("alice")
}

/// Alice in a session of kind `user` that proved a second factor: the writer of the seed rows.
fn alice_with_mfa() -> User {
    User { id: UserId::from(alice()), role: "member".into(), session: SessionValues::of(SessionKindValue::User, true) }
}

/// A server with the user alice, her doc `d1`, her note `n1` with a secret, and one mark of each kind.
async fn serve() -> TestServer {
    let server = start(SCHEMA).await;
    let doc = json!({"op": "insert", "collection": "notes/docs", "row": {"id": test_id("d1"), "owner": alice(), "title": "t"}});
    let note = json!({"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "owner": alice(), "secret": "s"}});
    server.write_as(&alice_with_mfa(), json!([doc, note])).expect("the seed rows");
    let marks: Vec<Value> = ["user", "api_token", "impersonation", "server"]
        .iter()
        .enumerate()
        .flat_map(|(n, kind)| {
            let id = test_id(&format!("m{n}"));
            let proved = test_id(&format!("p{n}"));
            [
                json!({"op": "insert", "collection": "notes/marks", "row": {"id": id, "kind": kind}}),
                json!({"op": "insert", "collection": "notes/proved", "row": {"id": proved, "kind": kind}}),
            ]
        })
        .collect();
    server.write_as(&User::server(UserId::from(alice()), "member".into()), json!(marks)).expect("the marks, written as server code");
    server
}

/// A connection of alice with the session values `kind` and `mfa`.
async fn connect(server: &TestServer, kind: SessionKind, mfa: bool, session: &str) -> (Client, Value) {
    Client::connect_with_token(server.port, &TestAuthenticator::token_with(&alice(), kind, mfa, session)).await
}

/// The rows of a snapshot of `collection`.
async fn rows(client: &mut Client, sub: &str, collection: &str) -> Vec<Value> {
    client.send(json!({"t": "sub", "id": sub, "collection": format!("notes/{collection}"), "where": null})).await;
    let snapshot = client.next().await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    snapshot["rows"].as_array().expect("the rows").clone()
}

/// The `kind` of each row of a snapshot of `collection`.
async fn kinds(client: &mut Client, sub: &str, collection: &str) -> Vec<String> {
    rows(client, sub, collection).await.iter().map(|row| row["kind"].as_str().expect("a kind").to_string()).collect()
}

/// A write of a new doc of alice.
fn new_doc(name: &str) -> Value {
    json!([{"op": "insert", "collection": "notes/docs", "row": {"id": test_id(name), "owner": alice(), "title": "new"}}])
}

/// With the rule `and(eq(doc.owner, user.id), eq(session.mfa, true))`: a connection with `mfa` false gets no row and a
/// write is `rule_denied`; a connection with `mfa` true gets the row and its write commits (the positive control).
#[tokio::test]
async fn a_rule_on_session_mfa() {
    let server = serve().await;
    let (mut without, _) = connect(&server, SessionKind::User, false, "s1").await;
    assert!(rows(&mut without, "s", "docs").await.is_empty(), "no row without a second factor");
    let refused = without.write("w", new_doc("d2")).await;
    assert_eq!((refused["ok"].clone(), refused["error"]["code"].clone()), (json!(false), json!("rule_denied")), "{refused}");
    let (mut with, ready) = connect(&server, SessionKind::User, true, "s2").await;
    assert_eq!(ready["auth"]["mfa"], true, "{ready}");
    let found = rows(&mut with, "s", "docs").await;
    assert_eq!(found.len(), 1, "the positive control: {found:?}");
    assert_eq!(found[0]["id"], test_id("d1").as_str());
    let written = with.write("w", new_doc("d3")).await;
    assert_eq!(written["ok"], true, "the positive control: {written}");
}

/// A field read rule on `session.kind` hides the field from an API token; a session of kind `user` reads it (the
/// positive control). The row is readable for both.
#[tokio::test]
async fn a_field_rule_on_session_kind() {
    let server = serve().await;
    let (mut token, ready) = connect(&server, SessionKind::ApiToken, false, "t1").await;
    assert_eq!(ready["auth"]["kind"], "api_token", "{ready}");
    let seen = rows(&mut token, "s", "notes").await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].get("secret").is_none(), "the API token does not read the secret: {seen:?}");
    let (mut user, _) = connect(&server, SessionKind::User, false, "s1").await;
    let seen = rows(&mut user, "s", "notes").await;
    assert_eq!(seen[0]["secret"], "s", "the positive control: {seen:?}");
}

/// `Database::query` with `User::server(..)`: `eq(session.kind, 'server')` is true and `eq(session.mfa, true)` is
/// false. The same reads as a user session see the mark of its own kind.
#[tokio::test]
async fn server_kind_in_a_rule() {
    let server = serve().await;
    let code = User::server(UserId::from(alice()), "member".into());
    let marks = server.rows_of(&code, "notes/marks", &Value::Null).expect("the marks");
    let seen: Vec<&str> = marks.values().map(|row| row["kind"].as_str().expect("a kind")).collect();
    assert_eq!(seen, ["server"], "server code sees the kind server");
    assert!(server.rows_of(&code, "notes/proved", &Value::Null).expect("a read").is_empty(), "server code has no second factor");
    let person = alice_with_mfa();
    let marks = server.rows_of(&person, "notes/marks", &Value::Null).expect("the marks");
    let seen: Vec<&str> = marks.values().map(|row| row["kind"].as_str().expect("a kind")).collect();
    assert_eq!(seen, ["user"], "the positive control: a user session sees its own kind");
    assert_eq!(server.rows_of(&person, "notes/proved", &Value::Null).expect("a read").len(), 4, "the positive control: mfa");
}

/// A `TestAuthenticator` identity of kind `impersonation` gives the rules the kind `impersonation` and `mfa` false, also
/// when the token says that the session proved a second factor (spec 22a: false for impersonation).
#[tokio::test]
async fn impersonation_rule_values() {
    let server = serve().await;
    let (mut client, ready) = connect(&server, SessionKind::Impersonation, true, "i1").await;
    assert_eq!(ready["auth"]["kind"], "impersonation", "{ready}");
    assert_eq!(ready["auth"]["mfa"], false, "ready shows the value of the rules (the ruling after Task 30): {ready}");
    assert_eq!(kinds(&mut client, "m", "marks").await, ["impersonation"]);
    assert!(kinds(&mut client, "p", "proved").await.is_empty(), "impersonation has session.mfa false");
    assert!(rows(&mut client, "d", "docs").await.is_empty(), "impersonation has session.mfa false");
    let (mut person, _) = connect(&server, SessionKind::User, true, "s1").await;
    assert_eq!(kinds(&mut person, "p", "proved").await.len(), 4, "the positive control: a user session with mfa");
}

/// The package-sessions plan, Task 2: one readable row for each of the rules on `session.package`, `session.reason` and
/// `session.kind = 'package'`. `demo` passes a package session of `demo`, `bare` a session with no package, `helped` a
/// package session with the reason `support`, and `packaged` any package session.
const PACKAGE_SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "demo": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "_session": { "package": { "_eq": "demo" } } }, "create": {}, "update": null, "delete": null }
        },
        "bare": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "_session": { "package": { "_is_null": true } } }, "create": {}, "update": null, "delete": null }
        },
        "helped": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "_session": { "reason": { "_eq": "support" } } }, "create": {}, "update": null, "delete": null }
        },
        "packaged": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": { "_session": { "kind": { "_eq": "package" } } }, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

/// A server with one row in each collection of `PACKAGE_SCHEMA`, written as server code.
async fn serve_packages() -> TestServer {
    let server = start(PACKAGE_SCHEMA).await;
    let writes: Vec<Value> = ["demo", "bare", "helped", "packaged"]
        .iter()
        .map(|name| json!({"op": "insert", "collection": format!("notes/{name}"), "row": {"id": test_id(name), "title": name}}))
        .collect();
    server.write_as(&User::server(UserId::from(alice()), "member".into()), json!(writes)).expect("the seed rows");
    server
}

/// A connection of alice in a package session that `package` started with `reason`.
async fn connect_package(server: &TestServer, package: &str, reason: &str, session: &str) -> (Client, Value) {
    Client::connect_with_token(server.port, &TestAuthenticator::package_token(&alice(), package, reason, session)).await
}

/// A read rule `eq(session.package, 'demo')` passes a package session of `demo` and refuses one of `other` and a `user`
/// session (null is not equal). `isNull(session.package)` passes the `user` session and refuses the package session.
/// `eq(session.reason, 'support')` passes only the package session with that reason.
#[tokio::test]
async fn a_rule_reads_the_package_of_the_session() {
    let server = serve_packages().await;
    let (mut demo, ready) = connect_package(&server, "demo", "support", "g1").await;
    assert_eq!(ready["auth"]["kind"], "package", "{ready}");
    assert_eq!(rows(&mut demo, "d", "demo").await.len(), 1, "the package session of demo reads the row");
    assert!(rows(&mut demo, "b", "bare").await.is_empty(), "a package session has a package");
    assert_eq!(rows(&mut demo, "h", "helped").await.len(), 1, "the reason support passes");
    let (mut other, _) = connect_package(&server, "other", "member", "g2").await;
    assert!(rows(&mut other, "d", "demo").await.is_empty(), "the package session of other does not read the row");
    assert!(rows(&mut other, "h", "helped").await.is_empty(), "the reason member does not pass");
    let (mut person, _) = connect(&server, SessionKind::User, false, "s1").await;
    assert!(rows(&mut person, "d", "demo").await.is_empty(), "a user session has no package: null is not equal");
    assert!(rows(&mut person, "h", "helped").await.is_empty(), "a user session has no reason: null is not equal");
    assert_eq!(rows(&mut person, "b", "bare").await.len(), 1, "isNull of the package passes a user session");
}

/// `eq(session.kind, 'package')` passes only a package session; a session of each other kind that a token can have
/// gets no row.
#[tokio::test]
async fn session_kind_package_matches() {
    let server = serve_packages().await;
    let (mut package, _) = connect_package(&server, "demo", "support", "g1").await;
    assert_eq!(rows(&mut package, "p", "packaged").await.len(), 1, "the package session passes");
    let others = [SessionKind::User, SessionKind::ApiToken, SessionKind::Impersonation];
    assert!(!others.is_empty());
    for (n, kind) in others.into_iter().enumerate() {
        let (mut client, _) = connect(&server, kind, false, &format!("k{n}")).await;
        assert!(rows(&mut client, "p", "packaged").await.is_empty(), "{kind:?} is not a package session");
    }
}

/// No token gives `ready.auth.kind` `server`: a `TestAuthenticator` token of that kind is refused, and each kind that a
/// token can have reaches the rules as itself (the mark of its kind), never as `server`. (`AuthAuthenticator` builds
/// its kind from `SessionKind`, which has no `server`.)
#[tokio::test]
async fn ready_never_says_server() {
    let server = serve().await;
    let (_, refused) = Client::hello_with_token(server.port, &format!("test:{}:server:0:x1", alice())).await;
    assert_eq!(refused["t"], "error", "{refused}");
    assert_eq!(refused["code"], "invalid_token", "{refused}");
    let all = [SessionKind::User, SessionKind::ApiToken, SessionKind::Impersonation];
    assert!(!all.is_empty());
    for (n, kind) in all.into_iter().enumerate() {
        let (mut client, ready) = connect(&server, kind, false, &format!("k{n}")).await;
        assert_eq!(ready["auth"]["kind"], kind.as_str(), "{ready}");
        assert_ne!(ready["auth"]["kind"], "server", "{ready}");
        assert_eq!(kinds(&mut client, "m", "marks").await, [kind.as_str()], "the rules see the kind of the token");
    }
}
