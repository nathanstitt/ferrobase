//! The history of each message (the audit log, design `docs/specs/2026-12-22-audit-core-design.md`, sections 3.1, 4.3
//! and 5): the decl registers `states` with the parent `folder`, so each member of a shared mailbox reads who read,
//! flagged, moved, labelled or expunged each message, and a user who is not a member reads none of it, also when that
//! user is a manager.
//!
//! Each test starts a `MailHarness` with the signed-in users alice, bob and dave (all `member`), the shared mailbox
//! `box-team` with alice and bob as its members (dave is not a member), and one delivered message in its inbox. The reads
//! are `sub`s on `audit` over the sync socket of the harness's server.
//!
//! Test rules: no sleep, no poll, no time bound but `HANG_GUARD` (in the sync client), no random input.
use std::collections::BTreeSet;

use bytes::Bytes;
use ferrobase_data::{Expr, Row, Scalar, Value, test_id};
use ferrobase_pkg_mailproto::folders::ensure_special;
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::reconcile::{ReconcileReason, reconcile};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyTarget, QuotaMode, StateTarget, Store, delete_message, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::store::states::set_keywords;
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_pkg_mailproto::{MailInstance, MailSettings};
use ferrobase_sync::test_support::{Client, Held};
use serde_json::json;

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const STATES: &str = "mailproto/states";
const ADDRESSES: &str = "mailproto/addresses";
const DOMAINS: &str = "mailproto/domains";

const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };
const LIMIT: u64 = 26_214_400;
const T0: i64 = 1_800_000_000_000;

const RAW: &[u8] = b"Message-ID: <h1@x>\r\nDate: Tue, 15 Dec 2026 10:00:00 +0000\r\nFrom: Carol <carol@example.test>\r\n\
To: team@example.test\r\nSubject: History\r\n\r\nThe history of one message.\r\n";

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

fn row(fields: &[(&str, Value)]) -> Row {
    fields.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect()
}

fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(Box::new(Expr::Field(name.into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
}

struct Fx {
    h: MailHarness,
    alice: String,
    alice_bearer: String,
    bob: String,
    bob_bearer: String,
    dave_bearer: String,
    message: String,
    state: String,
    inbox: String,
    archive: String,
}

/// The harness of the module text. The delivery is a write of the package with no user (`system`).
async fn fixture() -> Fx {
    let h = MailHarness::start(&[]).await;
    h.clock().set(T0);
    let (alice, alice_bearer) = h.signed_user("member").await;
    let (bob, bob_bearer) = h.signed_user("member").await;
    let (_dave, dave_bearer) = h.signed_user("member").await;
    let team = test_id("box-team");
    let system = h.system();
    system.insert(MAILBOXES, row(&[("id", text(&team)), ("kind", text("shared")), ("name", text("team"))])).expect("the mailbox");
    for (id, user) in [("team-alice", &alice), ("team-bob", &bob)] {
        let member = row(&[("id", text(&test_id(id))), ("mailbox", text(&team)), ("user", text(user)), ("role", text("member"))]);
        system.insert(MEMBERS, member).expect("the member row");
    }
    let settings = MailSettings::from_context(h.cx()).expect("the settings");
    let files = h.cx().files().expect("the files service");
    let ids = ClockIds::new(h.cx().clock());
    let blob = put_raw(&files, None, RawSource::Bytes(Bytes::from_static(RAW)), LIMIT).await.expect("the blob");
    let target = CopyTarget {
        mailbox: team.clone(),
        delivered_to: None,
        state: StateTarget { folder: SpecialFolder::Inbox, seen: false, flagged: false },
    };
    let message = test_id("h1");
    let meta = CopyMeta {
        id: message.clone(),
        direction: Direction::In,
        verdict: Verdict::Accept,
        score: 0.0,
        reasons: Vec::new(),
        auth: None,
        envelope_from: Some("carol@example.test".into()),
        sent_by: None,
        received_at: T0,
        quota: QuotaMode::Grace,
    };
    let store = Store { data: &system, files: &files, settings: &settings, ids: &ids };
    store_copy(store, &blob, &parse_message(RAW, &LIMITS), &target, &meta, &[]).expect("the delivery");
    let states = system.find(STATES, Some(&eq("message", &message)), &[], None).expect("the states");
    let [state] = states.as_slice() else { panic!("one state row: {states:?}") };
    let Some(Value::Text(state)) = state.get("id") else { panic!("a state id: {state:?}") };
    let specials = ensure_special(&system, &ids, &team).expect("the special folders");
    Fx {
        state: state.clone(),
        inbox: specials.inbox,
        archive: specials.archive,
        h,
        alice,
        alice_bearer,
        bob,
        bob_bearer,
        dave_bearer,
        message,
    }
}

impl Fx {
    async fn socket(&self, bearer: &str) -> Client {
        let (client, ready) = self.h.socket(bearer).await;
        assert_eq!(ready["t"], "ready", "{ready}");
        client
    }
}

/// The `where` of the history of the state row `state`.
fn history_of(state: &str) -> serde_json::Value {
    json!({"_and": [{"collection": {"_eq": STATES}}, {"record": {"_eq": state}}]})
}

/// Sends a `sub` on `audit` and reads into `held` up to its `snapshot` (or its `error`), which it gives.
async fn subscribe(client: &mut Client, held: &mut Held, id: &str, filter: &serde_json::Value) -> serde_json::Value {
    subscribe_to(client, held, id, "audit", filter).await
}

/// Sends a `sub` on `collection` and reads into `held` up to its `snapshot` (or its `error`), which it gives.
async fn subscribe_to(client: &mut Client, held: &mut Held, id: &str, collection: &str, filter: &serde_json::Value) -> serde_json::Value {
    client.send(json!({"t": "sub", "id": id, "collection": collection, "where": filter})).await;
    loop {
        let message = client.next().await;
        held.apply(&message);
        if (message["t"] == "snapshot" && message["sub"] == id) || (message["t"] == "error" && message["id"] == id) {
            return message;
        }
    }
}

/// The view of one audit row: (op, actor_kind, actor, changes).
type Seen = (serde_json::Value, serde_json::Value, serde_json::Value, serde_json::Value);

fn seen_of(row: &serde_json::Value) -> Seen {
    (row["op"].clone(), row["actor_kind"].clone(), row["actor"].clone(), row["changes"].clone())
}

/// The rows of a `snapshot`, sorted.
fn snapshot_rows(snapshot: &serde_json::Value) -> Vec<Seen> {
    let rows = snapshot["rows"].as_array().unwrap_or_else(|| panic!("a snapshot: {snapshot}"));
    sorted(rows.iter().map(seen_of).collect())
}

/// The rows that `held` has for `sub`, sorted.
fn held_rows(held: &Held, sub: &str) -> Vec<Seen> {
    sorted(held.subs.get(sub).map_or_else(Vec::new, |rows| rows.values().map(seen_of).collect()))
}

fn sorted(mut rows: Vec<Seen>) -> Vec<Seen> {
    rows.sort_by_key(|seen| format!("{seen:?}"));
    rows
}

/// The view of the `create` row of the delivery: by the package with no user, each recorded field from null.
fn delivered(fx: &Fx) -> Seen {
    let changes = json!({
        "seen": [null, false], "flagged": [null, false], "answered": [null, false], "deleted": [null, false],
        "draft": [null, false], "keywords": [null, ""], "folder": [null, fx.inbox],
    });
    (json!("create"), json!("system"), json!(null), changes)
}

fn update_by(user: &str, changes: serde_json::Value) -> Seen {
    (json!("update"), json!("user"), json!(user), changes)
}

/// A sync update of the state row `state` with `set`: its commit number.
async fn sync_update(client: &mut Client, id: &str, state: &str, set: serde_json::Value) -> u64 {
    let answer = client.write(id, json!([{"op": "update", "collection": STATES, "id": state, "set": set}])).await;
    assert_eq!(answer["ok"], true, "{answer}");
    answer["seq"].as_u64().unwrap_or_else(|| panic!("a commit number: {answer}"))
}

/// Alice marks the message seen through sync: bob, a member, gets one `update` row by alice with `seen` from false to
/// true. A flag (bob, sync), a keyword change (the package, with alice's handle: the IMAP STORE path) and a move (alice,
/// sync) each give one row with only that field. The delivery's row is by `system`. Dave, who is not a member, gets no
/// row, and his `sub` stays empty.
#[tokio::test]
async fn each_change_of_a_shared_message_names_its_user_for_the_members() {
    let fx = fixture().await;
    let mut alice = fx.socket(&fx.alice_bearer).await;
    let mut bob = fx.socket(&fx.bob_bearer).await;
    let mut dave = fx.socket(&fx.dave_bearer).await;
    let (mut bob_held, mut dave_held) = (Held::default(), Held::default());
    let history = history_of(&fx.state);
    assert_eq!(snapshot_rows(&subscribe(&mut bob, &mut bob_held, "b", &history).await), [delivered(&fx)], "the delivery");
    assert_eq!(snapshot_rows(&subscribe(&mut dave, &mut dave_held, "d", &history).await), Vec::new(), "dave is no member");

    let read = sync_update(&mut alice, "w1", &fx.state, json!({"seen": true})).await;
    bob.apply_until_commit(&mut bob_held, read).await;
    let seen = update_by(&fx.alice, json!({"seen": [false, true]}));
    assert_eq!(held_rows(&bob_held, "b"), sorted(vec![delivered(&fx), seen.clone()]), "alice read it");

    set_keywords(&fx.h.as_user(&fx.alice), &fx.state, &["$label1".to_string()], None).expect("alice's keyword");
    sync_update(&mut bob, "w2", &fx.state, json!({"flagged": true})).await;
    let moved = sync_update(&mut alice, "w3", &fx.state, json!({"folder": fx.archive})).await;
    bob.apply_until_commit(&mut bob_held, moved).await;
    dave.apply_until_commit(&mut dave_held, moved).await;
    let expected = sorted(vec![
        delivered(&fx),
        seen,
        update_by(&fx.alice, json!({"keywords": ["", "$label1"]})),
        update_by(&fx.bob, json!({"flagged": [false, true]})),
        update_by(&fx.alice, json!({"folder": [fx.inbox, fx.archive]})),
    ]);
    assert_eq!(held_rows(&bob_held, "b"), expected, "each change by its user");
    assert_eq!(held_rows(&dave_held, "d"), Vec::new(), "dave's sub stays empty");
    let mut fresh = Held::default();
    assert_eq!(snapshot_rows(&subscribe(&mut bob, &mut fresh, "b2", &history).await), expected, "a new snapshot has the same rows");
}

/// Alice expunges the message through the package (`delete_message`, a `system()` handle for the derived rows): the
/// `delete` row names alice, not `system`. The state row is gone, so bob reads the row through the parent (the
/// folder, which the members of its mailbox read); dave does not.
#[tokio::test]
async fn an_expunge_names_the_user_and_the_members_read_it_through_the_folder() {
    let fx = fixture().await;
    delete_message(&fx.h.system(), &fx.message, &fx.alice).expect("alice's expunge");
    assert_eq!(fx.h.system().get(STATES, &fx.state).expect("the read"), None, "the state row is gone");

    let mut bob = fx.socket(&fx.bob_bearer).await;
    let mut held = Held::default();
    let snapshot = subscribe(&mut bob, &mut held, "b", &history_of(&fx.state)).await;
    let rows = snapshot["rows"].as_array().unwrap_or_else(|| panic!("a snapshot: {snapshot}"));
    let deleted: Vec<&serde_json::Value> = rows.iter().filter(|row| row["op"] == "delete").collect();
    let [deleted] = deleted.as_slice() else { panic!("one delete row: {snapshot}") };
    assert_eq!((&deleted["actor_kind"], &deleted["actor"]), (&json!("user"), &json!(fx.alice)), "the user who expunged");
    assert_eq!(deleted["parent"], json!(fx.inbox), "the parent is the folder");
    assert_eq!(deleted["changes"]["seen"], json!([false, null]), "the last value of each field");
    let ops: Vec<serde_json::Value> = snapshot_rows(&snapshot).into_iter().map(|(op, ..)| op).collect();
    assert_eq!(ops, [json!("create"), json!("delete")], "the delivery and the expunge: {snapshot}");

    let mut dave = fx.socket(&fx.dave_bearer).await;
    let mut dave_held = Held::default();
    assert_eq!(snapshot_rows(&subscribe(&mut dave, &mut dave_held, "d", &history_of(&fx.state)).await), Vec::new(), "dave is no member");
}

/// A manager who is not a member of the shared mailbox reads the mailbox row, but no history of its messages: none
/// while the message is there, and none after a move to another folder and the expunge. Bob, a member, reads the rows
/// of both parents (the inbox and the archive).
#[tokio::test]
async fn a_manager_reads_no_history_of_a_shared_message() {
    let fx = fixture().await;
    let team = test_id("box-team");
    let (_mia, mia_bearer) = fx.h.signed_user("admin").await;
    let mut mia = fx.socket(&mia_bearer).await;
    let mut held = Held::default();
    let mailbox = subscribe_to(&mut mia, &mut held, "mb", MAILBOXES, &json!({"id": {"_eq": team}})).await;
    let ids: Vec<&serde_json::Value> = mailbox["rows"].as_array().map_or_else(Vec::new, |rows| rows.iter().map(|row| &row["id"]).collect());
    assert_eq!(ids, [&json!(team)], "mia reads the mailbox row: {mailbox}");
    let history = history_of(&fx.state);
    assert_eq!(snapshot_rows(&subscribe(&mut mia, &mut held, "m", &history).await), Vec::new(), "before the expunge");

    let mut alice = fx.socket(&fx.alice_bearer).await;
    sync_update(&mut alice, "w1", &fx.state, json!({"folder": fx.archive})).await;
    delete_message(&fx.h.system(), &fx.message, &fx.alice).expect("alice's expunge");
    assert_eq!(snapshot_rows(&subscribe(&mut mia, &mut held, "m2", &history).await), Vec::new(), "after the move and the expunge");

    let mut bob = fx.socket(&fx.bob_bearer).await;
    let mut bob_held = Held::default();
    let snapshot = subscribe(&mut bob, &mut bob_held, "b", &history).await;
    let rows = snapshot["rows"].as_array().unwrap_or_else(|| panic!("a snapshot: {snapshot}"));
    let parents: BTreeSet<String> = rows.iter().filter_map(|row| row["parent"].as_str().map(str::to_string)).collect();
    assert_eq!(parents, BTreeSet::from([fx.inbox.clone(), fx.archive.clone()]), "bob reads the rows of both parents: {snapshot}");
    let ops: Vec<serde_json::Value> = snapshot_rows(&snapshot).into_iter().map(|(op, ..)| op).collect();
    assert_eq!(ops, [json!("create"), json!("delete"), json!("update")], "the delivery, the move and the expunge: {snapshot}");
}

/// One audit row as the store holds it.
struct Stored {
    op: String,
    record: String,
    actor_kind: String,
    actor: Option<String>,
    changes: serde_json::Value,
    parent: Option<String>,
}

impl Fx {
    /// The audit rows of `collection`.
    fn audit_rows(&self, collection: &str) -> Vec<Stored> {
        let collection = collection.to_string();
        self.h
            .database()
            .with_writer(move |conn| {
                let mut statement = conn
                    .prepare("SELECT op, record, actor_kind, actor, changes, parent FROM audit WHERE collection = ?1 ORDER BY at, id")
                    .expect("the statement");
                let rows = statement
                    .query_map([collection], |row| {
                        let changes: String = row.get(4)?;
                        Ok(Stored {
                            op: row.get(0)?,
                            record: row.get(1)?,
                            actor_kind: row.get(2)?,
                            actor: row.get(3)?,
                            changes: serde_json::from_str(&changes).expect("the changes"),
                            parent: row.get(5)?,
                        })
                    })
                    .expect("the query");
                rows.collect::<Result<Vec<_>, _>>().expect("the rows")
            })
            .expect("the writer")
    }

    /// (op, recorded fields, parent) of each audit row of `record`.
    fn history(&self, collection: &str, record: &str) -> BTreeSet<(String, BTreeSet<String>, Option<String>)> {
        let rows = self.audit_rows(collection).into_iter().filter(|row| row.record == record);
        rows.map(|row| (row.op, fields_of(&row.changes), row.parent)).collect()
    }

    /// The recorded fields of each `update` row of `record`.
    fn updates(&self, collection: &str, record: &str) -> Vec<BTreeSet<String>> {
        let rows = self.audit_rows(collection).into_iter().filter(|row| row.record == record && row.op == "update");
        rows.map(|row| fields_of(&row.changes)).collect()
    }
}

fn fields_of(changes: &serde_json::Value) -> BTreeSet<String> {
    changes.as_object().expect("the changes are an object").keys().cloned().collect()
}

fn entry(op: &str, fields: &[&str], parent: Option<&str>) -> (String, BTreeSet<String>, Option<String>) {
    (op.to_string(), fields.iter().map(ToString::to_string).collect(), parent.map(ToString::to_string))
}

/// One sync write of `ops`, which must pass.
async fn sync_write(client: &mut Client, id: &str, ops: serde_json::Value) {
    let answer = client.write(id, ops).await;
    assert_eq!(answer["ok"], true, "{answer}");
}

/// A manager makes, renames and deletes a shared mailbox: one history row for each, by that manager. A manager reads
/// them also after the delete; a member who is not a manager reads none.
#[tokio::test]
async fn a_mailbox_create_rename_and_delete_have_history() {
    let fx = fixture().await;
    let (ann, ann_bearer) = fx.h.signed_user("admin").await;
    let mut ann_socket = fx.socket(&ann_bearer).await;
    let sales = test_id("box-sales");
    let made = json!({"id": sales, "kind": "shared", "name": "sales"});
    sync_write(&mut ann_socket, "w1", json!([{"op": "insert", "collection": MAILBOXES, "row": made}])).await;
    sync_write(&mut ann_socket, "w2", json!([{"op": "update", "collection": MAILBOXES, "id": sales, "set": {"name": "deals"}}])).await;
    sync_write(&mut ann_socket, "w3", json!([{"op": "delete", "collection": MAILBOXES, "id": sales}])).await;

    let expected = BTreeSet::from([
        entry("create", &["kind", "name"], None),
        entry("update", &["name"], None),
        entry("delete", &["kind", "name", "display_name", "owner", "quota_bytes"], None),
    ]);
    assert_eq!(fx.history(MAILBOXES, &sales), expected);
    for row in fx.audit_rows(MAILBOXES).into_iter().filter(|row| row.record == sales) {
        assert_eq!((row.actor_kind.as_str(), row.actor.as_deref()), ("user", Some(ann.as_str())), "{}", row.op);
    }

    let filter = json!({"_and": [{"collection": {"_eq": MAILBOXES}}, {"record": {"_eq": sales}}]});
    let mut dave = fx.socket(&fx.dave_bearer).await;
    let mut dave_held = Held::default();
    assert_eq!(snapshot_rows(&subscribe(&mut dave, &mut dave_held, "d", &filter).await), Vec::new(), "dave is no manager");
    let mut held = Held::default();
    let snapshot = subscribe(&mut ann_socket, &mut held, "a", &filter).await;
    let ops: BTreeSet<String> = snapshot_rows(&snapshot).into_iter().map(|(op, ..)| op.to_string()).collect();
    assert_eq!(ops, BTreeSet::from(["\"create\"", "\"delete\"", "\"update\""].map(str::to_string)), "{snapshot}");
}

/// A delivery changes only the counters of a mailbox, which the history does not record. A change of the display name
/// is recorded, with only that field.
#[tokio::test]
async fn a_delivery_writes_no_mailbox_history() {
    let fx = fixture().await;
    let team = test_id("box-team");
    let mailbox = fx.h.system().get(MAILBOXES, &team).expect("the read").expect("the mailbox");
    assert_eq!(mailbox.get("message_count"), Some(&Value::Int(1)), "the delivery changed the counters");
    assert_eq!(fx.updates(MAILBOXES, &team), Vec::<BTreeSet<String>>::new(), "the delivery");

    fx.h.system().update(MAILBOXES, &team, row(&[("display_name", text("The team"))]), None).expect("the rename");
    assert_eq!(fx.updates(MAILBOXES, &team), [BTreeSet::from(["display_name".to_string()])]);
}

/// The member, address and domain writes of a manager have history, with the recorded fields and the parent: the
/// mailbox of a member row and the domain of an address.
#[tokio::test]
async fn members_addresses_and_domains_have_history() {
    let fx = fixture().await;
    let (dave, _) = fx.h.signed_user("member").await;
    let (ann, ann_bearer) = fx.h.signed_user("admin").await;
    let mut ann_socket = fx.socket(&ann_bearer).await;
    let team = test_id("box-team");
    let (member, domain, address) = (test_id("team-dave"), test_id("sales-domain"), test_id("sales-addr"));
    // A change of a `members` row needs another owner row of the mailbox (the rule of the collection).
    let owner = row(&[("id", text(&test_id("team-ann"))), ("mailbox", text(&team)), ("user", text(&ann)), ("role", text("owner"))]);
    fx.h.system().insert(MEMBERS, owner).expect("the owner row");

    let made = json!({"id": member, "mailbox": team, "user": dave, "role": "member"});
    sync_write(&mut ann_socket, "w1", json!([{"op": "insert", "collection": MEMBERS, "row": made}])).await;
    let made = json!({"id": domain, "name": "sales.test"});
    sync_write(&mut ann_socket, "w2", json!([{"op": "insert", "collection": DOMAINS, "row": made}])).await;
    let made = json!({"id": address, "local_part": "sales", "domain": domain, "mailbox": team});
    sync_write(&mut ann_socket, "w3", json!([{"op": "insert", "collection": ADDRESSES, "row": made}])).await;
    sync_write(&mut ann_socket, "w4", json!([{"op": "update", "collection": MEMBERS, "id": member, "set": {"role": "reader"}}])).await;
    sync_write(&mut ann_socket, "w5", json!([{"op": "delete", "collection": MEMBERS, "id": member}])).await;

    let parent = Some(team.as_str());
    let expected = BTreeSet::from([
        entry("create", &["mailbox", "user", "role"], parent),
        entry("update", &["role"], parent),
        entry("delete", &["mailbox", "user", "group_id", "role"], parent),
    ]);
    assert_eq!(fx.history(MEMBERS, &member), expected, "members");
    let expected = BTreeSet::from([entry("create", &["local_part", "domain", "mailbox", "source", "closed"], Some(domain.as_str()))]);
    assert_eq!(fx.history(ADDRESSES, &address), expected, "addresses");
    let expected = BTreeSet::from([entry("create", &["name", "status", "coverage", "inbound", "outbound"], None)]);
    assert_eq!(fx.history(DOMAINS, &domain), expected, "domains");
    for (collection, record) in [(MEMBERS, &member), (ADDRESSES, &address), (DOMAINS, &domain)] {
        for row in fx.audit_rows(collection).into_iter().filter(|row| row.record == *record) {
            assert_eq!(row.actor.as_deref(), Some(ann.as_str()), "{collection} {}", row.op);
        }
    }
}

/// A DNS check writes only `checks` and `checked_at`, which the history does not record. A change of the status is
/// recorded.
#[tokio::test]
async fn a_dns_check_writes_no_domain_history() {
    let fx = fixture().await;
    let domain = test_id("sales-domain");
    let system = fx.h.system();
    system.insert(DOMAINS, row(&[("id", text(&domain)), ("name", text("sales.test"))])).expect("the domain");
    let checked = row(&[("checked_at", Value::Int(T0)), ("checks", Value::Json(json!({"mx": true})))]);
    system.update(DOMAINS, &domain, checked, None).expect("the check");
    assert_eq!(fx.updates(DOMAINS, &domain), Vec::<BTreeSet<String>>::new(), "the check");

    system.update(DOMAINS, &domain, row(&[("status", text("active"))]), None).expect("the status");
    assert_eq!(fx.updates(DOMAINS, &domain), [BTreeSet::from(["status".to_string()])]);
}

/// A manager changes and deletes an address, then deletes its domain, which removes the other address of the domain
/// by cascade: each write has its history row by that manager, with the domain as the parent of each address row.
#[tokio::test]
async fn an_address_update_and_delete_and_a_domain_delete_have_history() {
    let fx = fixture().await;
    let (ann, ann_bearer) = fx.h.signed_user("admin").await;
    let mut ann_socket = fx.socket(&ann_bearer).await;
    let team = test_id("box-team");
    let (domain, address, kept) = (test_id("sales-domain"), test_id("sales-addr"), test_id("info-addr"));
    let made = json!({"id": domain, "name": "sales.test"});
    sync_write(&mut ann_socket, "w1", json!([{"op": "insert", "collection": DOMAINS, "row": made}])).await;
    let made = json!([
        {"op": "insert", "collection": ADDRESSES, "row": {"id": address, "local_part": "sales", "domain": domain, "mailbox": team}},
        {"op": "insert", "collection": ADDRESSES, "row": {"id": kept, "local_part": "info", "domain": domain, "mailbox": team}},
    ]);
    sync_write(&mut ann_socket, "w2", made).await;
    let renamed = json!([{"op": "update", "collection": ADDRESSES, "id": address, "set": {"local_part": "deals"}}]);
    sync_write(&mut ann_socket, "w3", renamed).await;
    sync_write(&mut ann_socket, "w4", json!([{"op": "delete", "collection": ADDRESSES, "id": address}])).await;
    sync_write(&mut ann_socket, "w5", json!([{"op": "delete", "collection": DOMAINS, "id": domain}])).await;
    assert_eq!(fx.h.system().get(ADDRESSES, &kept).expect("the read"), None, "the domain delete removed its address");

    let parent = Some(domain.as_str());
    let created = entry("create", &["local_part", "domain", "mailbox", "source", "closed"], parent);
    let deleted = entry("delete", &["local_part", "domain", "mailbox", "group_id", "source", "closed"], parent);
    let expected = BTreeSet::from([created.clone(), entry("update", &["local_part"], parent), deleted.clone()]);
    assert_eq!(fx.history(ADDRESSES, &address), expected, "the changed and deleted address");
    assert_eq!(fx.history(ADDRESSES, &kept), BTreeSet::from([created, deleted]), "the address of the cascade");
    let domain_fields = ["name", "status", "coverage", "inbound", "outbound"];
    let expected = BTreeSet::from([entry("create", &domain_fields, None), entry("delete", &domain_fields, None)]);
    assert_eq!(fx.history(DOMAINS, &domain), expected, "the domain");
    for (collection, record) in [(ADDRESSES, &address), (ADDRESSES, &kept), (DOMAINS, &domain)] {
        for row in fx.audit_rows(collection).into_iter().filter(|row| row.record == *record) {
            assert_eq!((row.actor_kind.as_str(), row.actor.as_deref()), ("user", Some(ann.as_str())), "{collection} {}", row.op);
        }
    }
}

/// G226 (ruling 19 of the mail-gaps plan): a manager who closes an address (the "remove address" of a client) writes one
/// `update` history row with only `closed`, by that manager; the reopen writes one more. The twin: a rename records
/// only `local_part`.
#[tokio::test]
async fn an_address_close_has_history() {
    let fx = fixture().await;
    let (ann, ann_bearer) = fx.h.signed_user("admin").await;
    let mut ann_socket = fx.socket(&ann_bearer).await;
    let team = test_id("box-team");
    let (domain, address) = (test_id("sales-domain"), test_id("sales-addr"));
    let made = json!({"id": domain, "name": "sales.test"});
    sync_write(&mut ann_socket, "w1", json!([{"op": "insert", "collection": DOMAINS, "row": made}])).await;
    let made = json!({"id": address, "local_part": "sales", "domain": domain, "mailbox": team});
    sync_write(&mut ann_socket, "w2", json!([{"op": "insert", "collection": ADDRESSES, "row": made}])).await;
    let renamed = json!([{"op": "update", "collection": ADDRESSES, "id": address, "set": {"local_part": "deals"}}]);
    sync_write(&mut ann_socket, "w3", renamed).await;
    let closed = json!([{"op": "update", "collection": ADDRESSES, "id": address, "set": {"closed": true}}]);
    sync_write(&mut ann_socket, "w4", closed).await;
    let reopened = json!([{"op": "update", "collection": ADDRESSES, "id": address, "set": {"closed": false}}]);
    sync_write(&mut ann_socket, "w5", reopened).await;

    // The rows have one time (the test clock), so their order is not the order of the writes: compare sorted.
    let one = |field: &str| BTreeSet::from([field.to_string()]);
    let mut updates = fx.updates(ADDRESSES, &address);
    updates.sort();
    assert_eq!(updates, [one("closed"), one("closed"), one("local_part")]);
    let rows: Vec<Stored> = fx.audit_rows(ADDRESSES).into_iter().filter(|row| row.record == address && row.op == "update").collect();
    let mut closes: Vec<String> =
        rows.iter().filter(|row| row.changes.get("closed").is_some()).map(|row| row.changes["closed"].to_string()).collect();
    closes.sort();
    assert_eq!(closes, ["[false,true]", "[true,false]"], "the close and the reopen");
    for row in &rows {
        assert_eq!((row.actor_kind.as_str(), row.actor.as_deref()), ("user", Some(ann.as_str())), "{}", row.changes);
    }
}

/// The reconciler makes the `rule` addresses of a domain with the coverage `everyone`: one `create` row for each, by
/// `system`, with the domain as the parent. A second run changes nothing and writes no row.
#[tokio::test]
async fn the_reconciler_writes_the_history_of_rule_addresses_as_system() {
    let fx = fixture().await;
    let inst = MailInstance::of_context(fx.h.cx()).expect("an instance");
    let domain = test_id("corp-domain");
    let made = row(&[("id", text(&domain)), ("name", text("corp.test")), ("status", text("active")), ("coverage", text("everyone"))]);
    fx.h.system().insert(DOMAINS, made).expect("the domain");
    reconcile(&inst, ReconcileReason::Changes).await.expect("the run");

    let rule = Expr::And(vec![eq("domain", &domain), eq("source", "rule")]);
    let addresses = fx.h.system().find(ADDRESSES, Some(&rule), &[], None).expect("the addresses");
    assert_eq!(addresses.len(), 3, "a rule address for alice, bob and dave: {addresses:?}");
    let history: Vec<Stored> = fx.audit_rows(ADDRESSES).into_iter().filter(|row| row.parent.as_deref() == Some(domain.as_str())).collect();
    assert_eq!(history.len(), addresses.len(), "one history row for each rule address");
    for row in &history {
        assert_eq!((row.op.as_str(), row.actor_kind.as_str(), row.actor.as_deref()), ("create", "system", None), "{}", row.record);
        assert_eq!(row.changes["source"], json!([null, "rule"]), "{}", row.record);
    }

    let before = fx.audit_rows(ADDRESSES).len();
    reconcile(&inst, ReconcileReason::Hourly).await.expect("the second run");
    assert_eq!(fx.audit_rows(ADDRESSES).len(), before, "a run that changes nothing writes no row");
}
