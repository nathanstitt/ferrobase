//! The SigV4 verifier of the test S3 server (feature `test-support`).
//!
//! It is written from the AWS documentation of query-string authentication ("Authenticating Requests: Using Query
//! Parameters (AWS Signature Version 4)"), not from `rusty-s3`, so that a fault of the signer is not a fault of the
//! checker too. The fact B3 holds it to the known answer of the AWS documentation. It holds no secret in its errors.
//!
//! The body of a request is not signed, by design: a presigned URL signs the payload as `UNSIGNED-PAYLOAD`, as S3 does,
//! so a changed body is not a fault of the signature and no test of this verifier expects one.

use data_encoding::HEXLOWER;
use hmac::{Hmac, Mac as _};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

/// The characters that SigV4 does not encode: the unreserved characters of RFC 3986.
const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";
/// The error text of a request that is past its life. The test server answers it with `AccessDenied`.
pub const EXPIRED: &str = "the URL is expired";
/// The longest life of a presigned URL, in seconds (7 days).
const MAX_LIFE_SECONDS: u64 = 604_800;

/// The parameters of the query that this verifier reads, each of which must be there exactly once.
struct Parts<'a> {
    credential: &'a str,
    date: &'a str,
    expires: &'a str,
    signed_headers: &'a str,
    signature: &'a str,
}

/// Checks a presigned URL by the AWS SigV4 rules of query-string authentication: the algorithm, the credential scope
/// (`<key>/<yyyymmdd>/<region>/s3/aws4_request`), the date, the life (1 to 604 800 s), the signed headers (`host` and
/// each other signed header present in `headers`), the canonical request (`UNSIGNED-PAYLOAD`) and the signature,
/// compared in constant time; `now_ms` must be in [date, date + life].
///
/// `path` and `query` are the raw text of the request (percent-encoded as received); `host` is the `Host` header.
///
/// # Errors
/// The rule that the request breaks, as a fixed text with no part of a secret. A request that has a good signature and
/// is past its life gives [`EXPIRED`].
#[expect(clippy::too_many_arguments, reason = "each argument is one input of the check; a struct would only rename them")]
pub fn verify_presigned(
    method: &str,
    host: &str,
    path: &str,
    query: &str,
    headers: &http::HeaderMap,
    key: &str,
    secret: &str,
    region: &str,
    now_ms: i64,
) -> Result<(), &'static str> {
    let pairs = split_query(query)?;
    let parts = read_parts(&pairs)?;
    if find(&pairs, "X-Amz-Algorithm") != Some(ALGORITHM) {
        return Err("the algorithm is not AWS4-HMAC-SHA256");
    }
    let scope_date = check_credential(parts.credential, key, region)?;
    if parts.date.get(..8) != Some(scope_date) {
        return Err("the date is not the date of the credential scope");
    }
    let signed_at_ms = parse_date_ms(parts.date).ok_or("the date is not valid")?;
    let life = parse_life(parts.expires)?;
    let canonical_headers = canonical_headers(parts.signed_headers, host, headers)?;
    check_payload_header(headers)?;

    let canonical_request = format!(
        "{method}\n{uri}\n{query}\n{canonical_headers}\n{signed}\n{UNSIGNED_PAYLOAD}",
        uri = canonical_uri(path)?,
        query = canonical_query(&pairs),
        signed = parts.signed_headers,
    );
    let scope = format!("{scope_date}/{region}/s3/aws4_request");
    let to_sign = format!(
        "{ALGORITHM}\n{date}\n{scope}\n{hash}",
        date = parts.date,
        hash = HEXLOWER.encode(&Sha256::digest(canonical_request.as_bytes())),
    );
    let expected = HEXLOWER.encode(&signature_of(secret, scope_date, region, &to_sign)?);
    // Both texts are 64 bytes when the signature is well formed; a text of another length is refused before the compare.
    if parts.signature.len() != expected.len() || !bool::from(parts.signature.as_bytes().ct_eq(expected.as_bytes())) {
        return Err("the signature does not match");
    }

    let life_ms = i64::try_from(life).map_err(|_| "the life is not valid")?.saturating_mul(1000);
    if now_ms < signed_at_ms {
        return Err("the URL is signed for a time that has not come");
    }
    if now_ms > signed_at_ms.saturating_add(life_ms) {
        return Err(EXPIRED);
    }
    Ok(())
}

/// The query as `(name, value)` pairs, decoded. A `+` is a plus: SigV4 encodes a space as `%20`. A name or a value that
/// is not UTF-8 after the decode is refused: a lossy decode would make two different byte strings one canonical text.
fn split_query(query: &str) -> Result<Vec<(String, String)>, &'static str> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            Ok((decode(name)?, decode(value)?))
        })
        .collect()
}

fn decode(text: &str) -> Result<String, &'static str> {
    percent_decode_str(text).decode_utf8().map(std::borrow::Cow::into_owned).map_err(|_| "the query is not UTF-8")
}

fn find<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs.iter().find(|(found, _)| found == name).map(|(_, value)| value.as_str())
}

/// Each `X-Amz-*` parameter is there once at most: a second copy would let a request carry one value to the signer and
/// another to the checker.
fn read_parts(pairs: &[(String, String)]) -> Result<Parts<'_>, &'static str> {
    for (name, _) in pairs {
        if name.to_ascii_lowercase().starts_with("x-amz-") && pairs.iter().filter(|(other, _)| other == name).count() > 1 {
            return Err("a parameter of the signature is given twice");
        }
    }
    let get = |name: &str| find(pairs, name).ok_or("a parameter of the signature is missing");
    Ok(Parts {
        credential: get("X-Amz-Credential")?,
        date: get("X-Amz-Date")?,
        expires: get("X-Amz-Expires")?,
        signed_headers: get("X-Amz-SignedHeaders")?,
        signature: get("X-Amz-Signature")?,
    })
}

/// The credential is `<key>/<yyyymmdd>/<region>/s3/aws4_request`; the key may hold `/`, so the scope is read from the end.
/// Gives the date of the scope.
fn check_credential<'a>(credential: &'a str, key: &str, region: &str) -> Result<&'a str, &'static str> {
    let mut from_end = credential.rsplitn(5, '/');
    let (Some(terminator), Some(service), Some(scope_region), Some(date), Some(scope_key)) =
        (from_end.next(), from_end.next(), from_end.next(), from_end.next(), from_end.next())
    else {
        return Err("the credential has not the form of a scope");
    };
    if terminator != "aws4_request" || service != "s3" {
        return Err("the credential scope is not for s3");
    }
    if scope_region != region {
        return Err("the credential scope has another region");
    }
    if scope_key != key {
        return Err("the credential has another access key id");
    }
    if date.len() != 8 || !date.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("the date of the credential scope is not valid");
    }
    Ok(date)
}

fn parse_life(text: &str) -> Result<u64, &'static str> {
    if text.is_empty() || text.len() > 9 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("the life is not a number");
    }
    let life: u64 = text.parse().map_err(|_| "the life is not a number")?;
    if (1..=MAX_LIFE_SECONDS).contains(&life) { Ok(life) } else { Err("the life is not between 1 and 604800 seconds") }
}

/// The canonical headers: each signed header as `name:value\n`, in the order of `X-Amz-SignedHeaders`, which must be
/// sorted, with `host` in it. The `host` value is `host`; each other header must be in `headers`.
fn canonical_headers(signed: &str, host: &str, headers: &http::HeaderMap) -> Result<String, &'static str> {
    let names: Vec<&str> = signed.split(';').collect();
    if names.iter().any(|name| name.is_empty() || name.bytes().any(|byte| byte.is_ascii_uppercase())) {
        return Err("the signed headers are not lower case names");
    }
    if !names.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err("the signed headers are not sorted");
    }
    if !names.contains(&"host") {
        return Err("the host is not a signed header");
    }
    let mut canonical = String::new();
    for name in names {
        let value = if name == "host" {
            host.trim().to_string()
        } else {
            let mut values = Vec::new();
            for value in headers.get_all(name) {
                let text = value.to_str().map_err(|_| "a signed header is not text")?;
                values.push(collapse_spaces(text));
            }
            if values.is_empty() {
                return Err("a signed header is not in the request");
            }
            values.join(",")
        };
        canonical.push_str(name);
        canonical.push(':');
        canonical.push_str(&value);
        canonical.push('\n');
    }
    Ok(canonical)
}

/// The value of a header with the spaces at its ends cut and each run of spaces made one.
fn collapse_spaces(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A request can carry the hash of its payload. A presigned URL signs `UNSIGNED-PAYLOAD`, so another value is a
/// request whose payload the signature does not cover.
fn check_payload_header(headers: &http::HeaderMap) -> Result<(), &'static str> {
    match headers.get("x-amz-content-sha256") {
        None => Ok(()),
        Some(value) if value.as_bytes() == UNSIGNED_PAYLOAD.as_bytes() => Ok(()),
        Some(_) => Err("the payload hash is not UNSIGNED-PAYLOAD"),
    }
}

/// Each segment of the path, decoded and encoded again once (S3 does not encode twice).
fn canonical_uri(path: &str) -> Result<String, &'static str> {
    if !path.starts_with('/') {
        return Err("the path does not start with a slash");
    }
    let segments: Vec<String> = path
        .split('/')
        .map(|segment| {
            let decoded: Vec<u8> = percent_decode_str(segment).collect();
            utf8_percent_encode_bytes(&decoded)
        })
        .collect();
    Ok(segments.join("/"))
}

fn utf8_percent_encode_bytes(bytes: &[u8]) -> String {
    percent_encoding::percent_encode(bytes, UNRESERVED).to_string()
}

/// The parameters but the signature, with names and values encoded, sorted by name and then by value.
fn canonical_query(pairs: &[(String, String)]) -> String {
    let mut encoded: Vec<(String, String)> = pairs
        .iter()
        .filter(|(name, _)| name != "X-Amz-Signature")
        .map(|(name, value)| (utf8_percent_encode(name, UNRESERVED).to_string(), utf8_percent_encode(value, UNRESERVED).to_string()))
        .collect();
    encoded.sort();
    encoded.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("&")
}

/// `HMAC(HMAC(HMAC(HMAC("AWS4" + secret, date), region), "s3"), "aws4_request")`, then the HMAC of the string to sign.
fn signature_of(secret: &str, date: &str, region: &str, to_sign: &str) -> Result<Vec<u8>, &'static str> {
    let hmac = |key: &[u8], data: &[u8]| -> Result<Vec<u8>, &'static str> {
        let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).map_err(|_| "the key cannot be used")?;
        mac.update(data);
        Ok(mac.finalize().into_bytes().to_vec())
    };
    let seed = format!("AWS4{secret}");
    let by_date = hmac(seed.as_bytes(), date.as_bytes())?;
    let by_region = hmac(&by_date, region.as_bytes())?;
    let by_service = hmac(&by_region, b"s3")?;
    let signing_key = hmac(&by_service, b"aws4_request")?;
    hmac(&signing_key, to_sign.as_bytes())
}

/// `yyyymmddThhmmssZ` as milliseconds since the epoch; `None` for another form or a date that does not exist.
fn parse_date_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 16 || bytes[8] != b'T' || bytes[15] != b'Z' {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = text.get(from..to)?;
        if part.bytes().all(|byte| byte.is_ascii_digit()) { part.parse().ok() } else { None }
    };
    let (year, month, day) = (number(0, 4)?, number(4, 6)?, number(6, 8)?);
    let (hour, minute, second) = (number(9, 11)?, number(11, 13)?, number(13, 15)?);
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a civil date (the algorithm of H. Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_of_the_aws_example() {
        assert_eq!(parse_date_ms("20130524T000000Z"), Some(1_369_353_600_000));
        assert_eq!(parse_date_ms("19700101T000000Z"), Some(0));
        assert_eq!(parse_date_ms("20000229T235959Z"), Some(951_868_799_000));
        assert_eq!(parse_date_ms("20010229T000000Z"), None);
        assert_eq!(parse_date_ms("20130524T000000"), None);
        assert_eq!(parse_date_ms("2013052aT000000Z"), None);
    }
}
