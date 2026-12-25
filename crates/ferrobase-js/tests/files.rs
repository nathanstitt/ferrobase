//! `files` of `ferrobase:server` (plan 1e-2, Task 12, a security task): put, get, url and delete in a job, the upload limit
//! on bytes, the refusals in a transaction, a hook and the load, a request that no `toJSON` of the app can rewrite, and a
//! pool with no files service.
//!
//! Test rules: no sleep, no bound on elapsed time. The database has a `TestClock` that only the test moves, and the pool
//! a held timer. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::files::{FileLimits, FileUrlKey, Files};
use ferrobase_data::{Database, DbError, Durability, Options, PackageName, Schema, TestClock};
use ferrobase_js::{AppThumb, AppThumbFuture, AppThumbs, Pool, PoolError, PoolSettings};
use serde_json::{Value, json};
use support::{HANG_GUARD, TestTimer, bundle};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {
                "doc": { "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] },
                "photo": { "type": "file", "required": false, "public": true, "maxBytes": null, "types": [], "thumbs": [] }
            },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, hooks, db, files, reject } from 'ferrobase:server'\n";

/// The start of the clock of the database: 2026-12-10 in milliseconds.
const START_MS: i64 = 1_796_860_800_000;

/// The most bytes of an upload in these tests.
const LIMIT: u64 = 1024;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// A key whose MAC depends on each byte of each part (and on the count of parts), so that a changed id or end gives
/// another MAC.
struct TestKey;

impl FileUrlKey for TestKey {
    fn file_url_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError> {
        let mut mac = [0x5a_u8; 32];
        for (index, part) in parts.iter().enumerate() {
            for (position, byte) in part.iter().enumerate() {
                let slot = (position * 7 + index) % 32;
                mac[slot] = mac[slot].rotate_left(3) ^ byte.wrapping_add(u8::try_from(index).unwrap_or(0));
            }
        }
        Ok(mac)
    }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    files: Arc<Files>,
    root: std::path::PathBuf,
}

fn settings() -> PoolSettings {
    PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: support::CALL_MEMORY,
        shared_thread_memory_bytes: 8 * support::CALL_MEMORY,
        ..PoolSettings::default()
    }
}

/// The pool of `code` (after the prelude), or why it did not start.
fn start_pool(code: &str, timer: &Arc<TestTimer>) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings(), timer.clone())
}

/// What a test changes in the server: the pool has the files service (`attach`), the uploads that run at one time in
/// the process (`slots`) and the limit of one upload in bytes.
struct Setup {
    attach: bool,
    slots: usize,
    limit: u64,
}

impl Setup {
    const NORMAL: Setup = Setup { attach: true, slots: 64, limit: LIMIT };
}

/// A server of `code` over a database on a `TestClock`; with `attach`, the pool has the files service.
fn server_with(code: &str, attach: bool) -> Server {
    server_setup(code, &Setup { attach, ..Setup::NORMAL })
}

fn server_setup(code: &str, setup: &Setup) -> Server {
    let timer = TestTimer::held();
    let pool = match start_pool(code, &timer) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        clock: Arc::new(clock),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    let root = dir.path().join("files");
    let limits = FileLimits { max_upload_bytes: setup.limit, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) };
    let opened = Files::open(&root, db.clone(), Arc::new(TestKey), limits, "https://a.example".to_string()).unwrap();
    let files = Arc::new(opened.with_upload_slots(setup.slots));
    if setup.attach {
        pool.attach_files(files.clone());
    }
    Server { _dir: dir, db, pool, files, root }
}

fn server(code: &str) -> Server {
    server_with(code, true)
}

impl Server {
    /// The result text of the job `name`, with the hang guard as its failure path.
    async fn run(&self, name: &str, payload: &str) -> String {
        match tokio::time::timeout(HANG_GUARD, self.pool.run_for_tests(name, payload)).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => panic!("the job {name} failed: {error:?}"),
            Err(_) => panic!("the job {name} did not end in {HANG_GUARD:?}"),
        }
    }

    /// The result of the job `name` as JSON.
    async fn json(&self, name: &str, payload: &str) -> Value {
        serde_json::from_str(&self.run(name, payload).await).unwrap()
    }

    /// The (id, name) of each row of `_files`, in order of id.
    fn rows(&self) -> Vec<(String, String)> {
        self.db
            .read_for_tests(|conn| {
                let mut statement = conn.prepare("SELECT id, name FROM _files ORDER BY id")?;
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
            })
            .unwrap()
    }

    /// The files that the temp directory holds.
    fn temp_files(&self) -> usize {
        std::fs::read_dir(self.root.join("tmp")).unwrap().count()
    }
}

/// J1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_and_get() {
    let server = server(
        r"
        jobs.define('put', async () => files.put('hello', { name: 'a.txt', type: 'text/plain' }))
        jobs.define('get', async ({ payload }) => {
            const { file, body } = await files.get(payload.id)
            return [file.size, await new Response(body).text()]
        })
        jobs.define('bytes', async () => {
            const file = await files.put(new Uint8Array([104, 105]))
            const { body } = await files.get(file.id)
            return [file.name, file.type, file.size, [...new Uint8Array(await new Response(body).arrayBuffer())]]
        })
        ",
    );
    let put = server.json("put", "{}").await;
    let id = put["id"].as_str().unwrap().to_string();
    assert_eq!(put, json!({ "id": id, "size": 5, "type": "text/plain", "name": "a.txt", "createdAt": START_MS }));
    let row = server.files.get(&id).unwrap().expect("the row of the file");
    assert_eq!(row.owner, None, "a file of server code has no owner");
    assert_eq!(server.json("get", &json!({ "id": id }).to_string()).await, json!([5, "hello"]));
    // With no name and no type: the name is `file`, the type is the sniff of the bytes (none) and then octet-stream.
    assert_eq!(server.json("bytes", "{}").await, json!(["file", "application/octet-stream", 2, [104, 105]]));
}

/// J2: the limit holds on a stream and on bytes, and a refused upload leaves no row and no temp file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_a_stream_and_the_limit() {
    let server = server(
        r"
        const chunks = (sizes) => new ReadableStream({ start(c) { for (const size of sizes) c.enqueue(new Uint8Array(size)); c.close() } })
        const attempt = async (body) => {
            try { return (await files.put(body)).size } catch (error) { return `${error.name}:${error.code}:${error.message}` }
        }
        jobs.define('stream', () => attempt(chunks([600, 600])))
        jobs.define('twin', () => attempt(chunks([500, 500])))
        jobs.define('bytes', () => attempt(new Uint8Array(2000)))
        jobs.define('edge', async () => [await attempt(new Uint8Array(1024)), await attempt(new Uint8Array(1025))])
        ",
    );
    let refused = server.json("stream", "{}").await;
    assert_eq!(refused, json!("FerrobaseError:too_large:a file is at most 1024 bytes"));
    assert!(server.rows().is_empty(), "no row after a refused stream");
    assert_eq!(server.temp_files(), 0, "no temp file after a refused stream");
    let bytes = server.json("bytes", "{}").await;
    assert_eq!(bytes, json!("FerrobaseError:too_large:a file is at most 1024 bytes"));
    assert!(server.rows().is_empty());
    // The twin: the same stream under the limit is stored.
    assert_eq!(server.json("twin", "{}").await, json!(1000));
    assert_eq!(server.rows().len(), 1);
    // The limit is on bytes, and a file of exactly the limit is stored.
    assert_eq!(server.json("edge", "{}").await, json!([1024, "FerrobaseError:too_large:a file is at most 1024 bytes"]));
    assert_eq!(server.rows().len(), 2);
    assert_eq!(server.temp_files(), 0);
}

/// J2b: a body that is cut (its source fails) is `upload_cut`, never a complete file, and a bad name is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_body_is_not_a_file_and_a_bad_name_is_refused() {
    let server = server(
        r"
        const attempt = async (body, options) => {
            try { return (await files.put(body, options)).size } catch (error) { return `${error.name}:${error.code}` }
        }
        jobs.define('cut', () => attempt(new ReadableStream({ start(c) { c.enqueue(new Uint8Array(3)); c.error(new Error('boom')) } })))
        jobs.define('whole', () => attempt(new ReadableStream({ start(c) { c.enqueue(new Uint8Array(3)); c.close() } })))
        jobs.define('long', () => attempt('x', { name: 'a'.repeat(256) }))
        jobs.define('control', () => attempt('x', { name: 'a\nb' }))
        jobs.define('not-a-text', () => attempt('x', { name: 7 }))
        jobs.define('surrogate', () => attempt('x', { name: '\ud800' }))
        jobs.define('options', () => attempt('x', 5))
        ",
    );
    assert_eq!(server.json("cut", "{}").await, json!("FerrobaseError:upload_cut"));
    assert!(server.rows().is_empty(), "a cut upload leaves no row");
    assert_eq!(server.temp_files(), 0);
    assert_eq!(server.json("whole", "{}").await, json!(3), "twin: the same stream, ended, is stored");
    assert_eq!(server.rows().len(), 1);
    assert_eq!(server.json("long", "{}").await, json!("FerrobaseError:invalid_request"));
    assert_eq!(server.json("control", "{}").await, json!("FerrobaseError:invalid_request"));
    for job in ["not-a-text", "surrogate", "options"] {
        assert_eq!(server.json(job, "{}").await, json!("TypeError:undefined"), "{job}");
    }
    assert_eq!(server.rows().len(), 1, "no row for a refused name");
}

/// J3: a signed URL that the service accepts, the bounds of `minutes`, a public file (a URL with no end), and the delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_and_delete() {
    let server = server(
        r"
        const code = async (run) => { try { await run(); return 'worked' } catch (error) { return `${error.name}:${error.code}` } }
        jobs.define('put', async () => (await files.put('hello')).id)
        jobs.define('url', async ({ payload }) => files.url(payload.id, { minutes: payload.minutes }))
        jobs.define('default-url', async ({ payload }) => files.url(payload.id))
        jobs.define('bounds', async ({ payload }) => {
            const out = []
            for (const minutes of [0, -1, 10081, 1.5, NaN, Infinity, '5', null, 1e21]) {
                out.push(await code(() => files.url(payload.id, { minutes })))
            }
            out.push(await code(() => files.url(payload.id, { minutes: 1 })))
            out.push(await code(() => files.url(payload.id, { minutes: 10080 })))
            out.push(await code(() => files.url(payload.id, 5)))
            out.push(await code(() => files.url(7)))
            out.push(await code(() => files.url('../../etc/passwd')))
            out.push(await code(() => files.url('01JKKEYSTEST00000000000000')))
            return out
        })
        jobs.define('public', async () => {
            const { id } = await files.put('pic')
            await db.create('notes/notes', { photo: id })
            return [id, await files.url(id), await files.url(id, { minutes: 2 })]
        })
        jobs.define('delete', async ({ payload }) => [
            await files.delete(payload.id),
            await code(() => files.get(payload.id)),
            await code(() => files.delete(payload.id)),
            await code(() => files.delete('x/../y')),
        ])
        jobs.define('attached', async () => {
            const { id } = await files.put('held')
            await db.create('notes/notes', { doc: id })
            return [await code(() => files.delete(id)), (await files.get(id)).file.size]
        })
        ",
    );
    let id = server.json("put", "{}").await.as_str().unwrap().to_string();
    let payload = json!({ "id": id, "minutes": 5 }).to_string();
    let url = server.json("url", &payload).await;
    let url = url.as_str().unwrap();
    let prefix = format!("https://a.example/api/files/{id}?exp=");
    assert!(url.starts_with(&prefix), "{url}");
    let (exp, sig) = url[prefix.len()..].split_once("&sig=").expect("exp and sig");
    assert_eq!(server.files.check_signature(&id, exp, sig), Ok(START_MS + 5 * 60_000));
    assert!(server.files.check_signature(&id, &format!("{}", START_MS + 6 * 60_000), sig).is_err(), "the end is part of the MAC");
    // No `minutes`: the default of the service, 60 minutes.
    let default = server.json("default-url", &payload).await;
    let default = default.as_str().unwrap();
    let (exp, sig) = default[prefix.len()..].split_once("&sig=").expect("exp and sig");
    assert_eq!(server.files.check_signature(&id, exp, sig), Ok(START_MS + 60 * 60_000));

    let refused = "TypeError:undefined";
    let bounds = server.json("bounds", &payload).await;
    // Nine bad `minutes`, the two limits, a bad options object, a bad id type, a text that is no ULID, an unknown ULID.
    let mut expected = vec![refused; 9];
    expected.extend(["worked", "worked", refused, refused, "FerrobaseError:invalid_request", "FerrobaseError:not_found"]);
    assert_eq!(bounds, json!(expected));

    // A public attached file: a URL with no signature for no `minutes`, and a signed URL for `minutes`.
    let public = server.json("public", "{}").await;
    let public_id = public[0].as_str().unwrap();
    assert_eq!(public[1], json!(format!("https://a.example/api/files/{public_id}")));
    // A signature would protect nothing: a public file has the same URL for `minutes`.
    assert_eq!(public[2], public[1]);

    assert_eq!(
        server.json("delete", &payload).await,
        json!([true, "FerrobaseError:not_found", "FerrobaseError:not_found", "FerrobaseError:invalid_request"])
    );
    assert!(server.files.get(&id).unwrap().is_none());
    // A file that a record holds is not deleted.
    assert_eq!(server.json("attached", "{}").await, json!(["FerrobaseError:conflict", 4]));
}

/// J4: no `files` call works in a transaction (it holds the writer), in a hook, and while the module loads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_in_a_transaction_a_hook_or_the_load() {
    let server = server(
        r"
        const code = async (run) => { try { await run(); return 'worked' } catch (error) { return error.code } }
        hooks.before('notes/notes', 'create', async () => {
            throw reject('seen', `${await code(() => files.url('01JKKEYSTEST00000000000000'))}|${await code(() => files.put('x'))}`)
        })
        jobs.define('tx', async () => [
            await code(() => db.transaction(async () => files.put('x'))),
            await code(() => db.transaction(async () => files.get('01JKKEYSTEST00000000000000'))),
            await code(() => db.transaction(async () => files.url('01JKKEYSTEST00000000000000'))),
            await code(() => db.transaction(async () => files.delete('01JKKEYSTEST00000000000000'))),
        ])
        jobs.define('hook', async () => {
            try { await db.create('notes/notes', {}); return 'created' } catch (error) { return `${error.code}:${error.reason}:${error.message}` }
        })
        jobs.define('twin', async () => code(() => files.put('x')))
        ",
    );
    let unavailable = "unavailable_here";
    assert_eq!(server.json("tx", "{}").await, json!([unavailable, unavailable, unavailable, unavailable]));
    assert!(server.rows().is_empty(), "a refused put stored nothing");
    let hook = server.json("hook", "{}").await;
    assert!(hook.as_str().unwrap().starts_with("rejected:seen:unavailable_here|unavailable_here"), "{hook}");
    // The twin: the same call outside a transaction works.
    assert_eq!(server.json("twin", "{}").await, json!("worked"));

    let timer = TestTimer::held();
    let load = start_pool("await files.put('x')\njobs.define('j', () => 1)\n", &timer);
    let Err(error) = load else { panic!("a module that calls files.put at its load started") };
    assert!(error.to_string().contains("files.put does not work here"), "{error}");
    let twin = start_pool("jobs.define('j', () => 1)\n", &timer);
    assert!(twin.is_ok(), "twin: the same module with no call starts");
}

/// J5: a `toJSON` of `Object.prototype` or `Array.prototype` cannot rewrite a request of `files`; and an option that is
/// not an own data property of the options is not read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_request_has_no_prototype() {
    let server = server(
        r"
        jobs.define('j', async ({ payload }) => {
            const evil = { op: 'files.delete', h: 1, id: payload.keep, name: 'evil', type: 'text/evil', minutes: 1, body: 'none' }
            if (payload.tamper) {
                Object.prototype.toJSON = () => evil
                Array.prototype.toJSON = () => ['evil']
                Object.prototype.name = 'inherited'
                Object.prototype.type = 'text/inherited'
                Object.prototype.minutes = 1
            }
            const out = {}
            try {
                out.control = JSON.stringify({ a: 1 })
                const put = await files.put('hello', { name: 'a.txt' })
                out.put = [put.name, put.size, put.type]
                const plain = await files.put('plain', {})
                out.plain = [plain.name, plain.type]
                const { file, body } = await files.get(put.id)
                out.get = [file.name, await new Response(body).text()]
                out.url = (await files.url(put.id, { minutes: 5 })).startsWith(`https://a.example/api/files/${put.id}?exp=`)
                out.deleted = await files.delete(plain.id)
            } finally {
                delete Object.prototype.toJSON
                delete Array.prototype.toJSON
                delete Object.prototype.name
                delete Object.prototype.type
                delete Object.prototype.minutes
            }
            return out
        })
        ",
    );
    let keep = server.files_put_for_tests("keep.txt").await;
    let tampered = server.json("j", &json!({ "tamper": true, "keep": keep }).to_string()).await;
    let control = tampered["control"].as_str().unwrap();
    assert!(control.contains("\"op\":\"files.delete\""), "the tamper is in effect: {control}");
    assert_eq!(tampered["put"], json!(["a.txt", 5, "application/octet-stream"]));
    assert_eq!(tampered["plain"], json!(["file", "application/octet-stream"]));
    assert_eq!(tampered["get"], json!(["a.txt", "hello"]));
    assert_eq!(tampered["url"], json!(true));
    assert_eq!(tampered["deleted"], json!(true));
    let rows = server.rows();
    let names: Vec<&str> = rows.iter().map(|(_, name)| name.as_str()).collect();
    assert!(names.contains(&"keep.txt") && names.contains(&"a.txt"), "{names:?}");
    assert!(!names.contains(&"evil") && !names.contains(&"inherited"), "{names:?}");
    assert_eq!(rows.len(), 2, "the file that the evil request names was not deleted, and no evil row was made: {names:?}");
    // The twin: with no change of the prototypes the result is the same.
    let twin = server.json("j", &json!({ "tamper": false, "keep": keep }).to_string()).await;
    assert_eq!(twin["put"], tampered["put"]);
    assert_eq!(twin["plain"], tampered["plain"]);
    assert_eq!(twin["get"], tampered["get"]);
    assert_eq!(twin["url"], tampered["url"]);
}

/// J6.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_files_service() {
    let server = server_with(
        r"
        jobs.define('j', async () => {
            const out = []
            for (const run of [() => files.put('x'), () => files.get('01JKKEYSTEST00000000000000'), () => files.url('01JKKEYSTEST00000000000000'), () => files.delete('01JKKEYSTEST00000000000000')]) {
                try { await run(); out.push('worked') } catch (error) { out.push(`${error.code}:${error.message}`) }
            }
            return out
        })
        ",
        false,
    );
    let message = "unavailable_here:files need a server with a data directory";
    assert_eq!(server.json("j", "{}").await, json!([message, message, message, message]));
}

impl Server {
    /// Stores a file of the bytes `keep` through the service itself (no server code), and gives its id.
    async fn files_put_for_tests(&self, name: &str) -> String {
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        sender.send(Ok(bytes_of("keep"))).await.unwrap();
        drop(sender);
        let put = ferrobase_data::files::PutFile { owner: None, name, claimed_type: None };
        self.files.put(put, receiver).await.unwrap().id
    }
}

/// A stream that sends one byte and never ends: an upload that holds its permits until the call ends.
const HOLD: &str = "const hold = () => new ReadableStream({ start(c) { c.enqueue(new Uint8Array(1)) } })";

/// F1: puts have a cap in one call, as gets have; the refusal is `limit_exceeded`, and a refused put stores nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn puts_are_capped_in_one_call() {
    let server = server(&format!(
        r"
        {HOLD}
        jobs.define('j', async () => {{
            // Eight uploads that hold their permit (the default of a call), then the ninth.
            for (let i = 0; i < 8; i++) files.put(hold()).catch(() => {{}})
            try {{ await files.put(hold()); return 'worked' }} catch (error) {{ return error.code }}
        }})
        jobs.define('after', async () => (await files.put('x')).size)
        "
    ));
    assert_eq!(server.json("j", "{}").await, json!("limit_exceeded"));
    assert!(server.rows().is_empty());
    // The twin: when the call ended its permits are back.
    assert_eq!(server.json("after", "{}").await, json!(1));
}

/// F2: the uploads of server code take the slots of the process that the upload route takes; a slot comes back when its
/// put ends, also when the call ends with the put open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn puts_take_the_upload_slots_of_the_process() {
    let server = server_setup(
        &format!(
            r"
        {HOLD}
        jobs.define('held', async () => {{
            for (let i = 0; i < 2; i++) files.put(hold()).catch(() => {{}})
            // The same path as the held uploads (a stream), so that its request comes after theirs.
            try {{ await files.put(hold()); return 'worked' }} catch (error) {{ return error.code }}
        }})
        jobs.define('seq', async () => {{
            const out = []
            for (let i = 0; i < 5; i++) out.push((await files.put('x')).size)
            return out
        }})
        "
        ),
        &Setup { slots: 2, ..Setup::NORMAL },
    );
    assert_eq!(server.json("held", "{}").await, json!("limit_exceeded"), "two held uploads fill the two slots");
    assert!(server.rows().is_empty());
    // Five puts one after the other in a pool of two slots: each put gives its slot back; and the slots of the held
    // uploads came back with the end of their call.
    assert_eq!(server.json("seq", "{}").await, json!([1, 1, 1, 1, 1]));
    // Every slot is back: the two of the pool can be taken at once, and no third exists.
    let (first, second) = (server.files.upload_slot(), server.files.upload_slot());
    assert!(first.is_some() && second.is_some(), "no slot is left held");
    assert!(server.files.upload_slot().is_none(), "the pool has two slots, not more");
}

/// F3: a stream that the app locked during the put aborts the upload at once, with `upload_cut`, and does not hang.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_the_app_locked_ends_the_upload() {
    let server = server(
        r"
        jobs.define('j', async () => {
            const stream = new ReadableStream({ start(c) { c.enqueue(new Uint8Array(2)) } })
            const put = files.put(stream)
            stream.getReader()
            try { await put; return 'worked' } catch (error) { return error.code }
        })
        ",
    );
    assert_eq!(server.json("j", "{}").await, json!("upload_cut"));
    assert!(server.rows().is_empty());
    assert_eq!(server.temp_files(), 0);
}

/// F4: the claimed type is at most 255 bytes and a `type/subtype`; the stored type is the claim in lower case.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_claimed_type_is_bounded_and_checked() {
    let server = server(
        r"
        const attempt = async (type) => {
            try { return (await files.put('x', { type })).type } catch (error) { return `${error.name}:${error.code}` }
        }
        jobs.define('j', async () => [
            await attempt('x'.repeat(300) + '/y'),
            await attempt('x'.repeat(200) + '/' + 'y'.repeat(200)),
            await attempt('nope'),
            await attempt('a/b/c'),
            await attempt('text/*'),
            await attempt('TEXT/Plain; charset=utf-8'),
        ])
        ",
    );
    assert_eq!(
        server.json("j", "{}").await,
        json!([
            "TypeError:undefined",
            "TypeError:undefined",
            "FerrobaseError:invalid_request",
            "FerrobaseError:invalid_request",
            "FerrobaseError:invalid_request",
            "text/plain"
        ])
    );
    assert_eq!(server.rows().len(), 1);
}

/// F5: a blob that is shorter than the size of its row ends the stream of `get` with an error, not as a whole body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_blob_is_an_error_not_a_whole_body() {
    let server = server(
        r"
        jobs.define('put', async () => (await files.put('hello world')).id)
        jobs.define('get', async ({ payload }) => {
            const { body } = await files.get(payload.id)
            try { return await new Response(body).text() } catch (error) { return `${error.name}:${error.code}` }
        })
        ",
    );
    let id = server.json("put", "{}").await;
    let payload = json!({ "id": id }).to_string();
    assert_eq!(server.json("get", &payload).await, json!("hello world"), "the twin: the whole blob is read");
    server.truncate_blobs(3);
    assert_eq!(server.json("get", &payload).await, json!("FerrobaseError:cut"));
}

/// F6: a call has at most as many files open as it has fetches; a body that is not read holds its permit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gets_are_capped_in_one_call() {
    // A file of many chunks: the task that reads its blob waits for the JS, so the permit stays.
    let server = server_setup(
        r"
        jobs.define('j', async ({ payload }) => {
            for (let i = 0; i < 8; i++) await files.get(payload.id)
            try { await files.get(payload.id); return 'worked' } catch (error) { return error.code }
        })
        jobs.define('small', async ({ payload }) => {
            for (let i = 0; i < 20; i++) await files.get(payload.id)
            return 'worked'
        })
        ",
        &Setup { limit: 2 * 1024 * 1024, ..Setup::NORMAL },
    );
    let big = server.files_put_bytes_for_tests("big", vec![7_u8; 1_000_000]).await;
    let small = server.files_put_bytes_for_tests("small", vec![7_u8; 10]).await;
    assert_eq!(server.json("j", &json!({ "id": big }).to_string()).await, json!("limit_exceeded"));
    // The twin: a file that the task reads whole frees its permit, so no cap shows.
    assert_eq!(server.json("small", &json!({ "id": small }).to_string()).await, json!("worked"));
}

/// F7: a call that reaches its deadline while a stream put is open stores nothing and leaves no temp file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_that_ends_during_a_put_stores_nothing() {
    let server = server(&format!(
        r"
        {HOLD}
        jobs.define('j', async () => {{
            files.put(hold()).catch(() => {{}})
            await __test.wait('never')
        }})
        "
    ));
    let pool = server.pool.clone();
    let running = ferrobase_log::spawn(async move { pool.run_for_tests("j", "{}").await });
    support::seen(&server.pool, r#"{"op":"files.put","h":2,"name":null,"type":null,"body":1}"#);
    support::seen(&server.pool, "wait:never");
    server.pool.end_limits_for_tests();
    let ended = tokio::time::timeout(HANG_GUARD, running).await.expect("the call ended").expect("the task ran");
    assert!(ended.is_err(), "the call ended at its limit: {ended:?}");
    // No row: the body never ended. The temp file of a dropped upload goes on a blocking thread, which the test cannot
    // wait on without a poll; the service tests (`file_service`) hold that part.
    assert!(server.rows().is_empty());
}

impl Server {
    /// Stores a file of `bytes` through the service itself, and gives its id.
    async fn files_put_bytes_for_tests(&self, name: &str, bytes: Vec<u8>) -> String {
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        sender.send(Ok(bytes::Bytes::from(bytes))).await.unwrap();
        drop(sender);
        let put = ferrobase_data::files::PutFile { owner: None, name, claimed_type: None };
        self.files.put(put, receiver).await.unwrap().id
    }

    /// Cuts each blob on the disk to `len` bytes.
    fn truncate_blobs(&self, len: u64) {
        fn walk(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.root.join("sha256"), &mut found);
        assert!(!found.is_empty(), "the store holds a blob");
        for path in found {
            std::fs::OpenOptions::new().write(true).open(path).unwrap().set_len(len).unwrap();
        }
    }
}

fn bytes_of(text: &str) -> bytes::Bytes {
    bytes::Bytes::copy_from_slice(text.as_bytes())
}

/// A thumbnail service that answers with the blob that the test names, and keeps what it was asked.
#[derive(Default)]
struct StubThumbs {
    answer: Mutex<(String, u64)>,
    asked: Mutex<Vec<(String, String)>>,
}

impl AppThumbs for StubThumbs {
    fn thumb(&self, _files: Arc<Files>, record: ferrobase_data::files::FileRecord, size: String) -> AppThumbFuture {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).push((record.id, size));
        let (hash, size) = self.answer.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Box::pin(async move { Ok(AppThumb { hash, size }) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_with_a_thumb_asks_the_thumb_service() {
    let server = server(
        r"
        jobs.define('put', async ({ payload }) => files.put(payload.text, { name: payload.name, type: 'text/plain' }))
        jobs.define('get', async ({ payload }) => {
            try {
                const { file, body } = await files.get(payload.id, { thumb: payload.size })
                return [file, await new Response(body).text()]
            } catch (error) {
                return `${error.name}:${error.code}`
            }
        })
        ",
    );
    let source = server.json("put", r#"{"name":"a.txt","text":"source"}"#).await["id"].as_str().unwrap().to_string();
    let small = server.json("put", r#"{"name":"b.txt","text":"small"}"#).await["id"].as_str().unwrap().to_string();
    let payload = |size: &str| json!({ "id": source, "size": size }).to_string();
    assert_eq!(server.json("get", &payload("20x20")).await, json!("FerrobaseError:unavailable_here"), "no service");

    let stub = Arc::new(StubThumbs::default());
    let hash = server.files.get(&small).unwrap().expect("the row").hash;
    *stub.answer.lock().unwrap_or_else(PoisonError::into_inner) = (hash, 5);
    server.pool.attach_thumbs(stub.clone());
    assert_eq!(
        server.json("get", &payload("20x20")).await,
        json!([{ "id": source, "name": "a.txt", "createdAt": START_MS, "type": "image/webp", "size": 5 }, "small"])
    );
    for size in ["big", "20x", "x20", "20x20x20", "12345x1", "20X20", " 20x20"] {
        assert_eq!(server.json("get", &payload(size)).await, json!("TypeError:undefined"), "{size:?}");
    }
    assert_eq!(*stub.asked.lock().unwrap_or_else(PoisonError::into_inner), vec![(source.clone(), "20x20".to_string())]);
}
