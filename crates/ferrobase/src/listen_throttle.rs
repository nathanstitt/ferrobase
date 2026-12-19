//! The throttle of the new connections of a package listener (mail-1a, ruling 9): class L of the auth throttle, by the
//! address of the peer (`limit_key`: an IPv4 address, or the /64 of an IPv6 address). The listen layer calls it after its
//! caps, so a connection that a cap refuses does not spend the budget of its address.
use std::net::SocketAddr;
use std::sync::Arc;

use ferrobase_auth::http::address::limit_key;
use ferrobase_auth::throttle::{LimitClass, Throttle, ThrottleKey};
use ferrobase_listen::ConnThrottle;

/// Class L of the auth throttle as the throttle of a listener.
#[derive(Clone)]
pub struct AuthConnThrottle {
    throttle: Arc<Throttle>,
}

impl AuthConnThrottle {
    /// The throttle over `throttle` (the throttle of the auth service).
    #[must_use]
    pub fn new(throttle: Arc<Throttle>) -> AuthConnThrottle {
        AuthConnThrottle { throttle }
    }
}

impl ConnThrottle for AuthConnThrottle {
    fn admit(&self, peer: SocketAddr) -> bool {
        self.throttle.check(LimitClass::L, &ThrottleKey::Address(limit_key(peer.ip()))).is_ok()
    }
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
    use std::net::SocketAddr;
    use std::sync::Arc;

    use ferrobase_auth::settings::AuthSettings;
    use ferrobase_auth::throttle::{LimitClass, Throttle};
    use ferrobase_listen::ConnThrottle as _;
    use ferrobase_sync::test_support::TestClock;

    use super::AuthConnThrottle;

    /// A throttle with the limit 2 of class L, on a clock that does not move.
    fn limited() -> AuthConnThrottle {
        let layers = ferrobase_config::Layers {
            flags: vec![("http.publicUrl".into(), "https://app.example.test".into())],
            flag_names: AuthSettings::flag_names(),
            ..Default::default()
        };
        let settings = AuthSettings::load(&layers, &AuthSettings::test_registry()).unwrap();
        let clock = TestClock::at(1_700_000_000_000);
        AuthConnThrottle::new(Arc::new(Throttle::new(&settings, Arc::new(clock)).with_rule(LimitClass::L, 2)))
    }

    /// The third connection of one address is refused; another address, and another port of a refused address in the
    /// same /64 of IPv6, are counted by their own key and by the key of the group.
    #[test]
    fn class_l_counts_each_connection_of_an_address() {
        let throttle = limited();
        let peer: SocketAddr = "192.0.2.1:40000".parse().unwrap();
        assert!(throttle.admit(peer) && throttle.admit("192.0.2.1:40001".parse().unwrap()), "two connections pass");
        assert!(!throttle.admit(peer), "the third connection of the address is refused");
        assert!(throttle.admit("192.0.2.2:40000".parse().unwrap()), "another address has its own count");
        let (first, second, third) = ("[2001:db8::1]:1", "[2001:db8::2]:1", "[2001:db8::3]:1");
        assert!(throttle.admit(first.parse().unwrap()) && throttle.admit(second.parse().unwrap()));
        assert!(!throttle.admit(third.parse().unwrap()), "the addresses of one /64 share one count");
    }
}
