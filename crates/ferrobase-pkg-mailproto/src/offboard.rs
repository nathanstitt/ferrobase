//! The offboard step of mail (plan offboard, D6; rulings C2, C5, C6): in the transaction of a user delete, the leaver's
//! identities go; in Transfer mode the `rule` addresses of the leaver's personal mailbox go and its `manual` addresses go
//! to the personal mailbox of the new owner; in Keep mode each `rule` and `manual` address of it is closed in place
//! (`closed = true`, `source = 'manual'`, same mailbox). The new owner becomes an owner of each shared mailbox that has
//! the leaver as its only owner (Transfer only). The old mail of the personal mailbox stays, and nobody gets access to
//! it: the step adds no member row to the personal mailbox.
//!
//! Keep mode deletes no address (G226, ruling 20 of the mail-gaps plan): a delete sets `delivered_to` to null in each
//! message that names the address, and for a busy address that rewrite is over the change cap of one write, so the whole
//! user delete failed. A close writes one row. A closed row takes no mail and keeps its name; a manager can reopen it.
//!
//! The step reads only through [`OffboardContext::read`] (bound SQL under the layer of the package) and writes only
//! through [`OffboardContext::write`]. Any other database handle sends a command to the writer, which runs this step,
//! so the call would wait for itself forever (plan offboard, F5). Each refusal comes before the first write, and all the
//! writes are one call, so the step writes all or nothing; a refusal or a failure rolls back the whole delete.
//!
//! A dry run (C5) does the same writes and gives the same counts: core rolls the transaction back. A self-delete (C6)
//! is Keep mode.

use ferrobase_data::{CollectionName, OffboardCounts, OffboardError, Op, RowId, Value};
use ferrobase_packages::offboard::OffboardContext;
use rusqlite::{Connection, params};

use crate::ids::RowIds;
use crate::model::MemberRole;
use crate::reconcile::owner_member_row;
use crate::rows::{ADDRESSES, IDENTITIES, MEMBERS};

/// The core role of a guest.
const GUEST: &str = "guest";

/// The refusal reason of a new owner who is a guest (D6).
pub const TARGET_GUEST: &str = "mail_target_guest";

/// The refusal reason of a new owner with no personal mailbox (D6).
pub const TARGET_NO_MAILBOX: &str = "mail_target_no_mailbox";

/// The `manual` and the `rule` addresses of the personal mailboxes of the user ?1, in id order.
const PERSONAL_ADDRESSES: &str = "SELECT a.\"id\", a.\"source\" FROM \"mailproto_addresses\" a \
     JOIN \"mailproto_mailboxes\" b ON b.\"id\" = a.\"mailbox\" \
     WHERE b.\"kind\" = 'personal' AND b.\"owner\" = ?1 ORDER BY a.\"id\"";

/// The identities that the delete of the user ?1 removes: the user's own, and each identity (of any user) that sends
/// from a personal mailbox of the user or with an address of it. Those addresses are closed, go, or move to another
/// mailbox, so an identity of them would send as a closed address or name a mailbox that the address left.
const GONE_IDENTITIES: &str = "SELECT i.\"id\" FROM \"mailproto_identities\" i WHERE i.\"user\" = ?1 \
     OR i.\"mailbox\" IN (SELECT b.\"id\" FROM \"mailproto_mailboxes\" b WHERE b.\"kind\" = 'personal' AND b.\"owner\" = ?1) \
     OR i.\"address\" IN (SELECT a.\"id\" FROM \"mailproto_addresses\" a JOIN \"mailproto_mailboxes\" b ON b.\"id\" = a.\"mailbox\" \
         WHERE b.\"kind\" = 'personal' AND b.\"owner\" = ?1) \
     ORDER BY i.\"id\"";

/// The shared mailboxes whose only owner is the user ?1, in id order. The user has a direct `owner` row, and no other
/// `owner` row is of a group or of a user of mail (not a guest, not deleted). This is the owner count of the reconciler
/// (`mail_shared_no_owner`): a deleted user's owner row stays but counts as no owner. The leaver is still live in the
/// transaction, so the leaver's row is left out by id.
const SOLE_OWNED: &str = "SELECT DISTINCT m.\"mailbox\" FROM \"mailproto_members\" m \
     JOIN \"mailproto_mailboxes\" b ON b.\"id\" = m.\"mailbox\" \
     WHERE m.\"user\" = ?1 AND m.\"group_id\" IS NULL AND m.\"role\" = 'owner' AND b.\"kind\" = 'shared' \
     AND NOT EXISTS (SELECT 1 FROM \"mailproto_members\" o WHERE o.\"mailbox\" = m.\"mailbox\" AND o.\"role\" = 'owner' \
         AND (o.\"group_id\" IS NOT NULL OR (o.\"user\" != ?1 AND NOT EXISTS (SELECT 1 FROM \"users\" u \
             WHERE u.\"id\" = o.\"user\" AND (u.\"role\" = 'guest' OR u.\"deleted\" != 0))))) \
     ORDER BY m.\"mailbox\"";

/// The personal mailbox of the user ?1: the first by id.
const PERSONAL_MAILBOX: &str =
    "SELECT \"id\" FROM \"mailproto_mailboxes\" WHERE \"kind\" = 'personal' AND \"owner\" = ?1 ORDER BY \"id\" LIMIT 1";

/// The direct member row of the user ?2 in the mailbox ?1 (the unique index allows one).
const DIRECT_ROW: &str =
    "SELECT \"id\" FROM \"mailproto_members\" WHERE \"mailbox\" = ?1 AND \"user\" = ?2 AND \"group_id\" IS NULL LIMIT 1";

/// What the reads found for the leaver.
struct Found {
    /// The `manual` addresses of the leaver's personal mailboxes.
    manual: Vec<String>,
    /// The `rule` addresses of the leaver's personal mailboxes.
    rule: Vec<String>,
    /// The identities that go.
    identities: Vec<String>,
    /// The shared mailboxes with the leaver as the only owner.
    sole_owned: Vec<String>,
}

/// What the reads found for the new owner.
struct Heir {
    /// The id of the new owner.
    id: String,
    /// The personal mailbox of the new owner.
    personal: Option<String>,
    /// For each sole-owned mailbox, the id of the direct member row of the new owner, when it has one.
    rows: Vec<(String, Option<String>)>,
}

/// The step: see the module text. `ids` gives the id of a new member row.
pub(crate) fn run(cx: &mut OffboardContext<'_, '_>, ids: &dyn RowIds) -> Result<OffboardCounts, OffboardError> {
    let leaver = cx.user().id.as_str().to_string();
    // A self-delete never hands the rows over (C6), also if a new owner reached the step.
    let to = if cx.self_delete() { None } else { cx.to().map(|to| (to.id.as_str().to_string(), to.role.clone())) };
    let found = cx.read(|conn| find(conn, &leaver))?;
    let heir = match &to {
        Some((id, role)) => {
            refuse_for(role, &found)?;
            let heir = cx.read(|conn| heir_of(conn, id, &found.sole_owned))?;
            if !found.manual.is_empty() && heir.personal.is_none() {
                return Err(refused(TARGET_NO_MAILBOX, "the new owner has no personal mailbox yet, so the addresses cannot move to it"));
            }
            Some(heir)
        }
        None => None,
    };
    let (ops, counts) = ops_of(&found, heir.as_ref(), ids)?;
    if !ops.is_empty() {
        cx.write(ops)?;
    }
    Ok(counts)
}

/// Refuses a new owner who is a guest when the step would give the guest an address or a mailbox: a guest is no user of
/// mail (spec 11.3).
fn refuse_for(role: &str, found: &Found) -> Result<(), OffboardError> {
    if role == GUEST && (!found.manual.is_empty() || !found.sole_owned.is_empty()) {
        return Err(refused(TARGET_GUEST, "a guest cannot take over addresses or shared mailboxes; choose a member as the new owner"));
    }
    Ok(())
}

fn refused(code: &str, message: &str) -> OffboardError {
    OffboardError::Refused { code: code.to_string(), message: message.to_string() }
}

/// The reads of the leaver's rows.
fn find(conn: &Connection, leaver: &str) -> rusqlite::Result<Found> {
    let mut manual = Vec::new();
    let mut rule = Vec::new();
    let mut statement = conn.prepare(PERSONAL_ADDRESSES)?;
    let rows = statement.query_map(params![leaver], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, source) = row?;
        if source == "rule" { rule.push(id) } else { manual.push(id) }
    }
    let identities = ids_of(conn, GONE_IDENTITIES, leaver)?;
    let sole_owned = ids_of(conn, SOLE_OWNED, leaver)?;
    Ok(Found { manual, rule, identities, sole_owned })
}

/// The reads of the new owner `heir`: the personal mailbox, and the direct row in each mailbox of `sole_owned`.
fn heir_of(conn: &Connection, heir: &str, sole_owned: &[String]) -> rusqlite::Result<Heir> {
    let personal = ids_of(conn, PERSONAL_MAILBOX, heir)?.into_iter().next();
    let mut statement = conn.prepare(DIRECT_ROW)?;
    let mut rows = Vec::new();
    for mailbox in sole_owned {
        let mut found = statement.query_map(params![mailbox, heir], |row| row.get::<_, String>(0))?;
        let direct = found.next().transpose()?;
        rows.push((mailbox.clone(), direct));
    }
    Ok(Heir { id: heir.to_string(), personal, rows })
}

/// The first column (a text) of each row of `sql` with the parameter `value`.
fn ids_of(conn: &Connection, sql: &str, value: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map(params![value], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// The ops of the step and its counts (only the counts that are not zero). The identities go first, so that no
/// cascade of an address delete removes an identity that the count did not see. Keep mode (no `heir`) closes each
/// `rule` and `manual` address in place (`{closed: true, source: 'manual'}`) and deletes none: a delete would rewrite
/// `delivered_to` of each message that names the address (G226, ruling 20). Transfer mode deletes the `rule` addresses
/// and moves the `manual` ones.
fn ops_of(found: &Found, heir: Option<&Heir>, ids: &dyn RowIds) -> Result<(Vec<Op>, OffboardCounts), OffboardError> {
    let (identities, addresses, members) = (collection(IDENTITIES)?, collection(ADDRESSES)?, collection(MEMBERS)?);
    let delete = |collection: &CollectionName, id: &str| Op::Delete { collection: collection.clone(), id: RowId::from(id.to_string()) };
    let close = |id: &str| {
        let set =
            [("closed".to_string(), Value::Bool(true)), ("source".to_string(), Value::Text("manual".to_string()))].into_iter().collect();
        Op::Update { collection: addresses.clone(), id: RowId::from(id.to_string()), set }
    };
    let mut ops: Vec<Op> = found.identities.iter().map(|id| delete(&identities, id)).collect();
    match heir {
        Some(_) => ops.extend(found.rule.iter().map(|id| delete(&addresses, id))),
        None => ops.extend(found.rule.iter().map(|id| close(id))),
    }
    let mut counts = OffboardCounts::new();
    let mut moved = 0;
    let mut closed = found.rule.len();
    match heir.and_then(|heir| heir.personal.as_deref()) {
        Some(mailbox) => {
            for id in &found.manual {
                let set = [("mailbox".to_string(), Value::Text(mailbox.to_string()))].into_iter().collect();
                ops.push(Op::Update { collection: addresses.clone(), id: RowId::from(id.clone()), set });
            }
            moved = found.manual.len();
        }
        None => {
            ops.extend(found.manual.iter().map(|id| close(id)));
            closed += found.manual.len();
        }
    }
    let mut handed_over = 0;
    let rows = heir.map(|heir| heir.rows.iter().map(move |row| (heir, row))).into_iter().flatten();
    for (heir, (mailbox, direct)) in rows {
        // The heir is no guest (refused above) and not deleted (core), so a direct row of the heir is never `owner` here:
        // that row would count as another owner. A group row is never changed: only the heir's direct row.
        match direct {
            Some(id) => {
                let set = [("role".to_string(), Value::Text(MemberRole::Owner.as_str().to_string()))].into_iter().collect();
                ops.push(Op::Update { collection: members.clone(), id: RowId::from(id.clone()), set });
            }
            None => {
                let id = ids.new_id().map_err(|error| OffboardError::Failed(format!("a new member id: {error}")))?;
                ops.push(Op::Insert { collection: members.clone(), row: owner_member_row(&id, mailbox, &heir.id) });
            }
        }
        handed_over += 1;
    }
    for (key, count) in [
        ("addressesMoved", moved),
        ("addressesClosed", closed),
        ("identitiesDeleted", found.identities.len()),
        ("mailboxesHandedOver", handed_over),
    ] {
        if count > 0 {
            counts.insert(key.to_string(), u64::try_from(count).unwrap_or(u64::MAX));
        }
    }
    Ok((ops, counts))
}

fn collection(name: &str) -> Result<CollectionName, OffboardError> {
    CollectionName::parse(name).map_err(|error| OffboardError::Failed(format!("the collection {name}: {error}")))
}
