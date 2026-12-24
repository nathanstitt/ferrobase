//! The group member check on every write path (plan dav-4, Task 3c; ruling 11): the write guard of the DAV package on
//! the card collection (`objects.collection`) of each `dav.addressbooks` entry. A user's write through the record API
//! (sync, web), a Rust package's user handle, or a `db.as(user)` write of server code runs it, where the JS guards run
//! and after them (`ferrobase_packages::package_guard`). The DAV PUT, COPY and MOVE keep their own check, with the same
//! code: the guard of their write then finds what their check found.
//!
//! A card is a group by a kind line of its text (`KIND:group`, `X-ADDRESSBOOKSERVER-KIND:group`) or by its `kind` column
//! (`group`). Its members are the UIDs of its MEMBER lines ([`checked_members`]: one parse, each UID once, at most
//! [`crate::carddav::home::MAX_MEMBERS`]). Each member must name a live card of the same book that the writing user
//! reads ([`members_readable`], read through the user's handle). A hidden card, a card of another book and a UID of no
//! card get the one refusal `rejected` with the reason [`GROUP_MEMBER_INVALID`].
use std::sync::Arc;

use ferrobase_data::{Operation, Value};
use ferrobase_packages::package_data::PackageData;
use ferrobase_packages::package_guard::{GuardInput, GuardRefusal, RustGuard};
use ferrobase_packages::rust_package::PackageContext;

use crate::carddav::home::{GROUP_MEMBER_INVALID, members_readable, row_is_group};
use crate::carddav::index::{checked_members, parse_card};
use crate::mapping::GuardBooks;
use crate::object::{ObjectEntry, ObjectMapAny};
use crate::resolve::text_of;

/// The write guard of cards: the context of the start of the DAV package and the entries of its generation.
pub(crate) struct CardGuard {
    cx: Arc<PackageContext>,
    books: GuardBooks,
}

impl CardGuard {
    /// The guard of the start of `cx`.
    pub(crate) fn new(cx: Arc<PackageContext>) -> CardGuard {
        CardGuard { cx, books: GuardBooks::default() }
    }
}

impl RustGuard for CardGuard {
    /// A create or an update of the card collection of an entry. A delete has no member to check.
    fn covers(&self, collection: &str, operation: Operation) -> bool {
        operation != Operation::Delete
            && self.books.current(&self.cx).is_some_and(|books| books.iter().any(|book| book.objects.collection == collection))
    }

    /// The check of each entry whose card collection is the collection of the write. With no entries (no pool runs) the
    /// write fails closed.
    fn check(&self, data: &PackageData, input: &GuardInput<'_>) -> Result<(), GuardRefusal> {
        let Some(books) = self.books.current(&self.cx) else {
            return Err(GuardRefusal::Failed("the address book entries of the generation cannot be read".to_string()));
        };
        for book in books.iter().filter(|book| book.objects.collection == input.collection) {
            check_entry(data, &ObjectEntry::of_book(book), input)?;
        }
        Ok(())
    }
}

/// The member check of one write of a card of `entry` (ruling 11), as the user of `data`.
///
/// An update that sets none of the columns that decide the members (the text, the `kind` column, the book and the soft
/// delete) is not checked: it does not change the group. An update of such a column with no stored row (a row that the
/// batch makes, or that the user cannot read) is refused: the guard cannot see the text or the book of the row (fail
/// closed; a hidden row and a missing row get the same answer). A soft-deleted card is no live card and is not checked.
/// A text that does not parse has no members, as for a MOVE (fix round 2 of dav-3): the write is not refused for it.
fn check_entry(data: &PackageData, entry: &ObjectEntry, input: &GuardInput<'_>) -> Result<(), GuardRefusal> {
    let Some(values) = input.values else { return Ok(()) };
    let map = &entry.map;
    let deciding = [Some(&map.raw), Some(&map.parent), map.index.get("kind"), map.deleted_at.as_ref()];
    let row = match (input.operation, input.old) {
        (Operation::Update, _) if !deciding.into_iter().flatten().any(|column| values.contains_key(column)) => return Ok(()),
        (Operation::Update, None) => return Err(refusal(map)),
        (Operation::Update, Some(old)) => {
            let mut row = old.clone();
            row.extend(values.iter().map(|(key, value)| (key.clone(), value.clone())));
            row
        }
        _ => values.clone(),
    };
    if map.deleted_at.as_ref().is_some_and(|column| !matches!(row.get(column), None | Some(Value::Null))) {
        return Ok(());
    }
    let raw = entry.raw_of(&row);
    if raw.is_empty() {
        return Ok(());
    }
    let members = match parse_card(raw) {
        Ok(card) => checked_members(&card, row_is_group(entry, &row)).map_err(|_| refusal(map))?,
        Err(_) => return Ok(()),
    };
    if members.is_empty() {
        return Ok(());
    }
    let Some(book) = text_of(&row, &map.parent) else { return Err(refusal(map)) };
    match members_readable(data, entry, book, &members) {
        Ok(true) => Ok(()),
        Ok(false) => Err(refusal(map)),
        Err(error) => Err(GuardRefusal::Failed(format!("the read of the members failed: {error}"))),
    }
}

/// The one refusal of a group member that names no live card of the book that the user reads: the reason
/// [`GROUP_MEMBER_INVALID`] on the text column.
fn refusal(map: &ObjectMapAny) -> GuardRefusal {
    GuardRefusal::Rejected {
        reason: GROUP_MEMBER_INVALID.to_string(),
        message: "Each member of a group must be a card of the same address book that you can read".to_string(),
        field: Some(map.raw.clone()),
    }
}
