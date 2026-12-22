//! The change feed of a dependent collection (a read rule with `exists`), over a real WebSocket.
//!
//! The tests run on tokio's current-thread runtime. `TestServer::write_as` blocks that thread until the
//! commit, so several commits made one after the other wait in each connection's channel before any
//! connection task runs: the query of the first commit then reads the state after the last.
use ferrobase_data::User;
use ferrobase_sync::test_support::{Client, HANG_GUARD, Held, PROJECTS_SCHEMA, TestServer, start, start_with_feed_permits, test_id};
use serde_json::{Value, json};

fn user(id: &str, role: &str) -> User {
    ferrobase_data::test_user(id, role)
}

fn alice() -> User {
    user(&test_id("alice"), "member")
}

fn bob() -> User {
    user(&test_id("bob"), "member")
}

fn carol() -> User {
    user(&test_id("carol"), "admin")
}

const NOTES: &str = "notes/notes";
const MEMBERS: &str = "notes/members";

fn project(id: &str) -> Value {
    json!({"op": "insert", "collection": "notes/projects", "row": {"id": id, "name": null}})
}

fn member(id: &str, project: &str, user: &str) -> Value {
    json!({"op": "insert", "collection": MEMBERS, "row": {"id": id, "project": project, "user": user}})
}

fn note(id: &str, project: &str, title: &str) -> Value {
    json!({"op": "insert", "collection": NOTES, "row": {"id": id, "project": project, "title": title, "owner": test_id("carol")}})
}

fn update(id: &str, set: Value) -> Value {
    json!({"op": "update", "collection": NOTES, "id": id, "set": set})
}

fn delete(collection: &str, id: &str) -> Value {
    json!({"op": "delete", "collection": collection, "id": id})
}

/// Commits `ops` as `user`; panics when the write fails.
fn commit(server: &TestServer, user: &User, ops: Value) -> u64 {
    server.write_as(user, ops).unwrap_or_else(|failure| panic!("the write failed: {failure}"))
}

/// A server with the admin `carol`, the projects `p1` and `p2`, carol in both and alice in `p1`, the notes
/// `n1` and `n2` in `p1` and `n3` in `p2`. Bob is in no project.
async fn serve() -> TestServer {
    fill(start(PROJECTS_SCHEMA).await)
}

/// Gives `server` the rows that `serve` describes.
fn fill(server: TestServer) -> TestServer {
    server.add_user_with_role(&test_id("carol"), "admin");
    commit(
        &server,
        &carol(),
        json!([
            project(&test_id("p1")),
            project(&test_id("p2")),
            member(&test_id("c1"), &test_id("p1"), &test_id("carol")),
            member(&test_id("c2"), &test_id("p2"), &test_id("carol")),
            member(&test_id("a1"), &test_id("p1"), &test_id("alice"))
        ]),
    );
    commit(
        &server,
        &carol(),
        json!([
            note(&test_id("n1"), &test_id("p1"), "one"),
            note(&test_id("n2"), &test_id("p1"), "two"),
            note(&test_id("n3"), &test_id("p2"), "three")
        ]),
    );
    server
}

/// Subscribes and reads frames into `held` until the answer to the `sub` (a snapshot or an error), which it returns.
async fn subscribe(client: &mut Client, held: &mut Held, id: &str, collection: &str, filter: &Value) -> Value {
    client.send(json!({"t": "sub", "id": id, "collection": collection, "where": filter})).await;
    answer(client, held, id).await
}

/// Reads frames into `held` until the answer to the `sub` with this id, which it returns.
async fn answer(client: &mut Client, held: &mut Held, id: &str) -> Value {
    loop {
        let message = client.next().await;
        held.apply(&message);
        if (message["t"] == "snapshot" && message["sub"] == id) || (message["t"] == "error" && message["id"] == id) {
            return message;
        }
    }
}

/// Waits until `done` is true. The hub has no event for its counts, so this gives the runtime its turn
/// between two reads; `HANG_GUARD` bounds a hang.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(HANG_GUARD, async {
        while !done() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// The `change` frames among `frames`, as (sub, event, id), sorted. Each must carry `seq`.
fn events(frames: &[Value], seq: u64) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = frames
        .iter()
        .filter(|frame| frame["t"] == "change")
        .map(|frame| {
            assert_eq!(frame["seq"], seq, "{frame}");
            let id = if frame["event"] == "delete" { &frame["id"] } else { &frame["row"]["id"] };
            (frame["sub"].as_str().unwrap().into(), frame["event"].as_str().unwrap().into(), id.as_str().unwrap().into())
        })
        .collect();
    out.sort();
    out
}

fn event(sub: &str, event: &str, id: &str) -> (String, String, String) {
    (sub.into(), event.into(), id.into())
}

/// The rows that `held` has for `sub` equal a new snapshot, compared as full rows.
fn assert_holds(server: &TestServer, held: &Held, sub: &str, user: &User, collection: &str, filter: &Value) {
    let expected = server.rows_of(user, collection, filter).unwrap();
    assert_eq!(held.subs.get(sub), Some(&expected), "the rows of {sub} for {}", user.id);
}

fn ids(rows: &Value) -> Vec<&str> {
    rows.as_array().unwrap().iter().map(|row| row["id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_new_member_gets_the_notes_of_the_project_as_inserts_and_a_removed_member_gets_deletes() {
    let server = serve().await;
    let mut bob_client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    let snapshot = subscribe(&mut bob_client, &mut held, "s", NOTES, &Value::Null).await;
    assert_eq!(snapshot["rows"], json!([]), "{snapshot}");

    let joined = commit(&server, &carol(), json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))]));
    let frames = bob_client.apply_until_commit(&mut held, joined).await;
    assert_eq!(events(&frames, joined), [event("s", "insert", &test_id("n1")), event("s", "insert", &test_id("n2"))]);
    assert_holds(&server, &held, "s", &bob(), NOTES, &Value::Null);

    let left = commit(&server, &carol(), json!([delete(MEMBERS, &test_id("b1"))]));
    let frames = bob_client.apply_until_commit(&mut held, left).await;
    assert_eq!(events(&frames, left), [event("s", "delete", &test_id("n1")), event("s", "delete", &test_id("n2"))]);
    assert!(frames.iter().filter(|frame| frame["t"] == "change").all(|frame| frame.get("row").is_none()), "a delete has no row");
    assert_eq!(held.subs["s"].len(), 0);
}

#[tokio::test]
async fn a_note_insert_update_and_delete_by_a_member_reach_the_members_and_no_one_else() {
    let server = serve().await;
    let mut clients = Vec::new();
    for name in ["alice", "bob", "carol"] {
        let mut client = Client::connect(server.port, &test_id(name)).await;
        let mut held = Held::default();
        subscribe(&mut client, &mut held, name, NOTES, &Value::Null).await;
        clients.push((client, held));
    }
    let writes = [
        (json!([note(&test_id("n4"), &test_id("p1"), "four")]), "insert"),
        (json!([update(&test_id("n4"), json!({"title": "FOUR"}))]), "update"),
        (json!([delete(NOTES, &test_id("n4"))]), "delete"),
    ];
    for (n, (ops, kind)) in writes.into_iter().enumerate() {
        // Alice writes through her own connection: the writeResult comes first, then the frames.
        let (alice_client, _) = &mut clients[0];
        alice_client.send(json!({"t": "write", "id": format!("w{n}"), "key": ferrobase_sync::test_support::fresh_key(), "ops": ops})).await;
        let result = alice_client.next().await;
        assert_eq!((result["t"].as_str(), result["ok"].as_bool()), (Some("writeResult"), Some(true)), "{result}");
        let seq = result["seq"].as_u64().unwrap();
        for (name, (client, held)) in ["alice", "bob", "carol"].into_iter().zip(&mut clients) {
            let frames = client.apply_until_commit(held, seq).await;
            let expected = if name == "bob" { vec![] } else { vec![event(name, kind, &test_id("n4"))] };
            assert_eq!(events(&frames, seq), expected, "{name}");
            let who = match name {
                "alice" => alice(),
                "bob" => bob(),
                _ => carol(),
            };
            assert_holds(&server, held, name, &who, NOTES, &Value::Null);
        }
    }
}

#[tokio::test]
async fn a_note_moved_to_another_project_leaves_one_group_and_enters_the_other() {
    let server = serve().await;
    commit(&server, &carol(), json!([member(&test_id("b2"), &test_id("p2"), &test_id("bob"))]));
    let mut subscribers = Vec::new();
    for name in ["alice", "bob", "carol"] {
        let mut client = Client::connect(server.port, &test_id(name)).await;
        let mut held = Held::default();
        subscribe(&mut client, &mut held, name, NOTES, &Value::Null).await;
        subscribers.push((name, client, held));
    }
    let moved = commit(&server, &carol(), json!([update(&test_id("n1"), json!({"project": test_id("p2")}))]));
    let expected = [("alice", "delete"), ("bob", "insert"), ("carol", "update")];
    for ((name, client, held), (expected_name, kind)) in subscribers.iter_mut().zip(expected) {
        assert_eq!(*name, expected_name);
        let frames = client.apply_until_commit(held, moved).await;
        assert_eq!(events(&frames, moved), [event(name, kind, &test_id("n1"))], "{name}");
    }
    assert_eq!(subscribers[1].2.subs["bob"][&test_id("n1")]["project"], test_id("p2"));
}

#[tokio::test]
async fn a_commit_that_changes_a_member_and_notes_gives_each_subscriber_the_new_rows() {
    let server = serve().await;
    let mut bob_client = Client::connect(server.port, &test_id("bob")).await;
    let mut bob_held = Held::default();
    subscribe(&mut bob_client, &mut bob_held, "b", NOTES, &Value::Null).await;
    let mut carol_client = Client::connect(server.port, &test_id("carol")).await;
    let mut carol_held = Held::default();
    subscribe(&mut carol_client, &mut carol_held, "c", NOTES, &Value::Null).await;

    let seq = commit(
        &server,
        &carol(),
        json!([
            member(&test_id("b1"), &test_id("p1"), &test_id("bob")),
            update(&test_id("n2"), json!({"title": "changed"})),
            note(&test_id("n4"), &test_id("p2"), "four")
        ]),
    );
    let frames = bob_client.apply_until_commit(&mut bob_held, seq).await;
    assert_eq!(events(&frames, seq), [event("b", "insert", &test_id("n1")), event("b", "insert", &test_id("n2"))]);
    assert_eq!(bob_held.subs["b"][&test_id("n2")]["title"], "changed");
    assert_holds(&server, &bob_held, "b", &bob(), NOTES, &Value::Null);
    let frames = carol_client.apply_until_commit(&mut carol_held, seq).await;
    assert_eq!(events(&frames, seq), [event("c", "insert", &test_id("n4")), event("c", "update", &test_id("n2"))]);
    assert_holds(&server, &carol_held, "c", &carol(), NOTES, &Value::Null);
}

#[tokio::test]
async fn one_connection_with_a_dependent_and_a_plain_subscription_gets_both_before_the_commit() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    assert_eq!(ids(&subscribe(&mut client, &mut held, "notes", NOTES, &Value::Null).await["rows"]), [test_id("n1"), test_id("n2")]);
    assert_eq!(ids(&subscribe(&mut client, &mut held, "members", MEMBERS, &Value::Null).await["rows"]), [test_id("a1")]);

    let seq = commit(
        &server,
        &carol(),
        json!([member(&test_id("a2"), &test_id("p2"), &test_id("alice")), update(&test_id("n1"), json!({"title": "new"}))]),
    );
    let frames = client.apply_until_commit(&mut held, seq).await;
    assert_eq!(
        events(&frames, seq),
        [event("members", "insert", &test_id("a2")), event("notes", "insert", &test_id("n3")), event("notes", "update", &test_id("n1"))]
    );
    assert_eq!(frames.last().unwrap(), &json!({"t": "commit", "seq": seq}));
    assert_holds(&server, &held, "notes", &alice(), NOTES, &Value::Null);
    assert_holds(&server, &held, "members", &alice(), MEMBERS, &Value::Null);
}

#[tokio::test]
async fn a_filter_limits_a_dependent_subscription_on_a_member_change_and_on_a_note_change() {
    let server = serve().await;
    let filter = json!({"title": {"_eq": "x"}});
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "x", NOTES, &filter).await;
    let added = commit(&server, &carol(), json!([note(&test_id("n4"), &test_id("p1"), "x")]));
    assert_eq!(events(&client.apply_until_commit(&mut held, added).await, added), [], "bob is not a member yet");
    let joined = commit(&server, &carol(), json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))]));
    let frames = client.apply_until_commit(&mut held, joined).await;
    assert_eq!(events(&frames, joined), [event("x", "insert", &test_id("n4"))]);

    let enters = commit(&server, &carol(), json!([update(&test_id("n1"), json!({"title": "x"}))]));
    let frames = client.apply_until_commit(&mut held, enters).await;
    assert_eq!(events(&frames, enters), [event("x", "insert", &test_id("n1"))]);
    let leaves = commit(&server, &carol(), json!([update(&test_id("n4"), json!({"title": "y"}))]));
    let frames = client.apply_until_commit(&mut held, leaves).await;
    assert_eq!(events(&frames, leaves), [event("x", "delete", &test_id("n4"))]);
    assert_holds(&server, &held, "x", &bob(), NOTES, &filter);
}

/// Review focus 3: the `sub` frame and two commits reach the connection before its task runs; which
/// of them the task takes first varies, so the round repeats with both orders of the commits.
#[tokio::test]
async fn a_sub_sent_while_commits_are_in_flight_ends_with_the_rows_of_a_new_snapshot() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    let mut last = 0;
    for round in 0..20 {
        let sub = format!("s{round}");
        client.send(json!({"t": "sub", "id": sub, "collection": NOTES, "where": null})).await;
        let note_change = json!([note(&test_id(&format!("r{round}")), &test_id("p1"), "r")]);
        let member_change = if round % 2 == 0 {
            json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))])
        } else {
            json!([delete(MEMBERS, &test_id("b1"))])
        };
        if round % 4 < 2 {
            commit(&server, &carol(), note_change);
            last = commit(&server, &carol(), member_change);
        } else {
            commit(&server, &carol(), member_change);
            last = commit(&server, &carol(), note_change);
        }
        client.apply_until_commit(&mut held, last).await;
        if !held.subs.contains_key(&sub) {
            // The task took the `sub` after the commits.
            answer(&mut client, &mut held, &sub).await;
        }
        assert_holds(&server, &held, &sub, &bob(), NOTES, &Value::Null);
        // Frames of commits that the connection has queued still reach it, and `held` applies them.
        client.send(json!({"t": "unsub", "id": sub})).await;
    }
    assert!(last > 0);
    assert_eq!((held.unknown_updates, held.unknown_deletes), (0, 0));
}

#[tokio::test]
async fn a_sub_sent_while_fifty_commits_are_queued_ends_with_the_rows_of_a_new_snapshot() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    client.send(json!({"t": "sub", "id": "s", "collection": NOTES, "where": null})).await;
    let mut last = 0;
    for n in 0..50 {
        let ops = match n % 5 {
            0 => json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))]),
            1 => json!([note(&test_id(&format!("q{n}")), &test_id("p1"), "q")]),
            2 => json!([update(&test_id("n1"), json!({"title": format!("t{n}")}))]),
            3 => json!([delete(MEMBERS, &test_id("b1"))]),
            _ => json!([note(&test_id(&format!("q{n}")), &test_id("p2"), "q"), update(&test_id("n2"), json!({"title": format!("t{n}")}))]),
        };
        last = commit(&server, &carol(), ops);
    }
    client.apply_until_commit(&mut held, last).await;
    if !held.subs.contains_key("s") {
        answer(&mut client, &mut held, "s").await;
    }
    assert_holds(&server, &held, "s", &bob(), NOTES, &Value::Null);
    assert_eq!((held.unknown_updates, held.unknown_deletes), (0, 0));
}

/// The id query of commit N runs after commit N+1 and finds the row gone: the delete goes out at N,
/// and N+1 has nothing left to send.
#[tokio::test]
async fn a_row_changed_by_one_commit_and_deleted_by_the_next_is_deleted_once() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "s", NOTES, &Value::Null).await;
    let changed = commit(&server, &carol(), json!([update(&test_id("n1"), json!({"title": "new"}))]));
    let deleted = commit(&server, &carol(), json!([delete(NOTES, &test_id("n1"))]));
    let frames = client.apply_until_commit(&mut held, changed).await;
    assert_eq!(events(&frames, changed), [event("s", "delete", &test_id("n1"))]);
    let frames = client.apply_until_commit(&mut held, deleted).await;
    assert_eq!(events(&frames, deleted), []);
    assert_holds(&server, &held, "s", &alice(), NOTES, &Value::Null);
}

/// The id query of commit N already reads the state after the member delete of N+1: the changed row is
/// hidden there, so N sends its delete, and the full query of N+1 deletes the rest.
#[tokio::test]
async fn a_row_changed_by_one_commit_and_hidden_by_a_member_delete_in_the_next_is_deleted_once() {
    let server = serve().await;
    commit(&server, &carol(), json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))]));
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    assert_eq!(ids(&subscribe(&mut client, &mut held, "s", NOTES, &Value::Null).await["rows"]), [test_id("n1"), test_id("n2")]);
    let changed = commit(&server, &carol(), json!([update(&test_id("n1"), json!({"title": "new"}))]));
    let hidden = commit(&server, &carol(), json!([delete(MEMBERS, &test_id("b1"))]));
    let frames = client.apply_until_commit(&mut held, changed).await;
    assert_eq!(events(&frames, changed), [event("s", "delete", &test_id("n1"))]);
    let frames = client.apply_until_commit(&mut held, hidden).await;
    assert_eq!(events(&frames, hidden), [event("s", "delete", &test_id("n2"))]);
    assert_holds(&server, &held, "s", &bob(), NOTES, &Value::Null);
}

/// The reverse: the row is hidden at N and visible after N+1. The id query of N reads the state after
/// N+1 and sends the row at N, with its newest content; the full query of N+1 finds it unchanged.
#[tokio::test]
async fn a_row_changed_while_hidden_and_shown_by_the_next_commit_is_inserted_once_with_its_new_content() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "s", NOTES, &Value::Null).await;
    let changed = commit(&server, &carol(), json!([update(&test_id("n1"), json!({"title": "new"}))]));
    let shown = commit(&server, &carol(), json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))]));
    let frames = client.apply_until_commit(&mut held, changed).await;
    assert_eq!(events(&frames, changed), [event("s", "insert", &test_id("n1"))]);
    assert_eq!(held.subs["s"][&test_id("n1")]["title"], "new");
    let frames = client.apply_until_commit(&mut held, shown).await;
    assert_eq!(events(&frames, shown), [event("s", "insert", &test_id("n2"))]);
    assert_holds(&server, &held, "s", &bob(), NOTES, &Value::Null);
}

/// A member change at N and a note change at N+1: the full query of N reads the state after N+1, so
/// N+1 is already in the rows and is skipped.
#[tokio::test]
async fn a_member_change_then_a_note_change_sends_the_newest_rows_at_the_member_change() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "s", NOTES, &Value::Null).await;
    let joined = commit(&server, &carol(), json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))]));
    let changed = commit(&server, &carol(), json!([update(&test_id("n1"), json!({"title": "new"}))]));
    let frames = client.apply_until_commit(&mut held, joined).await;
    assert_eq!(events(&frames, joined), [event("s", "insert", &test_id("n1")), event("s", "insert", &test_id("n2"))]);
    assert_eq!(held.subs["s"][&test_id("n1")]["title"], "new");
    let frames = client.apply_until_commit(&mut held, changed).await;
    assert_eq!(events(&frames, changed), []);
    assert_holds(&server, &held, "s", &bob(), NOTES, &Value::Null);
}

/// Review focus 3, many times: a note change and a member change committed back to back, in both
/// orders. No frame goes back in time, no id is inserted twice, and the rows end equal to a new snapshot.
#[tokio::test]
async fn note_and_member_changes_back_to_back_end_with_the_rows_of_a_new_snapshot() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "s", NOTES, &Value::Null).await;
    subscribe(&mut client, &mut held, "m", MEMBERS, &Value::Null).await;
    for round in 0..40 {
        let note_ops = match round % 3 {
            0 => json!([update(&test_id("n1"), json!({"title": format!("t{round}")}))]),
            1 => json!([
                note(&test_id(&format!("r{round}")), &test_id("p1"), "r"),
                update(&test_id("n2"), json!({"project": if round % 2 == 0 { test_id("p1") } else { test_id("p2") }}))
            ]),
            _ => json!([delete(NOTES, &test_id(&format!("r{}", round - 1)))]),
        };
        let member_ops = if round % 2 == 0 {
            json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))])
        } else {
            json!([delete(MEMBERS, &test_id("b1"))])
        };
        let (first, second) = if round % 4 < 2 { (note_ops, member_ops) } else { (member_ops, note_ops) };
        commit(&server, &carol(), first);
        let last = commit(&server, &carol(), second);
        client.apply_until_commit(&mut held, last).await;
        assert_holds(&server, &held, "s", &bob(), NOTES, &Value::Null);
        assert_holds(&server, &held, "m", &bob(), MEMBERS, &Value::Null);
    }
    assert_eq!((held.unknown_updates, held.unknown_deletes), (0, 0));
}

/// Adds `count` notes to the project named `project`, titled `big`, with raw SQL: no commit goes out.
fn add_many_notes(server: &TestServer, project: &str, count: usize) {
    let (name, project) = (project.to_string(), test_id(project));
    server
        .database
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            {
                let mut insert = tx.prepare("INSERT INTO notes_notes (id, project, title, owner) VALUES (?1, ?2, 'big', ?3)").unwrap();
                for n in 0..count {
                    insert.execute([test_id(&format!("b{name}{n:05}")), project.clone(), test_id("carol")]).unwrap();
                }
            }
            tx.commit().unwrap();
        })
        .unwrap();
}

const TOO_MANY: usize = ferrobase_data::MAX_SNAPSHOT_ROWS + 1;

#[tokio::test]
async fn a_sub_with_more_rows_than_the_limit_gets_too_many_rows_and_is_not_created() {
    let server = serve().await;
    add_many_notes(&server, "p1", TOO_MANY);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    let refused = subscribe(&mut client, &mut held, "all", NOTES, &Value::Null).await;
    assert_eq!(
        (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str(), refused["limit"].as_str()),
        (Some("error"), Some("too_many_rows"), Some("all"), Some("answer"))
    );
    let filter = json!({"title": {"_eq": "one"}});
    assert_eq!(ids(&subscribe(&mut client, &mut held, "one", NOTES, &filter).await["rows"]), [test_id("n1")]);
    // The refused subscription does not exist: a change of a note it would see sends nothing for it.
    let seq = commit(&server, &carol(), json!([update(&test_id("n2"), json!({"title": "one"}))]));
    let frames = client.apply_until_commit(&mut held, seq).await;
    assert_eq!(events(&frames, seq), [event("one", "insert", &test_id("n2"))]);
}

#[tokio::test]
async fn a_member_change_that_brings_a_subscription_over_the_limit_ends_it_with_too_many_rows() {
    let server = serve().await;
    add_many_notes(&server, "p1", TOO_MANY);
    commit(&server, &carol(), json!([member(&test_id("b2"), &test_id("p2"), &test_id("bob")), note(&test_id("x1"), &test_id("p1"), "x")]));
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    assert_eq!(ids(&subscribe(&mut client, &mut held, "all", NOTES, &Value::Null).await["rows"]), [test_id("n3")]);
    let filter = json!({"title": {"_eq": "x"}});
    subscribe(&mut client, &mut held, "x", NOTES, &filter).await;
    subscribe(&mut client, &mut held, "m", MEMBERS, &Value::Null).await;

    let joined = commit(&server, &carol(), json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))]));
    let frames = client.apply_until_commit(&mut held, joined).await;
    let error = frames.iter().find(|frame| frame["t"] == "error").unwrap_or_else(|| panic!("no error in {frames:?}"));
    assert_eq!(
        (error["code"].as_str(), error["id"].as_str(), error["limit"].as_str()),
        (Some("too_many_rows"), Some("all"), Some("subscription")),
        "{error}"
    );
    assert_eq!(events(&frames, joined), [event("m", "insert", &test_id("b1")), event("x", "insert", &test_id("x1"))]);
    assert_eq!(held.ended.get("all").map(String::as_str), Some("too_many_rows"));

    // The ended subscription gets no more frames; the others still work.
    let seq = commit(&server, &carol(), json!([update(&test_id("n3"), json!({"title": "x"}))]));
    let frames = client.apply_until_commit(&mut held, seq).await;
    assert_eq!(events(&frames, seq), [event("x", "insert", &test_id("n3"))]);
    assert_holds(&server, &held, "x", &bob(), NOTES, &filter);
    assert_holds(&server, &held, "m", &bob(), MEMBERS, &Value::Null);
}

/// An id query has no row limit: a subscription at the limit that gains one row by a note insert ends
/// with `too_many_rows`, and the row that would pass the limit is not sent.
#[tokio::test]
async fn a_note_insert_that_brings_a_subscription_over_the_limit_ends_it_with_too_many_rows() {
    let server = serve().await;
    add_many_notes(&server, "p2", ferrobase_data::MAX_SNAPSHOT_ROWS - 3);
    let mut client = Client::connect(server.port, &test_id("carol")).await;
    let mut held = Held::default();
    let snapshot = subscribe(&mut client, &mut held, "all", NOTES, &Value::Null).await;
    assert_eq!(snapshot["rows"].as_array().unwrap().len(), ferrobase_data::MAX_SNAPSHOT_ROWS);
    subscribe(&mut client, &mut held, "x", NOTES, &json!({"title": {"_eq": "x"}})).await;

    let seq = commit(&server, &carol(), json!([note(&test_id("n4"), &test_id("p1"), "x")]));
    let frames = client.apply_until_commit(&mut held, seq).await;
    let error = frames.iter().find(|frame| frame["t"] == "error").unwrap_or_else(|| panic!("no error in {frames:?}"));
    assert_eq!(
        (error["code"].as_str(), error["id"].as_str(), error["limit"].as_str()),
        (Some("too_many_rows"), Some("all"), Some("subscription")),
        "{error}"
    );
    assert_eq!(events(&frames, seq), [event("x", "insert", &test_id("n4"))]);
}

/// A storage failure of a change-feed query closes the connection, with no frame of that commit: the
/// client reconnects and takes new snapshots, so a passing failure heals. The table that the rule reads
/// is renamed away, and a commit is given to the hub by hand, as the writer thread does.
#[tokio::test]
async fn a_storage_failure_of_a_feed_query_closes_the_connection() {
    use ferrobase_data::{Change, CollectionName, Commit, OldRow, Value as Data};
    use std::{collections::BTreeMap, sync::Arc};

    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "s", NOTES, &Value::Null).await;
    subscribe(&mut client, &mut held, "m", MEMBERS, &Value::Null).await;
    server.database.with_writer(|conn| conn.execute_batch("ALTER TABLE notes_members RENAME TO notes_gone")).unwrap().unwrap();
    let row = BTreeMap::from([("id".to_string(), Data::Text("x".into())), ("_version".to_string(), Data::Int(1))]);
    let seq = server.database.seq().unwrap() + 1;
    let on_commit = server.hub.on_commit();
    let change = Change { collection: CollectionName::parse(MEMBERS).unwrap(), old: OldRow::Absent, new: Some(row), by_record: true };
    let origin = ferrobase_data::Origin { request_id: String::new(), caller: None, depth: 0, chain: Vec::new(), mark: None };
    on_commit(Arc::new(Commit { seq, changes: vec![change], origin, generation: None }));
    assert_eq!(client.read_until_closed().await, 0, "no frame of the commit, no error frame");
    assert_eq!(server.hub.connection_count(), 0);
}

/// A visible row whose stored value does not convert makes the feed's query fail with `storage`: the
/// connection closes. The client's new connection then gets `storage` at `sub`, for as long as the row
/// stays broken (the in-memory path of a pure collection sends a delete for such a row instead).
#[tokio::test]
async fn a_visible_row_that_does_not_convert_closes_the_connection_and_the_next_sub_gets_storage() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "s", NOTES, &Value::Null).await;
    // Text that is not UTF-8, written outside capture.
    server
        .database
        .with_writer(|conn| conn.execute("UPDATE notes_notes SET title = CAST(x'ff' AS TEXT) WHERE id = ?1", [test_id("n1")]))
        .unwrap()
        .unwrap();
    // Fix A: the raw change raised the number; its commit has no change, so the client gets only its marker.
    assert_eq!(client.next().await, json!({"t": "commit", "seq": server.database.seq().unwrap()}));
    // A change of membership makes a full query, which reads n1.
    commit(&server, &carol(), json!([member(&test_id("a2"), &test_id("p2"), &test_id("alice"))]));
    assert_eq!(client.read_until_closed().await, 0);

    let mut again = Client::connect(server.port, &test_id("alice")).await;
    let refused = subscribe(&mut again, &mut Held::default(), "s", NOTES, &Value::Null).await;
    assert_eq!(
        (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str()),
        (Some("error"), Some("storage"), Some("s")),
        "{refused}"
    );
}

const THREADS: &str = "notes/threads";

fn post(id: &str, thread: &str, user: &str) -> Value {
    json!({"op": "insert", "collection": THREADS, "row": {"id": id, "thread": thread, "user": user}})
}

/// A read rule with `exists` on its own collection: a change of one row changes whether OTHER rows of
/// the same collection are visible. The collection is its own dependency, so the commit makes a full query.
#[tokio::test]
async fn a_rule_with_exists_on_its_own_collection_shows_and_hides_the_other_rows_of_the_thread() {
    let server = serve().await;
    commit(
        &server,
        &carol(),
        json!([
            post(&test_id("t1"), "x", &test_id("carol")),
            post(&test_id("t2"), "x", &test_id("carol")),
            post(&test_id("t3"), "y", &test_id("carol"))
        ]),
    );
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    let snapshot = subscribe(&mut client, &mut held, "s", THREADS, &Value::Null).await;
    assert_eq!(snapshot["rows"], json!([]));

    let seq = commit(&server, &alice(), json!([post(&test_id("a1"), "x", &test_id("alice"))]));
    let frames = client.apply_until_commit(&mut held, seq).await;
    assert_eq!(
        events(&frames, seq),
        [event("s", "insert", &test_id("a1")), event("s", "insert", &test_id("t1")), event("s", "insert", &test_id("t2"))]
    );
    assert_holds(&server, &held, "s", &alice(), THREADS, &Value::Null);

    let seq =
        commit(&server, &carol(), json!([post(&test_id("t4"), "x", &test_id("carol")), post(&test_id("t5"), "y", &test_id("carol"))]));
    let frames = client.apply_until_commit(&mut held, seq).await;
    assert_eq!(events(&frames, seq), [event("s", "insert", &test_id("t4"))]);

    let seq = commit(&server, &alice(), json!([delete(THREADS, &test_id("a1"))]));
    let frames = client.apply_until_commit(&mut held, seq).await;
    assert_eq!(
        events(&frames, seq),
        [
            event("s", "delete", &test_id("a1")),
            event("s", "delete", &test_id("t1")),
            event("s", "delete", &test_id("t2")),
            event("s", "delete", &test_id("t4"))
        ]
    );
    assert_holds(&server, &held, "s", &alice(), THREADS, &Value::Null);
}

/// The delete of a project cascades to its members (a dependency) and to its notes (the collection) in
/// one commit, and sets the `origin` of a note of another project to null: each subscriber gets the
/// deletes of exactly the notes that it could read, and the update of the set-null note where it can read it.
#[tokio::test]
async fn a_project_delete_cascades_to_members_and_notes_and_sets_origin_to_null_in_one_commit() {
    let server = serve().await;
    commit(&server, &carol(), json!([member(&test_id("b1"), &test_id("p2"), &test_id("bob"))]));
    let origin = json!({"op": "insert", "collection": NOTES, "row": {"id": test_id("n4"), "project": test_id("p2"), "title": "four", "owner": test_id("carol"), "origin": test_id("p1")}});
    commit(&server, &carol(), json!([origin]));
    let mut alice_client = Client::connect(server.port, &test_id("alice")).await;
    let mut bob_client = Client::connect(server.port, &test_id("bob")).await;
    let (mut alice_held, mut bob_held) = (Held::default(), Held::default());
    subscribe(&mut alice_client, &mut alice_held, "a", NOTES, &Value::Null).await;
    subscribe(&mut bob_client, &mut bob_held, "b", NOTES, &Value::Null).await;

    let seq = commit(&server, &carol(), json!([delete("notes/projects", &test_id("p1"))]));
    let frames = alice_client.apply_until_commit(&mut alice_held, seq).await;
    assert_eq!(events(&frames, seq), [event("a", "delete", &test_id("n1")), event("a", "delete", &test_id("n2"))], "alice reads p1 only");
    let frames = bob_client.apply_until_commit(&mut bob_held, seq).await;
    assert_eq!(events(&frames, seq), [event("b", "update", &test_id("n4"))], "bob reads p2 only");
    let update = frames.iter().find(|frame| frame["t"] == "change").unwrap();
    assert_eq!(update["row"]["origin"], Value::Null, "{update}");
    assert_holds(&server, &alice_held, "a", &alice(), NOTES, &Value::Null);
    assert_holds(&server, &bob_held, "b", &bob(), NOTES, &Value::Null);
}

/// Commits that wait behind a full query whose read was ahead of them are skipped (`synced_seq`).
#[tokio::test]
async fn commits_after_a_full_query_that_read_their_state_are_skipped() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("bob")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "s", NOTES, &Value::Null).await;
    let before = server.hub.feed_counts();
    // Written back to back: the connection task runs only after the last, so the full query of the
    // first reads the state after the last.
    let first = commit(&server, &carol(), json!([member(&test_id("b1"), &test_id("p1"), &test_id("bob"))]));
    commit(&server, &carol(), json!([note(&test_id("n5"), &test_id("p1"), "five")]));
    let last = commit(&server, &carol(), json!([update(&test_id("n1"), json!({"title": "new"}))]));
    let frames = client.apply_until_commit(&mut held, last).await;
    assert_eq!(
        events(&frames, first),
        [event("s", "insert", &test_id("n1")), event("s", "insert", &test_id("n2")), event("s", "insert", &test_id("n5"))]
    );
    let after = server.hub.feed_counts();
    assert!(after.skipped_commits >= before.skipped_commits + 2, "{before:?} {after:?}");
    assert!(after.ahead_reads > before.ahead_reads, "{before:?} {after:?}");
    assert_holds(&server, &held, "s", &bob(), NOTES, &Value::Null);
}

/// The hold of the feed permits takes every permit, also one that is in use: a second hold waits for the first. Taking
/// only the free permits made a hold that holds nothing while a feed query ran (`keys_property.rs`, the mode with no free
/// feed permit: a change with `expanded` came while the test held the permits). The same for the aggregate permits.
#[tokio::test]
async fn a_hold_of_the_permits_takes_each_permit_also_one_in_use() {
    let server = serve().await;
    let first = server.hub.hold_feed_permits().await;
    let mut second = Box::pin(server.hub.hold_feed_permits());
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(second.as_mut().poll(&mut context).is_pending(), "a second hold of the feed permits took none");
    drop(first);
    drop(tokio::time::timeout(HANG_GUARD, second).await.expect("the second hold of the feed permits after the first"));
    let first = server.hub.hold_aggregate_permits().await;
    let mut second = Box::pin(server.hub.hold_aggregate_permits());
    assert!(second.as_mut().poll(&mut context).is_pending(), "a second hold of the aggregate permits took none");
    drop(first);
    drop(tokio::time::timeout(HANG_GUARD, second).await.expect("the second hold of the aggregate permits after the first"));
}

/// A commit whose feed query waits for a permit does not stop its connection from reading (spec section 15,
/// rule 1): a `ping` gets its `pong` while the commit waits, the frames of the client wait behind the commit,
/// and the commit's frames come once a permit is free.
#[tokio::test]
async fn a_commit_whose_feed_query_waits_for_a_permit_does_not_stop_the_connection_from_reading() {
    let server = serve().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    subscribe(&mut client, &mut held, "a", NOTES, &Value::Null).await;
    subscribe(&mut client, &mut held, "c", NOTES, &Value::Null).await;
    let permits = server.hub.hold_feed_permits().await;
    let first = commit(&server, &alice(), json!([note(&test_id("n4"), &test_id("p1"), "four")]));
    until("the commit waits for a permit", || server.hub.feed_counts().waiting == 1).await;
    client.expect_nothing_before_pong().await;
    // A second commit, then an unsub and a sub, all wait behind the first commit; a ping does not.
    let second = commit(&server, &alice(), json!([update(&test_id("n4"), json!({"title": "four again"}))]));
    // A commit in the connection's channel and a frame have no promised order (spec section 9.4): the second
    // commit is in the connection's queue before the frames come, so it goes before them.
    until("the second commit is queued", || server.hub.sub_queries().queued_commits == 1).await;
    client.send(json!({"t": "unsub", "id": "c"})).await;
    client.send(json!({"t": "sub", "id": "b", "collection": NOTES, "where": null})).await;
    client.expect_nothing_before_pong().await;
    assert_eq!(server.hub.feed_counts().waiting, 1, "the commit still waits");
    drop(permits);
    // The commits come in order, each handled for both subscriptions: the unsub is handled after them. The
    // query of the first commit runs after the second, so it reads the row as the second left it, and the
    // second commit then has no change to send.
    let frames = client.apply_until_commit(&mut held, second).await;
    let split = frames.iter().position(|frame| *frame == json!({"t": "commit", "seq": first})).expect("the first commit comes first");
    let (one, two) = frames.split_at(split + 1);
    assert_eq!(events(one, first), [event("a", "insert", &test_id("n4")), event("c", "insert", &test_id("n4"))], "{frames:?}");
    assert_eq!(two, [json!({"t": "commit", "seq": second})], "{frames:?}");
    // The queued sub's snapshot is at or above the waiting commits, and holds their row.
    let answer = answer(&mut client, &mut held, "b").await;
    assert_eq!(answer["t"], "snapshot", "{answer}");
    assert!(answer["seq"].as_u64().unwrap() >= second, "{answer}");
    let row = server.rows_of(&alice(), NOTES, &json!({"id": {"_eq": test_id("n4")}})).unwrap().remove(&test_id("n4")).unwrap();
    assert!(answer["rows"].as_array().unwrap().contains(&row), "{answer}");
    assert_eq!(server.hub.feed_counts().waiting, 0);
    // After the unsub, a commit gives c no frame.
    let third = commit(&server, &alice(), json!([update(&test_id("n4"), json!({"title": "four once more"}))]));
    let frames = client.apply_until_commit(&mut held, third).await;
    assert_eq!(events(&frames, third), [event("a", "update", &test_id("n4")), event("b", "update", &test_id("n4"))], "{frames:?}");
    assert_holds(&server, &held, "a", &alice(), NOTES, &Value::Null);
    assert_holds(&server, &held, "b", &alice(), NOTES, &Value::Null);
}

/// While every permit of the change-feed queries is taken, a feed query waits; a write on another
/// connection, a `hello` and the snapshot of a `sub` do not.
#[tokio::test]
async fn writes_hellos_and_snapshots_go_on_while_the_feed_queries_wait_for_a_permit() {
    let server = fill(start_with_feed_permits(PROJECTS_SCHEMA, 2).await);
    let mut alice_client = Client::connect(server.port, &test_id("alice")).await;
    let mut held = Held::default();
    subscribe(&mut alice_client, &mut held, "a", NOTES, &Value::Null).await;
    let mut carol_client = Client::connect(server.port, &test_id("carol")).await;

    let permits = server.hub.hold_feed_permits().await;
    let written = carol_client.write("w1", json!([note(&test_id("n4"), &test_id("p1"), "four")])).await;
    assert_eq!(written["ok"], true, "{written}");
    let seq = written["seq"].as_u64().unwrap();
    assert_eq!(carol_client.next().await, json!({"t": "commit", "seq": seq}));
    let again = carol_client.write("w2", json!([update(&test_id("n4"), json!({"title": "four again"}))])).await;
    assert_eq!(again["ok"], true, "{again}");
    let mut bob_client = Client::connect(server.port, &test_id("bob")).await;
    let mut bob_held = Held::default();
    let snapshot = subscribe(&mut bob_client, &mut bob_held, "b", NOTES, &Value::Null).await;
    assert_eq!(snapshot["t"], "snapshot", "{snapshot}");
    // alice's feed query for the first write waits for a permit: no frame reaches her.
    until("alice's commit waits for a permit", || server.hub.feed_counts().waiting == 1).await;
    alice_client.expect_nothing_before_pong().await;

    drop(permits);
    let last = again["seq"].as_u64().unwrap();
    let frames = alice_client.apply_until_commit(&mut held, last).await;
    let first: Vec<Value> = frames.iter().filter(|frame| frame["t"] == "change" && frame["seq"] == seq).cloned().collect();
    assert_eq!(events(&first, seq), [event("a", "insert", &test_id("n4"))], "{frames:?}");
    assert_holds(&server, &held, "a", &alice(), NOTES, &Value::Null);
}
