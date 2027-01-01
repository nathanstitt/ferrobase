//! The members of a mailbox and the addresses that a user may send as (spec 9.1, 9.2, 16; rulings 9 and 44 of the plan).
//!
//! A user is a member of a mailbox through a direct `members` row or through a row of a group that has a core
//! `group_members` row of the user. Each function reads with the handle that it gets: the caller gives a `system()`
//! handle, because a user handle reads only the rows that its rules show.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::{Expr, Row};
use ferrobase_packages::package_data::{DataError, PackageData};

use crate::model::MemberRole;
use crate::route::{NormalAddress, normal_address};
use crate::rows::{ADDRESSES, DOMAINS, GROUP_MEMBERS, MEMBERS, USERS, eq, find_all, find_in, no_mail_user, text};

/// The answer of [`send_as`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendAs {
    /// The user is an `owner` or a `member` of the mailbox of the address.
    Allowed {
        /// The id of the mailbox of the address.
        mailbox: String,
        /// The id of the `addresses` row.
        address_id: String,
    },
    /// The user is only a `reader` of the mailbox of the address: a reader cannot send (spec 9.1).
    Reader,
    /// Each other case: no such address, a group address, the catch-all, a guest, a deleted user, or a user who is not a
    /// member.
    Denied,
}

/// The rank of a role: a higher role has a higher rank (ruling 44).
fn rank(role: MemberRole) -> u8 {
    match role {
        MemberRole::Owner => 3,
        MemberRole::Member => 2,
        MemberRole::Reader => 1,
    }
}

/// Puts `role` for `key` in `into`, when it is higher than the role there.
fn keep_highest(into: &mut BTreeMap<String, MemberRole>, key: &str, role: MemberRole) {
    match into.get(key) {
        Some(held) if rank(*held) >= rank(role) => {}
        _ => {
            into.insert(key.to_string(), role);
        }
    }
}

/// The role of a `members` row; `None` for a role that is not known (the row is not used, so it gives no right).
fn role_of(row: &Row) -> Option<MemberRole> {
    let role = text(row, "role").and_then(MemberRole::parse);
    if role.is_none() {
        tracing::warn!(
            event = "mail_member_role_unknown",
            id = text(row, "id").unwrap_or(""),
            "a members row has a role that is not known"
        );
    }
    role
}

/// The users of each group of `groups`, by group id.
pub(crate) fn group_users(data: &PackageData, groups: &[String]) -> Result<BTreeMap<String, Vec<String>>, DataError> {
    let mut users: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in find_in(data, GROUP_MEMBERS, "group_id", groups)? {
        if let (Some(group), Some(user)) = (text(&row, "group_id"), text(&row, "user")) {
            users.entry(group.to_string()).or_default().push(user.to_string());
        }
    }
    Ok(users)
}

/// The users of `users` that are no users of mail: the guests and the deleted users ([`no_mail_user`]).
fn no_mail_users(data: &PackageData, users: &[String]) -> Result<BTreeSet<String>, DataError> {
    Ok(find_in(data, USERS, "id", users)?
        .iter()
        .filter(|row| no_mail_user(row))
        .filter_map(|row| text(row, "id"))
        .map(str::to_string)
        .collect())
}

/// Each user of `mailbox`, one time, with the highest role of its direct rows and of its groups' rows (ruling 44), in
/// user id order. A row with a role that is not known is not used. A guest is never a user of a mailbox (spec 11.3: a
/// guest reads and writes nothing of a mailbox), and a deleted user is none either (core spec 6a), whatever rows name
/// them, so neither is ever a writer.
///
/// # Errors
/// The read errors of `data`.
pub fn mailbox_users(data: &PackageData, mailbox: &str) -> Result<Vec<(String, MemberRole)>, DataError> {
    let rows = find_all(data, MEMBERS, eq("mailbox", mailbox))?;
    let mut users = BTreeMap::new();
    let mut group_roles: Vec<(String, MemberRole)> = Vec::new();
    for row in &rows {
        let Some(role) = role_of(row) else { continue };
        if let Some(user) = text(row, "user") {
            keep_highest(&mut users, user, role);
        } else if let Some(group) = text(row, "group_id") {
            group_roles.push((group.to_string(), role));
        }
    }
    let groups: Vec<String> = group_roles.iter().map(|(group, _)| group.clone()).collect();
    let in_groups = group_users(data, &groups)?;
    for (group, role) in group_roles {
        for user in in_groups.get(&group).into_iter().flatten() {
            keep_highest(&mut users, user, role);
        }
    }
    let ids: Vec<String> = users.keys().cloned().collect();
    let out = no_mail_users(data, &ids)?;
    Ok(users.into_iter().filter(|(user, _)| !out.contains(user)).collect())
}

/// Each mailbox of `user`, one time, with the highest role of the user's direct rows and of its groups' rows, in mailbox
/// id order. A guest has none (spec 11.3), and a deleted user has none (core spec 6a).
///
/// # Errors
/// The read errors of `data`.
pub fn user_mailboxes(data: &PackageData, user: &str) -> Result<Vec<(String, MemberRole)>, DataError> {
    if !no_mail_users(data, &[user.to_string()])?.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = find_all(data, MEMBERS, eq("user", user))?;
    let groups: Vec<String> =
        find_all(data, GROUP_MEMBERS, eq("user", user))?.iter().filter_map(|row| text(row, "group_id")).map(str::to_string).collect();
    rows.extend(find_in(data, MEMBERS, "group_id", &groups)?);
    let mut mailboxes = BTreeMap::new();
    for row in &rows {
        if let (Some(mailbox), Some(role)) = (text(row, "mailbox"), role_of(row)) {
            keep_highest(&mut mailboxes, mailbox, role);
        }
    }
    Ok(mailboxes.into_iter().collect())
}

/// The role of `user` in `mailbox`: the highest of its direct rows and of its groups' rows; `None` for no row.
fn role_in(data: &PackageData, user: &str, mailbox: &str) -> Result<Option<MemberRole>, DataError> {
    Ok(user_mailboxes(data, user)?.into_iter().find(|(held, _)| held == mailbox).map(|(_, role)| role))
}

/// Whether `user` is a writer of `mailbox` (the `writer` term of the schema): an `owner` or a `member`, direct or through
/// a group. A reader, a guest, a deleted user and a user with no row are not.
///
/// # Errors
/// The read errors of `data`.
pub(crate) fn is_writer(data: &PackageData, user: &str, mailbox: &str) -> Result<bool, DataError> {
    Ok(matches!(role_in(data, user, mailbox)?, Some(MemberRole::Owner | MemberRole::Member)))
}

/// Whether `user` may send as `address` (spec 16, ruling 22): an address row of a mailbox where the user is an `owner` or
/// a `member`. The whole address is made lower case and is looked up with an exact compare, so a stored local part with
/// an upper-case letter never matches. A group address, the catch-all (`*`), a closed address (G226), a guest and a
/// deleted user are always `Denied`; a sub-address is not the base address.
///
/// # Errors
/// The read errors of `data`.
pub fn send_as(data: &PackageData, user: &str, address: &str) -> Result<SendAs, DataError> {
    let Some(NormalAddress { local, domain }) = normal_address(address) else { return Ok(SendAs::Denied) };
    // The catch-all row is not an address: nobody sends as `*`.
    if local == "*" {
        return Ok(SendAs::Denied);
    }
    // A guest never sends (spec 11.3: a guest has no mail), and a deleted user never sends (core spec 6a), whatever rows
    // name them.
    let Some(account) = data.get(USERS, user)? else { return Ok(SendAs::Denied) };
    if no_mail_user(&account) {
        return Ok(SendAs::Denied);
    }
    let Some(domain_row) = find_all(data, DOMAINS, eq("name", &domain))?.into_iter().next() else { return Ok(SendAs::Denied) };
    let Some(domain_id) = text(&domain_row, "id") else { return Ok(SendAs::Denied) };
    let Some(row) = find_all(data, ADDRESSES, Expr::And(vec![eq("local_part", &local), eq("domain", domain_id)]))?.into_iter().next()
    else {
        return Ok(SendAs::Denied);
    };
    // A closed address sends no mail (G226, ruling 22), also for an identity that was made before the close.
    if crate::route::is_closed(&row) {
        return Ok(SendAs::Denied);
    }
    // A group cannot send (spec 11.2): only an address of a mailbox can be sent as.
    let (Some(address_id), Some(mailbox)) = (text(&row, "id"), text(&row, "mailbox")) else { return Ok(SendAs::Denied) };
    Ok(match role_in(data, user, mailbox)? {
        Some(MemberRole::Owner | MemberRole::Member) => {
            SendAs::Allowed { mailbox: mailbox.to_string(), address_id: address_id.to_string() }
        }
        Some(MemberRole::Reader) => SendAs::Reader,
        None => SendAs::Denied,
    })
}
