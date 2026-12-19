//! The sub-keys of a package (mail-1b, Task 1; spec 8.4): a seal opens only with the package, the label and the
//! associated data that sealed it, and a keyed hash differs by package and label. No failure message holds a plain
//! value, a MAC or a key byte: each check is an `assert!` with the name of the case.
use ferrobase_auth::{
    secrets::PackageKeyError,
    test_support::{SettingsPatch, TestAuth},
};

const NONCE: usize = 24;
const TAG: usize = 16;

fn sealed_key(auth: &TestAuth) -> Vec<u8> {
    auth.auth().package_seal("mail", "dkim", b"row-1", b"key").expect("a seal")
}

/// K1: a value opens with its package, label and associated data, and with no other.
#[tokio::test]
async fn a_value_opens_with_its_label_and_aad() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let sealed = sealed_key(&auth);
    assert!(auth.auth().package_open("mail", "dkim", b"row-1", &sealed).expect("opens").as_slice() == b"key", "the opened value");
    assert!(matches!(auth.auth().package_open("mail", "dkim", b"row-2", &sealed), Err(PackageKeyError::OpenFailed)), "another aad");
    assert!(matches!(auth.auth().package_open("mail", "dkim2", b"row-1", &sealed), Err(PackageKeyError::OpenFailed)), "another label");
    assert!(matches!(auth.auth().package_open("dav", "dkim", b"row-1", &sealed), Err(PackageKeyError::OpenFailed)), "another package");
}

/// A seal is not the plain value.
#[tokio::test]
async fn a_seal_hides_the_value() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let sealed = sealed_key(&auth);
    assert!(sealed.len() == NONCE + 3 + TAG, "the length of a seal");
    assert!(!sealed.windows(3).any(|window| window == b"key"), "the plain value is in the seal");
}

/// K2: one changed byte of the nonce, the body or the tag does not open; a short value does not open.
#[tokio::test]
async fn a_changed_byte_does_not_open() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let sealed = sealed_key(&auth);
    for index in [0, NONCE - 1, NONCE, NONCE + 2, sealed.len() - TAG, sealed.len() - 1] {
        let mut changed = sealed.clone();
        changed[index] ^= 1;
        assert!(matches!(auth.auth().package_open("mail", "dkim", b"row-1", &changed), Err(PackageKeyError::OpenFailed)), "byte {index}");
    }
    for length in [0, 1, NONCE, NONCE + TAG - 1] {
        assert!(
            matches!(auth.auth().package_open("mail", "dkim", b"row-1", &sealed[..length]), Err(PackageKeyError::OpenFailed)),
            "length {length}"
        );
    }
    // The twin: the length of an empty value (40 bytes) passes the length check and opens.
    let empty = auth.auth().package_seal("mail", "dkim", b"row-1", b"").expect("a seal");
    assert!(empty.len() == NONCE + TAG, "the length of the seal of an empty value");
    assert!(auth.auth().package_open("mail", "dkim", b"row-1", &empty).expect("opens").is_empty(), "the opened empty value");
}

/// K3: a bad label is `InvalidLabel` for seal, open and mac; a good label passes.
#[tokio::test]
async fn labels_are_checked() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let long = "a".repeat(33);
    for label in ["", "Dkim", "1a", "a/b", "a_b", "-a", long.as_str()] {
        assert!(matches!(auth.auth().package_seal("mail", label, b"r", b"v"), Err(PackageKeyError::InvalidLabel)), "seal {label:?}");
        assert!(matches!(auth.auth().package_open("mail", label, b"r", &[0; 64]), Err(PackageKeyError::InvalidLabel)), "open {label:?}");
        assert!(matches!(auth.auth().package_mac("mail", label, b"v"), Err(PackageKeyError::InvalidLabel)), "mac {label:?}");
    }
    // A package name with a `/` or no character could name the label of another package.
    for package in ["", "a/b"] {
        assert!(
            matches!(auth.auth().package_seal(package, "dkim", b"r", b"v"), Err(PackageKeyError::InvalidLabel)),
            "seal, package {package:?}"
        );
        assert!(
            matches!(auth.auth().package_open(package, "dkim", b"r", &[0; 64]), Err(PackageKeyError::InvalidLabel)),
            "open, package {package:?}"
        );
        assert!(matches!(auth.auth().package_mac(package, "dkim", b"v"), Err(PackageKeyError::InvalidLabel)), "mac, package {package:?}");
    }
    let longest = "a".repeat(32);
    for label in ["a", "dkim-2025", longest.as_str()] {
        let sealed = auth.auth().package_seal("mail", label, b"r", b"v").expect("a seal");
        assert!(auth.auth().package_open("mail", label, b"r", &sealed).expect("opens").as_slice() == b"v", "the opened value of {label}");
        auth.auth().package_mac("mail", label, b"v").expect("a mac");
    }
}

/// K4: a keyed hash differs by label and by package, and is the same for the same arguments.
#[tokio::test]
async fn package_macs_differ_by_label_and_package() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let mac = auth.auth().package_mac("mail", "profile", b"x").expect("a mac");
    assert!(mac != auth.auth().package_mac("mail", "webhook", b"x").expect("a mac"), "another label");
    assert!(mac != auth.auth().package_mac("dav", "profile", b"x").expect("a mac"), "another package");
    assert!(mac != auth.auth().package_mac("mail", "profile", b"y").expect("a mac"), "other bytes");
    assert!(mac == auth.auth().package_mac("mail", "profile", b"x").expect("a mac"), "the same arguments");
}
