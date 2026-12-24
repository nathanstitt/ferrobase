//! `mail` of `ferrobase:server` (plan 1e-3, Task 8, a security task): `mail.send` in a job, the checks in the JS and again
//! in Rust, the refusals in a transaction, a hook and the load, a request that no `toJSON` of the app can rewrite, and a
//! pool with no mail service.
//!
//! Test rules: no sleep, no bound on elapsed time, no random input. The database has a held timer that only the test
//! moves. `HANG_GUARD` is a failure path only.
use crate::data_support;
use crate::support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::{Database, Durability, Options, PackageName, Schema};
use ferrobase_js::mail::{
    AppMail, AppMailContent, AppMailFuture, AppMailLimits, AppMailRefusal, AppMailRequest, AppMailSent, MailOrigin, MailRecipient,
};
use ferrobase_js::{Pool, PoolError, PoolSettings};
use serde_json::{Value, json};
use support::{HANG_GUARD, TestTimer, bundle};
use tokio::sync::watch;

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
struct RecordingMail {
    requests: Mutex<Vec<AppMailRequest>>,
    answers: Mutex<VecDeque<Result<AppMailSent, AppMailRefusal>>>,
    /// The number of sends that reached the service. A send reaches it when the call polls the work of `mail.send`, which
    /// can be after the call has had the answer of a later send, so a test waits on this count and never reads `requests`
    /// at the moment an answer comes.
    arrivals: watch::Sender<usize>,
    /// While false, a send does not end until the test opens the gate.
    gate: watch::Sender<bool>,
}

impl Default for RecordingMail {
    fn default() -> Self {
        Self { requests: Mutex::default(), answers: Mutex::default(), arrivals: watch::channel(0).0, gate: watch::channel(true).0 }
    }
}

impl AppMail for RecordingMail {
    fn send(&self, request: AppMailRequest) -> AppMailFuture {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).push(request);
        self.arrivals.send_modify(|count| *count += 1);
        let mut gate = self.gate.subscribe();
        if !*gate.borrow() {
            return Box::pin(async move {
                // The sender lives as long as the service, which outlives each call.
                let _ = gate.wait_for(|open| *open).await;
                Ok(AppMailSent { transport: "smtp", code: Some(250), recipients: 1 })
            });
        }
        let answer = self.answers.lock().unwrap_or_else(PoisonError::into_inner).pop_front().unwrap_or(Ok(AppMailSent {
            transport: "smtp",
            code: Some(250),
            recipients: 1,
        }));
        Box::pin(async move { answer })
    }

    fn limits(&self) -> AppMailLimits {
        AppMailLimits {
            max_recipients: 50,
            max_attachments: 10,
            max_attachment_bytes: 5_242_880,
            max_message_bytes: 15_728_640,
            sends_per_minute: 60,
        }
    }
}

impl RecordingMail {
    fn recorded(&self) -> Vec<AppMailRequest> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn hold(&self) {
        self.gate.send_replace(false);
    }

    fn release(&self) {
        self.gate.send_replace(true);
    }

    /// Waits until `count` sends have reached the service (an event, not a time).
    async fn arrived(&self, count: usize) {
        let mut arrivals = self.arrivals.subscribe();
        match tokio::time::timeout(HANG_GUARD, arrivals.wait_for(|arrived| *arrived >= count)).await {
            Ok(_) => {}
            Err(_) => panic!("{count} sends did not reach the service in {HANG_GUARD:?}"),
        }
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
    let dir = ferrobase_testlog::private_tempdir();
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
    // The origin is the package of the natives that sent the request (ruling C14).
    let expected = AppMailRequest {
        origin: MailOrigin::Package(PackageName::parse("notes").unwrap()),
        to: vec![recipient("ann@b.example")],
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Some(recipient("r@b.example")),
        from_name: None,
        content: AppMailContent::Given { subject: "Hi".to_string(), text: "Hello".to_string(), html: Some("<p>x</p>".to_string()) },
        attachments: Vec::new(),
    };
    assert_eq!(recorded[0], expected);
}

fn recipient(email: &str) -> MailRecipient {
    MailRecipient { email: email.to_string(), name: None }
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
    assert_eq!(recorded[0].to, vec![recipient("ann@b.example")]);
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
    // A load error is text, with no code: the refusal is the one that `unavailable` throws (the code `unavailable_here`).
    assert!(error.to_string().contains("at unavailable ("), "the load refusal is the unavailable_here error: {error}");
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
        assert_eq!(request.to, vec![recipient("ann@b.example")]);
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

/// R1: a value in `data` that is not JSON, a getter, a hole, a lone surrogate and an option that the API does not have are
/// `invalid_request`, and no app code runs while `data` is copied.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_and_options_that_are_refused() {
    let server = server(
        r"
        const attempt = async (extra) => {
            try { await mail.send({ to: 'a@b.example', template: 't', ...extra }); return 'sent' } catch (error) { return `${error.name}:${error.code}` }
        }
        const deep = (levels) => { let value = 1; for (let i = 0; i < levels; i++) value = { value }; return value }
        jobs.define('data', async () => {
            let ran = 0
            const cycle = {}
            cycle.self = cycle
            const out = [
                await attempt({ data: { f() {} } }),
                await attempt({ data: cycle }),
                await attempt({ data: deep(70) }),
                await attempt({ data: { get x() { ran += 1; return 1 } } }),
                await attempt({ data: { s: '\ud800' } }),
                await attempt({ data: { u: undefined } }),
                await attempt({ data: { d: new Date(0) } }),
                await attempt({ data: { n: NaN } }),
            ]
            Array.prototype[0] = 'polluted'
            try { out.push(await attempt({ data: { list: [, 1] } })) } finally { delete Array.prototype[0] }
            return [out, ran]
        })
        jobs.define('options', async () => [
            await attempt({ cc: 'x@y.example' }),
            await attempt({ bcc: 'x@y.example' }),
            await attempt({ from: 'x@y.example' }),
            await attempt({ headers: {} }),
        ])
        jobs.define('twin', async () => [await attempt({ data: deep(60) }), await attempt({ data: { list: [1, 'a', null, true] } })])
        ",
    );
    let refused = "FerrobaseError:invalid_request";
    assert_eq!(server.json("data", "{}").await, json!([vec![refused; 9], 0]));
    assert!(server.mail.recorded().is_empty(), "a refused send recorded nothing");
    assert_eq!(server.json("options", "{}").await, json!(vec![refused; 4]));
    assert!(server.mail.recorded().is_empty());
    assert_eq!(server.json("twin", "{}").await, json!(["sent", "sent"]));
    assert_eq!(server.mail.recorded().len(), 2);
}

/// R2: a call has as many sends in flight as it has fetches (8); the one past is `limit_exceeded`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sends_in_flight_are_capped_in_one_call() {
    let server = server(
        r"
        const options = { to: 'a@b.example', subject: 's', text: 't' }
        jobs.define('j', async () => {
            const held = []
            for (let i = 0; i < 8; i++) held.push(mail.send(options))
            let code
            try { await mail.send(options); code = 'sent' } catch (error) { code = `${error.code}` }
            // The call stays open until the held sends end: the end of a call drops the sends that did not start.
            await Promise.all(held)
            return code
        })
        jobs.define('twin', async () => { await mail.send(options); return 'sent' })
        ",
    );
    server.mail.hold();
    let released = async {
        server.mail.arrived(8).await;
        assert_eq!(server.mail.recorded().len(), 8, "the eight held sends reached the service");
        server.mail.release();
    };
    let (answer, ()) = tokio::join!(server.json("j", "{}"), released);
    assert_eq!(answer, json!("limit_exceeded"));
    assert_eq!(server.mail.recorded().len(), 8, "the ninth never reached the service");
    // The twin: with nothing held, the permits of the ended call are free and a send works.
    assert_eq!(server.json("twin", "{}").await, json!("sent"));
}
