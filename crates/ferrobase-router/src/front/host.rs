//! The host of a request and its route (plan 9-2, rulings 13 and 14; checklist 10).
//!
//! The org comes only from `Host`: for an absolute-form URI, from its authority too, and both must name the same host.
//! Two `Host` headers, none, or a bad one is 400. A port and one last dot are removed, and letters are made lower case.
use hyper::{HeaderMap, Uri, header::HOST};

use crate::store::{ARCHIVED_PREFIX, RESERVED_SLUGS};

/// The longest host name, in bytes.
const MAX_HOST: usize = 253;

/// The route of a host name (ruling 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostRoute {
    /// `<slug>.<base>`, with a slug that passes the org name rule and is not reserved.
    Org(String),
    /// The base domain itself.
    Apex,
    /// `www.<base>`.
    Www,
    /// A reserved name below the base domain, a name that is not an org name, or a name of more than one label below
    /// the base domain: the one 404.
    Reserved,
    /// A host outside the base domain (also an IP address): 421.
    Foreign,
}

/// Why a request has no host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostError {
    /// No `Host` header.
    Missing,
    /// Two or more `Host` headers.
    Double,
    /// A `Host` (or an authority) that is not a host name with an optional port.
    Bad,
    /// An absolute-form URI whose authority is not the host of `Host`.
    Differs,
}

/// The normal form of the host of a request: the one `Host` header, checked against the authority of an
/// absolute-form URI.
///
/// # Errors
///
/// A [`HostError`].
pub fn request_host(headers: &HeaderMap, uri: &Uri) -> Result<String, HostError> {
    let mut values = headers.get_all(HOST).iter();
    let Some(value) = values.next() else { return Err(HostError::Missing) };
    if values.next().is_some() {
        return Err(HostError::Double);
    }
    let host = value.to_str().ok().and_then(normal_host).ok_or(HostError::Bad)?;
    if let Some(authority) = uri.authority() {
        let named = normal_host(authority.as_str()).ok_or(HostError::Bad)?;
        if named != host {
            return Err(HostError::Differs);
        }
    }
    Ok(host)
}

/// The normal form of `text` (`name[:port]`): the port and one last dot removed, lower case. `None` for a text that
/// is not a host name, a bracketed IPv6 address or an IPv4 address with an optional port of digits.
#[must_use]
pub fn normal_host(text: &str) -> Option<String> {
    let (name, port) = match text.strip_prefix('[') {
        Some(rest) => {
            let (inside, after) = rest.split_once(']')?;
            inside.parse::<std::net::Ipv6Addr>().ok()?;
            (&text[..inside.len() + 2], after.strip_prefix(':'))
        }
        None => match text.rsplit_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (text, None),
        },
    };
    if let Some(port) = port
        && (port.is_empty() || port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit()) || port.parse::<u16>().is_err())
    {
        return None;
    }
    if name.starts_with('[') {
        return Some(name.to_ascii_lowercase());
    }
    let name = name.strip_suffix('.').unwrap_or(name);
    let valid = !name.is_empty()
        && name.len() <= MAX_HOST
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && !label.starts_with('-')
        });
    valid.then(|| name.to_ascii_lowercase())
}

/// The route of the normal host `host` below the base domain `base` (ruling 13).
#[must_use]
pub fn route(host: &str, base: &str) -> HostRoute {
    if host == base {
        return HostRoute::Apex;
    }
    let Some(label) = host.strip_suffix(base).and_then(|rest| rest.strip_suffix('.')) else { return HostRoute::Foreign };
    if label == "www" {
        return HostRoute::Www;
    }
    let reserved = RESERVED_SLUGS.contains(&label) || label.starts_with(ARCHIVED_PREFIX);
    if label.contains('.') || reserved || !ferrobase_shard_protocol::is_org_name(label) {
        return HostRoute::Reserved;
    }
    HostRoute::Org(label.to_string())
}
