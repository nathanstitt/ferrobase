//! S2: backup copy during appends, restore, and power loss, for each engine (the server document of the room).
//!
//! Setup A: a database with the four tables and one document whose checkpoint is a workbook state of about 8 MB (so
//! that the copy takes many steps). Four writer tasks (clients 201-204, each a yrs client document) append their own
//! keys to the map `m` with no pause, each through its own append transaction.
//!
//! - Case 1 (restore, client edits): `ferrobase_backup::copy::copy_database` copies the database during the appends,
//!   into `<B>/db/data.sqlite`. After the copy the appends go on (lost by the restore); then the server makes one edit
//!   with `SERVER_CLIENT_ID` (key `server-lost`), which each client gets; then each client appends 5 more keys and
//!   makes 5 offline keys that it never sends. The restore: `replace_database_id` on the copy (this is not the
//!   `ferrobase restore` command, which also checks a manifest and a key; the spike puts the copy in place by hand),
//!   then `Database::open`. The server loads the document; each client sends its diff against the server's state
//!   vector; the check: each of the client's own keys is in the merged server document. The server then sends its diff
//!   back, and the two documents are compared.
//! - Case 2 (restore, server edit lost): a second copy of the restored file. After the restore the server makes a new
//!   edit with `SERVER_CLIENT_ID` (key `server-new`) BEFORE the clients reconnect; then the diffs are exchanged both
//!   ways, and the content of the map `m` of the server and of each client is compared. A difference is a fail of
//!   ruling 9 (prep note E4). Each case starts from copies of the clients as they were before any reconnect.
//! - Control of case 2 (not a row of spec section 20): the same, with a server edit of a client id that changed at
//!   the restore (the repair that prep note E4 names), to show that the divergence comes from the reused id.
//! - Case 3 (power loss, owner order): a new database A'. The appends run, stop, and the files `data.sqlite` and
//!   `data.sqlite-wal` are copied as they are (no checkpoint, no `-shm`): the image of the disk at that point. Then the
//!   server edit `server-lost`, 5 more acknowledged appends of each client, and the offline keys. The "power loss":
//!   the image opens with `Database::open` (the WAL recovery of SQLite), so the last acknowledged appends are lost.
//!   Then as case 2. A real power loss with `synchronous=NORMAL` loses a suffix of the commits since the last
//!   checkpoint sync; the image loses exactly the commits after the copy.
//!
//! The server edit is made by a yrs document with `SERVER_CLIENT_ID` that loads the server's current state (the full
//! state of the engine document), so its clock follows the state that the server has, as the room's own edit would;
//! its update is applied to the engine document. The clients are yrs (stand-ins for JavaScript Yjs); each holds its
//! own keys and the server edits, not the keys of the other clients.
use std::collections::BTreeSet;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ferrobase_backup::copy::{SystemPacer, copy_database, open_source};
use ferrobase_data::{Database, Options, Schema, replace_database_id};
use serde_json::Value;

use crate::client::{MapClient, keys_of};
use crate::engine::{Engine, OctoLimited, SERVER_CLIENT_ID, Yrs};
use crate::load::workbook_state;
use crate::report::{self, mib, ms_of};
use crate::scratch::{Scratch, private_dir};
use crate::store::{self, Appended, Batch};

const DOC: &str = "01JZSPIKES2DOC000000000001";
const BASE_CELLS: usize = 24_000;
const CLIENTS: [u64; 4] = [201, 202, 203, 204];
const AFTER: usize = 5;
const OFFLINE: usize = 5;
/// The client id of the control of case 2: not `SERVER_CLIENT_ID`, not a client's.
const CONTROL_CLIENT_ID: u64 = 0x7fff_0001;

struct Client {
    id: u64,
    doc: MapClient,
    /// Every key the client made: acknowledged, lost after the copy, and offline.
    own: BTreeSet<String>,
}

impl Client {
    /// A copy with the same client id and the same state (each case starts from the clients as they were before any
    /// reconnect).
    fn copy(&self) -> Result<Client, String> {
        let doc = MapClient::new(self.id);
        doc.apply(&self.doc.state())?;
        Ok(Client { id: self.id, doc, own: self.own.clone() })
    }
}

fn copies(clients: &[Client]) -> Result<Vec<Client>, String> {
    clients.iter().map(Client::copy).collect()
}

fn open(dir: &Path) -> Result<Arc<Database>, String> {
    Database::open(dir, Schema::default(), Options::default()).map(Arc::new).map_err(|e| format!("open: {e}"))
}

fn append_one(db: &Database, data: Vec<u8>) -> Result<i64, String> {
    match store::append(db, vec![Batch { document: DOC.into(), data, expect_seq: None }], None)?.as_slice() {
        [Appended::Committed(seq)] => Ok(*seq),
        other => Err(format!("append: {other:?}")),
    }
}

/// A database with the tables and the document, its checkpoint the base state.
fn setup(dir: &Path, base: &[u8]) -> Result<Arc<Database>, String> {
    let db = open(dir)?;
    store::create_tables(&db)?;
    store::create_document(&db, DOC, "r1")?;
    store::compact(&db, DOC, 0, base.to_vec(), None)?;
    Ok(db)
}

/// Four writer tasks append with no pause until `stop`. Returns the clients.
fn appenders(
    db: &Arc<Database>,
    stop: &Arc<AtomicBool>,
    acks: &Arc<AtomicU64>,
) -> Result<Vec<std::thread::JoinHandle<Result<Client, String>>>, String> {
    let mut handles = Vec::new();
    for id in CLIENTS {
        let (db, stop, acks) = (db.clone(), stop.clone(), acks.clone());
        let handle = ferrobase_spawn::thread("s2-appender")
            .spawn(move || {
                let mut client = Client { id, doc: MapClient::new(id), own: BTreeSet::new() };
                let mut n = 0_u64;
                while !stop.load(Ordering::Acquire) {
                    n += 1;
                    let key = format!("c{id}-{n}");
                    let update = client.doc.set("m", &key, &format!("value {n} of client {id}"));
                    client.own.insert(key);
                    append_one(&db, update)?;
                    acks.fetch_add(1, Ordering::AcqRel);
                }
                Ok(client)
            })
            .map_err(|e| format!("start an appender: {}", e.kind()))?;
        handles.push(handle);
    }
    Ok(handles)
}

fn join(handles: Vec<std::thread::JoinHandle<Result<Client, String>>>) -> Result<Vec<Client>, String> {
    handles.into_iter().map(|h| h.join().map_err(|_| "an appender panicked".to_string())?).collect()
}

/// The server edit with `SERVER_CLIENT_ID`: a yrs document with that id loads the server's full state, sets `key`,
/// and the update is applied to the server document. Returns the update.
fn server_edit<E: Engine>(server: &E, key: &str, value: &str) -> Result<Vec<u8>, String> {
    edit_as(server, SERVER_CLIENT_ID, key, value)
}

/// [`server_edit`] with another client id (the control of case 2: an id that changes at the restore).
fn edit_as<E: Engine>(server: &E, client: u64, key: &str, value: &str) -> Result<Vec<u8>, String> {
    let editor = MapClient::new(client);
    editor.apply(&server.encode_state().map_err(|e| format!("encode: {}", e.code()))?)?;
    let update = editor.set("m", key, value);
    server.apply(&update).map_err(|e| format!("server apply: {}", e.code()))?;
    Ok(update)
}

fn load<E: Engine>(db: &Database) -> Result<(E, Duration, i64), String> {
    let state = store::read_document(db, DOC)?.ok_or("no data: the document row is gone")?;
    let started = Instant::now();
    let doc = E::load(state.checkpoint.as_ref().map(|(_, s)| s.as_slice()), &state.log_bytes_only())
        .map_err(|e| format!("load: {}", e.code()))?;
    Ok((doc, started.elapsed(), state.seq))
}

/// The files `data.sqlite*` of `from` into the new private directory `to`.
fn copy_files(from: &Path, to: &Path, names: &[&str]) -> Result<u64, String> {
    private_dir(to)?;
    let mut bytes = 0;
    for name in names {
        let source = from.join(name);
        if source.exists() {
            bytes += std::fs::copy(&source, to.join(name)).map_err(|e| format!("copy {name}: {}", e.kind()))?;
        }
    }
    Ok(bytes)
}

fn differences(server: &Value, client: &Value) -> Vec<String> {
    let (s, c) = (server.as_object(), client.as_object());
    let keys: BTreeSet<&String> = s.into_iter().flat_map(|m| m.keys()).chain(c.into_iter().flat_map(|m| m.keys())).collect();
    keys.into_iter()
        .filter(|k| s.and_then(|m| m.get(*k)) != c.and_then(|m| m.get(*k)))
        .map(|k| {
            let show = |v: Option<&Value>| v.map_or_else(|| "absent".to_string(), Value::to_string);
            format!("`{k}`: server {} / client {}", show(s.and_then(|m| m.get(k))), show(c.and_then(|m| m.get(k))))
        })
        .collect()
}

/// After the server document is loaded (and, in cases 2 and 3, after its new edit): the diffs both ways, the check of
/// each client's own keys, and the comparison of the map `m`. Returns (lines, the client keys missing, the clients whose
/// map differs from the server's).
fn exchange<E: Engine>(server: &E, db: &Database, clients: &[Client], text: &mut String) -> Result<(usize, usize), String> {
    let mut missing_total = 0;
    for client in clients {
        let started = Instant::now();
        let diff = client.doc.diff(&server.state_vector().map_err(|e| e.code().to_string())?)?;
        server.apply(&diff).map_err(|e| format!("server apply of a client diff: {}", e.code()))?;
        let merge = started.elapsed();
        let diff_len = diff.len();
        append_one(db, diff)?;
        let have = keys_of(&server.map_of("m").map_err(|e| e.code().to_string())?);
        let missing = client.own.difference(&have).count();
        missing_total += missing;
        text.push_str(&format!(
            "  - client {}: diff {} bytes, server apply {}, own keys {}, missing in the merged document {missing}\n",
            client.id,
            diff_len,
            ms_of(merge),
            client.own.len()
        ));
    }
    let mut differ = 0;
    for client in clients {
        let back = server.encode_diff(&client.doc.state_vector()).map_err(|e| e.code().to_string())?;
        client.doc.apply(&back)?;
        let lines = differences(&server.map_of("m").map_err(|e| e.code().to_string())?, &client.doc.map_json("m"));
        if lines.is_empty() {
            text.push_str(&format!("  - client {}: map `m` equal to the server's after the exchange\n", client.id));
        } else {
            differ += 1;
            text.push_str(&format!(
                "  - client {}: map `m` DIFFERS from the server's after the exchange ({} keys): {}\n",
                client.id,
                lines.len(),
                lines.join("; ")
            ));
        }
    }
    let pending = server.has_pending().map_err(|e| e.code().to_string())?;
    text.push_str(&format!("  - server has a pending update after the exchange: {pending}\n"));
    Ok((missing_total, differ))
}

/// After the appends: the server edit `server-lost` (each client gets it), 5 more appends of each client, 5 offline keys.
fn after_the_cut<E: Engine>(db: &Database, clients: &mut [Client], text: &mut String) -> Result<i64, String> {
    let (server, _, _) = load::<E>(db)?;
    let update = server_edit(&server, "server-lost", "L")?;
    let seq = append_one(db, update.clone())?;
    text.push_str(&format!("  - the server edit `server-lost` (SERVER_CLIENT_ID) committed at seq {seq}; each client applied it\n"));
    let mut last = seq;
    for client in clients.iter_mut() {
        client.doc.apply(&update)?;
        for j in 1..=AFTER {
            let key = format!("c{}-after-{j}", client.id);
            let edit = client.doc.set("m", &key, "after");
            client.own.insert(key);
            last = append_one(db, edit)?;
        }
        for j in 1..=OFFLINE {
            let key = format!("c{}-off-{j}", client.id);
            let _ = client.doc.set("m", &key, "offline");
            client.own.insert(key);
        }
    }
    Ok(last)
}

fn engine_cases<E: Engine>(scratch: &Scratch, base: &[u8], out: &mut String) -> Result<(), String> {
    let root = scratch.fresh(E::NAME)?;
    let name = E::NAME;
    out.push_str(&format!("### Engine `{name}`\n\n"));
    // ----- Cases 1 and 2: the online copy during appends, then the restore.
    let a = root.join("a").join("db");
    let db = setup(&a, base)?;
    let stop = Arc::new(AtomicBool::new(false));
    let acks = Arc::new(AtomicU64::new(0));
    let handles = appenders(&db, &stop, &acks)?;
    std::thread::sleep(Duration::from_millis(300));
    let b = root.join("b").join("db");
    private_dir(&b)?;
    let source = open_source(&a.join("data.sqlite")).map_err(|e| format!("open the copy source: {e:?}"))?;
    let acks_before = acks.load(Ordering::Acquire);
    let started = Instant::now();
    let cancel = AtomicBool::new(false);
    let copied = copy_database(&source, &b.join("data.sqlite"), &cancel, &SystemPacer, None).map_err(|e| format!("copy: {e:?}"));
    let copy_time = started.elapsed();
    let acks_during = acks.load(Ordering::Acquire) - acks_before;
    drop(source);
    std::thread::sleep(Duration::from_millis(300));
    stop.store(true, Ordering::Release);
    let mut clients = join(handles)?;
    let copied = copied?;
    out.push_str(&format!(
        "- Online copy (`copy_database`, `SystemPacer`): {}, {} bytes ({}), {} steps, {} restarts; {acks_during} appends acknowledged during the copy; {} appends in all from the four tasks\n",
        ms_of(copy_time),
        copied.bytes,
        mib(copied.bytes),
        copied.steps,
        copied.restarts,
        acks.load(Ordering::Acquire)
    ));
    let mut text = String::new();
    let last = after_the_cut::<E>(&db, &mut clients, &mut text)?;
    out.push_str(&text);
    db.close().map_err(|e| format!("close A: {e}"))?;
    drop(db);
    // The restore by hand: a new database id on the copy, then the open.
    let mut conn = ferrobase_data::connection::open(b.join("data.sqlite")).map_err(|e| format!("open the copy: {e}"))?;
    let (old, new) = replace_database_id(&mut conn).map_err(|e| format!("replace_database_id: {e}"))?;
    drop(conn);
    let c = root.join("c").join("db");
    copy_files(&b, &c, &["data.sqlite", "data.sqlite-wal"])?;
    let control_dir = root.join("d").join("db");
    copy_files(&b, &control_dir, &["data.sqlite", "data.sqlite-wal"])?;
    // Each case starts from the clients as they were before any reconnect.
    let (clients2, clients_control) = (copies(&clients)?, copies(&clients)?);
    out.push_str(&format!(
        "- Restore: `replace_database_id` on the copy (old id != new id: {}), then `Database::open` (not the `restore` command). Source seq at the end {last}\n",
        old != new
    ));
    // Case 1.
    let db = open(&b)?;
    let integrity = store::integrity_check(&db)?;
    let (server, load_time, seq) = load::<E>(&db)?;
    out.push_str(&format!(
        "- Case 1 (restore, clients with newer state): restored seq {seq}, so {} acknowledged batches are lost; integrity_check {integrity}; server load {}\n",
        last - seq,
        ms_of(load_time)
    ));
    let mut text = String::new();
    let (missing1, differ1) = exchange(&server, &db, &clients, &mut text)?;
    out.push_str(&text);
    let (reloaded, _, _) = load::<E>(&db)?;
    let same = reloaded.map_of("m").ok() == server.map_of("m").ok();
    out.push_str(&format!("  - the merged document reloaded from the database equals the server's in memory: {same}\n"));
    db.close().map_err(|e| format!("close B: {e}"))?;
    let case1 = if missing1 == 0 && same && integrity == "ok" {
        format!(
            "pass (0 client edits lost; {} batches lost by the restore came back from the clients; maps differ after exchange: {differ1})",
            last - seq
        )
    } else {
        format!("FAIL ({missing1} client edits missing, reload equal {same}, integrity {integrity})")
    };
    // Case 2: the same restored file, a new server edit before the clients reconnect.
    let db = open(&c)?;
    let (server, _, seq) = load::<E>(&db)?;
    let update = server_edit(&server, "server-new", "N")?;
    let new_seq = append_one(&db, update)?;
    out.push_str(&format!(
        "- Case 2 (restore, the lost history holds a server edit that the clients hold): restored seq {seq}; the server edits `server-new` with SERVER_CLIENT_ID before the clients reconnect (seq {new_seq})\n"
    ));
    let mut text = String::new();
    let (missing2, differ2) = exchange(&server, &db, &clients2, &mut text)?;
    out.push_str(&text);
    db.close().map_err(|e| format!("close C: {e}"))?;
    let case2 = if differ2 == 0 && missing2 == 0 {
        "pass (the documents converge)".to_string()
    } else {
        format!("FAIL ruling 9: {differ2} of 4 clients diverge from the server; {missing2} client edits missing")
    };
    // Control of case 2 (not a row of spec section 20): the same, but the server's new edit uses a client id that
    // changed at the restore (the repair of prep note E4).
    let db = open(&control_dir)?;
    let (server, _, _) = load::<E>(&db)?;
    let update = edit_as(&server, CONTROL_CLIENT_ID, "server-new", "N")?;
    append_one(&db, update)?;
    out.push_str(&format!("- Control of case 2: the same restored file; the server's new edit uses client id {CONTROL_CLIENT_ID:#x} (an id that changed at the restore)\n"));
    let mut text = String::new();
    let (missing_c, differ_c) = exchange(&server, &db, &clients_control, &mut text)?;
    out.push_str(&text);
    db.close().map_err(|e| format!("close D: {e}"))?;
    let control = if differ_c == 0 && missing_c == 0 {
        "converge (a new server client id after the restore)".to_string()
    } else {
        format!("{differ_c} of 4 clients diverge; {missing_c} client edits missing")
    };
    // ----- Case 3: power loss.
    let p_source = root.join("p0").join("db");
    let db = setup(&p_source, base)?;
    let stop = Arc::new(AtomicBool::new(false));
    let acks = Arc::new(AtomicU64::new(0));
    let handles = appenders(&db, &stop, &acks)?;
    std::thread::sleep(Duration::from_millis(300));
    stop.store(true, Ordering::Release);
    let mut clients3 = join(handles)?;
    let image = root.join("p").join("db");
    let image_bytes = copy_files(&p_source, &image, &["data.sqlite", "data.sqlite-wal"])?;
    let wal_bytes = std::fs::metadata(image.join("data.sqlite-wal")).map_or(0, |m| m.len());
    let image_seq = store::read_document(&db, DOC)?.map_or(-1, |s| s.seq);
    let mut text = String::new();
    let last = after_the_cut::<E>(&db, &mut clients3, &mut text)?;
    db.close().map_err(|e| format!("close P0: {e}"))?;
    drop(db);
    let db = open(&image)?;
    let integrity = store::integrity_check(&db)?;
    let (server, _, seq) = load::<E>(&db)?;
    out.push_str(&format!(
        "- Case 3 (power loss): image of `data.sqlite` + `data.sqlite-wal` ({image_bytes} bytes, WAL {wal_bytes} bytes) at seq {image_seq}; {} appends before it; then:\n{text}  - after the \"power loss\" the image opens at seq {seq}: {} acknowledged batches lost; integrity_check {integrity}\n",
        acks.load(Ordering::Acquire),
        last - seq
    ));
    let update = server_edit(&server, "server-new", "N")?;
    let new_seq = append_one(&db, update)?;
    out.push_str(&format!("  - the server edits `server-new` with SERVER_CLIENT_ID before the clients reconnect (seq {new_seq})\n"));
    let mut text = String::new();
    let (missing3, differ3) = exchange(&server, &db, &clients3, &mut text)?;
    out.push_str(&text);
    db.close().map_err(|e| format!("close P: {e}"))?;
    let case3 = if differ3 == 0 && missing3 == 0 && integrity == "ok" {
        "pass (the documents converge)".to_string()
    } else {
        format!("FAIL ruling 9: {differ3} of 4 clients diverge from the server; {missing3} client edits missing; integrity {integrity}")
    };
    out.push('\n');
    out.push_str(&report::verdict("S2 case 1: restore, clients merge their newer state", name, &case1));
    out.push_str(&report::verdict("S2 case 2: restore, a lost server edit, new server edit (fixed id)", name, &case2));
    out.push_str(&report::verdict("S2 case 3: power loss (lost WAL tail), new server edit (fixed id)", name, &case3));
    out.push_str(&report::verdict("S2 control of case 2 (not a spec row): a new server client id after the restore", name, &control));
    out.push_str(&report::verdict(
        "S2 copy time / size / steps / restarts",
        name,
        &format!("{} / {} / {} / {}", ms_of(copy_time), mib(copied.bytes), copied.steps, copied.restarts),
    ));
    out.push('\n');
    Ok(())
}

pub fn run() -> ExitCode {
    match run_all() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("s2: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_all() -> Result<(), String> {
    let scratch = Scratch::new("s2")?;
    let mut text = report::part_header("S2", "all", scratch.path());
    let base = workbook_state(BASE_CELLS);
    text.push_str(&format!("Base state: {} cells, {} bytes ({}).\n\n", BASE_CELLS, base.len(), mib(base.len() as u64)));
    let mut failures = Vec::new();
    let yrs = engine_cases::<Yrs>(&scratch, &base, &mut text);
    let octo = engine_cases::<OctoLimited>(&scratch, &base, &mut text);
    for (name, result) in [(Yrs::NAME, yrs), (OctoLimited::NAME, octo)] {
        if let Err(e) = result {
            text.push_str(&format!("\n{name}: ERROR: {e}\n"));
            text.push_str(&report::verdict("S2 run", name, &format!("ERROR: {e}")));
            failures.push(name);
        }
    }
    report::write_part("s2", "all", &text)?;
    if failures.is_empty() { Ok(()) } else { Err(format!("errors in {failures:?}")) }
}
