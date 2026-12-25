//! The fan-out (ruling 12): at most `in_flight` device requests in the process, a deadline for each device and one for
//! the call, all on the clock of the database.
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use ferrobase_data::Clock;
#[cfg(feature = "test-support")]
use std::sync::PoisonError;

use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use zeroize::Zeroizing;

use crate::apns::{Apns, DeviceAddress};
use crate::capture::{Capture, CapturedPush};
use crate::deadline::before;
use crate::fcm::Fcm;
use crate::message::PushMessage;
use crate::{Delivery, Environment, Platform};

/// One call sends to at most this many devices (the caller checks).
pub const MAX_DEVICES_PER_CALL: usize = 500;

/// One device to send to. `Debug`: the id and the platform.
#[derive(Clone)]
pub struct PushTarget {
    /// The id of the device row.
    pub id: String,
    /// The id of the user of the device.
    pub user: String,
    /// The platform of the device.
    pub platform: Platform,
    /// The APNs environment (`Production` for Android).
    pub environment: Environment,
    /// The bundle id or the package name.
    pub bundle: String,
    /// The device token.
    pub token: Zeroizing<String>,
}

impl fmt::Debug for PushTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PushTarget").field("id", &self.id).field("platform", &self.platform).finish_non_exhaustive()
    }
}

/// Where the pushes go.
pub enum Transport {
    /// The capture file.
    Capture(Arc<Capture>),
    /// The services; a platform with `None` is not set up.
    Send {
        /// The APNs client.
        apns: Option<Arc<Apns>>,
        /// The FCM client.
        fcm: Option<Arc<Fcm>>,
    },
}

/// The bounds of the fan-out (ruling 12).
#[derive(Debug, Clone, Copy)]
pub struct PushLimits {
    /// The device requests that run at one time.
    pub in_flight: usize,
    /// The time of one call.
    pub call_limit: Duration,
}

impl Default for PushLimits {
    fn default() -> PushLimits {
        PushLimits { in_flight: 16, call_limit: Duration::from_secs(60) }
    }
}

/// The end of one device. `Debug`: the id and the delivery.
pub struct Outcome {
    /// The id of the device row.
    pub id: String,
    /// The device token (the caller needs it to disable the right row).
    pub token: Zeroizing<String>,
    /// How it ended.
    pub delivery: Delivery,
}

impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outcome").field("id", &self.id).field("delivery", &self.delivery).finish_non_exhaustive()
    }
}

/// The fan-out.
pub struct Pusher {
    transport: Transport,
    clock: Arc<dyn Clock>,
    permits: Arc<tokio::sync::Semaphore>,
    limits: PushLimits,
    #[cfg(feature = "test-support")]
    panics: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl Pusher {
    /// A fan-out over `transport`.
    #[must_use]
    pub fn new(transport: Transport, clock: Arc<dyn Clock>, limits: PushLimits) -> Pusher {
        // No permit would hold every send until its deadline.
        let permits = Arc::new(tokio::sync::Semaphore::new(limits.in_flight.max(1)));
        Pusher {
            transport,
            clock,
            permits,
            limits,
            #[cfg(feature = "test-support")]
            panics: std::sync::Mutex::default(),
        }
    }

    /// Each send to the device `id` panics, after it took its permit (a test of the guard of the fan-out).
    #[cfg(feature = "test-support")]
    pub fn panic_for_device(&self, id: &str) {
        self.panics.lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_owned());
    }

    /// `capture` or `send`.
    #[must_use]
    pub fn transport_name(&self) -> &'static str {
        match self.transport {
            Transport::Capture(_) => "capture",
            Transport::Send { .. } => "send",
        }
    }

    /// The last captured pushes; empty with `send`.
    #[must_use]
    pub fn captured(&self) -> Vec<CapturedPush> {
        match &self.transport {
            Transport::Capture(capture) => capture.last(),
            Transport::Send { .. } => Vec::new(),
        }
    }

    /// Sends `message` to each of `targets` (at most [`MAX_DEVICES_PER_CALL`]; the caller checks), in the order of
    /// `targets` in the result. A device that did not end before the end of the call is `Failed("timeout")`.
    pub async fn push(&self, message: &PushMessage, targets: Vec<PushTarget>) -> Vec<Outcome> {
        // Each device future starts at once, so the time until the end of the call is the whole limit.
        let rest = self.limits.call_limit;
        let mut deliveries = vec![Delivery::Failed("timeout"); targets.len()];
        {
            let mut pending = FuturesUnordered::new();
            for (index, target) in targets.iter().enumerate() {
                pending.push(async move {
                    // A panic in one device must not drop the outcomes of the others: they are sent already.
                    let guarded = AssertUnwindSafe(self.deliver(message, target)).catch_unwind();
                    let delivery = match before(self.clock.as_ref(), rest, guarded).await {
                        Some(Ok(delivery)) => delivery,
                        Some(Err(_)) => Delivery::Failed("internal"),
                        None => Delivery::Failed("timeout"),
                    };
                    (index, delivery)
                });
            }
            while let Some((index, delivery)) = pending.next().await {
                if let Some(slot) = deliveries.get_mut(index) {
                    *slot = delivery;
                }
            }
        }
        targets.into_iter().zip(deliveries).map(|(target, delivery)| Outcome { id: target.id, token: target.token, delivery }).collect()
    }

    /// One device: waits for a permit, then sends.
    async fn deliver(&self, message: &PushMessage, target: &PushTarget) -> Delivery {
        let Ok(_permit) = Arc::clone(&self.permits).acquire_owned().await else {
            return Delivery::Failed("unavailable");
        };
        #[cfg(feature = "test-support")]
        assert!(!self.panics.lock().unwrap_or_else(PoisonError::into_inner).contains(&target.id), "a test panic in one device");
        match &self.transport {
            Transport::Capture(capture) => self.capture(capture, message, target).await,
            Transport::Send { apns, fcm } => match target.platform {
                Platform::Ios => match apns {
                    Some(apns) => apns.send(DeviceAddress { token: &target.token, environment: target.environment }, message).await,
                    None => Delivery::Failed("not_configured"),
                },
                Platform::Android => match fcm {
                    Some(fcm) => fcm.send(&target.token, message).await,
                    None => Delivery::Failed("not_configured"),
                },
            },
        }
    }

    async fn capture(&self, capture: &Arc<Capture>, message: &PushMessage, target: &PushTarget) -> Delivery {
        let Some(push) = captured_push(self.clock.now_ms(), message, target) else {
            return Delivery::Failed("capture");
        };
        let capture = Arc::clone(capture);
        // The write blocks on the disk.
        match ferrobase_spawn::spawn_blocking(move || capture.write(push)).await {
            Ok(Ok(())) => Delivery::Sent,
            _ => Delivery::Failed("capture"),
        }
    }
}

/// The line of one device. It has no token; the iOS headers have no `authorization` and no `apns-topic`.
fn captured_push(at: i64, message: &PushMessage, target: &PushTarget) -> Option<CapturedPush> {
    let payload = match target.platform {
        Platform::Ios => {
            let headers = message.apns_headers(at);
            let mut map = serde_json::Map::new();
            map.insert("apns-push-type".into(), headers.push_type.into());
            map.insert("apns-priority".into(), headers.priority.into());
            if let Some(expiration) = headers.expiration {
                map.insert("apns-expiration".into(), expiration.into());
            }
            if let Some(collapse_id) = headers.collapse_id {
                map.insert("apns-collapse-id".into(), collapse_id.into());
            }
            let body: serde_json::Value = ferrobase_json::from_slice(message.apns_body()).ok()?;
            serde_json::json!({ "headers": map, "body": body })
        }
        Platform::Android => message.fcm_message_without_token(),
    };
    Some(CapturedPush {
        at,
        device: target.id.clone(),
        user: target.user.clone(),
        platform: target.platform.as_str(),
        environment: target.environment.as_str(),
        bundle: target.bundle.clone(),
        payload,
    })
}
