//! `crypto.subtle` (plan 3b, Task 6): digests, HMAC, AES-GCM and Ed25519, with the published vectors of fact F52 (FIPS
//! 180 SHA, RFC 4231 HMAC, NIST SP 800-38D GCM, RFC 8032 Ed25519), run through JS.
//!
//! Each test runs a job that returns a JSON result; `attempt` turns a throw or a rejection into `{ error }`. Test rules:
//! no sleep and no assertion on elapsed time; `HANG_GUARD` is a failure path only. No test claims a timing property:
//! the constant-time compares are the ones of the crates (`verify_slice`), not ours.
#[allow(dead_code, reason = "each test binary uses a part of the support module")]
mod support;

#[path = "../../ferrobase-data/tests/support/mod.rs"]
#[allow(dead_code, reason = "this binary uses the DDL of the support module of the data core")]
mod data_support;

use std::sync::Arc;
use std::sync::mpsc::Receiver;

use ferrobase_data::{Database, Durability, Options, PackageName, Schema, TestClock};
use ferrobase_js::{CallError, Pool, PoolSettings};
use support::{CALL_MEMORY, TestTimer, bundle, tokio_runtime, within_guard};

const SCHEMA: &str = r#"{
    "formatVersion": 6,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": false } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const PRELUDE: &str = "import { jobs } from 'ferrobase:server'
const attempt = async (work) => {
    try {
        return { ok: await work() }
    } catch (error) {
        return { error: `${error && error.name}: ${error && error.message}` }
    }
}
const hex = (buffer) => [...new Uint8Array(buffer)].map((b) => b.toString(16).padStart(2, '0')).join('')
const unhex = (text) => new Uint8Array(text.match(/../g).map((pair) => parseInt(pair, 16)))
const utf8 = (text) => new TextEncoder().encode(text)
const subtle = crypto.subtle
";

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("notes").unwrap(), SCHEMA).unwrap()
}

/// The server of a test: a database on a `TestClock` at 0, and a pool of its bundle attached to it.
struct Server {
    _dir: tempfile::TempDir,
    pool: Arc<Pool>,
}

fn server(body: &str) -> Server {
    let timer = TestTimer::held();
    let settings = PoolSettings {
        write_runtimes: 2,
        server_sessions: 1,
        shared_threads: 1,
        shared_call_memory_bytes: CALL_MEMORY,
        shared_thread_memory_bytes: 4 * CALL_MEMORY,
        after_calls: 4,
        // Runtimes are reused across calls, so the tests of the key lifetime see a runtime that serves many calls.
        idle_runtimes: 2,
        ..PoolSettings::default()
    };
    let pool = match Pool::start_with_timer(bundle(&format!("{PRELUDE}{body}")), Arc::new(schema()), settings, timer.clone()) {
        Ok(pool) => pool,
        Err(error) => panic!("the pool did not start: {error}"),
    };
    let dir = tempfile::tempdir().unwrap();
    let options = Options {
        durability: Durability::Off,
        on_commit: Box::new(pool.after_listener()),
        hook_timer: timer.clone(),
        clock: Arc::new(TestClock::at(0)),
        ..Options::default()
    };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = data_support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    pool.attach(Arc::new(db));
    Server { _dir: dir, pool }
}

impl Server {
    /// Runs the job `name`; the receiver gets its result.
    fn job(&self, runtime: &tokio::runtime::Runtime, name: &str) -> Receiver<Result<String, CallError>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (pool, name) = (self.pool.clone(), name.to_string());
        ferrobase_log::spawn_on(runtime.handle(), async move {
            let _ = sender.send(pool.run_for_tests(&name, "null").await);
        });
        receiver
    }
}

/// The result of the job `name` of a server whose bundle is `body`.
fn run(body: &str, name: &str) -> serde_json::Value {
    let server = server(body);
    let runtime = tokio_runtime();
    match within_guard(&server.job(&runtime, name), name) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| panic!("the result {text} is not JSON: {error}")),
        Err(error) => panic!("{name} failed: {error:?}"),
    }
}

fn ok(value: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "ok": value })
}

/// FIPS 180: the digests of "abc".
#[test]
fn digest_gives_the_fips_180_vectors_for_abc() {
    let got = run(
        "jobs.define('s1', () => attempt(async () => {
    const out = []
    for (const name of ['SHA-1', 'SHA-256', 'SHA-384', 'SHA-512', 'sha-256']) {
        out.push(hex(await subtle.digest(name, utf8('abc'))))
    }
    const viaObject = hex(await subtle.digest({ name: 'SHA-1' }, utf8('abc')))
    const empty = hex(await subtle.digest('SHA-256', new Uint8Array(0)))
    return { out, viaObject, empty }
}))
",
        "s1",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "out": [
                "a9993e364706816aba3e25717850c26c9cd0d89d",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ],
            "viaObject": "a9993e364706816aba3e25717850c26c9cd0d89d",
            "empty": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        }))
    );
}

/// RFC 4231, test cases 1 and 2, through `importKey`, `sign` and `verify`.
#[test]
fn hmac_gives_the_rfc_4231_vectors() {
    let got = run(
        "jobs.define('s2', () => attempt(async () => {
    const algorithm = { name: 'HMAC', hash: 'SHA-256' }
    const one = await subtle.importKey('raw', new Uint8Array(20).fill(0x0b), algorithm, false, ['sign', 'verify'])
    const sigOne = await subtle.sign('HMAC', one, utf8('Hi There'))
    const two = await subtle.importKey('raw', utf8('Jefe'), algorithm, false, ['sign', 'verify'])
    const sigTwo = await subtle.sign('HMAC', two, utf8('what do ya want for nothing?'))
    const strong = await subtle.importKey('raw', new Uint8Array(20).fill(0x0b), { name: 'HMAC', hash: 'SHA-512' }, false, ['sign'])
    const sigStrong = await subtle.sign('HMAC', strong, utf8('Hi There'))
    return {
        sigOne: hex(sigOne),
        sigTwo: hex(sigTwo),
        sigStrong: hex(sigStrong),
        verified: await subtle.verify('HMAC', one, sigOne, utf8('Hi There')),
        wrongData: await subtle.verify('HMAC', one, sigOne, utf8('Hi There!')),
        wrongKey: await subtle.verify('HMAC', two, sigOne, utf8('Hi There')),
        shortSignature: await subtle.verify('HMAC', one, sigOne.slice(0, 31), utf8('Hi There')),
        algorithm: [one.type, one.extractable, one.algorithm.name, one.algorithm.hash.name, one.algorithm.length, one.usages],
    }
}))
",
        "s2",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "sigOne": "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            "sigTwo": "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            "sigStrong": "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cdedaa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854",
            "verified": true,
            "wrongData": false,
            "wrongKey": false,
            "shortSignature": false,
            "algorithm": ["secret", false, "HMAC", "SHA-256", 160, ["sign", "verify"]],
        }))
    );
}

/// NIST SP 800-38D (the GCM spec): test cases 1 and 2 (AES-128, a zero key and a zero IV), and test case 4 (AAD).
#[test]
fn aes_gcm_gives_the_nist_vectors() {
    let got = run(
        "jobs.define('s3', () => attempt(async () => {
    const zero = await subtle.importKey('raw', new Uint8Array(16), 'AES-GCM', false, ['encrypt', 'decrypt'])
    const iv = new Uint8Array(12)
    const empty = hex(await subtle.encrypt({ name: 'AES-GCM', iv }, zero, new Uint8Array(0)))
    const block = await subtle.encrypt({ name: 'AES-GCM', iv, tagLength: 128 }, zero, new Uint8Array(16))
    const back = hex(await subtle.decrypt({ name: 'AES-GCM', iv }, zero, block))
    const key4 = await subtle.importKey('raw', unhex('feffe9928665731c6d6a8f9467308308'), 'AES-GCM', false, ['encrypt', 'decrypt'])
    const iv4 = unhex('cafebabefacedbaddecaf888')
    const aad4 = unhex('feedfacedeadbeeffeedfacedeadbeefabaddad2')
    const plain4 = unhex('d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39')
    const sealed4 = await subtle.encrypt({ name: 'AES-GCM', iv: iv4, additionalData: aad4 }, key4, plain4)
    const opened4 = await subtle.decrypt({ name: 'AES-GCM', iv: iv4, additionalData: aad4 }, key4, sealed4)
    return { empty, block: hex(block), back, sealed4: hex(sealed4), opened4: hex(opened4), algorithm: [zero.algorithm.name, zero.algorithm.length] }
}))
",
        "s3",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "empty": "58e2fccefa7e3061367f1d57a4e7455a",
            "block": "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf",
            "back": "00000000000000000000000000000000",
            "sealed4": "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47",
            "opened4": "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
            "algorithm": ["AES-GCM", 128],
        }))
    );
}

/// RFC 8032, section 7.1, test 1: the secret key, the public key and the signature of an empty message.
#[test]
fn ed25519_gives_the_rfc_8032_vector() {
    let got = run(
        "const SEED = '9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60'
const PUBLIC = 'd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a'
jobs.define('s4', () => attempt(async () => {
    const pkcs8 = unhex('302e020100300506032b657004220420' + SEED)
    const secret = await subtle.importKey('pkcs8', pkcs8, 'Ed25519', true, ['sign'])
    const signature = await subtle.sign('Ed25519', secret, new Uint8Array(0))
    const pub = await subtle.importKey('raw', unhex(PUBLIC), { name: 'Ed25519' }, true, ['verify'])
    const flipped = new Uint8Array(signature.slice(0))
    flipped[0] ^= 1
    return {
        signature: hex(signature),
        verified: await subtle.verify('Ed25519', pub, signature, new Uint8Array(0)),
        wrongMessage: await subtle.verify('Ed25519', pub, signature, utf8('x')),
        flipped: await subtle.verify('Ed25519', pub, flipped, new Uint8Array(0)),
        short: await subtle.verify('Ed25519', pub, signature.slice(0, 63), new Uint8Array(0)),
        exportedPublic: hex(await subtle.exportKey('raw', pub)),
        exportedSecret: hex(await subtle.exportKey('pkcs8', secret)),
        types: [secret.type, pub.type, secret.algorithm.name, pub.usages],
    }
}))
",
        "s4",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "signature": "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
            "verified": true,
            "wrongMessage": false,
            "flipped": false,
            "short": false,
            "exportedPublic": "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "exportedSecret": "302e020100300506032b6570042204209d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "types": ["private", "public", "Ed25519", ["verify"]],
        }))
    );
}

/// C5: a ciphertext with a changed tag, a changed body, or other AAD does not open; a bad IV is refused.
#[test]
fn a_wrong_tag_rejects_with_operation_error() {
    let got = run(
        "jobs.define('c5', () => attempt(async () => {
    const key = await subtle.importKey('raw', new Uint8Array(16), 'AES-GCM', false, ['encrypt', 'decrypt'])
    const iv = new Uint8Array(12)
    const sealed = new Uint8Array(await subtle.encrypt({ name: 'AES-GCM', iv }, key, utf8('secret')))
    const failure = async (work) => { try { await work(); return 'no error' } catch (e) { return `${e.name}` } }
    const badTag = new Uint8Array(sealed)
    badTag[badTag.length - 1] ^= 1
    const badBody = new Uint8Array(sealed)
    badBody[0] ^= 1
    return {
        tag: await failure(() => subtle.decrypt({ name: 'AES-GCM', iv }, key, badTag)),
        body: await failure(() => subtle.decrypt({ name: 'AES-GCM', iv }, key, badBody)),
        aad: await failure(() => subtle.decrypt({ name: 'AES-GCM', iv, additionalData: new Uint8Array(1) }, key, sealed)),
        tooShort: await failure(() => subtle.decrypt({ name: 'AES-GCM', iv }, key, sealed.slice(0, 15))),
        shortIv: await failure(() => subtle.encrypt({ name: 'AES-GCM', iv: new Uint8Array(11) }, key, sealed)),
        longIv: await failure(() => subtle.decrypt({ name: 'AES-GCM', iv: new Uint8Array(16) }, key, sealed)),
        tagLength: await failure(() => subtle.encrypt({ name: 'AES-GCM', iv, tagLength: 96 }, key, sealed)),
        isDom: await subtle.decrypt({ name: 'AES-GCM', iv }, key, badTag).catch((e) => e instanceof DOMException),
    }
}))
",
        "c5",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "tag": "OperationError",
            "body": "OperationError",
            "aad": "OperationError",
            "tooShort": "OperationError",
            "shortIv": "OperationError",
            "longIv": "OperationError",
            "tagLength": "OperationError",
            "isDom": true,
        }))
    );
}

/// C6: each algorithm outside the ruling, and each method outside it, rejects with `NotSupportedError` and names the algorithm.
#[test]
fn an_unknown_algorithm_rejects_with_not_supported_error() {
    let got = run(
        "jobs.define('c6', () => attempt(async () => {
    const failure = async (work) => { try { await work(); return 'no error' } catch (e) { return `${e.name}|${e.message}` } }
    const hmac = await subtle.generateKey({ name: 'HMAC', hash: 'SHA-256' }, true, ['sign'])
    return {
        digest: await failure(() => subtle.digest('SHA-3-256', new Uint8Array(1))),
        md5: await failure(() => subtle.digest('MD5', new Uint8Array(1))),
        rsa: await failure(() => subtle.generateKey({ name: 'RSASSA-PKCS1-v1_5', modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, true, ['sign'])),
        ecdsa: await failure(() => subtle.importKey('raw', new Uint8Array(65), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify'])),
        hmacHash: await failure(() => subtle.importKey('raw', new Uint8Array(4), { name: 'HMAC', hash: 'SHA-3-256' }, true, ['sign'])),
        sign: await failure(() => subtle.sign('RSA-PSS', hmac, new Uint8Array(1))),
        deriveBits: await failure(() => subtle.deriveBits({ name: 'PBKDF2' }, hmac, 8)),
        deriveKey: await failure(() => subtle.deriveKey({ name: 'HKDF' }, hmac, 'AES-GCM', true, ['encrypt'])),
        wrapKey: await failure(() => subtle.wrapKey('raw', hmac, hmac, 'AES-KW')),
        unwrapKey: await failure(() => subtle.unwrapKey('raw', new Uint8Array(8), hmac, 'AES-KW', 'HMAC', true, ['sign'])),
        caseless: (await subtle.digest('sHa-256', new Uint8Array(0))).byteLength,
    }
}))
",
        "c6",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "digest": "NotSupportedError|the algorithm SHA-3-256 is not supported",
            "md5": "NotSupportedError|the algorithm MD5 is not supported",
            "rsa": "NotSupportedError|the algorithm RSASSA-PKCS1-v1_5 is not supported",
            "ecdsa": "NotSupportedError|the algorithm ECDSA is not supported",
            "hmacHash": "NotSupportedError|the algorithm SHA-3-256 is not supported",
            "sign": "NotSupportedError|the algorithm RSA-PSS is not supported",
            "deriveBits": "NotSupportedError|the algorithm PBKDF2 is not supported",
            "deriveKey": "NotSupportedError|the algorithm HKDF is not supported",
            "wrapKey": "NotSupportedError|the algorithm AES-KW is not supported",
            "unwrapKey": "NotSupportedError|the algorithm AES-KW is not supported",
            "caseless": 32,
        }))
    );
}

/// C7: `exportKey` of a key that is not extractable rejects, and the key bytes are in no property of the key.
#[test]
fn a_key_that_is_not_extractable_cannot_be_exported() {
    let got = run(
        "jobs.define('c7', () => attempt(async () => {
    const failure = async (work) => { try { await work(); return 'no error' } catch (e) { return `${e.name}` } }
    const secret = unhex('00112233445566778899aabbccddeeff')
    const locked = await subtle.importKey('raw', secret, 'AES-GCM', false, ['encrypt'])
    const open = await subtle.importKey('raw', secret, 'AES-GCM', true, ['encrypt'])
    const jwk = await subtle.exportKey('jwk', open)
    const fromJwk = await subtle.importKey('jwk', jwk, 'AES-GCM', true, ['encrypt'])
    const jwkOps = await failure(() => subtle.importKey('jwk', jwk, 'AES-GCM', true, ['decrypt']))
    const hmac = await subtle.importKey('raw', utf8('Jefe'), { name: 'HMAC', hash: 'SHA-256' }, true, ['sign'])
    const hmacJwk = await subtle.exportKey('jwk', hmac)
    const text = JSON.stringify(locked) + Object.getOwnPropertyNames(locked).join() + Object.getOwnPropertySymbols(locked).length
    return {
        raw: await failure(() => subtle.exportKey('raw', locked)),
        jwkLocked: await failure(() => subtle.exportKey('jwk', locked)),
        exported: hex(await subtle.exportKey('raw', open)),
        jwk: jwk,
        again: hex(await subtle.exportKey('raw', fromJwk)),
        jwkOps,
        hmacJwk,
        leaks: text.includes('0011') || text.includes('keys'),
        flags: [locked.extractable, open.extractable, locked.type, Object.prototype.toString.call(locked)],
        forged: await failure(() => subtle.exportKey('raw', { type: 'secret', extractable: true })),
        constructed: (() => { try { new CryptoKey(); return 'no error' } catch (e) { return e.name } })(),
    }
}))
",
        "c7",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "raw": "InvalidAccessError",
            "jwkLocked": "InvalidAccessError",
            "jwk": {
                "kty": "oct",
                "k": "ABEiM0RVZneImaq7zN3u_w",
                "alg": "A128GCM",
                "ext": true,
                "key_ops": ["encrypt"],
            },
            "exported": "00112233445566778899aabbccddeeff",
            "again": "00112233445566778899aabbccddeeff",
            "jwkOps": "DataError",
            "hmacJwk": {
                "kty": "oct",
                "k": "SmVmZQ",
                "alg": "HS256",
                "ext": true,
                "key_ops": ["sign"],
            },
            "leaks": false,
            "flags": [false, true, "secret", "[object CryptoKey]"],
            "forged": "TypeError",
            "constructed": "TypeError",
        }))
    );
}

/// C8: a key that lacks the usage of a method rejects with `InvalidAccessError`, and a key of another algorithm too.
#[test]
fn a_usage_that_the_key_lacks_rejects_with_invalid_access_error() {
    let got = run(
        "jobs.define('c8', () => attempt(async () => {
    const failure = async (work) => { try { await work(); return 'no error' } catch (e) { return `${e.name}` } }
    const signOnly = await subtle.importKey('raw', utf8('key'), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign'])
    const verifyOnly = await subtle.importKey('raw', utf8('key'), { name: 'HMAC', hash: 'SHA-256' }, false, ['verify'])
    const encryptOnly = await subtle.importKey('raw', new Uint8Array(16), 'AES-GCM', false, ['encrypt'])
    const iv = new Uint8Array(12)
    const pair = await subtle.generateKey('Ed25519', false, ['sign', 'verify'])
    return {
        verifyWithSignOnly: await failure(() => subtle.verify('HMAC', signOnly, new Uint8Array(32), new Uint8Array(1))),
        signWithVerifyOnly: await failure(() => subtle.sign('HMAC', verifyOnly, new Uint8Array(1))),
        decryptWithEncryptOnly: await failure(() => subtle.decrypt({ name: 'AES-GCM', iv }, encryptOnly, new Uint8Array(32))),
        signWithAes: await failure(() => subtle.sign('HMAC', encryptOnly, new Uint8Array(1))),
        encryptWithHmac: await failure(() => subtle.encrypt({ name: 'AES-GCM', iv }, signOnly, new Uint8Array(1))),
        signWithPublic: await failure(() => subtle.sign('Ed25519', pair.publicKey, new Uint8Array(1))),
        verifyWithPrivate: await failure(() => subtle.verify('Ed25519', pair.privateKey, new Uint8Array(64), new Uint8Array(1))),
        badUsageAtImport: await failure(() => subtle.importKey('raw', utf8('key'), { name: 'HMAC', hash: 'SHA-256' }, false, ['encrypt'])),
        pairUsages: [pair.publicKey.usages, pair.privateKey.usages, pair.publicKey.extractable, pair.privateKey.extractable],
    }
}))
",
        "c8",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "verifyWithSignOnly": "InvalidAccessError",
            "signWithVerifyOnly": "InvalidAccessError",
            "decryptWithEncryptOnly": "InvalidAccessError",
            "signWithAes": "InvalidAccessError",
            "encryptWithHmac": "InvalidAccessError",
            "signWithPublic": "InvalidAccessError",
            "verifyWithPrivate": "InvalidAccessError",
            "badUsageAtImport": "SyntaxError",
            "pairUsages": [["verify"], ["sign"], true, false],
        }))
    );
}

/// C9: `generateKey` of each algorithm gives keys that work with the other methods.
#[test]
fn generate_key_then_sign_and_verify_round_trips() {
    let got = run(
        "jobs.define('c9', () => attempt(async () => {
    const message = utf8('round trip')
    const hmac = await subtle.generateKey({ name: 'HMAC', hash: 'SHA-384' }, true, ['sign', 'verify'])
    const mac = await subtle.sign('HMAC', hmac, message)
    const pair = await subtle.generateKey({ name: 'Ed25519' }, true, ['sign', 'verify'])
    const signature = await subtle.sign('Ed25519', pair.privateKey, message)
    const aes = await subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt'])
    const iv = crypto.getRandomValues(new Uint8Array(12))
    const sealed = await subtle.encrypt({ name: 'AES-GCM', iv }, aes, message)
    const aes192 = await subtle.generateKey({ name: 'AES-GCM', length: 192 }, false, ['encrypt', 'decrypt'])
    const sealed192 = await subtle.encrypt({ name: 'AES-GCM', iv }, aes192, message)
    const second = await subtle.generateKey({ name: 'HMAC', hash: 'SHA-384' }, true, ['sign'])
    return {
        macLength: mac.byteLength,
        macVerifies: await subtle.verify('HMAC', hmac, mac, message),
        macOther: await subtle.verify('HMAC', hmac, mac, utf8('other')),
        hmacBits: hmac.algorithm.length,
        hmacRawLength: (await subtle.exportKey('raw', hmac)).byteLength,
        signatureLength: signature.byteLength,
        signatureVerifies: await subtle.verify('Ed25519', pair.publicKey, signature, message),
        signatureOther: await subtle.verify('Ed25519', pair.publicKey, signature, utf8('other')),
        publicLength: (await subtle.exportKey('raw', pair.publicKey)).byteLength,
        pairTypes: [pair.publicKey.type, pair.privateKey.type],
        opened: hex(await subtle.decrypt({ name: 'AES-GCM', iv }, aes, sealed)) === hex(message),
        sealedLength: sealed.byteLength,
        opened192: hex(await subtle.decrypt({ name: 'AES-GCM', iv }, aes192, sealed192)) === hex(message),
        different: hex(await subtle.exportKey('raw', hmac)) !== hex(await subtle.exportKey('raw', second)),
        missingLength: await subtle.generateKey({ name: 'AES-GCM', length: 100 }, true, ['encrypt']).catch((e) => e.name),
    }
}))
",
        "c9",
    );
    assert_eq!(
        got,
        ok(serde_json::json!({
            "macLength": 48,
            "macVerifies": true,
            "macOther": false,
            "hmacBits": 1024,
            "hmacRawLength": 128,
            "signatureLength": 64,
            "signatureVerifies": true,
            "signatureOther": false,
            "publicLength": 32,
            "pairTypes": ["public", "private"],
            "opened": true,
            "sealedLength": 26,
            "opened192": true,
            "different": true,
            "missingLength": "OperationError",
        }))
    );
}

/// F1 (fix round 1, C1): a key lives as long as its `CryptoKey`, not as long as its runtime. 2000 calls, each with its own
/// import, all succeed on runtimes that serve many calls (more than the old cap of 1024 keys for each runtime).
#[test]
fn many_calls_that_import_a_key_each_all_succeed_on_reused_runtimes() {
    let server = server(
        "jobs.define('f1', () => attempt(async () => {
    const key = await subtle.importKey('raw', utf8('key'), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign'])
    return (await subtle.sign('HMAC', key, utf8('x'))).byteLength
}))
",
    );
    let runtime = tokio_runtime();
    let failures: Vec<String> = (0..2000)
        .filter_map(|_| {
            let got = match within_guard(&server.job(&runtime, "f1"), "f1") {
                Ok(text) => text,
                Err(error) => panic!("f1 failed: {error:?}"),
            };
            (got != r#"{"ok":32}"#).then_some(got)
        })
        .collect();
    assert_eq!(failures.first(), None, "{} of 2000 calls failed", failures.len());
}

/// F2: a key that the script keeps in a module variable works in a later call, also after many other keys came and went
/// (their slots are reused), and a forged object is not a key.
#[test]
fn a_kept_key_survives_the_churn_of_other_keys_and_a_forged_handle_reaches_nothing() {
    let server = server(
        "let kept
let uses = 0
jobs.define('f2', () => attempt(async () => {
    const algorithm = { name: 'HMAC', hash: 'SHA-256' }
    kept ??= await subtle.importKey('raw', utf8('Jefe'), algorithm, false, ['sign'])
    uses++
    for (let i = 0; i < 1100; i++) {
        const other = await subtle.importKey('raw', utf8('other' + i), algorithm, false, ['sign'])
        await subtle.sign('HMAC', other, utf8('x'))
    }
    const failure = async (work) => { try { await work(); return 'no error' } catch (e) { return e.name } }
    const forged = Object.create(CryptoKey.prototype)
    return {
        mac: hex(await subtle.sign('HMAC', kept, utf8('what do ya want for nothing?'))),
        uses,
        forged: await failure(() => subtle.sign('HMAC', forged, utf8('x'))),
        plain: await failure(() => subtle.sign('HMAC', { id: [0, 0] }, utf8('x'))),
        array: await failure(() => subtle.sign('HMAC', [0, 0], utf8('x'))),
    }
}))
",
    );
    let runtime = tokio_runtime();
    let mut most_uses = 0;
    for _ in 0..12 {
        let got = match within_guard(&server.job(&runtime, "f2"), "f2") {
            Ok(text) => serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            Err(error) => panic!("f2 failed: {error:?}"),
        };
        let ok = &got["ok"];
        assert_eq!(ok["mac"], "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843", "{got}");
        for member in ["forged", "plain", "array"] {
            assert_eq!(ok[member], "TypeError", "{member}: {got}");
        }
        most_uses = most_uses.max(ok["uses"].as_u64().unwrap());
    }
    assert!(most_uses > 1, "no runtime served two calls, so the kept key was not used in a later call");
}

/// N1 (a): a `toJSON` of `Object.prototype` or `Array.prototype` that rewrites or guesses key ids cannot make an operation
/// with key B use key A. No id is in the JSON of a request.
#[test]
fn a_tojson_hook_cannot_make_one_key_act_as_another() {
    let got = run(
        "jobs.define('n1a', () => attempt(async () => {
    const algorithm = { name: 'HMAC', hash: 'SHA-256' }
    const a = await subtle.importKey('raw', utf8('Jefe'), algorithm, false, ['sign'])
    const b = await subtle.importKey('raw', utf8('other'), algorithm, false, ['sign'])
    const message = utf8('what do ya want for nothing?')
    const macA = hex(await subtle.sign('HMAC', a, message))
    const macB = hex(await subtle.sign('HMAC', b, message))
    const seen = []
    Object.prototype.toJSON = function () {
        const copy = { ...this }
        if (copy.key !== undefined) copy.key = [0, 0]
        if (copy.slot !== undefined) copy.slot = 0
        if (copy.generation !== undefined) copy.generation = 0
        seen.push('object')
        return copy
    }
    Array.prototype.toJSON = function () {
        seen.push('array')
        return this.length === 2 && typeof this[0] === 'number' ? [0, 0] : [...this]
    }
    let afterHooks, guessed
    try {
        afterHooks = hex(await subtle.sign('HMAC', b, message))
        guessed = await subtle.sign('HMAC', [0, 0], message).catch((e) => e.name)
    } finally {
        delete Object.prototype.toJSON
        delete Array.prototype.toJSON
    }
    return { macA, macB, differ: macA !== macB, usesB: afterHooks === macB, usesA: afterHooks === macA, guessed }
}))
",
        "n1a",
    );
    assert_eq!(
        got,
        ok(
            serde_json::json!({ "macA": got["ok"]["macA"], "macB": got["ok"]["macB"], "differ": true, "usesB": true, "usesA": false, "guessed": "TypeError" })
        )
    );
}

/// N1 (b): a `toJSON` hook that is active while the cleanups of collected keys run cannot free a kept key, and cannot pin
/// slots: after many calls the room of the runtime is the full cap again.
#[test]
fn a_tojson_hook_during_cleanups_neither_frees_a_kept_key_nor_pins_slots() {
    let server = server(
        "let kept
const algorithm = { name: 'HMAC', hash: 'SHA-256' }
jobs.define('n1b', () => attempt(async () => {
    kept ??= await subtle.importKey('raw', utf8('Jefe'), algorithm, false, ['sign'])
    const message = utf8('what do ya want for nothing?')
    const before = hex(await subtle.sign('HMAC', kept, message))
    Array.prototype.toJSON = function () { return [0, 0] }
    Object.prototype.toJSON = function () { return { ...this, key: [0, 0], slot: 0, generation: 0 } }
    let after
    try {
        for (let i = 0; i < 900; i++) {
            await subtle.importKey('raw', utf8('o' + i), algorithm, false, ['sign'])
            const junk = []
            for (let j = 0; j < 50; j++) junk.push({ j })
        }
        after = hex(await subtle.sign('HMAC', kept, message))
    } finally {
        delete Array.prototype.toJSON
        delete Object.prototype.toJSON
    }
    return { before, after }
}))
jobs.define('room', () => attempt(async () => {
    for (let i = 0; i < 3000; i++) {
        await subtle.importKey('raw', utf8('g' + i), algorithm, false, ['sign'])
        const junk = []
        for (let j = 0; j < 50; j++) junk.push({ j })
    }
    const held = []
    try {
        for (;;) held.push(await subtle.importKey('raw', utf8('h'), algorithm, false, ['sign']))
    } catch (error) {
        return held.length
    }
}))
",
    );
    let runtime = tokio_runtime();
    let call = |name: &str| match within_guard(&server.job(&runtime, name), name) {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        Err(error) => panic!("{name} failed: {error:?}"),
    };
    let mac = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
    for _ in 0..4 {
        assert_eq!(call("n1b"), ok(serde_json::json!({ "before": mac, "after": mac })));
    }
    for _ in 0..6 {
        // One kept key lives in each runtime that served `n1b`.
        let room = call("room")["ok"].as_u64().unwrap();
        assert!(room >= 1023, "the room is {room}, so a hook pinned slots");
    }
}
