//! The key of signed file URLs from the master key of 1c (plan 1e-2, Task 6, a security task): the sub-key
//! `ferrobase/1/sign/file-url`, read at each use. A restart with the same master key keeps each URL; a master key
//! rotation ends each URL.
//!
//! Test rules: no sleep, no bound on elapsed time. `HANG_GUARD` is a failure path only.
use ferrobase::files_http::MasterFileKey;
use ferrobase_auth::secrets::MacLabel;
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_data::files::FileUrlKey;
use serde_json::json;

const PARTS: &[&[u8]] = &[b"a", b"1"];

fn file_mac(auth: &TestAuth) -> [u8; 32] {
    MasterFileKey::of(auth.auth()).file_url_mac(PARTS).unwrap_or_else(|error| panic!("{error:?}"))
}

/// K1: the key is the reserved sub-key of file URLs, and no other sub-key gives the same MAC.
#[tokio::test]
async fn the_key_is_the_file_url_sub_key() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let master = auth.auth().master();
    assert_eq!(file_mac(&auth), master.mac_key(MacLabel::FileUrl).mac(PARTS));
    assert_ne!(file_mac(&auth), master.mac_key(MacLabel::RouteToken).mac(PARTS), "a route token key must not sign a file URL");
    assert_ne!(file_mac(&auth), master.mac_key(MacLabel::RouteCode).mac(PARTS));
    assert_ne!(file_mac(&auth), master.mac_key(MacLabel::Code).mac(PARTS));
}

/// K2: a rotation of the master key changes the MAC with no restart; a restart with the same key keeps it; a use after
/// the auth service is gone is refused with `server_busy`.
#[tokio::test]
async fn a_rotation_changes_the_key() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let before = file_mac(&auth);
    assert_eq!(file_mac(&auth), before, "the positive control: the same key twice");

    let restarted = auth.restart().await;
    assert_eq!(file_mac(&restarted), before, "the same master key gives the same MAC after a restart");

    let rotated = restarted.control(&json!({"v": 1, "op": "key.rotate_master"})).await;
    assert_eq!(rotated["ok"], true, "{rotated}");
    assert_ne!(file_mac(&restarted), before, "a rotation ends each URL of before it");

    let key = MasterFileKey::of(restarted.auth());
    assert!(key.file_url_mac(PARTS).is_ok());
    let stopped = restarted.stop().await;
    let error = key.file_url_mac(PARTS).expect_err("the service is gone");
    assert_eq!(error.code, "server_busy");
    drop(stopped);
}
