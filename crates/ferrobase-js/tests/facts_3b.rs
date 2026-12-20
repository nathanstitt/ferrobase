//! Facts of part 3b that its tasks depend on (docs/plans/2026-12-12-js-runtime-3b-facts.md, section 6).
//! An upgrade that changes one of them fails here.
use std::cell::RefCell;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use ferrobase_js::{DataViewGetters, js_bytes_to_vec};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use rquickjs::{ArrayBuffer, AsyncContext, AsyncRuntime, Context, Ctx, Function, Persistent, Promise, Runtime, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The time that a test waits for a local socket before it calls a hang.
const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(30);

fn on_one_thread<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(work)
}

/// Fact F46: the engine has `DOMException` and none of the other web globals.
#[test]
fn the_engine_has_none_of_the_web_globals() {
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    let names = [
        "structuredClone",
        "URL",
        "URLSearchParams",
        "Headers",
        "Request",
        "Response",
        "AbortController",
        "EventTarget",
        "ReadableStream",
        "Blob",
    ];
    let types: Vec<String> = context.with(|ctx| {
        let mut types: Vec<String> = names.iter().map(|name| ctx.eval(format!("typeof globalThis.{name}")).unwrap()).collect();
        // The result of the run: QuickJS-ng has `atob` and `btoa` (its base64 intrinsic), so F46 was false for these two.
        types.push(ctx.eval("typeof globalThis.DOMException").unwrap());
        types.push(ctx.eval("typeof globalThis.atob").unwrap());
        types.push(ctx.eval("typeof globalThis.btoa").unwrap());
        types
    });
    let mut expected = vec!["undefined".to_string(); names.len()];
    expected.extend(std::iter::repeat_n("function".to_string(), 3));
    assert_eq!(types, expected, "the typeof of {names:?}, and then of DOMException, atob and btoa");
}

/// The resolve function of each promise that `ask()` made, in the order of the calls.
type Asked = Rc<RefCell<Vec<Persistent<Function<'static>>>>>;

/// Sets the global `ask()`: it makes a promise, keeps its resolve function in `held`, and returns the promise.
fn set_ask<'js>(ctx: &Ctx<'js>, held: &Asked) {
    let held = held.clone();
    let ask = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> rquickjs::Result<Promise<'js>> {
        let (promise, resolve, _reject) = ctx.promise()?;
        held.borrow_mut().push(Persistent::save(&ctx, resolve));
        Ok(promise)
    })
    .unwrap();
    ctx.globals().set("ask", ask).unwrap();
}

/// Sets the global `make()`: it gives a new `ArrayBuffer` of three bytes that Rust made.
fn set_make<'js>(ctx: &Ctx<'js>) {
    let make = Function::new(ctx.clone(), |ctx: Ctx<'js>| ArrayBuffer::new_copy(ctx, [9u8, 8, 7])).unwrap();
    ctx.globals().set("make", make).unwrap();
}

/// Fact F47: Rust holds two resolve functions of one call, answers the second first, and each promise gets its own
/// answer.
#[test]
fn two_requests_of_one_call_resolve_out_of_order() {
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let asked = Asked::default();
        let held = asked.clone();
        context
            .with(|ctx| {
                set_ask(&ctx, &held);
                ctx.eval::<(), _>(
                    "globalThis.out = [];
                     ask().then((v) => out.push('first:' + v));
                     ask().then((v) => out.push('second:' + v));",
                )
                .unwrap();
            })
            .await;
        runtime.idle().await.unwrap();
        let mut resolves = asked.borrow_mut().drain(..).collect::<Vec<_>>();
        assert_eq!(resolves.len(), 2, "two requests are in flight at one time");
        let second = resolves.pop().unwrap();
        let first = resolves.pop().unwrap();
        for (resolve, answer) in [(second, "two"), (first, "one")] {
            context.with(|ctx| resolve.restore(&ctx).unwrap().call::<_, ()>((answer,)).unwrap()).await;
            runtime.idle().await.unwrap();
        }
        let out: Vec<String> = context.with(|ctx| ctx.eval("out").unwrap()).await;
        assert_eq!(out, ["second:two", "first:one"]);
    });
}

/// Fact F48 (ruling 38): a native function copies the bytes of a view into Rust with `js_bytes_to_vec`, and makes a
/// new `ArrayBuffer` from Rust bytes. `ArrayBuffer::new_copy` counts against the memory limit of the runtime;
/// `ArrayBuffer::new(Vec)` does not (its memory is the Vec's), so Rust gives bytes to JS only through `new_copy`.
#[test]
fn bytes_cross_a_native_function_and_count_against_the_limit() {
    const MIB: usize = 1 << 20;
    on_one_thread(async {
        let runtime = AsyncRuntime::new().unwrap();
        let context = AsyncContext::full(&runtime).await.unwrap();
        let (taken, made): (Vec<u8>, Vec<u8>) = context
            .with(|ctx| {
                ctx.globals().set("take", take_bytes(&ctx)).unwrap();
                set_make(&ctx);
                let taken = ctx.eval("take(new Uint8Array([0, 1, 2, 3, 4, 5]).subarray(2, 5))").unwrap();
                let made = ctx.eval("Array.from(new Uint8Array(make()))").unwrap();
                (taken, made)
            })
            .await;
        assert_eq!(taken, [2, 3, 4]);
        assert_eq!(made, [9, 8, 7]);
    });
    fn take_bytes<'js>(ctx: &Ctx<'js>) -> Function<'js> {
        // The getters are taken at each call, not kept in the closure: a JS value held by a function of the global object
        // is a cycle that the drop of the runtime finds. This script is not hostile.
        Function::new(ctx.clone(), |ctx: Ctx<'js>, view: Value<'js>| js_bytes_to_vec(&view, &DataViewGetters::capture(&ctx).unwrap()))
            .unwrap()
    }
    fn make<'js>(ctx: &Ctx<'js>, copy: bool, size: usize) -> rquickjs::Result<ArrayBuffer<'js>> {
        if copy { ArrayBuffer::new_copy(ctx.clone(), vec![7u8; size]) } else { ArrayBuffer::new(ctx.clone(), vec![7u8; size]) }
    }
    for copy in [true, false] {
        on_one_thread(async move {
            let runtime = AsyncRuntime::new().unwrap();
            runtime.set_memory_limit(16 * MIB).await;
            let context = AsyncContext::full(&runtime).await.unwrap();
            let second_fits = context
                .with(|ctx| {
                    let first = make(&ctx, copy, 10 * MIB).unwrap();
                    ctx.globals().set("first", first).unwrap();
                    let second = make(&ctx, copy, 10 * MIB);
                    if second.is_err() {
                        let _ = ctx.catch();
                    }
                    second.is_ok()
                })
                .await;
            assert_eq!(second_fits, !copy, "copy = {copy}: two 10 MiB buffers under a limit of 16 MiB");
        });
    }
}

/// Answers the first connection of `listener` with `answer`, after it read the head of the request.
async fn answer_once(listener: TcpListener, answer: &'static str) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut head = Vec::new();
    let mut block = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = socket.read(&mut block).await.unwrap();
        assert_ne!(read, 0, "the client closed before the end of its request head");
        head.extend_from_slice(&block[..read]);
    }
    socket.write_all(answer.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
}

/// A resolver that records each host name that it is asked, and answers one address.
struct Recording {
    asked: Arc<Mutex<Vec<String>>>,
    answer: IpAddr,
}

impl Resolve for Recording {
    fn resolve(&self, name: Name) -> Resolving {
        self.asked.lock().unwrap().push(name.as_str().to_string());
        let addresses: Addrs = Box::new(std::iter::once(SocketAddr::new(self.answer, 0)));
        Box::pin(std::future::ready(Ok(addresses)))
    }
}

/// Fact F49: the resolver decides each address of a host name; an IP literal does not reach it.
#[tokio::test]
async fn a_custom_resolver_decides_each_address_but_not_an_ip_literal() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let client = ferrobase_client_tls::builder()
        .unwrap()
        .dns_resolver(Arc::new(Recording { asked: asked.clone(), answer: "127.0.0.1".parse().unwrap() }))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let served = ferrobase_log::spawn(answer_once(listener, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n"));
    let by_name = tokio::time::timeout(HANG_GUARD, client.get(format!("http://example.invalid:{port}/")).send()).await.unwrap().unwrap();
    assert_eq!(by_name.status(), 204);
    assert_eq!(asked.lock().unwrap().as_slice(), ["example.invalid"]);
    served.await.unwrap();
    // A new listener on a new free port: no second bind of the same port, which another process could take between.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = ferrobase_log::spawn(answer_once(listener, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n"));
    tokio::time::timeout(HANG_GUARD, client.get(format!("http://127.0.0.1:{port}/")).send()).await.unwrap().unwrap();
    assert_eq!(asked.lock().unwrap().len(), 1, "an IP literal does not reach the resolver");
    served.await.unwrap();
}

/// Fact F50: with no redirect policy a 3xx answer comes back with its `Location` header (the listener answers once,
/// so a followed redirect would fail to connect).
#[tokio::test]
async fn with_no_redirect_policy_a_3xx_comes_back() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let client = ferrobase_client_tls::builder().unwrap().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let served =
        ferrobase_log::spawn(answer_once(listener, "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/next\r\nContent-Length: 0\r\n\r\n"));
    let answer = tokio::time::timeout(HANG_GUARD, client.get(format!("http://127.0.0.1:{port}/")).send()).await.unwrap().unwrap();
    assert_eq!(answer.status(), 302);
    assert_eq!(answer.headers().get("location").unwrap(), "http://127.0.0.1:1/next");
    served.await.unwrap();
}

/// Fact F51: the `url` crate gives the WHATWG result for 40 cases of the WHATWG URL test data.
#[test]
fn the_url_crate_gives_the_whatwg_result() {
    let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("fixtures/url_cases.json")).unwrap();
    assert_eq!(cases.len(), 40);
    let mut wrong = Vec::new();
    for case in &cases {
        let input = case["input"].as_str().unwrap();
        let source = case["source"].as_u64().unwrap();
        let parsed = match case["base"].as_str() {
            Some(base) => url::Url::parse(base).unwrap().join(input),
            None => url::Url::parse(input),
        };
        let got = parsed.as_ref().map(url::Url::as_str).ok();
        // The result of the run: the one case where the `url` crate differs. A host whose last label is an invalid
        // punycode label (`xn--pokxncvks`) after a run of numbers is a failure for the crate; the standard keeps it.
        let expected = if source == 4144 { None } else { case["href"].as_str() };
        if got != expected {
            wrong.push(format!("urltestdata line {source}: {input:?} gives {got:?}, the standard gives {expected:?}"));
        }
        assert!(case["href"].is_string() || case["failure"] == true, "line {source}: a case has an href or failure");
    }
    assert!(wrong.is_empty(), "{} of 40 cases differ:\n{}", wrong.len(), wrong.join("\n"));
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap()).collect()
}

/// The `dependencies` lines of the package `name` with `version` in the text of a `Cargo.lock`.
fn lock_dependencies(lock: &str, name: &str, version: &str) -> Vec<String> {
    let block = lock
        .split("[[package]]")
        .find(|block| block.contains(&format!("name = \"{name}\"")) && block.contains(&format!("version = \"{version}\"")))
        .unwrap_or_else(|| panic!("{name} {version} is in Cargo.lock"));
    block
        .lines()
        .filter(|line| line.starts_with(" \""))
        .map(|line| line.trim().trim_end_matches(',').trim_matches('"').to_string())
        .collect()
}

/// Fact F52: the crypto crates give the published vectors, and they depend on one `digest` major version.
#[test]
fn the_crypto_crates_give_the_published_vectors() {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use ed25519_dalek::{Signer, SigningKey, Verifier};
    use hmac::{Hmac, Mac};
    use sha1::Digest as _;

    // FIPS 180: SHA-256 and SHA-1 of "abc".
    assert_eq!(hex(&sha2::Sha256::digest(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(hex(&sha1::Sha1::digest(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
    // RFC 4231, test case 1.
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(&[0x0b; 20]).unwrap();
    mac.update(b"Hi There");
    assert_eq!(hex(&mac.finalize().into_bytes()), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
    // NIST SP 800-38D (the GCM spec), test cases 1 and 2: AES-128, a zero key and a zero IV.
    let cipher = aes_gcm::Aes128Gcm::new(&[0u8; 16].into());
    let nonce = [0u8; 12].into();
    let empty = cipher.encrypt(&nonce, Payload { msg: b"", aad: b"" }).unwrap();
    assert_eq!(hex(&empty), "58e2fccefa7e3061367f1d57a4e7455a");
    let one_block = cipher.encrypt(&nonce, Payload { msg: &[0u8; 16], aad: b"" }).unwrap();
    assert_eq!(hex(&one_block), "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf");
    assert_eq!(cipher.decrypt(&nonce, one_block.as_slice()).unwrap(), [0u8; 16]);
    // RFC 8032, section 7.1, test 1 (an empty message).
    let secret: [u8; 32] = unhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60").try_into().unwrap();
    let key = SigningKey::from_bytes(&secret);
    assert_eq!(hex(key.verifying_key().as_bytes()), "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    let signature = key.sign(b"");
    assert_eq!(
        hex(&signature.to_bytes()),
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    );
    key.verifying_key().verify(b"", &signature).unwrap();

    // One `digest` major version for the five crates (an axum dependency, `sha1` 0.10, keeps `digest` 0.10 in the lock).
    let lock = include_str!("../../../Cargo.lock");
    for (name, version) in [("hmac", "0.13.0"), ("sha1", "0.11.0"), ("sha2", "0.11.3"), ("ed25519-dalek", "3.0.0"), ("aes-gcm", "0.11.1")] {
        let dependencies = lock_dependencies(lock, name, version);
        assert!(!dependencies.iter().any(|d| d.starts_with("digest 0.10")), "{name} {version} uses digest 0.10: {dependencies:?}");
    }
}
