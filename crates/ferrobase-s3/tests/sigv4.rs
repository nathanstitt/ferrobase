//! The header and query checks of the SigV4 verifier of the test server. The body is not covered by design: a
//! presigned URL signs `UNSIGNED-PAYLOAD`, as S3 does, so a changed body is not a fault of the signature.

use std::time::Duration;

use ferrobase_s3::sigv4::verify_presigned;
use http::{HeaderMap, HeaderValue};
use rusty_s3::actions::PutObject;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use url::Url;

const KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
const REGION: &str = "us-east-1";
/// 2013-05-24T00:00:00Z.
const NOW_MS: i64 = 1_369_353_600_000;

/// A PUT URL with the signed header `x-amz-meta-test: one`.
fn signed_url() -> Url {
    let bucket =
        Bucket::new("https://s3.amazonaws.com".parse().expect("url"), UrlStyle::VirtualHost, "examplebucket", REGION).expect("bucket");
    let credentials = Credentials::new(KEY, SECRET);
    let mut action = PutObject::new(&bucket, Some(&credentials), "test.txt");
    action.headers_mut().insert("x-amz-meta-test", "one");
    let time: jiff::Timestamp = "2013-05-24T00:00:00Z".parse().expect("time");
    action.sign_with_time(Duration::from_secs(3600), &time)
}

fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(*name, HeaderValue::from_static(value));
    }
    map
}

fn check(url: &Url, query: &str, headers: &HeaderMap) -> Result<(), &'static str> {
    verify_presigned("PUT", url.host_str().expect("host"), url.path(), query, headers, KEY, SECRET, REGION, NOW_MS)
}

#[test]
fn a_signed_extra_header_is_checked() {
    let url = signed_url();
    let query = url.query().expect("query");
    assert!(query.contains("X-Amz-SignedHeaders=host%3Bx-amz-meta-test"), "{query}");
    assert_eq!(check(&url, query, &headers(&[("x-amz-meta-test", "one")])), Ok(()));
    // Spaces around a value and runs of spaces do not change the canonical value.
    assert_eq!(check(&url, query, &headers(&[("x-amz-meta-test", "  one ")])), Ok(()));
    assert_eq!(check(&url, query, &headers(&[])), Err("a signed header is not in the request"));
    assert_eq!(check(&url, query, &headers(&[("x-amz-meta-test", "two")])), Err("the signature does not match"));
}

#[test]
fn the_signed_headers_must_be_sorted() {
    let url = signed_url();
    let query = url.query().expect("query").replace("host%3Bx-amz-meta-test", "x-amz-meta-test%3Bhost");
    assert_eq!(check(&url, &query, &headers(&[("x-amz-meta-test", "one")])), Err("the signed headers are not sorted"));
    let without_host = url.query().expect("query").replace("host%3Bx-amz-meta-test", "x-amz-meta-test");
    assert_eq!(check(&url, &without_host, &headers(&[("x-amz-meta-test", "one")])), Err("the host is not a signed header"));
}

#[test]
fn the_payload_hash_must_be_unsigned() {
    let url = signed_url();
    let query = url.query().expect("query");
    let good = headers(&[("x-amz-meta-test", "one"), ("x-amz-content-sha256", "UNSIGNED-PAYLOAD")]);
    assert_eq!(check(&url, query, &good), Ok(()));
    let other = headers(&[
        ("x-amz-meta-test", "one"),
        ("x-amz-content-sha256", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
    ]);
    assert_eq!(check(&url, query, &other), Err("the payload hash is not UNSIGNED-PAYLOAD"));
}

#[test]
fn a_query_that_is_not_utf8_is_refused() {
    let url = signed_url();
    let query = format!("{}&x=%FF", url.query().expect("query"));
    assert_eq!(check(&url, &query, &headers(&[("x-amz-meta-test", "one")])), Err("the query is not UTF-8"));
    let in_name = format!("{}&%FE=1", url.query().expect("query"));
    assert_eq!(check(&url, &in_name, &headers(&[("x-amz-meta-test", "one")])), Err("the query is not UTF-8"));
}
