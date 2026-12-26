//! The runs of operator functions (plan G16 PR 2, rulings 15, 17 and 18). This module has the notifier of the instance,
//! the long-poll, the list and the marks at the start.
//!
//! A run is a row of `_operator_runs`. The row is the truth; [`RunBoard`] only wakes the polls after a committed write.
use std::borrow::Cow;
use std::sync::Arc;
#[cfg(feature = "test-support")]
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use axum::http::Uri;
use axum::response::Response;
use ferrobase_auth::operator::{GroupSet, OperatorGroup};
use ferrobase_auth::{Actor, AuthError};
use ferrobase_data::operator_runs::{NewRun, RUNS_PAGE_DEFAULT, RUNS_PAGE_MAX, RunChange, RunReader, RunRow, visible};
use ferrobase_data::{Database, QueryError, WriteError};
use percent_encoding::percent_decode_str;
use serde_json::json;
#[cfg(feature = "test-support")]
use tokio::sync::oneshot;
use tokio::sync::watch;

use super::{OpRoute, OperatorCaller, OperatorService, TARGET, access, auth_refusal, stopped};
use crate::data_http::errors::{ApiError, of_query};
use crate::data_http::limit::InFlight;
use crate::data_http::{DataApi, Refusal, json_answer};
use crate::routes_http::busy;

/// The longest wait of a poll.
pub const POLL_WAIT: Duration = Duration::from_secs(25);
/// The most polls that wait at the same time in one server.
pub const MAX_WAITING_POLLS: usize = 256;
/// The most bytes of a run id in a path or in `before`.
const RUN_ID_BYTES: usize = 64;

/// The notifier of the runs: one value of the instance. It starts empty after a restart.
///
/// Each write of a run goes through [`RunBoard::begin`] or [`RunBoard::change`], so that a waiting poll reads the row
/// again. The signal holds no data, and a burst of writes gives one wake.
pub struct RunBoard {
    changes: watch::Sender<u64>,
    waiting: watch::Sender<usize>,
    #[cfg(feature = "test-support")]
    hold: Mutex<Option<Hold>>,
}

/// The gate of one poll after its first read.
#[cfg(feature = "test-support")]
struct Hold {
    held: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

/// The place of a waiting poll. Its drop gives the place back, also when the client closes the connection.
struct Waiting<'a>(&'a watch::Sender<usize>);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count = count.saturating_sub(1));
    }
}

impl RunBoard {
    /// A board with no poll.
    #[must_use]
    pub fn new() -> Arc<RunBoard> {
        Arc::new(RunBoard {
            changes: watch::Sender::new(0),
            waiting: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            hold: Mutex::new(None),
        })
    }

    /// Starts a run (`Database::run_begin`) and wakes the polls after its commit.
    ///
    /// # Errors
    ///
    /// `run_bad_group` for a group that is not an operator group: no role could read such a run. Else the errors of
    /// `Database::run_begin`.
    pub fn begin(&self, db: &Database, new: NewRun) -> Result<RunRow, WriteError> {
        if OperatorGroup::parse(&new.group).is_none() {
            let message = "the group of a run is not an operator group".to_string();
            return Err(WriteError::Stored { code: "run_bad_group", message, field: None, reason: None });
        }
        let row = db.run_begin(&new)?;
        self.wake();
        Ok(row)
    }

    /// Changes a run (`Database::run_change`) and wakes the polls after its commit.
    ///
    /// Each write wakes each waiting poll, and each poll reads its row. So a writer of progress must limit its writes,
    /// for example to one each second for a run.
    ///
    /// # Errors
    ///
    /// The errors of `Database::run_change`.
    pub fn change(&self, db: &Database, id: &str, change: RunChange) -> Result<RunRow, WriteError> {
        let row = db.run_change(id, &change)?;
        self.wake();
        Ok(row)
    }

    fn wake(&self) {
        self.changes.send_modify(|count| *count = count.wrapping_add(1));
    }

    /// A receiver that sees each committed write after this call.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// The count of the polls that wait now.
    #[must_use]
    pub fn waiting(&self) -> watch::Receiver<usize> {
        self.waiting.subscribe()
    }

    /// A place for a waiting poll; `None` when `most` polls wait already.
    fn enter(&self, most: usize) -> Option<Waiting<'_>> {
        let entered = self.waiting.send_if_modified(|count| {
            let free = *count < most;
            if free {
                *count += 1;
            }
            free
        });
        entered.then(|| Waiting(&self.waiting))
    }

    /// Holds the next poll after its first read: the first receiver ends when the poll holds, and the poll goes on when
    /// the test sends on (or drops) the sender.
    #[cfg(feature = "test-support")]
    pub fn hold_after_read_for_tests(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (held, on_held) = oneshot::channel();
        let (release, on_release) = oneshot::channel();
        *self.hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(Hold { held, release: on_release });
        (on_held, release)
    }

    #[cfg(feature = "test-support")]
    async fn wait_at_the_hold(&self) {
        let hold = self.hold.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(hold) = hold {
            // A test that dropped its end does not stop the poll.
            let _ = hold.held.send(());
            let _ = hold.release.await;
        }
    }
}

/// Ends the runs that a stop left active. The start of a server calls it before it serves. A read-only app takes no
/// write: that is one `warn` line, and the next start marks the runs.
///
/// # Errors
///
/// Each other error of `Database::interrupt_runs`.
pub fn mark_at_start(database: &Database) -> Result<(), WriteError> {
    match database.interrupt_runs() {
        Ok(ids) => {
            for run in ids {
                tracing::warn!(target: TARGET, event = "operator_run_interrupted", run, "a stop ended an operator run");
            }
            Ok(())
        }
        Err(WriteError::ReadOnly) => {
            tracing::warn!(
                target: TARGET,
                event = "operator_runs_not_marked",
                "the app is read-only: the runs that a stop left active are marked at the next start"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// `GET operator/runs/{id}?since=<rev>`: the run. With `since`, the answer waits until the run has a greater rev, at
/// most the wait of the service. Then it gives the run as it is. After a wait, it checks the credential again
/// (`access::again`).
pub(crate) async fn get(
    api: &DataApi,
    service: &OperatorService,
    checked: OperatorCaller,
    parts: &axum::http::request::Parts,
    request_id: &str,
) -> Result<Response, Refusal> {
    let uri = &parts.uri;
    let [since] = query_of(uri, ["since"])?;
    let since = since.map(|text| text.parse::<u64>().map_err(|_| invalid("since is a whole number"))).transpose()?;
    let id = uri.path().rsplit_once('/').and_then(|(_, id)| percent_decode_str(id).decode_utf8().ok()).map(Cow::into_owned);
    let id = id.filter(|id| id.len() <= RUN_ID_BYTES).ok_or_else(no_run)?;
    // The wait holds no auth service and no database: a stop of the server does not wait for a poll.
    let OperatorCaller { actor, groups, place, auth, source, .. } = checked;
    drop(auth);
    let reader = reader_of(actor, &groups, request_id)?;
    let board = &service.board;
    // Before the read, so that a write between the read and the wait is not lost.
    let mut changes = board.subscribe();
    let (mut row, mut place) = read(service, &reader, &id, place, request_id).await?;
    #[cfg(feature = "test-support")]
    board.wait_at_the_hold().await;
    let Some(since) = since else { return Ok(json_answer(&json!(row))) };
    if row.rev > since {
        return Ok(json_answer(&json!(row)));
    }
    let wait = i64::try_from(service.poll_wait.as_millis()).unwrap_or(i64::MAX);
    // One end for the whole wait, set before the poll counts as waiting.
    let mut bound = api.clock.sleep_until(api.clock.now_ms().saturating_add(wait));
    let Some(_waiting) = board.enter(service.max_waiting) else { return Err(Box::new(busy())) };
    while row.rev <= since {
        tokio::select! {
            // The end first: writes of other runs must not put it off.
            biased;
            () = &mut bound => break,
            changed = changes.changed() => if changed.is_err() { break },
        }
        (row, place) = read(service, &reader, &id, place, request_id).await?;
    }
    let (actor, groups) = access::again(api, service, (OpRoute::RunsGet, request_id), &parts.headers, &source).await?;
    if !visible(&row, &reader_of(actor, &groups, request_id)?) {
        return Err(no_run());
    }
    drop(place);
    Ok(json_answer(&json!(row)))
}

/// `GET operator/runs?group&before&limit`: the runs that the caller may read, newest start first.
pub(crate) async fn list(checked: OperatorCaller, uri: &Uri, request_id: &str) -> Result<Response, Refusal> {
    let [group, before, limit] = query_of(uri, ["group", "before", "limit"])?;
    let group = group
        .map(|group| OperatorGroup::parse(&group).map(|group| group.name()).ok_or_else(|| invalid("group is not an operator group")))
        .transpose()?;
    if before.as_ref().is_some_and(|before| before.len() > RUN_ID_BYTES) {
        return Err(invalid("before is not a run id"));
    }
    let limit = match limit {
        Some(text) => text.parse().ok().filter(|limit| (1..=RUNS_PAGE_MAX).contains(limit)).ok_or_else(|| invalid("limit is 1 to 100"))?,
        None => RUNS_PAGE_DEFAULT,
    };
    let OperatorCaller { actor, groups, place, auth, .. } = checked;
    let reader = reader_of(actor, &groups, request_id)?;
    let database = auth.database().clone();
    drop(auth);
    let page = ferrobase_log::spawn_blocking(move || {
        let _held = place;
        database.runs_page(group.as_deref(), before.as_deref(), limit, &reader)
    })
    .await
    .map_err(|error| stopped(&error, request_id))?;
    let (runs, next) = page.map_err(|error| query_refusal(&error, request_id))?;
    Ok(json_answer(&json!({"runs": runs, "next": next})))
}

/// The run `id` when `reader` may read it, and the place of the request again. A run of another caller has the answer
/// of an unknown id.
async fn read(
    service: &OperatorService,
    reader: &RunReader,
    id: &str,
    place: InFlight,
    request_id: &str,
) -> Result<(RunRow, InFlight), Refusal> {
    let Some(auth) = service.auth() else { return Err(Box::new(busy())) };
    let database = auth.database().clone();
    drop(auth);
    let id = id.to_owned();
    let (found, place) =
        ferrobase_log::spawn_blocking(move || (database.run(&id), place)).await.map_err(|error| stopped(&error, request_id))?;
    let row = found.map_err(|error| query_refusal(&error, request_id))?;
    let row = row.filter(|row| visible(row, reader)).ok_or_else(no_run)?;
    Ok((row, place))
}

/// Who reads the runs: a superuser reads each run; another user reads its own runs and those of its groups.
fn reader_of(actor: Actor, groups: &GroupSet, request_id: &str) -> Result<RunReader, Refusal> {
    match actor {
        Actor::User { superuser: true, .. } => Ok(RunReader::All),
        Actor::User { id, .. } => {
            let (exact, prefixes) = groups.exact_and_prefixes();
            Ok(RunReader::Of { actor: id.as_str().to_owned(), exact, prefixes })
        }
        // `access::checked` gives an actor of a user only.
        _ => Err(auth_refusal(&AuthError::new("forbidden", 403, "the caller is not a user"), request_id)),
    }
}

/// The values of the query of `uri`, one for each of `keys`.
///
/// # Errors
///
/// `400 invalid_request` for a key that is not in `keys`, and for a key that is there two times.
pub(super) fn query_of<const N: usize>(uri: &Uri, keys: [&str; N]) -> Result<[Option<String>; N], Refusal> {
    let mut values = [const { None }; N];
    for (key, value) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        let slot = keys.iter().position(|name| *name == key).and_then(|index| values.get_mut(index));
        let Some(slot) = slot else { return Err(invalid("the query has a key that this route does not take")) };
        if slot.replace(value.into_owned()).is_some() {
            return Err(invalid("the query has a key two times"));
        }
    }
    Ok(values)
}

pub(super) fn invalid(message: &str) -> Refusal {
    Box::new(ApiError::invalid_request(message).response())
}

fn no_run() -> Refusal {
    Box::new(ApiError::not_found("the caller can read no run with this id").response())
}

pub(super) fn query_refusal(error: &QueryError, request_id: &str) -> Refusal {
    if matches!(error, QueryError::Storage(_)) {
        tracing::error!(target: TARGET, event = "operator_api_error", %error, request_id, "a read of the database failed");
    }
    Box::new(of_query(error).response_of(request_id))
}
