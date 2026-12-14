//! The keys of the S3 store, checked (rulings 3, 6 and 20 of the plan).

use ferrobase_data::files::StoreIdentity;
use rusty_s3::{Bucket, UrlStyle};

/// The longest prefix, in bytes (ruling 3).
const PREFIX_MAX_BYTES: usize = 256;

/// The longest object name, in bytes.
const NAME_MAX_BYTES: usize = 512;

/// The S3 keys of a deployment, checked (rulings 3, 6, 20). `Debug`: endpoint, region, bucket, prefix only.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Config {
    endpoint: url::Url,
    region: String,
    bucket: String,
    prefix: String,
    path_style: bool,
    access_key_id: String,
    origin: String,
}

impl std::fmt::Debug for S3Config {
    // The access key id is in each signed URL, so no text of the config prints it (ruling 10).
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("S3Config")
            .field("endpoint", &self.endpoint.as_str())
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

/// Which key breaks which rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum S3ConfigError {
    /// The endpoint is not a valid URL for the store.
    #[error("files.s3.endpoint: {0}")]
    Endpoint(&'static str),
    /// The region breaks its rule.
    #[error("files.s3.region: 1 to 32 characters of a-z, 0-9 and -")]
    Region,
    /// The bucket breaks its rule.
    #[error(
        "files.s3.bucket: 3 to 63 characters of a-z, 0-9, . and -, with a letter or a digit at each end, no .. and no IP address shape; a . needs files.s3.pathStyle"
    )]
    Bucket,
    /// The prefix breaks its rule.
    #[error(
        "files.s3.prefix: segments of A-Z, a-z, 0-9, ., _ and - joined by /, at most 256 bytes, with no / at an end and no . or .. segment"
    )]
    Prefix,
    /// The access key id breaks its rule.
    #[error("files.s3.accessKeyId: 1 to 128 characters of A-Z, a-z, 0-9 and _ + = / . -")]
    AccessKeyId,
    /// An IP address as the endpoint needs the path style.
    #[error("files.s3.pathStyle: an IP address as the endpoint needs the path style")]
    NeedsPathStyle,
}

impl S3Config {
    /// Checks the keys.
    ///
    /// # Errors
    /// The first key that breaks its rule; the error names the key and the rule, never the value.
    pub fn new(
        endpoint: &str,
        region: &str,
        bucket: &str,
        prefix: &str,
        path_style: bool,
        access_key_id: &str,
    ) -> Result<S3Config, S3ConfigError> {
        let endpoint = check_endpoint(endpoint)?;
        if !region_is_valid(region) {
            return Err(S3ConfigError::Region);
        }
        if !bucket_is_valid(bucket, path_style) {
            return Err(S3ConfigError::Bucket);
        }
        if !prefix_is_valid(prefix) {
            return Err(S3ConfigError::Prefix);
        }
        let is_ip = matches!(endpoint.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)));
        if is_ip && !path_style {
            return Err(S3ConfigError::NeedsPathStyle);
        }
        if !access_key_id_is_valid(access_key_id) {
            return Err(S3ConfigError::AccessKeyId);
        }
        // The one place that finds out whether the bucket can be a part of a URL of this endpoint; the origin of the
        // URLs of the bucket comes from the same object that makes them.
        let style = if path_style { UrlStyle::Path } else { UrlStyle::VirtualHost };
        let made = Bucket::new(endpoint.clone(), style, bucket.to_string(), region.to_string())
            .map_err(|_| S3ConfigError::Endpoint("the endpoint and the bucket do not make a URL"))?;
        let origin = made.base_url().origin().ascii_serialization();
        Ok(S3Config {
            endpoint,
            region: region.to_string(),
            bucket: bucket.to_string(),
            prefix: prefix.to_string(),
            path_style,
            access_key_id: access_key_id.to_string(),
            origin,
        })
    }

    /// The identity of the store: the endpoint with no `/` at its end, the bucket and the prefix.
    #[must_use]
    pub fn identity(&self) -> StoreIdentity {
        StoreIdentity::s3(self.endpoint.as_str().trim_end_matches('/'), &self.bucket, &self.prefix)
    }

    /// The origin of the URLs of the bucket (`scheme://host[:port]`), for the rule of ruling 12.
    #[must_use]
    pub fn bucket_origin(&self) -> String {
        self.origin.clone()
    }

    /// The access key id.
    #[must_use]
    pub fn access_key_id(&self) -> &str {
        &self.access_key_id
    }

    /// The bucket name.
    #[must_use]
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The region.
    #[must_use]
    pub fn region(&self) -> &str {
        &self.region
    }

    /// The endpoint (checked: `https`, or `http` for a loopback host; no user, password, query or fragment).
    #[must_use]
    pub fn endpoint(&self) -> &url::Url {
        &self.endpoint
    }

    /// The prefix of the object keys (checked), with no `/` at its end.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Whether the URLs of the bucket are in the path style.
    #[must_use]
    pub fn path_style(&self) -> bool {
        self.path_style
    }
}

/// Ruling 6: `https`, or `http` for a loopback host only; no user name, password, query or fragment.
fn check_endpoint(text: &str) -> Result<url::Url, S3ConfigError> {
    let url = url::Url::parse(text).map_err(|_| S3ConfigError::Endpoint("must be a URL"))?;
    let loopback = match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => return Err(S3ConfigError::Endpoint("must have a host")),
    };
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => return Err(S3ConfigError::Endpoint("must use https (http only for a loopback host)")),
    }
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err(S3ConfigError::Endpoint("must have no user name, password, query or fragment"));
    }
    Ok(url)
}

fn region_is_valid(region: &str) -> bool {
    (1..=32).contains(&region.len()) && region.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// Ruling 20, and three more refusals: no `..`, no name shaped like an IP address, and no `.` unless the path style is
/// on (a dotted name makes a host that the wildcard certificate of the virtual-host style does not match).
fn bucket_is_valid(bucket: &str, path_style: bool) -> bool {
    let alphanumeric = |byte: &u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9');
    let bytes = bucket.as_bytes();
    let like_ip = {
        let labels: Vec<&str> = bucket.split('.').collect();
        labels.len() == 4 && labels.iter().all(|label| !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_digit()))
    };
    (3..=63).contains(&bytes.len())
        && bytes.iter().all(|byte| alphanumeric(byte) || matches!(byte, b'.' | b'-'))
        && bytes.first().is_some_and(alphanumeric)
        && bytes.last().is_some_and(alphanumeric)
        && !bucket.contains("..")
        && !like_ip
        && (path_style || !bucket.contains('.'))
}

fn prefix_is_valid(prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    prefix.len() <= PREFIX_MAX_BYTES
        && prefix.split('/').all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
}

fn access_key_id_is_valid(key: &str) -> bool {
    (1..=128).contains(&key.len())
        && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'=' | b'/' | b'.' | b'-'))
}

/// A checked object name below the prefix: 1 to 512 bytes, segments of `[A-Za-z0-9._-]` (not `.` or `..`) joined by `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectName(String);

impl ObjectName {
    /// The name, or `None` when it breaks the rule.
    #[must_use]
    pub fn new(name: &str) -> Option<ObjectName> {
        let segment_is_valid = |segment: &str| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        };
        let valid = (1..=NAME_MAX_BYTES).contains(&name.len()) && name.split('/').all(segment_is_valid);
        valid.then(|| ObjectName(name.to_string()))
    }

    /// The text of the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl S3Config {
    /// The object key of a name: `<prefix>/<name>` (or `<name>` with no prefix).
    #[must_use]
    pub fn named_key(&self, name: &ObjectName) -> String {
        let separator = if self.prefix.is_empty() { "" } else { "/" };
        format!("{}{separator}{}", self.prefix, name.as_str())
    }

    /// The key prefix of a list below `under`: `under` is empty or a checked name with a `/` at its end. The prefix of
    /// the deployment ends with a `/` here, so `bk` does not match `bk2/x`. `None` for an `under` that breaks the rule.
    #[must_use]
    pub(crate) fn list_prefix(&self, under: &str) -> Option<String> {
        if !under.is_empty() && !under.strip_suffix('/').is_some_and(|inner| ObjectName::new(inner).is_some()) {
            return None;
        }
        let separator = if self.prefix.is_empty() { "" } else { "/" };
        Some(format!("{}{separator}{under}", self.prefix))
    }

    /// The name of a listed key relative to the prefix of the deployment, or `None` for a key that is not below the
    /// prefix or whose rest is not a checked name.
    #[must_use]
    pub(crate) fn name_of_key(&self, key: &str) -> Option<ObjectName> {
        let rest = if self.prefix.is_empty() { key } else { key.strip_prefix(self.prefix.as_str())?.strip_prefix('/')? };
        ObjectName::new(rest)
    }

    /// The object key of `hash` under the checked prefix (ruling 3); `None` for a text that is not a hash.
    #[must_use]
    pub fn object_key(&self, hash: &str) -> Option<String> {
        let is_hash = hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !is_hash {
            return None;
        }
        let separator = if self.prefix.is_empty() { "" } else { "/" };
        Some(format!("{}{separator}sha256/{}/{}/{hash}", self.prefix, &hash[0..2], &hash[2..4]))
    }
}
