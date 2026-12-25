//! The seat check (TinyCld gap G62): an app refuses a seat before the write that grants it, in the same transaction.
//!
//! A seat is the app's own idea (TinyCld: a `users` row whose role is not `guest`). The data layer knows only "live":
//! a `users` row with `deleted = 0` and `disabled = 0`. Each insert or update of `users` that the shared op path
//! (`database::apply`) runs is checked: when the row after the op is live and the op gives it a seat that it did not have
//! (no row before, not live before, another role, or a new superuser flag), the seat hooks of the server code run before
//! the statement, with the counts of the live rows read in the same transaction. The first refusal ends the write.
//!
//! The check covers each write that goes through `apply`: a system write (also of the auth scope), `Database::write` and
//! `write_as` with any authority, a client write, a write of a Rust package (`PackageDb::write_for_user`), and a write of
//! a hook's `db`. Raw SQL (a hook's `sql`, the work of `PackageDb::write`, the `put` work of a package seed
//! (`Database::seed_put`, which can address `users`), `Database::with_writer`, and an app trigger that a migration made)
//! is not checked: it is the reviewed exception of spec 1c 5.5, as for every other check of the record path. A future
//! auth path that writes `users` with SQL in the `first` or `also` step of a system write skips the check too: write
//! `users` as an [`Op`].
//!
//! A seat hook is pure. Its transaction server refuses each request (no read, no write, no SQL, no KV, no job), its
//! answer is ignored (it cannot change the record), and each failure refuses the write (fail closed).
use std::{collections::BTreeMap, panic::AssertUnwindSafe, sync::Arc, time::Duration};

use rusqlite::Connection;

use crate::{
    authority::Authority,
    database::{Deadline, MAX_STORED_MESSAGE, MAX_STORED_NAME, Op, Place, WriteError, Writing, capped, panic_message, seat_deadline},
    guard::USERS_TABLE,
    names::{CollectionName, PackageName, UserId},
    scalar::{Row, Value},
    session::{Busy, DbError, HookCall, HookError, HookInput, HookKind, HookSession, ServerCode, TxReply, TxRequest, TxServer},
};

/// The code source of the seat check ([`crate::Database::attach_seat_code`]): the server code of now, or `None` when there
/// is none. The binary gives a closure over a `Weak`, because the server code holds the database.
pub type SeatCodeSource = Arc<dyn Fn() -> Option<Arc<dyn ServerCode>> + Send + Sync>;

/// Why a row takes a seat. The insert kinds come from the caller ([`SeatCause`]); the update kinds come from the change.
/// The set is open: a later path adds a kind, and server code gets the kind as text ([`SeatKind::as_str`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SeatKind {
    /// An insert of an invited user.
    Invite,
    /// An insert of a user: the default of an insert with no cause.
    Create,
    /// The insert of the first user of first-run setup.
    Setup,
    /// An insert of a seed.
    Seed,
    /// An update that turns `disabled` from true to false (or that makes a row live again).
    Enable,
    /// An update that changes `role` of a live row.
    Role,
    /// An update that turns `superuser` from false to true on a live row.
    Superuser,
}

impl SeatKind {
    /// The name of the kind, as server code gets it: `invite`, `create`, `setup`, `seed`, `enable`, `role` or `superuser`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SeatKind::Invite => "invite",
            SeatKind::Create => "create",
            SeatKind::Setup => "setup",
            SeatKind::Seed => "seed",
            SeatKind::Enable => "enable",
            SeatKind::Role => "role",
            SeatKind::Superuser => "superuser",
        }
    }
}

/// Who makes the write that takes a seat.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SeatActor {
    /// A user (an admin, or the user of a client write).
    User(UserId),
    /// A package (its `users()` handle, its server code). Only a seated system write gives it (the actor of its
    /// [`SeatCause`]): `Authority` names no package, so a write with no cause gives the user of its authority or origin,
    /// else [`SeatActor::System`]. `PackageDb::write_for_user` is a write of its user: its actor is that user.
    Package(PackageName),
    /// The command line (a control op).
    Cli,
    /// The system: a write that names no actor.
    System,
}

/// What the caller of [`crate::Database::system_write_seated`] tells the seat hook: the kind of an insert, and the actor.
/// An update gets its kind from the change; the actor holds for each op of the write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatCause {
    /// The kind of each insert of `users` of the write.
    pub kind: SeatKind,
    /// Who makes the write.
    pub actor: SeatActor,
}

/// The live rows of `users`, counted in the transaction of the write, the target row left out. The rows that earlier
/// ops of the same write made or changed count as they are now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeatCounts {
    /// The live rows.
    pub live: u64,
    /// The live rows with `superuser`.
    pub superusers: u64,
    /// The live rows of each role: one entry for each role that a live row has.
    pub by_role: BTreeMap<String, u64>,
}

/// A `users` row as the seat hook sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatUser {
    /// The id.
    pub id: String,
    /// The role.
    pub role: String,
    /// The superuser flag.
    pub superuser: bool,
    /// The disabled flag.
    pub disabled: bool,
    /// The email address, when there is one.
    pub email: Option<String>,
    /// The username, when there is one.
    pub username: Option<String>,
    /// The name.
    pub name: String,
}

impl SeatUser {
    /// The seat view of `row`. A missing or wrong value reads as empty or false.
    fn of(row: &Row) -> SeatUser {
        SeatUser {
            id: text(row, "id").unwrap_or_default(),
            role: text(row, "role").unwrap_or_default(),
            superuser: flag(row, "superuser"),
            disabled: flag(row, "disabled"),
            email: text(row, "email"),
            username: text(row, "username"),
            name: text(row, "name").unwrap_or_default(),
        }
    }
}

/// The input of a seat hook call (`HookInput::Seat`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatInput {
    /// Why the row takes a seat.
    pub kind: SeatKind,
    /// The row after the op.
    pub user: SeatUser,
    /// The row before the op; `None` for an insert.
    pub old: Option<SeatUser>,
    /// Who makes the write.
    pub actor: SeatActor,
    /// The live rows, the target row left out.
    pub seats: SeatCounts,
}

/// The session of the seat check of one write that has no session of its own, taken before the write goes to the writer.
pub(crate) enum SeatSlot {
    /// No check: no code source, no server code, no seat hook, the write has its own session, or no op of the write is an
    /// insert or update of `users`.
    Absent,
    /// The session of the seat hooks.
    Held(Box<dyn HookSession>),
    /// No session could be taken (no free runtime, or a panic of the server code), with the cause for the log: a
    /// seat-granting op of the write is refused with `seat_check_failed`. Nothing is logged when no op grants a seat.
    Unavailable(String),
}

impl SeatSlot {
    /// The slot of a write of `ops` with no session of its own, from `source`. The source is asked only when an op is an
    /// insert or update of `users`. [`Busy`] and a panic of the server code give [`SeatSlot::Unavailable`] (fail closed).
    /// It logs nothing: `check_seat` logs the one line of a refused op, with its kind.
    pub(crate) fn take(source: Option<&SeatCodeSource>, ops: &[Op]) -> SeatSlot {
        let Some(source) = source else { return SeatSlot::Absent };
        if !ops.iter().any(is_seat_op) {
            return SeatSlot::Absent;
        }
        let taken = std::panic::catch_unwind(AssertUnwindSafe(|| source().map(|code| code.seat_session())));
        match taken {
            Ok(None | Some(Ok(None))) => SeatSlot::Absent,
            Ok(Some(Ok(Some(session)))) => SeatSlot::Held(session),
            Ok(Some(Err(Busy))) => SeatSlot::Unavailable("no runtime was free for the seat hook".into()),
            Err(payload) => {
                SeatSlot::Unavailable(format!("the server code panicked when it gave the seat session: {}", panic_message(payload)))
            }
        }
    }
}

/// True for an op that the seat check can see: an insert or an update of the built-in collection `users`. A session of
/// server code must carry the seat rules for a write with such an op (`ServerCode::session`), and a write with no session
/// takes a seat session for it (`ServerCode::seat_session`): both use this one test, so they cannot disagree.
#[must_use]
pub fn is_seat_op(op: &Op) -> bool {
    matches!(op, Op::Insert { collection, .. } | Op::Update { collection, .. } if is_users(collection))
}

/// True for the built-in collection `users`.
pub(crate) fn is_users(collection: &CollectionName) -> bool {
    collection.package().is_none() && collection.short() == USERS_TABLE
}

/// The text of `field` of `row`, when it is a text.
fn text(row: &Row, field: &str) -> Option<String> {
    match row.get(field) {
        Some(Value::Text(text)) => Some(text.clone()),
        _ => None,
    }
}

/// The flag `field` of `row`: a true boolean or a non-zero integer; else false.
fn flag(row: &Row, field: &str) -> bool {
    match row.get(field) {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Int(int)) => *int != 0,
        _ => false,
    }
}

/// A row that is not deleted and not disabled.
fn live(row: &Row) -> bool {
    !flag(row, "deleted") && !flag(row, "disabled")
}

/// The kind of seat that the op from `old` to `new` grants, or `None` when it grants none (R2 and R3 of the plan). An
/// insert takes `insert` as its kind. A role change in either direction is seat-granting: only the app knows which roles
/// are seats. A removed superuser flag is not.
pub(crate) fn granted(old: Option<&Row>, new: &Row, insert: SeatKind) -> Option<SeatKind> {
    if !live(new) {
        return None;
    }
    let Some(old) = old else { return Some(insert) };
    if !live(old) {
        return Some(SeatKind::Enable);
    }
    if old.get("role") != new.get("role") {
        return Some(SeatKind::Role);
    }
    if !flag(old, "superuser") && flag(new, "superuser") {
        return Some(SeatKind::Superuser);
    }
    None
}

/// The counts of the live rows of `users` other than `id`: one static statement with one bound value. A NULL flag reads
/// as false, as `live` reads a missing flag.
fn counts(conn: &Connection, id: &str) -> rusqlite::Result<SeatCounts> {
    let mut statement = conn.prepare_cached(
        "SELECT role, count(*), coalesce(sum(coalesce(superuser, 0)), 0) FROM users \
         WHERE coalesce(deleted, 0) = 0 AND coalesce(disabled, 0) = 0 AND id <> ?1 GROUP BY role",
    )?;
    let mut counts = SeatCounts::default();
    let rows = statement.query_map([id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
    for row in rows {
        let (role, live, superusers) = row?;
        let (live, superusers) = (u64::try_from(live).unwrap_or(0), u64::try_from(superusers).unwrap_or(0));
        counts.live = counts.live.saturating_add(live);
        counts.superusers = counts.superusers.saturating_add(superusers);
        *counts.by_role.entry(role.unwrap_or_default()).or_default() += live;
    }
    Ok(counts)
}

/// The transaction server of a seat hook: it refuses each request. The hook is pure.
struct RefuseAll;

impl TxServer for RefuseAll {
    fn serve(&mut self, _request: TxRequest, _session: &mut dyn HookSession) -> TxReply {
        TxReply::Failed(DbError {
            code: "unavailable_here",
            message: "a seat hook cannot use the database: it decides from its input only".into(),
            field: None,
            reason: None,
        })
    }
}

/// The refusal of a seat check that could not run, with its one `error` log line: the kind and the cause, no email.
fn failed(kind: SeatKind, id: &str, cause: &str) -> WriteError {
    tracing::error!(event = "seat_check_failed", kind = kind.as_str(), user = %id, cause = %cause, "the seat rule could not be checked; the write is refused");
    WriteError::SeatCheckFailed
}

/// As [`failed`], for a seat hook that threw: the one line also has the frames of the mapped stack, so that the line of
/// the rule that failed can be found. A frame holds a file, a line and a function name. The message is the app's text
/// and can hold a value of the row (an email address), so it stays out, with each stack line that is not a frame (a
/// header line can repeat the message). App code that names a function from row data, or sets `stack` itself, can
/// still put a value in a frame line; server code is trusted, and it can log any value with `log` too.
fn failed_with_stack(kind: SeatKind, id: &str, stack: &str) -> WriteError {
    let frames = stack.lines().filter(|line| line.trim_start().starts_with("at ")).collect::<Vec<_>>().join("\n");
    tracing::error!(event = "seat_check_failed", kind = kind.as_str(), user = %id, cause = "the hook threw", stack = %frames, "the seat rule could not be checked; the write is refused");
    WriteError::SeatCheckFailed
}

/// The cause of a failed seat hook call, for the log line: the kind of the failure only. The text of a throw is the
/// app's text and can hold a value of the row (an email address), so it is not logged (a throw logs its stack frames
/// with [`failed_with_stack`]).
fn cause_of(error: &HookError) -> &'static str {
    match error {
        HookError::Rejected { .. } => "rejected",
        HookError::Denied => "the hook threw a forbidden error",
        HookError::InvalidRow { .. } => "the hook threw an invalid_row error",
        HookError::RowTooLarge { .. } => "the hook threw a row_too_large error",
        HookError::Failed(_) => "the hook failed",
        HookError::Threw { .. } => "the hook threw",
        HookError::OutOfMemory => "the runtime reached its memory limit",
        HookError::Timeout(crate::session::TimeoutKind::Cpu) => "the seat hooks used up their CPU time",
        HookError::Timeout(crate::session::TimeoutKind::Wall) => "the seat hooks did not end in time",
    }
}

/// The seat check of one insert (`old` is `None`) or update of `users`, on the row `new` that the op is about to store.
/// `session` is the write's own session; with none, the seat slot of the write (`Writing::seat`). With no seat hook, or
/// an op that grants no seat, it does nothing: no read and no call.
///
/// # Errors
///
/// `seat_refused` with the app's message (capped) for a refusal; `seat_check_failed` for each other end: no free runtime,
/// a failed count read, a throw, the memory limit, the deadline, a panic of the session.
pub(crate) fn check_seat(
    w: &mut Writing<'_, '_>,
    session: Option<&mut (dyn HookSession + '_)>,
    authority: &Authority,
    place: &Place<'_>,
    old: Option<&Row>,
    new: &Row,
) -> Result<(), WriteError> {
    let unavailable = match (&session, &w.seat) {
        (None, SeatSlot::Unavailable(cause)) => Some(cause.clone()),
        _ => None,
    };
    let hooks: Vec<usize> = match (&session, &w.seat) {
        (Some(session), _) => session.table().seat.clone(),
        (None, SeatSlot::Held(session)) => session.table().seat.clone(),
        (None, SeatSlot::Absent | SeatSlot::Unavailable(_)) => Vec::new(),
    };
    if hooks.is_empty() && unavailable.is_none() {
        return Ok(());
    }
    let cause = w.seat_cause.clone();
    let insert = cause.as_ref().map_or(SeatKind::Create, |cause| cause.kind);
    let Some(kind) = granted(old, new, insert) else { return Ok(()) };
    let id = text(new, "id").unwrap_or_default();
    if let Some(unavailable) = unavailable {
        return Err(failed(kind, &id, &unavailable));
    }
    let seats = counts(w.conn, &id).map_err(|error| failed(kind, &id, &format!("the count of the live users failed: {error}")))?;
    let actor = cause.map_or_else(|| actor_of(authority, place), |cause| cause.actor);
    let input = SeatInput { kind, user: SeatUser::of(new), old: old.map(SeatUser::of), actor, seats };
    let collection = CollectionName::new(&PackageName::builtin(), USERS_TABLE).map_err(|error| failed(kind, &id, &error.to_string()))?;
    let deadline = seat_deadline(w, place);
    let timer = w.timer;
    let started = timer.now();
    let session: &mut dyn HookSession = match (session, &mut w.seat) {
        (Some(session), _) => session,
        (None, SeatSlot::Held(session)) => session.as_mut(),
        // The slot was read above: it holds a session.
        (None, SeatSlot::Absent | SeatSlot::Unavailable(_)) => return Err(failed(kind, &id, "the seat session is gone")),
    };
    let mut outcome = Ok(());
    let mut calls = 0;
    // The CPU time of the seat calls of this op so far: they share one budget (the record limit).
    let mut cpu = Duration::ZERO;
    let outermost = place.outer.is_none();
    for index in hooks {
        let call = HookCall {
            kind: HookKind::Seat,
            index,
            collection: collection.clone(),
            operation: None,
            input: HookInput::Seat(Box::new(input.clone())),
            origin: place.origin.clone(),
            // The seat context has no `authority` (its `actor` says who wrote); the call carries it as the other calls do.
            authority: crate::session::HookAuthority::of(authority),
        };
        // A nested write keeps the deadline of the hook that made it, as `op_deadline` gives it.
        let deadline = if outermost {
            Deadline { cpu: deadline.cpu.map(|(budget, limit)| (budget.saturating_sub(cpu), limit)), ..deadline }
        } else {
            deadline
        };
        let used_up = deadline.cpu.is_some_and(|(budget, _)| budget.is_zero()) || timer.now() >= deadline.at;
        if used_up {
            outcome = Err(failed(kind, &id, "the time of the seat hooks was used up before a call"));
            break;
        }
        calls += 1;
        let call_started = timer.now();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| session.call(call, &mut RefuseAll, deadline.hook())));
        // A session that panicked reports no CPU time: its wall time counts instead (fail closed), as in `call_hook`.
        let used = result.as_ref().map_or_else(|_| timer.now().saturating_duration_since(call_started), |outcome| outcome.cpu);
        cpu = cpu.saturating_add(used);
        match result.map(|outcome| outcome.reply) {
            Ok(Ok(_)) => {}
            Ok(Err(HookError::Rejected { reason, message, .. })) => {
                tracing::info!(event = "seat_refused", kind = kind.as_str(), user = %id, reason = %capped(&reason, MAX_STORED_NAME), "the seat rule of the app refused the write");
                outcome = Err(WriteError::SeatRefused { message: capped(&message, MAX_STORED_MESSAGE).to_string() });
                break;
            }
            Ok(Err(HookError::Threw { stack, .. })) => {
                outcome = Err(failed_with_stack(kind, &id, &stack));
                break;
            }
            Ok(Err(error)) => {
                outcome = Err(failed(kind, &id, cause_of(&error)));
                break;
            }
            Err(payload) => {
                outcome = Err(failed(kind, &id, &format!("the seat session panicked: {}", panic_message(payload))));
                break;
            }
        }
    }
    let wall = timer.now().saturating_duration_since(started);
    w.batch.clock.count_seat(cpu, wall, calls, outermost);
    outcome
}

/// The actor of a write with no cause: the user of the authority, else the caller of the origin, else the system.
fn actor_of(authority: &Authority, place: &Place<'_>) -> SeatActor {
    match authority.user().or(place.origin.caller.as_ref()) {
        Some(user) => SeatActor::User(user.id.clone()),
        None => SeatActor::System,
    }
}

/// The seat hook of a [`SeatScript`]: a Rust closure. `Err(HookError::Rejected { .. })` refuses the seat; each other
/// error is a failure of the hook (fail closed).
#[cfg(any(test, feature = "test-support"))]
pub type SeatHook = Arc<dyn Fn(&SeatInput) -> Result<(), HookError> + Send + Sync>;

/// Server code of tests (feature `test-support`) with one seat hook, a Rust closure, and no other hook. It records each
/// input that the hook got. [`ServerCode::seat_session`] gives a session of the hook (or [`Busy`] after
/// [`SeatScript::set_busy`]); [`ServerCode::session`] gives one too when an op of the write is an insert or update of
/// `users` (as the pool of JS runtimes does), so a write that takes its session from the server code checks the seat on
/// it. Attach it with `Database::attach_seat_code(script.source())`.
#[cfg(any(test, feature = "test-support"))]
pub struct SeatScript {
    hook: SeatHook,
    inputs: Arc<std::sync::Mutex<Vec<SeatInput>>>,
    busy: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "test-support"))]
impl SeatScript {
    /// The server code whose seat hook is `hook`.
    pub fn new(hook: impl Fn(&SeatInput) -> Result<(), HookError> + Send + Sync + 'static) -> Arc<SeatScript> {
        Arc::new(SeatScript { hook: Arc::new(hook), inputs: Arc::default(), busy: std::sync::atomic::AtomicBool::new(false) })
    }

    /// The server code whose seat hook refuses a seat when `seats.live` is `cap` or more, with the app's code `seat_cap`
    /// and the message `no free seat`. A guest takes no seat: a row with the role `guest` always passes.
    pub fn cap(cap: u64) -> Arc<SeatScript> {
        SeatScript::new(move |input| {
            if input.user.role == "guest" || input.seats.live < cap {
                return Ok(());
            }
            Err(HookError::Rejected { reason: "seat_cap".into(), message: "no free seat".into(), field: None })
        })
    }

    /// From now on, [`ServerCode::seat_session`] answers [`Busy`] (`true`), or a session again (`false`).
    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, std::sync::atomic::Ordering::SeqCst);
    }

    /// The number of calls of the hook so far.
    pub fn calls(&self) -> usize {
        self.lock().len()
    }

    /// The input of each call of the hook so far, in order.
    pub fn inputs(&self) -> Vec<SeatInput> {
        self.lock().clone()
    }

    /// The code source of this server code, for `Database::attach_seat_code`. It holds the server code itself: a test
    /// has no cycle to break (the binary's source holds a `Weak`).
    pub fn source(self: &Arc<Self>) -> SeatCodeSource {
        let code: Arc<dyn ServerCode> = self.clone();
        Arc::new(move || Some(code.clone()))
    }

    /// A session of the seat hook, for a write that brings its own session (`Database::write_keyed_with`).
    pub fn session_box(&self) -> Box<dyn HookSession> {
        Box::new(SeatScriptSession {
            table: crate::session::HookTable { seat: vec![0], ..crate::session::HookTable::default() },
            hook: self.hook.clone(),
            inputs: self.inputs.clone(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<SeatInput>> {
        self.inputs.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl ServerCode for SeatScript {
    fn session(&self, ops: &[Op]) -> Result<Option<Box<dyn HookSession>>, Busy> {
        if !ops.iter().any(is_seat_op) {
            return Ok(None);
        }
        self.seat_session()
    }

    fn guard(
        &self,
        _session: &mut dyn HookSession,
        _user: &crate::scalar::User,
        _origin: &crate::session::Origin,
        _ops: &[Op],
        _old: &[Option<Row>],
    ) -> Result<(), WriteError> {
        Ok(())
    }

    fn seat_session(&self) -> Result<Option<Box<dyn HookSession>>, Busy> {
        if self.busy.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Busy);
        }
        Ok(Some(self.session_box()))
    }
}

/// The session of a [`SeatScript`]: the seat hook has the index 0.
#[cfg(any(test, feature = "test-support"))]
struct SeatScriptSession {
    table: crate::session::HookTable,
    hook: SeatHook,
    inputs: Arc<std::sync::Mutex<Vec<SeatInput>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl HookSession for SeatScriptSession {
    fn table(&self) -> &crate::session::HookTable {
        &self.table
    }

    fn call(&mut self, call: HookCall, _tx: &mut dyn TxServer, _deadline: crate::session::HookDeadline) -> crate::session::HookOutcome {
        let reply = match call.input {
            HookInput::Seat(input) => {
                self.inputs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((*input).clone());
                (self.hook)(&input).map(|()| crate::session::HookReply::Done)
            }
            _ => Err(HookError::Failed(format!("a seat script got a {} call", call.kind.as_str()))),
        };
        crate::session::HookOutcome { reply, cpu: Duration::ZERO }
    }
}
