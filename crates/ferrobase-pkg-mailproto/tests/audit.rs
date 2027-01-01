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
use bytes::Bytes;
use ferrobase_data::{Expr, Row, Scalar, Value, test_id};
use ferrobase_pkg_mailproto::MailSettings;
use ferrobase_pkg_mailproto::folders::ensure_special;
use ferrobase_pkg_mailproto::ids::ClockIds;
use ferrobase_pkg_mailproto::model::{Direction, SpecialFolder, Verdict};
use ferrobase_pkg_mailproto::store::blob::{RawSource, put_raw};
use ferrobase_pkg_mailproto::store::deliver::{CopyMeta, CopyTarget, QuotaMode, StateTarget, Store, delete_message, store_copy};
use ferrobase_pkg_mailproto::store::parse::{ParseLimits, parse_message};
use ferrobase_pkg_mailproto::store::states::set_keywords;
use ferrobase_pkg_mailproto::test_support::MailHarness;
use ferrobase_sync::test_support::{Client, Held};
use serde_json::json;

const MAILBOXES: &str = "mailproto/mailboxes";
const MEMBERS: &str = "mailproto/members";
const STATES: &str = "mailproto/states";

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
    client.send(json!({"t": "sub", "id": id, "collection": "audit", "where": filter})).await;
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
/// while the message is there, and none after the expunge.
#[tokio::test]
async fn a_manager_reads_no_history_of_a_shared_message() {
    let fx = fixture().await;
    let (_mia, mia_bearer) = fx.h.signed_user("admin").await;
    let mut mia = fx.socket(&mia_bearer).await;
    let mut held = Held::default();
    let history = history_of(&fx.state);
    assert_eq!(snapshot_rows(&subscribe(&mut mia, &mut held, "m", &history).await), Vec::new(), "before the expunge");

    delete_message(&fx.h.system(), &fx.message, &fx.alice).expect("alice's expunge");
    assert_eq!(snapshot_rows(&subscribe(&mut mia, &mut held, "m2", &history).await), Vec::new(), "after the expunge");
}
