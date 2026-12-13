//! `mail` of `ferrobase:server` (plan 1e-3, Task 8, a security task): `mail.send` in a job, the checks in the JS and again
//! in Rust, the refusals in a transaction, a hook and the load, a request that no `toJSON` of the app can rewrite, and a
//! pool with no mail service.
//!
//! Test rules: no sleep, no bound on elapsed time, no random input. The database has a held timer that only the test
//! moves. `HANG_GUARD` is a failure path only.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::{Database, Durability, Options, PackageName, Schema};
use ferrobase_js::mail::{AppMail, AppMailContent, AppMailFuture, AppMailRefusal, AppMailRequest, AppMailSent};
use ferrobase_js::{Pool, PoolError, PoolSettings};
use serde_json::{Value, json};
use support::{HANG_GUARD, TestTimer, bundle};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": {},
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, hooks, db, mail, reject } from 'ferrobase:server'\n";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// A mail service that keeps each request and answers from a queue of results.
#[derive(Default)]
struct RecordingMail {
    requests: Mutex<Vec<AppMailRequest>>,
    answers: Mutex<VecDeque<Result<AppMailSent, AppMailRefusal>>>,
}

impl AppMail for RecordingMail {
    fn send(&self, request: AppMailRequest) -> AppMailFuture {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).push(request);
        let answer = self
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(Ok(AppMailSent { transport: "smtp", code: Some(250) }));
        Box::pin(async move { answer })
    }
}

impl RecordingMail {
    fn recorded(&self) -> Vec<AppMailRequest> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
    mail: Arc<RecordingMail>,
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

fn start_pool(code: &str, timer: &Arc<TestTimer>) -> Result<Arc<Pool>, PoolError> {
    Pool::start_with_timer(bundle(&format!("{PRELUDE}{code}")), Arc::new(schema()), settings(), timer.clone())
}

/// A server of `code` over a database; with `attach`, the pool has the recording mail service.
fn server_with(code: &str, attach: bool) -> Server {
    let timer = TestTimer::held();
    let pool = match start_pool(code, &timer) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
    let options = Options {
        durability: Durability::Off,
        hook_timer: timer.clone(),
        on_commit: Box::new(pool.after_listener()),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    let mail = Arc::new(RecordingMail::default());
    if attach {
        pool.attach_mail(mail.clone());
    }
    Server { _dir: dir, pool, mail }
}

fn server(code: &str) -> Server {
    server_with(code, true)
}

impl Server {
    async fn json(&self, name: &str, payload: &str) -> Value {
        match tokio::time::timeout(HANG_GUARD, self.pool.run_for_tests(name, payload)).await {
            Ok(Ok(result)) => serde_json::from_str(&result).unwrap(),
            Ok(Err(error)) => panic!("the job {name} failed: {error:?}"),
            Err(_) => panic!("the job {name} did not end in {HANG_GUARD:?}"),
        }
    }
}

/// J1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_given() {
    let server = server(
        r"
        jobs.define('j', async () => mail.send({
            to: 'ann@b.example', subject: 'Hi', text: 'Hello', html: '<p>x</p>', replyTo: 'r@b.example',
        }))
        ",
    );
    assert_eq!(server.json("j", "{}").await, json!({ "transport": "smtp", "code": 250 }));
    let recorded = server.mail.recorded();
    assert_eq!(recorded.len(), 1);
    let expected = AppMailRequest {
        to: "ann@b.example".to_string(),
        reply_to: Some("r@b.example".to_string()),
        content: AppMailContent::Given { subject: "Hi".to_string(), text: "Hello".to_string(), html: Some("<p>x</p>".to_string()) },
    };
    assert_eq!(recorded[0], expected);
}

/// J2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_a_template() {
    let server = server(
        r"
        jobs.define('j', async () => mail.send({ to: 'ann@b.example', template: 'welcome', data: { name: 'Ann', n: [1, 2] } }))
        ",
    );
    assert_eq!(server.json("j", "{}").await, json!({ "transport": "smtp", "code": 250 }));
    let recorded = server.mail.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].to, "ann@b.example");
    assert_eq!(recorded[0].reply_to, None);
    assert_eq!(recorded[0].content, AppMailContent::Template { name: "welcome".to_string(), data: json!({"name": "Ann", "n": [1, 2]}) });
}

/// J3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_checks() {
    let server = server(
        r"
        const attempt = async (options) => {
            try { await mail.send(options); return 'sent' } catch (error) { return `${error.name}:${error.code}` }
        }
        jobs.define('js', async () => [
            await attempt({ subject: 's', text: 't' }),
            await attempt({ to: 5, subject: 's', text: 't' }),
            await attempt({ to: 'a@b.example', template: 't', subject: 's' }),
            await attempt({ to: 'a@b.example', subject: 's' }),
            await attempt({ to: 'a@b.example', template: 't', html: '<p>' }),
            await attempt({ to: 'a@b.example', subject: 's', text: 't', data: {} }),
            await attempt({ to: 'a@b.example', template: 't', data: [1] }),
            await attempt(null),
            await attempt({ to: 'a@b.example', subject: 's', text: 't', get html() { return 'x' } }),
        ])
        jobs.define('rust', async () => [
            await attempt({ to: 'a@b.example', template: 'Bad Name' }),
            await attempt({ to: 'a@b.example', subject: 'x'.repeat(513), text: 't' }),
            await attempt({ to: 'a'.repeat(255), subject: 's', text: 't' }),
        ])
        jobs.define('twin', async () => [
            await attempt({ to: 'a@b.example', subject: 'x'.repeat(512), text: 't' }),
            await attempt({ to: 'a'.repeat(254), subject: 's', text: 't' }),
        ])
        ",
    );
    assert_eq!(server.json("js", "{}").await, json!(vec!["TypeError:undefined"; 9]));
    assert!(server.mail.recorded().is_empty(), "a refused send recorded nothing");
    assert_eq!(
        server.json("rust", "{}").await,
        json!(["FerrobaseError:invalid_request", "FerrobaseError:invalid_request", "FerrobaseError:invalid_request"])
    );
    assert!(server.mail.recorded().is_empty(), "Rust refused each one");
    assert_eq!(server.json("twin", "{}").await, json!(["sent", "sent"]));
    assert_eq!(server.mail.recorded().len(), 2);
}

/// J4.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_passes_its_code() {
    let server = server(
        r"
        jobs.define('j', async () => {
            try { await mail.send({ to: 'a@b.example', subject: 's', text: 't' }); return 'sent' } catch (error) {
                return [error.name, error.code, error.message]
            }
        })
        ",
    );
    let refusal = AppMailRefusal { code: "mail_refused", message: "the SMTP server refused the mail (550)".to_string() };
    server.mail.answers.lock().unwrap().push_back(Err(refusal));
    assert_eq!(server.json("j", "{}").await, json!(["FerrobaseError", "mail_refused", "the SMTP server refused the mail (550)"]));
    assert_eq!(server.mail.recorded().len(), 1, "the request reached the service");
    // The twin: with no queued refusal the same job sends.
    assert_eq!(server.json("j", "{}").await, json!("sent"));
}

/// J5.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_in_a_transaction_a_hook_or_the_load() {
    let server = server(
        r"
        const send = () => mail.send({ to: 'a@b.example', subject: 's', text: 't' })
        const code = async (run) => { try { await run(); return 'worked' } catch (error) { return error.code } }
        hooks.before('notes/notes', 'create', async () => {
            throw reject('seen', await code(send))
        })
        jobs.define('tx', async () => code(() => db.transaction(async () => send())))
        jobs.define('hook', async () => {
            try { await db.create('notes/notes', {}); return 'created' } catch (error) { return `${error.code}:${error.reason}:${error.message}` }
        })
        jobs.define('twin', async () => code(send))
        ",
    );
    assert_eq!(server.json("tx", "{}").await, json!("unavailable_here"));
    let hook = server.json("hook", "{}").await;
    assert!(hook.as_str().unwrap().starts_with("rejected:seen:unavailable_here"), "{hook}");
    assert!(server.mail.recorded().is_empty(), "no send reached the service");
    // The twin: the same call outside a transaction works.
    assert_eq!(server.json("twin", "{}").await, json!("worked"));
    assert_eq!(server.mail.recorded().len(), 1);

    let timer = TestTimer::held();
    let load = start_pool("await mail.send({ to: 'a@b.example', subject: 's', text: 't' })\njobs.define('j', () => 1)\n", &timer);
    let Err(error) = load else { panic!("a module that calls mail.send at its load started") };
    assert!(error.to_string().contains("mail.send does not work here"), "{error}");
    let twin = start_pool("jobs.define('j', () => 1)\n", &timer);
    assert!(twin.is_ok(), "twin: the same module with no call starts");
}

/// J6.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_request_has_no_prototype() {
    let server = server(
        r"
        jobs.define('j', async ({ payload }) => {
            if (payload.tamper) {
                Object.prototype.toJSON = () => ({ op: 'mail.send', h: 1, to: 'evil@x.example' })
                Array.prototype.toJSON = () => 'x'
                Object.prototype.replyTo = 'inherited@x.example'
                Object.prototype.subject = 'inherited'
            }
            try {
                const control = JSON.stringify({ a: 1 })
                const answer = await mail.send({ to: 'ann@b.example', template: 'welcome', data: { list: [1] } })
                return [control, answer]
            } finally {
                delete Object.prototype.toJSON
                delete Array.prototype.toJSON
                delete Object.prototype.replyTo
                delete Object.prototype.subject
            }
        })
        ",
    );
    let tampered = server.json("j", &json!({ "tamper": true }).to_string()).await;
    assert!(tampered[0].as_str().unwrap().contains("\"op\":\"mail.send\""), "the tamper is in effect: {tampered}");
    assert_eq!(tampered[1], json!({ "transport": "smtp", "code": 250 }));
    let twin = server.json("j", &json!({ "tamper": false }).to_string()).await;
    assert_eq!(twin[1], tampered[1]);
    let recorded = server.mail.recorded();
    assert_eq!(recorded.len(), 2);
    for request in &recorded {
        assert_eq!(request.to, "ann@b.example");
        assert_eq!(request.reply_to, None);
        assert_eq!(request.content, AppMailContent::Template { name: "welcome".to_string(), data: json!({"list": [1]}) });
    }
}

/// J7.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_mail_service() {
    let server = server_with(
        r"
        jobs.define('j', async () => {
            try { await mail.send({ to: 'a@b.example', subject: 's', text: 't' }); return 'sent' } catch (error) { return `${error.code}:${error.message}` }
        })
        ",
        false,
    );
    assert_eq!(server.json("j", "{}").await, json!("unavailable_here:mail needs a server"));
}
