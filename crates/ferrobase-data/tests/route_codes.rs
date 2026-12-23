//! The one-time codes of public routes (docs/plans/2026-12-12-js-runtime-3b.md, rulings 23 and 37; Task 14, a security task):
//! a redeem compares the keyed hash and raises the tries, a code of one package is not a code of another, an ended code
//! stays ended, the trim deletes the rows that ended, and raw SQL cannot reach the table. A test of "no change" has its twin
//! that changes. The clock of the database is a `TestClock` that only the test moves: no sleep, no bound on elapsed time.
use crate::scripted;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::{
    Database, HookTable, MAX_CODE_TRIES, Options, Origin, PackageName, Redeemed, Schema, TestClock, TxReply, TxRequest, WriteClaim, mac_eq,
};
use scripted::Scripted;

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

/// The start of the test clock: 2026-12-10 in milliseconds.
const NOW: i64 = 1_796_860_800_000;
const DAY: u64 = 86_400_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

struct Fx {
    db: Arc<Database>,
    clock: TestClock,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(NOW);
    let options = Options { clock: Arc::new(clock.clone()), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), clock, _dir: dir }
}

fn origin() -> Origin {
    Origin { request_id: "codes-test".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

/// A MAC of 32 equal bytes: the tests name a code by this byte.
fn mac(byte: u8) -> [u8; 32] {
    [byte; 32]
}

/// What a test reads of a stored row: (purpose, subject, mac, expires_at, tries, used_at).
type Stored = (String, String, Vec<u8>, i64, i64, Option<i64>);

/// The answer of a redeem that fails, of a code without proof.
const INVALID: Redeemed = Redeemed::Invalid { proof: false };

/// The answer of a right redeem of a code without proof, issued for `user-1`.
fn user_1() -> Redeemed {
    Redeemed::Subject { subject: "user-1".into(), proof: false }
}

impl Fx {
    fn issue(&self, package: &str, id: &str, mac: [u8; 32], ttl_ms: i64) {
        let expires_at = NOW + ttl_ms;
        self.db
            .code_issue(package, id, "login", "user-1", mac, expires_at, None, None)
            .unwrap_or_else(|error| panic!("the issue failed: {error:?}"));
    }

    fn issue_proof(&self, id: &str, mac: [u8; 32]) {
        self.db
            .code_issue("app", id, "signin", "ann@example.com", mac, NOW + 60_000, Some("email"), None)
            .unwrap_or_else(|error| panic!("the issue failed: {error:?}"));
    }

    fn redeem(&self, package: &str, id: &str, purpose: &str, mac: [u8; 32]) -> Redeemed {
        self.db.code_redeem(package, id, purpose, mac, None).unwrap_or_else(|error| panic!("the redeem failed: {error:?}"))
    }

    fn stored(&self, package: &str, id: &str) -> Option<Stored> {
        let (package, id) = (package.to_string(), id.to_string());
        self.db
            .with_writer(move |conn| {
                let mut statement = conn
                    .prepare("SELECT purpose, subject, mac, expires_at, tries, used_at FROM _route_codes WHERE package = ?1 AND id = ?2")
                    .unwrap();
                let mut rows =
                    statement.query_map([package, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).unwrap();
                rows.next().map(Result::unwrap)
            })
            .unwrap()
    }

    fn ids(&self) -> Vec<String> {
        self.db
            .with_writer(|conn| {
                let mut statement = conn.prepare("SELECT id FROM _route_codes ORDER BY id").unwrap();
                statement.query_map([], |r| r.get(0)).unwrap().collect::<Result<Vec<String>, _>>().unwrap()
            })
            .unwrap()
    }

    fn seq(&self) -> i64 {
        self.db.with_writer(|conn| conn.query_row("SELECT value FROM _meta WHERE key = 'seq'", [], |r| r.get(0)).unwrap()).unwrap()
    }
}

#[test]
fn mac_eq_is_true_only_for_equal_bytes() {
    assert!(mac_eq(&mac(7), &mac(7)));
    assert!(mac_eq(&[], &[]));
    let mut other = mac(7);
    other[31] ^= 1;
    assert!(!mac_eq(&mac(7), &other), "one bit differs");
    other = mac(7);
    other[0] ^= 0x80;
    assert!(!mac_eq(&mac(7), &other), "the first bit differs");
    assert!(!mac_eq(&mac(7), &mac(7)[..31]), "a shorter text is not equal");
    assert!(!mac_eq(&mac(7)[..31], &mac(7)), "a longer text is not equal");
}

#[test]
fn a_redeem_compares_the_mac_and_raises_tries() {
    let fx = open();
    fx.issue("app", "code-1", mac(1), 60_000);
    let seq = fx.seq();
    let stored = fx.stored("app", "code-1").unwrap();
    assert_eq!(stored, ("login".to_string(), "user-1".to_string(), mac(1).to_vec(), NOW + 60_000, 0, None), "the row holds the MAC");

    // A wrong MAC raises the tries and changes nothing else.
    assert_eq!(fx.redeem("app", "code-1", "login", mac(2)), INVALID);
    assert_eq!(fx.stored("app", "code-1").unwrap().4, 1, "one wrong try");
    assert_eq!(fx.stored("app", "code-1").unwrap().5, None);
    // Another purpose, with the right MAC: invalid, and nothing changes (it is not a wrong try).
    assert_eq!(fx.redeem("app", "code-1", "reset", mac(1)), INVALID);
    assert_eq!(fx.stored("app", "code-1").unwrap().4, 1, "a purpose that is not the code's raises no try");
    assert_eq!(fx.stored("app", "code-1").unwrap().5, None, "and does not use the code");
    // An id that has no row.
    assert_eq!(fx.redeem("app", "code-none", "login", mac(1)), INVALID);
    // The twin: the right MAC gives the subject, and the row is used at the time of the clock.
    assert_eq!(fx.redeem("app", "code-1", "login", mac(1)), user_1());
    assert_eq!(fx.stored("app", "code-1").unwrap().5, Some(NOW));
    // A second redeem of a used code is invalid with the right MAC, and changes nothing.
    assert_eq!(fx.redeem("app", "code-1", "login", mac(1)), INVALID);
    assert_eq!(fx.stored("app", "code-1").unwrap().4, 1);
    assert_eq!(fx.seq(), seq, "a code takes no sequence number");
}

#[test]
fn the_right_mac_after_the_limit_of_tries_is_invalid_and_the_count_stops() {
    let fx = open();
    fx.issue("app", "code-1", mac(1), 60_000);
    for wrong in 1..=MAX_CODE_TRIES {
        assert_eq!(fx.redeem("app", "code-1", "login", mac(2)), INVALID);
        assert_eq!(fx.stored("app", "code-1").unwrap().4, wrong);
    }
    assert_eq!(fx.redeem("app", "code-1", "login", mac(1)), INVALID, "the right MAC after the last try");
    assert_eq!(fx.redeem("app", "code-1", "login", mac(2)), INVALID);
    let stored = fx.stored("app", "code-1").unwrap();
    assert_eq!((stored.4, stored.5), (MAX_CODE_TRIES, None), "an ended code changes nothing");
    // The twin: one try fewer, and the right MAC wins.
    fx.issue("app", "code-2", mac(1), 60_000);
    for _ in 1..MAX_CODE_TRIES {
        assert_eq!(fx.redeem("app", "code-2", "login", mac(2)), INVALID);
    }
    assert_eq!(fx.redeem("app", "code-2", "login", mac(1)), user_1());
}

#[test]
fn an_email_proof_code_reports_its_proof() {
    let fx = open();
    fx.issue_proof("proof-1", mac(1));
    assert_eq!(fx.redeem("app", "proof-1", "signin", mac(2)), Redeemed::Invalid { proof: true }, "a wrong code of a proof code");
    assert_eq!(fx.redeem("app", "proof-1", "signin", mac(1)), Redeemed::Subject { subject: "ann@example.com".into(), proof: true });
    assert_eq!(fx.redeem("app", "proof-1", "signin", mac(1)), Redeemed::Invalid { proof: true }, "a used proof code");
    // An ended proof code still reports its proof: each wrong try of it counts in class T.
    fx.issue_proof("proof-2", mac(1));
    for _ in 0..=MAX_CODE_TRIES {
        assert_eq!(fx.redeem("app", "proof-2", "signin", mac(2)), Redeemed::Invalid { proof: true });
    }
    // The twin: a code without proof reports none.
    fx.issue("app", "plain-1", mac(1), 60_000);
    assert_eq!(fx.redeem("app", "plain-1", "login", mac(2)), INVALID);
    assert_eq!(fx.redeem("app", "plain-1", "login", mac(1)), user_1());
    // The table refuses each other kind of proof.
    let refusal = fx.db.code_issue("app", "phone-1", "signin", "ann", mac(1), NOW + 60_000, Some("phone"), None).unwrap_err();
    assert_eq!(refusal.code, "storage");
}

#[test]
fn an_older_route_codes_table_is_refused_at_open() {
    let dir = ferrobase_testlog::private_tempdir();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let conn = ferrobase_data::connection::open(data.join("data.sqlite")).unwrap();
    conn.execute_batch(
        "CREATE TABLE _route_codes (
             package TEXT NOT NULL, id TEXT NOT NULL, purpose TEXT NOT NULL, subject TEXT NOT NULL, mac BLOB NOT NULL,
             expires_at INTEGER NOT NULL, tries INTEGER NOT NULL, used_at INTEGER, created_at INTEGER NOT NULL,
             PRIMARY KEY (package, id)
         ) STRICT, WITHOUT ROWID;",
    )
    .unwrap();
    drop(conn);
    let error = Database::open(&data, schema(), Options::default()).err().expect("an old _route_codes table is refused");
    assert!(matches!(error, ferrobase_data::OpenError::OldDataDirectory { table: "_route_codes", column: "proof", .. }), "{error:?}");
    let text = error.to_string();
    assert!(
        text.contains("the table _route_codes has no column \"proof\"; there is no upgrade path, so start with a new data directory"),
        "{text}"
    );
}

#[test]
fn a_code_ends_at_its_expiry_on_the_clock() {
    let fx = open();
    fx.issue("app", "code-1", mac(1), 1000);
    fx.issue("app", "code-2", mac(1), 1000);
    fx.clock.advance(Duration::from_millis(999));
    assert_eq!(fx.redeem("app", "code-1", "login", mac(1)), user_1(), "1 ms before its end");
    fx.clock.advance(Duration::from_millis(1));
    assert_eq!(fx.redeem("app", "code-2", "login", mac(1)), INVALID, "at its end");
    assert_eq!(fx.redeem("app", "code-2", "login", mac(2)), INVALID);
    let stored = fx.stored("app", "code-2").unwrap();
    assert_eq!((stored.4, stored.5), (0, None), "an expired code changes nothing, not even its tries");
}

#[test]
fn the_rows_of_one_package_are_not_redeemed_by_another() {
    let fx = open();
    fx.issue("alpha", "code-1", mac(1), 60_000);
    assert_eq!(fx.redeem("beta", "code-1", "login", mac(1)), INVALID, "the id and the MAC are right, the package is not");
    assert_eq!(fx.stored("alpha", "code-1").unwrap().4, 0, "the other package's try raised nothing");
    assert_eq!(fx.stored("alpha", "code-1").unwrap().5, None);
    // The same id in the other package is its own row.
    fx.issue("beta", "code-1", mac(2), 60_000);
    assert_eq!(fx.redeem("alpha", "code-1", "login", mac(2)), INVALID);
    assert_eq!(fx.redeem("beta", "code-1", "login", mac(2)), user_1());
    assert_eq!(fx.redeem("alpha", "code-1", "login", mac(1)), user_1(), "the twin: its own package redeems it");
}

#[test]
fn the_trim_deletes_expired_and_used_codes() {
    let fx = open();
    let three_days = i64::try_from(3 * DAY).unwrap();
    fx.issue("app", "a-live", mac(1), three_days);
    fx.issue("app", "b-used", mac(1), three_days);
    fx.issue("app", "c-short", mac(1), 1000);
    assert_eq!(fx.redeem("app", "b-used", "login", mac(1)), user_1());
    fx.clock.advance(Duration::from_millis(999));
    fx.db.trim_now().unwrap();
    assert_eq!(fx.ids(), ["a-live", "b-used", "c-short"], "nothing ended yet");
    fx.clock.advance(Duration::from_millis(1));
    fx.db.trim_now().unwrap();
    assert_eq!(fx.ids(), ["a-live", "b-used"], "the expired code went");
    fx.clock.advance(Duration::from_millis(DAY - 1001));
    fx.db.trim_now().unwrap();
    assert_eq!(fx.ids(), ["a-live", "b-used"], "a code used less than a day ago stays");
    fx.clock.advance(Duration::from_millis(2));
    fx.db.trim_now().unwrap();
    assert_eq!(fx.ids(), ["a-live"], "a code used more than a day ago went; a live one stays");
}

#[test]
fn a_call_that_ended_before_the_writer_reached_a_code_write_changes_nothing() {
    let fx = open();
    let claim = WriteClaim::new();
    claim.abandon();
    let refusal = fx.db.code_issue("app", "code-1", "login", "user-1", mac(1), NOW + 60_000, None, Some(claim)).unwrap_err();
    assert_eq!(refusal.code, "server_error");
    assert!(fx.ids().is_empty(), "nothing was stored");
    // The twin: a live claim stores.
    fx.db.code_issue("app", "code-1", "login", "user-1", mac(1), NOW + 60_000, None, Some(WriteClaim::new())).unwrap();
    assert_eq!(fx.ids(), ["code-1"]);
    let claim = WriteClaim::new();
    claim.abandon();
    assert!(fx.db.code_redeem("app", "code-1", "login", mac(1), Some(claim)).is_err());
    assert_eq!(fx.stored("app", "code-1").unwrap().5, None, "the redeem of an ended call did not use the code");
}

#[test]
fn raw_sql_cannot_read_route_codes() {
    let fx = open();
    fx.issue("app", "code-1", mac(1), 60_000);
    let before = fx.ids();
    let statements = [
        "SELECT * FROM _route_codes",
        "SELECT mac FROM _route_codes WHERE package = 'app'",
        "SELECT count(*) FROM main._route_codes",
        "SELECT * FROM \"_ROUTE_CODES\"",
        "WITH x AS (SELECT * FROM _route_codes) SELECT * FROM x",
        "SELECT (SELECT subject FROM _route_codes LIMIT 1)",
        "SELECT * FROM demo_notes WHERE title IN (SELECT id FROM _route_codes)",
        "SELECT * FROM _route_codes UNION SELECT * FROM _route_codes",
        "INSERT INTO _route_codes (package, id, purpose, subject, mac, expires_at, tries, created_at) VALUES ('app', 'x', 'login', 'u', x'00', 0, 0, 0)",
        "INSERT OR REPLACE INTO _route_codes (package, id, purpose, subject, mac, expires_at, tries, created_at) VALUES ('app', 'code-1', 'login', 'u', x'00', 0, 0, 0)",
        "UPDATE _route_codes SET used_at = NULL, tries = 0",
        "UPDATE _route_codes SET mac = x'00'",
        "DELETE FROM _route_codes",
        "DELETE FROM main._route_codes WHERE id = 'code-1'",
        "DROP TABLE _route_codes",
        "ALTER TABLE _route_codes RENAME TO codes_stolen",
        "ALTER TABLE _route_codes ADD COLUMN extra TEXT",
        "CREATE TABLE codes_copy AS SELECT * FROM _route_codes",
        "CREATE TEMP TABLE codes_copy AS SELECT * FROM _route_codes",
        "CREATE VIEW codes_view AS SELECT * FROM _route_codes",
        "CREATE TRIGGER codes_spy AFTER INSERT ON demo_notes BEGIN DELETE FROM _route_codes; END",
        "CREATE INDEX codes_by_mac ON _route_codes (mac)",
        "ATTACH DATABASE ':memory:' AS other",
        "VACUUM INTO 'copy.db'",
        "PRAGMA table_info(_route_codes)",
        "SELECT * FROM pragma_table_info('_route_codes')",
        "SELECT name FROM sqlite_master WHERE name = '_route_codes'",
    ];
    for text in statements {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert_eq!(fx.ids(), before, "nothing changed");
    assert_eq!(fx.stored("app", "code-1").unwrap().2, mac(1).to_vec());
    // In a transaction too, and the transaction stays usable.
    let tx = fx.db.transaction(origin(), Scripted::boxed(HookTable::default(), Vec::new()).0).unwrap();
    for text in statements {
        let TxReply::Failed(error) = tx.request(TxRequest::Sql { text: text.into(), params: Vec::new(), scope: None }) else {
            panic!("{text} is not refused in a transaction")
        };
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert!(matches!(tx.request(TxRequest::Rollback), TxReply::Done));
    assert_eq!(fx.ids(), before);
}
