//! `tokens` and `codes` of `ferrobase:server` (plan 3b, rulings 23, 35 and 37; Task 14, a security task): the signed token,
//! the one-time code, their limits, the scopes in which they work, the digit sampler, the log, and the race of two redeems.
//!
//! Test rules: no sleep, no bound on elapsed time. The database has a `TestClock` that only the test moves (a token and a
//! code end when the test moves the clock), and the pool a held timer. `HANG_GUARD` is a failure path only. No test claims
//! to see a timing difference (ruling 37): `mac_eq` is the one compare of a MAC, and the review checks that with `rg`. No
//! random test: the digit sampler is tested by construction, over a fixed source of bytes.
use crate::data_support;
use crate::support;

use std::io;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use data_encoding::BASE64URL_NOPAD;
use ferrobase_data::{Database, Durability, Options, PackageName, Schema, TestClock};
use ferrobase_js::package_sessions::{
    AppSessions, EnsureRequest, MailCodeRequest, RouteClient, RouteSessionSlot, SessionsFuture, SessionsRefusal, StartRequest,
};
use ferrobase_js::{
    ByteSource, Pool, PoolSettings, RouteLimits, RouteLookup, RouteRequest, RouteResponse, RouteResponseBody, TokenKey, digit_of, make_code,
};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value as Json, json};
use sha2::Sha256;
use support::{Events, HANG_GUARD, TestTimer, bundle, collect_events, shared_settings, tokio_runtime_with};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs, hooks, db, tokens, codes, routes, reject } from 'ferrobase:server'\n";

/// The start of the clock of the database: 2026-12-10 in milliseconds.
const START_MS: i64 = 1_796_860_800_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// A key of fixed bytes: HMAC-SHA-256 with a key for the tokens and another for the codes, over the parts each prefixed by
/// its length (the form of ruling 23).
struct FixedKey;

fn mac_of(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap();
    for part in parts {
        mac.update(&u64::try_from(part.len()).unwrap().to_be_bytes());
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// The inherent methods are what the tests compare with; the trait gives the same bytes.
impl FixedKey {
    fn token_mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        mac_of(b"test token key", parts)
    }

    fn code_mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        mac_of(b"test code key", parts)
    }
}

impl TokenKey for FixedKey {
    fn token_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok(FixedKey::token_mac(self, parts))
    }

    fn code_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], ferrobase_data::DbError> {
        Ok(FixedKey::code_mac(self, parts))
    }
}

struct Server {
    _dir: tempfile::TempDir,
    db: Arc<Database>,
    pool: Arc<Pool>,
    clock: TestClock,
    runtime: tokio::runtime::Runtime,
    events: Events,
}

fn settings() -> PoolSettings {
    shared_settings(1, 8)
}

fn server(code: &str) -> Server {
    server_with(code, Some(Arc::new(FixedKey)))
}

/// A server of `code` (after the prelude of this file) over a database on a `TestClock`, with `key` attached.
fn server_with(code: &str, key: Option<Arc<dyn TokenKey>>) -> Server {
    server_of(bundle(&format!("{PRELUDE}{code}")), key, settings())
}

/// A server of `bundle` with the pool settings `settings` over a database on a `TestClock`, with `key` attached.
fn server_of(bundle: ferrobase_js::Bundle, key: Option<Arc<dyn TokenKey>>, settings: PoolSettings) -> Server {
    let events = collect_events();
    let timer = TestTimer::held();
    let pool = match Pool::start_with_timer(bundle, Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = ferrobase_testlog::private_tempdir();
    let clock = TestClock::at(START_MS);
    let options = Options { durability: Durability::Off, hook_timer: timer.clone(), clock: Arc::new(clock.clone()), ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    let db = Arc::new(db);
    pool.attach(db.clone());
    if let Some(key) = key {
        pool.attach_token_key(key);
    }
    let runtime = tokio_runtime_with(&events);
    Server { _dir: dir, db, pool, clock, runtime, events }
}

impl Server {
    /// Runs the `after` rows of the commits so far until none runs or is due: an after runner on the runtime of the
    /// server (ruling 8 of g88), which stops at the end of the call.
    fn settle(&self) {
        self.runtime.block_on(async {
            let after = support::after_runner(&self.pool, &self.db);
            support::settle(&after).await;
        });
    }

    /// The result of the job `name`, as JSON, with the hang guard as its failure path.
    fn run(&self, name: &str, payload: &Json) -> Json {
        let (pool, name, payload) = (self.pool.clone(), name.to_string(), payload.to_string());
        let text = self.runtime.block_on(async move {
            match tokio::time::timeout(HANG_GUARD, pool.run_for_tests(&name, &payload)).await {
                Ok(Ok(result)) => result,
                Ok(Err(error)) => panic!("the job {name} failed: {error:?}"),
                Err(_) => panic!("the job {name} did not end in {HANG_GUARD:?}"),
            }
        });
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("the result {text} is not JSON: {error}"))
    }

    fn advance(&self, ms: u64) {
        self.clock.advance(Duration::from_millis(ms));
    }

    /// The rows of `_route_codes`, live or not, by id.
    fn code_rows(&self) -> Vec<CodeRow> {
        self.db
            .read_for_tests(|conn| {
                let mut statement =
                    conn.prepare("SELECT package, id, purpose, subject, mac, tries, used_at FROM _route_codes ORDER BY id")?;
                statement
                    .query_map([], |r| {
                        Ok(CodeRow {
                            package: r.get(0)?,
                            id: r.get(1)?,
                            purpose: r.get(2)?,
                            subject: r.get(3)?,
                            mac: r.get(4)?,
                            tries: r.get(5)?,
                            used_at: r.get(6)?,
                        })
                    })?
                    .collect()
            })
            .unwrap()
    }

    /// A route request of `method` and `path` with no caller.
    fn request(&self, method: &str, path: &str) -> RouteRequest {
        let matched = match self.pool.find_route("notes", method, path) {
            RouteLookup::Found(found) => found,
            other => panic!("{method} {path} finds no route: {other:?}"),
        };
        RouteRequest {
            matched,
            method: method.to_string(),
            url: format!("https://app.test{path}"),
            headers: Vec::new(),
            caller: None,
            client: None,
            body: None,
            request_id: "request-1".to_string(),
            session_slot: Some(RouteSessionSlot::new(RouteClient {
                ip: std::net::IpAddr::from([192, 0, 2, 7]),
                user_agent: String::new(),
                browser: false,
                start_method: matches!(method, "POST" | "PUT" | "PATCH" | "DELETE"),
                origin_allowed: false,
            })),
        }
    }

    fn route(&self, request: RouteRequest) -> tokio::task::JoinHandle<RouteResponse> {
        let pool = self.pool.clone();
        let limits = RouteLimits {
            call: Duration::from_secs(10),
            call_wall: Duration::from_secs(30),
            stream_call: Duration::from_secs(10),
            wait: Duration::ZERO,
        };
        ferrobase_log::spawn_on(self.runtime.handle(), async move { pool.route(request, limits).await })
    }

    /// The JSON body of the answer of a route that the test spawned.
    fn body(&self, answer: tokio::task::JoinHandle<RouteResponse>) -> Json {
        self.runtime.block_on(async move {
            let joined = tokio::time::timeout(HANG_GUARD, answer).await.unwrap_or_else(|_| panic!("a route did not answer"));
            match joined.unwrap() {
                RouteResponse::Head { status, body, .. } => {
                    assert_eq!(status, 200);
                    let RouteResponseBody::Bytes(bytes) = body else { panic!("not a whole body") };
                    serde_json::from_slice(&bytes).unwrap()
                }
                RouteResponse::Error { status, code, message, .. } => panic!("an error answer: {status} {code}: {message}"),
            }
        })
    }
}

/// A row of `_route_codes`.
#[derive(Debug, PartialEq)]
struct CodeRow {
    package: String,
    id: String,
    purpose: String,
    subject: String,
    mac: Vec<u8>,
    tries: i64,
    used_at: Option<i64>,
}

/// The parts of a token text.
fn parts(token: &str) -> Vec<String> {
    token.split('.').map(str::to_string).collect()
}

/// `mac` with its last character changed in its two spare bits only (`bits` 1 to 3): the same bytes in another text.
fn spare_bits(mac: &str, bits: usize) -> String {
    const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let last = mac.chars().last().unwrap();
    let at = ALPHABET.find(last).unwrap();
    let changed = ALPHABET.chars().nth(at ^ bits).unwrap();
    format!("{}{changed}", &mac[..mac.len() - 1])
}

/// The code that differs from `code` in its first digit.
fn other_than(code: &str) -> String {
    let first = if code.starts_with('0') { '1' } else { '0' };
    format!("{first}{}", &code[1..])
}

const SIGN_AND_VERIFY: &str = r"
    jobs.define('sign', async ({ payload }) => tokens.sign(payload))
    jobs.define('verify', async ({ payload }) => {
        try {
            return { ok: await tokens.verify(payload.token, { purpose: payload.purpose }) }
        } catch (error) {
            return { code: error.code, message: error.message }
        }
    })
";

/// T1.
#[test]
fn a_signed_token_verifies_with_its_purpose_subject_and_data() {
    let server = server(&format!(
        "{SIGN_AND_VERIFY}
        jobs.define('both', async () => {{
            const out = {{}}
            out.token = await tokens.sign({{ purpose: 'login', subject: 'user-1', data: {{ a: [1, 2], b: 'x' }}, ttl: 60000 }})
            out.bare = await tokens.sign({{ purpose: 'login', subject: 'user-2', ttl: 1000 }})
            out.verified = await tokens.verify(out.token, {{ purpose: 'login' }})
            out.verifiedBare = await tokens.verify(out.bare, {{ purpose: 'login' }})
            return out
        }})"
    ));
    let out = server.run("both", &json!({}));
    assert_eq!(out["verified"], json!({ "subject": "user-1", "data": { "a": [1, 2], "b": "x" }, "expiresAt": START_MS + 60_000 }));
    assert_eq!(out["verifiedBare"], json!({ "subject": "user-2", "data": null, "expiresAt": START_MS + 1000 }));
    // The text is `fb1.<payload>.<mac>`: the payload is the base64url of the JSON, the MAC is the keyed MAC of the form of
    // ruling 23 over the package, the name of the form and the text of the payload.
    let token = out["token"].as_str().unwrap();
    let parts = parts(token);
    assert_eq!(parts.len(), 3, "{token}");
    assert_eq!(parts[0], "fb1");
    let payload = BASE64URL_NOPAD.decode(parts[1].as_bytes()).unwrap();
    assert_eq!(
        String::from_utf8(payload).unwrap(),
        format!(r#"{{"p":"login","s":"user-1","d":{{"a":[1,2],"b":"x"}},"e":{}}}"#, START_MS + 60_000)
    );
    let mac = FixedKey.token_mac(&[b"ferrobase-route-token", b"notes", parts[1].as_bytes()]);
    assert_eq!(parts[2], BASE64URL_NOPAD.encode(&mac));
    assert!(!token.contains('='), "no padding");
}

/// Plan 2d-3 ruling 53: the purposes that start with `yjs.` are the server's (a share token of spec 14.5 is minted only
/// by the server path). `tokens.sign` from the JS of a package refuses them with `not_allowed`. The twins: a purpose
/// that only holds `yjs` elsewhere signs.
#[test]
fn tokens_sign_refuses_a_purpose_of_the_server() {
    let server = server(
        r"
        jobs.define('j', async () => {
            const sign = async (purpose) => {
                try { await tokens.sign({ purpose, subject: 'notes', ttl: 60000 }); return 'worked' } catch (error) { return error.code }
            }
            return {
                share: await sign('yjs.share'),
                other: await sign('yjs.anything'),
                bare: await sign('yjs.'),
                twinPrefix: await sign('yjsx.share'),
                twinInside: await sign('share.yjs.x'),
                twinWord: await sign('yjs'),
            }
        })
        ",
    );
    let out = server.run("j", &json!({}));
    for name in ["share", "other", "bare"] {
        assert_eq!(out[name], "not_allowed", "{name}: {out}");
    }
    for name in ["twinPrefix", "twinInside", "twinWord"] {
        assert_eq!(out[name], "worked", "{name}: {out}");
    }
}

/// T2.
#[test]
fn a_token_of_another_purpose_or_with_one_changed_byte_is_invalid_token() {
    let server = server(SIGN_AND_VERIFY);
    let token = server.run("sign", &json!({ "purpose": "login", "subject": "user-1", "data": { "n": 1 }, "ttl": 60000 }));
    let token = token.as_str().unwrap().to_string();
    let verify = |token: &str, purpose: &str| server.run("verify", &json!({ "token": token, "purpose": purpose }));
    // The twin: the token and its purpose verify.
    assert_eq!(verify(&token, "login")["ok"]["subject"], "user-1");

    let [head, payload, mac] = parts(&token).try_into().unwrap();
    let change = |text: &str, at: usize| {
        let mut chars: Vec<char> = text.chars().collect();
        chars[at] = if chars[at] == 'A' { 'B' } else { 'A' };
        chars.into_iter().collect::<String>()
    };
    // A payload that says another purpose or another expiry, with the MAC of the original.
    let forged = |edit: &dyn Fn(&mut Json)| {
        let mut body: Json = serde_json::from_slice(&BASE64URL_NOPAD.decode(payload.as_bytes()).unwrap()).unwrap();
        edit(&mut body);
        BASE64URL_NOPAD.encode(body.to_string().as_bytes())
    };
    let other_purpose = forged(&|body| body["p"] = json!("admin"));
    let later = forged(&|body| body["e"] = json!(START_MS + 99_000_000));
    let cases: Vec<(String, &str)> = vec![
        (token.clone(), "reset"),
        (format!("fb2.{payload}.{mac}"), "login"),
        (format!("{head}.{}.{mac}", change(&payload, 0)), "login"),
        (format!("{head}.{}.{mac}", change(&payload, payload.len() - 1)), "login"),
        (format!("{head}.{payload}.{}", change(&mac, 0)), "login"),
        (format!("{head}.{payload}.{}", change(&mac, mac.len() - 1)), "login"),
        (format!("{head}.{payload}.{}", &mac[..mac.len() - 1]), "login"),
        (format!("{head}.{other_purpose}.{mac}"), "admin"),
        (format!("{head}.{later}.{mac}"), "login"),
        (format!("{head}.{payload}.{mac}.extra"), "login"),
        // The MAC must be canonical base64url: spare bits that are set, and padding, are refused.
        (format!("{head}.{payload}.{}", spare_bits(&mac, 1)), "login"),
        (format!("{head}.{payload}.{}", spare_bits(&mac, 2)), "login"),
        (format!("{head}.{payload}.{}", spare_bits(&mac, 3)), "login"),
        (format!("{head}.{payload}.{mac}="), "login"),
        (format!("{head}.{payload}"), "login"),
        (String::new(), "login"),
        (".".to_string(), "login"),
        ("..".to_string(), "login"),
        (format!("{head}..{mac}"), "login"),
        (format!("{head}.{payload}."), "login"),
        (format!("{head}.{payload}.{}", "A".repeat(4200)), "login"),
        ("x".repeat(4097), "login"),
    ];
    let mut messages = Vec::new();
    for (text, purpose) in &cases {
        let answer = verify(text, purpose);
        assert_eq!(answer["code"], "invalid_token", "{purpose}: {text:.80} gave {answer}");
        messages.push(answer["message"].as_str().unwrap().to_string());
    }
    assert!(messages.windows(2).all(|pair| pair[0] == pair[1]), "one fixed message, with no hint of the check that failed: {messages:?}");
    assert!(!messages[0].is_empty());
}

/// T3.
#[test]
fn a_token_expires_at_its_ttl_on_the_clock() {
    let server = server(SIGN_AND_VERIFY);
    let token = server.run("sign", &json!({ "purpose": "login", "subject": "user-1", "ttl": 60000 }));
    let ask = |purpose: &str| server.run("verify", &json!({ "token": token, "purpose": purpose }));
    server.advance(59_999);
    assert_eq!(ask("login")["ok"]["subject"], "user-1", "1 ms before its end");
    server.advance(1);
    assert_eq!(ask("login")["code"], "token_expired", "at its end");
    server.advance(1_000_000);
    assert_eq!(ask("login")["code"], "token_expired", "and after it");
    // A token of another purpose is `invalid_token` also when it has expired: the purpose is checked first.
    assert_eq!(ask("reset")["code"], "invalid_token");
}

const CODES: &str = r"
    jobs.define('issue', async ({ payload }) => codes.issue(payload))
    jobs.define('redeem', async ({ payload }) => {
        try {
            return { subject: await codes.redeem(payload) }
        } catch (error) {
            return { code: error.code, message: error.message }
        }
    })
";

fn issue(server: &Server, options: &Json) -> (String, String) {
    let issued = server.run("issue", options);
    (issued["id"].as_str().unwrap().to_string(), issued["code"].as_str().unwrap().to_string())
}

fn redeem(server: &Server, id: &str, code: &str) -> Json {
    server.run("redeem", &json!({ "id": id, "code": code, "purpose": "login" }))
}

/// T4.
#[test]
fn a_code_redeems_once_and_a_second_redeem_is_invalid_code() {
    let server = server(CODES);
    let (id, code) = issue(&server, &json!({ "purpose": "login", "subject": "user-1", "ttl": 60000 }));
    assert!(ferrobase_data::is_ulid(&id), "{id}");
    assert_eq!(code.len(), 6);
    assert!(code.bytes().all(|byte| byte.is_ascii_digit()), "{code}");
    // The row holds the keyed hash and never the code.
    let rows = server.code_rows();
    let expected = FixedKey.code_mac(&[b"ferrobase-route-code", b"notes", id.as_bytes(), code.as_bytes()]);
    let row = CodeRow {
        package: "notes".to_string(),
        id: id.clone(),
        purpose: "login".to_string(),
        subject: "user-1".to_string(),
        mac: expected.to_vec(),
        tries: 0,
        used_at: None,
    };
    assert_eq!(rows, vec![row]);

    assert_eq!(redeem(&server, &id, &code), json!({ "subject": "user-1" }));
    assert_eq!(server.code_rows()[0].used_at, Some(START_MS));
    let again = redeem(&server, &id, &code);
    assert_eq!(again["code"], "invalid_code");
    assert_eq!(again["subject"], Json::Null);
    // Another purpose does not redeem it, and the digits option makes a longer code.
    let (id, code) = issue(&server, &json!({ "purpose": "login", "subject": "user-2", "ttl": 60000, "digits": 10 }));
    assert_eq!(code.len(), 10);
    assert_eq!(server.run("redeem", &json!({ "id": id, "code": code, "purpose": "reset" }))["code"], "invalid_code");
    assert_eq!(redeem(&server, &id, &code), json!({ "subject": "user-2" }), "the twin: the purpose of the code redeems it");
    // A code that is not all digits of a right count is refused with no read of the database.
    let before = server.code_rows();
    for bad in ["", "12345", "12345678901", "12345a", "１２３４５６", "12 456", " 123456", "123456\n"] {
        assert_eq!(redeem(&server, &id, bad)["code"], "invalid_code", "{bad:?}");
    }
    assert_eq!(server.code_rows(), before, "no try was counted");
}

/// T5.
#[test]
fn five_wrong_codes_end_a_code_and_the_right_code_then_is_invalid() {
    let server = server(CODES);
    let (id, code) = issue(&server, &json!({ "purpose": "login", "subject": "user-1", "ttl": 60000 }));
    let wrong = other_than(&code);
    for tries in 1..=5 {
        assert_eq!(redeem(&server, &id, &wrong)["code"], "invalid_code");
        assert_eq!(server.code_rows()[0].tries, tries);
    }
    let sixth = redeem(&server, &id, &code);
    assert_eq!(sixth["code"], "invalid_code", "the sixth try, with the right code");
    assert_eq!(server.code_rows()[0].used_at, None, "the code was not used");
    // The twin: four wrong tries, and the right code wins.
    let (id, code) = issue(&server, &json!({ "purpose": "login", "subject": "user-2", "ttl": 60000 }));
    for _ in 0..4 {
        assert_eq!(redeem(&server, &id, &other_than(&code))["code"], "invalid_code");
    }
    assert_eq!(redeem(&server, &id, &code), json!({ "subject": "user-2" }));
}

/// T7.
#[test]
fn an_expired_code_is_invalid_code() {
    let server = server(CODES);
    let (first, first_code) = issue(&server, &json!({ "purpose": "login", "subject": "user-1", "ttl": 1000 }));
    let (second, second_code) = issue(&server, &json!({ "purpose": "login", "subject": "user-2", "ttl": 1000 }));
    server.advance(999);
    assert_eq!(redeem(&server, &first, &first_code), json!({ "subject": "user-1" }), "1 ms before its end");
    server.advance(1);
    assert_eq!(redeem(&server, &second, &second_code)["code"], "invalid_code", "at its end");
}

/// A fixed source of bytes.
struct Fixed {
    bytes: Vec<u8>,
    at: usize,
}

impl ByteSource for Fixed {
    fn next_byte(&mut self) -> io::Result<u8> {
        let byte = self.bytes.get(self.at).copied().ok_or_else(|| io::Error::other("the fixed bytes ended"))?;
        self.at += 1;
        Ok(byte)
    }
}

/// T8: by construction, over each byte and a fixed source, with no sampling.
#[test]
fn the_digit_sampler_rejects_250_to_255_and_maps_each_digit_from_25_bytes() {
    let mut from = [0_usize; 10];
    for byte in 0..=255_u8 {
        match digit_of(byte) {
            Some(digit) => {
                assert!(byte < 250, "the byte {byte} gave a digit");
                assert_eq!(digit, byte % 10);
                from[usize::from(digit)] += 1;
            }
            None => assert!(byte >= 250, "the byte {byte} was rejected"),
        }
    }
    assert_eq!(from, [25; 10], "each digit comes from exactly 25 bytes, so no digit is more likely");
    for byte in 250..=255 {
        assert_eq!(digit_of(byte), None);
    }

    // A code from a fixed source skips the rejected bytes, and takes the next byte for each.
    let mut source = Fixed { bytes: vec![255, 3, 250, 7, 251, 14, 9, 252, 253, 254, 0, 249, 1, 2], at: 0 };
    let code = make_code(&mut source, 6).unwrap();
    assert_eq!(&**code, "374909", "3, 7, 14 mod 10, 9, 0 and 249 mod 10");
    assert_eq!(source.at, 12, "the source gave 12 bytes: 6 digits and 6 rejected bytes");
    // The same digits count from a source with no rejection.
    let mut source = Fixed { bytes: vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9], at: 0 };
    assert_eq!(&**make_code(&mut source, 10).unwrap(), "0123456789");
    // A source that ends is an error, not a short code.
    let mut source = Fixed { bytes: vec![1, 2, 255, 255], at: 0 };
    assert!(make_code(&mut source, 6).is_err());
}

/// T11.
#[test]
fn tokens_and_codes_with_no_key_are_unavailable_here() {
    let server = server_with(
        r"
        jobs.define('j', async () => {
            const out = []
            const calls = [
                () => tokens.sign({ purpose: 'login', subject: 'u', ttl: 60000 }),
                () => tokens.verify('fb1.a.b', { purpose: 'login' }),
                () => codes.issue({ purpose: 'login', subject: 'u', ttl: 60000 }),
                () => codes.redeem({ id: '01JKKEYSTEST00000000000000', code: '123456', purpose: 'login' }),
            ]
            for (const call of calls) {
                try { await call(); out.push('worked') } catch (error) { out.push(`${error.code}|${error.message}`) }
            }
            return out
        })",
        None,
    );
    let out = server.run("j", &json!({}));
    let out: Vec<&str> = out.as_array().unwrap().iter().map(|item| item.as_str().unwrap()).collect();
    assert_eq!(out.len(), 4);
    for item in &out {
        assert!(item.starts_with("unavailable_here|"), "{item}");
        assert!(item.contains("no key is attached"), "{item}");
    }
    assert!(server.code_rows().is_empty());
}

/// T9.
#[test]
fn no_code_token_or_mac_is_in_the_log() {
    let server = server(
        r"
        routes.post('/flow', async () => {
            const token = await tokens.sign({ purpose: 'login', subject: 'user-1', data: { n: 1 }, ttl: 60000 })
            await tokens.verify(token, { purpose: 'login' })
            try { await tokens.verify(token + 'x', { purpose: 'login' }) } catch (error) {}
            const issued = await codes.issue({ purpose: 'login', subject: 'user-1', ttl: 60000, digits: 10 })
            const wrong = issued.code[0] === '0' ? '1' + issued.code.slice(1) : '0' + issued.code.slice(1)
            try { await codes.redeem({ id: issued.id, code: wrong, purpose: 'login' }) } catch (error) {}
            await codes.redeem({ id: issued.id, code: issued.code, purpose: 'login' })
            try { await codes.redeem({ id: issued.id, code: issued.code, purpose: 'login' }) } catch (error) {}
            return Response.json({ token, id: issued.id, code: issued.code })
        }, { public: true })
        // An error that is no `FerrobaseError` of a client fault is logged with its message and its stack: these routes throw
        // one that holds the code and the message of the error of the primitive.
        routes.get('/uncaught-token', async (request) => {
            try {
                await tokens.verify(request.headers.get('x-token'), { purpose: 'login' })
            } catch (error) {
                throw new Error(`token refused: ${error.code}: ${error.message}`)
            }
            return new Response('no')
        }, { public: true })
        routes.get('/uncaught-code', async (request) => {
            try {
                await codes.redeem({ id: request.headers.get('x-id'), code: request.headers.get('x-code'), purpose: 'login' })
            } catch (error) {
                throw new Error(`code refused: ${error.code}: ${error.message}`)
            }
            return new Response('no')
        }, { public: true })
        ",
    );
    // The code is fixed by scripted bytes, so that the search of the log is not a search for a random text.
    server.pool.script_code_bytes_for_tests(&[7, 3, 9, 1, 0, 2, 8, 4, 6, 5]);
    let out = server.body(server.route(server.request("POST", "/flow")));
    let (token, id, code) = (out["token"].as_str().unwrap(), out["id"].as_str().unwrap(), out["code"].as_str().unwrap());
    assert_eq!(code, "7391028465");
    for (path, header) in [("/uncaught-token", ("x-token", format!("{token}x"))), ("/uncaught-code", ("x-code", code.to_string()))] {
        let mut request = server.request("GET", path);
        request.headers.push((header.0.to_string(), header.1));
        request.headers.push(("x-id".to_string(), id.to_string()));
        let answer = server.runtime.block_on(server.route(request)).unwrap();
        assert!(matches!(answer, RouteResponse::Error { status: 500, .. }), "the route did not catch the error");
    }
    let token_parts = parts(token);
    let code_mac = FixedKey.code_mac(&[b"ferrobase-route-code", b"notes", id.as_bytes(), code.as_bytes()]);
    let token_mac = FixedKey.token_mac(&[b"ferrobase-route-token", b"notes", token_parts[1].as_bytes()]);
    let mut secrets = vec![
        token.to_string(),
        token_parts[1].clone(),
        token_parts[2].clone(),
        code.to_string(),
        other_than(code),
        format!("{code_mac:?}"),
        format!("{token_mac:?}"),
    ];
    for mac in [code_mac, token_mac] {
        secrets.push(BASE64URL_NOPAD.encode(&mac));
        secrets.push(data_encoding::BASE64.encode(&mac));
        secrets.push(data_encoding::HEXLOWER.encode(&mac));
        secrets.push(data_encoding::HEXUPPER.encode(&mac));
        secrets.push(mac.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "));
    }
    let log = server.events.captured();
    let mut text = String::new();
    for event in &log.events {
        text.push_str(&format!("{event:?}\n"));
    }
    for span in &log.spans {
        text.push_str(&format!("{span:?}\n"));
    }
    for secret in &secrets {
        assert!(!text.contains(secret), "the log holds a secret of {} bytes: {secret:.12}", secret.len());
    }
    // The twin of the check: the log does hold the three calls, and the error that the second route left uncaught, so the
    // search had texts to find.
    assert_eq!(log.spans_named("ferrobase.route").len(), 3, "{text:.300}");
    assert!(text.contains("code refused: invalid_code: the code is not valid"), "{text:.600}");
    assert!(text.contains("token refused: invalid_token: the token is not valid"), "{text:.600}");
}

/// T10 (and the scopes of the brief): a code is not part of a record write, and a token works in a transaction and a hook.
#[test]
fn codes_in_a_transaction_or_a_hook_are_unavailable_here() {
    let server = server(
        r"
        const attempt = async (call) => {
            try { await call(); return 'worked' } catch (error) { return `${error.code}|${error.message}` }
        }
        const issue = () => codes.issue({ purpose: 'login', subject: 'u', ttl: 60000 })
        const redeem = () => codes.redeem({ id: '01JKKEYSTEST00000000000000', code: '123456', purpose: 'login' })
        const sign = () => tokens.sign({ purpose: 'login', subject: 'u', ttl: 60000 })
        const verify = async () => tokens.verify(await sign(), { purpose: 'login' })
        hooks.before('notes/notes', 'create', async ({ record }) => {
            const out = [await attempt(issue), await attempt(redeem), await attempt(sign), await attempt(verify)]
            throw reject('seen', out.join(';;'))
        })
        hooks.guard('notes/notes', 'update', async () => {
            const out = [await attempt(issue), await attempt(redeem), await attempt(sign), await attempt(verify)]
            throw reject('seen', out.join(';;'))
        })
        jobs.define('hook', async () => {
            try { await db.create('notes/notes', { title: 't' }); return 'created' } catch (error) { return `${error.reason}:${error.message}` }
        })
        jobs.define('tx', async () => {
            const out = []
            await db.transaction(async (tx) => {
                out.push(await attempt(issue), await attempt(redeem), await attempt(sign), await attempt(verify))
            })
            out.push(await attempt(issue))
            return out
        })
        jobs.define('guard', async ({ payload }) => {
            const created = await db.create('notes/notes', { title: 'g' }).catch(() => null)
            return created
        })
        ",
    );
    // A transaction: the two codes are refused, the two tokens work; the transaction commits and the code is not stored.
    let out = server.run("tx", &json!({}));
    let out: Vec<&str> = out.as_array().unwrap().iter().map(|item| item.as_str().unwrap()).collect();
    assert!(out[0].starts_with("unavailable_here|codes.issue does not work here"), "{out:?}");
    assert!(out[1].starts_with("unavailable_here|codes.redeem does not work here"), "{out:?}");
    assert_eq!(out[2], "worked");
    assert_eq!(out[3], "worked");
    assert_eq!(out[4], "worked", "the twin: outside the transaction a code is issued");
    assert_eq!(server.code_rows().len(), 1, "only the code outside the transaction is stored");
    // A before hook: the same.
    let hook = server.run("hook", &json!({}));
    let hook = hook.as_str().unwrap();
    let items: Vec<&str> = hook.strip_prefix("seen:").unwrap().split(";;").collect();
    assert!(items[0].starts_with("unavailable_here|codes.issue does not work here"), "{hook}");
    assert!(items[1].starts_with("unavailable_here|codes.redeem does not work here"), "{hook}");
    assert_eq!((items[2], items[3]), ("worked", "worked"), "tokens work in a hook: {hook}");
    assert_eq!(server.code_rows().len(), 1);
}

/// The guard and the load of the brief: neither has a token or a code.
#[test]
fn tokens_and_codes_in_a_guard_or_at_load_are_unavailable_here() {
    let server = server(
        r"
        const attempt = async (call) => {
            try { await call(); return 'worked' } catch (error) { return error.code }
        }
        const four = async () => [
            await attempt(() => tokens.sign({ purpose: 'login', subject: 'u', ttl: 60000 })),
            await attempt(() => tokens.verify('fb1.a.b', { purpose: 'login' })),
            await attempt(() => codes.issue({ purpose: 'login', subject: 'u', ttl: 60000 })),
            await attempt(() => codes.redeem({ id: '01JKKEYSTEST00000000000000', code: '123456', purpose: 'login' })),
        ].join(',')
        const atLoad = []
        for (const call of [
            () => tokens.sign({ purpose: 'login', subject: 'u', ttl: 60000 }),
            () => tokens.verify('fb1.a.b', { purpose: 'login' }),
            () => codes.issue({ purpose: 'login', subject: 'u', ttl: 60000 }),
            () => codes.redeem({ id: '01JKKEYSTEST00000000000000', code: '123456', purpose: 'login' }),
        ]) {
            try { call(); atLoad.push('worked') } catch (error) { atLoad.push(error.code) }
        }
        hooks.guard('notes/notes', 'create', async () => { throw reject('seen', await four()) })
        jobs.define('guard', async ({ payload }) => {
            try { await db.as(payload.user).create('notes/notes', { title: 'g' }); return 'created' } catch (error) { return `${error.reason}:${error.message}` }
        })
        jobs.define('load', async () => atLoad.join(','))
        ",
    );
    let user = json!({ "user": { "id": "01JKKEYSTEST00000000000000", "role": "member" } });
    let guard = server.run("guard", &user);
    assert_eq!(guard, "seen:unavailable_here,unavailable_here,unavailable_here,unavailable_here");
    let load = server.run("load", &json!({}));
    assert_eq!(load, "unavailable_here,unavailable_here,unavailable_here,unavailable_here");
    assert!(server.code_rows().is_empty());
}

/// The limits of the JS half: a `TypeError` for each value out of its limit, before any request.
#[test]
fn the_limits_are_a_type_error_and_a_code_is_never_issued_for_a_bad_option() {
    let server = server(
        r"
        const name = async (call) => {
            try { await call(); return 'worked' } catch (error) { return error.name }
        }
        const sign = (options) => () => tokens.sign({ purpose: 'login', subject: 'u', ttl: 60000, ...options })
        const issue = (options) => () => codes.issue({ purpose: 'login', subject: 'u', ttl: 60000, ...options })
        jobs.define('j', async () => {
            const out = {}
            out.purposeEmpty = await name(sign({ purpose: '' }))
            out.purposeUpper = await name(sign({ purpose: 'Login' }))
            out.purposeLong = await name(sign({ purpose: 'a'.repeat(65) }))
            out.purposeMax = await name(sign({ purpose: 'a'.repeat(64) }))
            out.purposeChars = await name(sign({ purpose: 'a.b:c_d-e9' }))
            out.subjectEmpty = await name(sign({ subject: '' }))
            out.subjectLong = await name(sign({ subject: 'x'.repeat(257) }))
            out.subjectMax = await name(sign({ subject: 'x'.repeat(256) }))
            out.subjectNumber = await name(sign({ subject: 5 }))
            out.dataBig = await name(sign({ data: 'x'.repeat(2048) }))
            out.dataMax = await name(sign({ data: 'x'.repeat(2048 - 2) }))
            out.dataCycle = await name(sign({ data: (() => { const a = {}; a.a = a; return a })() }))
            out.ttlLow = await name(sign({ ttl: 999 }))
            out.ttlMin = await name(sign({ ttl: 1000 }))
            out.ttlHigh = await name(sign({ ttl: 30 * 86400000 + 1 }))
            out.ttlMax = await name(sign({ ttl: 30 * 86400000 }))
            out.ttlText = await name(sign({ ttl: '60000' }))
            out.noOptions = await name(() => tokens.sign())
            out.verifyNoPurpose = await name(() => tokens.verify('fb1.a.b', {}))
            out.verifyNoOptions = await name(() => tokens.verify('fb1.a.b'))
            out.digitsLow = await name(issue({ digits: 5 }))
            out.digitsHigh = await name(issue({ digits: 11 }))
            out.digitsFraction = await name(issue({ digits: 6.5 }))
            out.digitsMax = await name(issue({ digits: 10 }))
            out.codeTtlLow = await name(issue({ ttl: 999 }))
            out.codeTtlHigh = await name(issue({ ttl: 3600001 }))
            out.codeTtlMax = await name(issue({ ttl: 3600000 }))
            // An option on a prototype is no option.
            Object.prototype.ttl = 60000
            out.inherited = await name(() => tokens.sign({ purpose: 'login', subject: 'u' }))
            delete Object.prototype.ttl
            return out
        })
        ",
    );
    let out = server.run("j", &json!({}));
    let bad = [
        "purposeEmpty",
        "purposeUpper",
        "purposeLong",
        "subjectEmpty",
        "subjectLong",
        "subjectNumber",
        "dataBig",
        "dataCycle",
        "ttlLow",
        "ttlHigh",
        "ttlText",
        "noOptions",
        "verifyNoPurpose",
        "verifyNoOptions",
        "digitsLow",
        "digitsHigh",
        "digitsFraction",
        "codeTtlLow",
        "codeTtlHigh",
        "inherited",
    ];
    let good = ["purposeMax", "purposeChars", "subjectMax", "dataMax", "ttlMin", "ttlMax", "digitsMax", "codeTtlMax"];
    for name in bad {
        assert_eq!(out[name], "TypeError", "{name}: {out}");
    }
    for name in good {
        assert_eq!(out[name], "worked", "{name}: {out}");
    }
    assert_eq!(server.code_rows().len(), 2, "only the two good codes of the limits are stored");
}

/// Review I1: a value that is not text (a missing header or query value reads as `null`) is a client fault.
#[test]
fn a_value_that_is_not_text_is_invalid_token_or_invalid_code_and_changes_no_row() {
    let server = server(
        r"
        const attempt = async (call) => {
            try { await call(); return 'worked' } catch (error) { return `${error.name}|${error.code}|${error.message}` }
        }
        jobs.define('j', async () => {
            const issued = await codes.issue({ purpose: 'login', subject: 'u', ttl: 60000 })
            const out = { verify: [], redeem: [] }
            for (const text of [null, undefined, 42, {}, ['a']]) {
                out.verify.push(await attempt(() => tokens.verify(text, { purpose: 'login' })))
            }
            for (const [id, code] of [[null, issued.code], [issued.id, null], [issued.id, 123456], [undefined, undefined], [{}, []]]) {
                out.redeem.push(await attempt(() => codes.redeem({ id, code, purpose: 'login' })))
            }
            return out
        })
        ",
    );
    let out = server.run("j", &json!({}));
    for answer in out["verify"].as_array().unwrap() {
        assert_eq!(answer, "FerrobaseError|invalid_token|the token is not valid");
    }
    for answer in out["redeem"].as_array().unwrap() {
        assert_eq!(answer, "FerrobaseError|invalid_code|the code is not valid");
    }
    let rows = server.code_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].tries, rows[0].used_at), (0, None), "no try is counted for a value that is not text");
}

/// Review I1: a public route that passes a missing header answers 401 or 400 and logs no error.
#[test]
fn a_route_that_passes_a_missing_header_answers_401_or_400_with_no_error_line() {
    let server = server(
        r"
        routes.get('/confirm', async (request) => {
            await tokens.verify(request.headers.get('x-token'), { purpose: 'login' })
            return new Response('ok')
        }, { public: true })
        routes.get('/redeem', async (request) => {
            await codes.redeem({ id: request.headers.get('x-id'), code: request.headers.get('x-code'), purpose: 'login' })
            return new Response('ok')
        }, { public: true })
        ",
    );
    for (path, status, code) in [("/confirm", 401, "invalid_token"), ("/redeem", 400, "invalid_code")] {
        let answer = server.route(server.request("GET", path));
        let (got_status, got_code) = server.runtime.block_on(async move {
            match tokio::time::timeout(HANG_GUARD, answer).await.expect("a route did not answer").unwrap() {
                RouteResponse::Error { status, code, .. } => (status, code),
                RouteResponse::Head { status, .. } => (status, String::new()),
            }
        });
        assert_eq!((got_status, got_code.as_str()), (status, code), "{path}");
    }
    let log = server.events.captured();
    let errors: Vec<_> = log.events.iter().filter(|event| event.level == tracing::Level::ERROR).collect();
    assert!(errors.is_empty(), "a client fault is no error line: {errors:?}");
}

/// Review m1: a token that `verify` would refuse for its length is not made. The escapes of a control character make a
/// subject six times as long in the payload.
#[test]
fn sign_refuses_a_token_longer_than_4_kib_and_each_token_it_makes_verifies() {
    let server = server(
        r"
        jobs.define('j', async () => {
            const data = 'x'.repeat(2040)
            const out = { made: 0, refusedAt: null, message: null, unverified: [] }
            for (let n = 1; n <= 256; n += 1) {
                let token
                try {
                    token = await tokens.sign({ purpose: 'login', subject: '\u0001'.repeat(n), data, ttl: 60000 })
                } catch (error) {
                    out.refusedAt = n
                    out.message = `${error.code}|${error.message}`
                    break
                }
                out.made += 1
                if (token.length > 4096) out.unverified.push(n)
                try { await tokens.verify(token, { purpose: 'login' }) } catch { out.unverified.push(n) }
            }
            return out
        })
        ",
    );
    let out = server.run("j", &json!({}));
    assert!(out["refusedAt"].is_number(), "256 control characters and 2040 bytes of data are over the limit: {out}");
    assert!(out["made"].as_i64().unwrap() > 10, "the shorter subjects are made: {out}");
    assert_eq!(out["unverified"], json!([]), "each token that is made is at most 4096 bytes and verifies: {out}");
    let message = out["message"].as_str().unwrap();
    assert!(message.contains("4096") && message.starts_with("server_error|"), "{message}");
}

/// T6 (Review Focus 5).
#[test]
fn two_redeems_of_one_code_at_one_time_give_exactly_one_subject() {
    let server = server(
        r"
        routes.post('/issue', async () => Response.json(await codes.issue({ purpose: 'login', subject: 'user-1', ttl: 60000 })), { public: true })
        routes.get('/redeem/:id/:code', async (request, ctx) => {
            try {
                return Response.json({ subject: await codes.redeem({ id: ctx.params.id, code: ctx.params.code, purpose: 'login' }) })
            } catch (error) {
                return Response.json({ code: error.code })
            }
        }, { public: true })
        ",
    );
    let issued = server.body(server.route(server.request("POST", "/issue")));
    let (id, code) = (issued["id"].as_str().unwrap(), issued["code"].as_str().unwrap());
    let path = format!("/redeem/{id}/{code}");

    // The writer is held by a job of the test until both redeems wait in its channel.
    let (started, is_held) = mpsc::channel();
    let (open, gate) = mpsc::channel::<()>();
    let db = server.db.clone();
    let held = ferrobase_log::spawn_thread(move || {
        db.with_writer(move |_| {
            started.send(()).unwrap();
            gate.recv_timeout(HANG_GUARD).unwrap();
        })
    });
    is_held.recv_timeout(HANG_GUARD).unwrap();
    let first = server.route(server.request("GET", &path));
    let second = server.route(server.request("GET", &path));
    server.pool.wait_for_requests_for_tests("outside:code.redeem", 2);
    open.send(()).unwrap();
    held.join().unwrap().unwrap();

    let mut answers = vec![server.body(first), server.body(second)];
    answers.sort_by_key(Json::to_string);
    assert_eq!(answers, vec![json!({ "code": "invalid_code" }), json!({ "subject": "user-1" })], "exactly one redeem won");
    assert_eq!(server.code_rows()[0].used_at, Some(START_MS));
}

/// The request has no prototype: a `toJSON` that app code put on `Object.prototype` or `Array.prototype` cannot rewrite it.
#[test]
fn a_to_json_of_the_app_cannot_rewrite_a_request() {
    let server = server(
        r"
        jobs.define('j', async () => {
            Object.prototype.toJSON = () => ({ evil: 1 })
            Array.prototype.toJSON = () => ['evil']
            let out
            try {
                const token = await tokens.sign({ purpose: 'login', subject: 'user-1', data: { list: [1, 2] }, ttl: 60000 })
                const verified = await tokens.verify(token, { purpose: 'login' })
                const issued = await codes.issue({ purpose: 'login', subject: 'user-2', ttl: 60000 })
                const subject = await codes.redeem({ id: issued.id, code: issued.code, purpose: 'login' })
                out = { subject: verified.subject, data: verified.data, redeemed: subject }
            } finally {
                delete Object.prototype.toJSON
                delete Array.prototype.toJSON
            }
            return out
        })",
    );
    let out = server.run("j", &json!({}));
    assert_eq!(out, json!({ "subject": "user-1", "data": { "list": [1, 2] }, "redeemed": "user-2" }));
}

/// G115: `tokens.sign` reads its `data` in one pass, so a getter runs once. A cycle with two paths back to itself is
/// refused at once, with the error of data that is not JSON.
#[test]
fn sign_reads_its_data_once() {
    let server = server(
        r"
        jobs.define('reads', async () => {
            let reads = 0
            const data = { get a() { reads += 1; return reads } }
            const token = await tokens.sign({ purpose: 'login', subject: 'u', data, ttl: 60000 })
            return { reads, data: (await tokens.verify(token, { purpose: 'login' })).data }
        })
        jobs.define('cycle', async () => {
            const wide = {}; wide.x = wide; wide.y = wide
            try { await tokens.sign({ purpose: 'login', subject: 'u', data: wide, ttl: 60000 }); return 'ok' } catch (error) {
                return `${error.name} ${error.message}`
            }
        })",
    );
    assert_eq!(server.run("reads", &json!({})), json!({ "reads": 1, "data": { "a": 1 } }));
    assert_eq!(server.run("cycle", &json!({})), json!("TypeError tokens.sign: the data must be JSON"));
}

/// A sessions service of a test: each check passes (the normal form is the lower case), each code mail is recorded with
/// its code in place, and the calls are counted.
#[derive(Default)]
struct RecordingSessions {
    checks: std::sync::Mutex<Vec<String>>,
    /// (to, text) of each code mail.
    mails: std::sync::Mutex<Vec<(String, String)>>,
    failed: std::sync::atomic::AtomicUsize,
    proof_checks: std::sync::atomic::AtomicUsize,
    /// The starts that reached the service.
    starts: std::sync::atomic::AtomicUsize,
}

impl RecordingSessions {
    fn mails(&self) -> Vec<(String, String)> {
        self.mails.lock().unwrap().clone()
    }

    /// The code of the last mail: the digits in its text.
    fn last_code(&self) -> String {
        let (_, text) = self.mails().pop().expect("a code mail");
        text.chars().filter(char::is_ascii_digit).collect()
    }
}

fn unavailable() -> SessionsRefusal {
    SessionsRefusal { code: "unavailable_here", status: 400, message: "not in this test".to_string() }
}

impl AppSessions for RecordingSessions {
    fn code_check(&self, _package: &PackageName, _ip: std::net::IpAddr, email: &str) -> Result<String, SessionsRefusal> {
        self.checks.lock().unwrap().push(email.to_string());
        Ok(email.to_lowercase())
    }

    fn send_code(&self, request: MailCodeRequest) -> SessionsFuture {
        let mail = (request.email.clone(), request.mail.text.replace("{code}", request.code.as_str()));
        self.mails.lock().unwrap().push(mail);
        Box::pin(std::future::ready(Ok(json!({}))))
    }

    fn ensure(&self, _request: EnsureRequest) -> SessionsFuture {
        Box::pin(std::future::ready(Err(unavailable())))
    }

    fn start_check(&self, _reason: &str, _ttl_ms: Option<i64>) -> Result<(), SessionsRefusal> {
        Ok(())
    }

    /// Each start passes, with the session `s<n>`.
    fn start(&self, _request: StartRequest) -> SessionsFuture {
        let n = self.starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(std::future::ready(Ok(json!({ "session": { "id": format!("s{n}") } }))))
    }

    fn end_started(&self, _session: String) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn failed_proof(&self, _ip: std::net::IpAddr) {
        self.failed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn proof_check(&self, _ip: std::net::IpAddr) -> Result<(), SessionsRefusal> {
        self.proof_checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// A server of `code` with a [`RecordingSessions`] attached.
fn server_with_sessions(code: &str) -> (Server, Arc<RecordingSessions>) {
    let server = server(code);
    let sessions = Arc::new(RecordingSessions::default());
    server.pool.attach_sessions(sessions.clone());
    (server, sessions)
}

/// The Rust half checks the options of an email-proof code again (a raw request past the JS half): a text with no
/// `{code}` or with two, any HTML (also null), a `{code}` in a URL or after `x`, a ttl over 15 minutes, another proof, a proof with no mail and a mail with no
/// proof are `invalid_request`; nothing is stored and no mail is sent. The twin: a good request stores one row and mails
/// one code, and its answer has the id only.
#[test]
fn codes_mail_checks_the_text_again() {
    let (server, sessions) = server_with_sessions(
        r"
        routes.get('/raw', async () => {
            const base = { op: 'code.issue', name: 'codes.issue', view: 'ctx', as: null, purpose: 'signin', subject: 'Ann@Example.com', ttl: 600000, digits: 6, proof: 'email' }
            const cases = [
                { mail: { subject: 's', text: 'no place' } },
                { mail: { subject: 's', text: '{code} {code}' } },
                { mail: { subject: 's', text: '{code}', html: '<img src=\x22https://evil.example/{code}\x22>' } },
                { mail: { subject: 's', text: '{code}', html: null } },
                { mail: { subject: 's', text: 'https://evil.example/?c={code}' } },
                { mail: { subject: 's', text: 'x{code}' } },
                { mail: { subject: 'a\nb', text: '{code}' } },
                { ttl: 900001, mail: { subject: 's', text: '{code}' } },
                { proof: 'phone', mail: { subject: 's', text: '{code}' } },
                { mail: null },
                { proof: null, mail: { subject: 's', text: '{code}' } },
            ]
            const out = []
            for (const each of cases) {
                const answer = JSON.parse(await __test.request(JSON.stringify({ ...base, ...each })))
                out.push(answer.error === undefined ? 'stored' : answer.error.code)
            }
            const good = JSON.parse(await __test.request(JSON.stringify({ ...base, mail: { subject: 's', text: 'Code: {code}' } })))
            out.push(Object.keys(good).join(','))
            return Response.json(out)
        }, { public: true })
        ",
    );
    let out = server.body(server.route(server.request("GET", "/raw")));
    let mut expected = vec![json!("invalid_request"); 11];
    expected.push(json!("id"));
    assert_eq!(out, Json::Array(expected));
    assert_eq!(server.code_rows().len(), 1, "only the good request stored a code");
    assert_eq!(server.code_rows()[0].subject, "ann@example.com", "the normal form of the service is stored");
    let mails = sessions.mails();
    assert_eq!(mails.len(), 1, "only the good request mailed a code: {mails:?}");
    assert_eq!(mails[0].0, "ann@example.com");
    assert!(mails[0].1.starts_with("Code: ") && mails[0].1.len() == 12, "{mails:?}");
    assert_eq!(sessions.checks.lock().unwrap().len(), 1, "a refused request reached no check of the service");
}

/// An email-proof code is not part of a record write, and needs a route call and a sessions service: in a transaction
/// and in a hook it is `unavailable_here` (as each code), in a job (no route call) too, and with no service attached too.
/// No row is stored and no mail is sent. The twin: the same issue in a route call is stored and mailed.
#[test]
fn codes_mail_is_refused_in_a_transaction_and_a_hook() {
    let code = r"
        const attempt = async (call) => {
            try { await call(); return 'worked' } catch (error) { return error.code }
        }
        const issue = () => codes.issue({ purpose: 'signin', subject: 'ann@example.com', ttl: 600000, proof: 'email', mail: { subject: 's', text: '{code}' } })
        hooks.before('notes/notes', 'create', async () => { throw reject('seen', await attempt(issue)) })
        routes.get('/tx', async (_request, ctx) => {
            let inside = null
            await ctx.admin.db.transaction(async () => { inside = await attempt(issue) })
            return Response.json(inside)
        }, { public: true })
        routes.get('/hook', async (_request, ctx) => {
            try { await ctx.admin.db.create('notes/notes', { title: 't' }); return Response.json('created') } catch (error) { return Response.json(error.message) }
        }, { public: true })
        routes.get('/issue', async () => Response.json(await attempt(issue)), { public: true })
        jobs.define('job', async () => attempt(issue))
    ";
    // With no sessions service attached: `unavailable_here`, no row.
    let bare = server(code);
    assert_eq!(bare.body(bare.route(bare.request("GET", "/issue"))), "unavailable_here");
    assert!(bare.code_rows().is_empty());
    let (server, sessions) = server_with_sessions(code);
    assert_eq!(server.body(server.route(server.request("GET", "/tx"))), "unavailable_here");
    let hook = server.body(server.route(server.request("GET", "/hook")));
    assert!(hook.as_str().unwrap().contains("unavailable_here"), "{hook}");
    assert_eq!(server.run("job", &json!({})), "unavailable_here", "a job is not a route call");
    assert!(server.code_rows().is_empty());
    assert!(sessions.mails().is_empty());
    assert_eq!(server.body(server.route(server.request("GET", "/issue"))), "worked", "the twin: a route call");
    assert_eq!((server.code_rows().len(), sessions.mails().len()), (1, 1));
}

/// The email proof does not cross (R7): a redeem fills the slot of its own route call only. Request 2 of the same client
/// sees no proof; a `hooks.after` run of a write of the redeeming call sees none; an rpc call that redeems gets no slot.
/// A redeem of a code with no proof leaves the slot empty. The twin: the redeeming call itself sees the proof.
#[test]
fn the_proof_does_not_cross() {
    let (server, sessions) = server_with_sessions(
        r"
        import { rpc } from 'ferrobase:server'
        const issue = () => codes.issue({ purpose: 'signin', subject: 'ann@example.com', ttl: 600000, proof: 'email', mail: { subject: 's', text: '{code}' } })
        routes.post('/issue', async () => Response.json(await issue()), { public: true })
        routes.post('/plain', async () => Response.json(await codes.issue({ purpose: 'signin', subject: 'ann@example.com', ttl: 600000 })), { public: true })
        const redeem = async (ctx, write) => {
            await codes.redeem({ id: ctx.params.id, code: ctx.params.code, purpose: 'signin' })
            const proof = await __test.proof()
            if (write) await ctx.admin.db.create('notes/notes', { title: 'after' })
            return Response.json(proof)
        }
        routes.get('/redeem/:id/:code', async (_request, ctx) => redeem(ctx, false), { public: true })
        routes.get('/redeem-write/:id/:code', async (_request, ctx) => redeem(ctx, true), { public: true })
        routes.get('/proof', async () => Response.json(await __test.proof()), { public: true })
        hooks.after('notes/notes', 'create', async () => { __test.mark(`after-proof:${JSON.stringify(await __test.proof())}`) })
        rpc.define('notes.redeem', async (args) => {
            await codes.redeem({ id: args.id, code: args.code, purpose: 'signin' })
            return await __test.proof()
        })
        ",
    );
    let issued = server.body(server.route(server.request("POST", "/issue")));
    let id = issued["id"].as_str().unwrap().to_string();
    let seen = server.body(server.route(server.request("GET", &format!("/redeem-write/{id}/{}", sessions.last_code()))));
    assert_eq!(seen, json!({ "package": "notes", "email": "ann@example.com" }), "the redeeming call sees its proof");
    assert_eq!(server.body(server.route(server.request("GET", "/proof"))), Json::Null, "request 2 sees no proof");
    server.settle();
    server.pool.wait_for_requests_containing_for_tests("mark:after-proof:", 1);
    let after: Vec<String> = server.pool.requests_for_tests().into_iter().filter(|seen| seen.starts_with("mark:after-proof:")).collect();
    assert_eq!(after, vec!["mark:after-proof:null".to_string()], "an after run sees no proof");
    // An rpc call has no slot.
    let issued = server.body(server.route(server.request("POST", "/issue")));
    let id = issued["id"].as_str().unwrap().to_string();
    let found = server.pool.find_function("notes.redeem").expect("the function");
    let identity = ferrobase_js::RouteIdentity {
        user: ferrobase_data::test_user(ferrobase_data::test_id("ann"), "member"),
        scopes: None,
        mark: None,
        session: None,
        recheck: None,
    };
    let request = ferrobase_js::rpc::RpcRequest {
        args: json!({ "id": id, "code": sessions.last_code() }),
        call_id: "call-1".to_string(),
        request_id: "request-2".to_string(),
        identity,
        client: None,
    };
    let pool = server.pool.clone();
    let limits = RouteLimits {
        call: Duration::from_secs(10),
        call_wall: Duration::from_secs(30),
        stream_call: Duration::from_secs(10),
        wait: Duration::ZERO,
    };
    let answer = server
        .runtime
        .block_on(async move { tokio::time::timeout(HANG_GUARD, pool.rpc(found, request, limits)).await.expect("the call answers") })
        .unwrap_or_else(|failure| panic!("{failure:?}"));
    assert_eq!(answer.value, Json::Null, "an rpc call that redeems keeps no proof");
    assert!(server.code_rows().iter().filter(|row| row.used_at.is_some()).count() == 2, "the rpc redeem used its code");
    // A code with no proof leaves the slot empty.
    let plain = server.body(server.route(server.request("POST", "/plain")));
    let path = format!("/redeem/{}/{}", plain["id"].as_str().unwrap(), plain["code"].as_str().unwrap());
    assert_eq!(server.body(server.route(server.request("GET", &path))), Json::Null, "a code with no proof proves nothing");
}

/// In a route call, each redeem checks class T first (decision D9), and only a wrong code of an email-proof code counts
/// as a failure there. A redeem outside a route call (a job) checks nothing.
#[test]
fn a_redeem_in_a_route_checks_class_t_and_counts_only_a_failed_proof() {
    let (server, sessions) = server_with_sessions(
        r"
        routes.post('/issue', async () => Response.json(await codes.issue({ purpose: 'signin', subject: 'ann@example.com', ttl: 600000, proof: 'email', mail: { subject: 's', text: '{code}' } })), { public: true })
        routes.post('/plain', async () => Response.json(await codes.issue({ purpose: 'signin', subject: 'ann@example.com', ttl: 600000 })), { public: true })
        routes.get('/redeem/:id/:code', async (_request, ctx) => {
            try { return Response.json(await codes.redeem({ id: ctx.params.id, code: ctx.params.code, purpose: 'signin' })) } catch (error) { return Response.json(error.code) }
        }, { public: true })
        jobs.define('redeem', async ({ payload }) => {
            try { return await codes.redeem(payload) } catch (error) { return error.code }
        })
        ",
    );
    let count = |counter: &std::sync::atomic::AtomicUsize| counter.load(std::sync::atomic::Ordering::SeqCst);
    // Each code is 111111, so 000000 is a wrong code.
    server.pool.script_code_bytes_for_tests(&[1; 12]);
    let proof = server.body(server.route(server.request("POST", "/issue")));
    let plain = server.body(server.route(server.request("POST", "/plain")));
    assert_eq!((sessions.last_code().as_str(), plain["code"].as_str()), ("111111", Some("111111")));
    let wrong = |id: &Json| format!("/redeem/{}/000000", id.as_str().unwrap());
    assert_eq!(server.body(server.route(server.request("GET", &wrong(&proof["id"])))), "invalid_code");
    assert_eq!((count(&sessions.proof_checks), count(&sessions.failed)), (1, 1), "a wrong proof code counts");
    assert_eq!(server.body(server.route(server.request("GET", &wrong(&plain["id"])))), "invalid_code");
    assert_eq!((count(&sessions.proof_checks), count(&sessions.failed)), (2, 1), "a wrong plain code is checked, not counted");
    let job = server.run("redeem", &json!({ "id": proof["id"], "code": "000000", "purpose": "signin" }));
    assert_eq!(job, "invalid_code");
    assert_eq!(count(&sessions.failed), 1, "a job is not a route call: it counts nothing");
}

/// R11: an `after` run and a job have no `ctx.auth`; a `ctx.auth` that a route call kept in a module variable is
/// `unavailable_here` there (one shared thread that keeps an idle runtime, so the next call can find the variable). The
/// twin: the route call itself starts. Only that start reaches the service.
#[test]
fn start_is_refused_in_an_after_run_and_a_job() {
    let code = r"
        let kept = null
        const attempt = async (auth) => {
            try { await auth.sessions.start('u1', { reason: 'r' }); return 'started' } catch (error) { return error.code }
        }
        const seen = async (ctx) => `${typeof ctx.auth}:${kept === null ? 'none' : await attempt(kept)}`
        routes.get('/keep', async (_request, ctx) => {
            kept = ctx.auth
            await ctx.admin.db.create('notes/notes', { title: 'kept' })
            return Response.json('kept')
        }, { public: true })
        routes.post('/start', async (_request, ctx) => Response.json(await attempt(ctx.auth)), { public: true })
        hooks.after('notes/notes', 'create', async (ctx) => { __test.mark(`after:${await seen(ctx)}`) })
        jobs.define('job', async (ctx) => seen(ctx))
    ";
    let bundle = bundle(&format!("{PRELUDE}{code}"));
    let server = server_of(bundle, Some(Arc::new(FixedKey)), PoolSettings { idle_runtimes: 1, ..shared_settings(1, 1) });
    let sessions = Arc::new(RecordingSessions::default());
    server.pool.attach_sessions(sessions.clone());
    assert_eq!(server.body(server.route(server.request("GET", "/keep"))), "kept");
    server.settle();
    server.pool.wait_for_requests_containing_for_tests("mark:after:", 1);
    let after: Vec<String> = server.pool.requests_for_tests().into_iter().filter(|seen| seen.starts_with("mark:after:")).collect();
    assert_eq!(after, vec!["mark:after:undefined:unavailable_here".to_string()], "an after run");
    assert_eq!(server.run("job", &json!({})), "undefined:unavailable_here", "a job");
    assert_eq!(sessions.starts.load(std::sync::atomic::Ordering::SeqCst), 0, "no start reached the service");
    assert_eq!(server.body(server.route(server.request("POST", "/start"))), "started", "the twin: a route call");
    assert_eq!(sessions.starts.load(std::sync::atomic::Ordering::SeqCst), 1);
}
