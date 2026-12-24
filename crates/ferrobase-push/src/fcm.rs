//! The FCM HTTP v1 client (ruling 9): a service account, an RS256 grant to a fixed endpoint, a cached access token.
//!
//! No log line is written here, and no value that is a secret or a device token is in an error or a `Debug` text
//! (ruling 18). A `reqwest` error is never formatted: it maps to a fixed code. The `token_uri` of the account is never
//! read: the token endpoint is the one of the `Endpoints`.
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::Clock;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};
use url::Url;
use zeroize::Zeroizing;

use crate::deadline::{DEVICE_LIMIT, before, millis};
use crate::endpoints::Endpoints;
use ferrobase_client_tls::Alpn;

use crate::http::{client_builder, read_limited, transport_fault};
use crate::message::PushMessage;
use crate::pem::pkcs8_der_of;
use crate::secret::{PushSecret, digest_of};
use crate::{Delivery, DisableReason, PushError};

/// The scope that the grant asks.
pub const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
/// The audience of the grant: the token endpoint of Google.
pub const AUDIENCE: &str = "https://oauth2.googleapis.com/token";
/// The grant type of the JWT bearer grant.
pub const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// The time before the end of an access token at which it is not used again (ruling 9).
pub const MARGIN: Duration = Duration::from_secs(5 * 60);

/// The most bytes of the JSON of an account (the limit of a secret).
const MAX_ACCOUNT_BYTES: usize = 64 * 1024;
/// The shortest RSA key that is used, in bits.
const MIN_KEY_BITS: usize = 2048;
/// The life of the assertion of a grant, in seconds.
const ASSERTION_SECONDS: i64 = 3600;
/// The longest access token that is read, in bytes.
const MAX_ACCESS_TOKEN_BYTES: usize = 4096;
/// The `expires_in` that is accepted, in seconds.
const EXPIRES_IN: std::ops::RangeInclusive<u64> = 600..=86_400;
/// The most characters of an FCM token.
const MAX_FCM_TOKEN: usize = 1024;

/// A checked service account. `Debug`: the project id only.
pub struct ServiceAccount {
    project_id: String,
    client_email: String,
    /// The key as PKCS #1 DER, the form that `jsonwebtoken` signs with.
    key: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for ServiceAccount {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("ServiceAccount").field("project_id", &self.project_id).finish_non_exhaustive()
    }
}

impl ServiceAccount {
    /// Checks the JSON of a service account by the rules of ruling 9. Only `type`, `project_id`, `client_email` and
    /// `private_key` are read.
    ///
    /// # Errors
    /// `PushError::BadServiceAccount` for each fault.
    pub fn parse(json: &str) -> Result<ServiceAccount, PushError> {
        let fault = PushError::BadServiceAccount;
        if json.len() > MAX_ACCOUNT_BYTES {
            return Err(fault);
        }
        let Ok(Value::Object(mut members)) = ferrobase_json::from_str::<Value>(json) else {
            return Err(fault);
        };
        // The key leaves the parsed value at once, so it is erased when it is dropped.
        let private_key = match members.remove("private_key") {
            Some(Value::String(text)) => Zeroizing::new(text),
            _ => return Err(fault),
        };
        let text = |name: &str| members.get(name).and_then(Value::as_str);
        if text("type") != Some("service_account") {
            return Err(fault);
        }
        let project_id = text("project_id").filter(|id| project_id_is_valid(id)).ok_or(fault)?;
        let client_email = text("client_email").filter(|email| email_is_valid(email)).ok_or(fault)?;
        let key = pkcs1_of(&private_key)?;
        Ok(ServiceAccount { project_id: project_id.to_owned(), client_email: client_email.to_owned(), key })
    }

    /// The project id (it passed `^[a-z][a-z0-9-]{4,28}[a-z0-9]$`).
    #[must_use]
    pub fn project_id(&self) -> &str {
        &self.project_id
    }
}

/// `^[a-z][a-z0-9-]{4,28}[a-z0-9]$`: it goes into the URL path.
fn project_id_is_valid(id: &str) -> bool {
    let bytes = id.as_bytes();
    let (Some(first), Some(last)) = (bytes.first(), bytes.last()) else {
        return false;
    };
    (6..=30).contains(&bytes.len())
        && first.is_ascii_lowercase()
        && (last.is_ascii_lowercase() || last.is_ascii_digit())
        && bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// 1 to 254 bytes, exactly one `@`, no control character.
fn email_is_valid(email: &str) -> bool {
    (1..=254).contains(&email.len()) && email.matches('@').count() == 1 && !email.chars().any(char::is_control)
}

/// The PKCS #1 DER of the RSA key in the PKCS #8 PEM `pem`, when it has 2048 bits or more.
fn pkcs1_of(pem: &str) -> Result<Zeroizing<Vec<u8>>, PushError> {
    let fault = PushError::BadServiceAccount;
    let der = pkcs8_der_of(pem).ok_or(fault)?;
    let key = rsa::PrivateKey::from_pkcs8_der(&der).map_err(|_| fault)?;
    // The width of the modulus: `size()` rounds up to whole bytes, so it would pass a key of 2041 to 2047 bits.
    if usize::try_from(key.n().bit_width()).unwrap_or(0) < MIN_KEY_BITS {
        return Err(fault);
    }
    let pkcs1 = key.to_pkcs1_der().map_err(|_| fault)?;
    Ok(Zeroizing::new(pkcs1.as_bytes().to_vec()))
}

/// An access token and the moment (ms on the clock) after which it is not used.
struct Access {
    value: Zeroizing<String>,
    until: i64,
}

/// The account of one generation of the secret, and the access token that was granted for it.
struct State {
    /// The fault of an account that is missing or bad stays until the generation changes: one read for each generation.
    account: Result<ServiceAccount, PushError>,
    /// The hash of the secret text that `account` came from.
    digest: u64,
    /// For an account that failed with `Secret`: the moment (ms on the clock) after which the secret is read again.
    read_until: i64,
    generation: u64,
    token: Option<Access>,
    /// The last failed grant and the moment (ms on the clock) until which it is not tried again.
    failed: Option<(PushError, i64)>,
}

/// How long a failed grant is remembered, when the secret does not change.
const GRANT_FAULT_MEMORY: Duration = Duration::from_secs(60);

/// How long a secret that cannot be read is not read again: the devices of one call cost one read.
const READ_FAULT_MEMORY: Duration = Duration::from_secs(10);

/// The FCM client: one HTTP/1.1 client, the account and the access token cache. `Debug`: no value.
pub struct Fcm {
    client: reqwest::Client,
    token_url: Url,
    send_base: Url,
    secret: Arc<dyn PushSecret>,
    clock: Arc<dyn Clock>,
    state: tokio::sync::Mutex<Option<State>>,
}

impl fmt::Debug for Fcm {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Fcm").finish_non_exhaustive()
    }
}

/// What FCM said, reduced to what the client reads.
struct Reply {
    status: u16,
    unregistered: bool,
}

impl Fcm {
    /// A client for `endpoints`.
    ///
    /// # Errors
    /// `PushError::Endpoint` for a bad endpoint, `PushError::Client` when the HTTP client cannot be made.
    pub fn new(secret: Arc<dyn PushSecret>, endpoints: &Endpoints, clock: Arc<dyn Clock>) -> Result<Fcm, PushError> {
        endpoints.check()?;
        let client = client_builder(&endpoints.roots, Alpn::Http1)?.http1_only().build().map_err(|_| PushError::Client)?;
        Ok(Fcm {
            client,
            token_url: endpoints.fcm_token.clone(),
            send_base: endpoints.fcm_send.clone(),
            secret,
            clock,
            state: tokio::sync::Mutex::new(None),
        })
    }

    /// Sends `message` to the FCM token `token`; one more try after a refreshed access token (a 401).
    pub async fn send(&self, token: &str, message: &PushMessage) -> Delivery {
        if !token_is_valid(token) {
            return Delivery::Failed("rejected");
        }
        // The grant and the send share one deadline: a slow grant takes from the time of its device.
        match before(self.clock.as_ref(), DEVICE_LIMIT, self.deliver(token, message)).await {
            Some(delivery) => delivery,
            None => Delivery::Failed("timeout"),
        }
    }

    /// The current access token (a grant when there is none, it ends within `MARGIN`, or the secret changed).
    ///
    /// # Errors
    /// `NotConfigured` when the secret is not set, `BadServiceAccount` for an account that is not usable, `Secret`
    /// when the secret cannot be read, `BadAnswer` for a grant that is not valid, or a fault of the transport.
    pub async fn access_token(&self) -> Result<Zeroizing<String>, PushError> {
        self.credentials().await.map(|(token, _)| token)
    }

    async fn deliver(&self, token: &str, message: &PushMessage) -> Delivery {
        let mut refreshed = false;
        loop {
            let (access, project_id) = match self.credentials().await {
                Ok(credentials) => credentials,
                Err(fault) => return Delivery::Failed(fault.code()),
            };
            let reply = match self.request(&access, &project_id, token, message).await {
                Ok(reply) => reply,
                Err(fault) => return Delivery::Failed(fault.code()),
            };
            if reply.status == 401 && !refreshed {
                refreshed = true;
                self.forget(&access).await;
                continue;
            }
            return classify(&reply);
        }
    }

    /// The access token with the project id. One grant runs at a time: the lock is held across it, and the others wait
    /// for its token.
    async fn credentials(&self) -> Result<(Zeroizing<String>, String), PushError> {
        let mut guard = self.state.lock().await;
        let generation = self.secret.generation();
        let now = self.clock.now_ms();
        let stale = guard.as_ref().is_none_or(|state| {
            state.generation != generation || (matches!(state.account, Err(PushError::Secret)) && now >= state.read_until)
        });
        if stale {
            // One read for the devices of a call: the account, its digest and its fault come from it. A secret that cannot
            // be read is not read again for `READ_FAULT_MEMORY`; a missing or bad account holds until the generation moves.
            let (digest, account) = self.read_account().await;
            match guard.as_mut() {
                // The same account under a new generation (a write of another secret): the grant stays, and a write is a
                // request to try again, so the memory of a failed grant goes.
                Some(state) if account.is_ok() && state.account.is_ok() && state.digest == digest => {
                    state.generation = generation;
                    state.failed = None;
                }
                _ => {
                    let read_until =
                        if matches!(account, Err(PushError::Secret)) { now.saturating_add(millis(READ_FAULT_MEMORY)) } else { i64::MAX };
                    *guard = Some(State { account, digest, read_until, generation, token: None, failed: None });
                }
            }
        }
        let State { account, token, failed, .. } = guard.as_mut().ok_or(PushError::Secret)?;
        let account = account.as_ref().map_err(|fault| *fault)?;
        if let Some(access) = token.as_ref().filter(|access| now < access.until) {
            return Ok((access.value.clone(), account.project_id.clone()));
        }
        // A grant that failed is not tried again for each device of a call: Google could throttle the account.
        if let Some((fault, until)) = *failed
            && now < until
            && until.saturating_sub(now) <= millis(GRANT_FAULT_MEMORY)
        {
            return Err(fault);
        }
        // Recorded before the grant runs: a device deadline can cancel the grant here, and then no later line runs.
        *failed = Some((PushError::Unavailable, now.saturating_add(millis(GRANT_FAULT_MEMORY))));
        let access = match self.grant(account, now).await {
            Ok(access) => access,
            Err(fault) => {
                *failed = Some((fault, now.saturating_add(millis(GRANT_FAULT_MEMORY))));
                return Err(fault);
            }
        };
        *failed = None;
        let value = access.value.clone();
        *token = Some(access);
        Ok((value, account.project_id.clone()))
    }

    /// Drops the cached token when it is still `used`: another send can have renewed it already.
    async fn forget(&self, used: &str) {
        let mut guard = self.state.lock().await;
        if let Some(state) = guard.as_mut()
            && state.token.as_ref().is_some_and(|access| *access.value == used)
        {
            state.token = None;
        }
    }

    /// The digest of the secret and the account that it holds, from one read.
    async fn read_account(&self) -> (u64, Result<ServiceAccount, PushError>) {
        let secret = Arc::clone(&self.secret);
        // The read can block, and the key check is work for the CPU: both leave the async thread.
        let read = ferrobase_spawn::spawn_blocking(move || match secret.read() {
            Ok(json) => {
                let digest = digest_of(json.as_ref().map(|text| text.as_str()));
                (digest, json.ok_or(PushError::NotConfigured).and_then(|json| ServiceAccount::parse(&json)))
            }
            Err(fault) => (0, Err(fault)),
        })
        .await;
        read.unwrap_or((0, Err(PushError::Secret)))
    }

    async fn grant(&self, account: &ServiceAccount, now: i64) -> Result<Access, PushError> {
        let iat = now.div_euclid(1000);
        let claims = json!({
            "iss": account.client_email,
            "scope": SCOPE,
            "aud": AUDIENCE,
            "iat": iat,
            "exp": iat.saturating_add(ASSERTION_SECONDS),
        });
        let assertion = jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &EncodingKey::from_rsa_der(&account.key))
            .map(Zeroizing::new)
            .map_err(|_| PushError::BadServiceAccount)?;
        let response = self
            .client
            .post(self.token_url.clone())
            .form(&[("grant_type", GRANT_TYPE), ("assertion", assertion.as_str())])
            .send()
            .await
            .map_err(|e| transport_fault(&e))?;
        let status = response.status().as_u16();
        let body = read_limited(response).await?;
        match status {
            200 => {}
            400 | 401 | 403 => return Err(PushError::Auth),
            429 => return Err(PushError::Throttled),
            500..=599 => return Err(PushError::Unavailable),
            _ => return Err(PushError::BadAnswer),
        }
        let Ok(Value::Object(mut answer)) = ferrobase_json::from_slice::<Value>(&body) else {
            return Err(PushError::BadAnswer);
        };
        let value = match answer.remove("access_token") {
            Some(Value::String(text)) => Zeroizing::new(text),
            _ => return Err(PushError::BadAnswer),
        };
        let expires_in = answer.get("expires_in").and_then(Value::as_u64).filter(|seconds| EXPIRES_IN.contains(seconds));
        let usable = (1..=MAX_ACCESS_TOKEN_BYTES).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_graphic());
        match expires_in {
            Some(seconds) if usable => {
                let lifetime = millis(Duration::from_secs(seconds));
                Ok(Access { value, until: now.saturating_add(lifetime).saturating_sub(millis(MARGIN)) })
            }
            _ => Err(PushError::BadAnswer),
        }
    }

    async fn request(&self, access: &str, project_id: &str, token: &str, message: &PushMessage) -> Result<Reply, PushError> {
        // The project id passed its check and the token is checked: no character of them changes the path.
        let base = self.send_base.as_str().trim_end_matches('/');
        let url = Url::parse(&format!("{base}/v1/projects/{project_id}/messages:send")).map_err(|_| PushError::Endpoint)?;
        let mut authorization = HeaderValue::from_str(&format!("Bearer {access}")).map_err(|_| PushError::Client)?;
        authorization.set_sensitive(true);
        let response = self
            .client
            .post(url)
            .header(AUTHORIZATION, authorization)
            .json(&message.fcm_body(token))
            .send()
            .await
            .map_err(|e| transport_fault(&e))?;
        let status = response.status().as_u16();
        let body = read_limited(response).await?;
        Ok(Reply { status, unregistered: is_unregistered(&body) })
    }
}

/// `^[A-Za-z0-9_:-]{1,1024}$`.
fn token_is_valid(token: &str) -> bool {
    (1..=MAX_FCM_TOKEN).contains(&token.len())
        && token.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'-'))
}

/// The ruling-9 table of answers.
fn classify(reply: &Reply) -> Delivery {
    match reply.status {
        200 => Delivery::Sent,
        400 | 404 if reply.unregistered => Delivery::Invalid(DisableReason::Unregistered),
        401 | 403 => Delivery::Failed("auth"),
        429 => Delivery::Failed("throttled"),
        500..=599 => Delivery::Failed("unavailable"),
        _ => Delivery::Failed("rejected"),
    }
}

/// Whether `error.details[].errorCode` of the body is `UNREGISTERED`. The code is compared with the fixed word only.
fn is_unregistered(body: &[u8]) -> bool {
    let value: Value = ferrobase_json::from_slice(body).unwrap_or(Value::Null);
    value["error"]["details"]
        .as_array()
        .is_some_and(|details| details.iter().any(|detail| detail["errorCode"].as_str() == Some("UNREGISTERED")))
}
