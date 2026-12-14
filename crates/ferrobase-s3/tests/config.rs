//! The configuration of the S3 store (part 1e-5, task 3): rulings 3, 6 and 20.

use ferrobase_s3::{S3Config, S3ConfigError, http_client};

const KEY: &str = "AKIAEXAMPLE";

fn config(endpoint: &str, path_style: bool) -> Result<S3Config, S3ConfigError> {
    S3Config::new(endpoint, "us-east-1", "my-bucket", "", path_style, KEY)
}

fn with_region(region: &str) -> Result<S3Config, S3ConfigError> {
    S3Config::new("https://s3.example", region, "my-bucket", "", false, KEY)
}

fn with_bucket(bucket: &str) -> Result<S3Config, S3ConfigError> {
    S3Config::new("https://s3.example", "us-east-1", bucket, "", false, KEY)
}

fn with_bucket_style(bucket: &str, path_style: bool) -> Result<S3Config, S3ConfigError> {
    S3Config::new("https://s3.example", "us-east-1", bucket, "", path_style, KEY)
}

fn with_prefix(prefix: &str) -> Result<S3Config, S3ConfigError> {
    S3Config::new("https://s3.example", "us-east-1", "my-bucket", prefix, false, KEY)
}

fn with_key(key: &str) -> Result<S3Config, S3ConfigError> {
    S3Config::new("https://s3.example", "us-east-1", "my-bucket", "", false, key)
}

fn is_endpoint_error(result: Result<S3Config, S3ConfigError>) -> bool {
    matches!(result, Err(S3ConfigError::Endpoint(_)))
}

#[test]
fn endpoint_rules() {
    assert!(config("https://s3.example", false).is_ok());
    let based = config("https://s3.example/base/", false).expect("a path is kept");
    assert_eq!(based.identity().as_str(), "s3 https://s3.example/base my-bucket ");
    let plain = config("https://s3.example", false).expect("a plain endpoint");
    assert_eq!(plain.identity().as_str(), "s3 https://s3.example my-bucket ");

    for refused in [
        "http://s3.example",
        "http://user:pw@127.0.0.1:9000",
        "https://user@s3.example",
        "https://s3.example?x=1",
        "https://s3.example?",
        "https://s3.example#f",
        "ftp://s3.example",
        "not a url",
        "",
        "http://10.0.0.1:9000",
        "http://[::2]:9000",
        "http://localhost.example:9000",
    ] {
        assert!(is_endpoint_error(config(refused, true)), "{refused} must be refused");
    }

    for loopback in ["http://127.0.0.1:9000", "http://localhost:9000", "http://[::1]:9000", "http://127.1.2.3:9000"] {
        assert!(config(loopback, true).is_ok(), "{loopback} must pass with the path style");
    }
    assert_eq!(config("http://127.0.0.1:9000", false), Err(S3ConfigError::NeedsPathStyle));
    assert_eq!(config("https://127.0.0.1:9000", false), Err(S3ConfigError::NeedsPathStyle));
    assert_eq!(config("https://[2001:db8::1]", false), Err(S3ConfigError::NeedsPathStyle));
    assert!(config("https://127.0.0.1:9000", true).is_ok());
}

#[test]
fn the_origin_of_the_bucket() {
    let path = config("http://127.0.0.1:9000", true).expect("path style");
    assert_eq!(path.bucket_origin(), "http://127.0.0.1:9000");
    let virtual_host = config("https://s3.example", false).expect("virtual host");
    assert_eq!(virtual_host.bucket_origin(), "https://my-bucket.s3.example");
    let default_port = config("https://s3.example:443", true).expect("default port");
    assert_eq!(default_port.bucket_origin(), "https://s3.example");
    assert_eq!(virtual_host.bucket(), "my-bucket");
    assert_eq!(virtual_host.region(), "us-east-1");
    assert_eq!(virtual_host.access_key_id(), KEY);
}

#[test]
fn bucket_region_prefix_and_key_rules() {
    assert!(with_region("us-east-1").is_ok());
    assert!(with_region("a").is_ok());
    assert!(with_region(&"a".repeat(32)).is_ok());
    for refused in ["", "US-east-1", "us_east", "us east", &"a".repeat(33)] {
        assert_eq!(with_region(refused), Err(S3ConfigError::Region), "region {refused:?}");
    }

    for passed in ["abc", "my-bucket", "a1b", &format!("a{}b", "x".repeat(61))] {
        assert!(with_bucket(passed).is_ok(), "bucket {passed:?}");
    }
    for refused in ["", "ab", "-abc", "abc-", ".abc", "abc.", "Abc", "a_c", "a c", "a/c", &"a".repeat(64)] {
        assert_eq!(with_bucket(refused), Err(S3ConfigError::Bucket), "bucket {refused:?}");
    }
    // A dotted name breaks the certificate of the virtual-host style (`a.b.s3.example` is not `*.s3.example`), so it
    // needs the path style. A `..` and a name that is shaped like an IP address are never valid.
    assert!(with_bucket_style("a.b-c", true).is_ok());
    assert_eq!(with_bucket_style("a.b-c", false), Err(S3ConfigError::Bucket));
    for refused in ["a..b", "192.168.1.1", "1.2.3.4", "999.1.1.1"] {
        for path_style in [true, false] {
            assert_eq!(with_bucket_style(refused, path_style), Err(S3ConfigError::Bucket), "bucket {refused:?} {path_style}");
        }
    }
    assert!(with_bucket_style("1.2.3.4a", true).is_ok());

    let long_ok = format!("{}/{}", "a".repeat(128), "b".repeat(127));
    assert_eq!(long_ok.len(), 256);
    for passed in ["", "a", "a/b", "tenant/x", "A.b_c-d/e", "a.b", "...a", "a..b"] {
        assert!(with_prefix(passed).is_ok(), "prefix {passed:?}");
    }
    assert!(with_prefix(&long_ok).is_ok());
    for refused in ["/a", "a/", "a//b", "a/../b", ".", "..", "a/.", "./a", "a b", "a\\b", "a?b", "é", &"a".repeat(257)] {
        assert_eq!(with_prefix(refused), Err(S3ConfigError::Prefix), "prefix {refused:?}");
    }

    for passed in ["A", "a/b+c=d.e-f_g", &"A".repeat(128)] {
        assert!(with_key(passed).is_ok(), "key {passed:?}");
    }
    for refused in ["", "a b", "a;b", "a\nb", "é", &"A".repeat(129)] {
        assert_eq!(with_key(refused), Err(S3ConfigError::AccessKeyId), "key {refused:?}");
    }
}

#[test]
fn the_object_key() {
    let plain = with_prefix("").expect("no prefix");
    let tenant = with_prefix("tenant/x").expect("a prefix");
    let hash = format!("abcd{}", "0".repeat(60));
    assert_eq!(plain.object_key(&hash), Some(format!("sha256/ab/cd/{hash}")));
    assert_eq!(tenant.object_key(&hash), Some(format!("tenant/x/sha256/ab/cd/{hash}")));
    let upper = format!("ABCD{}", "0".repeat(60));
    assert_eq!(plain.object_key(&upper), None);
    assert_eq!(plain.object_key("../x"), None);
    assert_eq!(plain.object_key(&"a".repeat(63)), None);
    assert_eq!(plain.object_key(&"a".repeat(65)), None);
    assert_eq!(plain.object_key(&format!("{}g", "a".repeat(63))), None);
    assert_eq!(plain.object_key(""), None);
}

#[test]
fn no_value_in_a_message_or_a_debug() {
    let marker = "mk-k4";
    let refused = [
        ("files.s3.endpoint", S3Config::new(&format!("http://{marker}.example"), "us-east-1", "my-bucket", "", false, KEY)),
        ("files.s3.endpoint", S3Config::new(&format!("{marker} not a url"), "us-east-1", "my-bucket", "", false, KEY)),
        ("files.s3.endpoint", S3Config::new(&format!("https://u:{marker}@s3.example"), "us-east-1", "my-bucket", "", false, KEY)),
        ("files.s3.region", S3Config::new("https://s3.example", &format!("{marker} X"), "my-bucket", "", false, KEY)),
        ("files.s3.bucket", S3Config::new("https://s3.example", "us-east-1", &format!("{marker}_X"), "", false, KEY)),
        ("files.s3.prefix", S3Config::new("https://s3.example", "us-east-1", "my-bucket", &format!("{marker} x"), false, KEY)),
        ("files.s3.accessKeyId", S3Config::new("https://s3.example", "us-east-1", "my-bucket", "", false, &format!("{marker} x"))),
        ("files.s3.pathStyle", S3Config::new(&format!("http://127.0.0.1:9000/{marker}"), "us-east-1", "my-bucket", "", false, KEY)),
    ];
    for (name, result) in refused {
        let error = result.expect_err("the value is refused");
        let text = error.to_string();
        assert!(text.contains(name), "{text} names {name}");
        assert!(!text.contains(marker), "{text} holds the value");
        assert!(!format!("{error:?}").contains(marker), "the Debug text holds the value");
    }

    let secret_key = "AKID-mk-k4";
    let kept = S3Config::new("https://s3.example/base", "eu-west-1", "my-bucket", "tenant/x", false, secret_key).expect("valid");
    let debug = format!("{kept:?}");
    assert!(debug.contains("my-bucket"));
    assert!(debug.contains("tenant/x"));
    assert!(debug.contains("eu-west-1"));
    assert!(debug.contains("s3.example"));
    assert!(!debug.contains(secret_key), "the Debug text holds the access key id: {debug}");
    assert!(!debug.contains(marker), "the Debug text holds the access key id: {debug}");
}

#[test]
fn the_client_builds() {
    assert!(http_client().is_ok());
}
