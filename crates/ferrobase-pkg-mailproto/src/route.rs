//! The resolution of a recipient and the copies of a message (spec 11.1, 11.2; rulings 12 and 30 of the plan).
//!
//! Each function reads with the handle that it gets: the caller is the delivery path, which gives a `system()` handle,
//! because the routing decides who gets a message and a user handle reads only the rows that its rules show (ruling 12).

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{Expr, Row, Value};
use ferrobase_packages::package_data::{DataError, PackageData};

use crate::members::group_users;
use crate::model::{SpecialFolder, Verdict};
use crate::rows::{ADDRESSES, DOMAINS, MAILBOXES, eq, find_all, find_in, text};
use crate::settings::MailSettings;
use crate::store::deliver::{CopyTarget, StateTarget};

/// What one recipient address resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    /// An `addresses` row of a mailbox.
    Mailbox {
        /// The id of the mailbox.
        mailbox: String,
        /// The id of the `addresses` row (the base row of a sub-address).
        address: String,
    },
    /// An `addresses` row of a group with at least one member that can receive.
    Group {
        /// The id of the core group.
        group: String,
        /// The id of the `addresses` row.
        address: String,
    },
    /// `postmaster@` or `abuse@` with no row: the personal mailbox of each admin (ruling 30). With no admin, the caller
    /// answers as for `Unknown`.
    Admins,
}

/// Why a recipient does not resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    /// The domain is not a domain of the app with `inbound = true` (`550 5.7.1`).
    NotOurs,
    /// No row and no catch-all, a closed row, or a group with no member that can receive (`550 5.1.1`).
    Unknown,
    /// A read failed (`451 4.3.0`): the sender tries again. The text is the code of the failure; it holds no address.
    Lookup(String),
}

/// The local parts that resolve for each domain with no row (RFC 5321 section 4.5.1, RFC 2142).
const ROLE_NAMES: [&str; 2] = ["postmaster", "abuse"];

/// The role name of the lower-case local part `local`: the local part itself or the base of its sub-address (the part
/// before the first `separator`), when that is `postmaster` or `abuse`.
fn role_of(local: &str, separator: &str) -> Option<&'static str> {
    let base = if separator.is_empty() { None } else { local.split_once(separator).map(|(base, _)| base) };
    [Some(local), base].into_iter().flatten().find_map(|name| ROLE_NAMES.into_iter().find(|role| *role == name))
}

/// True when [`resolve`] reads `address` as a role address (`postmaster@`, `abuse@`, or a sub-address of one), in any
/// case. The domain is not checked: [`resolve`] refuses a domain that is not ours.
#[must_use]
pub fn is_role_address(address: &str, settings: &MailSettings) -> bool {
    normal_address(address).is_some_and(|normal| role_of(&normal.local, &settings.plus_separator).is_some())
}

/// The local part of the catch-all row.
const CATCH_ALL: &str = "*";

/// An address in the form of the rows: the local part in lower case, the domain in lower case and punycode.
pub(crate) struct NormalAddress {
    pub(crate) local: String,
    pub(crate) domain: String,
}

/// `address` in the form of the rows; `None` when it has no `@`, an empty side, or a domain that is not a domain name.
/// The split is at the last `@`. The whole address is made lower case: the rows hold lower case (spec 9.1), and the
/// lookups compare exactly, so a stored local part with an upper-case letter never matches. The local part is made lower
/// case in ASCII only: Unicode case rules fold other letters to ASCII (the Kelvin sign `K` is `k`), so that another text
/// would reach a stored ASCII address.
pub(crate) fn normal_address(address: &str) -> Option<NormalAddress> {
    let (local, domain) = address.rsplit_once('@')?;
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    if local.is_empty() || domain.is_empty() {
        return None;
    }
    let ascii = idna::uts46::Uts46::new()
        .to_ascii(domain.as_bytes(), idna::uts46::AsciiDenyList::STD3, idna::uts46::Hyphens::CheckFirstLast, idna::uts46::DnsLength::Ignore)
        .ok()?;
    if ascii.is_empty() || ascii.split('.').any(str::is_empty) {
        return None;
    }
    Some(NormalAddress { local: local.to_ascii_lowercase(), domain: ascii.to_ascii_lowercase() })
}

/// A failed read: `Lookup` with the code of the failure, never `Unknown` (spec 11.1: `451 4.3.0`).
fn lookup(error: &DataError) -> RouteError {
    tracing::warn!(event = "mail_route_lookup_failed", code = error.code(), "a read of the routing failed");
    RouteError::Lookup(error.code().to_string())
}

/// The `addresses` row of (`local`, `domain`), by an exact compare.
fn address_row(data: &PackageData, local: &str, domain: &str) -> Result<Option<Row>, RouteError> {
    let rows = find_all(data, ADDRESSES, Expr::And(vec![eq("local_part", local), eq("domain", domain)])).map_err(|error| lookup(&error))?;
    Ok(rows.into_iter().next())
}

/// The personal mailbox of each user of `users` that has one, by user id.
fn personal_mailboxes(data: &PackageData, users: &[String]) -> Result<BTreeMap<String, String>, DataError> {
    let mut mailboxes = BTreeMap::new();
    for row in find_in(data, MAILBOXES, "owner", users)? {
        if let (Some("personal"), Some(owner), Some(id)) = (text(&row, "kind"), text(&row, "owner"), text(&row, "id")) {
            mailboxes.entry(owner.to_string()).or_insert_with(|| id.to_string());
        }
    }
    Ok(mailboxes)
}

/// The personal mailbox of each member of `group` that has one (spec 11.2), in user id order.
fn group_mailboxes(data: &PackageData, group: &str) -> Result<Vec<String>, DataError> {
    let users = group_users(data, &[group.to_string()])?.remove(group).unwrap_or_default();
    Ok(personal_mailboxes(data, &users)?.into_values().collect())
}

/// The recipient of an `addresses` row: its mailbox, or its group when the group has a member that can receive.
fn recipient_of(data: &PackageData, row: &Row) -> Result<Recipient, RouteError> {
    let address = text(row, "id").unwrap_or_default().to_string();
    if let Some(mailbox) = text(row, "mailbox") {
        return Ok(Recipient::Mailbox { mailbox: mailbox.to_string(), address });
    }
    let Some(group) = text(row, "group_id") else {
        tracing::warn!(event = "mail_address_no_target", id = address.as_str(), "an addresses row has no mailbox and no group");
        return Err(RouteError::Unknown);
    };
    // A group with no member that can receive is unknown (spec 11.2).
    if group_mailboxes(data, group).map_err(|error| lookup(&error))?.is_empty() {
        return Err(RouteError::Unknown);
    }
    Ok(Recipient::Group { group: group.to_string(), address })
}

/// The recipient of `address` (spec 11.1). Blocking. `address` is any case: the whole address is made lower case, and the
/// domain is made punycode. The steps: the domain must be a row with `inbound = true`; a role name (`postmaster`,
/// `abuse`) or a sub-address of one goes to the row of the role name, else to the admins; an exact row; the base of a
/// sub-address (the part before the first `plusSeparator`); the catch-all. A closed row (G226) is `Unknown` at the exact,
/// base and catch-all steps, with no fall-through to a later step; a closed role row goes to the admins.
///
/// # Errors
/// See [`RouteError`]. A failed read is `Lookup`, never `Unknown`.
pub fn resolve(data: &PackageData, settings: &MailSettings, address: &str) -> Result<Recipient, RouteError> {
    let Some(NormalAddress { local, domain }) = normal_address(address) else { return Err(RouteError::NotOurs) };
    let domains = find_all(data, DOMAINS, eq("name", &domain)).map_err(|error| lookup(&error))?;
    let Some(domain_row) = domains.first() else { return Err(RouteError::NotOurs) };
    if domain_row.get("inbound") != Some(&Value::Bool(true)) {
        return Err(RouteError::NotOurs);
    }
    let Some(domain_id) = text(domain_row, "id") else { return Err(RouteError::NotOurs) };
    let separator = settings.plus_separator.as_str();
    let base = if separator.is_empty() { None } else { local.split_once(separator).map(|(base, _)| base) };
    // RFC 5321 section 4.5.1: `postmaster@` reaches a person for each domain, also when a catch-all exists. Only the row of
    // the role name itself may take it, and the addresses rule lets only a manager write that name; a row that an owner
    // writes for a sub-address of it (`postmaster+x`) is never read.
    // A closed role row goes to the admins as a missing one does: postmaster must reach someone (G226, ruling 22).
    if let Some(role) = role_of(&local, separator) {
        return match address_row(data, role, domain_id)? {
            Some(row) if !is_closed(&row) => recipient_of(data, &row),
            _ => Ok(Recipient::Admins),
        };
    }
    // A closed exact or base row is final: the mail of a person who left must not go to the owner of the catch-all.
    if let Some(row) = address_row(data, &local, domain_id)? {
        return open_recipient(data, &row);
    }
    if let Some(base) = base
        && let Some(row) = address_row(data, base, domain_id)?
    {
        return open_recipient(data, &row);
    }
    match address_row(data, CATCH_ALL, domain_id)? {
        Some(row) => open_recipient(data, &row),
        None => Err(RouteError::Unknown),
    }
}

/// True when the `addresses` row is closed (G226): it takes no mail and sends none.
pub(crate) fn is_closed(row: &Row) -> bool {
    row.get("closed") == Some(&Value::Bool(true))
}

/// The recipient of an `addresses` row, or `Unknown` when the row is closed.
fn open_recipient(data: &PackageData, row: &Row) -> Result<Recipient, RouteError> {
    if is_closed(row) {
        return Err(RouteError::Unknown);
    }
    recipient_of(data, row)
}

/// The copies of one message (spec 11.2): one for each mailbox that the recipients reach, in the order of the first
/// recipient that reaches it, with `delivered_to` the address row of that recipient, and one shared state target. A
/// group gives the personal mailbox of each member that has one; `Admins` gives the personal mailbox of each user of
/// `admins` that has one, with no `delivered_to` (ruling 30). The state target is unread and not flagged, in the junk
/// folder for a `Junk` verdict, else in the inbox. Blocking.
///
/// # Errors
/// `Lookup` when a read fails.
pub fn targets(
    data: &PackageData,
    admins: &[String],
    recipients: &[(String, Recipient)],
    verdict: Verdict,
) -> Result<Vec<CopyTarget>, RouteError> {
    let mut reached: Vec<(String, Option<String>)> = Vec::new();
    let mut seen = BTreeSet::new();
    for (_, recipient) in recipients {
        let mailboxes: Vec<(String, Option<String>)> = match recipient {
            Recipient::Mailbox { mailbox, address } => vec![(mailbox.clone(), Some(address.clone()))],
            Recipient::Group { group, address } => group_mailboxes(data, group)
                .map_err(|error| lookup(&error))?
                .into_iter()
                .map(|mailbox| (mailbox, Some(address.clone())))
                .collect(),
            Recipient::Admins => {
                personal_mailboxes(data, admins).map_err(|error| lookup(&error))?.into_values().map(|mailbox| (mailbox, None)).collect()
            }
        };
        for (mailbox, delivered_to) in mailboxes {
            // One copy for each mailbox: the first recipient in RCPT order gives `delivered_to`.
            if seen.insert(mailbox.clone()) {
                reached.push((mailbox, delivered_to));
            }
        }
    }
    let folder = if verdict == Verdict::Junk { SpecialFolder::Junk } else { SpecialFolder::Inbox };
    let state = StateTarget { folder, seen: false, flagged: false };
    Ok(reached.into_iter().map(|(mailbox, delivered_to)| CopyTarget { mailbox, delivered_to, state }).collect())
}
