//! The read helpers of the package: filters, the text of a field, and a read of all the rows of a filter in pages.

use ferrobase_data::{Direction, Expr, MAX_LIMIT, Nulls, OrderTerm, Row, Scalar, Value};
use ferrobase_packages::package_data::{DataError, PackageData};

pub(crate) const DOMAINS: &str = "mailproto/domains";
pub(crate) const MAILBOXES: &str = "mailproto/mailboxes";
pub(crate) const MEMBERS: &str = "mailproto/members";
pub(crate) const ADDRESSES: &str = "mailproto/addresses";
pub(crate) const DOMAIN_GROUPS: &str = "mailproto/domain_groups";
pub(crate) const PROFILES: &str = "mailproto/profiles";
pub(crate) const IDENTITIES: &str = "mailproto/identities";
pub(crate) const FOLDERS: &str = "mailproto/folders";
pub(crate) const THREADS: &str = "mailproto/threads";
pub(crate) const MESSAGES: &str = "mailproto/messages";
pub(crate) const STATES: &str = "mailproto/states";
pub(crate) const THREAD_STATES: &str = "mailproto/thread_states";
/// The core collection of the group members (core-groups).
pub(crate) const GROUP_MEMBERS: &str = "group_members";
/// The core collection of the users.
pub(crate) const USERS: &str = "users";

/// The most literals of one `In` filter (`ferrobase_data::expr::MAX_LITERALS`).
pub(crate) const IN_CHUNK: usize = 100;

/// The field `name` of the row.
pub(crate) fn field(name: &str) -> Box<Expr> {
    Box::new(Expr::Field(name.to_string()))
}

/// The field `name` equals the text `value`.
pub(crate) fn eq(name: &str, value: &str) -> Expr {
    Expr::Eq(field(name), Box::new(Expr::Value(Scalar::Text(value.to_string()))))
}

/// The text of the field `name` of `row`; `None` for null, for no field and for a value that is not a text.
pub(crate) fn text<'a>(row: &'a Row, name: &str) -> Option<&'a str> {
    match row.get(name) {
        Some(Value::Text(value)) => Some(value.as_str()),
        _ => None,
    }
}

/// The integer of the field `name` of `row`; `None` for null and for a value that is not an integer.
pub(crate) fn int(row: &Row, name: &str) -> Option<i64> {
    match row.get(name) {
        Some(Value::Int(value)) => Some(*value),
        _ => None,
    }
}

/// The core role of a guest.
const GUEST: &str = "guest";

/// True when the `users` row `row` is no user of mail: a guest (spec 11.3) or a deleted user (core spec 6a, "a package
/// that lists members reads `deleted`"). Such a user gets no profile, no personal mailbox and no coverage address, and is
/// no member, writer or owner of a mailbox, whatever `members` rows name it. The rows that name the user stay.
pub(crate) fn no_mail_user(row: &Row) -> bool {
    text(row, "role") == Some(GUEST) || row.get("deleted") == Some(&Value::Bool(true))
}

/// Every row: no row has a null id.
pub(crate) fn every_row() -> Expr {
    Expr::Not(Box::new(Expr::IsNull(field("id"))))
}

/// The order by id, the order of the pages.
pub(crate) fn by_id() -> [OrderTerm; 1] {
    [OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First }]
}

/// Each row of `collection` that matches `filter`, in id order. It reads pages of [`MAX_LIMIT`] rows, so a large result
/// is never refused as too many rows.
pub(crate) fn find_all(data: &PackageData, collection: &str, filter: Expr) -> Result<Vec<Row>, DataError> {
    let mut rows = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut page_filter = vec![filter.clone()];
        page_filter.extend(after.as_deref().map(|last| Expr::Gt(field("id"), Box::new(Expr::Value(Scalar::Text(last.to_string()))))));
        let page = data.find(collection, Some(&Expr::And(page_filter)), &by_id(), Some(MAX_LIMIT))?;
        let full = page.len() == MAX_LIMIT;
        after = page.last().and_then(|row| text(row, "id")).map(str::to_string);
        rows.extend(page);
        if !full || after.is_none() {
            return Ok(rows);
        }
    }
}

/// The rows of `collection` that match `filter`, in id order, `limit` rows at a time: `each` gets each page and answers
/// `false` to stop. Only one page is in memory at a time.
pub(crate) fn each_page(
    data: &PackageData,
    collection: &str,
    filter: &Expr,
    limit: usize,
    each: &mut dyn FnMut(Vec<Row>) -> Result<bool, DataError>,
) -> Result<(), DataError> {
    let limit = limit.clamp(1, MAX_LIMIT);
    let mut after: Option<String> = None;
    loop {
        let mut page_filter = vec![filter.clone()];
        page_filter.extend(after.as_deref().map(|last| Expr::Gt(field("id"), Box::new(Expr::Value(Scalar::Text(last.to_string()))))));
        let page = data.find(collection, Some(&Expr::And(page_filter)), &by_id(), Some(limit))?;
        let full = page.len() == limit;
        after = page.last().and_then(|row| text(row, "id")).map(str::to_string);
        if !each(page)? || !full || after.is_none() {
            return Ok(());
        }
    }
}

/// Each row of `collection` whose field `name` is one of `values`, in chunks of at most 100 literals.
pub(crate) fn find_in(data: &PackageData, collection: &str, name: &str, values: &[String]) -> Result<Vec<Row>, DataError> {
    let mut rows = Vec::new();
    for chunk in values.chunks(IN_CHUNK) {
        let literals = chunk.iter().map(|value| Scalar::Text(value.clone())).collect();
        rows.extend(find_all(data, collection, Expr::In(field(name), literals))?);
    }
    Ok(rows)
}
