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

/// The six specials.
fn all_specials() -> BTreeSet<&'static str> {
    BTreeSet::from(["inbox", "sent", "drafts", "archive", "junk", "trash"])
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

    /// The id of each special folder of `mailbox`, by special.
    fn specials(&self, mailbox: &str) -> BTreeMap<&'static str, String> {
        let folders = self.rows("mailproto/folders", eq("mailbox", mailbox));
        let specials: BTreeMap<&'static str, String> = folders
            .iter()
            .map(|row| {
                let special = all_specials().into_iter().find(|name| *name == text_of(row, "special")).expect("a special folder");
                (special, text_of(row, "id").to_string())
            })
            .collect();
        assert_eq!(specials.len(), folders.len(), "one row for each special of {mailbox}: {folders:?}");
        specials
    }

    /// The draft of the seed: the one message of `support` whose `direction` is `draft`.
    fn draft(&self, mailbox: &str) -> Row {
        let drafts = self.rows("mailproto/messages", Expr::And(vec![eq("mailbox", mailbox), eq("direction", "draft")]));
        assert_eq!(drafts.len(), 1, "one draft in {SUPPORT}: {drafts:?}");
        drafts.into_iter().next().expect("one draft")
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
    assert_eq!(fx.rows("mailproto/messages", every_row()).len(), CORPUS.len() + 1, "the corpus and the one draft");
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
/// with an owner, a member and a reader, its six special folders and its addresses, and the twelve messages with their
/// threads, one shared state row each and one `thread_states` row for each thread; each raw opens, is attached and
/// equals its fixture. The one draft is ann's, in Drafts, with no thread and in no summary; `used_bytes` is the sum of
/// the sizes, the draft too.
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
        assert_eq!(fx.specials(mailbox).keys().copied().collect::<BTreeSet<_>>(), all_specials(), "the folders of {user}");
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

    assert_eq!(fx.specials(&mailbox).keys().copied().collect::<BTreeSet<_>>(), all_specials(), "the folders of {SUPPORT}");
    let messages = fx.rows("mailproto/messages", Expr::And(vec![eq("mailbox", &mailbox), eq("direction", "in")]));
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
    let thread_count: i64 = fx.rows("mailproto/threads", eq("mailbox", &mailbox)).iter().map(|row| int_of(row, "message_count")).sum();
    assert_eq!(thread_count, i64::try_from(CORPUS.len()).expect("small"), "the threads count each message one time");

    // The one draft: ann's (the owner), in Drafts, with no thread; it counts in the quota.
    let specials = fx.specials(&mailbox);
    let draft = fx.draft(&mailbox);
    let draft_id = text_of(&draft, "id").to_string();
    assert_eq!(text_of(&draft, "sent_by"), fx.ann);
    assert_eq!(draft.get("thread"), Some(&Value::Null), "a draft has no thread");
    let draft_states = fx.rows("mailproto/states", eq("message", &draft_id));
    assert_eq!(draft_states.len(), 1, "one state row of the draft");
    assert_eq!(draft_states[0].get("draft"), Some(&Value::Bool(true)), "the draft flag of the draft");
    assert_eq!(text_of(&draft_states[0], "folder"), specials["drafts"], "the draft is in Drafts");
    assert_eq!(draft_states[0].get("thread"), Some(&Value::Null));
    sizes += int_of(&draft, "size");
    assert_eq!(int_of(&support, "used_bytes"), sizes, "used_bytes is the sum of the sizes, the draft too");
    assert_eq!(int_of(&support, "message_count"), i64::try_from(CORPUS.len() + 1).expect("small"));

    // One shared state row for each corpus message, in the inbox of support.
    let all_states = fx.rows("mailproto/states", eq("mailbox", &mailbox));
    assert_eq!(all_states.len(), CORPUS.len() + 1, "one state row for each message");
    // D7: a state row has no thread exactly when its message is a draft.
    let no_thread: BTreeSet<&str> =
        all_states.iter().filter(|state| state.get("thread") == Some(&Value::Null)).map(|state| text_of(state, "message")).collect();
    assert_eq!(no_thread, BTreeSet::from([draft_id.as_str()]), "the one state row with no thread is the draft's");
    let states: Vec<&Row> = all_states.iter().filter(|state| state.get("thread") != Some(&Value::Null)).collect();
    assert_eq!(states.len(), CORPUS.len(), "one state row with a thread for each corpus message");
    assert!(states.iter().all(|state| text_of(state, "folder") == specials["inbox"]), "each shared state is in the inbox");
    let unread = states.iter().filter(|state| state.get("seen") == Some(&Value::Bool(false))).count();
    assert!(unread > 0 && unread < states.len(), "some mail is read and some is not");
    let summaries = fx.rows("mailproto/thread_states", eq("mailbox", &mailbox));
    let threads: BTreeSet<&str> = states.iter().map(|state| text_of(state, "thread")).collect();
    let summed: BTreeSet<&str> = summaries.iter().map(|row| text_of(row, "thread")).collect();
    assert_eq!(summed, threads, "one thread_states row for each thread");
    assert_eq!(summaries.len(), threads.len(), "one summary for each thread");
    let total: i64 = summaries.iter().map(|row| int_of(row, "total")).sum();
    let unread_sum: i64 = summaries.iter().map(|row| int_of(row, "unread")).sum();
    assert_eq!(total, i64::try_from(states.len()).expect("small"), "the draft is in no summary");
    assert_eq!(unread_sum, i64::try_from(unread).expect("small"));
    assert!(summaries.iter().all(|row| text_of(row, "folders") == "inbox"));
}

/// SD2b (core spec 6a): the seed treats a deleted user as it treats a guest. `dex`, deleted before the seed, gets no
/// profile, no mailbox and no place in the shared mailbox; the roles of support are those of `the_seed_fills_the_app`.
#[tokio::test]
async fn a_deleted_user_gets_nothing_from_the_seed() {
    let fx = Fx::new().await;
    let dex = fx.h.make_user_with("dex", "member", Some("dex@example.test"), None);
    fx.h.delete_user(&dex).await;
    fx.seed_at(SEED_START_MS).await;
    assert!(fx.rows("mailproto/profiles", eq("user", &dex)).is_empty(), "a deleted user gets no profile");
    assert!(fx.rows("mailproto/mailboxes", eq("owner", &dex)).is_empty(), "a deleted user gets no mailbox");
    assert!(fx.rows("mailproto/members", eq("user", &dex)).is_empty(), "a deleted user gets no member row");
    let mailbox = text_of(&fx.support(), "id").to_string();
    let expected = BTreeSet::from([
        (format!("user:{}", fx.ann), "owner".to_string()),
        (format!("user:{}", fx.bob), "member".to_string()),
        (format!("user:{}", fx.cid), "reader".to_string()),
    ]);
    assert_eq!(fx.roles(&mailbox), expected, "support has the owner, the member and the reader of the twin");
}

/// Ruling 37: when the group `team` exists before the seed, it is the `member` of the shared mailbox. The state is
/// shared, so the rows do not change with the members: one row for each message, and the owner writes the draft. The
/// twin (no group: a user is the member) is `the_seed_fills_the_app`.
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
    let states = fx.rows("mailproto/states", eq("mailbox", &mailbox));
    assert_eq!(states.len(), CORPUS.len() + 1, "one state row for each message");
    assert_eq!(text_of(&fx.draft(&mailbox), "sent_by"), fx.ann, "the owner writes the draft");
}

/// SD-new (task S7; owner decision: a draft is shared): the draft of the seed is shared by the members of `support`. Bob,
/// a member, and ann, its author, read the draft and its state row, as a shared message and its state row.
#[tokio::test]
async fn bob_reads_the_draft_of_ann() {
    let fx = Fx::new().await;
    fx.seed_at(SEED_START_MS).await;
    let mailbox = text_of(&fx.support(), "id").to_string();
    let draft = text_of(&fx.draft(&mailbox), "id").to_string();
    let state = |id: &str| fx.rows("mailproto/states", eq("message", id)).into_iter().next().expect("a state row");
    let draft_state = text_of(&state(&draft), "id").to_string();
    let shared = fx
        .rows("mailproto/messages", Expr::And(vec![eq("mailbox", &mailbox), eq("direction", "in")]))
        .into_iter()
        .next()
        .expect("a shared message");
    let shared = text_of(&shared, "id").to_string();
    let shared_state = text_of(&state(&shared), "id").to_string();
    let reads = |user: &str, collection: &str, id: &str| fx.h.as_user(user).get(collection, id).expect("a read").is_some();

    assert!(reads(&fx.bob, "mailproto/messages", &draft), "bob reads the draft of ann");
    assert!(reads(&fx.bob, "mailproto/states", &draft_state), "bob reads its state row");
    assert!(reads(&fx.ann, "mailproto/messages", &draft), "ann reads her draft");
    assert!(reads(&fx.ann, "mailproto/states", &draft_state), "ann reads its state row");
    assert!(reads(&fx.bob, "mailproto/messages", &shared), "the twin: bob reads a shared message");
    assert!(reads(&fx.bob, "mailproto/states", &shared_state), "the twin: bob reads its state row");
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

/// G221-8 (rulings 17, 18): each seed thread has the subject of its newest message (the max `received_at`, then `id`),
/// and the addresses of its senders are those of `participants`.
#[tokio::test]
async fn the_seed_threads_have_subjects_and_senders() {
    let fx = Fx::new().await;
    fx.seed_at(SEED_START_MS).await;
    let threads = fx.rows("mailproto/threads", every_row());
    assert!(!threads.is_empty(), "the seed writes threads");
    for thread in &threads {
        let id = text_of(thread, "id");
        let messages = fx.rows("mailproto/messages", eq("thread", id));
        let newest = messages
            .iter()
            .max_by_key(|message| (int_of(message, "received_at"), text_of(message, "id").to_string()))
            .unwrap_or_else(|| panic!("thread {id} has a message"));
        assert_eq!(text_of(thread, "latest_subject"), text_of(newest, "subject"), "the newest subject of {id}");
        let senders = serde_json::to_value(thread.get("senders")).expect("the JSON of the senders");
        let addresses: Vec<&str> = senders
            .as_array()
            .unwrap_or_else(|| panic!("the senders of {id} are an array: {senders}"))
            .iter()
            .map(|entry| entry["address"].as_str().expect("an address"))
            .collect();
        let participants: Vec<&str> = text_of(thread, "participants").split(", ").filter(|address| !address.is_empty()).collect();
        assert_eq!(addresses, participants, "the senders of {id}");
    }
}
