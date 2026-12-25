//! The APNs client (ruling 8): HTTP/2, an ES256 provider token.
//!
//! No log line is written here, and no value that is a secret or a device token is in an error or a `Debug` text
//! (ruling 18). A `reqwest` error is never formatted: it maps to a fixed code.
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::Clock;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use serde_json::json;
use url::Url;
use zeroize::Zeroizing;

use crate::deadline::{DEVICE_LIMIT, before, millis};
use crate::endpoints::Endpoints;
use ferrobase_client_tls::Alpn;

use crate::http::{client_builder, read_limited, transport_fault};
use crate::message::PushMessage;
use crate::pem::pkcs8_der_of;
use crate::secret::{PushSecret, digest_of};
use crate::{Delivery, DisableReason, Environment, PushError};

/// The keys of APNs but the secret (ruling 7). `Debug`: the ids and the topic (not secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApnsConfig {
    /// The team id of the key.
    pub team_id: String,
    /// The id of the key.
    pub key_id: String,
    /// The topic: the bundle id of the app.
    pub topic: String,
}

/// Where one device is.
pub struct DeviceAddress<'a> {
    /// The device token (64 to 200 lower-case hex characters).
    pub token: &'a str,
    /// The APNs environment of the device.
    pub environment: Environment,
}

/// The life of a provider token before it is made again (ruling 8).
pub const RENEW_AFTER: Duration = Duration::from_secs(50 * 60);
/// The youngest provider token that a 403 `ExpiredProviderToken` renews.
pub const MIN_RENEW: Duration = Duration::from_secs(20 * 60);
/// The fewest and the most hex characters of a device token.
const TOKEN_LENGTH: std::ops::RangeInclusive<usize> = 64..=200;

/// A provider token with the moment and the secret generation it was made at.
struct Cached {
    jwt: Zeroizing<String>,
    made_at: i64,
    generation: u64,
    /// The hash of the key that signed it: a change of the generation with the same key keeps the token.
    digest: u64,
}

/// How long a secret that cannot be read is not read again: the devices of one call (a call ends within a minute) cost
/// one read. A key that is missing or bad is remembered until the generation changes.
const READ_FAULT_MEMORY: Duration = Duration::from_secs(10);

/// What a cached token does for a request.
enum Reuse {
    Use(Zeroizing<String>),
    /// The refused token is the cached one and is too young to renew: Apple refuses a renewal.
    Refused,
    Sign,
}

/// `expired` is the token that APNs refused as expired: a token that differs from it is newer (another device signed it).
fn reuse(cached: &Cached, expired: Option<&str>, now: i64) -> Reuse {
    let age = now.saturating_sub(cached.made_at);
    if now < cached.made_at || age >= millis(RENEW_AFTER) {
        return Reuse::Sign;
    }
    match expired {
        None => Reuse::Use(cached.jwt.clone()),
        Some(used) if *cached.jwt != used => Reuse::Use(cached.jwt.clone()),
        Some(_) if age < millis(MIN_RENEW) => Reuse::Refused,
        Some(_) => Reuse::Sign,
    }
}

/// The provider token, and the last fault of the key with the secret generation it was found at: a key that is missing or
/// bad is read and parsed once for each generation, not once for each device.
#[derive(Default)]
struct Cache {
    token: Option<Cached>,
    /// The generation, the fault, and the moment (ms on the clock) until which it holds.
    fault: Option<(u64, PushError, i64)>,
}

/// The APNs client: one HTTP/2 client, the provider token cache. `Debug`: the topic only.
pub struct Apns {
    client: reqwest::Client,
    config: ApnsConfig,
    topic: HeaderValue,
    production: Url,
    sandbox: Url,
    secret: Arc<dyn PushSecret>,
    clock: Arc<dyn Clock>,
    cache: tokio::sync::Mutex<Cache>,
}

impl fmt::Debug for Apns {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Apns").field("topic", &self.config.topic).finish_non_exhaustive()
    }
}

/// What APNs said, reduced to what the client reads.
struct Reply {
    status: u16,
    reason: Reason,
}

/// The reasons of Apple that the client compares with. The text of the reason is never kept.
#[derive(PartialEq, Eq)]
enum Reason {
    BadDeviceToken,
    ExpiredProviderToken,
    Other,
}

impl Apns {
    /// A client for `endpoints`.
    ///
    /// # Errors
    /// `PushError::Endpoint` for a bad endpoint, `PushError::Client` when the HTTP client cannot be made or the topic
    /// is not a valid header value.
    pub fn new(config: ApnsConfig, secret: Arc<dyn PushSecret>, endpoints: &Endpoints, clock: Arc<dyn Clock>) -> Result<Apns, PushError> {
        endpoints.check()?;
        let topic = HeaderValue::from_str(&config.topic).map_err(|_| PushError::Client)?;
        let client = client_builder(&endpoints.roots, Alpn::H2)?.http2_prior_knowledge().build().map_err(|_| PushError::Client)?;
        Ok(Apns {
            client,
            config,
            topic,
            production: endpoints.apns_production.clone(),
            sandbox: endpoints.apns_sandbox.clone(),
            secret,
            clock,
            cache: tokio::sync::Mutex::new(Cache::default()),
        })
    }

    /// Sends `message` to `device`; one more try after a renewed provider token (ruling 8).
    pub async fn send(&self, device: DeviceAddress<'_>, message: &PushMessage) -> Delivery {
        if !token_is_valid(device.token) {
            return Delivery::Failed("rejected");
        }
        match before(self.clock.as_ref(), DEVICE_LIMIT, self.deliver(&device, message)).await {
            Some(delivery) => delivery,
            None => Delivery::Failed("timeout"),
        }
    }

    /// The current provider token (made when there is none, or it is too old, or the secret changed).
    ///
    /// # Errors
    /// `NotConfigured` when the secret is not set, `BadApnsKey` for a key that is not a `.p8` file, `Secret` when the
    /// secret cannot be read.
    pub async fn provider_token(&self) -> Result<Zeroizing<String>, PushError> {
        self.token(None).await
    }

    async fn deliver(&self, device: &DeviceAddress<'_>, message: &PushMessage) -> Delivery {
        let mut jwt = match self.token(None).await {
            Ok(jwt) => jwt,
            Err(fault) => return Delivery::Failed(fault.code()),
        };
        let mut renewed = false;
        loop {
            let reply = match self.request(device, message, &jwt).await {
                Ok(reply) => reply,
                Err(fault) => return Delivery::Failed(fault.code()),
            };
            if reply.status == 403 && reply.reason == Reason::ExpiredProviderToken && !renewed {
                renewed = true;
                // Each device gets one more try with a token newer than its own; only a second 403 fails it.
                match self.token(Some(&jwt)).await {
                    Ok(next) => {
                        jwt = next;
                        continue;
                    }
                    Err(fault) => return Delivery::Failed(fault.code()),
                }
            }
            return classify(&reply);
        }
    }

    async fn request(&self, device: &DeviceAddress<'_>, message: &PushMessage, jwt: &str) -> Result<Reply, PushError> {
        let base = match device.environment {
            Environment::Production => &self.production,
            Environment::Sandbox => &self.sandbox,
        };
        // The token is checked hex: no character of it can change the path.
        let url = base.join(&format!("/3/device/{}", device.token)).map_err(|_| PushError::Endpoint)?;
        let headers = message.apns_headers(self.clock.now_ms());
        // A header value that cannot be built is a fault of our own request, not of the answer.
        let bad_header = |_| PushError::Client;
        let mut request = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header("apns-topic", self.topic.clone())
            .header("apns-push-type", headers.push_type)
            .header("apns-priority", headers.priority);
        if let Some(expiration) = &headers.expiration {
            request = request.header("apns-expiration", expiration);
        }
        if let Some(collapse_id) = &headers.collapse_id {
            request = request.header(HeaderName::from_static("apns-collapse-id"), HeaderValue::from_str(collapse_id).map_err(bad_header)?);
        }
        let mut authorization = HeaderValue::from_str(&format!("bearer {jwt}")).map_err(bad_header)?;
        authorization.set_sensitive(true);
        let response = request
            .header(AUTHORIZATION, authorization)
            .body(message.apns_body().to_vec())
            .send()
            .await
            .map_err(|e| transport_fault(&e))?;
        let status = response.status().as_u16();
        let body = read_limited(response).await?;
        Ok(Reply { status, reason: reason_of(&body) })
    }

    /// The provider token. `expired` is the token that APNs refused as expired: the answer is then a token that is newer
    /// than it (one that another device signed, or a new one), or `Auth` when the cached token is the refused one and
    /// younger than `MIN_RENEW`, because Apple refuses a renewal that early.
    async fn token(&self, expired: Option<&str>) -> Result<Zeroizing<String>, PushError> {
        let mut cache = self.cache.lock().await;
        let (now, generation) = (self.clock.now_ms(), self.secret.generation());
        if let Some(cached) = cache.token.as_ref().filter(|cached| cached.generation == generation) {
            match reuse(cached, expired, now) {
                Reuse::Use(jwt) => return Ok(jwt),
                Reuse::Refused => return Err(PushError::Auth),
                Reuse::Sign => {}
            }
        }
        if let Some((at, fault, until)) = cache.fault
            && at == generation
            && now < until
        {
            return Err(fault);
        }
        // One read gives the key for the digest and for the signing: a change after it is a new generation, whose read finds
        // the same digest and signs nothing.
        let pem = match self.read().await {
            Ok(pem) => pem,
            Err(fault) => {
                cache.fault = Some((generation, fault, now.saturating_add(millis(READ_FAULT_MEMORY))));
                return Err(fault);
            }
        };
        let digest = digest_of(pem.as_ref().map(|text| text.as_str()));
        if let Some(cached) = cache.token.as_mut().filter(|cached| cached.digest == digest) {
            cached.generation = generation;
            match reuse(cached, expired, now) {
                Reuse::Use(jwt) => return Ok(jwt),
                Reuse::Refused => return Err(PushError::Auth),
                Reuse::Sign => {}
            }
        }
        let signed = pem.as_ref().ok_or(PushError::NotConfigured).and_then(|pem| sign_es256(&self.config, pem, now));
        match signed {
            Ok(jwt) => {
                cache.fault = None;
                cache.token = Some(Cached { jwt: jwt.clone(), made_at: now, generation, digest });
                Ok(jwt)
            }
            // A key that is missing or bad stays so until the secret changes.
            Err(fault) => {
                cache.fault = Some((generation, fault, i64::MAX));
                Err(fault)
            }
        }
    }

    /// The value of the secret, read on a blocking thread.
    async fn read(&self) -> Result<Option<Zeroizing<String>>, PushError> {
        let secret = Arc::clone(&self.secret);
        ferrobase_spawn::spawn_blocking(move || secret.read()).await.map_err(|_| PushError::Secret)?
    }
}

/// `^[0-9a-f]{64,200}$`.
fn token_is_valid(token: &str) -> bool {
    TOKEN_LENGTH.contains(&token.len()) && token.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The ruling-8 table of answers.
fn classify(reply: &Reply) -> Delivery {
    match (reply.status, &reply.reason) {
        (200, _) => Delivery::Sent,
        (410, _) => Delivery::Invalid(DisableReason::Unregistered),
        (400, Reason::BadDeviceToken) => Delivery::Invalid(DisableReason::BadToken),
        (403, _) => Delivery::Failed("auth"),
        (429, _) => Delivery::Failed("throttled"),
        (500..=599, _) => Delivery::Failed("unavailable"),
        _ => Delivery::Failed("rejected"),
    }
}

/// The reason of `{"reason": "<text>"}`, read only to compare it with the fixed words.
fn reason_of(body: &[u8]) -> Reason {
    let value: serde_json::Value = ferrobase_json::from_slice(body).unwrap_or(serde_json::Value::Null);
    match value.get("reason").and_then(serde_json::Value::as_str) {
        Some("BadDeviceToken") => Reason::BadDeviceToken,
        Some("ExpiredProviderToken") => Reason::ExpiredProviderToken,
        _ => Reason::Other,
    }
}

/// The provider token: header `alg` ES256 and `kid`; claims `iss` and `iat` (the clock in seconds).
fn sign_es256(config: &ApnsConfig, pem: &str, now_ms: i64) -> Result<Zeroizing<String>, PushError> {
    let der = pkcs8_der_of(pem).ok_or(PushError::BadApnsKey)?;
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(config.key_id.clone());
    let claims = json!({"iss": config.team_id, "iat": now_ms.div_euclid(1000)});
    jsonwebtoken::encode(&header, &claims, &EncodingKey::from_ec_der(&der)).map(Zeroizing::new).map_err(|_| PushError::BadApnsKey)
}
