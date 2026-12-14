//! Push notifications (part 1e-7): the message, its checks and the payloads of APNs and FCM.
pub mod apns;
pub mod capture;
pub mod deadline;
pub mod endpoints;
pub mod error;
pub mod fcm;
mod http;
pub mod message;
mod pem;
pub mod pusher;
pub mod secret;
#[cfg(feature = "test-support")]
pub mod test_server;

pub use error::PushError;

/// The platform of a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Apple, through APNs.
    Ios,
    /// Google, through FCM.
    Android,
}

impl Platform {
    /// The stored word of the platform.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Ios => "ios",
            Platform::Android => "android",
        }
    }

    /// The platform of a stored word.
    #[must_use]
    pub fn parse(text: &str) -> Option<Platform> {
        match text {
            "ios" => Some(Platform::Ios),
            "android" => Some(Platform::Android),
            _ => None,
        }
    }
}

/// The APNs environment of a device (`android` is always `Production`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    /// The production host.
    Production,
    /// The sandbox host.
    Sandbox,
}

impl Environment {
    /// The stored word of the environment.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Environment::Production => "production",
            Environment::Sandbox => "sandbox",
        }
    }

    /// The environment of a stored word.
    #[must_use]
    pub fn parse(text: &str) -> Option<Environment> {
        match text {
            "production" => Some(Environment::Production),
            "sandbox" => Some(Environment::Sandbox),
            _ => None,
        }
    }
}

/// Why a device is disabled (ruling 16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisableReason {
    /// The service says the device is gone.
    Unregistered,
    /// The service says the token is not valid.
    BadToken,
}

impl DisableReason {
    /// The stored word of the reason.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            DisableReason::Unregistered => "unregistered",
            DisableReason::BadToken => "bad_token",
        }
    }
}

/// The end of one device request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The service took the notification.
    Sent,
    /// The service did not take it; the code is a fixed word (ruling 18).
    Failed(&'static str),
    /// The service calls the device invalid: it is disabled (ruling 16).
    Invalid(DisableReason),
}
