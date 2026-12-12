//! The LAN listener of `ferrobase dev` (spec 13): the values of `--lan` and `--device`, and the lists of the listener.
use std::net::IpAddr;

use super::guard;

/// The LAN listener of `ferrobase dev` (spec 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lan {
    /// The one address of this machine that the listener binds.
    pub address: IpAddr,
    /// The peers that the listener answers: each other peer gets 403.
    pub devices: Vec<IpAddr>,
}

/// Why the values of `--lan` and `--device` are refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LanError {
    /// `--lan` with no `--device`.
    #[error("--lan needs one or more --device <IP>: the LAN listener answers only the devices that you name")]
    NoDevice,
    /// `--device` with no `--lan`.
    #[error("--device needs --lan <address>")]
    NoLan,
    /// `--lan` is a name or other text.
    #[error("--lan {0}: not an IP address (a name is not accepted)")]
    NotAnAddress(String),
    /// `--lan` is a wildcard, a loopback, or a public address.
    #[error("--lan {0}: only a private or link-local address of this machine is accepted, never 0.0.0.0, a loopback or a public address")]
    NotPrivate(IpAddr),
    /// No interface of the machine has the `--lan` address.
    #[error("--lan {0}: no interface of this machine has this address")]
    NotOurs(IpAddr),
    /// A `--device` that is not a private or link-local IP address.
    #[error("--device {0}: not a private or link-local IP address")]
    BadDevice(String),
    /// More than [`MAX_DEVICES`] different `--device` addresses.
    #[error("--device: at most 16 addresses")]
    TooMany,
    /// `--lan` with `--insecure-dev-auth`.
    #[error(
        "--lan cannot be used with --insecure-dev-auth: an unverified user id must not be reachable from a network. The LAN listener needs sign-in (part 1c)"
    )]
    InsecureAuth,
}

/// The most `--device` addresses.
pub const MAX_DEVICES: usize = 16;

/// True for 10/8, 172.16/12, 192.168/16, 169.254/16, fc00::/7, fe80::/10. An IPv4-mapped IPv6 address is judged as its
/// IPv4 address.
#[must_use]
pub fn is_private(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
        }
    }
}

/// The pure part: parses and judges the texts.
///
/// # Errors
///
/// The first [`LanError`] that the values give, except `NotOurs` (see [`check_ours`]).
pub fn parse(lan: Option<&str>, devices: &[String], insecure_dev_auth: bool) -> Result<Option<Lan>, LanError> {
    let Some(lan) = lan else {
        return if devices.is_empty() { Ok(None) } else { Err(LanError::NoLan) };
    };
    let address: IpAddr = lan.parse().map_err(|_| LanError::NotAnAddress(lan.to_string()))?;
    if !is_private(address) {
        return Err(LanError::NotPrivate(address));
    }
    let address = address.to_canonical();
    if devices.is_empty() {
        return Err(LanError::NoDevice);
    }
    let mut listed: Vec<IpAddr> = Vec::new();
    for text in devices {
        let device = text.parse::<IpAddr>().ok().filter(|device| is_private(*device)).ok_or_else(|| LanError::BadDevice(text.clone()))?;
        let device = device.to_canonical();
        if !listed.contains(&device) {
            listed.push(device);
        }
    }
    if listed.len() > MAX_DEVICES {
        return Err(LanError::TooMany);
    }
    // Last: the binary always has `--insecure-dev-auth` until part 1c, so each other refusal must show first.
    if insecure_dev_auth {
        return Err(LanError::InsecureAuth);
    }
    Ok(Some(Lan { address, devices: listed }))
}

/// The part that asks the machine: no interface with the address is `Err(NotOurs)`.
///
/// # Errors
///
/// `LanError::NotOurs`.
pub fn check_ours(lan: &Lan) -> Result<(), LanError> {
    // A bind passes only for an address that an interface has.
    std::net::UdpSocket::bind((lan.address, 0)).map(|_| ()).map_err(|_| LanError::NotOurs(lan.address))
}

impl Lan {
    /// The lists of the LAN listener for `port`.
    #[must_use]
    pub fn lists(&self, port: u16) -> guard::Lists {
        let host = match self.address {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        guard::Lists { port, hosts: vec![host], peers: Some(self.devices.clone()) }
    }
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;

    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn texts(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    /// The first and last address of each private range, and the address before and after each range.
    #[test]
    fn is_private_judges_each_range_at_its_edges() {
        let private = [
            "10.0.0.0",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.0.0",
            "192.168.255.255",
            "169.254.0.0",
            "169.254.255.255",
            "fc00::",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fe80::",
            "febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "::ffff:192.168.1.1",
        ];
        for address in private {
            assert!(is_private(ip(address)), "{address}");
        }
        let public = [
            "9.255.255.255",
            "11.0.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "0.0.0.0",
            "127.0.0.1",
            "8.8.8.8",
            "100.64.0.1",
            "::",
            "::1",
            "2001:db8::1",
            "fbff::",
            "fec0::",
            "::ffff:8.8.8.8",
            "224.0.0.1",
            "ff02::1",
            "255.255.255.255",
        ];
        for address in public {
            assert!(!is_private(ip(address)), "{address}");
        }
    }

    #[test]
    fn no_flag_is_no_lan() {
        assert_eq!(parse(None, &[], false), Ok(None));
        // `--insecure-dev-auth` alone is no LAN listener.
        assert_eq!(parse(None, &[], true), Ok(None));
    }

    #[test]
    fn lan_with_no_device_is_refused() {
        assert_eq!(parse(Some("192.168.1.2"), &[], false), Err(LanError::NoDevice));
    }

    #[test]
    fn device_with_no_lan_is_refused() {
        assert_eq!(parse(None, &texts(&["192.168.1.7"]), false), Err(LanError::NoLan));
    }

    #[test]
    fn lan_must_be_an_ip_address_not_a_name() {
        for text in ["localhost", "my-mac.local", "", "192.168.1", "192.168.1.2:80", "192.168.1.2/24", " 192.168.1.2"] {
            assert_eq!(parse(Some(text), &texts(&["192.168.1.7"]), false), Err(LanError::NotAnAddress(text.to_string())), "{text}");
        }
    }

    #[test]
    fn lan_must_be_private_never_wildcard_loopback_or_public() {
        for text in ["0.0.0.0", "::", "127.0.0.1", "::1", "8.8.8.8", "100.64.0.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert_eq!(parse(Some(text), &texts(&["192.168.1.7"]), false), Err(LanError::NotPrivate(ip(text))), "{text}");
        }
    }

    #[test]
    fn a_device_must_be_private_or_link_local() {
        for text in ["8.8.8.8", "0.0.0.0", "127.0.0.1", "device.local", "", "192.168.1.7/32", "::1"] {
            assert_eq!(
                parse(Some("192.168.1.2"), &texts(&["192.168.1.7", text]), false),
                Err(LanError::BadDevice(text.to_string())),
                "{text}"
            );
        }
    }

    #[test]
    fn more_than_sixteen_devices_are_refused() {
        let many = |count: u8| (1..=count).map(|n| format!("192.168.1.{n}")).collect::<Vec<_>>();
        assert_eq!(parse(Some("192.168.1.200"), &many(17), false), Err(LanError::TooMany));
        let lan = parse(Some("192.168.1.200"), &many(16), false).unwrap().unwrap();
        assert_eq!(lan.devices.len(), MAX_DEVICES);
        let lan = parse(Some("192.168.1.200"), &many(1), false).unwrap().unwrap();
        assert_eq!(lan, Lan { address: ip("192.168.1.200"), devices: vec![ip("192.168.1.1")] });
    }

    #[test]
    fn insecure_dev_auth_with_a_good_lan_is_refused() {
        assert_eq!(parse(Some("192.168.1.2"), &texts(&["192.168.1.7"]), true), Err(LanError::InsecureAuth));
    }

    /// Each other refusal comes before `InsecureAuth`: the binary always has `--insecure-dev-auth`, so the developer
    /// sees the first thing to change.
    #[test]
    fn the_other_refusals_come_before_the_auth_refusal() {
        assert_eq!(parse(Some("192.168.1.2"), &[], true), Err(LanError::NoDevice));
        assert_eq!(parse(None, &texts(&["192.168.1.7"]), true), Err(LanError::NoLan));
        assert_eq!(parse(Some("8.8.8.8"), &texts(&["192.168.1.7"]), true), Err(LanError::NotPrivate(ip("8.8.8.8"))));
    }

    #[test]
    fn a_device_can_be_given_two_times_and_is_one_entry() {
        let lan =
            parse(Some("192.168.1.2"), &texts(&["192.168.1.7", "192.168.1.7", "::ffff:192.168.1.7", "fd00::7"]), false).unwrap().unwrap();
        assert_eq!(lan.devices, [ip("192.168.1.7"), ip("fd00::7")]);
    }

    #[test]
    fn the_lists_of_a_lan_listener() {
        let lan = Lan { address: ip("192.168.1.2"), devices: vec![ip("192.168.1.7"), ip("fd00::7")] };
        let lists = lan.lists(4321);
        assert_eq!(lists.port, 4321);
        assert_eq!(lists.hosts, ["192.168.1.2"]);
        assert_eq!(lists.peers, Some(vec![ip("192.168.1.7"), ip("fd00::7")]));
        let v6 = Lan { address: ip("fd00::2"), devices: vec![ip("fd00::7")] };
        assert_eq!(v6.lists(1).hosts, ["[fd00::2]"]);
    }

    /// An address that no interface has: the test finds a private address whose bind fails.
    #[test]
    fn an_address_that_no_interface_has_is_not_ours() {
        let free = ["10.255.255.254", "172.31.255.254", "192.168.255.254"]
            .into_iter()
            .find(|address| UdpSocket::bind((ip(address), 0)).is_err())
            .expect("this test needs a private address that this machine does not have");
        let lan = Lan { address: ip(free), devices: vec![ip("192.168.1.7")] };
        assert_eq!(check_ours(&lan), Err(LanError::NotOurs(ip(free))));
    }

    #[test]
    fn an_address_of_this_machine_is_ours() {
        let lan = Lan { address: ip("127.0.0.1"), devices: vec![ip("192.168.1.7")] };
        assert_eq!(check_ours(&lan), Ok(()));
    }
}
