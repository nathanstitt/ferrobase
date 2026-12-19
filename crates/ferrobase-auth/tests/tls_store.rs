//! The sealed private tables of TLS, `_tls_certs` and `_acme_accounts` (Task 2 of part 1e-8): the seal of each value, its
//! binding to its row, the guard, and the logs. No test sleeps, polls with a deadline or uses random input.
use data_encoding::{BASE64, BASE64URL_NOPAD, HEXLOWER};
use ferrobase_auth::{
    schema::PRIVATE_TABLES,
    secrets::WRAPPED,
    test_support::{SettingsPatch, TestAuth},
    tls_store::{
        StoredName, delete_cert, delete_name, load_account, load_certs, load_name, load_names, save_account, save_cert as save_cert_of,
        save_name,
    },
};
use ferrobase_data::{Origin, WriteError};

/// Stores a certificate that `DIRECTORY` issued.
fn save_cert(
    auth: &ferrobase_auth::service::Auth,
    name: &str,
    chain: &str,
    key: &[u8],
    not_after_ms: i64,
) -> ferrobase_auth::error::AuthResult<()> {
    save_cert_of(auth, name, DIRECTORY, chain, key, not_after_ms)
}

/// The directory that issued a certificate is stored with it, and a save replaces it; an empty directory is refused.
#[tokio::test]
async fn a_certificate_keeps_the_directory_that_issued_it() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    save_cert_of(store, "a.example", DIRECTORY, CHAIN, KEY, 1_000).expect("saved");
    assert_eq!(load_certs(store).expect("loaded").0[0].directory, DIRECTORY);
    save_cert_of(store, "a.example", OTHER_DIRECTORY, CHAIN, KEY, 1_000).expect("replaced");
    assert_eq!(load_certs(store).expect("loaded").0[0].directory, OTHER_DIRECTORY);
    assert!(save_cert_of(store, "a.example", "", CHAIN, KEY, 1_000).is_err(), "an empty directory is refused");
}

const CHAIN: &str = "-----BEGIN CERTIFICATE-----\nfb-marker-tls-chain-5d11\n-----END CERTIFICATE-----\n";
/// A fixed key of the tests: 48 bytes that no other value holds.
const KEY: &[u8] = b"fb-marker-tls-key-8e42-fb-marker-tls-key-8e42-xx";
const DIRECTORY: &str = "https://acme.example/directory";
const OTHER_DIRECTORY: &str = "https://other.example/directory";
const CREDS: &str = r#"{"id":"fb-marker-acme-account-3a90","key_pkcs8":"fb-marker-acme-creds-3a90"}"#;

fn has_window(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn key_column(auth: &TestAuth, name: &'static str) -> Vec<u8> {
    auth.database()
        .auth_read(move |conn| conn.query_row("SELECT key FROM _tls_certs WHERE name = ?1", [name], |row| row.get(0)))
        .expect("the key column")
}

fn origin() -> Origin {
    Origin { request_id: "tls".to_string(), caller: None, depth: 0, chain: Vec::new(), mark: None }
}

/// S1: a certificate round trips; its key is sealed in the row; a second save of the name replaces the first.
#[tokio::test]
async fn a_certificate_round_trips_sealed() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    let (none, bad) = load_certs(store).expect("an empty table");
    assert!(none.is_empty() && bad.is_empty());

    save_cert(store, "a.example", CHAIN, KEY, 1_000).expect("saved");
    let (found, bad) = load_certs(store).expect("loaded");
    assert!(bad.is_empty(), "{bad:?}");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "a.example");
    assert_eq!(found[0].chain_pem, CHAIN);
    assert_eq!(found[0].key_der.as_slice(), KEY);
    assert_eq!(found[0].not_after_ms, 1_000);

    let raw = key_column(&auth, "a.example");
    assert!(!has_window(&raw, KEY), "the key is stored in clear");
    assert!(!has_window(&raw, b"fb-marker-tls-key"), "a part of the key is stored in clear");

    save_cert(store, "a.example", CHAIN, b"fb-marker-second-key", 2_000).expect("replaced");
    let (found, _) = load_certs(store).expect("loaded");
    assert_eq!(found.len(), 1, "a second save replaces the row");
    assert_eq!((found[0].key_der.as_slice(), found[0].not_after_ms), (&b"fb-marker-second-key"[..], 2_000));
}

/// S2: a sealed key cannot move to another name: the row does not open, is named in the second list, and gives one log
/// line with a code and no name.
#[tokio::test]
async fn a_key_cannot_move_to_another_name() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    save_cert(store, "a.example", CHAIN, KEY, 1_000).expect("a");
    save_cert(store, "b.example", CHAIN, b"fb-marker-b-key", 2_000).expect("b");
    let (found, bad) = load_certs(store).expect("loaded");
    assert_eq!((found.len(), bad.len()), (2, 0), "the twin: both open before the copy");

    auth.database()
        .system_write(Vec::new(), |tx| {
            tx.execute("UPDATE _tls_certs SET key = (SELECT key FROM _tls_certs WHERE name = 'a.example') WHERE name = 'b.example'", [])?;
            Ok::<(), WriteError>(())
        })
        .expect("the copy");
    let (captured, loaded) = ferrobase_testlog::capture(|| load_certs(store));
    let (found, bad) = loaded.expect("loaded");
    assert_eq!(found.iter().map(|cert| cert.name.as_str()).collect::<Vec<_>>(), ["a.example"]);
    assert_eq!(bad, ["b.example"]);
    let lines = captured.events_named("tls_row_does_not_open");
    assert_eq!(lines.len(), 1, "{:?}", captured.events);
    assert_eq!(lines[0].level, tracing::Level::WARN);
    assert_eq!(lines[0].field("code"), Some("storage"));
    assert!(!format!("{:?}", lines[0]).contains("b.example"), "the name is in the line");
}

/// S3: the credentials of an account round trip sealed; another directory has none; a copy to another directory does not
/// open.
#[tokio::test]
async fn an_account_round_trips_sealed() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    assert!(load_account(store, DIRECTORY).expect("no row").is_none());
    save_account(store, DIRECTORY, CREDS).expect("saved");
    assert_eq!(load_account(store, DIRECTORY).expect("loaded").as_deref().map(String::as_str), Some(CREDS));
    assert!(load_account(store, OTHER_DIRECTORY).expect("no row").is_none());

    let raw: Vec<u8> = auth
        .database()
        .auth_read(|conn| conn.query_row("SELECT credentials FROM _acme_accounts", [], |row| row.get(0)))
        .expect("the column");
    assert!(!has_window(&raw, CREDS.as_bytes()) && !has_window(&raw, b"fb-marker-acme-creds"), "the credentials are in clear");

    save_account(store, DIRECTORY, "{\"id\":\"fb-marker-second\"}").expect("replaced");
    assert_eq!(load_account(store, DIRECTORY).expect("loaded").as_deref().map(String::as_str), Some("{\"id\":\"fb-marker-second\"}"));

    auth.database()
        .system_write(Vec::new(), |tx| {
            tx.execute(
                "INSERT INTO _acme_accounts (directory, credentials, updated_at) \
                 SELECT 'https://other.example/directory', credentials, updated_at FROM _acme_accounts",
                [],
            )?;
            Ok::<(), WriteError>(())
        })
        .expect("the copy");
    let refused = load_account(store, OTHER_DIRECTORY).expect_err("a moved row does not open");
    assert_eq!(refused.code, "storage");
    assert!(!refused.message.contains(OTHER_DIRECTORY) && !refused.message.contains("marker"), "{}", refused.message);
}

/// S4: raw SQL of server code cannot read either table; a public table reads.
#[tokio::test]
async fn server_code_cannot_read_the_tables() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    save_cert(auth.auth(), "a.example", CHAIN, KEY, 1_000).expect("a");
    save_account(auth.auth(), DIRECTORY, CREDS).expect("an account");
    let reads = [
        ("_tls_certs", ["SELECT * FROM _tls_certs", "SELECT * FROM _TLS_CERTS"]),
        ("_acme_accounts", ["SELECT * FROM _acme_accounts", "SELECT * FROM _ACME_ACCOUNTS"]),
    ];
    for (table, statements) in reads {
        assert!(PRIVATE_TABLES.contains(&table), "{table} is not private");
        for sql in statements {
            let refused = auth.database().sql(origin(), sql, &[]).expect_err(sql);
            assert!(refused.message.to_lowercase().contains(table), "{sql}: {}", refused.message);
        }
    }
    assert!(auth.database().sql(origin(), "SELECT count(*) FROM users", &[]).is_ok(), "the twin: a public table reads");
}

/// S5: no log line and no `Debug` text holds the key (hex, base64), the credentials or the chain.
#[tokio::test]
async fn no_value_in_a_log_or_debug() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    let (captured, found) = ferrobase_testlog::capture(|| {
        save_cert(store, "a.example", CHAIN, KEY, 1_000).expect("saved");
        save_account(store, DIRECTORY, CREDS).expect("saved");
        let found = load_certs(store).expect("loaded");
        let _ = load_account(store, DIRECTORY).expect("loaded");
        found
    });
    assert_eq!(captured.events_named("tls_certificate_stored").len(), 1);
    assert_eq!(captured.events_named("acme_account_stored").len(), 1);
    let (stored, _) = found;
    let debug = format!("{:?}", stored[0]);
    let lines: Vec<String> = captured.events.iter().map(|event| format!("{event:?}")).collect();
    let secrets = [
        HEXLOWER.encode(KEY),
        BASE64.encode(KEY),
        BASE64URL_NOPAD.encode(KEY),
        String::from_utf8_lossy(KEY).into_owned(),
        CREDS.to_string(),
        "fb-marker-tls-chain".to_string(),
    ];
    for secret in &secrets {
        assert!(!debug.contains(secret.as_str()), "Debug holds {secret}");
        assert!(lines.iter().all(|line| !line.contains(secret.as_str())), "a line holds {secret}: {lines:?}");
    }
    assert!(debug.contains("a.example"), "{debug}");
    assert!(!debug.contains(&format!("{:?}", KEY.to_vec())), "Debug holds the key bytes");
}

/// A storage fault keeps its cause in the message (a table that is gone says so), and the message holds no value.
#[tokio::test]
async fn a_storage_fault_keeps_its_cause_and_no_value() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    auth.database()
        .system_write(Vec::new(), |tx| {
            tx.execute("DROP TABLE _tls_certs", [])?;
            tx.execute("DROP TABLE _acme_accounts", [])?;
            Ok::<(), WriteError>(())
        })
        .expect("the tables go");
    let faults = [
        save_cert(store, "a.example", CHAIN, KEY, 1).expect_err("no table"),
        save_account(store, DIRECTORY, CREDS).expect_err("no table"),
        load_certs(store).expect_err("no table"),
        load_account(store, DIRECTORY).expect_err("no table"),
    ];
    for fault in faults {
        assert_eq!(fault.code, "storage");
        assert!(fault.message.contains("no such table"), "the cause is lost: {}", fault.message);
        for secret in ["fb-marker", "a.example", DIRECTORY] {
            assert!(!fault.message.contains(secret), "the message holds {secret}: {}", fault.message);
        }
    }
}

/// An empty name, an empty chain, an empty key, a key over 16 KiB, an empty directory, empty credentials and credentials
/// over 64 KiB are refused.
#[tokio::test]
async fn bad_input_is_refused() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    let big_key = vec![1_u8; 16 * 1024 + 1];
    let big_creds = "x".repeat(64 * 1024 + 1);
    let results = [
        save_cert(store, "", CHAIN, KEY, 1),
        save_cert(store, "a.example", "", KEY, 1),
        save_cert(store, "a.example", CHAIN, &big_key, 1),
        save_account(store, "", CREDS),
        save_account(store, DIRECTORY, &big_creds),
        save_cert(store, "a.example", CHAIN, b"", 1),
        save_account(store, DIRECTORY, ""),
    ];
    for result in results {
        assert_eq!(result.expect_err("refused").code, "invalid_request");
    }
    assert!(load_certs(store).expect("loaded").0.is_empty());
    assert!(load_account(store, DIRECTORY).expect("no row").is_none());
    save_cert(store, "a.example", CHAIN, &big_key[..16 * 1024], 1).expect("the twin: 16 KiB passes");
}

/// The two tables are in the wrapped list with the label of TLS.
#[test]
fn the_tables_are_wrapped_with_the_tls_label() {
    for (table, key, value) in [("_tls_certs", "name", "key"), ("_acme_accounts", "directory", "credentials")] {
        let row = WRAPPED.iter().find(|wrapped| wrapped.table == table).expect(table);
        assert_eq!((row.key_column, row.value_column, row.label.text()), (key, value, "ferrobase/1/wrap/tls"));
        assert!(row.bound_columns.is_empty());
    }
    // `_tls_names` holds no secret (mail-1a ruling 17): it is private, and not wrapped.
    assert!(PRIVATE_TABLES.contains(&"_tls_names"));
    assert!(!WRAPPED.iter().any(|wrapped| wrapped.table == "_tls_names"));
}

/// `_tls_names` (mail-1a ruling 17): a row round trips in the order of the names, a second row of a name is refused, a
/// delete removes one row (and a delete of no row is no error), and bad input is refused.
#[tokio::test]
async fn a_name_round_trips() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    save_name(store, "b.test", "fbtest", 2).expect("b");
    save_name(store, "a.test", "mail", 1).expect("a");
    let stored = load_names(store).expect("loaded");
    let expected = [
        StoredName { name: "a.test".into(), package: "mail".into(), added_at_ms: 1 },
        StoredName { name: "b.test".into(), package: "fbtest".into(), added_at_ms: 2 },
    ];
    assert_eq!(stored, expected);
    assert_eq!(save_name(store, "a.test", "other", 3).expect_err("a second row").code, "storage");
    assert_eq!(load_names(store).expect("loaded"), expected, "the owner does not change");
    assert_eq!(load_name(store, "b.test").expect("read"), Some(expected[1].clone()), "one row by its name");
    assert_eq!(load_name(store, "none.test").expect("read"), None, "no row");

    delete_name(store, "a.test").expect("deleted");
    delete_name(store, "none.test").expect("no row is no error");
    assert_eq!(load_names(store).expect("loaded"), expected[1..]);

    for result in [save_name(store, "", "fbtest", 1), save_name(store, "c.test", "", 1)] {
        assert_eq!(result.expect_err("refused").code, "invalid_request");
    }
    assert_eq!(load_names(store).expect("loaded").len(), 1);
}

/// Raw SQL of server code cannot read `_tls_names`.
#[tokio::test]
async fn server_code_cannot_read_the_names() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    save_name(auth.auth(), "a.test", "fbtest", 1).expect("a name");
    for sql in ["SELECT * FROM _tls_names", "SELECT * FROM _TLS_NAMES"] {
        let refused = auth.database().sql(origin(), sql, &[]).expect_err(sql);
        assert!(refused.message.to_lowercase().contains("_tls_names"), "{sql}: {}", refused.message);
    }
    assert_eq!(load_names(auth.auth()).expect("the auth scope reads it").len(), 1);
}

/// `delete_cert` removes the certificate of one name (the release of a name); the other row stays, and a delete of no
/// row is no error.
#[tokio::test]
async fn a_certificate_is_deleted() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let store = auth.auth();
    save_cert(store, "a.example", CHAIN, KEY, 1_000).expect("a");
    save_cert(store, "b.example", CHAIN, KEY, 1_000).expect("b");
    delete_cert(store, "b.example").expect("deleted");
    delete_cert(store, "none.example").expect("no row is no error");
    let names: Vec<String> = load_certs(store).expect("loaded").0.into_iter().map(|cert| cert.name).collect();
    assert_eq!(names, ["a.example"]);
}
