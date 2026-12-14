//! The facts B3 to B5 of part 1e-5 (`docs/plans/2026-12-14-services-1e-s3-facts.md`). Run with `--nocapture` to read
//! what they print.

use std::time::Duration;

use ferrobase_s3::S3Error;
use ferrobase_s3::sigv4::verify_presigned;
use http::HeaderMap;
use rusty_s3::actions::GetObject;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use url::Url;

const KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
const REGION: &str = "us-east-1";
const KNOWN_SIGNATURE: &str = "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404";
/// 2013-05-24T00:00:00Z.
const AWS_TIME_MS: i64 = 1_369_353_600_000;

fn aws_example_url() -> Url {
    let endpoint: Url = "https://s3.amazonaws.com".parse().expect("endpoint");
    let bucket = Bucket::new(endpoint, UrlStyle::VirtualHost, "examplebucket", REGION).expect("bucket");
    let credentials = Credentials::new(KEY, SECRET);
    let time: jiff::Timestamp = "2013-05-24T00:00:00Z".parse().expect("time");
    GetObject::new(&bucket, Some(&credentials), "test.txt").sign_with_time(Duration::from_secs(86_400), &time)
}

fn check(url: &Url, secret: &str, now_ms: i64) -> Result<(), &'static str> {
    let host = url.host_str().expect("host");
    verify_presigned("GET", host, url.path(), url.query().expect("query"), &HeaderMap::new(), KEY, secret, REGION, now_ms)
}

#[test]
fn b3_the_known_answer_of_aws() {
    let url = aws_example_url();
    let query = url.query().expect("query");
    assert!(query.contains(&format!("X-Amz-Signature={KNOWN_SIGNATURE}")), "the signer does not give the known answer: {query}");
    assert_eq!(url.host_str(), Some("examplebucket.s3.amazonaws.com"));
    assert_eq!(url.path(), "/test.txt");

    assert_eq!(check(&url, SECRET, AWS_TIME_MS), Ok(()));
    assert_eq!(check(&url, SECRET, AWS_TIME_MS + 86_400_000), Ok(()), "the last second of the life");

    // One changed byte of the signature.
    let flipped = query.replace(KNOWN_SIGNATURE, &format!("b{}", &KNOWN_SIGNATURE[1..]));
    assert_ne!(flipped, query);
    let host = url.host_str().expect("host");
    let refuse = |method: &str, host: &str, path: &str, query: &str, secret: &str, now_ms: i64| {
        verify_presigned(method, host, path, query, &HeaderMap::new(), KEY, secret, REGION, now_ms)
    };
    assert!(refuse("GET", host, url.path(), &flipped, SECRET, AWS_TIME_MS).is_err(), "a changed signature");
    // One changed byte of the path.
    assert!(refuse("GET", host, "/test.txs", query, SECRET, AWS_TIME_MS).is_err(), "a changed path");
    // One changed value of the query.
    let longer = query.replace("X-Amz-Expires=86400", "X-Amz-Expires=86401");
    assert_ne!(longer, query);
    assert!(refuse("GET", host, url.path(), &longer, SECRET, AWS_TIME_MS).is_err(), "a changed query");
    // Another secret.
    assert!(refuse("GET", host, url.path(), query, "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEZ", AWS_TIME_MS).is_err(), "another secret");
    // Another method and another host.
    assert!(refuse("PUT", host, url.path(), query, SECRET, AWS_TIME_MS).is_err(), "another method");
    assert!(refuse("GET", "other.s3.amazonaws.com", url.path(), query, SECRET, AWS_TIME_MS).is_err(), "another host");
    // The time: past the life, and before the date.
    assert!(refuse("GET", host, url.path(), query, SECRET, AWS_TIME_MS + 86_401_000).is_err(), "past the life");
    assert!(refuse("GET", host, url.path(), query, SECRET, AWS_TIME_MS - 1).is_err(), "before the date");
}

#[tokio::test]
async fn b4_a_reqwest_error_holds_the_url() {
    let client = ferrobase_s3::http_client().expect("client");
    let error = client.get("http://127.0.0.1:1/x?X-Amz-Signature=marker-b4").send().await.expect_err("a closed port");
    let with_url = error.to_string();
    let without = error.without_url().to_string();
    println!("B4 display with the URL: {with_url}");
    println!("B4 display without the URL: {without}");
    assert!(with_url.contains("marker-b4"), "the text of a reqwest error holds the URL and its query: {with_url}");
    assert!(!without.contains("marker-b4"), "`without_url` removes it: {without}");

    // The map to `S3Error` has no text of the error.
    let error = client.get("http://127.0.0.1:1/x?X-Amz-Signature=marker-b4").send().await.expect_err("a closed port");
    let kind = S3Error::of_reqwest(&error);
    assert_eq!(kind, S3Error::Connect);
    assert!(!kind.to_string().contains("marker-b4"));
    assert!(!format!("{kind:?}").contains("marker-b4"));
}

#[test]
fn b5_path_and_virtual_host() {
    let credentials = Credentials::new(KEY, SECRET);
    let endpoint: Url = "http://127.0.0.1:9000".parse().expect("endpoint");
    let path_style = Bucket::new(endpoint.clone(), UrlStyle::Path, "my-bucket", REGION).expect("path style");
    let url = path_style.object_url("a/b c");
    println!("B5 path style object URL: {url}");
    assert_eq!(url.as_str(), "http://127.0.0.1:9000/my-bucket/a/b%20c");

    let refused = Bucket::new(endpoint, UrlStyle::VirtualHost, "my-bucket", REGION);
    println!("B5 virtual host on an IP: {refused:?}");
    assert!(refused.is_err());

    let mut action = GetObject::new(&path_style, Some(&credentials), "k");
    action.query_mut().insert("response-content-disposition", "attachment; filename=\"x.txt\"");
    let signed = action.sign(Duration::from_secs(60));
    println!("B5 signed query names: {:?}", signed.query_pairs().map(|(name, _)| name.into_owned()).collect::<Vec<_>>());
    let pair = signed.query_pairs().find(|(name, _)| name == "response-content-disposition").expect("in the signed query");
    assert_eq!(pair.1, "attachment; filename=\"x.txt\"");
}
