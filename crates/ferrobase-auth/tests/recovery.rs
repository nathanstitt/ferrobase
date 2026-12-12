//! Recovery codes (spec 18; plan Task 24): 10 codes `N-XXXXX-XXXXX`, each stored as an Argon2id hash with its own salt;
//! a check runs exactly one hash, whatever the input; a code works one time; a new set replaces the old one.
use std::collections::BTreeSet;

use ferrobase_auth::{
    recovery,
    test_support::{SettingsPatch, TestAuth, TestUser},
};
use ferrobase_data::{UserId, WriteError};

/// The Crockford base 32 alphabet of the code characters (spec 18).
const CROCKFORD: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn id(user: &TestUser) -> UserId {
    UserId::from(user.id.clone())
}

/// The rows of `_recovery_codes` of `user`: the index, the hash, the time of the use.
fn rows(auth: &TestAuth, user: &TestUser) -> Vec<(i64, String, Option<i64>)> {
    let user = user.id.clone();
    auth.database()
        .auth_read(move |conn| {
            conn.prepare("SELECT idx, hash, used_at FROM _recovery_codes WHERE user = ?1 ORDER BY idx")?
                .query_map([user], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect()
        })
        .expect("the rows")
}

/// True when `code` has the form `N-XXXXX-XXXXX` with Crockford characters.
fn well_formed(code: &str) -> bool {
    let parts: Vec<&str> = code.split('-').collect();
    parts.len() == 3
        && parts[0].len() == 1
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && parts[1..].iter().all(|part| part.len() == 5 && part.chars().all(|c| CROCKFORD.contains(c)))
}

/// Spec 18 and 28 `recovery_storage`: 10 codes, one for each index; each hash is an Argon2id PHC text with its own
/// salt; no file of the data directory holds the text of a code.
#[tokio::test]
async fn recovery_storage() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let codes = recovery::make_set(auth.auth(), &id(&user)).await.expect("a set");
    assert_eq!(codes.len(), 10, "{codes:?}");
    assert!(codes.iter().all(|code| well_formed(code)), "{codes:?}");
    let indexes: BTreeSet<char> = codes.iter().filter_map(|code| code.chars().next()).collect();
    assert_eq!(indexes.len(), 10, "one code for each index: {codes:?}");
    let stored = rows(&auth, &user);
    assert_eq!(stored.len(), 10);
    let mut salts = BTreeSet::new();
    for (_, hash, used_at) in &stored {
        assert!(hash.starts_with("$argon2id$"), "{hash}");
        assert_eq!(*used_at, None);
        let salt = hash.split('$').nth(4).expect("a salt").to_string();
        salts.insert(salt);
    }
    assert_eq!(salts.len(), 10, "each code has its own salt");
    assert_eq!(recovery::left(auth.auth(), &id(&user)).expect("a count"), 10);
    let mut checked = 0;
    for entry in std::fs::read_dir(auth.data_dir()).expect("the data directory") {
        let path = entry.expect("an entry").path();
        if !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path).expect("a file");
        checked += 1;
        for code in &codes {
            let body = code.replace('-', "");
            for text in [code.as_str(), &body[1..]] {
                assert!(!bytes.windows(text.len()).any(|window| window == text.as_bytes()), "{} holds a code", path.display());
            }
        }
    }
    assert!(checked > 0, "the data directory has files");
}

/// Spec 18 and 28 `recovery_hashes_one_code`: one check runs exactly one hash for a correct code, a wrong code, an
/// index with no row, a used code, an input with no index digit, and an empty input. Only the correct code passes.
#[tokio::test]
async fn recovery_hashes_one_code() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let codes = recovery::make_set(auth.auth(), &id(&user)).await.expect("a set");
    let (correct, other) = (codes[0].clone(), codes[1].clone());
    let index = |code: &str| code.chars().next().expect("an index");
    // A wrong code: the index of `correct`, the characters of `other`.
    let wrong = format!("{}{}", index(&correct), &other[1..]);
    // An index with no row: the row of `other` is deleted.
    let gone = index(&other).to_digit(10).map(i64::from).expect("a digit");
    let user_id = user.id.clone();
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute("DELETE FROM _recovery_codes WHERE user = ?1 AND idx = ?2", rusqlite::params![user_id, gone])?;
            Ok::<(), WriteError>(())
        })
        .expect("one row less");
    let cases: [(&str, &str, bool); 6] = [
        ("a correct code", &correct, true),
        ("a wrong code", &wrong, false),
        ("an index with no row", &other, false),
        ("a used code", &correct, false),
        ("no index digit", &correct[2..], false),
        ("an empty input", "", false),
    ];
    for (name, input, expected) in cases {
        let before = auth.auth().hasher().hashes_run();
        let passed = recovery::use_code(auth.auth(), &id(&user), input).await.expect("a check");
        assert_eq!(auth.auth().hasher().hashes_run() - before, 1, "{name}: one hash");
        assert_eq!(passed, expected, "{name}");
    }
}

/// Spec 18 and 28 `recovery_one_use` (the unit part): a code passes one time; the count of the codes left goes down.
#[tokio::test]
async fn recovery_one_use() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let codes = recovery::make_set(auth.auth(), &id(&user)).await.expect("a set");
    assert!(recovery::use_code(auth.auth(), &id(&user), &codes[4]).await.expect("a check"), "the first use");
    assert!(!recovery::use_code(auth.auth(), &id(&user), &codes[4]).await.expect("a check"), "the second use");
    assert_eq!(recovery::left(auth.auth(), &id(&user)).expect("a count"), 9);
    let used: Vec<_> = rows(&auth, &user).into_iter().filter(|(_, _, used_at)| used_at.is_some()).collect();
    assert_eq!(used.len(), 1, "{used:?}");
    let other = auth.make_user("member").await;
    assert!(!recovery::use_code(auth.auth(), &id(&other), &codes[5]).await.expect("a check"), "a code of another user");
    assert!(recovery::use_code(auth.auth(), &id(&user), &codes[5]).await.expect("a check"), "the positive control");
}

/// Spec 18 `recovery_input_forms`: the input is made upper case, and `-` and spaces are removed, so `3-abcde-fghjk`,
/// `3ABCDEFGHJK` and `3 abcde fghjk` are one code. The row of the index 3 holds the hash of `ABCDEFGHJK`; it is put back
/// unused before each form.
#[tokio::test]
async fn recovery_input_forms() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    recovery::make_set(auth.auth(), &id(&user)).await.expect("a set");
    let hash = auth.auth().hasher().hash("ABCDEFGHJK").await.expect("a hash");
    for form in ["3-abcde-fghjk", "3ABCDEFGHJK", "3 abcde fghjk"] {
        let (user_id, hash) = (user.id.clone(), hash.clone());
        auth.database()
            .system_write(Vec::new(), move |tx| {
                tx.execute(
                    "UPDATE _recovery_codes SET hash = ?1, used_at = NULL WHERE user = ?2 AND idx = 3",
                    rusqlite::params![hash, user_id],
                )?;
                Ok::<(), WriteError>(())
            })
            .expect("the known code");
        assert!(recovery::use_code(auth.auth(), &id(&user), form).await.expect("a check"), "{form}");
    }
    let (user_id, hash) = (user.id.clone(), hash.clone());
    auth.database()
        .system_write(Vec::new(), move |tx| {
            tx.execute(
                "UPDATE _recovery_codes SET hash = ?1, used_at = NULL WHERE user = ?2 AND idx = 3",
                rusqlite::params![hash, user_id],
            )?;
            Ok::<(), WriteError>(())
        })
        .expect("the known code");
    for wrong in ["3-abcde-fghjx", "4-abcde-fghjk", "3-abcde_fghjk"] {
        assert!(!recovery::use_code(auth.auth(), &id(&user), wrong).await.expect("a check"), "{wrong}");
    }
}

/// Spec 18 `new_set_replaces`: a new set runs 10 hashes and replaces the old set: each old code fails, and a new code
/// passes.
#[tokio::test]
async fn new_set_replaces() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let old = recovery::make_set(auth.auth(), &id(&user)).await.expect("a set");
    let before = auth.auth().hasher().hashes_run();
    let new = recovery::make_set(auth.auth(), &id(&user)).await.expect("a set");
    assert_eq!(auth.auth().hasher().hashes_run() - before, 10, "10 hashes");
    assert_eq!(rows(&auth, &user).len(), 10, "one set");
    for code in &old {
        if new.contains(code) {
            continue;
        }
        assert!(!recovery::use_code(auth.auth(), &id(&user), code).await.expect("a check"), "the old code {code}");
    }
    assert!(recovery::use_code(auth.auth(), &id(&user), &new[0]).await.expect("a check"), "a new code");
}
