//! The functions of `fbtest` that a client calls over the sync socket (plan 2d-1, Task 8), so that each part of the call of
//! a Rust function has a test on a real binary: a read, a write for the caller, a write of the package, a call that waits
//! at a gate, and a refusal.
//!
//! The ids of the rows are the client's: a row has a ULID that the caller made, as the rows of a client write.
use std::collections::BTreeMap;
use std::sync::Arc;

use ferrobase_data::{CollectionName, Op, Row, Value, WriteError};
use ferrobase_js::rpc::FunctionScope;
use ferrobase_packages::package_rpc::{RustCall, RustFunction, RustRpcError};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

/// The collection that the functions write.
const ITEMS: &str = "fbtest/items";

/// The gate of `fbtest.slow`: a call of `fbtest.slow` waits for one permit, and `fbtest.release` gives one. A permit that
/// comes first waits for its call, so the release of a test cannot be lost. It is a field of the package value, so each
/// start of an app has its own.
#[derive(Debug)]
pub(crate) struct Gate(Semaphore);

impl Default for Gate {
    fn default() -> Gate {
        Gate(Semaphore::new(0))
    }
}

impl Gate {
    fn open(&self) {
        self.0.add_permits(1);
    }

    async fn pass(&self) -> Result<(), RustRpcError> {
        let permit = self.0.acquire().await.map_err(|_| RustRpcError::new("server_error", "the gate of fbtest is closed"))?;
        permit.forget();
        Ok(())
    }
}

/// What a test reads from the work that a function detached (`tokio::spawn` of a clone of its call). Each value of the
/// package has its own.
#[derive(Debug)]
pub struct Probes {
    over_seen: Semaphore,
    late_done: Semaphore,
    late_code: std::sync::Mutex<String>,
}

impl Default for Probes {
    fn default() -> Probes {
        Probes { over_seen: Semaphore::new(0), late_done: Semaphore::new(0), late_code: std::sync::Mutex::new(String::new()) }
    }
}

impl Probes {
    /// Resolves when the detached watcher of `fbtest.watchNote` saw its call end.
    pub async fn over_seen(&self) {
        if let Ok(permit) = self.over_seen.acquire().await {
            permit.forget();
        }
    }

    /// Resolves with `ok` or the error code of the write that `fbtest.lateNote` made after its call ended.
    pub async fn late_outcome(&self) -> String {
        if let Ok(permit) = self.late_done.acquire().await {
            permit.forget();
        }
        self.late_code.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

/// One write for the caller, then a detached watcher that tells the test when the call is over.
async fn watch_note(call: RustCall, probes: Arc<Probes>, note: Note) -> Result<Made, RustRpcError> {
    let watcher = call.clone();
    ferrobase_spawn::spawn(async move {
        watcher.over().await;
        probes.over_seen.add_permits(1);
    });
    insert_for_caller(&call, &note.id, &note.title).await?;
    Ok(Made { id: note.id })
}

/// A detached write: the function answers at once, and a clone of its call writes after the call is over. That write must
/// be refused.
async fn late_note(call: RustCall, probes: Arc<Probes>, note: Note) -> Result<(), RustRpcError> {
    let late = call.clone();
    ferrobase_spawn::spawn(async move {
        late.over().await;
        let code = match insert_for_caller(&late, &note.id, &note.title).await {
            Ok(()) => "ok".to_string(),
            Err(error) => error.code,
        };
        *probes.late_code.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = code;
        probes.late_done.add_permits(1);
    });
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct Echo {
    text: String,
}

#[derive(Deserialize)]
struct Note {
    id: String,
    title: String,
}

#[derive(Deserialize)]
struct Slow {
    id: String,
    late: String,
    title: String,
    /// The handler ignores the error of its late write and answers with the id (a handler that swallows a refusal).
    #[serde(default)]
    swallow: bool,
}

#[derive(Serialize)]
struct Made {
    id: String,
}

fn items() -> Result<CollectionName, RustRpcError> {
    CollectionName::parse(ITEMS)
        .map_err(|error| RustRpcError::new("server_error", &format!("the collection {ITEMS} does not parse: {error}")))
}

/// A write of one item for the caller of `call`.
async fn insert_for_caller(call: &RustCall, id: &str, title: &str) -> Result<(), RustRpcError> {
    let row: Row = BTreeMap::from([("id".to_string(), Value::Text(id.into())), ("title".to_string(), Value::Text(title.into()))]);
    call.db().write(vec![Op::Insert { collection: items()?, row }]).await.map(drop)
}

async fn echo(_call: RustCall, args: Echo) -> Result<Echo, RustRpcError> {
    Ok(args)
}

async fn add_note(call: RustCall, note: Note) -> Result<Made, RustRpcError> {
    insert_for_caller(&call, &note.id, &note.title).await?;
    Ok(Made { id: note.id })
}

async fn admin_note(call: RustCall, note: Note) -> Result<Made, RustRpcError> {
    let Note { id, title } = note;
    let row = (id.clone(), title);
    call.admin()
        .write(move |tx| {
            tx.execute("INSERT INTO fbtest_items (id, title) VALUES (?1, ?2)", [&row.0, &row.1])
                .map(drop)
                .map_err(|error| WriteError::Storage(error.to_string()))
        })
        .await?;
    Ok(Made { id })
}

/// One write, then a wait at the gate, then a second write: a test ends the session or the limit in between.
async fn slow(call: RustCall, gate: Arc<Gate>, args: Slow) -> Result<Made, RustRpcError> {
    insert_for_caller(&call, &args.id, &args.title).await?;
    gate.pass().await?;
    let late = insert_for_caller(&call, &args.late, &args.title).await;
    match (late, args.swallow) {
        (Err(error), false) => Err(error),
        _ => Ok(Made { id: args.id }),
    }
}

/// A function with the scope `read` that writes: a token that may only read gets `insufficient_scope` for the write.
async fn try_write(call: RustCall, note: Note) -> Result<Made, RustRpcError> {
    insert_for_caller(&call, &note.id, &note.title).await?;
    Ok(Made { id: note.id })
}

#[derive(Deserialize)]
struct Refuse {
    /// A code of the refusal. With none, the refusal is `rejected` with the reason `locked`.
    #[serde(default)]
    code: Option<String>,
}

async fn refuse(_call: RustCall, args: Refuse) -> Result<(), RustRpcError> {
    match args.code {
        Some(code) => Err(RustRpcError::new(&code, "a detail that only the log may hold")),
        None => Err(RustRpcError::rejected("locked", "the thing is locked").with_field("title")),
    }
}

/// The functions of `fbtest`.
pub(crate) fn functions(gate: &Arc<Gate>, probes: &Arc<Probes>) -> Vec<RustFunction> {
    let slow_gate = gate.clone();
    let release_gate = gate.clone();
    let (watch_probes, late_probes) = (probes.clone(), probes.clone());
    vec![
        RustFunction::typed(
            "watchNote",
            FunctionScope::Write,
            "{ id: string; title: string }",
            "{ id: string }",
            move |call, note: Note| watch_note(call, watch_probes.clone(), note),
        ),
        RustFunction::typed("lateNote", FunctionScope::Write, "{ id: string; title: string }", "null", move |call, note: Note| {
            late_note(call, late_probes.clone(), note)
        }),
        RustFunction::typed("echo", FunctionScope::Read, "{ text: string }", "{ text: string }", echo),
        RustFunction::typed("addNote", FunctionScope::Write, "{ id: string; title: string }", "{ id: string }", add_note),
        RustFunction::typed("adminNote", FunctionScope::Write, "{ id: string; title: string }", "{ id: string }", admin_note),
        RustFunction::typed(
            "slow",
            FunctionScope::Write,
            "{ id: string; late: string; title: string; swallow?: boolean }",
            "{ id: string }",
            move |call, args: Slow| slow(call, slow_gate.clone(), args),
        ),
        RustFunction::typed("tryWrite", FunctionScope::Read, "{ id: string; title: string }", "{ id: string }", try_write),
        RustFunction::typed("refuse", FunctionScope::Read, "{ code?: string }", "null", refuse),
        RustFunction::typed("release", FunctionScope::Read, "unknown", "null", move |_call, _args: serde_json::Value| {
            release_gate.open();
            async { Ok::<(), RustRpcError>(()) }
        }),
    ]
}
