//! The push of one backend (plan 1e-7, Task 10): the devices of the auth service, the rate window, and the fan-out of the
//! one `Pusher` of the process. No line of this module holds a key, a token, a title, a body or a data value: a failed
//! send is one `warn` line with fixed fields.
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use anyhow::{Context as _, anyhow};
use ferrobase_auth::Auth;
use ferrobase_auth::push_devices::{Disable, PushDeviceRow, PushTargets};
use ferrobase_data::Clock;
use ferrobase_js::push::{
    AppPush, AppPushCounts, AppPushDevice, AppPushFuture, AppPushRefusal, AppPushRemoveFuture, AppPushRequest, AppPushTarget, PushResult,
};
use ferrobase_push::apns::Apns;
use ferrobase_push::capture::{Capture, CapturedPush};
use ferrobase_push::endpoints::Endpoints;
use ferrobase_push::fcm::Fcm;
use ferrobase_push::message::{MessageParts, PushMessage};
use ferrobase_push::pusher::{MAX_DEVICES_PER_CALL, PushLimits, PushTarget, Pusher, Transport};
use ferrobase_push::secret::PushSecret;
use ferrobase_push::{Delivery, Environment, Platform, PushError};
use zeroize::Zeroizing;

use crate::push_settings::{APNS_KEY, FCM_ACCOUNT, PushSettings, PushTransport};
use crate::rate_window::RateWindow;

/// A secret of push from the secrets of the auth service (ruling 17). `Debug`: the key only.
pub struct AuthPushSecret {
    key: &'static str,
    auth: Weak<Auth>,
}

impl AuthPushSecret {
    /// The secret `key`. The service is held weakly: the secret, which a client of the pusher holds, never keeps it alive.
    #[must_use]
    pub fn of(auth: &Arc<Auth>, key: &'static str) -> Arc<AuthPushSecret> {
        Arc::new(AuthPushSecret { key, auth: Arc::downgrade(auth) })
    }
}

impl std::fmt::Debug for AuthPushSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthPushSecret").field("key", &self.key).finish_non_exhaustive()
    }
}

impl PushSecret for AuthPushSecret {
    /// The generation of all secrets: a watch value, no read. The clients compare the value itself (`digest_of`) when it
    /// moves, so a write of another secret signs no new APNs provider token.
    fn generation(&self) -> u64 {
        self.auth.upgrade().map_or(0, |auth| *auth.secrets().changes().borrow())
    }

    fn read(&self) -> Result<Option<Zeroizing<String>>, PushError> {
        let Some(auth) = self.auth.upgrade() else { return Ok(None) };
        // The text of the error is not kept: it is no part of a line.
        match auth.secrets().get(&auth, self.key) {
            Ok(found) => Ok(found.map(|(value, _)| value)),
            Err(_) => Err(PushError::Secret),
        }
    }
}

/// The two secrets of the service.
pub struct PushSecrets {
    /// The text of the `.p8` file.
    pub apns: Arc<dyn PushSecret>,
    /// The JSON text of the service account.
    pub fcm: Arc<dyn PushSecret>,
}

/// The push of one backend: the `Pusher`, the devices of the auth service, the rate.
pub struct PushService {
    me: Weak<PushService>,
    pusher: Pusher,
    auth: Weak<Auth>,
    settings: PushSettings,
    clock: Arc<dyn Clock>,
    rate: Mutex<RateWindow>,
}

impl PushService {
    /// The service of `serve` and `dev`: the endpoints of Apple and Google, the secrets of `auth`.
    ///
    /// # Errors
    /// As [`PushService::open_with`].
    pub fn open(settings: &PushSettings, data: &Path, auth: &Arc<Auth>, clock: Arc<dyn Clock>) -> anyhow::Result<Arc<PushService>> {
        let endpoints = Endpoints::apple_and_google().map_err(|error| anyhow!("push: {error}"))?;
        let secrets = PushSecrets { apns: AuthPushSecret::of(auth, APNS_KEY), fcm: AuthPushSecret::of(auth, FCM_ACCOUNT) };
        PushService::open_with(settings, data, auth, clock, endpoints, secrets, PushLimits::default())
    }

    /// The same with other endpoints, secrets and limits (the tests).
    ///
    /// # Errors
    /// The capture file cannot be opened (the message names its directory), or a client cannot be made.
    pub fn open_with(
        settings: &PushSettings,
        data: &Path,
        auth: &Arc<Auth>,
        clock: Arc<dyn Clock>,
        endpoints: Endpoints,
        secrets: PushSecrets,
        limits: PushLimits,
    ) -> anyhow::Result<Arc<PushService>> {
        let transport = match settings.transport {
            PushTransport::Capture => Transport::Capture(Arc::new(
                Capture::open(data).with_context(|| format!("cannot open the push capture file in {}", data.display()))?,
            )),
            PushTransport::Send => {
                let apns = settings
                    .apns
                    .as_ref()
                    .map(|config| Apns::new(config.clone(), secrets.apns.clone(), &endpoints, clock.clone()))
                    .transpose()
                    .map_err(|error| anyhow!("push.apns: {error}"))?;
                // A missing secret fails each Android device at the send (ruling 17), so the client is always made.
                let fcm = Fcm::new(secrets.fcm.clone(), &endpoints, clock.clone()).map_err(|error| anyhow!("push.fcm: {error}"))?;
                Transport::Send { apns: apns.map(Arc::new), fcm: Some(Arc::new(fcm)) }
            }
        };
        // The only `Pusher` of the backend: its bound of 16 requests in flight is for all the sends of the process.
        let pusher = Pusher::new(transport, clock.clone(), limits);
        Ok(Arc::new_cyclic(|me| PushService {
            me: me.clone(),
            pusher,
            auth: Arc::downgrade(auth),
            settings: settings.clone(),
            clock,
            rate: Mutex::new(RateWindow::default()),
        }))
    }

    /// One send (ruling 14).
    ///
    /// # Errors
    /// The refusal that server code sees.
    pub async fn send(&self, request: AppPushRequest) -> Result<AppPushCounts, AppPushRefusal> {
        let AppPushRequest { target, title, body, data, badge, sound, collapse_key, tag, ttl_seconds } = request;
        // The checks of the message come first and run before any await: a refused message touches neither the rate
        // window, nor the database, nor the service.
        let message = PushMessage::new(MessageParts { title, body, data, badge, sound, collapse_key, tag, ttl_seconds })
            .map_err(|error| refusal("invalid_request", error.to_string()))?;
        // Before the read of the devices: a registration after this time is newer than the rows that the send uses, and a
        // disable keeps it.
        let started = self.clock.now_ms();
        let rows = self.devices(target).await?;
        if rows.len() > MAX_DEVICES_PER_CALL {
            return Err(refusal("limit_exceeded", format!("a send reaches at most {MAX_DEVICES_PER_CALL} devices")));
        }
        if rows.is_empty() {
            return Ok(AppPushCounts { sent: 0, failed: 0, disabled: 0, devices: Vec::new() });
        }
        self.take_rate(rows.len())?;
        // In the order of the read. Each entry starts as `rejected`; the outcome of the pusher replaces that.
        let mut devices: Vec<AppPushDevice> = rows.iter().map(unsent).collect();
        let (places, targets): (Vec<usize>, Vec<PushTarget>) = targets_of(rows).into_iter().unzip();
        let platforms: Vec<Platform> = targets.iter().map(|target| target.platform).collect();
        let outcomes = self.pusher.push(&message, targets).await;

        let mut tally = Tally::default();
        for _ in places.len()..devices.len() {
            tally.record(None, Delivery::Failed("rejected"));
        }
        let mut disables = Vec::new();
        for ((outcome, platform), place) in outcomes.iter().zip(platforms).zip(places) {
            tally.record(Some(platform), outcome.delivery);
            if let Some(device) = devices.get_mut(place) {
                (device.result, device.reason) = match outcome.delivery {
                    Delivery::Sent => (PushResult::Sent, None),
                    Delivery::Failed(code) => (PushResult::Failed, Some(code)),
                    Delivery::Invalid(reason) => (PushResult::Gone, Some(reason.as_str())),
                };
            }
            if let Delivery::Invalid(reason) = outcome.delivery {
                disables.push(Disable { id: outcome.id.clone(), token: outcome.token.clone(), reason: reason.as_str() });
            }
        }
        let disabled = self.disable(started, disables).await;
        tally.disabled = u32::try_from(disabled.len()).unwrap_or(u32::MAX);
        for device in &mut devices {
            device.disabled = disabled.contains(&device.id);
        }
        tally.log();
        Ok(tally.counts(devices))
    }

    /// The devices that `target` names, at most one more than a call may reach.
    async fn devices(&self, target: AppPushTarget) -> Result<Vec<PushDeviceRow>, AppPushRefusal> {
        let auth = self.auth.upgrade().ok_or_else(stopping)?;
        let found = ferrobase_log::spawn_blocking(move || match &target {
            AppPushTarget::Users(ids) => auth.push_targets(PushTargets::Users(ids), MAX_DEVICES_PER_CALL + 1),
            AppPushTarget::Devices(ids) => auth.push_targets(PushTargets::Devices(ids), MAX_DEVICES_PER_CALL + 1),
        })
        .await;
        let cause = match found {
            Ok(Ok(rows)) => return Ok(rows),
            Ok(Err(error)) => error.cause.unwrap_or_else(|| error.code.to_owned()),
            Err(_) => "panicked".to_owned(),
        };
        tracing::error!(event = "push_devices_failed", cause = cause.as_str(), "the devices of a push could not be read");
        Err(refusal("unavailable_here", "the push devices cannot be read now".to_owned()))
    }

    /// Counts `devices` in the window of `push.sendsPerMinute`: all of them or none.
    fn take_rate(&self, devices: usize) -> Result<(), AppPushRefusal> {
        let count = u32::try_from(devices).unwrap_or(u32::MAX);
        let limit = self.settings.sends_per_minute;
        let taken = self.rate.lock().unwrap_or_else(PoisonError::into_inner).take(self.clock.now_ms(), count, limit);
        if taken {
            return Ok(());
        }
        Err(refusal("rate_limited", format!("the server sends at most {limit} pushes a minute (push.sendsPerMinute)")))
    }

    /// Disables the devices that a service called invalid, in the same call (ruling 16), and gives the ids of the rows that
    /// this call really disabled (a row that a registration kept is not one, and nor is a row of a failed write). A fault is one
    /// `warn` line, because the rows stay and the next send disables them; a stop is no fault and writes none.
    async fn disable(&self, started: i64, disables: Vec<Disable>) -> HashSet<String> {
        if disables.is_empty() {
            return HashSet::new();
        }
        let Some(auth) = self.auth.upgrade() else { return HashSet::new() };
        match ferrobase_log::spawn_blocking(move || auth.push_disable(started, &disables)).await {
            Ok(Ok(ids)) => ids.into_iter().collect(),
            _ => {
                tracing::warn!(event = "push_disable_failed", "the devices that a push service called invalid could not be disabled");
                HashSet::new()
            }
        }
    }

    /// The last captured pushes; empty with `send`.
    #[must_use]
    pub fn captured(&self) -> Vec<CapturedPush> {
        self.pusher.captured()
    }

    /// `capture` or `send`.
    #[must_use]
    pub fn transport(&self) -> &'static str {
        self.pusher.transport_name()
    }

    /// The auth service, while it runs.
    #[must_use]
    pub fn auth(&self) -> Option<Arc<Auth>> {
        self.auth.upgrade()
    }
}

impl AppPush for PushService {
    fn send(&self, request: AppPushRequest) -> AppPushFuture {
        let Some(service) = self.me.upgrade() else {
            return Box::pin(std::future::ready(Err(AppPushRefusal {
                code: "unavailable_here",
                message: "the server is stopping".to_owned(),
            })));
        };
        Box::pin(async move { service.send(request).await })
    }

    fn remove(&self, target: AppPushTarget) -> AppPushRemoveFuture {
        let auth = self.auth.upgrade();
        Box::pin(async move {
            let auth = auth.ok_or_else(stopping)?;
            let removed = ferrobase_log::spawn_blocking(move || match &target {
                AppPushTarget::Users(ids) => auth.push_devices_remove(PushTargets::Users(ids)),
                AppPushTarget::Devices(ids) => auth.push_devices_remove(PushTargets::Devices(ids)),
            })
            .await;
            let cause = match removed {
                Ok(Ok(count)) => return Ok(count),
                Ok(Err(error)) => error.cause.unwrap_or_else(|| error.code.to_owned()),
                Err(_) => "panicked".to_owned(),
            };
            tracing::error!(event = "push_remove_failed", cause = cause.as_str(), "push devices could not be removed");
            Err(refusal("unavailable_here", "the push devices cannot be removed now".to_owned()))
        })
    }
}

fn refusal(code: &'static str, message: String) -> AppPushRefusal {
    AppPushRefusal { code, message }
}

fn stopping() -> AppPushRefusal {
    refusal("unavailable_here", "the server is stopping".to_owned())
}

/// The entry of a row before its send.
fn unsent(row: &PushDeviceRow) -> AppPushDevice {
    let platform = match Platform::parse(&row.platform) {
        Some(Platform::Ios) => "ios",
        Some(Platform::Android) => "android",
        None => "unknown",
    };
    AppPushDevice {
        id: row.id.clone(),
        user: row.user.clone(),
        platform,
        result: PushResult::Failed,
        reason: Some("rejected"),
        disabled: false,
    }
}

/// The devices to send to, each with its place in `rows`. A row whose platform or environment does not parse (the table
/// forbids it) is not one: no client can send to it, and it stays failed as `rejected`, never a panic.
fn targets_of(rows: Vec<PushDeviceRow>) -> Vec<(usize, PushTarget)> {
    rows.into_iter()
        .enumerate()
        .filter_map(|(place, row)| {
            let platform = Platform::parse(&row.platform)?;
            let environment = Environment::parse(&row.environment)?;
            Some((place, PushTarget { id: row.id, user: row.user, platform, environment, bundle: row.bundle, token: row.token }))
        })
        .collect()
}

/// What a call did, for its counts and its one line.
#[derive(Default)]
struct Tally {
    sent: u32,
    failed: u32,
    disabled: u32,
    /// The code of the first failure.
    code: Option<&'static str>,
    ios: bool,
    android: bool,
}

impl Tally {
    fn record(&mut self, platform: Option<Platform>, delivery: Delivery) {
        let code = match delivery {
            Delivery::Sent => {
                self.sent += 1;
                return;
            }
            Delivery::Failed(code) => {
                self.failed += 1;
                code
            }
            // The count of disabled rows comes from the write, not from the answer of the service.
            Delivery::Invalid(reason) => reason.as_str(),
        };
        self.code.get_or_insert(code);
        match platform {
            Some(Platform::Ios) => self.ios = true,
            Some(Platform::Android) => self.android = true,
            None => {}
        }
    }

    fn counts(&self, devices: Vec<AppPushDevice>) -> AppPushCounts {
        AppPushCounts { sent: self.sent, failed: self.failed, disabled: self.disabled, devices }
    }

    /// One `warn` line for a call with a failure or a disable, else one `debug` line. No id, token or text is in it.
    fn log(&self) {
        let Some(code) = self.code else {
            tracing::debug!(event = "push_sent", sent = self.sent, "a push was sent");
            return;
        };
        let platform = match (self.ios, self.android) {
            (true, true) => "both",
            (false, true) => "android",
            (true, false) => "ios",
            (false, false) => "none",
        };
        tracing::warn!(
            event = "push_failed",
            code,
            platform,
            failed = self.failed,
            disabled = self.disabled,
            "a push to some devices failed"
        );
    }
}

/// The warnings of each start of `serve` (rulings 11 and 17). The reads are synchronous: the start is, and it holds the
/// lock of the data directory.
pub fn warn_at_start(settings: &PushSettings, public_host: &str, auth: &Auth) {
    match settings.transport {
        PushTransport::Capture => {
            if !ferrobase_mail::smtp::is_loopback_host(public_host) {
                tracing::warn!("push.transport is capture: this public server sends no push");
            }
        }
        PushTransport::Send => {
            let apns_set = settings.apns.is_some();
            if !apns_set {
                tracing::warn!("push.transport is send and the keys of APNs are not set: each iOS push fails until they are set");
            } else if !secret_is_set(auth, APNS_KEY) {
                tracing::warn!(
                    "push.apns.teamId, push.apns.keyId and push.apns.topic are set and the secret push.apns.key is not: each iOS push fails until the secret is set"
                );
            }
            if !secret_is_set(auth, FCM_ACCOUNT) {
                tracing::warn!(
                    "push.transport is send and the secret push.fcm.serviceAccount is not set: each Android push fails until the secret is set"
                );
            }
        }
    }
}

/// True when the secret `key` has a value. A secret that cannot be read is a `warn` line and counts as not set.
fn secret_is_set(auth: &Auth, key: &str) -> bool {
    match auth.secrets().get(auth, key) {
        Ok(found) => found.is_some(),
        Err(_) => {
            tracing::warn!("a push secret cannot be read: each push of its platform fails until it can be");
            false
        }
    }
}
