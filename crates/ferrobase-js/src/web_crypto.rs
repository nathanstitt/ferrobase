//! `crypto.subtle` of server code (plan 3b, Task 6): the key table of a runtime and the one native `subtle(op, json, view)`
//! behind `web/subtle.js`.
//!
//! The key material stays here. A `CryptoKey` of JS holds the id of an entry of the [`KeyTable`] of its runtime, and the
//! bytes go out only through `exportKey` of an extractable key. Each rule of the standard (the algorithm, the usages, the
//! extractable flag) is checked here, so a JS object that server code forges cannot skip one.
//!
//! The life of a key is the life of its `CryptoKey`: `subtle.js` registers each `CryptoKey` in a `FinalizationRegistry`,
//! and its cleanup calls the operation `release`, which frees the slot and zeroizes the bytes. An id is `[slot,
//! generation]`: a slot that is free again has a new generation, so a stale id never reaches another key. (An rquickjs
//! `#[class]` that owns the key would need the `unsafe impl JsLifetime` of its derive, which ruling 38 does not allow.)
//!
//! The algorithms are the ones of ruling 16: SHA-1, SHA-256, SHA-384 and SHA-512 digests, HMAC, AES-GCM (128, 192 and 256
//! bits, a 12-byte IV, a 128-bit tag) and Ed25519. Each other algorithm is a `NotSupportedError`. The compare of an HMAC
//! and the check of a GCM tag are the constant-time ones of `hmac` (`verify_slice`) and `aes-gcm`; this module compares no
//! MAC itself.

use aes_gcm::aead::consts::U12;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Aes256Gcm, AesGcm};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Digest;
use zeroize::{Zeroize, Zeroizing};

/// The most live keys that one runtime holds (a key that its `CryptoKey` no longer holds is freed, so it does not count).
const MAX_KEYS: usize = 1024;
/// The most bytes of live key material that one runtime holds, all keys together. The memory limit of the call does not
/// see the table, so this bounds it.
const MAX_KEY_BYTES: usize = 4 * 1024 * 1024;
/// The longest key that `generateKey` makes, in bytes.
const MAX_GENERATED_BYTES: usize = 64 * 1024;
/// The length of a GCM tag, in bytes.
const TAG_BYTES: usize = 16;
/// The bytes in front of the 32-byte seed of an Ed25519 key in PKCS #8 (RFC 8410): `SEQUENCE { INTEGER 0, SEQUENCE {
/// OID 1.3.101.112 }, OCTET STRING { OCTET STRING (32) } }`.
const ED25519_PKCS8_PREFIX: [u8; 16] = [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];

type Aes192Gcm = AesGcm<aes_gcm::aes::Aes192, U12>;

/// The error of an operation: the name of a `DOMException` (or `TypeError`) and its message.
#[derive(Debug)]
pub(crate) struct Fail {
    name: &'static str,
    message: String,
}

type Outcome<T> = Result<T, Fail>;

fn fail<T>(name: &'static str, message: impl Into<String>) -> Outcome<T> {
    Err(Fail { name, message: message.into() })
}

fn not_supported<T>(algorithm: &str) -> Outcome<T> {
    fail("NotSupportedError", format!("the algorithm {algorithm} is not supported"))
}

/// The hash of a digest or of an HMAC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    /// The hash that `name` names, without regard to case.
    fn parse(name: &str) -> Outcome<Hash> {
        match name.to_ascii_lowercase().as_str() {
            "sha-1" => Ok(Hash::Sha1),
            "sha-256" => Ok(Hash::Sha256),
            "sha-384" => Ok(Hash::Sha384),
            "sha-512" => Ok(Hash::Sha512),
            _ => not_supported(name),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Hash::Sha1 => "SHA-1",
            Hash::Sha256 => "SHA-256",
            Hash::Sha384 => "SHA-384",
            Hash::Sha512 => "SHA-512",
        }
    }

    /// The name of the HMAC in the `alg` of a JWK.
    fn jwk_name(self) -> &'static str {
        match self {
            Hash::Sha1 => "HS1",
            Hash::Sha256 => "HS256",
            Hash::Sha384 => "HS384",
            Hash::Sha512 => "HS512",
        }
    }

    /// The block of the hash, in bits: the default length of an HMAC key.
    fn block_bits(self) -> usize {
        match self {
            Hash::Sha1 | Hash::Sha256 => 512,
            Hash::Sha384 | Hash::Sha512 => 1024,
        }
    }

    /// The digest of `data`, taken in steps with `check` before each one (`in_steps`).
    fn digest(self, data: &[u8], check: &mut dyn FnMut() -> bool) -> Outcome<Vec<u8>> {
        macro_rules! with {
            ($hash:ty) => {{
                let mut hasher = <$hash>::new();
                in_steps(data, check, |piece| hasher.update(piece))?;
                Ok(hasher.finalize().to_vec())
            }};
        }
        match self {
            Hash::Sha1 => with!(sha1::Sha1),
            Hash::Sha256 => with!(sha2::Sha256),
            Hash::Sha384 => with!(sha2::Sha384),
            Hash::Sha512 => with!(sha2::Sha512),
        }
    }

    /// The HMAC of `data`, or its check against `expected`. `verify_slice` is the constant-time compare of `hmac`. The
    /// data is taken in steps with `check` before each one (`in_steps`).
    fn hmac(self, secret: &[u8], data: &[u8], expected: Option<&[u8]>, check: &mut dyn FnMut() -> bool) -> Outcome<Vec<u8>> {
        macro_rules! with {
            ($hash:ty) => {{
                let mut mac = <Hmac<$hash> as KeyInit>::new_from_slice(secret)
                    .map_err(|_| Fail { name: "OperationError", message: "the HMAC key is not valid".to_string() })?;
                in_steps(data, check, |piece| mac.update(piece))?;
                match expected {
                    None => Ok(mac.finalize().into_bytes().to_vec()),
                    Some(tag) => Ok(vec![u8::from(mac.verify_slice(tag).is_ok())]),
                }
            }};
        }
        match self {
            Hash::Sha1 => with!(sha1::Sha1),
            Hash::Sha256 => with!(sha2::Sha256),
            Hash::Sha384 => with!(sha2::Sha384),
            Hash::Sha512 => with!(sha2::Sha512),
        }
    }
}

/// The bytes of one step of a digest or an HMAC, between two checks of the budget of the call (G137).
const HASH_STEP_BYTES: usize = 1 << 20;

/// Gives `data` to `update` in pieces of at most `HASH_STEP_BYTES`. `check` runs before each piece; true says that a
/// limit of the call is past, and the operation fails with no result.
fn in_steps(data: &[u8], check: &mut dyn FnMut() -> bool, mut update: impl FnMut(&[u8])) -> Outcome<()> {
    for piece in data.chunks(HASH_STEP_BYTES) {
        if check() {
            return fail("OperationError", "interrupted");
        }
        update(piece);
    }
    Ok(())
}

/// The algorithms with keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Algorithm {
    Hmac,
    AesGcm,
    Ed25519,
}

impl Algorithm {
    /// The algorithm that `name` names, without regard to case.
    fn parse(name: &str) -> Outcome<Algorithm> {
        match name.to_ascii_lowercase().as_str() {
            "hmac" => Ok(Algorithm::Hmac),
            "aes-gcm" => Ok(Algorithm::AesGcm),
            "ed25519" => Ok(Algorithm::Ed25519),
            _ => not_supported(name),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Algorithm::Hmac => "HMAC",
            Algorithm::AesGcm => "AES-GCM",
            Algorithm::Ed25519 => "Ed25519",
        }
    }
}

/// The key material of one entry.
enum Material {
    Hmac { hash: Hash, secret: Vec<u8> },
    Aes { secret: Vec<u8> },
    Ed25519Private { seed: [u8; 32] },
    Ed25519Public { point: [u8; 32] },
}

impl Material {
    fn algorithm(&self) -> Algorithm {
        match self {
            Material::Hmac { .. } => Algorithm::Hmac,
            Material::Aes { .. } => Algorithm::AesGcm,
            Material::Ed25519Private { .. } | Material::Ed25519Public { .. } => Algorithm::Ed25519,
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Material::Hmac { .. } | Material::Aes { .. } => "secret",
            Material::Ed25519Private { .. } => "private",
            Material::Ed25519Public { .. } => "public",
        }
    }

    /// The usages that a key of this material can have.
    fn allowed_usages(&self) -> &'static [&'static str] {
        match self {
            Material::Hmac { .. } => &["sign", "verify"],
            Material::Aes { .. } => &["encrypt", "decrypt"],
            Material::Ed25519Private { .. } => &["sign"],
            Material::Ed25519Public { .. } => &["verify"],
        }
    }

    /// The bytes that the table counts for this entry.
    fn size(&self) -> usize {
        match self {
            Material::Hmac { secret, .. } | Material::Aes { secret } => secret.len(),
            Material::Ed25519Private { .. } | Material::Ed25519Public { .. } => 32,
        }
    }

    /// The `algorithm` member of the `CryptoKey`.
    fn algorithm_json(&self) -> Value {
        match self {
            Material::Hmac { hash, secret } => json!({ "name": "HMAC", "hash": { "name": hash.name() }, "length": secret.len() * 8 }),
            Material::Aes { secret } => json!({ "name": "AES-GCM", "length": secret.len() * 8 }),
            Material::Ed25519Private { .. } | Material::Ed25519Public { .. } => json!({ "name": "Ed25519" }),
        }
    }
}

struct Key {
    material: Material,
    extractable: bool,
    usages: Vec<String>,
}

/// The bytes of a key are overwritten when its entry is freed or the runtime is dropped.
impl Drop for Material {
    fn drop(&mut self) {
        match self {
            Material::Hmac { secret, .. } | Material::Aes { secret } => secret.zeroize(),
            Material::Ed25519Private { seed } => seed.zeroize(),
            Material::Ed25519Public { .. } => {}
        }
    }
}

/// The id of a key: its slot and its generation. They come as two number arguments of the native, never inside the JSON of
/// a request, which a `toJSON` of the app could rewrite.
pub(crate) type KeyId = (usize, u32);

/// One entry of the table. `generation` goes up each time that the entry is freed.
#[derive(Default)]
struct Slot {
    generation: u32,
    key: Option<Key>,
}

/// The live keys of one runtime, by `[slot, generation]`.
#[derive(Default)]
pub(crate) struct KeyTable {
    slots: Vec<Slot>,
    /// The slots that are free and may be used again.
    free: Vec<usize>,
    live: usize,
    bytes: usize,
}

impl KeyTable {
    /// True when `count` more keys of `bytes` bytes together fit.
    fn has_room(&self, count: usize, bytes: usize) -> bool {
        self.live + count <= MAX_KEYS && self.bytes + bytes <= MAX_KEY_BYTES
    }

    /// Adds a key; gives its descriptor for `CryptoKey`.
    fn insert(&mut self, material: Material, extractable: bool, usages: Vec<String>) -> Outcome<Value> {
        let size = material.size();
        if !self.has_room(1, size) {
            return fail("OperationError", "this runtime holds too many live keys");
        }
        let slot = self.free.pop().unwrap_or_else(|| {
            self.slots.push(Slot::default());
            self.slots.len() - 1
        });
        let entry = &mut self.slots[slot];
        let descriptor = json!({
            "slot": slot,
            "generation": entry.generation,
            "type": material.type_name(),
            "extractable": extractable,
            "algorithm": material.algorithm_json(),
            "usages": usages,
        });
        entry.key = Some(Key { material, extractable, usages });
        self.live += 1;
        self.bytes += size;
        Ok(descriptor)
    }

    /// Frees the key of the id `[slot, generation]` and zeroizes it. An id that is stale or was never given does nothing.
    fn release(&mut self, id: KeyId) {
        let Some(slot) = self.slots.get_mut(id.0).filter(|slot| slot.generation == id.1) else {
            return;
        };
        let Some(key) = slot.key.take() else {
            return;
        };
        self.live -= 1;
        self.bytes -= key.material.size();
        // A slot whose generation cannot go up again is retired, so that no id of it can ever match a new key.
        if let Some(next) = slot.generation.checked_add(1) {
            slot.generation = next;
            self.free.push(id.0);
        }
    }

    /// The key of `id`. A missing, stale or forged id is a `TypeError`.
    fn lookup(&self, id: Option<KeyId>) -> Outcome<&Key> {
        id.and_then(|(slot, generation)| self.slots.get(slot).filter(|slot| slot.generation == generation))
            .and_then(|slot| slot.key.as_ref())
            .ok_or_else(|| Fail { name: "TypeError", message: "the key is not a CryptoKey of this runtime".to_string() })
    }

    /// The key that the request names, when it is of `algorithm` and has `usage`. A key of another algorithm, or without
    /// the usage, is an `InvalidAccessError`.
    fn key_for(&self, id: Option<KeyId>, algorithm: Algorithm, usage: &str) -> Outcome<&Key> {
        let key = self.lookup(id)?;
        if key.material.algorithm() != algorithm {
            return fail("InvalidAccessError", format!("the key is not a {} key", algorithm.name()));
        }
        if !key.usages.iter().any(|have| have == usage) {
            return fail("InvalidAccessError", format!("the key does not allow {usage}"));
        }
        Ok(key)
    }
}

/// What an operation gives back: a JSON object (with `"ok": true`) and, for some, bytes.
pub(crate) struct Reply {
    pub(crate) json: Value,
    pub(crate) bytes: Option<Vec<u8>>,
}

impl Reply {
    fn json(fields: Value) -> Reply {
        let mut json = fields;
        if let Some(object) = json.as_object_mut() {
            object.insert("ok".to_string(), Value::Bool(true));
        }
        Reply { json, bytes: None }
    }

    fn bytes(bytes: Vec<u8>) -> Reply {
        Reply { json: json!({ "ok": true }), bytes: Some(bytes) }
    }
}

/// The text of the answer that a failure makes.
pub(crate) fn failure_json(failure: &Fail) -> Value {
    json!({ "ok": false, "error": failure.name, "message": failure.message })
}

/// A parsed request whose strings are overwritten when it is dropped: a JWK request holds the key text `k`.
pub(crate) struct Request(Value);

impl Request {
    /// Parses the JSON text of a request. The text is overwritten when `json` is dropped.
    pub(crate) fn parse(json: &zeroize::Zeroizing<String>) -> Result<Request, serde_json::Error> {
        ferrobase_json::from_str(json).map(Request)
    }
}

impl std::ops::Deref for Request {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.0
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Overwrites each string of `value`.
fn wipe(value: &mut Value) {
    match value {
        Value::String(text) => text.zeroize(),
        Value::Array(items) => items.iter_mut().for_each(wipe),
        Value::Object(members) => members.values_mut().for_each(wipe),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Runs the operation `op` of `crypto.subtle`. `request` is the JSON of the JS side, `id` the key that it names (two
/// number arguments, outside the JSON) and `data` its one byte buffer. `check` runs at each step of a digest or an HMAC;
/// true says that a limit of the call is past.
pub(crate) fn run(
    table: &mut KeyTable,
    op: &str,
    request: &Value,
    id: Option<KeyId>,
    data: &[u8],
    check: &mut dyn FnMut() -> bool,
) -> Result<Reply, Fail> {
    match op {
        "digest" => digest(request, data, check),
        "importKey" => import_key(table, request, data),
        "exportKey" => export_key(table, request, id),
        "generateKey" => generate_key(table, request),
        "sign" => sign(table, request, id, data, check),
        "verify" => verify(table, request, id, data, check),
        "encrypt" => encrypt(table, request, id, data, true),
        "decrypt" => encrypt(table, request, id, data, false),
        "release" => release(table, id),
        _ => fail("NotSupportedError", format!("the operation {op} is not supported")),
    }
}

/// The text member `name` of `value`.
fn text<'a>(value: &'a Value, name: &str) -> Outcome<&'a str> {
    value.get(name).and_then(Value::as_str).ok_or_else(|| Fail { name: "TypeError", message: format!("{name} is missing") })
}

/// The algorithm of the request (`alg.name`).
fn requested_algorithm(request: &Value) -> Outcome<(Algorithm, &Value)> {
    let alg = request.get("alg").ok_or_else(|| Fail { name: "TypeError", message: "the algorithm is missing".to_string() })?;
    Ok((Algorithm::parse(text(alg, "name")?)?, alg))
}

/// The hash member of an HMAC algorithm.
fn requested_hash(alg: &Value) -> Outcome<Hash> {
    Hash::parse(text(alg, "hash")?)
}

/// The names in a comma-separated text member (`usages`, `key_ops`): the JS side sends no array.
fn names(member: Option<&Value>) -> impl Iterator<Item = &str> {
    member.and_then(Value::as_str).into_iter().flat_map(|text| text.split(',')).filter(|name| !name.is_empty())
}

/// The usages of the request, checked against `allowed`: an unknown one is a `SyntaxError`. Each appears once.
fn requested_usages(request: &Value, allowed: &[&str]) -> Outcome<Vec<String>> {
    let mut usages: Vec<String> = Vec::new();
    for usage in names(request.get("usages")) {
        if !allowed.contains(&usage) {
            return fail("SyntaxError", format!("the usage {usage} is not allowed for this key"));
        }
        if !usages.iter().any(|have| have == usage) {
            usages.push(usage.to_string());
        }
    }
    Ok(usages)
}

fn digest(request: &Value, data: &[u8], check: &mut dyn FnMut() -> bool) -> Outcome<Reply> {
    let hash = Hash::parse(text(request.get("alg").unwrap_or(&Value::Null), "name")?)?;
    Ok(Reply::bytes(hash.digest(data, check)?))
}

/// Random bytes for a key (`subtle.generateKey`) from the operating system. This holds also in a seeded pool, by design:
/// the streams of a seed are public, and a key protects data.
fn random(count: usize) -> Outcome<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(vec![0_u8; count]);
    getrandom::fill(&mut bytes).map_err(|error| Fail { name: "OperationError", message: error.to_string() })?;
    Ok(bytes)
}

fn seed_of(bytes: &[u8]) -> Outcome<[u8; 32]> {
    bytes.try_into().map_err(|_| Fail { name: "DataError", message: "an Ed25519 key has 32 bytes".to_string() })
}

/// The public point of an Ed25519 private key.
fn point_of(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

/// The material of an HMAC or AES key from its bytes; `length` is the `length` member of the algorithm, if it has one.
fn secret_material(algorithm: Algorithm, alg: &Value, mut secret: Zeroizing<Vec<u8>>) -> Outcome<Material> {
    if secret.is_empty() {
        return fail("DataError", "a key has at least one byte");
    }
    match algorithm {
        Algorithm::Hmac => {
            let declared = alg.get("length").filter(|length| !length.is_null());
            if declared.is_some_and(|length| length.as_u64().and_then(|bits| usize::try_from(bits).ok()) != Some(secret.len() * 8)) {
                return fail("DataError", "the length of the HMAC key does not match its data");
            }
            Ok(Material::Hmac { hash: requested_hash(alg)?, secret: std::mem::take(&mut *secret) })
        }
        Algorithm::AesGcm => {
            if ![16, 24, 32].contains(&secret.len()) {
                return fail("DataError", "an AES key has 128, 192 or 256 bits");
            }
            Ok(Material::Aes { secret: std::mem::take(&mut *secret) })
        }
        Algorithm::Ed25519 => not_supported("Ed25519 with a secret key"),
    }
}

fn import_key(table: &mut KeyTable, request: &Value, data: &[u8]) -> Outcome<Reply> {
    let (algorithm, alg) = requested_algorithm(request)?;
    let format = text(request, "format")?;
    let extractable = request.get("extractable").and_then(Value::as_bool).unwrap_or(false);
    let material = match (algorithm, format) {
        (Algorithm::Hmac | Algorithm::AesGcm, "raw") => secret_material(algorithm, alg, Zeroizing::new(data.to_vec()))?,
        (Algorithm::Hmac | Algorithm::AesGcm, "jwk") => {
            let (secret, ops) = jwk_secret(request, algorithm, alg, extractable)?;
            let material = secret_material(algorithm, alg, secret)?;
            let usages = requested_usages(request, material.allowed_usages())?;
            if ops.is_some_and(|ops| usages.iter().any(|usage| !ops.contains(usage))) {
                return fail("DataError", "the key_ops of the JWK do not allow the usages");
            }
            return finish_import(table, material, extractable, usages);
        }
        (Algorithm::Ed25519, "raw") => {
            let point = seed_of(data)?;
            if VerifyingKey::from_bytes(&point).is_err() {
                return fail("DataError", "the bytes are not an Ed25519 public key");
            }
            Material::Ed25519Public { point }
        }
        (Algorithm::Ed25519, "pkcs8") => match data.strip_prefix(&ED25519_PKCS8_PREFIX[..]) {
            Some(seed) => Material::Ed25519Private { seed: seed_of(seed)? },
            None => return fail("DataError", "the bytes are not a PKCS #8 Ed25519 private key"),
        },
        _ => return fail("NotSupportedError", format!("the format {format} is not supported for {}", algorithm.name())),
    };
    let usages = requested_usages(request, material.allowed_usages())?;
    finish_import(table, material, extractable, usages)
}

/// The end of an import: a key that can sign or decrypt (any secret or private key) needs a usage.
fn finish_import(table: &mut KeyTable, material: Material, extractable: bool, usages: Vec<String>) -> Outcome<Reply> {
    if usages.is_empty() && material.type_name() != "public" {
        return fail("SyntaxError", "a secret or private key needs at least one usage");
    }
    Ok(Reply::json(json!({ "key": table.insert(material, extractable, usages)? })))
}

/// The key bytes and the `key_ops` (if the JWK has them) of a JWK.
type JwkSecret = (Zeroizing<Vec<u8>>, Option<Vec<String>>);

/// The key bytes and the `key_ops` of a JWK, after the checks of the standard.
fn jwk_secret(request: &Value, algorithm: Algorithm, alg: &Value, extractable: bool) -> Outcome<JwkSecret> {
    let data_error = |message: &str| Fail { name: "DataError", message: message.to_string() };
    let jwk = request.get("jwk").filter(|jwk| jwk.is_object()).ok_or_else(|| data_error("the JWK is not an object"))?;
    if jwk.get("kty").and_then(Value::as_str) != Some("oct") {
        return Err(data_error("the kty of the JWK is not oct"));
    }
    let secret =
        jwk.get("k").and_then(Value::as_str).and_then(base64url_decode).ok_or_else(|| data_error("the k of the JWK is not base64url"))?;
    if let Some(declared) = jwk.get("alg") {
        let wanted = match algorithm {
            Algorithm::Hmac => requested_hash(alg)?.jwk_name().to_string(),
            _ => format!("A{}GCM", secret.len() * 8),
        };
        if declared.as_str() != Some(wanted.as_str()) {
            return Err(data_error("the alg of the JWK does not match the algorithm"));
        }
    }
    let wanted_use = if algorithm == Algorithm::Hmac { "sig" } else { "enc" };
    if jwk.get("use").is_some_and(|usage| usage.as_str() != Some(wanted_use)) {
        return Err(data_error("the use of the JWK does not match the algorithm"));
    }
    if extractable && jwk.get("ext").is_some_and(|ext| ext.as_bool() == Some(false)) {
        return Err(data_error("the JWK says ext false but the key is to be extractable"));
    }
    let ops = jwk.get("key_ops").filter(|ops| ops.is_string()).map(|ops| names(Some(ops)).map(str::to_string).collect());
    Ok((secret, ops))
}

fn export_key(table: &KeyTable, request: &Value, id: Option<KeyId>) -> Outcome<Reply> {
    let format = text(request, "format")?;
    let key = table.lookup(id)?;
    if !key.extractable {
        return fail("InvalidAccessError", "the key is not extractable");
    }
    match (&key.material, format) {
        (Material::Hmac { secret, .. } | Material::Aes { secret }, "raw") => Ok(Reply::bytes(secret.clone())),
        (Material::Hmac { hash, secret }, "jwk") => Ok(Reply::json(jwk_json(secret, hash.jwk_name(), key))),
        (Material::Aes { secret }, "jwk") => Ok(Reply::json(jwk_json(secret, &format!("A{}GCM", secret.len() * 8), key))),
        (Material::Ed25519Public { point }, "raw") => Ok(Reply::bytes(point.to_vec())),
        (Material::Ed25519Private { seed }, "pkcs8") => Ok(Reply::bytes([&ED25519_PKCS8_PREFIX[..], &seed[..]].concat())),
        (material, _) => {
            fail("NotSupportedError", format!("the format {format} is not supported for a {} key", material.algorithm().name()))
        }
    }
}

/// Frees the key of a `CryptoKey` that JS collected. It never fails: a stale id does nothing.
fn release(table: &mut KeyTable, id: Option<KeyId>) -> Outcome<Reply> {
    if let Some(id) = id {
        table.release(id);
    }
    Ok(Reply::json(json!({})))
}

fn jwk_json(secret: &[u8], alg: &str, key: &Key) -> Value {
    json!({ "jwk": { "kty": "oct", "k": base64url_encode(secret), "alg": alg, "ext": key.extractable, "key_ops": key.usages } })
}

fn generate_key(table: &mut KeyTable, request: &Value) -> Outcome<Reply> {
    let (algorithm, alg) = requested_algorithm(request)?;
    let extractable = request.get("extractable").and_then(Value::as_bool).unwrap_or(false);
    match algorithm {
        Algorithm::Hmac => {
            let hash = requested_hash(alg)?;
            let bits = match alg.get("length").filter(|length| !length.is_null()) {
                None => hash.block_bits(),
                Some(length) => length.as_u64().and_then(|bits| usize::try_from(bits).ok()).filter(|bits| *bits > 0).ok_or_else(|| {
                    Fail { name: "OperationError", message: "the length of an HMAC key is a positive number of bits".to_string() }
                })?,
            };
            if bits % 8 != 0 || bits / 8 > MAX_GENERATED_BYTES {
                return fail("OperationError", "the length of an HMAC key is a whole number of bytes, at most 64 KiB");
            }
            let material = Material::Hmac { hash, secret: std::mem::take(&mut *random(bits / 8)?) };
            let usages = requested_usages(request, material.allowed_usages())?;
            finish_import(table, material, extractable, usages)
        }
        Algorithm::AesGcm => {
            let bits = alg.get("length").and_then(Value::as_u64).filter(|bits| [128, 192, 256].contains(bits));
            let Some(bits) = bits else {
                return fail("OperationError", "the length of an AES key is 128, 192 or 256 bits");
            };
            let material = Material::Aes { secret: std::mem::take(&mut *random(usize::try_from(bits / 8).unwrap_or(32))?) };
            let usages = requested_usages(request, material.allowed_usages())?;
            finish_import(table, material, extractable, usages)
        }
        Algorithm::Ed25519 => {
            let usages = requested_usages(request, &["sign", "verify"])?;
            let seed = Zeroizing::new(seed_of(&random(32)?)?);
            let private_usages: Vec<String> = usages.iter().filter(|usage| *usage == "sign").cloned().collect();
            let public_usages: Vec<String> = usages.iter().filter(|usage| *usage == "verify").cloned().collect();
            if private_usages.is_empty() {
                return fail("SyntaxError", "an Ed25519 key pair needs the usage sign");
            }
            // Both keys or none: a private key whose public key did not fit would stay with no `CryptoKey` to free it.
            if !table.has_room(2, 64) {
                return fail("OperationError", "this runtime holds too many live keys");
            }
            let private = table.insert(Material::Ed25519Private { seed: *seed }, extractable, private_usages)?;
            let public = table.insert(Material::Ed25519Public { point: point_of(&seed) }, true, public_usages)?;
            Ok(Reply::json(json!({ "keyPair": { "publicKey": public, "privateKey": private } })))
        }
    }
}

fn sign(table: &KeyTable, request: &Value, id: Option<KeyId>, data: &[u8], check: &mut dyn FnMut() -> bool) -> Outcome<Reply> {
    let (algorithm, _) = requested_algorithm(request)?;
    let key = table.key_for(id, algorithm, "sign")?;
    match &key.material {
        Material::Hmac { hash, secret } => Ok(Reply::bytes(hash.hmac(secret, data, None, check)?)),
        Material::Ed25519Private { seed } => Ok(Reply::bytes(SigningKey::from_bytes(seed).sign(data).to_bytes().to_vec())),
        _ => not_supported(algorithm.name()),
    }
}

/// `data` is the signature (`siglen` bytes) and then the message.
fn verify(table: &KeyTable, request: &Value, id: Option<KeyId>, data: &[u8], check: &mut dyn FnMut() -> bool) -> Outcome<Reply> {
    let (algorithm, _) = requested_algorithm(request)?;
    let key = table.key_for(id, algorithm, "verify")?;
    let split = request.get("siglen").and_then(Value::as_u64).and_then(|len| usize::try_from(len).ok()).filter(|len| *len <= data.len());
    let Some(split) = split else {
        return fail("TypeError", "siglen is not the length of a part of the data");
    };
    let (signature, message) = data.split_at(split);
    let valid = match &key.material {
        Material::Hmac { hash, secret } => hash.hmac(secret, message, Some(signature), check)?.first() == Some(&1),
        Material::Ed25519Public { point } => match (VerifyingKey::from_bytes(point), Signature::from_slice(signature)) {
            (Ok(public), Ok(signature)) => public.verify_strict(message, &signature).is_ok(),
            _ => false,
        },
        _ => return not_supported(algorithm.name()),
    };
    Ok(Reply::json(json!({ "result": valid })))
}

/// AES-GCM `encrypt` and `decrypt`. `data` is the IV (`ivlen` bytes), the additional data (`aadlen` bytes) and the text.
fn encrypt(table: &KeyTable, request: &Value, id: Option<KeyId>, data: &[u8], sealing: bool) -> Outcome<Reply> {
    let (algorithm, alg) = requested_algorithm(request)?;
    let key = table.key_for(id, algorithm, if sealing { "encrypt" } else { "decrypt" })?;
    let Material::Aes { secret } = &key.material else {
        return not_supported(algorithm.name());
    };
    let length = |name: &str| request.get(name).and_then(Value::as_u64).and_then(|len| usize::try_from(len).ok());
    let (Some(iv_len), Some(aad_len)) = (length("ivlen"), length("aadlen")) else {
        return fail("TypeError", "ivlen and aadlen are missing");
    };
    if iv_len.checked_add(aad_len).is_none_or(|head| head > data.len()) {
        return fail("TypeError", "ivlen and aadlen are longer than the data");
    }
    let (iv, rest) = data.split_at(iv_len);
    let (aad, message) = rest.split_at(aad_len);
    let iv: [u8; 12] = iv.try_into().map_err(|_| Fail { name: "OperationError", message: "the iv of AES-GCM has 12 bytes".to_string() })?;
    if alg.get("tagLength").filter(|tag| !tag.is_null()).is_some_and(|tag| tag.as_u64() != Some(128)) {
        return fail("OperationError", "the tagLength of AES-GCM is 128");
    }
    if !sealing && message.len() < TAG_BYTES {
        return fail("OperationError", "the data is shorter than the tag");
    }
    let payload = Payload { msg: message, aad };
    macro_rules! with {
        ($cipher:ty) => {{
            let cipher = <$cipher>::new_from_slice(secret)
                .map_err(|_| Fail { name: "OperationError", message: "the AES key is not valid".to_string() })?;
            let nonce = iv.into();
            let result = if sealing { cipher.encrypt(&nonce, payload) } else { cipher.decrypt(&nonce, payload) };
            result.map_err(|_| Fail {
                name: "OperationError",
                message: if sealing { "the encryption failed" } else { "the decryption failed: the tag does not match" }.to_string(),
            })?
        }};
    }
    let out = match secret.len() {
        16 => with!(Aes128Gcm),
        24 => with!(Aes192Gcm),
        _ => with!(Aes256Gcm),
    };
    Ok(Reply::bytes(out))
}

const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url without padding (RFC 7515, section 2).
fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let bits = chunk.iter().enumerate().fold(0_u32, |bits, (index, byte)| bits | (u32::from(*byte) << (16 - 8 * index)));
        let symbols = chunk.len() + 1;
        for index in 0..symbols {
            out.push(char::from(BASE64URL[((bits >> (18 - 6 * index)) & 63) as usize]));
        }
    }
    out
}

/// The bytes of base64url text without padding; `None` for any other text.
fn base64url_decode(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    if text.len() % 4 == 1 {
        return None;
    }
    // The text is a key, so the bytes are overwritten also when the text is refused halfway.
    let mut out = Zeroizing::new(Vec::with_capacity(text.len() / 4 * 3 + 2));
    let (mut bits, mut count) = (0_u32, 0_u32);
    for byte in text.bytes() {
        let value = BASE64URL.iter().position(|symbol| *symbol == byte)?;
        bits = (bits << 6) | u32::try_from(value).ok()?;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).ok()?);
        }
    }
    // The bits that are left are zero in canonical text.
    (bits & ((1 << count) - 1) == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::{KeyId, KeyTable, MAX_KEYS, Material, Request, base64url_decode, base64url_encode, wipe};
    use serde_json::{Value, json};
    use zeroize::Zeroizing;

    fn aes(table: &mut KeyTable) -> KeyId {
        let usages = vec!["encrypt".to_string()];
        let descriptor = table.insert(Material::Aes { secret: vec![7; 16] }, false, usages).unwrap();
        (usize::try_from(descriptor["slot"].as_u64().unwrap()).unwrap(), u32::try_from(descriptor["generation"].as_u64().unwrap()).unwrap())
    }

    /// A freed slot is used again with a new generation: the old id reaches nothing, also not the new key.
    #[test]
    fn a_stale_id_never_reaches_the_key_that_reuses_its_slot() {
        let mut table = KeyTable::default();
        let old = aes(&mut table);
        assert!(table.lookup(Some(old)).is_ok());
        table.release(old);
        assert!(table.lookup(Some(old)).is_err());
        let new = aes(&mut table);
        assert_eq!(new, (0, 1));
        assert!(table.lookup(Some(old)).is_err());
        assert!(table.lookup(Some(new)).is_ok());
        table.release(old);
        assert!(table.lookup(Some(new)).is_ok(), "a release with a stale id freed a live key");
        for forged in [None, Some((5, 0)), Some((0, 7)), Some((usize::MAX, 0))] {
            assert!(table.lookup(forged).is_err(), "{forged:?}");
        }
    }

    /// N3: the strings of a request (a JWK has the key text `k`) are overwritten, nested ones too.
    #[test]
    fn wipe_overwrites_each_string_of_a_request() {
        let mut value = json!({ "jwk": { "k": "c2VjcmV0", "ops": "sign" }, "list": ["a", { "b": "c" }], "n": 1 });
        wipe(&mut value);
        assert_eq!(value, json!({ "jwk": { "k": "", "ops": "" }, "list": ["", { "b": "" }], "n": 1 }));
        let json = Zeroizing::new(r#"{"k":"abc"}"#.to_string());
        let request = Request::parse(&json).unwrap();
        assert_eq!(request["k"], Value::String("abc".into()));
    }

    /// The cap counts live keys: freed keys make room.
    #[test]
    fn freed_keys_make_room_under_the_cap() {
        let mut table = KeyTable::default();
        for _ in 0..MAX_KEYS {
            aes(&mut table);
        }
        assert!(table.insert(Material::Aes { secret: vec![7; 16] }, false, vec![]).is_err());
        table.release((3, 0));
        assert_eq!(aes(&mut table), (3, 1));
    }

    #[test]
    fn base64url_round_trips_and_refuses_bad_text() {
        for bytes in [&b""[..], b"f", b"fo", b"foo", b"foob", &[0xfb, 0xff, 0xfe]] {
            assert_eq!(base64url_decode(&base64url_encode(bytes)).as_ref().map(|decoded| decoded.as_slice()), Some(bytes));
        }
        assert_eq!(base64url_encode(&[0xfb, 0xff, 0xfe]), "-__-");
        assert_eq!(base64url_decode("Zg=="), None);
        assert_eq!(base64url_decode("Z"), None);
        assert_eq!(base64url_decode("Zh"), None);
        assert_eq!(base64url_decode("a+b/"), None);
    }
}
