//! One ACME order (ruling 14), polled on the clock of the database (ruling 4).
//!
//! The crate never calls `Order::poll_ready` or `Order::poll_certificate`: they sleep on the wall clock. It polls with
//! `Order::refresh` and waits on the clock of the database between two tries.
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use ferrobase_data::Clock;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, Error, HttpClient, Identifier, NewAccount,
    NewOrder, Order, OrderStatus,
};
use rcgen::{CertificateParams, CustomExtension, DistinguishedName, KeyPair};
use rustls::sign::CertifiedKey;
use rustls_pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use zeroize::Zeroizing;

use crate::TlsError;
use crate::acme_http::OwnedClient;
use crate::certified::{covers, parse_chain_and_key};
use crate::resolver::CertResolver;
use crate::store::{CertRow, CertStore};

/// The most time of the clock that one order takes (ruling 4).
const ORDER_LIMIT_MS: i64 = 10 * 60 * 1000;
/// The first wait between two tries; each next wait is twice as long.
const FIRST_WAIT_MS: i64 = 1_000;
/// The longest wait between two tries.
const LONGEST_WAIT_MS: i64 = 30_000;
/// How far ahead of our clock the start of a leaf may be (a difference between the clock of the service and ours).
pub(crate) const NOT_BEFORE_ALLOWANCE_MS: i64 = 60_000;

/// The challenge kind (`tls.acme.challenge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeKind {
    /// TLS-ALPN-01 (RFC 8737).
    TlsAlpn01,
    /// HTTP-01 (RFC 8555).
    Http01,
}

/// The answers of live HTTP-01 challenges: token to key authorization. The router of `tls.httpPort` reads it.
#[derive(Clone, Default)]
pub struct Challenges {
    answers: Arc<Mutex<HashMap<String, String>>>,
}

impl Challenges {
    fn answers(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The key authorization of `token`, when its challenge is live.
    #[must_use]
    pub fn answer(&self, token: &str) -> Option<String> {
        self.answers().get(token).cloned()
    }

    /// Makes the challenge of `token` live with `key_authorization`.
    pub fn put(&self, token: &str, key_authorization: &str) {
        self.answers().insert(token.to_owned(), key_authorization.to_owned());
    }

    /// Ends the challenge of `token`.
    pub fn remove(&self, token: &str) {
        self.answers().remove(token);
    }
}

impl std::fmt::Debug for Challenges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Challenges").finish_non_exhaustive()
    }
}

/// What an order needs.
pub struct AcmeConfig {
    /// The directory URL.
    pub directory: String,
    /// `tls.acme.email`; `Debug` hides it.
    pub email: Option<String>,
    /// The challenge kind.
    pub challenge: ChallengeKind,
}

impl std::fmt::Debug for AcmeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcmeConfig").field("challenge", &self.challenge).finish_non_exhaustive()
    }
}

/// The scheme, the host and the port of a URL (the default port of the scheme when it names none).
type Origin = (String, String, u16);

fn origin_of(uri: &axum::http::Uri) -> Option<Origin> {
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let port = uri.port_u16().or(match scheme.as_str() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    })?;
    Some((scheme, uri.host()?.to_ascii_lowercase(), port))
}

/// `OwnedClient` shared by the accounts of many orders, pinned to the origin of the directory: each URL that the service
/// gives later is followed only inside that origin (no request to another host or port, which would let a service aim the
/// client at an address that it cannot reach itself).
struct ArcClient {
    client: Arc<OwnedClient>,
    origin: Option<Origin>,
}

impl ArcClient {
    fn new(client: &Arc<OwnedClient>, directory: &str) -> ArcClient {
        let origin = directory.parse::<axum::http::Uri>().ok().as_ref().and_then(origin_of);
        ArcClient { client: Arc::clone(client), origin }
    }
}

impl HttpClient for ArcClient {
    fn request(&self, req: axum::http::Request<BodyWrapper<Bytes>>) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        if self.origin.is_none() || origin_of(req.uri()) != self.origin {
            return Box::pin(async { Err(Error::Other(Box::new(TlsError::AcmeUrl))) });
        }
        self.client.request(req)
    }
}

/// The fixed word of an error of the library. Our own error comes back from `Error::Other` as it went in (ruling 3). The
/// text of the library error is never read.
fn acme_fault(error: Error) -> TlsError {
    match error {
        Error::Other(inner) => match inner.downcast::<TlsError>() {
            Ok(ours) => *ours,
            Err(_) => TlsError::Acme("acme_other"),
        },
        Error::Api(_) => TlsError::Acme("acme_problem"),
        Error::Crypto | Error::KeyRejected => TlsError::Acme("acme_crypto"),
        _ => TlsError::Acme("acme_other"),
    }
}

/// Runs a call of the store on a thread that may block.
async fn blocking<T: Send + 'static>(
    store: &Arc<dyn CertStore>,
    work: impl FnOnce(&dyn CertStore) -> Result<T, TlsError> + Send + 'static,
) -> Result<T, TlsError> {
    let store = Arc::clone(store);
    ferrobase_spawn::spawn_blocking(move || work(store.as_ref())).await.map_err(|_| TlsError::Store)?
}

/// The account of the directory: the stored one, or a new one that is stored at once.
async fn account(config: &AcmeConfig, client: &Arc<OwnedClient>, store: &Arc<dyn CertStore>) -> Result<Account, TlsError> {
    let directory = config.directory.clone();
    let stored = blocking(store, move |store| store.account(&directory)).await?;
    if let Some(json) = stored {
        let builder = Account::builder_with_http(Box::new(ArcClient::new(client, &config.directory)));
        let credentials: AccountCredentials = ferrobase_json::from_str(&json).map_err(|_| TlsError::Store)?;
        return builder.from_credentials(credentials).await.map_err(acme_fault);
    }
    new_account(config, client, store).await
}

/// True when the service says that the account does not exist (a reset of the service). The order is then tried once more
/// with a new account. A generic `unauthorized` is not read this way: it has other causes, and a new account for each one
/// would use the account rate limit of the service.
fn account_refused(error: &Error) -> bool {
    let Error::Api(problem) = error else { return false };
    problem.r#type.as_deref().is_some_and(|kind| kind.ends_with(":accountDoesNotExist"))
}

/// A new account for the directory. It is stored at once; the store replaces an account of the directory that it has (the
/// one that the service does not know any more).
async fn new_account(config: &AcmeConfig, client: &Arc<OwnedClient>, store: &Arc<dyn CertStore>) -> Result<Account, TlsError> {
    let builder = Account::builder_with_http(Box::new(ArcClient::new(client, &config.directory)));
    let directory = config.directory.clone();
    let contact = config.email.as_ref().map(|email| format!("mailto:{email}"));
    let contact: Vec<&str> = contact.iter().map(String::as_str).collect();
    let new = NewAccount { contact: &contact, terms_of_service_agreed: true, only_return_existing: false };
    let (account, credentials) = builder.create(&new, directory.clone(), None).await.map_err(acme_fault)?;
    let json = Zeroizing::new(serde_json::to_string(&credentials).map_err(|_| TlsError::Store)?);
    blocking(store, move |store| store.save_account(&directory, &json)).await?;
    Ok(account)
}

/// Takes back each challenge that an order put, at each end of the order: a return, an error, or a drop of the future.
struct Withdraw<'a> {
    resolver: &'a CertResolver,
    challenges: &'a Challenges,
    names: Vec<String>,
    tokens: Vec<String>,
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        for name in &self.names {
            self.resolver.withdraw(name);
        }
        for token in &self.tokens {
            self.challenges.remove(token);
        }
    }
}

/// A self-signed validation certificate for `name` with the digest in the `acmeIdentifier` extension (RFC 8737). `rustls`
/// refuses it in `CertifiedKey::from_der` (a critical extension that it does not know), so it is built with `new`.
fn validation_key(name: &str, digest: &[u8; 32]) -> Result<Arc<CertifiedKey>, TlsError> {
    let crypto = || TlsError::Acme("acme_crypto");
    let key = KeyPair::generate().map_err(|_| TlsError::KeyGen)?;
    let mut params = CertificateParams::new(vec![name.to_owned()]).map_err(|_| crypto())?;
    params.custom_extensions.push(CustomExtension::new_acme_identifier(digest));
    let certificate = params.self_signed(&key).map_err(|_| crypto())?;
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let signing = crate::provider().key_provider.load_private_key(key_der).map_err(|_| crypto())?;
    Ok(Arc::new(CertifiedKey::new(vec![certificate.der().clone()], signing)))
}

/// Puts the answer of each pending authorization and tells the service that it is ready.
async fn answer(
    order: &mut Order,
    name: &str,
    config: &AcmeConfig,
    resolver: &CertResolver,
    withdraw: &mut Withdraw<'_>,
) -> Result<(), TlsError> {
    let kind = || match config.challenge {
        ChallengeKind::TlsAlpn01 => ChallengeType::TlsAlpn01,
        ChallengeKind::Http01 => ChallengeType::Http01,
    };
    // One identifier was asked for, so one authorization is expected: a service that names more would make the order
    // answer (and wait for) challenges that nobody asked for.
    if order.state().authorizations.len() != 1 {
        return Err(TlsError::Acme("acme_authorizations"));
    }
    let mut authorizations = order.authorizations();
    while let Some(authorization) = authorizations.next().await {
        let mut authorization = authorization.map_err(acme_fault)?;
        let named = authorization.identifier();
        if named.wildcard || !matches!(named.identifier, Identifier::Dns(dns) if dns.eq_ignore_ascii_case(name)) {
            return Err(TlsError::Acme("acme_authorizations"));
        }
        match authorization.status {
            AuthorizationStatus::Pending => {}
            AuthorizationStatus::Valid => continue,
            _ => return Err(TlsError::AcmeInvalid),
        }
        let mut challenge = authorization.challenge(kind()).ok_or(TlsError::Acme("acme_other"))?;
        let key_authorization = challenge.key_authorization();
        match config.challenge {
            ChallengeKind::TlsAlpn01 => {
                let digest = <[u8; 32]>::try_from(key_authorization.digest().as_ref()).map_err(|_| TlsError::Acme("acme_crypto"))?;
                withdraw.names.push(name.to_owned());
                // A name that was released while its order ran is not managed: its challenge is not served.
                if !resolver.put_challenge(name, validation_key(name, &digest)?) {
                    return Err(TlsError::NotManaged);
                }
            }
            ChallengeKind::Http01 => {
                withdraw.tokens.push(challenge.token.clone());
                withdraw.challenges.put(&challenge.token, key_authorization.as_str());
            }
        }
        challenge.set_ready().await.map_err(acme_fault)?;
    }
    Ok(())
}

/// The waits between two tries of a poll (ruling 4): 1 s, 2 s, 4 s, … at most 30 s, on the clock, until the deadline.
struct Wait {
    deadline_ms: i64,
    next_ms: i64,
}

impl Wait {
    fn new(deadline_ms: i64) -> Wait {
        Wait { deadline_ms, next_ms: FIRST_WAIT_MS }
    }

    /// Waits for the next time. At the deadline there is no wait: the order has run out of time.
    async fn pause(&mut self, clock: &dyn Clock) -> Result<(), TlsError> {
        let now = clock.now_ms();
        if now >= self.deadline_ms {
            return Err(TlsError::AcmeTimeout);
        }
        clock.sleep_until(now.saturating_add(self.next_ms).min(self.deadline_ms)).await;
        self.next_ms = self.next_ms.saturating_mul(2).min(LONGEST_WAIT_MS);
        Ok(())
    }
}

/// The challenge is live from the first answer until the order is ready, invalid or out of time.
async fn authorize(
    order: &mut Order,
    name: &str,
    config: &AcmeConfig,
    resolver: &CertResolver,
    challenges: &Challenges,
    clock: &dyn Clock,
    deadline_ms: i64,
) -> Result<(), TlsError> {
    let mut withdraw = Withdraw { resolver, challenges, names: Vec::new(), tokens: Vec::new() };
    match answer(order, name, config, resolver, &mut withdraw).await {
        Ok(()) => {}
        // A service that checks the challenge before it answers fails the answer; the order says why.
        Err(TlsError::Acme("acme_problem")) => {
            return match order.refresh().await.map(|state| state.status) {
                Ok(OrderStatus::Invalid) => Err(TlsError::AcmeInvalid),
                _ => Err(TlsError::Acme("acme_problem")),
            };
        }
        Err(error) => return Err(error),
    }
    let mut wait = Wait::new(deadline_ms);
    loop {
        match order.refresh().await.map_err(acme_fault)?.status {
            OrderStatus::Ready => return Ok(()),
            OrderStatus::Invalid => return Err(TlsError::AcmeInvalid),
            OrderStatus::Pending | OrderStatus::Processing => {}
            _ => return Err(TlsError::Acme("acme_other")),
        }
        wait.pause(clock).await?;
    }
}

/// The chain of the finalized order, when the service gives it.
async fn wait_for_chain(order: &mut Order, clock: &dyn Clock, deadline_ms: i64) -> Result<String, TlsError> {
    let mut wait = Wait::new(deadline_ms);
    loop {
        match order.refresh().await.map_err(acme_fault)?.status {
            OrderStatus::Valid => {
                if let Some(chain) = order.certificate().await.map_err(acme_fault)? {
                    return Ok(chain);
                }
            }
            OrderStatus::Invalid => return Err(TlsError::AcmeInvalid),
            _ => {}
        }
        wait.pause(clock).await?;
    }
}

/// The chain parses, its key matches, its leaf names `name`, and it has not ended (ruling 14).
fn check_chain(chain_pem: &str, key: &KeyPair, name: &str, directory: &str, now_ms: i64) -> Result<CertRow, TlsError> {
    let key_der = Zeroizing::new(key.serialize_der());
    let certified = parse_chain_and_key(chain_pem.as_bytes(), PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der.to_vec())))
        .map_err(|_| TlsError::BadChain)?;
    let leaf = certified.key.cert.first().ok_or(TlsError::BadChain)?;
    // The clock of the service may differ a little from ours; a leaf that starts later than that is not valid yet.
    let started = certified.not_before_ms <= now_ms.saturating_add(NOT_BEFORE_ALLOWANCE_MS);
    if !covers(leaf, name).map_err(|_| TlsError::BadChain)? || !started || certified.not_after_ms <= now_ms {
        return Err(TlsError::BadChain);
    }
    Ok(CertRow {
        name: name.to_owned(),
        directory: directory.to_owned(),
        chain_pem: chain_pem.to_owned(),
        key_der,
        not_after_ms: certified.not_after_ms,
    })
}

/// One order for `name` (ruling 14): the account (loaded or made and stored), the order, the challenge (a validation
/// certificate put in `resolver`, or an answer put in `challenges`, withdrawn at each end), the poll on `clock`
/// (ruling 4), a new P-256 key, the CSR, the finalize, the chain, and its checks. Gives the row to store (not stored
/// yet).
///
/// # Errors
/// `TlsError::{Acme(code), AcmeTimeout, AcmeInvalid, BadChain, KeyGen, Store}`, and the faults of the owned client
/// (`AcmeUrl`, `AcmeConnect`, `AcmeNetwork`, `AcmeAnswer`, `AcmeStatus`).
pub async fn issue(
    name: &str,
    config: &AcmeConfig,
    client: &Arc<OwnedClient>,
    store: &Arc<dyn CertStore>,
    resolver: &CertResolver,
    challenges: &Challenges,
    clock: &Arc<dyn Clock>,
) -> Result<CertRow, TlsError> {
    tracing::info!(event = "acme_order_started", name);
    let deadline_ms = clock.now_ms().saturating_add(ORDER_LIMIT_MS);
    // One deadline on the clock for the whole order, each exchange and each wait. A timeout drops the work, and its guard
    // withdraws the challenge.
    let work = async {
        let account = account(config, client, store).await?;
        let identifiers = [Identifier::Dns(name.to_owned())];
        let request = NewOrder::new(&identifiers);
        let mut order = match account.new_order(&request).await {
            Ok(order) => order,
            // Once for each order: a new account that the service refuses too ends the order with its problem.
            Err(error) if account_refused(&error) => {
                tracing::warn!(event = "acme_account_replaced", "the ACME service does not accept the stored account; a new one is made");
                let account = new_account(config, client, store).await?;
                account.new_order(&request).await.map_err(acme_fault)?
            }
            Err(error) => return Err(acme_fault(error)),
        };
        authorize(&mut order, name, config, resolver, challenges, clock.as_ref(), deadline_ms).await?;

        let key = KeyPair::generate().map_err(|_| TlsError::KeyGen)?;
        let mut params = CertificateParams::new(vec![name.to_owned()]).map_err(|_| TlsError::Acme("acme_crypto"))?;
        // A service refuses a common name that is not one of the names.
        params.distinguished_name = DistinguishedName::new();
        let request = params.serialize_request(&key).map_err(|_| TlsError::Acme("acme_crypto"))?;
        order.finalize_csr(request.der().as_ref()).await.map_err(acme_fault)?;

        let chain = wait_for_chain(&mut order, clock.as_ref(), deadline_ms).await?;
        check_chain(&chain, &key, name, &config.directory, clock.now_ms())
    };
    let row = tokio::select! {
        result = work => result?,
        () = clock.sleep_until(deadline_ms) => return Err(TlsError::AcmeTimeout),
    };
    tracing::info!(event = "acme_order_done", name);
    Ok(row)
}
