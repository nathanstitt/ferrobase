//! The write routes of messages (lane mail-gaps, G206; rulings 8, 9 and 13).
//!
//! `DELETE /api/mailproto/messages/{id}` deletes one message for good, from any folder: 200
//! `{"deleted": true, "freedBytes": <size>}`. `POST /api/mailproto/mailboxes/{id}/empty` with the JSON body
//! `{"folder": "trash" | "junk"}` deletes at most [`EMPTY_PAGE`] messages of that folder, the oldest `received_at` first:
//! 200 `{"deleted": n, "freedBytes": b, "more": bool}`; the client calls again while `more` is true.
//!
//! Each route checks, in this order: the bearer with the scopes `read` and `write`; no impersonation mark (403
//! `mail_impersonation_refused`: a `system()` write cannot carry the mark); the caller again (`recheck`); the read of the
//! row as the caller (the read rule: a row that the caller cannot read and a row that does not exist give the same 404);
//! the caller is a writer of the mailbox (an owner or a member; else 403 `forbidden`). The empty route reads its body
//! after the caller check (at most [`EMPTY_BODY_BYTES`]) and before the read check. Only then does the route write,
//! through [`delete_message`], which frees the quota in the same transaction. The files trim removes the blob later.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use ferrobase_data::{Direction, Expr, Nulls, OrderTerm};
use ferrobase_js::ScopeNeed;
use ferrobase_packages::package_auth::BearerCaller;
use ferrobase_packages::package_data::{DataError, PackageData};
use serde_json::json;

use crate::http::parts::{Refused, error, read_row};
use crate::http::refused;
use crate::instance::MailInstance;
use crate::members::is_writer;
use crate::model::SpecialFolder;
use crate::rows::{FOLDERS, MAILBOXES, MESSAGES, STATES, eq, int, text};
use crate::store::deliver::{StoreError, delete_message};

/// The most messages that one empty request deletes (ruling 9).
pub const EMPTY_PAGE: usize = 100;

/// The most bytes of the body of an empty request that the route reads, after the caller check. The body is
/// `{"folder": "trash"}` or `{"folder": "junk"}`; a longer body gets 400 `mail_bad_folder`.
pub const EMPTY_BODY_BYTES: usize = 1024;

/// The answer of no row: the same for a row that does not exist and for a row that the caller cannot read.
fn not_found() -> Refused {
    refuse(StatusCode::NOT_FOUND, "not_found")
}

/// A refusal with a JSON error.
fn refuse(status: StatusCode, code: &str) -> Refused {
    Box::new(error(status, code))
}

/// The answer of a route whose steps refuse with a [`Refused`].
fn answer_of(result: Result<Response, Refused>) -> Response {
    match result {
        Ok(answer) => answer,
        Err(refused) => *refused,
    }
}

/// The caller of a write route: the bearer with the scopes `read` and `write`, no impersonation mark, then the caller
/// read again.
///
/// # Errors
/// The answer of a refusal: the status and code of the bearer check, 403 `mail_impersonation_refused`, or 500 when the
/// context has no auth.
pub(crate) async fn write_caller(inst: &MailInstance, headers: &HeaderMap) -> Result<BearerCaller, Refused> {
    let Some(auth) = inst.cx.auth() else {
        return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_auth"));
    };
    let caller = auth.verify_bearer(headers, ScopeNeed::ReadWrite).await.map_err(|refusal| Box::new(refused(&refusal)))?;
    refuse_mark(caller.mark().is_some())?;
    caller.recheck().await.map_err(|refusal| Box::new(refused(&refusal)))?;
    Ok(caller)
}

/// The impersonation check of a write route (ruling 13): the writes go through `system()`, which cannot carry the mark of
/// spec 21, so a caller with a mark is refused.
fn refuse_mark(marked: bool) -> Result<(), Refused> {
    if marked {
        return Err(refuse(StatusCode::FORBIDDEN, "mail_impersonation_refused"));
    }
    Ok(())
}

/// What a blocking step of a route gives when it does not write.
enum Stop {
    /// The caller is not a writer of the mailbox.
    NotWriter,
    /// A read or a delete failed.
    Failed(StoreError),
}

impl From<DataError> for Stop {
    fn from(fault: DataError) -> Stop {
        Stop::Failed(StoreError::Data(fault))
    }
}

/// The answer of a [`Stop`].
fn stop_answer(stop: Stop, id: &str) -> Refused {
    match stop {
        Stop::NotWriter => refuse(StatusCode::FORBIDDEN, "forbidden"),
        // The row went after the read of the caller: the same answer as no row.
        Stop::Failed(StoreError::Data(DataError::NotFound)) => not_found(),
        Stop::Failed(StoreError::Data(DataError::Busy | DataError::Stale | DataError::WriteConflict)) => {
            refuse(StatusCode::SERVICE_UNAVAILABLE, "server_busy")
        }
        // The caller was disabled or deleted after the recheck: `delete_message` refuses the actor.
        Stop::Failed(StoreError::Data(DataError::UnknownActor)) => refuse(StatusCode::UNAUTHORIZED, "session_ended"),
        Stop::Failed(fault) => {
            tracing::warn!(event = "mail_message_delete_failed", code = %fault, id = id, "a delete of the write routes failed");
            refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_delete_failed")
        }
    }
}

/// The `system()` handle of a write.
fn system(inst: &MailInstance) -> Result<PackageData, Refused> {
    inst.cx.system().ok_or_else(|| refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_data"))
}

/// `DELETE /api/mailproto/messages/{id}` (ruling 8).
pub(crate) async fn delete_route(State(inst): State<Arc<MailInstance>>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    answer_of(delete_answer(&inst, &headers, &id).await)
}

async fn delete_answer(inst: &Arc<MailInstance>, headers: &HeaderMap, id: &str) -> Result<Response, Refused> {
    let caller = write_caller(inst, headers).await?;
    let row = read_row(inst, &caller, id).await?;
    let Some(mailbox) = text(&row, "mailbox").map(str::to_string) else { return Err(not_found()) };
    let size = int(&row, "size").unwrap_or(0);
    // Derived writes after the writer check: the caller read the row by its rule above, and the closure checks that the
    // caller is a writer of its mailbox before the delete. The delete needs full authority: the messages, threads and
    // mailbox counters have no client write rule (only the server deletes a message, spec 9.1); `delete_message` records
    // the caller as the actor of each write.
    let system = system(inst)?;
    let (user, message) = (caller.user().id.as_str().to_string(), id.to_string());
    let deleted = ferrobase_spawn::spawn_blocking(move || -> Result<(), Stop> {
        if !is_writer(&system, &user, &mailbox)? {
            return Err(Stop::NotWriter);
        }
        delete_message(&system, &message, &user).map_err(Stop::Failed)
    })
    .await;
    match deleted {
        Ok(Ok(())) => Ok((StatusCode::OK, Json(json!({ "deleted": true, "freedBytes": size }))).into_response()),
        Ok(Err(stop)) => Err(stop_answer(stop, id)),
        Err(_) => Err(task_failed("the delete step of a message delete did not end", id)),
    }
}

/// The answer when a blocking step did not end (a panic, or a stop of the runtime): a log line, then 503
/// `server_busy`, as the import route does.
fn task_failed(what: &'static str, id: &str) -> Refused {
    tracing::warn!(event = "mail_message_delete_failed", code = "mail_task_failed", id = id, "{what}");
    refuse(StatusCode::SERVICE_UNAVAILABLE, "server_busy")
}

/// The folder of an empty request: `trash` or `junk`; `None` for each other body.
fn empty_folder(body: &[u8]) -> Option<SpecialFolder> {
    let value: serde_json::Value = ferrobase_json::from_slice(body).ok()?;
    match SpecialFolder::parse(value.get("folder")?.as_str()?)? {
        folder @ (SpecialFolder::Trash | SpecialFolder::Junk) => Some(folder),
        _ => None,
    }
}

/// The count of one empty page.
struct Emptied {
    deleted: usize,
    freed: i64,
    more: bool,
}

/// `POST /api/mailproto/mailboxes/{id}/empty` (ruling 9).
pub(crate) async fn empty_route(State(inst): State<Arc<MailInstance>>, Path(id): Path<String>, request: Request) -> Response {
    answer_of(empty_answer(&inst, &id, request).await)
}

/// The route takes the raw body and reads it only after the caller check, at most [`EMPTY_BODY_BYTES`]: an extractor
/// of the whole body would read up to the default limit of axum (2 MiB) before the handler runs.
async fn empty_answer(inst: &Arc<MailInstance>, id: &str, request: Request) -> Result<Response, Refused> {
    let (parts, body) = request.into_parts();
    let caller = write_caller(inst, &parts.headers).await?;
    let Ok(body) = axum::body::to_bytes(body, EMPTY_BODY_BYTES).await else {
        return Err(refuse(StatusCode::BAD_REQUEST, "mail_bad_folder"));
    };
    let Some(folder) = empty_folder(&body) else { return Err(refuse(StatusCode::BAD_REQUEST, "mail_bad_folder")) };
    read_mailbox(inst, &caller, id).await?;
    // Derived writes after the writer check: the caller read the mailbox by its rule above, and the closure checks once
    // per page that the caller is a writer of it. A role that goes during a page stops the next page, not the rest of
    // this one (at most `EMPTY_PAGE` deletes). The reads of the folder and the states and the deletes need full
    // authority for the same reason as the delete route; `delete_message` records the caller as the actor.
    let system = system(inst)?;
    let (user, mailbox) = (caller.user().id.as_str().to_string(), id.to_string());
    let emptied = ferrobase_spawn::spawn_blocking(move || empty_page(&system, &user, &mailbox, folder)).await;
    match emptied {
        Ok(Ok(page)) => {
            Ok((StatusCode::OK, Json(json!({ "deleted": page.deleted, "freedBytes": page.freed, "more": page.more }))).into_response())
        }
        Ok(Err(stop)) => Err(stop_answer(stop, id)),
        Err(_) => Err(task_failed("the delete step of an empty did not end", id)),
    }
}

/// The read check of the empty and import routes: the caller reads the mailbox `id` by its rule.
///
/// # Errors
/// 404 for no row or no access, 503 or 500 for a fault.
pub(crate) async fn read_mailbox(inst: &MailInstance, caller: &BearerCaller, id: &str) -> Result<(), Refused> {
    let Some(data) = inst.cx.as_caller(caller) else {
        return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_no_data"));
    };
    let mailbox = id.to_string();
    match ferrobase_spawn::spawn_blocking(move || data.get(MAILBOXES, &mailbox)).await {
        Ok(Ok(Some(_))) => Ok(()),
        Ok(Ok(None) | Err(DataError::NotFound | DataError::Validation { .. })) => Err(not_found()),
        Ok(Err(DataError::Busy)) => Err(refuse(StatusCode::SERVICE_UNAVAILABLE, "server_busy")),
        Err(_) => {
            tracing::warn!(event = "mail_mailbox_read_failed", code = "mail_task_failed", id = id, "the mailbox read did not end");
            Err(refuse(StatusCode::SERVICE_UNAVAILABLE, "server_busy"))
        }
        Ok(Err(fault)) => {
            tracing::warn!(event = "mail_mailbox_read_failed", code = fault.code(), id = id, "the mailbox row could not be read");
            Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, "mail_read_failed"))
        }
    }
}

/// Blocking. One page of the empty of `folder` of `mailbox` by `user`: the writer check, then the ids of at most
/// [`EMPTY_PAGE`] + 1 state rows of the folder, oldest first (the extra row sets `more`), then [`delete_message`] for each
/// of the first [`EMPTY_PAGE`]. A message that another writer deleted in between is skipped and not counted.
fn empty_page(system: &PackageData, user: &str, mailbox: &str, folder: SpecialFolder) -> Result<Emptied, Stop> {
    if !is_writer(system, user, mailbox)? {
        return Err(Stop::NotWriter);
    }
    let mut emptied = Emptied { deleted: 0, freed: 0, more: false };
    let special = Expr::And(vec![eq("mailbox", mailbox), eq("special", folder.as_str())]);
    let Some(folder_row) = system.find(FOLDERS, Some(&special), &[], Some(1))?.into_iter().next() else { return Ok(emptied) };
    let Some(folder_id) = text(&folder_row, "id") else { return Ok(emptied) };
    let order = [
        OrderTerm { field: "received_at".to_string(), direction: Direction::Asc, nulls: Nulls::First },
        OrderTerm { field: "id".to_string(), direction: Direction::Asc, nulls: Nulls::First },
    ];
    let mut states = system.find(STATES, Some(&eq("folder", folder_id)), &order, Some(EMPTY_PAGE + 1))?;
    emptied.more = states.len() > EMPTY_PAGE;
    states.truncate(EMPTY_PAGE);
    for state in &states {
        let Some(message) = text(state, "message") else { continue };
        let Some(row) = system.get(MESSAGES, message)? else { continue };
        match delete_message(system, message, user) {
            Ok(()) => {
                emptied.deleted += 1;
                emptied.freed = emptied.freed.saturating_add(int(&row, "size").unwrap_or(0));
            }
            Err(StoreError::Data(DataError::NotFound)) => {}
            Err(fault) => return Err(Stop::Failed(fault)),
        }
    }
    Ok(emptied)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A caller with a mark is refused with 403 `mail_impersonation_refused`; the twin with no mark passes.
    #[test]
    fn a_marked_caller_is_refused() {
        let answer = refuse_mark(true).expect_err("a marked caller is refused");
        assert_eq!(answer.status(), StatusCode::FORBIDDEN);
        assert!(refuse_mark(false).is_ok(), "the twin: no mark");
    }

    /// Only `trash` and `junk` are folders of an empty; each other body is refused.
    #[test]
    fn only_trash_and_junk_are_emptied() {
        assert_eq!(empty_folder(br#"{"folder":"trash"}"#), Some(SpecialFolder::Trash));
        assert_eq!(empty_folder(br#"{"folder":"junk"}"#), Some(SpecialFolder::Junk));
        for body in [&br#"{"folder":"inbox"}"#[..], br#"{"folder":"drafts"}"#, br#"{"folder":"Trash"}"#, b"{}", b"", b"[1]"] {
            assert_eq!(empty_folder(body), None, "{}", String::from_utf8_lossy(body));
        }
    }
}
