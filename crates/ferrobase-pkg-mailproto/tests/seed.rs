//! The seed of the package (plan mail-2, Task 14; spec 28.6; rulings 32 and 37; B12).
//!
//! Each test starts a `MailHarness` with the users `ann` (owner), `bob` and `cid` (members) and `gus` (a guest), makes a
//! seed context on its database and runs the seed of `Mail`. The rows are read with `system()`.
//!
//! Test rules: no sleep, no poll, no random input. Each "refused" case has a twin that passes.
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ferrobase_data::{Expr, Row, Scalar, Value};
use ferrobase_packages::rust_package::{PackageError, RustPackage as _, SeedContext};
use ferrobase_pkg_mailproto::Mail;
use ferrobase_pkg_mailproto::seed::{CORPUS, DOMAIN, SUPPORT};
use ferrobase_pkg_mailproto::test_support::{MailHarness, SEED_START_MS};

/// The collections of the package that the seed writes.
const COLLECTIONS: [&str; 10] = [
    "mailproto/domains",
    "mailproto/mailboxes",
    "mailproto/members",
    "mailproto/addresses",
    "mailproto/profiles",
    "mailproto/folders",
    "mailproto/threads",
    "mailproto/messages",
    "mailproto/states",
    "mailproto/thread_states",
];

fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(Box::new(Expr::Field(name.into())), Box::new(Expr::Value(Scalar::Text(value.into()))))
}

fn every_row() -> Expr {
    Expr::Not(Box::new(Expr::IsNull(Box::new(Expr::Field("id".into())))))
}

fn text_of<'a>(row: &'a Row, name: &str) -> &'a str {
    match row.get(name) {
        Some(Value::Text(value)) => value,
        other => panic!("{name} is a text: {other:?}"),
    }
}

fn int_of(row: &Row, name: &str) -> i64 {
    match row.get(name) {
        Some(Value::Int(value)) => *value,
        other => panic!("{name} is an integer: {other:?}"),
    }
}

/// The bytes of the corpus fixture `name`, read from the disk.
fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(format!("{name}.eml"));
    std::fs::read(path).expect("the fixture")
}

struct Fx {
    h: MailHarness,
    ann: String,
    bob: String,
    cid: String,
    gus: String,
}

impl Fx {
    async fn new() -> Fx {
        let h = MailHarness::start(&[]).await;
        Fx {
            ann: h.make_user_with("ann", "owner", Some("ann@example.test"), None),
            bob: h.make_user_with("bob", "member", Some("bob@example.test"), None),
            cid: h.make_user_with("cid", "member", None, Some("cid")),
            gus: h.make_user_with("gus", "guest", Some("gus@example.test"), None),
            h,
        }
    }

    fn rows(&self, collection: &str, filter: Expr) -> Vec<Row> {
        self.h.system().find(collection, Some(&filter), &[], None).expect("the rows")
    }

    /// Runs the seed of `Mail` with `cx`.
    async fn seed(&self, cx: SeedContext) -> Result<(), PackageError> {
        Mail::default().seed(cx).expect("the package has a seed").await
    }

    /// A run of the seed with the files service and the seed clock at `start_ms`; it must pass.
    async fn seed_at(&self, start_ms: i64) {
        let (cx, end) = self.h.seed_context_at("test", start_ms, true);
        self.seed(cx).await.expect("the seed passes");
        end.end();
    }

    /// The ids of the rows of each collection of the package.
    fn ids(&self) -> BTreeMap<&'static str, BTreeSet<String>> {
        COLLECTIONS
            .iter()
            .map(|collection| (*collection, self.rows(collection, every_row()).iter().map(|row| text_of(row, "id").to_string()).collect()))
            .collect()
    }

    /// Each row (all its fields, `_version` too) of each collection of the package, by id.
    fn all_rows(&self) -> BTreeMap<&'static str, BTreeMap<String, Row>> {
        COLLECTIONS
            .iter()
            .map(|collection| {
                let rows = self.rows(collection, every_row()).into_iter().map(|row| (text_of(&row, "id").to_string(), row)).collect();
                (*collection, rows)
            })
            .collect()
    }

    /// The shared mailbox of the seed.
    fn support(&self) -> Row {
        let rows = self.rows("mailproto/mailboxes", Expr::And(vec![eq("kind", "shared"), eq("name", SUPPORT)]));
        assert_eq!(rows.len(), 1, "one shared mailbox {SUPPORT}: {rows:?}");
        rows.into_iter().next().expect("one row")
    }

    /// The role of each member row of `mailbox`, as (user or group, role).
    fn roles(&self, mailbox: &str) -> BTreeSet<(String, String)> {
        self.rows("mailproto/members", eq("mailbox", mailbox))
            .iter()
            .map(|row| {
                let who = match (row.get("user"), row.get("group_id")) {
                    (Some(Value::Text(user)), _) => format!("user:{user}"),
                    (_, Some(Value::Text(group))) => format!("group:{group}"),
                    other => panic!("a member row names a user or a group: {other:?}"),
                };
                (who, text_of(row, "role").to_string())
            })
            .collect()
    }
}

/// SD1 (B12): the context that the seed gets has the files service, and the seed passes with it.
#[tokio::test]
async fn the_seed_has_files() {
    let fx = Fx::new().await;
    let (cx, end) = fx.h.seed_context("test", true);
    assert!(cx.files().is_some(), "the context of the run has the files service");
    fx.seed(cx).await.expect("the seed passes");
    end.end();
    assert_eq!(fx.rows("mailproto/messages", every_row()).len(), CORPUS.len());
}

/// SD1, the refusal: with no files service the seed fails with `mail_seed_no_files`; it does not skip the messages.
#[tokio::test]
async fn a_seed_with_no_files_fails() {
    let fx = Fx::new().await;
    let (cx, end) = fx.h.seed_context("test", false);
    assert!(cx.files().is_none());
    let error = fx.seed(cx).await.expect_err("the seed fails");
    end.end();
    assert_eq!(error.code, "mail_seed_no_files", "{error:?}");
    assert!(fx.rows("mailproto/messages", every_row()).is_empty(), "no message without its blob");
}

/// SD2: the seed fills the app: profiles and mailboxes of the users who are not guests, the domain, the shared mailbox
/// with an owner, a member and a reader, its addresses, and the twelve messages with their threads, states and
/// `thread_states`; each raw opens, is attached and equals its fixture; `used_bytes` is the sum of the sizes.
#[tokio::test]
async fn the_seed_fills_the_app() {
    let fx = Fx::new().await;
    fx.seed_at(SEED_START_MS).await;

    for user in [&fx.ann, &fx.bob, &fx.cid] {
        let personal = fx.rows("mailproto/mailboxes", Expr::And(vec![eq("kind", "personal"), eq("owner", user)]));
        assert_eq!(personal.len(), 1, "the personal mailbox of {user}");
        let mailbox = text_of(&personal[0], "id");
        let profiles = fx.rows("mailproto/profiles", eq("user", user));
        assert_eq!(profiles.len(), 1, "the profile of {user}");
        assert_eq!(text_of(&profiles[0], "inbox"), mailbox, "the inbox of the profile is the personal mailbox");
        assert_eq!(fx.roles(mailbox), BTreeSet::from([(format!("user:{user}"), "owner".to_string())]));
        let folders = fx.rows("mailproto/folders", Expr::And(vec![eq("user", user), eq("mailbox", mailbox)]));
        let specials: BTreeSet<&str> = folders.iter().map(|row| text_of(row, "special")).collect();
        assert_eq!(specials, BTreeSet::from(["inbox", "sent", "drafts", "archive", "junk", "trash"]));
    }
    let names: BTreeSet<String> =
        fx.rows("mailproto/profiles", every_row()).iter().map(|row| text_of(row, "email_name").to_string()).collect();
    assert_eq!(names, BTreeSet::from(["ann".to_string(), "bob".to_string(), "cid".to_string()]), "the names of email_name");
    assert!(fx.rows("mailproto/profiles", eq("user", &fx.gus)).is_empty(), "a guest gets no profile");
    assert!(fx.rows("mailproto/mailboxes", eq("owner", &fx.gus)).is_empty(), "a guest gets no mailbox");

    let domains = fx.rows("mailproto/domains", eq("name", DOMAIN));
    assert_eq!(domains.len(), 1);
    assert_eq!(text_of(&domains[0], "coverage"), "everyone");

    let support = fx.support();
    let mailbox = text_of(&support, "id").to_string();
    let expected = BTreeSet::from([
        (format!("user:{}", fx.ann), "owner".to_string()),
        (format!("user:{}", fx.bob), "member".to_string()),
        (format!("user:{}", fx.cid), "reader".to_string()),
    ]);
    assert_eq!(fx.roles(&mailbox), expected, "support has an owner, a member and a reader");
    let addresses: BTreeSet<(String, String)> = fx
        .rows("mailproto/addresses", eq("domain", text_of(&domains[0], "id")))
        .iter()
        .map(|row| (text_of(row, "local_part").to_string(), text_of(row, "mailbox").to_string()))
        .collect();
    assert_eq!(addresses, BTreeSet::from([(SUPPORT.to_string(), mailbox.clone()), ("*".to_string(), mailbox.clone())]));

    let messages = fx.rows("mailproto/messages", eq("mailbox", &mailbox));
    assert_eq!(messages.len(), CORPUS.len(), "the twelve corpus messages");
    let files = fx.h.cx().files().expect("the files service");
    let mut sizes = 0;
    let mut subjects = BTreeSet::new();
    for message in &messages {
        let record = files.get(text_of(message, "raw")).expect("the read").expect("the blob row");
        assert!(record.attached_at.is_some(), "the raw blob is attached to its message");
        let mut stream = files.open(&record, None).await.expect("the blob opens");
        let mut read = Vec::new();
        while let Some(chunk) = stream.next_chunk().await.expect("a chunk") {
            read.extend_from_slice(&chunk);
        }
        let name = CORPUS
            .iter()
            .map(|(name, _)| *name)
            .find(|name| fixture_bytes(name) == read)
            .unwrap_or_else(|| panic!("the raw of {} is a fixture", text_of(message, "id")));
        subjects.insert(name);
        assert_eq!(int_of(message, "size"), i64::try_from(read.len()).expect("small"));
        sizes += int_of(message, "size");
        let thread = fx.rows("mailproto/threads", eq("id", text_of(message, "thread")));
        assert_eq!(thread.len(), 1, "the thread of each message");
        assert_eq!(text_of(&thread[0], "mailbox"), mailbox);
    }
    assert_eq!(subjects.len(), CORPUS.len(), "each fixture is one message");
    assert_eq!(int_of(&support, "used_bytes"), sizes, "used_bytes is the sum of the sizes");
    assert_eq!(int_of(&support, "message_count"), i64::try_from(CORPUS.len()).expect("small"));
    let thread_count: i64 = fx.rows("mailproto/threads", eq("mailbox", &mailbox)).iter().map(|row| int_of(row, "message_count")).sum();
    assert_eq!(thread_count, i64::try_from(CORPUS.len()).expect("small"), "the threads count each message one time");

    for user in [&fx.ann, &fx.bob, &fx.cid] {
        let states = fx.rows("mailproto/states", Expr::And(vec![eq("user", user), eq("mailbox", &mailbox)]));
        assert_eq!(states.len(), CORPUS.len(), "a state row of each message for {user}");
        let inbox = fx.rows("mailproto/folders", Expr::And(vec![eq("user", user), eq("mailbox", &mailbox), eq("special", "inbox")]));
        assert_eq!(inbox.len(), 1);
        assert!(states.iter().all(|state| text_of(state, "folder") == text_of(&inbox[0], "id")), "each state is in the inbox");
        let unread = states.iter().filter(|state| state.get("seen") == Some(&Value::Bool(false))).count();
        assert!(unread > 0 && unread < states.len(), "some mail is read and some is not");
        let summaries = fx.rows("mailproto/thread_states", Expr::And(vec![eq("user", user), eq("mailbox", &mailbox)]));
        let threads: BTreeSet<&str> = states.iter().map(|state| text_of(state, "thread")).collect();
        let summed: BTreeSet<&str> = summaries.iter().map(|row| text_of(row, "thread")).collect();
        assert_eq!(summed, threads, "a thread_states row of each thread for {user}");
        let total: i64 = summaries.iter().map(|row| int_of(row, "total")).sum();
        let unread_sum: i64 = summaries.iter().map(|row| int_of(row, "unread")).sum();
        assert_eq!(total, i64::try_from(states.len()).expect("small"));
        assert_eq!(unread_sum, i64::try_from(unread).expect("small"));
        assert!(summaries.iter().all(|row| text_of(row, "folders") == "inbox"));
    }
    assert!(fx.rows("mailproto/states", eq("user", &fx.gus)).is_empty(), "a guest gets no state");
}

/// Ruling 37: when the group `team` exists before the seed, it is the `member` of the shared mailbox, and its users get
/// state rows. The twin (no group: a user is the member) is `the_seed_fills_the_app`.
#[tokio::test]
async fn the_team_group_is_the_member() {
    let fx = Fx::new().await;
    let team = fx.h.make_group("team", &[&fx.bob, &fx.gus]);
    fx.seed_at(SEED_START_MS).await;
    let mailbox = text_of(&fx.support(), "id").to_string();
    let expected = BTreeSet::from([
        (format!("user:{}", fx.ann), "owner".to_string()),
        (format!("group:{team}"), "member".to_string()),
        (format!("user:{}", fx.bob), "reader".to_string()),
    ]);
    assert_eq!(fx.roles(&mailbox), expected);
    let users: BTreeSet<String> =
        fx.rows("mailproto/states", eq("mailbox", &mailbox)).iter().map(|row| text_of(row, "user").to_string()).collect();
    assert_eq!(users, BTreeSet::from([fx.ann.clone(), fx.bob.clone()]), "the guest of the group gets no state");
}

/// SD3: a second run gives the same set of row ids, and stores no new blob. Its seed clock starts at another time (as an
/// in-place run has), and another seed drew one tick of it first: the ids of `cx.new_id()` then differ from the first
/// run's, and the ids of `cx.id(key)` do not.
#[tokio::test]
async fn a_second_run_changes_nothing() {
    let fx = Fx::new().await;
    fx.seed_at(SEED_START_MS).await;
    let first = fx.ids();
    assert!(first.values().all(|ids| !ids.is_empty()), "the seed writes each collection: {first:?}");
    let raws: BTreeSet<String> = fx.rows("mailproto/messages", every_row()).iter().map(|row| text_of(row, "raw").to_string()).collect();
    let before = fx.all_rows();
    assert!(
        before.values().flat_map(BTreeMap::values).all(|row| matches!(row.get("_version"), Some(Value::Int(_)))),
        "each row has its _version"
    );
    let (cx, end) = fx.h.seed_context_at("test", SEED_START_MS + 86_400_000, true);
    let _drawn_by_another_seed = cx.now_ms();
    fx.seed(cx).await.expect("the second run passes");
    end.end();
    assert_eq!(fx.ids(), first, "the second run has the same ids");
    let again: BTreeSet<String> = fx.rows("mailproto/messages", every_row()).iter().map(|row| text_of(row, "raw").to_string()).collect();
    assert_eq!(again, raws, "the second run stores no new blob");
    for (collection, rows) in fx.all_rows() {
        assert_eq!(Some(&rows), before.get(collection), "{collection}: the second run changes no value and no _version");
    }
}
