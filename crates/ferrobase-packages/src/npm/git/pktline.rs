//! The ref advertisement of `info/refs?service=git-upload-pack` (protocol v0, pkt-line). The body comes from the
//! host of the repo, so it is hostile input: each form that git does not write is refused, and no error holds a name
//! or another piece of the body.

use std::collections::BTreeMap;

use super::super::NpmError;
use super::Sha40;
use super::spec::MAX_REF_BYTES;

/// The largest body of an advertisement, in bytes.
pub const MAX_REFS_BYTES: u64 = 16 * 1024 * 1024;
/// The most refs of an advertisement, `HEAD` included, peeled lines not.
pub const MAX_REFS: usize = 200_000;

const MEDIA_TYPE: &str = "application/x-git-upload-pack-advertisement";
const SERVICE_LINE: &[u8] = b"# service=git-upload-pack";
const SYMREF_HEAD: &[u8] = b"symref=HEAD:";
const PEELED: &str = "^{}";
/// The name of the one line of a repo with no ref.
const NO_REFS: &str = "capabilities^{}";
const ZERO_SHA: &str = "0000000000000000000000000000000000000000";

/// The refs of a repo.
#[derive(Debug, Clone)]
pub struct Advertisement {
    /// The ref that `HEAD` points at (`symref=HEAD:`); it is a key of `refs`.
    pub head: Option<String>,
    /// Each ref and its object.
    pub refs: BTreeMap<String, Sha40>,
    /// The commit of each annotated tag.
    pub peeled: BTreeMap<String, Sha40>,
}

fn refused(message: impl Into<String>) -> NpmError {
    NpmError::new("git_refs", message)
}

/// The next line of `rest`, or `None` for a flush (`0000`). A body that ends with no flush is cut, so it is refused.
fn next_line<'a>(rest: &mut &'a [u8]) -> Result<Option<&'a [u8]>, NpmError> {
    let bad_length = || refused("a line of the ref advertisement has a bad length");
    let (digits, after) = rest.split_first_chunk::<4>().ok_or_else(|| refused("the ref advertisement is cut"))?;
    // `from_str_radix` alone would take a `+`.
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err(bad_length());
    }
    let length = std::str::from_utf8(digits).ok().and_then(|text| usize::from_str_radix(text, 16).ok());
    let length = length.ok_or_else(bad_length)?;
    if length == 0 {
        *rest = after;
        return Ok(None);
    }
    // 1 to 3 are reserved, and 4 is a line with no content, which an advertisement does not have.
    let content = length.checked_sub(4).filter(|content| *content > 0).ok_or_else(bad_length)?;
    let (line, after) = after.split_at_checked(content).ok_or_else(bad_length)?;
    *rest = after;
    Ok(Some(line.strip_suffix(b"\n").unwrap_or(line)))
}

/// The SHA and the name of a ref line.
fn ref_line(line: &[u8]) -> Result<(Sha40, &str), NpmError> {
    let bad = || refused("a line of the ref advertisement is not \"<sha> <ref>\"");
    let (sha, name) = std::str::from_utf8(line).ok().and_then(|line| line.split_once(' ')).ok_or_else(bad)?;
    let sha = Sha40::parse(sha).map_err(|_| bad())?;
    let bare = name.strip_suffix(PEELED).unwrap_or(name);
    if !(1..=MAX_REF_BYTES).contains(&bare.len()) || bare.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return Err(refused("a ref name of the advertisement is empty, too long or has a space or a control character"));
    }
    Ok((sha, name))
}

/// The target of `symref=HEAD:` in the capabilities of the first ref line.
fn head_target(capabilities: &[u8]) -> Result<Option<String>, NpmError> {
    let mut targets = capabilities.split(|byte| *byte == b' ').filter_map(|cap| cap.strip_prefix(SYMREF_HEAD));
    let Some(target) = targets.next() else { return Ok(None) };
    if targets.next().is_some() {
        return Err(refused("the advertisement names HEAD twice"));
    }
    let target = std::str::from_utf8(target).map_err(|_| refused("the target of HEAD is not a ref name"))?;
    Ok(Some(target.to_owned()))
}

/// Reads the advertisement of `body`.
///
/// # Errors
/// `git_refs`.
pub fn parse_advertisement(body: &[u8], content_type: Option<&str>) -> Result<Advertisement, NpmError> {
    let media_type = content_type.and_then(|value| value.split(';').next()).map(str::trim);
    if !media_type.is_some_and(|value| value.eq_ignore_ascii_case(MEDIA_TYPE)) {
        return Err(refused(format!("the answer is not {MEDIA_TYPE}; is this a smart-HTTP git repo?")));
    }
    if u64::try_from(body.len()).map_or(true, |length| length > MAX_REFS_BYTES) {
        return Err(refused("the ref advertisement is larger than 16 MiB"));
    }
    let mut rest = body;
    if next_line(&mut rest)? != Some(SERVICE_LINE) || next_line(&mut rest)?.is_some() {
        return Err(refused("the ref advertisement does not start with the git-upload-pack service"));
    }
    let mut advertisement = Advertisement { head: None, refs: BTreeMap::new(), peeled: BTreeMap::new() };
    // The name of the line before, when it can have a peeled line.
    let mut previous: Option<&str> = None;
    let mut is_first = true;
    let mut is_empty_repo = false;
    while let Some(mut line) = next_line(&mut rest)? {
        if is_empty_repo {
            return Err(refused("an advertisement with no ref has another line"));
        }
        if is_first && let Some(nul) = line.iter().position(|byte| *byte == 0) {
            let (before, capabilities) = line.split_at(nul);
            line = before;
            advertisement.head = head_target(capabilities.get(1..).unwrap_or_default())?;
        }
        let (sha, name) = ref_line(line)?;
        if name == NO_REFS {
            if !is_first || sha.as_str() != ZERO_SHA {
                return Err(refused("the line of an empty repo is out of place"));
            }
            is_empty_repo = true;
        } else if sha.as_str() == ZERO_SHA {
            return Err(refused("a ref of the advertisement has the zero SHA"));
        } else if let Some(tag) = name.strip_suffix(PEELED) {
            if previous != Some(tag) || !tag.starts_with("refs/tags/") {
                return Err(refused("a peeled line of the advertisement does not follow its tag"));
            }
            advertisement.peeled.insert(tag.to_owned(), sha);
            previous = None;
        } else {
            if advertisement.refs.insert(name.to_owned(), sha).is_some() {
                return Err(refused("the advertisement has one ref twice"));
            }
            if advertisement.refs.len() > MAX_REFS {
                return Err(refused(format!("the advertisement has more than {MAX_REFS} refs")));
            }
            previous = Some(name);
        }
        is_first = false;
    }
    if !rest.is_empty() {
        return Err(refused("the ref advertisement has data after its end"));
    }
    if advertisement.head.as_ref().is_some_and(|head| !advertisement.refs.contains_key(head)) {
        return Err(refused("HEAD of the advertisement points at a ref that is not listed"));
    }
    Ok(advertisement)
}
