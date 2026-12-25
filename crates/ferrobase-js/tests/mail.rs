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
    AppMail, AppMailAttachment, AppMailContent, AppMailFuture, AppMailLimits, AppMailRefusal, AppMailRequest, AppMailSent,
    MailAutoSubmitted, MailHeader, MailOrigin, MailRecipient,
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
        let recipients = u32::try_from(request.recipients()).unwrap();
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).push(request);
        self.arrivals.send_modify(|count| *count += 1);
        let mut gate = self.gate.subscribe();
        if !*gate.borrow() {
            return Box::pin(async move {
                // The sender lives as long as the service, which outlives each call.
                let _ = gate.wait_for(|open| *open).await;
                Ok(AppMailSent { transport: "smtp", code: Some(250), recipients, refused: Vec::new() })
            });
        }
        let answer = self.answers.lock().unwrap_or_else(PoisonError::into_inner).pop_front().unwrap_or(Ok(AppMailSent {
            transport: "smtp",
            code: Some(250),
            recipients,
            refused: Vec::new(),
        }));
        Box::pin(async move { answer })
    }

    fn limits(&self) -> AppMailLimits {
        // Values that are not the defaults, so that `limits_gives_the_settings` sees that each one comes from here. The
        // service applies the limits, not the JS half or the Rust read, so no other test of this file depends on them.
        AppMailLimits {
            // mail.maxRecipients
            max_recipients: 7,
            // mail.maxAttachments
            max_attachments: 3,
            // mail.maxAttachmentBytes
            max_attachment_bytes: 1000,
            // mail.maxMessageBytes
            max_message_bytes: 2000,
            // mail.sendsPerMinute
            sends_per_minute: 9,
            // mail.packageSendsPerMinute
            package_sends_per_minute: 4,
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
    assert_eq!(server.json("j", "{}").await, json!({ "transport": "smtp", "code": 250, "recipients": 1, "refused": [] }));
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
        auto_submitted: MailAutoSubmitted::AutoGenerated,
        header: None,
    };
    assert_eq!(recorded[0], expected);
}

fn recipient(address: &str) -> MailRecipient {
    MailRecipient { address: address.to_string(), name: None }
}

/// J2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_a_template() {
    let server = server(
        r"
        jobs.define('j', async () => mail.send({ to: 'ann@b.example', template: 'welcome', data: { name: 'Ann', n: [1, 2] } }))
        ",
    );
    assert_eq!(server.json("j", "{}").await, json!({ "transport": "smtp", "code": 250, "recipients": 1, "refused": [] }));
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
        json!(["FerrobaseError:invalid_request", "FerrobaseError:invalid_request", "FerrobaseError:invalid_email"])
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
        const limits = () => mail.limits()
        const code = async (run) => { try { await run(); return 'worked' } catch (error) { return error.code } }
        hooks.before('notes/notes', 'create', async () => {
            throw reject('seen', `${await code(send)},${await code(limits)}`)
        })
        jobs.define('tx', async () => [
            await code(() => db.transaction(async () => send())),
            await code(() => db.transaction(async () => limits())),
        ])
        jobs.define('hook', async () => {
            try { await db.create('notes/notes', {}); return 'created' } catch (error) { return `${error.code}:${error.reason}:${error.message}` }
        })
        jobs.define('twin', async () => [await code(send), await code(limits)])
        ",
    );
    assert_eq!(server.json("tx", "{}").await, json!(["unavailable_here", "unavailable_here"]));
    let hook = server.json("hook", "{}").await;
    assert!(hook.as_str().unwrap().starts_with("rejected:seen:unavailable_here,unavailable_here"), "{hook}");
    assert!(server.mail.recorded().is_empty(), "no send reached the service");
    // The twin: the same calls outside a transaction work.
    assert_eq!(server.json("twin", "{}").await, json!(["worked", "worked"]));
    assert_eq!(server.mail.recorded().len(), 1);

    let timer = TestTimer::held();
    let load = start_pool("await mail.send({ to: 'a@b.example', subject: 's', text: 't' })\njobs.define('j', () => 1)\n", &timer);
    let Err(error) = load else { panic!("a module that calls mail.send at its load started") };
    assert!(error.to_string().contains("mail.send does not work here"), "{error}");
    // A load error is text, with no code: the refusal is the one that `unavailable` throws (the code `unavailable_here`).
    assert!(error.to_string().contains("at unavailable ("), "the load refusal is the unavailable_here error: {error}");
    let load = start_pool("await mail.limits()\njobs.define('j', () => 1)\n", &timer);
    let Err(error) = load else { panic!("a module that calls mail.limits at its load started") };
    assert!(error.to_string().contains("mail.limits does not work here"), "{error}");
    assert!(error.to_string().contains("at unavailable ("), "the load refusal is the unavailable_here error: {error}");
    let twin = start_pool("jobs.define('j', () => 1)\n", &timer);
    assert!(twin.is_ok(), "twin: the same module with no call starts");
}

/// Task 5 of g14: `mail.limits()` gives the five settings of the service; with no mail service it is `unavailable_here`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limits_gives_the_settings() {
    let code = r"
        jobs.define('j', async () => {
            try { return await mail.limits() } catch (error) { return `${error.name}:${error.code}` }
        })
        ";
    let server = server(code);
    assert_eq!(
        server.json("j", "{}").await,
        json!({ "maxRecipients": 7, "maxAttachments": 3, "maxAttachmentBytes": 1000, "maxMessageBytes": 2000, "sendsPerMinute": 9, "packageSendsPerMinute": 4 })
    );
    assert!(server.mail.recorded().is_empty(), "a read of the limits sends no mail");
    let twin = server_with(code, false);
    assert_eq!(twin.json("j", "{}").await, json!("FerrobaseError:unavailable_here"));
}

/// J6.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_request_has_no_prototype() {
    let server = server(
        r"
        jobs.define('j', async ({ payload }) => {
            if (payload.tamper) {
                const evil = JSON.stringify([{ address: 'evil@x.example', name: null }])
                Object.prototype.toJSON = () => ({ op: 'mail.send', h: 1, to: evil })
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
    assert_eq!(tampered[1], json!({ "transport": "smtp", "code": 250, "recipients": 1, "refused": [] }));
    let twin = server.json("j", &json!({ "tamper": false }).to_string()).await;
    assert_eq!(twin[1], tampered[1]);
    let recorded = server.mail.recorded();
    assert_eq!(recorded.len(), 2);
    for request in &recorded {
        assert_eq!((request.to.len(), request.to[0].address.as_str()), (1, "ann@b.example"));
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
    // `cc` and `bcc` are options now; `from` and `headers` stay refused (the app cannot set a header).
    assert_eq!(server.json("options", "{}").await, json!(["sent", "sent", refused, refused]));
    assert_eq!(server.mail.recorded().len(), 2);
    assert_eq!(server.json("twin", "{}").await, json!(["sent", "sent"]));
    assert_eq!(server.mail.recorded().len(), 4);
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

fn named(address: &str, name: &str) -> MailRecipient {
    MailRecipient { address: address.to_string(), name: Some(name.to_string()) }
}

/// G14: several recipients in `to`, a `cc` and a `bcc`, names, a `replyTo` with a name and a `fromName`. The origin is
/// the package of the natives that sent the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_many_and_names() {
    let server = server(
        r"
        jobs.define('j', async () => mail.send({
            to: ['a@b.example', { address: 'c@b.example', name: 'Cat' }],
            cc: 'd@b.example',
            bcc: [{ address: 'e@b.example' }],
            replyTo: { address: 'r@b.example', name: 'Rae' },
            fromName: 'Shop',
            subject: 's',
            text: 't',
        }))
        ",
    );
    assert_eq!(server.json("j", "{}").await, json!({ "transport": "smtp", "code": 250, "recipients": 4, "refused": [] }));
    let expected = AppMailRequest {
        origin: MailOrigin::Package(PackageName::parse("notes").unwrap()),
        to: vec![recipient("a@b.example"), named("c@b.example", "Cat")],
        cc: vec![recipient("d@b.example")],
        bcc: vec![recipient("e@b.example")],
        reply_to: Some(named("r@b.example", "Rae")),
        from_name: Some("Shop".to_string()),
        content: AppMailContent::Given { subject: "s".to_string(), text: "t".to_string(), html: None },
        attachments: Vec::new(),
        auto_submitted: MailAutoSubmitted::AutoGenerated,
        header: None,
    };
    assert_eq!(server.mail.recorded(), vec![expected]);
}

/// G14: attachments of bytes (a `Uint8Array`, an `ArrayBuffer`, an `Int16Array`), a view into a larger buffer (only its
/// bytes go), and the answer with the count of recipients.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_with_attachments() {
    let server = server(
        r"
        const base = { to: 'a@b.example', subject: 's', text: 't' }
        jobs.define('bytes', async () => mail.send({ ...base, attachments: [
            { name: 'a.bin', type: 'application/octet-stream', bytes: new Uint8Array([1, 2, 3]) },
            { name: 'b.bin', type: 'application/x-b', bytes: new Uint8Array([4, 5]).buffer },
            { name: 'c.bin', type: 'application/x-c', bytes: new Int16Array([1, 2]) },
        ] }))
        jobs.define('views', async () => {
            const buffer = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7]).buffer
            return mail.send({ ...base, attachments: [
                { name: 'v', type: 'text/plain', bytes: new Uint8Array(buffer, 2, 3) },
                { name: 'd', type: 'text/plain', bytes: new DataView(buffer, 5, 2) },
            ] })
        })
        jobs.define('answer', async () => mail.send({
            to: ['a@b.example', 'b@b.example'], bcc: 'c@b.example', subject: 's', text: 't',
            attachments: [{ name: 'x', type: 'text/plain', bytes: new Uint8Array([0x78]) }],
        }))
        ",
    );
    let parts = |request: &AppMailRequest| -> Vec<(String, String, Vec<u8>)> {
        let part = |attachment: &AppMailAttachment| (attachment.name.clone(), attachment.content_type.clone(), attachment.bytes.to_vec());
        request.attachments.iter().map(part).collect()
    };
    let part = |name: &str, content_type: &str, bytes: &[u8]| (name.to_string(), content_type.to_string(), bytes.to_vec());
    assert_eq!(server.json("bytes", "{}").await, json!({ "transport": "smtp", "code": 250, "recipients": 1, "refused": [] }));
    let int16: Vec<u8> = [1_i16, 2].iter().flat_map(|value| value.to_ne_bytes()).collect();
    assert_eq!(
        parts(&server.mail.recorded()[0]),
        vec![
            part("a.bin", "application/octet-stream", &[1, 2, 3]),
            part("b.bin", "application/x-b", &[4, 5]),
            part("c.bin", "application/x-c", &int16)
        ]
    );
    server.json("views", "{}").await;
    assert_eq!(parts(&server.mail.recorded()[1]), vec![part("v", "text/plain", &[2, 3, 4]), part("d", "text/plain", &[5, 6])]);
    assert_eq!(server.json("answer", "{}").await, json!({ "transport": "smtp", "code": 250, "recipients": 3, "refused": [] }));
    assert_eq!(server.mail.recorded().len(), 3);
}

/// G14: the new checks of the JS half. A wrong type (also an old key: `email`, `filename`, `contentType`, `content`, a
/// string attachment) is a `TypeError` that names the field; too many recipients is `too_many_recipients`, too many
/// attachments `limit_exceeded`, too many attachment bytes `attachment_too_large`, and a bad header text
/// `invalid_request` whose message holds no value, before any request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_new_checks() {
    let server = server(
        r"
        const attempt = async (options) => {
            try { await mail.send(options); return 'sent' } catch (error) { return `${error.name}:${error.code}` }
        }
        const message = async (options) => {
            try { await mail.send(options); return 'sent' } catch (error) { return error.message }
        }
        const marked = async (options) => {
            try { await mail.send(options); return 'sent' } catch (error) {
                return `${error.name}:${error.code}:${error.message.includes('zz-marker-zz')}`
            }
        }
        const base = { to: 'a@b.example', subject: 's', text: 't' }
        const many = (count) => Array.from({ length: count }, (_, i) => `r${i}@b.example`)
        const empty = (count) => Array.from({ length: count }, () => ({ name: 'f', type: 'text/plain', bytes: new Uint8Array(0) }))
        jobs.define('types', async () => [
            await attempt({ ...base, to: { email: 'a@b.example' } }),
            await attempt({ ...base, cc: { address: 5 } }),
            await attempt({ ...base, to: { address: 'a@b.example', extra: 1 } }),
            await attempt({ ...base, attachments: 'x' }),
            await attempt({ ...base, attachments: [{ name: 'f', bytes: new Uint8Array(1) }] }),
            await attempt({ ...base, attachments: [{ name: 'f', type: 'text/plain', bytes: 'x' }] }),
            await attempt({ ...base, attachments: [{ filename: 'f', contentType: 'text/plain', content: new Uint8Array(1) }] }),
            await attempt({ ...base, autoSubmitted: 5 }),
            await attempt({ ...base, header: 'x' }),
            await attempt({ ...base, header: { name: 'X-A' } }),
            await attempt({ ...base, header: { name: 'X-A', value: 'v', extra: 1 } }),
            await attempt({ ...base, to: ['a@b.example', 5] }),
        ])
        jobs.define('old', async () => [
            await message({ ...base, to: { email: 'a@b.example' } }),
            await message({ ...base, attachments: [{ filename: 'f', contentType: 'text/plain', content: new Uint8Array(1) }] }),
            await message({ ...base, attachments: [{ name: 'f', type: 'text/plain', bytes: 'x' }] }),
        ])
        jobs.define('limits', async () => {
            // 25 views of one buffer of 1 MiB are the ceiling (26214400 bytes) with 1 MiB of heap; one more byte is over.
            const shared = new Uint8Array(1024 * 1024)
            const views = Array.from({ length: 25 }, (_, i) => ({ name: `f${i}`, type: 'application/octet-stream', bytes: shared }))
            return [
                await attempt({ ...base, to: many(501) }),
                await attempt({ ...base, attachments: empty(51) }),
                await attempt({ ...base, attachments: [...views, { name: 'x', type: 'text/plain', bytes: new Uint8Array(1) }] }),
            ]
        })
        jobs.define('headers', async () => [
            await marked({ ...base, subject: 'a\u2028b' }),
            await marked({ ...base, to: { address: 'a@b.example', name: 'A\rB' } }),
            await marked({ ...base, autoSubmitted: 'yes' }),
            await marked({ ...base, header: { name: 'Loop', value: 'v' } }),
            await marked({ ...base, header: { name: 'X-Ferrobase-Thing', value: 'v' } }),
            await marked({ ...base, header: { name: 'X-a b', value: 'v' } }),
            await marked({ ...base, header: { name: 'X-A', value: 'zz-marker-zz\r' } }),
            await marked({ ...base, header: { name: 'X-A', value: 'zz-marker-zz'.repeat(22) } }),
        ])
        jobs.define('twin', async () => [
            await attempt({ ...base, to: many(500) }),
            await attempt({ ...base, attachments: empty(50) }),
            await attempt({ ...base, header: { name: `X-${'a'.repeat(62)}`, value: 'v' } }),
        ])
        ",
    );
    assert_eq!(server.json("types", "{}").await, json!(vec!["TypeError:undefined"; 12]));
    let old = server.json("old", "{}").await;
    let fields = ["to[0]", "attachments[0]", "attachments[0].bytes"];
    for (index, field) in fields.iter().enumerate() {
        assert!(old[index].as_str().unwrap().contains(field), "{field}: {old}");
    }
    assert_eq!(
        server.json("limits", "{}").await,
        json!(["FerrobaseError:too_many_recipients", "FerrobaseError:limit_exceeded", "FerrobaseError:attachment_too_large"])
    );
    assert_eq!(server.json("headers", "{}").await, json!(vec!["FerrobaseError:invalid_request:false"; 8]));
    assert!(server.mail.recorded().is_empty(), "a refused send recorded nothing");
    assert_eq!(server.json("twin", "{}").await, json!(["sent", "sent", "sent"]));
    assert_eq!(server.mail.recorded().len(), 3);
}

/// G14 (R6, R7): each `autoSubmitted` value and the app header reach the request; with none, the value is
/// `AutoGenerated` and there is no header.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_submitted_and_header_reach_the_request() {
    let server = server(
        r"
        const base = { to: 'a@b.example', subject: 's', text: 't' }
        jobs.define('auto', async () => {
            for (const autoSubmitted of ['auto-generated', 'auto-replied', 'auto-forwarded', 'no']) await mail.send({ ...base, autoSubmitted })
            await mail.send(base)
            return 'sent'
        })
        jobs.define('header', async () => mail.send({ ...base, header: { name: 'X-App-Loop', value: 'h.example' } }))
        ",
    );
    assert_eq!(server.json("auto", "{}").await, json!("sent"));
    let values: Vec<MailAutoSubmitted> = server.mail.recorded().iter().map(|request| request.auto_submitted).collect();
    use MailAutoSubmitted::{AutoForwarded, AutoGenerated, AutoReplied, No};
    assert_eq!(values, [AutoGenerated, AutoReplied, AutoForwarded, No, AutoGenerated]);
    assert!(server.mail.recorded().iter().all(|request| request.header.is_none()));
    server.json("header", "{}").await;
    let header = server.mail.recorded()[5].header.clone();
    assert_eq!(header, Some(MailHeader { name: "X-App-Loop".to_string(), value: "h.example".to_string() }));
}

/// Rulings R7 and C18: the JS half and the Rust read agree on the name and the value of the app header. Each text of a
/// table goes through `mail.send`; it is sent exactly when the Rust rule accepts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_header_rules_of_the_js_half_match_the_read() {
    use ferrobase_js::mail::{BUILT_HEADERS, header_name_is_valid, header_value_is_valid};
    let mut names: Vec<String> = (0_u8..=0x7f).map(|byte| format!("X-{}", char::from(byte))).collect();
    names.extend(["X-Ferrobase", "X-Ferrobase-", "X-é", "X-App-Loop"].map(str::to_owned));
    names.push(format!("X-{}", "a".repeat(62)));
    names.push(format!("X-{}", "a".repeat(63)));
    // Each built name in mixed case: the even characters in upper case, the odd ones in lower case.
    let mixed = |name: &str| -> String {
        name.chars().enumerate().map(|(i, c)| if i % 2 == 0 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect()
    };
    names.extend(BUILT_HEADERS.iter().map(|name| mixed(name)));
    let mut values: Vec<String> =
        (0_u32..=0x1f).chain([0x7f, 0x85, 0x2028, 0x200b, 0xfeff]).map(|code| format!("a{}b", char::from_u32(code).unwrap())).collect();
    values.extend(["v".repeat(256), "v".repeat(257), "é".repeat(128), format!("{}a", "é".repeat(128)), "é".to_owned(), String::new()]);
    let server = server(
        r"
        jobs.define('names', async ({ payload }) => {
            const out = []
            for (const name of payload) {
                try { await mail.send({ to: 'a@b.example', subject: 's', text: 't', header: { name, value: 'v' } }); out.push(true) }
                catch (error) { out.push(`${error.name}:${error.code}`) }
            }
            return out
        })
        jobs.define('values', async ({ payload }) => {
            const out = []
            for (const value of payload) {
                try { await mail.send({ to: 'a@b.example', subject: 's', text: 't', header: { name: 'X-A', value } }); out.push(true) }
                catch (error) { out.push(`${error.name}:${error.code}`) }
            }
            return out
        })
        ",
    );
    let expected = |valid: bool| if valid { json!(true) } else { json!("FerrobaseError:invalid_request") };
    let sent_names = server.json("names", &json!(names).to_string()).await;
    let want: Vec<Value> = names.iter().map(|name| expected(header_name_is_valid(name))).collect();
    assert_eq!(sent_names, json!(want), "{names:?}");
    let sent_values = server.json("values", &json!(values).to_string()).await;
    let want: Vec<Value> = values.iter().map(|value| expected(header_value_is_valid(value))).collect();
    assert_eq!(sent_values, json!(want), "{values:?}");
    // The twins: each table has texts of both kinds.
    assert!(names.iter().any(|name| header_name_is_valid(name)) && names.iter().any(|name| !header_name_is_valid(name)));
    assert!(values.iter().any(|value| header_value_is_valid(value)) && values.iter().any(|value| !header_value_is_valid(value)));
}

/// Final fixes F3 and M4: the JS half and the Rust read agree on the rules of a name, a filename and a content type.
/// Each text of a table goes through `mail.send` as a `fromName`, as the name of an attachment and as its type; it is
/// sent exactly when the Rust rule accepts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_name_rules_of_the_js_half_match_the_read() {
    use ferrobase_js::mail::{content_type_is_valid, filename_is_valid, name_is_valid};
    let mut texts: Vec<String> = [
        "Ann",
        "Ann Lee",
        " Ann",
        "Ann ",
        "Ann  Lee",
        "Ann\u{a0}Lee",
        "Ann \u{a0}Lee",
        "\u{3000}Ann",
        "Ann\u{2003}",
        "Ann\u{2028}Lee",
        "Ann\u{ad}Lee",
        "A\"B",
        "A<B",
        "A>B",
        "a/b",
        "a\\b",
        "a.txt",
        "a  b.txt",
        "résumé.pdf",
        "",
        " ",
        "text/plain",
        "application/vnd.ms-excel",
        "text/plain; charset=x",
        "text",
        "/x",
        "x/",
        "text/plain/x",
        "tëxt/plain",
        "a@b",
    ]
    .map(str::to_owned)
    .into();
    for (unit, count) in [("n", 127), ("n", 128), ("n", 129), ("é", 64), ("é", 65), ("f", 254), ("f", 255), ("f", 256)] {
        texts.push(unit.repeat(count));
    }
    texts.push(format!("a/{}", "b".repeat(125)));
    texts.push(format!("a/{}", "b".repeat(126)));
    let server = server(
        r"
        const attempt = async (options) => {
            try { await mail.send({ to: 'a@b.example', subject: 's', text: 't', ...options }); return true }
            catch (error) { return `${error.name}:${error.code}` }
        }
        jobs.define('j', async ({ payload }) => {
            const out = []
            for (const text of payload) {
                const bytes = new Uint8Array(1)
                out.push([
                    await attempt({ fromName: text }),
                    await attempt({ attachments: [{ name: text, type: 'text/plain', bytes }] }),
                    await attempt({ attachments: [{ name: 'a.txt', type: text, bytes }] }),
                ])
            }
            return out
        })
        ",
    );
    let expected = |valid: bool| if valid { json!(true) } else { json!("FerrobaseError:invalid_request") };
    let got = server.json("j", &json!(texts).to_string()).await;
    let want: Vec<Value> = texts
        .iter()
        .map(|text| json!([expected(name_is_valid(text)), expected(filename_is_valid(text)), expected(content_type_is_valid(text))]))
        .collect();
    let differ: Vec<(&String, &Value, &Value)> =
        texts.iter().zip(got.as_array().unwrap()).zip(&want).filter(|((_, got), want)| got != want).map(|((t, g), w)| (t, g, w)).collect();
    assert!(differ.is_empty(), "the JS half and the read differ (text, js, rust): {differ:?}");
    // The twins: each rule accepts some texts and refuses others.
    for rule in [name_is_valid, filename_is_valid, content_type_is_valid] {
        assert!(texts.iter().any(|text| rule(text)) && texts.iter().any(|text| !rule(text)));
    }
    assert!(!name_is_valid("Ann  Lee") && !filename_is_valid(" a.txt"), "the spacing rule of M4");
}

/// Final fix F3: the hard ceilings of the JS half are those of the Rust read.
#[test]
fn the_ceilings_of_the_js_half_are_those_of_the_read() {
    let source = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web/mail.js")).unwrap();
    let constant = |name: &str| -> u64 {
        let prefix = format!("const {name} = ");
        let line = source.lines().find_map(|line| line.strip_prefix(&prefix)).unwrap_or_else(|| panic!("{name} in mail.js"));
        line.trim().parse().unwrap()
    };
    use ferrobase_js::mail::{MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS, MAX_RECIPIENTS};
    assert_eq!(constant("MAX_MAIL_RECIPIENTS"), u64::try_from(MAX_RECIPIENTS).unwrap());
    assert_eq!(constant("MAX_MAIL_ATTACHMENTS"), u64::try_from(MAX_ATTACHMENTS).unwrap());
    assert_eq!(constant("MAX_MAIL_ATTACHMENT_BYTES"), MAX_ATTACHMENT_BYTES);
}

/// Finding 7e (R3): one attachment of 10 MiB, given as a view, fits a job call of the default memory (16 MiB): the JS
/// makes no second copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ten_mib_as_views_fit_a_default_call() {
    let server = server(
        r"
        jobs.define('j', async () => {
            const bytes = new Uint8Array(10485760)
            await mail.send({ to: 'a@b.example', subject: 's', text: 't', attachments: [{ name: 'r.pdf', type: 'application/pdf', bytes }] })
            return 'sent'
        })
        ",
    );
    assert_eq!(support::CALL_MEMORY, 16 * 1024 * 1024);
    assert_eq!(server.json("j", "{}").await, json!("sent"));
    let recorded = server.mail.recorded();
    assert_eq!((recorded.len(), recorded[0].attachments[0].bytes.len()), (1, 10_485_760));
}

/// G14: the JS half reads the `length` of a recipient list once, so a `Proxy` whose `length` trap answers 1 and then 600
/// cannot pass the cap with one answer and be read with the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_length_of_a_recipient_list_is_read_once() {
    let server = server(
        r"
        jobs.define('j', async () => {
            let reads = 0
            const to = new Proxy(['a@b.example'], {
                get(target, key, receiver) {
                    if (key === 'length') { reads += 1; return reads === 1 ? 1 : 600 }
                    return Reflect.get(target, key, receiver)
                },
            })
            let outcome
            try { await mail.send({ to, subject: 's', text: 't' }); outcome = 'sent' } catch (error) { outcome = `${error.name}:${error.code}` }
            return [outcome, reads]
        })
        ",
    );
    assert_eq!(server.json("j", "{}").await, json!(["sent", 1]));
    let recorded = server.mail.recorded();
    assert_eq!((recorded.len(), recorded[0].to.clone()), (1, vec![recipient("a@b.example")]));
}

/// The ranges of the set of `hidden_in_header` (the control characters, and the ranges of the final fix M1: every
/// format character, U+2028, U+2029, U+034F, U+115F, U+1160, U+2800, U+3164, the variation selectors and the tag block).
const HIDDEN_RANGES: [(u32, u32); 28] = [
    (0x00, 0x1f),
    (0x7f, 0x9f),
    (0x00ad, 0x00ad),
    (0x034f, 0x034f),
    (0x0600, 0x0605),
    (0x061c, 0x061c),
    (0x06dd, 0x06dd),
    (0x070f, 0x070f),
    (0x0890, 0x0891),
    (0x08e2, 0x08e2),
    (0x115f, 0x1160),
    (0x180e, 0x180e),
    (0x200b, 0x200f),
    (0x2028, 0x202e),
    (0x2060, 0x2064),
    (0x2066, 0x206f),
    (0x2800, 0x2800),
    (0x3164, 0x3164),
    (0xfe00, 0xfe0f),
    (0xfeff, 0xfeff),
    (0xfff9, 0xfffb),
    (0x110bd, 0x110bd),
    (0x110cd, 0x110cd),
    (0x13430, 0x1343f),
    (0x1bca0, 0x1bca3),
    (0x1d173, 0x1d17a),
    (0xe0000, 0xe007f),
    (0xe0100, 0xe01ef),
];

/// The characters just outside each range of the set: the twin of each edge that is not in another range.
const JUST_OUTSIDE: [u32; 54] = [
    0x20, 0x7e, 0xa0, 0xac, 0xae, 0x034e, 0x0350, 0x05ff, 0x0606, 0x061b, 0x061d, 0x06dc, 0x06de, 0x070e, 0x0710, 0x088f, 0x0892, 0x08e1,
    0x08e3, 0x115e, 0x1161, 0x180d, 0x180f, 0x200a, 0x2010, 0x2027, 0x202f, 0x205f, 0x2065, 0x2070, 0x27ff, 0x2801, 0x3163, 0x3165, 0xfdff,
    0xfe10, 0xfefe, 0xff00, 0xfff8, 0xfffc, 0x110bc, 0x110be, 0x110cc, 0x110ce, 0x1342f, 0x13440, 0x1bc9f, 0x1bca4, 0x1d172, 0x1d17b,
    0xdffff, 0xe0080, 0xe00ff, 0xe01f0,
];

/// G14 and the final fix M1: the JS half has the set of the Rust read and of the builder: the first and the last
/// character of each range in a `fromName` are `invalid_request`; the characters just outside each range are sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hidden_set_of_the_js_half() {
    let inside: Vec<u32> = HIDDEN_RANGES.iter().flat_map(|&(first, last)| [first, last]).collect();
    let is_hidden = |code: u32| ferrobase_js::mail::hidden_in_header(char::from_u32(code).unwrap());
    assert!(inside.iter().all(|&code| is_hidden(code)) && !JUST_OUTSIDE.iter().any(|&code| is_hidden(code)), "the lists are the set");
    // Each edge of each range has its twin: the character just before the first and just after the last, when that
    // character is not in another range.
    let twins: Vec<u32> = HIDDEN_RANGES
        .iter()
        .flat_map(|&(first, last)| [first.checked_sub(1), Some(last + 1)])
        .flatten()
        .filter(|&code| !is_hidden(code))
        .collect();
    let missing: Vec<String> = twins.iter().filter(|code| !JUST_OUTSIDE.contains(code)).map(|code| format!("{code:#x}")).collect();
    assert!(missing.is_empty(), "the edges with no twin outside: {missing:?}");
    let server = server(
        r"
        jobs.define('j', async ({ payload }) => {
            const out = []
            for (const code of payload) {
                try {
                    await mail.send({ to: 'a@b.example', subject: 's', text: 't', fromName: `a${String.fromCodePoint(code)}b` })
                    out.push('sent')
                } catch (error) {
                    out.push(`${error.name}:${error.code}`)
                }
            }
            return out
        })
        ",
    );
    let refused = server.json("j", &json!(inside).to_string()).await;
    assert_eq!(refused, json!(vec!["FerrobaseError:invalid_request"; inside.len()]), "{inside:x?}");
    assert!(server.mail.recorded().is_empty(), "no hidden character reached Rust");
    let sent = server.json("j", &json!(JUST_OUTSIDE.as_slice()).to_string()).await;
    assert_eq!(sent, json!(vec!["sent"; JUST_OUTSIDE.len()]));
    assert_eq!(server.mail.recorded().len(), JUST_OUTSIDE.len());
}

/// C16 (owner ruling O2): attachments that do not fit the free Rust-held budget of the call (16 MiB here) are the
/// catchable `attachment_too_large`, never an end of the call `OutOfMemory`; the call goes on and sends a small mail.
/// Two sends in flight: the first fits and is sent, the second does not and is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachments_over_the_call_memory_are_attachment_too_large() {
    let server = server(
        r"
        const attempt = async (shared, count) => {
            const attachments = Array.from({ length: count }, (_, i) => ({ name: `f${i}`, type: 'application/octet-stream', bytes: shared }))
            try { await mail.send({ to: 'a@b.example', subject: 's', text: 't', attachments }); return 'sent' } catch (error) {
                return { name: error.name, code: error.code, message: error.message }
            }
        }
        jobs.define('one', async () => {
            const shared = new Uint8Array(1024 * 1024).fill(0x6b)
            const refused = await attempt(shared, 20)
            const small = await mail.send({
                to: 'a@b.example', subject: 's', text: 't', attachments: [{ name: 'one', type: 'text/plain', bytes: new Uint8Array([0x6b]) }],
            })
            return [refused, small.transport]
        })
        jobs.define('two', async () => {
            const shared = new Uint8Array(1024 * 1024)
            return Promise.all([attempt(shared, 9), attempt(shared, 9)])
        })
        ",
    );
    let message = "the attachments of mail.send do not fit the memory of this call (16 MiB); send less, or raise routeMemoryMb \
                   for a route or rpc function";
    let too_large = json!({ "name": "FerrobaseError", "code": "attachment_too_large", "message": message });
    assert_eq!(server.json("one", "{}").await, json!([too_large, "smtp"]));
    let recorded = server.mail.recorded();
    assert_eq!(recorded.len(), 1, "only the small mail reached the service");
    assert_eq!(recorded[0].attachments[0].bytes.as_ref(), b"k");
    assert_eq!(server.json("two", "{}").await, json!(["sent", too_large]));
    assert_eq!(server.mail.recorded().len(), 2);
}
