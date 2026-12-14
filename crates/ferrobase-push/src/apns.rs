//! The APNs client (ruling 8): HTTP/2, an ES256 provider token.
//!
//! No log line is written here, and no value that is a secret or a device token is in an error or a `Debug` text
//! (ruling 18). A `reqwest` error is never formatted: it maps to a fixed code.
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use data_encoding::BASE64;
use ferrobase_data::Clock;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use serde_json::json;
use url::Url;
use zeroize::Zeroizing;

use crate::deadline::{DEVICE_LIMIT, before, millis};
use crate::endpoints::{Endpoints, Roots};
use crate::message::PushMessage;
use crate::secret::PushSecret;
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
/// The most bytes of an answer that are read (ruling 12).
const MAX_ANSWER_BYTES: usize = 16 * 1024;
/// The fewest and the most hex characters of a device token.
const TOKEN_LENGTH: std::ops::RangeInclusive<usize> = 64..=200;

/// A provider token with the moment and the secret generation it was made at.
struct Cached {
    jwt: Zeroizing<String>,
    made_at: i64,
    generation: u64,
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
    cache: tokio::sync::Mutex<Option<Cached>>,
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

/// The fixed word of a `reqwest` error (fact B5).
fn transport_fault(error: &reqwest::Error) -> PushError {
    if error.is_timeout() {
        PushError::Timeout
    } else if error.is_connect() {
        PushError::Connect
    } else {
        PushError::Network
    }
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
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http2_prior_knowledge()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30));
        if let Roots::Only(roots) = &endpoints.roots {
            let certificates = roots
                .iter()
                .map(|der| reqwest::Certificate::from_der(der.as_ref()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| PushError::Client)?;
            builder = builder.tls_certs_only(certificates);
        }
        let client = builder.build().map_err(|_| PushError::Client)?;
        Ok(Apns {
            client,
            config,
            topic,
            production: endpoints.apns_production.clone(),
            sandbox: endpoints.apns_sandbox.clone(),
            secret,
            clock,
            cache: tokio::sync::Mutex::new(None),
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
        self.token(false).await.map(|(jwt, _)| jwt)
    }

    async fn deliver(&self, device: &DeviceAddress<'_>, message: &PushMessage) -> Delivery {
        let mut jwt = match self.token(false).await {
            Ok((jwt, _)) => jwt,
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
                match self.token(true).await {
                    Ok((next, true)) => {
                        jwt = next;
                        continue;
                    }
                    // A token that was kept (younger than `MIN_RENEW`) is not tried again.
                    Ok((_, false)) => return Delivery::Failed("auth"),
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
        let rejected = |_| PushError::BadAnswer;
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
            request = request.header(HeaderName::from_static("apns-collapse-id"), HeaderValue::from_str(collapse_id).map_err(rejected)?);
        }
        let mut authorization = HeaderValue::from_str(&format!("bearer {jwt}")).map_err(rejected)?;
        authorization.set_sensitive(true);
        let mut response = request
            .header(AUTHORIZATION, authorization)
            .body(message.apns_body().to_vec())
            .send()
            .await
            .map_err(|e| transport_fault(&e))?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        while body.len() < MAX_ANSWER_BYTES {
            match response.chunk().await.map_err(|e| transport_fault(&e))? {
                Some(chunk) => body.extend_from_slice(&chunk[..chunk.len().min(MAX_ANSWER_BYTES - body.len())]),
                None => break,
            }
        }
        Ok(Reply { status, reason: reason_of(&body) })
    }

    /// The provider token, and whether this call signed it (`false`: the cached one).
    async fn token(&self, after_expired: bool) -> Result<(Zeroizing<String>, bool), PushError> {
        let mut cache = self.cache.lock().await;
        let (now, generation) = (self.clock.now_ms(), self.secret.generation());
        if let Some(cached) = cache.as_ref() {
            let age = now.saturating_sub(cached.made_at);
            let fresh = cached.generation == generation && now >= cached.made_at && age < millis(RENEW_AFTER);
            let keep_after_expired = after_expired && age < millis(MIN_RENEW);
            if fresh && (!after_expired || keep_after_expired) {
                return Ok((cached.jwt.clone(), false));
            }
        }
        let secret = Arc::clone(&self.secret);
        let pem =
            tokio::task::spawn_blocking(move || secret.read()).await.map_err(|_| PushError::Secret)??.ok_or(PushError::NotConfigured)?;
        let jwt = sign_es256(&self.config, &pem, now)?;
        *cache = Some(Cached { jwt: jwt.clone(), made_at: now, generation });
        Ok((jwt, true))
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
    let value: serde_json::Value = serde_json::from_slice(body).unwrap_or(serde_json::Value::Null);
    match value.get("reason").and_then(serde_json::Value::as_str) {
        Some("BadDeviceToken") => Reason::BadDeviceToken,
        Some("ExpiredProviderToken") => Reason::ExpiredProviderToken,
        _ => Reason::Other,
    }
}

/// The lines around the base64 text of a PKCS #8 key.
const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
const END: &str = "-----END PRIVATE KEY-----";

/// The DER bytes of the PEM text `pem`. The text can be on one line with `\n` escapes, as a `.env` file holds it.
fn der_of(pem: &str) -> Result<Zeroizing<Vec<u8>>, PushError> {
    let text = Zeroizing::new(pem.replace("\\n", "\n"));
    let body = text.trim().strip_prefix(BEGIN).and_then(|rest| rest.strip_suffix(END)).ok_or(PushError::BadApnsKey)?;
    let compact: Zeroizing<String> = Zeroizing::new(body.chars().filter(|c| !c.is_whitespace()).collect());
    BASE64.decode(compact.as_bytes()).map(Zeroizing::new).map_err(|_| PushError::BadApnsKey)
}

/// The provider token: header `alg` ES256 and `kid`; claims `iss` and `iat` (the clock in seconds).
fn sign_es256(config: &ApnsConfig, pem: &str, now_ms: i64) -> Result<Zeroizing<String>, PushError> {
    let der = der_of(pem)?;
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(config.key_id.clone());
    let claims = json!({"iss": config.team_id, "iat": now_ms.div_euclid(1000)});
    jsonwebtoken::encode(&header, &claims, &EncodingKey::from_ec_der(&der)).map(Zeroizing::new).map_err(|_| PushError::BadApnsKey)
}
