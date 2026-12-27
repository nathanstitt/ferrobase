//! S5 (task 3): do the Yjs checkpoints of the local tinycld development database load in each engine?
//!
//! The tinycld server may run and is never stopped. `s5` runs only when no process holds `data.db`, `data.db-wal` or
//! `data.db-shm` (`lsof` just before the copy), makes a plain file copy of the files into a scratch directory (mode
//! 0700, outside every git work tree, deleted on drop; a directory that a killed run left is deleted at the start),
//! checks that the sizes and mtimes of the source did not change during the copy, and opens only the copy. The source
//! is never opened with SQLite.
//!
//! Private data: the output has only ordinals, kinds, sizes, epochs, booleans, counts and our own codes. It has no
//! row id, room id, root name, file name, fingerprint, base64, engine or SQLite error text, or panic message (the
//! panic hook prints only "panic").
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::SystemTime;

use base64::Engine as _;
use rusqlite::OptionalExtension;
use serde_json::Value;

use crate::canon::canonical;
use crate::engine::{Engine, EngineError, MAX_STATE_BYTES, OctoLimited, OctoPlain, RootKind, Yrs};

/// The three files of the database, in the order of the copy.
const DB_FILES: [&str; 3] = ["data.db", "data.db-wal", "data.db-shm"];
/// The fixed name of the scratch directory in the temp dir: a killed run leaves it, the next run deletes it.
const SCRATCH_NAME: &str = "yjs-2d3-s5";
/// The client id of the readers of this module (no edit is made, so no block of this id is written).
const READER_CLIENT_ID: u64 = 0x7fff_fffc;

/// Why `s5` stopped before a result: our own codes.
enum Stop {
    /// The run must not go on (a process holds a file, or the copy is torn). Nothing is written.
    Blocked(&'static str),
    /// A step failed.
    Failed(&'static str),
}

// ---------------------------------------------------------------------------------------------------------------
// The scratch directory

/// The scratch directory: mode 0700, deleted on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Scratch, Stop> {
        use std::os::unix::fs::DirBuilderExt;
        let temp = std::fs::canonicalize(std::env::temp_dir()).map_err(|_| Stop::Failed("temp_dir"))?;
        if temp.ancestors().any(|dir| dir.join(".git").exists()) {
            return Err(Stop::Failed("temp_dir_in_repo"));
        }
        let path = temp.join(SCRATCH_NAME);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path).map_err(|_| Stop::Failed("old_scratch"))?,
            Ok(_) => std::fs::remove_file(&path).map_err(|_| Stop::Failed("old_scratch"))?,
            Err(_) => {}
        }
        std::fs::DirBuilder::new().mode(0o700).create(&path).map_err(|_| Stop::Failed("scratch"))?;
        Ok(Scratch(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The lsof check and the copy

/// What the copy step saw, for the report.
struct CopyReport {
    present: [bool; 3],
    holders: usize,
    unchanged: bool,
    sizes_equal: bool,
}

/// The size, mtime and inode of a source file.
#[derive(PartialEq)]
struct Snapshot {
    len: u64,
    modified: Option<SystemTime>,
    ino: u64,
}

fn snapshot(path: &Path) -> Result<Option<Snapshot>, Stop> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(Snapshot { len: meta.len(), modified: meta.modified().ok(), ino: meta.ino() })),
        Ok(_) => Err(Stop::Failed("source_not_a_file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Stop::Failed("source_stat")),
    }
}

/// The number of open handles on `files` (lines after the header of `lsof`). `lsof` exits 1 with no output when no
/// process holds a file, and also exits 1 (with output) when only some of the files are held.
fn holders(files: &[PathBuf]) -> Result<usize, Stop> {
    let output = Command::new("lsof").arg("--").args(files).output().map_err(|_| Stop::Failed("lsof_start"))?;
    // Fail closed: lsof writes an error (a missing file, no permission) to stderr and may still exit 1 with no
    // output, which would read as "no holder".
    if !output.stderr.is_empty() {
        return Err(Stop::Failed("lsof_error"));
    }
    let lines = String::from_utf8_lossy(&output.stdout).lines().filter(|line| !line.trim().is_empty()).count();
    match (output.status.code(), lines) {
        (Some(1), 0) => Ok(0),
        (Some(0 | 1), n) if n > 1 => Ok(n - 1),
        _ => Err(Stop::Failed("lsof_failed")),
    }
}

/// The lsof check, then a plain copy of the files that exist, then the check for a torn copy.
fn copy_database(pb_data: &Path, scratch: &Path) -> Result<CopyReport, Stop> {
    let sources: Vec<PathBuf> = DB_FILES.iter().map(|name| pb_data.join(name)).collect();
    let before: Vec<Option<Snapshot>> = sources.iter().map(|path| snapshot(path)).collect::<Result<_, _>>()?;
    if before[0].is_none() {
        return Err(Stop::Failed("no_source_database"));
    }
    let present = [before[0].is_some(), before[1].is_some(), before[2].is_some()];
    let existing: Vec<PathBuf> = sources.iter().zip(&before).filter(|(_, snap)| snap.is_some()).map(|(path, _)| path.clone()).collect();
    let held = holders(&existing)?;
    if held > 0 {
        return Err(Stop::Blocked("a process holds the database"));
    }
    for ((source, name), present) in sources.iter().zip(DB_FILES).zip(present) {
        if present {
            std::fs::copy(source, scratch.join(name)).map_err(|_| Stop::Failed("copy"))?;
        }
    }
    let after: Vec<Option<Snapshot>> = sources.iter().map(|path| snapshot(path)).collect::<Result<_, _>>()?;
    let unchanged = before == after;
    let mut sizes_equal = true;
    for ((name, snap), present) in DB_FILES.iter().zip(&before).zip(present) {
        if let (true, Some(snap)) = (present, snap) {
            let copied = std::fs::symlink_metadata(scratch.join(name)).map_err(|_| Stop::Failed("copy_stat"))?;
            sizes_equal &= copied.len() == snap.len;
        }
    }
    if !unchanged || !sizes_equal {
        return Err(Stop::Blocked("the source changed during the copy (torn copy)"));
    }
    Ok(CopyReport { present, holders: held, unchanged, sizes_equal })
}

// ---------------------------------------------------------------------------------------------------------------
// The rows of the copy

/// One checkpoint row, as read from the copy (private: never printed).
struct Row {
    room_kind: String,
    epoch: String,
    fingerprint: String,
    state: String,
    /// The `file` value of the `drive_items` row of the room: `None` when the row is gone, or for a kind with no item.
    file: Option<String>,
    drive_items: bool,
}

/// What the table held.
enum Rows {
    NoTable,
    Rows(Vec<Row>),
}

const HAS_TABLE: &str = "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1";
const CHECKPOINTS: &str = "SELECT room_kind, room_id, epoch, fingerprint, state FROM realtime_doc_checkpoints ORDER BY room_kind, id";
const DRIVE_FILE: &str = "SELECT file FROM drive_items WHERE id = ?1";

fn epoch_text(value: rusqlite::types::Value) -> String {
    match value {
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Real(x) => x.to_string(),
        _ => "not_a_number".to_string(),
    }
}

/// Reads every row of the copy, then closes the connection (no query runs during the engine work).
fn read_rows(copy: &Path) -> Result<Rows, Stop> {
    let conn = ferrobase_data::connection::open_unchanged(copy, true).map_err(|_| Stop::Failed("open_copy"))?;
    let has_table = |name: &str| -> Result<bool, Stop> {
        conn.query_row(HAS_TABLE, [name], |row| row.get::<_, i64>(0)).map(|n| n > 0).map_err(|_| Stop::Failed("sqlite_schema"))
    };
    if !has_table("realtime_doc_checkpoints")? {
        return Ok(Rows::NoTable);
    }
    let drive_items = has_table("drive_items")?;
    let mut rows = Vec::new();
    {
        let mut statement = conn.prepare(CHECKPOINTS).map_err(|_| Stop::Failed("sqlite_prepare"))?;
        let mut query = statement.query([]).map_err(|_| Stop::Failed("sqlite_query"))?;
        while let Some(row) = query.next().map_err(|_| Stop::Failed("sqlite_row"))? {
            let get = |i: usize| row.get::<_, Option<String>>(i).map(Option::unwrap_or_default).map_err(|_| Stop::Failed("sqlite_column"));
            let room_kind = get(0)?;
            let room_id = get(1)?;
            let epoch = row.get::<_, rusqlite::types::Value>(2).map(epoch_text).map_err(|_| Stop::Failed("sqlite_column"))?;
            let fingerprint = get(3)?;
            let state = get(4)?;
            let file = if drive_items && (room_kind == "text-doc" || room_kind == "calc") {
                conn.query_row(DRIVE_FILE, [&room_id], |r| r.get::<_, Option<String>>(0))
                    .optional()
                    .map_err(|_| Stop::Failed("sqlite_drive_items"))?
                    .map(Option::unwrap_or_default)
            } else {
                None
            };
            rows.push(Row { room_kind, epoch, fingerprint, state, file, drive_items });
        }
    }
    conn.close().map_err(|_| Stop::Failed("sqlite_close"))?;
    Ok(Rows::Rows(rows))
}

// ---------------------------------------------------------------------------------------------------------------
// The checks of one row

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Text,
    Calc,
    Boards,
    Other,
}

impl Kind {
    fn of(room_kind: &str) -> Kind {
        match room_kind {
            "text-doc" => Kind::Text,
            "calc" => Kind::Calc,
            "boards" => Kind::Boards,
            _ => Kind::Other,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Text => "Text",
            Kind::Calc => "Calc",
            Kind::Boards => "Boards",
            Kind::Other => "Other",
        }
    }
}

/// How a root is read: through the trait, or as a `Y.Array` (the trait has no array read).
#[derive(Clone, Copy)]
enum ReadKind {
    Root(RootKind),
    Array,
}

/// The kind of a root of a room, from the layouts of tinycld (text: `prosemirror`, `clientAuthors`,
/// `clientFirstSeen`, `suggestions`, `editEvents`; calc: `sheets`, `cells`, `workbook`, `namedRanges`, `pivots`;
/// boards: an `XmlFragment` per card field, `card:…`). An unknown root is not compared.
fn read_kind(kind: Kind, root: &str) -> Option<ReadKind> {
    match (kind, root) {
        (Kind::Text, "prosemirror") => Some(ReadKind::Root(RootKind::Xml)),
        (Kind::Text, "clientAuthors" | "clientFirstSeen" | "suggestions") => Some(ReadKind::Root(RootKind::Map)),
        (Kind::Text, "editEvents") => Some(ReadKind::Array),
        (Kind::Calc, "sheets" | "cells" | "workbook" | "namedRanges" | "pivots") => Some(ReadKind::Root(RootKind::Map)),
        (Kind::Boards, name) if name.starts_with("card:") => Some(ReadKind::Root(RootKind::Xml)),
        _ => None,
    }
}

/// The load of one engine.
struct Load {
    /// `Ok` or our error code.
    load: Result<(), &'static str>,
    /// Pending updates after the load (`None` when the load failed), or our error code.
    pending: Option<Result<bool, &'static str>>,
}

fn load<E: Engine>(state: &[u8]) -> (Load, Option<E>) {
    match E::load(Some(state), &[]) {
        Ok(doc) => {
            let pending = doc.has_pending().map_err(EngineError::code);
            (Load { load: Ok(()), pending: Some(pending) }, Some(doc))
        }
        Err(error) => (Load { load: Err(error.code()), pending: None }, None),
    }
}

/// The content check of the two engines.
enum Content {
    Equal {
        roots: usize,
    },
    Differ(&'static str),
    /// The read of a root differs: the root (its name for Text and Calc, whose root names are fixed in tinycld code;
    /// "a card root" for Boards, whose root names hold card ids) and the first difference (structural keys and value
    /// types only, no content).
    DifferAt {
        root: String,
        at: String,
    },
    /// The reads differ only by known causes: `private_numbers`, y-octo reads a float in a format or an embed as the
    /// private map of serde_json's `arbitrary_precision` (S7 K7); `run_split`, the engines split the text of a node
    /// into runs differently, where adjacent runs have the same formats (the same text and formats).
    Known {
        private_numbers: bool,
        run_split: bool,
        unknown_root: bool,
        roots: usize,
    },
    NotCompared(&'static str),
}

impl Content {
    fn text(&self) -> String {
        match self {
            Content::Equal { .. } => "equal".to_string(),
            Content::Differ(cause) => format!("differ ({cause})"),
            Content::DifferAt { root, at } => format!("differ (root content: {root}, first difference at `{at}`)"),
            Content::Known { private_numbers, run_split, unknown_root, .. } => {
                let mut causes = Vec::new();
                if *private_numbers {
                    causes.push("floats as the `arbitrary_precision` map in y-octo, S7 K7");
                }
                if *run_split {
                    causes.push("adjacent text runs with the same formats split differently");
                }
                if *unknown_root {
                    causes.push("an unknown root not compared");
                }
                format!("equal but for known causes ({})", causes.join("; "))
            }
            Content::NotCompared(cause) => format!("not compared ({cause})"),
        }
    }

    fn differs(&self) -> bool {
        matches!(self, Content::Differ(_) | Content::DifferAt { .. })
    }
}

/// The object keys of the canonical reads that are structure (from `js/canon.cjs`), not document data.
const STRUCTURAL_KEYS: [&str; 8] = ["tag", "attrs", "children", "text", "insert", "embed", "fragment", "other"];

fn shape(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "map",
    }
}

/// The path of the first difference of `a` (yrs) and `b` (y-octo), with array indexes, structural keys (other keys
/// as `<key>`) and value types: no content.
fn first_difference(a: &Value, b: &Value, path: &mut String) -> Option<String> {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                let len = path.len();
                let _ = write!(path, "[{i}]");
                if let Some(found) = first_difference(p, q, path) {
                    return Some(found);
                }
                path.truncate(len);
            }
            (x.len() != y.len()).then(|| format!("{path}: array of {} in yrs, {} in y-octo", x.len(), y.len()))
        }
        (Value::Object(x), Value::Object(y)) => {
            let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for key in keys {
                let name = if STRUCTURAL_KEYS.contains(&key.as_str()) { key.as_str() } else { "<key>" };
                let len = path.len();
                let _ = write!(path, ".{name}");
                match (x.get(key), y.get(key)) {
                    (Some(p), Some(q)) => {
                        if let Some(found) = first_difference(p, q, path) {
                            return Some(found);
                        }
                    }
                    (Some(_), None) => return Some(format!("{path}: only in yrs")),
                    (None, Some(_)) => return Some(format!("{path}: only in y-octo")),
                    (None, None) => {}
                }
                path.truncate(len);
            }
            None
        }
        _ if a == b => None,
        (Value::String(x), Value::String(y)) => {
            let units = |s: &str| s.encode_utf16().count();
            let prefix = x.starts_with(y.as_str()) || y.starts_with(x.as_str());
            Some(format!(
                "{path}: strings of {} and {} UTF-16 units (yrs, y-octo); one a prefix of the other: {}",
                units(x),
                units(y),
                yes(prefix)
            ))
        }
        _ => Some(format!("{path}: {} in yrs, {} in y-octo (values differ)", shape(a), shape(b))),
    }
}

/// The text of every `insert` of a canonical tree, in order: to tell a different split of the text chunks from a
/// different text.
fn all_inserts(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| all_inserts(item, out)),
        Value::Object(map) => {
            for (key, item) in map {
                match (key.as_str(), item) {
                    ("insert", Value::String(s)) => out.push_str(s),
                    _ => all_inserts(item, out),
                }
            }
        }
        _ => {}
    }
}

/// The content-free description of a difference of two canonical reads.
fn describe_difference(yrs_text: &str, octo_text: &str) -> String {
    match (serde_json::from_str::<Value>(yrs_text), serde_json::from_str::<Value>(octo_text)) {
        (Ok(a), Ok(b)) => {
            let first = first_difference(&a, &b, &mut String::from("$")).unwrap_or_else(|| "no structural difference found".to_string());
            let (mut x, mut y) = (String::new(), String::new());
            all_inserts(&a, &mut x);
            all_inserts(&b, &mut y);
            let units = |s: &str| s.encode_utf16().count();
            let (merged_a, merged_b) = (merge_runs(&a), merge_runs(&b));
            let after_merge = match first_difference(&merged_a, &merged_b, &mut String::from("$")) {
                None => "none: the two reads differ only in how adjacent text runs with the same formats are split".to_string(),
                Some(found) => found,
            };
            format!(
                "{first}; all inserted text of the root equal: {} ({} and {} UTF-16 units); first difference after adjacent runs with the same formats are merged: {after_merge}",
                yes(x == y),
                units(&x),
                units(&y)
            )
        }
        _ => "a read is not JSON".to_string(),
    }
}

/// The tree with the adjacent `{insert, attrs}` chunks of equal `attrs` of each XML text node merged into one. An XML
/// text node of the canonical read is an object whose only key is `text` (`engine.rs`); a map value with a `text` key
/// next to others is data and is not merged.
fn merge_runs(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(merge_runs).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, item) in map {
                let merged = match (key.as_str(), item) {
                    ("text", Value::Array(chunks)) if map.len() == 1 => {
                        let mut runs: Vec<Value> = Vec::new();
                        for chunk in chunks {
                            let is_run = chunk.as_object().is_some_and(|c| c.len() == 2);
                            let joined = match (runs.last_mut(), chunk.get("insert"), chunk.get("attrs")) {
                                (_, _, _) if !is_run => false,
                                (Some(Value::Object(last)), Some(Value::String(more)), Some(attrs)) if last.get("attrs") == Some(attrs) => {
                                    match last.get_mut("insert") {
                                        Some(Value::String(text)) => {
                                            text.push_str(more);
                                            true
                                        }
                                        _ => false,
                                    }
                                }
                                _ => false,
                            };
                            if !joined {
                                runs.push(merge_runs(chunk));
                            }
                        }
                        Value::Array(runs)
                    }
                    _ => merge_runs(item),
                };
                out.insert(key.clone(), merged);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn guarded<T>(call: impl FnOnce() -> Result<T, EngineError>) -> Result<T, EngineError> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or(Err(EngineError::InvalidUpdate))
}

fn yrs_reader(state: &[u8]) -> Result<yrs::Doc, EngineError> {
    use yrs::Transact;
    use yrs::updates::decoder::Decode;
    guarded(|| {
        let options = yrs::Options {
            client_id: yrs::ClientID::new(READER_CLIENT_ID),
            offset_kind: yrs::OffsetKind::Utf16,
            skip_gc: false,
            ..yrs::Options::default()
        };
        let doc = yrs::Doc::with_options(options);
        let update = yrs::Update::decode_v1(state).map_err(|_| EngineError::InvalidUpdate)?;
        doc.transact_mut().apply_update(update).map_err(|_| EngineError::InvalidUpdate)?;
        Ok(doc)
    })
}

fn octo_reader(state: &[u8]) -> Result<y_octo::Doc, EngineError> {
    guarded(|| {
        let limits = y_octo::ReadLimits { max_input_bytes: MAX_STATE_BYTES, ..y_octo::ReadLimits::default() };
        let doc = y_octo::DocOptions::from_identity(READER_CLIENT_ID, "reader".to_string()).auto_gc(true).build();
        doc.apply_update_from_binary_v1_with_origin_and_limits(state, None::<y_octo::Origin>, &limits)
            .map_err(|_| EngineError::InvalidUpdate)?;
        Ok(doc)
    })
}

fn yrs_root_names(doc: &yrs::Doc) -> Result<BTreeSet<String>, EngineError> {
    use yrs::{ReadTxn, Transact};
    guarded(|| Ok(doc.transact().root_refs().map(|(name, _)| name.to_string()).collect()))
}

fn yrs_array(doc: &yrs::Doc, root: &str) -> Result<String, EngineError> {
    use yrs::Transact;
    use yrs::types::ToJson;
    guarded(|| {
        let any = doc.get_or_insert_array(root).to_json(&doc.transact());
        Ok(canonical(&serde_json::to_value(&any).unwrap_or(Value::String("unserializable".to_string()))))
    })
}

fn octo_array(doc: &y_octo::Doc, root: &str) -> Result<String, EngineError> {
    guarded(|| {
        let array = doc.get_or_create_array(root).map_err(|_| EngineError::WrongType)?;
        Ok(canonical(&serde_json::to_value(&array).unwrap_or(Value::String("unserializable".to_string()))))
    })
}

fn state_vector(bytes: &[u8]) -> Result<yrs::StateVector, EngineError> {
    use yrs::updates::decoder::Decode;
    guarded(|| yrs::StateVector::decode_v1(bytes).map_err(|_| EngineError::InvalidUpdate))
}

/// Compares the two engines: the state vectors, the sets of root names, and the read of each root of a known kind.
fn compare(kind: Kind, yrs_doc: &Yrs, octo_doc: &OctoLimited) -> Result<Content, EngineError> {
    if state_vector(&yrs_doc.state_vector()?)? != state_vector(&octo_doc.state_vector()?)? {
        return Ok(Content::Differ("state vector"));
    }
    let yrs_read = yrs_reader(&yrs_doc.encode_state()?)?;
    let octo_read = octo_reader(&octo_doc.encode_state()?)?;
    let names = yrs_root_names(&yrs_read)?;
    let octo_names: BTreeSet<String> = guarded(|| Ok(octo_read.keys().into_iter().collect()))?;
    if names != octo_names {
        return Ok(Content::Differ("root names"));
    }
    if names.is_empty() {
        return Ok(Content::NotCompared("no root"));
    }
    let mut unknown = false;
    let mut private_numbers = false;
    let mut run_split = false;
    let mut compared = 0;
    for root in &names {
        let (yrs_text, octo_text) = match read_kind(kind, root) {
            None => {
                unknown = true;
                continue;
            }
            Some(ReadKind::Root(RootKind::Map)) if octo_read.root_has_sequence_content(root) => {
                return Ok(Content::NotCompared("map root holds a sequence"));
            }
            Some(ReadKind::Root(root_kind)) => (yrs_doc.read_root(root, root_kind)?, octo_doc.read_root(root, root_kind)?),
            Some(ReadKind::Array) => (yrs_array(&yrs_read, root)?, octo_array(&octo_read, root)?),
        };
        if yrs_text != octo_text {
            let octo_numbers = normalize_private_numbers(&octo_text);
            private_numbers |= octo_numbers != octo_text;
            if yrs_text != octo_numbers {
                if !same_after_merge(&yrs_text, &octo_numbers) {
                    let root = if kind == Kind::Boards { "a card root".to_string() } else { root.clone() };
                    return Ok(Content::DifferAt { root, at: describe_difference(&yrs_text, &octo_numbers) });
                }
                run_split = true;
            }
        }
        compared += 1;
    }
    if private_numbers || run_split {
        return Ok(Content::Known { private_numbers, run_split, unknown_root: unknown, roots: compared });
    }
    if unknown {
        return Ok(Content::NotCompared("unknown root"));
    }
    Ok(Content::Equal { roots: compared })
}

/// True when the two canonical reads are equal once adjacent text runs with the same formats are merged.
fn same_after_merge(yrs_text: &str, octo_text: &str) -> bool {
    match (serde_json::from_str::<Value>(yrs_text), serde_json::from_str::<Value>(octo_text)) {
        (Ok(a), Ok(b)) => merge_runs(&a) == merge_runs(&b),
        _ => false,
    }
}

/// The canonical text of the private number map of serde_json's `arbitrary_precision`, as y-octo reads a float in a
/// format or an embed (S7 K7): `{"$serde_json::private::Number":"<number>"}`.
const PRIVATE_NUMBER_OPEN: &str = "{\"$serde_json::private::Number\":\"";
const PRIVATE_NUMBER_CLOSE: &str = "\"}";

/// `text` with each private number map written as the number (in the form of [`canonical`]), so that a difference
/// that is only K7 can be told from another one.
fn normalize_private_numbers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(PRIVATE_NUMBER_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + PRIVATE_NUMBER_OPEN.len()..];
        let number = after.find(PRIVATE_NUMBER_CLOSE).and_then(|end| {
            let parsed = after[..end].parse::<f64>().ok().and_then(serde_json::Number::from_f64)?;
            Some((canonical(&Value::Number(parsed)), end))
        });
        match number {
            Some((written, end)) => {
                out.push_str(&written);
                rest = &after[end + PRIVATE_NUMBER_CLOSE.len()..];
            }
            None => {
                out.push_str(PRIVATE_NUMBER_OPEN);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The fingerprint check (`text/server/register.go` `driveItemFingerprint`, `calc/server/realtime_authorize.go`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fingerprint {
    Match,
    Mismatch,
    ItemGone,
    NotCompared,
}

impl Fingerprint {
    fn name(self) -> &'static str {
        match self {
            Fingerprint::Match => "match",
            Fingerprint::Mismatch => "mismatch",
            Fingerprint::ItemGone => "item gone",
            Fingerprint::NotCompared => "not compared",
        }
    }
}

fn fingerprint(kind: Kind, row: &Row) -> Fingerprint {
    let expected = match (kind, &row.file) {
        (Kind::Text | Kind::Calc, _) if !row.drive_items => return Fingerprint::NotCompared,
        (Kind::Text | Kind::Calc, None) => return Fingerprint::ItemGone,
        (Kind::Text, Some(file)) => format!("seed2:{file}"),
        (Kind::Calc, Some(file)) => file.clone(),
        (Kind::Boards | Kind::Other, _) => return Fingerprint::NotCompared,
    };
    if expected == row.fingerprint { Fingerprint::Match } else { Fingerprint::Mismatch }
}

/// The result of one row: only ordinals, kinds, sizes, the epoch, booleans and our codes.
struct RowResult {
    ordinal: usize,
    kind: Kind,
    state_bytes: Result<usize, &'static str>,
    epoch: String,
    yrs: Load,
    octo: Load,
    octo_retry: Option<OctoRetry>,
    content: Content,
    fingerprint: Fingerprint,
}

fn check_row(ordinal: usize, row: &Row) -> RowResult {
    let kind = Kind::of(&row.room_kind);
    let fingerprint = fingerprint(kind, row);
    let no_load = || Load { load: Err("not run"), pending: None };
    let Ok(state) = base64::engine::general_purpose::STANDARD.decode(row.state.as_bytes()) else {
        return RowResult {
            ordinal,
            kind,
            state_bytes: Err("invalid_base64"),
            epoch: row.epoch.clone(),
            yrs: no_load(),
            octo: no_load(),
            octo_retry: None,
            content: Content::NotCompared("no state"),
            fingerprint,
        };
    };
    let (yrs, yrs_doc) = load::<Yrs>(&state);
    let (mut octo, octo_doc) = load::<OctoLimited>(&state);
    if octo.load == Err(EngineError::InvalidUpdate.code()) {
        octo.load = Err(octo_decode_code(&state));
    }
    let content = match (&yrs_doc, &octo_doc) {
        (Some(y), Some(o)) => compare(kind, y, o).unwrap_or_else(|error| Content::NotCompared(error.code())),
        _ => Content::NotCompared("a load failed"),
    };
    let octo_retry = octo_doc.is_none().then(|| OctoRetry {
        plain: OctoPlain::load(Some(&state), &[]).map(|_| ()).map_err(EngineError::code),
        from_yrs: yrs_doc
            .as_ref()
            .map(|y| y.encode_state().and_then(|encoded| OctoLimited::load(Some(&encoded), &[])).map(|_| ()).map_err(EngineError::code)),
    });
    RowResult { ordinal, kind, state_bytes: Ok(state.len()), epoch: row.epoch.clone(), yrs, octo, octo_retry, content, fingerprint }
}

/// When y-octo refuses a state: whether the plain apply (no explicit limits) takes it, and whether y-octo takes the
/// state that yrs encodes again after its load. Both are our codes only.
struct OctoRetry {
    plain: Result<(), &'static str>,
    from_yrs: Option<Result<(), &'static str>>,
}

/// The y-octo code of a refused state, from the variant of y-octo's decode error only (never its text).
const OCTO_VARINT_TOO_LARGE: &str = "invalid_update/varint_too_large";

/// Our code for why y-octo refuses `state`: `Update::decode_v1` again, and the variant of its error.
/// `UpdateInvalid(Failure(TooLarge))` is the decoder's `VarintOverflow` (y-octo `doc/codec/decoder/v1.rs`
/// `map_core_error`, `on_decode_error`).
fn octo_decode_code(state: &[u8]) -> &'static str {
    use nom::error::ErrorKind;
    use y_octo::JwstCodecError as E;
    match catch_unwind(AssertUnwindSafe(|| y_octo::Update::decode_v1(state).map(|_| ()))) {
        Err(_) => "invalid_update/decode_panic",
        Ok(Ok(())) => "invalid_update/after_decode",
        Ok(Err(E::UpdateInvalid(nom::Err::Failure(e)))) if e.code == ErrorKind::TooLarge => OCTO_VARINT_TOO_LARGE,
        Ok(Err(E::UpdateInvalid(nom::Err::Incomplete(_)))) => "invalid_update/unexpected_end",
        Ok(Err(E::UpdateNotFullyConsumed(_))) => "invalid_update/trailing_bytes",
        Ok(Err(E::IncompleteDocument(_))) => "invalid_update/incomplete_document",
        Ok(Err(E::StructClockInvalid { .. } | E::StructSequenceInvalid { .. })) => "invalid_update/struct_clock",
        Ok(Err(_)) => "invalid_update/decode_other",
    }
}

fn ok_or_code(result: Result<(), &'static str>) -> &'static str {
    match result {
        Ok(()) => "ok",
        Err(code) => code,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The report

fn load_text(load: &Load) -> String {
    match load.load {
        Ok(()) => "ok".to_string(),
        Err(code) => code.to_string(),
    }
}

fn pending_text(load: &Load) -> String {
    match load.pending {
        None => "-".to_string(),
        Some(Ok(false)) => "no".to_string(),
        Some(Ok(true)) => "pending, dependency not seen".to_string(),
        Some(Err(code)) => code.to_string(),
    }
}

fn table(out: &mut String, head: &[&str], rows: &[Vec<String>]) {
    let _ = writeln!(out, "| {} |", head.join(" | "));
    let _ = writeln!(out, "|{}", " --- |".repeat(head.len()));
    for row in rows {
        let _ = writeln!(out, "| {} |", row.join(" | "));
    }
    out.push('\n');
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// The ordinals of the rows that `f` holds, as "row 3" or "rows 4, 5".
fn ordinals(rows: &[RowResult], f: impl Fn(&RowResult) -> bool) -> Option<String> {
    let found: Vec<String> = rows.iter().filter(|r| f(r)).map(|r| r.ordinal.to_string()).collect();
    let noun = if found.len() == 1 { "row" } else { "rows" };
    (!found.is_empty()).then(|| format!("{noun} {}", found.join(", ")))
}

/// The causes of the failures and known differences that the rows hold: fixed text from our codes, no content.
fn causes(rows: &[RowResult]) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(which) = ordinals(rows, |r| r.octo.load == Err(OCTO_VARINT_TOO_LARGE)) {
        out.push(format!(
            "`{OCTO_VARINT_TOO_LARGE}` ({which}): y-octo 0.5.0 reads an `Any` integer (lib0 tag 125, a varInt) as i32 \
             (y-octo `doc/codec/any.rs:179`, y-octo-core `varint.rs:73`) and stops the decode with `VarintOverflow`. \
             The tinycld Go server writes a millisecond time (`UnixMilli()`, `text/server/authorship_stamper.go` \
             `nowMS`) as a varInt of about 41 bits; Yjs `readVarInt` (53 bits) and yrs (i64) read it. y-octo reads the \
             state that yrs encodes again, because yrs writes such an integer as a float (tag 124 or 123). The S7 row \
             \"an `Any` integer of 2^40\" shows the same on hand-made bytes."
        ));
    }
    if let Some(which) = ordinals(rows, |r| matches!(r.octo.load, Err(code) if code != OCTO_VARINT_TOO_LARGE)) {
        out.push(format!("other y-octo load failures ({which}): the code is the variant of y-octo's decode error; no cause found."));
    }
    if let Some(which) = ordinals(rows, |r| matches!(r.content, Content::Known { run_split: true, .. })) {
        out.push(format!(
            "adjacent text runs with the same formats split differently ({which}): yrs `Text::diff` gives such runs as \
             separate chunks; y-octo `to_delta` (and Yjs `toDelta`) gives one chunk. The text and the formats are the same."
        ));
    }
    if let Some(which) = ordinals(rows, |r| matches!(r.content, Content::Known { private_numbers: true, .. })) {
        out.push(format!(
            "floats as the `arbitrary_precision` map ({which}): y-octo's `Any` deserialize keeps serde_json's private \
             number map of `arbitrary_precision` (S7 K7)."
        ));
    }
    out
}

/// An S5 case: its name, and whether a row holds it.
type Case<'a> = (&'a str, &'a dyn Fn(&RowResult) -> bool);

fn is_pending(load: &Load) -> bool {
    matches!(load.pending, Some(Ok(true)))
}

fn report(copy: &CopyReport, rows: Option<&[RowResult]>, scratch_deleted: bool) -> String {
    let mut out = String::new();
    out.push_str(
        "# S5: the tinycld checkpoints in yrs 0.28.2 (local changes 1-4) and y-octo 0.5.0 (spike copy with patches (a) \
         and (b), spike/vendor/README.md)\n\n",
    );
    let _ = writeln!(out, "Commit: {}.\n", crate::report::commit());
    out.push_str(
        "Written by `yjs-2d3 s5` from a plain copy of the local tinycld development database (`realtime_doc_checkpoints`). \
         Only ordinals, kinds, sizes, epochs, booleans, counts, our own codes and the fixed root names of Text and \
         Calc (code constants of tinycld): no row id, room id, Boards root name, file name, fingerprint, base64 or \
         engine error text. Each row loads in `ferrobase_yjs::YDoc` (yrs) and in y-octo \
         (`apply_update_from_binary_v1_with_origin_and_limits`, `max_input_bytes` = `MAX_STATE_BYTES`) through the \
         `Engine` trait.\n\n",
    );
    out.push_str("## The copy\n\n");
    let _ = writeln!(
        out,
        "- Files present: data.db {}, data.db-wal {}, data.db-shm {}.",
        yes(copy.present[0]),
        yes(copy.present[1]),
        yes(copy.present[2])
    );
    let _ = writeln!(out, "- `lsof` on the files just before the copy: {} open handles.", copy.holders);
    let _ = writeln!(
        out,
        "- Source sizes, mtimes and inodes unchanged during the copy: {}. Copy sizes equal to the source: {}.",
        yes(copy.unchanged),
        yes(copy.sizes_equal)
    );
    out.push_str("- The source was not opened with SQLite; only the copy was queried, and its connection closed before the engine work.\n");
    let _ = writeln!(out, "- Scratch directory (mode 0700, outside every git work tree) deleted at the end: {}.\n", yes(scratch_deleted));

    let Some(rows) = rows else {
        out.push_str("## Result\n\n**no data**: the copy has no table `realtime_doc_checkpoints`. This is not a pass.\n");
        return out;
    };
    if rows.is_empty() {
        out.push_str("## Result\n\n**no data**: the table `realtime_doc_checkpoints` has no row. This is not a pass.\n");
        return out;
    }

    out.push_str("## Counts by kind\n\n");
    let kinds: BTreeSet<Kind> = rows.iter().map(|r| r.kind).collect();
    let mut count_rows = Vec::new();
    for kind in kinds.iter().copied().map(Some).chain([None]) {
        let of: Vec<&RowResult> = rows.iter().filter(|r| kind.is_none_or(|k| r.kind == k)).collect();
        let count = |f: &dyn Fn(&RowResult) -> bool| of.iter().filter(|r| f(r)).count().to_string();
        count_rows.push(vec![
            kind.map_or("all", Kind::name).to_string(),
            of.len().to_string(),
            count(&|r| r.yrs.load.is_ok()),
            count(&|r| r.octo.load.is_ok()),
            count(&|r| is_pending(&r.yrs)),
            count(&|r| is_pending(&r.octo)),
            count(&|r| matches!(r.content, Content::Equal { .. })),
            count(&|r| matches!(r.content, Content::Known { unknown_root: false, .. })),
            count(&|r| r.content.differs()),
            count(&|r| matches!(r.content, Content::NotCompared(_) | Content::Known { unknown_root: true, .. })),
            count(&|r| r.fingerprint == Fingerprint::Match),
            count(&|r| r.fingerprint == Fingerprint::Mismatch),
            count(&|r| r.fingerprint == Fingerprint::ItemGone),
            count(&|r| r.fingerprint == Fingerprint::NotCompared),
        ]);
    }
    table(
        &mut out,
        &[
            "kind",
            "rows",
            "yrs load ok",
            "y-octo load ok",
            "yrs pending",
            "y-octo pending",
            "engines equal",
            "engines equal but for known causes",
            "engines differ",
            "engines not compared (or a root not compared)",
            "fp match",
            "fp mismatch",
            "item gone",
            "fp not compared",
        ],
        &count_rows,
    );

    out.push_str("## Rows\n\n");
    let row_lines: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let roots = match r.content {
                Content::Equal { roots } | Content::Known { roots, .. } => roots.to_string(),
                _ => "-".to_string(),
            };
            vec![
                r.ordinal.to_string(),
                r.kind.name().to_string(),
                r.state_bytes.map_or_else(str::to_string, |n| n.to_string()),
                r.epoch.clone(),
                load_text(&r.yrs),
                pending_text(&r.yrs),
                load_text(&r.octo),
                pending_text(&r.octo),
                r.content.text(),
                roots,
                r.fingerprint.name().to_string(),
            ]
        })
        .collect();
    table(
        &mut out,
        &[
            "#",
            "kind",
            "state bytes",
            "epoch",
            "yrs load",
            "yrs pending",
            "y-octo load",
            "y-octo pending",
            "engines",
            "roots compared",
            "fingerprint",
        ],
        &row_lines,
    );

    let list = |out: &mut String, title: &str, lines: Vec<String>| {
        let _ = writeln!(out, "## {title}\n");
        if lines.is_empty() {
            out.push_str("None.\n\n");
        } else {
            for line in lines {
                let _ = writeln!(out, "- {line}");
            }
            out.push('\n');
        }
    };
    let mut failures = Vec::new();
    for r in rows {
        if let Err(code) = r.state_bytes {
            failures.push(format!("row {} ({}): state: {code}", r.ordinal, r.kind.name()));
        }
        for (name, l) in [("yrs", &r.yrs), ("y-octo", &r.octo)] {
            if let (Ok(_), Err(code)) = (r.state_bytes, l.load) {
                failures.push(format!("row {} ({}): {name} load: {code}", r.ordinal, r.kind.name()));
            }
            if let Some(Err(code)) = l.pending {
                failures.push(format!("row {} ({}): {name} pending check: {code}", r.ordinal, r.kind.name()));
            }
        }
        if let Some(retry) = &r.octo_retry {
            let from_yrs = retry.from_yrs.map_or("not run (yrs did not load)", ok_or_code);
            failures.push(format!(
                "row {} ({}): y-octo plain apply (no explicit limits): {}; y-octo load of the state that yrs encodes after its load: {from_yrs}",
                r.ordinal,
                r.kind.name(),
                ok_or_code(retry.plain)
            ));
        }
        if !matches!(r.content, Content::Equal { .. }) {
            failures.push(format!("row {} ({}): engines {}", r.ordinal, r.kind.name(), r.content.text()));
        }
    }
    list(&mut out, "Failures and rows not compared", failures);
    let mismatches = rows
        .iter()
        .filter(|r| matches!(r.fingerprint, Fingerprint::Mismatch | Fingerprint::ItemGone))
        .map(|r| format!("row {} ({}): {}", r.ordinal, r.kind.name(), r.fingerprint.name()))
        .collect();
    list(&mut out, "Fingerprint mismatches and gone items", mismatches);
    let pending = rows
        .iter()
        .filter(|r| is_pending(&r.yrs) || is_pending(&r.octo))
        .map(|r| format!("row {} ({}): yrs {}, y-octo {}", r.ordinal, r.kind.name(), pending_text(&r.yrs), pending_text(&r.octo)))
        .collect();
    list(&mut out, "Pending updates", pending);
    list(&mut out, "Causes", causes(rows));

    let held = |f: &dyn Fn(&RowResult) -> bool| rows.iter().any(f);
    let mut not_held = Vec::new();
    for kind in [Kind::Text, Kind::Calc, Kind::Boards] {
        if !held(&|r| r.kind == kind) {
            not_held.push(format!("a row of kind {}", kind.name()));
        }
    }
    let cases: [Case<'_>; 10] = [
        ("a load failure in yrs", &|r| r.state_bytes.is_ok() && r.yrs.load.is_err()),
        ("a load failure in y-octo", &|r| r.state_bytes.is_ok() && r.octo.load.is_err()),
        ("a state over `MAX_STATE_BYTES`", &|r| r.yrs.load == Err("document_too_large")),
        ("a pending update after a load", &|r| is_pending(&r.yrs) || is_pending(&r.octo)),
        ("a content difference between the engines with no known cause", &|r| r.content.differs()),
        ("a content difference that is a K7 float (y-octo with `arbitrary_precision`)", &|r| {
            matches!(r.content, Content::Known { private_numbers: true, .. })
        }),
        ("a content difference that is only how adjacent text runs with the same formats are split", &|r| {
            matches!(r.content, Content::Known { run_split: true, .. })
        }),
        ("a fingerprint mismatch", &|r| r.fingerprint == Fingerprint::Mismatch),
        ("an item gone (a checkpoint with no `drive_items` row)", &|r| r.fingerprint == Fingerprint::ItemGone),
        ("a state that is not valid base64", &|r| r.state_bytes.is_err()),
    ];
    for (name, case) in cases {
        if !held(case) {
            not_held.push(name.to_string());
        }
    }
    not_held.push("a pending update that applies when its dependency comes: the table has one row per room (unique index on `room_kind`, `room_id`), so no later row exists (K2 of S7 covers the apply)".to_string());
    not_held.push(
        "a Boards fingerprint: a hash of the card rows (`boards/server/realtime.go` `makeFingerprint`), which the spike does not compute"
            .to_string(),
    );
    list(&mut out, "S5 cases the local rows did not hold (owner question 1)", not_held);
    out
}

// ---------------------------------------------------------------------------------------------------------------
// The run

/// `yjs-2d3 s5 <pb_data> [--out <file>]`.
pub fn run(pb_data: &Path, out: &Path) -> ExitCode {
    std::panic::set_hook(Box::new(|_| eprintln!("panic")));
    match run_inner(pb_data) {
        Ok(text) => {
            println!("{text}");
            match std::fs::write(out, &text) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("s5: write of the result file failed: {:?}", error.kind());
                    ExitCode::FAILURE
                }
            }
        }
        Err(Stop::Blocked(why)) => {
            println!("BLOCKED: {why}. Nothing was written; the scratch copy is deleted.");
            ExitCode::from(3)
        }
        Err(Stop::Failed(code)) => {
            eprintln!("s5 failed: {code}. The scratch copy is deleted.");
            ExitCode::FAILURE
        }
    }
}

fn run_inner(pb_data: &Path) -> Result<String, Stop> {
    let scratch = Scratch::new()?;
    let scratch_path = scratch.0.clone();
    let copy = copy_database(pb_data, &scratch.0)?;
    let rows = read_rows(&scratch.0.join(DB_FILES[0]))?;
    // Every query is done and the connection closed: the copy can go before the engine work.
    drop(scratch);
    let scratch_deleted = std::fs::symlink_metadata(&scratch_path).is_err();
    let results: Option<Vec<RowResult>> = match &rows {
        Rows::NoTable => None,
        Rows::Rows(rows) => Some(rows.iter().enumerate().map(|(i, row)| check_row(i + 1, row)).collect()),
    };
    drop(rows);
    Ok(report(&copy, results.as_deref(), scratch_deleted))
}
