//! TOTP (spec 18; plan Task 24): the codes of RFC 6238, the window of one step on each side, one use for each step on
//! the writer, the secret sealed at rest, and the `otpauth://` URL. No test waits on real time: each check takes its
//! time from the server's `TestClock`.
use std::sync::{Arc, Barrier};

use ferrobase_auth::{
    secrets::WrapLabel,
    test_support::{SettingsPatch, TestAuth},
    totp,
};
use ferrobase_data::{Clock as _, UserId, WriteError};

/// The secret of the test vectors of RFC 6238 for SHA-1 (Appendix B).
const RFC_SECRET: &[u8] = b"12345678901234567890";

/// The length of a step, in milliseconds (spec 18).
const STEP_MS: i64 = 30_000;

/// The six digits of the code of `step`.
fn code(secret: &[u8], step: i64) -> String {
    format!("{:06}", totp::code_at(secret, u64::try_from(step).expect("a step after 1970")))
}

/// Spec 18 and 28 `totp_window`: the SHA-1 rows of Appendix B of RFC 6238, cut to 6 digits.
#[test]
fn rfc_6238_vectors() {
    let rows: [(u64, u32); 6] = [
        (59, 287_082),
        (1_111_111_109, 81_804),
        (1_111_111_111, 50_471),
        (1_234_567_890, 5_924),
        (2_000_000_000, 279_037),
        (20_000_000_000, 353_130),
    ];
    for (time, expected) in rows {
        assert_eq!(totp::code_at(RFC_SECRET, time / 30), expected, "time {time}");
    }
    assert_eq!(format!("{:06}", totp::code_at(RFC_SECRET, 1_234_567_890 / 30)), "005924", "a code keeps its leading zeros");
}

/// Spec 18 and 28 `totp_window`: with the server's clock, the codes of the steps -1, 0 and +1 pass, and -2 and +2 fail.
#[tokio::test]
async fn totp_window() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let now = auth.clock().now_ms();
    let step = now.div_euclid(STEP_MS);
    for offset in [-2, 2] {
        assert!(!auth.totp_verify(&user.id, &code(secret.as_slice(), step + offset), now).await, "the step {offset} fails");
    }
    for offset in [-1, 0, 1] {
        assert!(auth.totp_verify(&user.id, &code(secret.as_slice(), step + offset), now).await, "the step {offset} passes");
    }
    let other = auth.make_user("member").await;
    assert!(!auth.totp_verify(&other.id, &code(secret.as_slice(), step), now).await, "a user with no enrolment fails");
    for odd in ["", "12345", "1234567", "12345a", "+12345", " 12345"] {
        assert!(!auth.totp_verify(&user.id, odd, now).await, "{odd:?} is no code");
    }
}

/// Spec 18 and 28 `totp_no_reuse`: a code passes one time; a code of a step at or below the last accepted step fails;
/// two checks of one code at once on two threads: exactly one passes.
#[tokio::test]
async fn totp_no_reuse() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let now = auth.clock().now_ms();
    let step = now.div_euclid(STEP_MS);
    let current = code(secret.as_slice(), step);
    assert!(auth.totp_verify(&user.id, &current, now).await, "the first use");
    assert!(!auth.totp_verify(&user.id, &current, now).await, "the second use");
    assert!(!auth.totp_verify(&user.id, &code(secret.as_slice(), step - 1), now).await, "a step below the last one");
    assert!(auth.totp_verify(&user.id, &code(secret.as_slice(), step + 1), now).await, "the next step (the positive control)");

    // Two checks at once: the next step of the clock, on two threads that start together.
    let later = now + STEP_MS * 3;
    let next = code(secret.as_slice(), later.div_euclid(STEP_MS));
    let barrier = Arc::new(Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let (service, barrier, user, next) = (auth.auth().clone(), barrier.clone(), UserId::from(user.id.clone()), next.clone());
            ferrobase_spawn::spawn_thread(move || {
                barrier.wait();
                let database = service.database().clone();
                database
                    .system_write(Vec::new(), move |tx| {
                        let master = service.master();
                        totp::verify_and_mark(tx, master.wrap_key(WrapLabel::Totp), &user, &next, later)
                            .map_err(|error| WriteError::Storage(error.message))
                    })
                    .expect("the check runs")
                    .1
            })
        })
        .collect();
    let passed: Vec<bool> = threads.into_iter().map(|thread| thread.join().expect("the thread ends")).collect();
    assert_eq!(passed.iter().filter(|passed| **passed).count(), 1, "{passed:?}");
}

/// Spec 10 and 18 `secret_is_sealed`: the stored secret is XChaCha20-Poly1305 with the TOTP sub-key, bound to its row:
/// it is not the secret, it opens with that key for that row, and it does not open for another row or with another key.
#[tokio::test]
async fn secret_is_sealed() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let id = user.id.clone();
    let stored: Vec<u8> = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT secret FROM _totp WHERE user = ?1", [id], |row| row.get(0)))
        .expect("the enrolment");
    assert_eq!(stored.len(), 24 + 20 + 16, "a nonce, the sealed secret, a tag");
    assert!(!stored.windows(20).any(|window| window == secret.as_slice()), "the row holds no clear secret");
    let master = auth.auth().master();
    let key = master.wrap_key(WrapLabel::Totp);
    let opened = key.open(totp::TABLE, user.id.as_bytes(), &stored).expect("it opens for its row");
    assert_eq!(opened.as_slice(), secret.as_slice());
    assert!(key.open(totp::TABLE, b"another user", &stored).is_err(), "another row");
    assert!(master.wrap_key(WrapLabel::RefreshFamily).open(totp::TABLE, user.id.as_bytes(), &stored).is_err(), "another key");
    let other = totp::new_secret().expect("a secret");
    assert_ne!(other.as_slice(), secret.as_slice(), "each secret is new");
}

/// [`totp::store`] of `secret` for `user` with `confirmed_at`, in one write on the writer: the error code, if any.
async fn store(auth: &TestAuth, user: &str, secret: &[u8], confirmed_at: Option<i64>) -> Option<String> {
    let (service, user, secret) = (auth.auth().clone(), UserId::from(user.to_string()), secret.to_vec());
    ferrobase_spawn::spawn_blocking(move || {
        let database = service.database().clone();
        database.system_write(Vec::new(), move |tx| {
            let master = service.master();
            Ok::<_, WriteError>(
                totp::store(tx, master.wrap_key(WrapLabel::Totp), &user, &secret, confirmed_at).err().map(|error| error.code),
            )
        })
    })
    .await
    .expect("the write ends")
    .expect("the write")
    .1
    .map(str::to_string)
}

/// Review 24, item 1 (probe T2): an enrolment that is not confirmed never passes a second factor. The positive control:
/// the same secret, confirmed, passes.
#[tokio::test]
async fn an_unconfirmed_enrolment_never_passes() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = totp::new_secret().expect("a secret");
    assert_eq!(store(&auth, &user.id, secret.as_slice(), None).await, None);
    let now = auth.clock().now_ms();
    let step = now.div_euclid(STEP_MS);
    assert!(!auth.totp_verify(&user.id, &code(secret.as_slice(), step), now).await, "an enrolment that is not confirmed");
    assert_eq!(store(&auth, &user.id, secret.as_slice(), Some(now)).await, None, "an unconfirmed enrolment can be replaced");
    assert!(auth.totp_verify(&user.id, &code(secret.as_slice(), step), now).await, "the confirmed enrolment passes");
}

/// Review 24, item 2 (probe T2): `store` never replaces a confirmed enrolment: it answers `already_enrolled`, and the
/// stored secret and `confirmed_at` stay.
#[tokio::test]
async fn store_never_replaces_a_confirmed_enrolment() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let user = auth.make_user("member").await;
    let secret = auth.enrol_totp(&user.id).await;
    let other = totp::new_secret().expect("a secret");
    for confirmed_at in [None, Some(auth.clock().now_ms())] {
        assert_eq!(store(&auth, &user.id, other.as_slice(), confirmed_at).await.as_deref(), Some("already_enrolled"));
    }
    let id = user.id.clone();
    let confirmed: Option<i64> = auth
        .database()
        .auth_read(move |conn| conn.query_row("SELECT confirmed_at FROM _totp WHERE user = ?1", [id], |row| row.get(0)))
        .expect("the enrolment");
    assert!(confirmed.is_some(), "the enrolment stays confirmed");
    let now = auth.clock().now_ms();
    assert!(auth.totp_verify(&user.id, &code(secret.as_slice(), now.div_euclid(STEP_MS)), now).await, "the old secret stays");
}

/// Spec 18: the `otpauth://` URL, with the issuer and the account name encoded and the secret in base32 with no padding.
#[test]
fn otpauth_url_form() {
    let url = totp::otpauth_url("Acme Co", "alice@example.com", RFC_SECRET);
    assert_eq!(
        url,
        "otpauth://totp/Acme%20Co:alice%40example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Acme%20Co&algorithm=SHA1&digits=6&period=30"
    );
    let odd = totp::otpauth_url("a:b&c", "x?y#z", RFC_SECRET);
    assert!(odd.starts_with("otpauth://totp/a%3Ab%26c:x%3Fy%23z?secret="), "{odd}");
    assert!(odd.contains("&issuer=a%3Ab%26c&"), "{odd}");
}
