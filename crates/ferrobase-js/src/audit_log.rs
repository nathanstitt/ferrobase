//! `db.auditLog(query)` of server code (design `docs/specs/2026-12-22-audit-core-design.md`, section 12): the read of the
//! query of a request, and the check of the caller of a route.
//!
//! The JS half checks that the query is a plain object. This half reads each field again and trusts none: an unknown
//! name, a wrong type and a bad value are `audit_query`, a cursor that does not parse is `audit_cursor`, and a collection
//! that is not an address is `unknown_collection`. The data layer checks the values again (`ferrobase_data::audit_read`).
//!
//! The global `db` (and `ctx.admin.db`) reads each row. `db.as(user)` and `ctx.db` of a route read as the reader of the
//! users row of the user. `db.as(user)` names a user and no session, so only that row counts (ruling of audit-read Task
//! 3). `ctx.db` of a route names the caller, and its session counts too: an API token and each kind of session that is
//! not a sign-in or an impersonation session are `forbidden`, as `ctx.auth.events` refuses them.
use ferrobase_data::{AuditCursor, AuditOp, AuditQuery, CollectionName, DbError, SessionKindValue, audit_read};
use serde_json::{Map, Value};

use crate::route_call::RouteIdentity;

/// The names that a query may have.
const NAMES: [&str; 9] = ["actor", "collections", "record", "from", "to", "ops", "kinds", "limit", "before"];

fn refused(code: &'static str, name: &str, why: &str) -> DbError {
    DbError { code, message: format!("{name}: {why}"), field: None, reason: None }
}

fn bad(name: &str, why: &str) -> DbError {
    refused(audit_read::AUDIT_QUERY, name, why)
}

fn text(query: &Map<String, Value>, field: &str, name: &str) -> Result<Option<String>, DbError> {
    match query.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(bad(name, &format!("{field} must be a string"))),
    }
}

fn whole(query: &Map<String, Value>, field: &str, name: &str) -> Result<Option<i64>, DbError> {
    match query.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_i64().map(Some).ok_or_else(|| bad(name, &format!("{field} must be a whole number"))),
    }
}

/// The strings of the list `field`; at most `max` (the data layer checks the count again).
fn texts(query: &Map<String, Value>, field: &str, max: usize, name: &str) -> Result<Vec<String>, DbError> {
    let items = match query.get(field) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(bad(name, &format!("{field} must be a list of strings"))),
    };
    if items.len() > max {
        return Err(bad(name, &format!("{field} has at most {max} items")));
    }
    items
        .iter()
        .map(|item| item.as_str().map(str::to_string).ok_or_else(|| bad(name, &format!("{field} must be a list of strings"))))
        .collect()
}

/// The query of a request of `db.auditLog`, from its field `query` (absent or null: no filter).
pub(crate) fn query_of(value: Option<&Value>, name: &str) -> Result<AuditQuery, DbError> {
    let query = match value {
        None | Some(Value::Null) => return Ok(AuditQuery::default()),
        Some(Value::Object(query)) => query,
        Some(_) => return Err(bad(name, "the query must be a plain object")),
    };
    if let Some(field) = query.keys().find(|field| !NAMES.contains(&field.as_str())) {
        let cut: String = field.chars().take(64).collect();
        return Err(bad(name, &format!("{cut} is not a field of a query of the audit log")));
    }
    let collections = texts(query, "collections", audit_read::MAX_COLLECTIONS, name)?
        .iter()
        .map(|address| CollectionName::parse(address).map_err(|cause| refused("unknown_collection", name, &cause.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    let ops = texts(query, "ops", 4, name)?
        .iter()
        .map(|op| AuditOp::parse(op).ok_or_else(|| bad(name, "ops must be a list of create, update, delete and event")))
        .collect::<Result<Vec<_>, _>>()?;
    let limit = match whole(query, "limit", name)? {
        None => audit_read::DEFAULT_LIMIT,
        Some(limit) => u32::try_from(limit).map_err(|_| bad(name, "limit must be a whole number from 1 to 200"))?,
    };
    let before = text(query, "before", name)?
        .map(|cursor| AuditCursor::parse(&cursor))
        .transpose()
        .map_err(|refusal| refused(refusal.code(), name, "before must be the next of a page of the audit log"))?;
    Ok(AuditQuery {
        actor: text(query, "actor", name)?,
        collections,
        record: text(query, "record", name)?,
        from: whole(query, "from", name)?,
        to: whole(query, "to", name)?,
        ops,
        kinds: texts(query, "kinds", audit_read::MAX_KINDS, name)?,
        limit,
        before,
    })
}

/// The check of the caller of a route for a read of the audit log (the check of `ctx.auth.events`): an API token is
/// `forbidden`, also when its user is a superuser, and so is each kind of session that is not a sign-in session or an
/// impersonation session (fail closed).
///
/// # Errors
///
/// `forbidden`.
pub(crate) fn caller_check(caller: &RouteIdentity, name: &str) -> Result<(), DbError> {
    if caller.scopes.is_some() || caller.user.session.kind == SessionKindValue::ApiToken {
        return Err(refused(audit_read::FORBIDDEN, name, "an API token cannot read the audit log"));
    }
    if !matches!(caller.user.session.kind, SessionKindValue::User | SessionKindValue::Impersonation) {
        return Err(refused(
            audit_read::FORBIDDEN,
            name,
            "only the caller of a sign-in session or of an impersonation session can read the audit log",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn code(query: &Value) -> &'static str {
        query_of(Some(query), "db.auditLog").expect_err(&query.to_string()).code
    }

    #[test]
    fn a_query_is_read_field_by_field_and_each_bad_field_is_refused() {
        let cursor = format!("12.3.{}", ferrobase_data::test_id("c"));
        let full = json!({
            "actor": "u1", "collections": ["demo/a"], "record": "r1", "from": 1, "to": 2, "ops": ["create", "event"],
            "kinds": ["login"], "limit": 7, "before": cursor,
        });
        let read = query_of(Some(&full), "db.auditLog").unwrap();
        assert_eq!(
            read,
            AuditQuery {
                actor: Some("u1".into()),
                collections: vec![CollectionName::parse("demo/a").unwrap()],
                record: Some("r1".into()),
                from: Some(1),
                to: Some(2),
                ops: vec![AuditOp::Create, AuditOp::Event],
                kinds: vec!["login".into()],
                limit: 7,
                before: Some(AuditCursor::parse(&cursor).unwrap()),
            }
        );
        assert_eq!(query_of(None, "db.auditLog").unwrap(), AuditQuery::default());
        assert_eq!(query_of(Some(&json!({ "actor": null })), "db.auditLog").unwrap(), AuditQuery::default());
        for bad in [
            json!([]),
            json!("x"),
            json!({ "extra": 1 }),
            json!({ "actor": 1 }),
            json!({ "collections": "demo/a" }),
            json!({ "collections": [1] }),
            json!({ "ops": ["insert"] }),
            json!({ "ops": "create" }),
            json!({ "kinds": [true] }),
            json!({ "from": 1.5 }),
            json!({ "to": "1" }),
            json!({ "limit": -1 }),
            json!({ "limit": 1.5 }),
            json!({ "collections": vec!["demo/a"; 65] }),
        ] {
            assert_eq!(code(&bad), "audit_query", "{bad}");
        }
        assert_eq!(code(&json!({ "before": "nope" })), "audit_cursor");
        assert_eq!(code(&json!({ "before": 5 })), "audit_query");
        assert_eq!(code(&json!({ "collections": ["not an address"] })), "unknown_collection");
    }
}
