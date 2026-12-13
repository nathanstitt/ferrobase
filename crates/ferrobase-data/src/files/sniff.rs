//! The stored type of an upload and the checks of a name (plan 1e-2, rulings 15 and 16).

/// The stored type: the type that `infer` finds in the first bytes (lower case); else the claim of the client, when it is
/// a `type/subtype` of token characters (parameters dropped, lower case) in at most 255 bytes; else
/// `application/octet-stream`.
#[must_use]
pub fn sniff(first: &[u8], claimed: Option<&str>) -> String {
    if let Some(kind) = infer::get(first) {
        return kind.mime_type().to_ascii_lowercase();
    }
    claimed.and_then(claimed_type).unwrap_or_else(|| "application/octet-stream".to_string())
}

/// The most bytes of a claimed type.
const MAX_CLAIM_BYTES: usize = 255;

/// Checks a type that the caller claims for a file: at most 255 bytes, and a `type/subtype` that [`sniff`] accepts (with
/// parameters or not). `sniff` falls back to `application/octet-stream` for a claim that is not good; a caller that
/// wants the refusal asks here first.
///
/// # Errors
/// The message for the caller.
pub fn check_claim(claim: &str) -> Result<(), String> {
    if claimed_type(claim).is_some() {
        return Ok(());
    }
    Err(format!("the type of a file is a type/subtype of at most {MAX_CLAIM_BYTES} bytes"))
}

/// The claim as a stored type; `None` for a claim over 255 bytes (parameters included) or one that is no `type/subtype`.
/// The one rule of the upload route and of `files.put`: both give `application/octet-stream` for `None`.
fn claimed_type(claim: &str) -> Option<String> {
    if claim.len() > MAX_CLAIM_BYTES {
        return None;
    }
    let claim = claim.split(';').next()?.trim().to_ascii_lowercase();
    let (kind, subtype) = claim.split_once('/')?;
    (is_token(kind) && is_token(subtype)).then_some(claim)
}

/// A token of RFC 9110 without `*`: a stored type is never a wildcard.
fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'+-.^_`|~".contains(&byte))
}

/// Whether a download of this type may be `inline`: `image/*` other than `image/svg+xml`, `application/pdf`, `audio/*`,
/// `video/*` and `text/plain`. An allow list: HTML, SVG and XML are never inline.
#[must_use]
pub fn inline_type(file_type: &str) -> bool {
    match file_type.split_once('/') {
        Some(("image", subtype)) => subtype != "svg+xml",
        Some(("audio" | "video", _)) => true,
        _ => matches!(file_type, "application/pdf" | "text/plain"),
    }
}

/// Checks a file name: 1 to 255 bytes, no control character.
///
/// # Errors
/// The message for the client.
pub fn check_name(name: &str) -> Result<(), String> {
    let good = (1..=255).contains(&name.len()) && !name.chars().any(|character| character < '\u{20}' || character == '\u{7f}');
    if good {
        return Ok(());
    }
    Err("the file name is 1 to 255 bytes of text with no control character".to_string())
}
