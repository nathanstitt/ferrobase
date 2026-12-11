//! Passwords and sign-in names (spec 5.3, 13): the Argon2id hash and its PHC text, NFKC before the hash, the rehash,
//! the dummy hash, the bounded queue, the password rules, the check of an imported hash, the normal form of a name and
//! the name rules. No test waits on time: the queue test holds each hash at a gate that the test opens.
use std::sync::{Arc, Condvar, Mutex};

use argon2::{Algorithm, Argon2, Params, PasswordHasher, Version};
use data_encoding::BASE64_NOPAD;
use ferrobase_auth::{
    AuthError,
    names::{email, normal, username},
    password::{Hasher, MAX_PASSWORD_BYTES, UserNames, Verified, common_passwords},
    secrets::EnvValues,
    settings::{AuthSettings, Sources},
};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

/// The settings with the given flags.
fn settings_with(flags: &[(&str, &str)]) -> AuthSettings {
    let mut all = vec![("http.publicUrl".to_string(), "https://app.example.test".to_string())];
    all.extend(flags.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())));
    let sources = Sources { flags: all, env: EnvValues::new(Default::default(), Default::default()), package_json: Value::Null };
    AuthSettings::load(&sources).expect("settings")
}

fn hasher() -> Hasher {
    Hasher::new(&settings_with(&[])).expect("a hasher")
}

fn code(result: Result<impl std::fmt::Debug, AuthError>) -> &'static str {
    result.expect_err("an error").code
}

/// The parts of a PHC text: (algorithm, version, parameters, salt bytes, hash bytes).
fn phc_parts(phc: &str) -> (String, String, String, Vec<u8>, Vec<u8>) {
    let parts: Vec<&str> = phc.split('$').collect();
    assert_eq!(parts.len(), 6, "{phc}");
    assert_eq!(parts[0], "");
    let decode = |text: &str| BASE64_NOPAD.decode(text.as_bytes()).unwrap_or_else(|error| panic!("{text}: {error}"));
    (parts[1].to_string(), parts[2].to_string(), parts[3].to_string(), decode(parts[4]), decode(parts[5]))
}

/// Spec 13: Argon2id, version 0x13, 19 MiB, 2 iterations, 1 lane, a salt of 16 bytes, an output of 32 bytes; a new
/// salt for each hash. The three parameters come from the settings.
#[tokio::test]
async fn phc_has_the_parameters() {
    let hasher = hasher();
    let first = hasher.hash("correct horse battery staple").await.expect("a hash");
    let (algorithm, version, params, salt, hash) = phc_parts(&first);
    assert_eq!((algorithm.as_str(), version.as_str(), params.as_str()), ("argon2id", "v=19", "m=19456,t=2,p=1"));
    assert_eq!((salt.len(), hash.len()), (16, 32));
    let second = hasher.hash("correct horse battery staple").await.expect("a hash");
    assert_ne!(phc_parts(&second).3, salt, "each hash has its own salt");
    // The parameters follow the settings.
    let other =
        Hasher::new(&settings_with(&[("auth.argon2.memoryKiB", "20000"), ("auth.argon2.iterations", "3"), ("auth.argon2.lanes", "2")]))
            .expect("a hasher");
    let (_, _, params, _, _) = phc_parts(&other.hash("correct horse battery staple").await.expect("a hash"));
    assert_eq!(params, "m=20000,t=3,p=2");
}

#[tokio::test]
async fn verify_right_and_wrong() {
    let hasher = hasher();
    let phc = hasher.hash("correct horse battery staple").await.expect("a hash");
    assert_eq!(hasher.verify("correct horse battery staple", Some(&phc)).await.expect("verify"), Verified::Right { rehash: false });
    for wrong in ["correct horse battery stapl", "Correct horse battery staple", "correct horse battery staple ", ""] {
        assert_eq!(hasher.verify(wrong, Some(&phc)).await.expect("verify"), Verified::Wrong, "{wrong:?}");
    }
}

/// Spec 13: the server makes the password NFKC before the hash; it does not change the case and removes nothing.
#[tokio::test]
async fn nfkc_before_hash() {
    let hasher = hasher();
    // U+FB01 (the ligature fi) and a full-width A are the same password as "fi" and "A".
    let phc = hasher.hash("\u{FB01}xture \u{FF21}pple pie!").await.expect("a hash");
    assert_eq!(hasher.verify("fixture Apple pie!", Some(&phc)).await.expect("verify"), Verified::Right { rehash: false });
    assert_eq!(hasher.verify("\u{FB01}xture \u{FF21}pple pie!", Some(&phc)).await.expect("verify"), Verified::Right { rehash: false });
    // Not the case, not the spaces.
    assert_eq!(hasher.verify("fixture apple pie!", Some(&phc)).await.expect("verify"), Verified::Wrong);
    assert_eq!(hasher.verify(" fixture Apple pie!", Some(&phc)).await.expect("verify"), Verified::Wrong);
}

/// Spec 13: after a correct password, a stored text with other parameters than the settings asks for a rehash.
#[tokio::test]
async fn rehash_when_parameters_differ() {
    let old = Hasher::new(&settings_with(&[("auth.argon2.iterations", "3")])).expect("a hasher");
    let phc = old.hash("correct horse battery staple").await.expect("a hash");
    let current = hasher();
    assert_eq!(current.verify("correct horse battery staple", Some(&phc)).await.expect("verify"), Verified::Right { rehash: true });
    assert_eq!(current.verify("a wrong password here", Some(&phc)).await.expect("verify"), Verified::Wrong, "no rehash for a wrong one");
    // The positive control: a text with the current parameters.
    let fresh = current.hash("correct horse battery staple").await.expect("a hash");
    assert_eq!(current.verify("correct horse battery staple", Some(&fresh)).await.expect("verify"), Verified::Right { rehash: false });
    // An output of another length asks for a rehash too.
    let params = Params::new(19456, 2, 1, Some(64)).expect("params");
    let long = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_with_salt(b"correct horse battery staple", b"sixteen-byte-slt")
        .expect("a hash")
        .to_string();
    assert_eq!(current.verify("correct horse battery staple", Some(&long)).await.expect("verify"), Verified::Right { rehash: true });
}

/// Spec 14.1: no stored hash runs the dummy hash, so each check runs exactly one hash, and gives `Wrong`.
#[tokio::test]
async fn dummy_for_none() {
    let hasher = hasher();
    let before = hasher.hashes_run();
    assert_eq!(hasher.verify("correct horse battery staple", None).await.expect("verify"), Verified::Wrong);
    assert_eq!(hasher.hashes_run(), before + 1);
    // The positive control: a check with a stored hash also runs exactly one.
    let phc = hasher.hash("correct horse battery staple").await.expect("a hash");
    let before = hasher.hashes_run();
    hasher.verify("correct horse battery staple", Some(&phc)).await.expect("verify");
    assert_eq!(hasher.hashes_run(), before + 1);
}

/// A gate inside the hash function: each hash says that it started, then waits until the test opens the gate.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock().expect("lock");
        while !*open {
            open = self.opened.wait(open).expect("wait");
        }
    }

    fn open(&self) {
        *self.open.lock().expect("lock") = true;
        self.opened.notify_all();
    }
}

/// Spec 13 and spec 28 `hash_queue_bound`: 40 calls at once: 2 hashes run, 32 wait, the other 6 get `busy` with
/// `retryAfter: 2` at once; when the gate opens, the 34 end.
#[tokio::test]
async fn hash_queue_bound() {
    let gate = Arc::new(Gate::default());
    let (started_tx, mut started) = tokio::sync::mpsc::unbounded_channel();
    let hook = {
        let gate = gate.clone();
        Arc::new(move || {
            let _ = started_tx.send(());
            gate.wait();
        })
    };
    let hasher = Arc::new(hasher().with_gate(hook));
    let before = hasher.hashes_run();
    let (done_tx, mut done) = tokio::sync::mpsc::unbounded_channel();
    for n in 0..40 {
        let hasher = hasher.clone();
        let done_tx = done_tx.clone();
        tokio::spawn(async move {
            let _ = done_tx.send(hasher.hash(&format!("password number {n:02}")).await);
        });
    }
    drop(done_tx);
    // The 6 that find the queue full end at once; the 34 others cannot end while the gate is shut.
    for _ in 0..6 {
        let error = done.recv().await.expect("an answer").expect_err("busy");
        assert_eq!((error.code, error.status, error.retry_after), ("busy", 503, Some(2)), "{error}");
    }
    for _ in 0..2 {
        started.recv().await.expect("a hash starts");
    }
    assert_eq!((hasher.running(), hasher.waiting()), (2, 32));
    assert!(done.try_recv().is_err(), "no admitted call ended while the gate is shut");
    gate.open();
    let mut ended = 0;
    while let Some(result) = done.recv().await {
        result.expect("an admitted call ends with its hash");
        ended += 1;
    }
    assert_eq!(ended, 34);
    assert_eq!(hasher.hashes_run(), before + 34);
    assert_eq!((hasher.running(), hasher.waiting()), (0, 0));
    // The positive control: with the queue empty, a call passes.
    hasher.hash("one more password").await.expect("a hash");
}

fn weak(hasher: &Hasher, password: &str, user: &UserNames<'_>) -> String {
    let error = hasher.check_rules(password, user).expect_err(password);
    assert_eq!((error.code, error.status), ("weak_password", 422), "{error}");
    assert!(!error.message.contains(password) || password.trim().is_empty(), "the message quotes the password: {error}");
    error.message
}

/// Spec 13, the rules: at least 12 characters, at most 256 bytes, not in the common list (in lower case), not the
/// user's email, username or name. No composition rule.
#[test]
fn password_rules() {
    let hasher = hasher();
    let user = UserNames { email: Some("alice.wonder@example.test"), username: Some("alice_w"), name: "Alice in Wonderland" };
    assert!(weak(&hasher, "elevenchars", &user).contains("12"));
    assert!(weak(&hasher, &"x".repeat(MAX_PASSWORD_BYTES + 1), &user).contains("256"));
    // 86 three-byte characters are 258 bytes and 86 characters.
    assert!(weak(&hasher, &"\u{20AC}".repeat(86), &user).contains("256"));
    // The list: its entries of 12 characters or more, in any case (ruling after Task 8: the larger list).
    for listed in ["Password1234!", "PASSWORD1234!", "qwerty123456", "1QAZ2WSX3EDC", "FinalFantasy", "unbelievable", "Masturbation"] {
        assert!(weak(&hasher, listed, &user).contains("common"), "{listed}");
    }
    // The names of the user, in their normal form.
    for name in ["alice.wonder@example.test", " ALICE.WONDER@EXAMPLE.TEST ", "Alice in Wonderland", "alice in wonderland"] {
        assert!(weak(&hasher, name, &user).contains("your"), "{name}");
    }
    let short = UserNames { email: None, username: Some("alice_wonderland"), name: "" };
    assert!(weak(&hasher, "Alice_Wonderland", &short).contains("username"));
    // The positive controls.
    for good in ["            ", "elevenchars!", &"x".repeat(MAX_PASSWORD_BYTES), "unbelievable1", "correct horse battery staple"] {
        hasher.check_rules(good, &user).unwrap_or_else(|error| panic!("{good:?}: {error}"));
    }
    assert_eq!(MAX_PASSWORD_BYTES, 256);
    // The minimum is a setting; with 8, the list's short entries count.
    let eight = Hasher::new(&settings_with(&[("auth.passwordMinLength", "8")])).expect("a hasher");
    assert!(weak(&eight, "Password", &user).contains("common"));
    eight.check_rules("pass word", &user).expect("9 characters, not in the list");
    assert!(weak(&eight, "seven77", &user).contains('8'));
}

/// The common list is embedded, in the normal form (NFKC, lower case), sorted by bytes, with no repeated entry. It has
/// the 100 000 most common passwords and each longer entry of the top million (ruling after Task 8).
#[test]
fn common_list_is_loaded() {
    let list = common_passwords();
    assert!(list.len() > 120_000, "{}", list.len());
    assert!(list.windows(2).all(|pair| pair[0] < pair[1]), "sorted, no repeat");
    assert!(list.iter().all(|entry| {
        let form: String = entry.nfkc().collect::<String>().to_lowercase();
        !entry.is_empty() && *entry == form && !entry.contains(['\n', '\r'])
    }));
    let long = list.iter().filter(|entry| entry.chars().count() >= 12).count();
    assert!(long > 25_000, "entries of 12 characters or more: {long}");
    for entry in ["password", "123456", "unbelievable", "password1234!", "qwerty123456"] {
        assert!(list.binary_search(&entry).is_ok(), "{entry}");
    }
}

fn argon2_text(algorithm: Algorithm, m: u32, t: u32, p: u32) -> String {
    let params = Params::new(m, t, p, Some(32)).expect("params");
    Argon2::new(algorithm, Version::V0x13, params)
        .hash_password_with_salt(b"correct horse battery staple", b"sixteen-byte-slt")
        .expect("a hash")
        .to_string()
}

/// `check_phc` (for `passwordHash`): an Argon2id PHC text whose parameters are at or above the settings.
#[tokio::test]
async fn check_phc_cases() {
    let hasher = hasher();
    for (label, text) in [
        ("bcrypt", "$2b$12$R9h/cIPz0gi.URNNX3kh2OPST9/PgBkqquzi.Ss7KIUgO2t0jWMUW".to_string()),
        ("argon2i", argon2_text(Algorithm::Argon2i, 19456, 2, 1)),
        ("argon2d", argon2_text(Algorithm::Argon2d, 19456, 2, 1)),
        ("m=1024", argon2_text(Algorithm::Argon2id, 1024, 2, 1)),
        ("t=1", argon2_text(Algorithm::Argon2id, 19456, 1, 1)),
        ("m above the largest setting", argon2_text(Algorithm::Argon2id, 4_194_305, 2, 1)),
        ("no hash", "$argon2id$v=19$m=19456,t=2,p=1$c2l4dGVlbi1ieXRlLXNsdA".to_string()),
        ("short salt", "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$K0uXBvHTW5nuT1hQnzB09bJxfDIP1skTuPQ1g/VxCkM".to_string()),
        ("version 16", "$argon2id$v=16$m=19456,t=2,p=1$c2l4dGVlbi1ieXRlLXNsdA$K0uXBvHTW5nuT1hQnzB09bJxfDIP1skTuPQ1g/VxCkM".to_string()),
        ("not PHC", "hash".to_string()),
        ("empty", String::new()),
    ] {
        let error = hasher.check_phc(&text).expect_err(label);
        assert_eq!((error.code, error.status), ("invalid_request", 400), "{label}: {error}");
        if text.len() > 8 {
            assert!(!error.message.contains(&text), "{label}: the message quotes the text: {error}");
        }
    }
    // The positive controls: a text of `hash`, and one with stronger parameters.
    let made = hasher.hash("correct horse battery staple").await.expect("a hash");
    hasher.check_phc(&made).expect("a text of hash");
    hasher.check_phc(&argon2_text(Algorithm::Argon2id, 65536, 3, 2)).expect("stronger parameters");
}

/// Review Focus 2, the unit part: one person, many spellings of a name.
#[test]
fn names_normal_form() {
    assert_eq!(normal(" \u{FF21}lice@Example.COM "), "alice@example.com");
    assert_eq!(email(" \u{FF21}lice@Example.COM ").expect("an email"), "alice@example.com");
    assert_eq!(email("alice@example.com").expect("an email"), email("ALICE@EXAMPLE.COM\t").expect("an email"));
    // NFKC first: the ligature and the full-width digits.
    assert_eq!(normal("\u{FB01}\u{FF11}\u{FF12}"), "fi12");
    assert_eq!(username(" \u{FF22}ob_Smith ").expect("a username"), "bob_smith");
    // Inner spaces stay: the rule refuses them.
    assert_eq!(normal("  a b  "), "a b");
}

/// Spec 5.3: an email has one `@`, text on each side, no space and no control character, at most 254 bytes; a
/// username matches `[a-z0-9][a-z0-9._-]{1,31}` after the normal form.
#[test]
fn name_rules() {
    let long_email = format!("{}@b.c", "a".repeat(251));
    assert_eq!(long_email.len(), 255);
    for bad in ["a b@c.d", "@b.c", "a@", "ab.c", "a@b@c.d", "a\u{7}b@c.d", "a@b\u{85}c.d", "", "   ", long_email.as_str()] {
        assert_eq!(code(email(bad)), "invalid_email", "{bad:?}");
        assert_eq!(email(bad).expect_err("an error").status, 422);
    }
    let longest_email = format!("{}@b.c", "a".repeat(250));
    for good in ["a@b", "a@b.c", "first.last+tag@sub.example.org", longest_email.as_str()] {
        email(good).unwrap_or_else(|error| panic!("{good}: {error}"));
    }
    let long_name = "a".repeat(33);
    for bad in ["a", "a@b", "-ab", ".ab", "_ab", "a b", "ab!", "\u{E9}clair", "", long_name.as_str()] {
        assert_eq!(code(username(bad)), "invalid_username", "{bad:?}");
        assert_eq!(username(bad).expect_err("an error").status, 422);
    }
    let longest_name = "a".repeat(32);
    for good in ["al", "a1", "0day", "a.b-c_d", "Alice", longest_name.as_str()] {
        username(good).unwrap_or_else(|error| panic!("{good}: {error}"));
    }
}
