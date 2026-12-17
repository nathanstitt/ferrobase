//! The listeners of Rust packages (plan 4b, ruling 19): the key `listeners.bind`, its parse, its checks against the
//! installed packages and the ports of the server, and the sockets that it binds for the active packages.
//!
//! No `static` holds any of it: the sockets are a value that the start hands to `start_rust_packages`.
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};

use anyhow::{anyhow, bail};
use ferrobase_config::{KeySpec, Layers, Place, Raw, Registry};
use ferrobase_data::PackageName;
use ferrobase_packages::manifest::is_listener_name;
use ferrobase_packages::rust::ListenerDecl;

use crate::app::App;
use crate::rust_runtime::PackageState;
use crate::tls_settings::{TlsModeSetting, TlsSettings};

/// The most values that `listeners.bind` takes.
const MAX_BINDS: usize = 64;

/// The key `listeners.bind` (ruling 19).
pub const KEYS: &[KeySpec] = &[KeySpec { key: "listeners.bind", place: Place::Deployment, repeat: true }];

/// One bind: `<package>.<name>=<address>:<port>/plain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerBind {
    /// The package that declares the listener.
    pub package: PackageName,
    /// The short name of the listener.
    pub name: String,
    /// A loopback address and a port (0 is a free port).
    pub address: SocketAddr,
}

/// Parses the values of `listeners.bind`.
///
/// # Errors
/// `listener_needs_tls` (the short form, no `/plain`, or an address that is not loopback); `invalid_config` for
/// another form; more than 64 values.
pub fn parse_binds(values: &[String]) -> anyhow::Result<Vec<ListenerBind>> {
    if values.len() > MAX_BINDS {
        bail!("invalid_config: listeners.bind takes at most {MAX_BINDS} values");
    }
    values.iter().map(|value| parse_one(value)).collect()
}

fn invalid(value: &str, rule: &str) -> anyhow::Error {
    anyhow!("invalid_config: the bind \"{value}\" of listeners.bind {rule}")
}

fn parse_one(value: &str) -> anyhow::Result<ListenerBind> {
    let (full, rest) = match value.split_once('=') {
        Some((full, rest)) => (full, Some(rest)),
        None => (value, None),
    };
    let (package, name) = full
        .split_once('.')
        .and_then(|(package, name)| Some((PackageName::parse(package).ok()?, name)))
        .filter(|(_, name)| is_listener_name(name))
        .ok_or_else(|| invalid(value, "must start with <package>.<name>: a package name, a dot and a listener name"))?;
    let tls = |why: &str| anyhow!("listener_needs_tls: the bind \"{value}\" of listeners.bind {why}; TLS binds come later");
    let Some(rest) = rest else { return Err(tls("has no address: the form <package>.<name> is for TLS")) };
    let Some(address) = rest.strip_suffix("/plain") else { return Err(tls("does not end with /plain")) };
    let address: SocketAddr = address.parse().map_err(|_| invalid(value, "must have an IP address and a port: <address>:<port>/plain"))?;
    if !address.ip().is_loopback() {
        return Err(tls("has an address that is not loopback: a plain listener is for the loopback only"));
    }
    Ok(ListenerBind { package, name: name.to_owned(), address })
}

/// The binds of the layers: the values of `listeners.bind`, each text split at commas (an env value has one text).
///
/// # Errors
/// The error of [`parse_binds`], with the source of the value; a value that is not a list of texts.
pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<Vec<ListenerBind>> {
    let Some((raw, source)) = layers.raw(registry, "listeners.bind") else { return Ok(Vec::new()) };
    let Raw::Texts(texts) = raw else {
        bail!("invalid_config: listeners.bind must be a list of texts ({})", source.describe("listeners.bind"))
    };
    let values: Vec<String> =
        texts.iter().flat_map(|text| text.split(',')).map(|item| item.trim().to_owned()).filter(|item| !item.is_empty()).collect();
    parse_binds(&values).map_err(|error| anyhow!("{error} ({})", source.describe("listeners.bind")))
}

/// What the start holds after the binds: the sockets for `start_rust_packages` and the ports for the ready line.
#[derive(Debug, Default)]
pub struct Bound {
    /// The bound sockets, non-blocking, by package and short name (a name is only unique inside its package).
    pub sockets: BTreeMap<PackageName, BTreeMap<String, TcpListener>>,
    /// The port of each bound socket, by full name (`fbtest.greet`).
    pub ports: BTreeMap<String, u16>,
}

/// True when a socket on `a` and a socket on `b` can take the same port: the same address, or one that is unspecified.
fn addresses_overlap(a: IpAddr, b: IpAddr) -> bool {
    a == b || a.is_unspecified() || b.is_unspecified()
}

/// True when both ports are nonzero (0 is a free port, each one differs) and equal.
fn same_port(a: u16, b: u16) -> bool {
    a != 0 && a == b
}

fn declared<'a>(app: &'a App, bind: &ListenerBind) -> Option<&'a ListenerDecl> {
    let package = app.packages.iter().find(|package| package.name == bind.package)?;
    package.rust()?.decl().listeners.iter().find(|listener| listener.name == bind.name)
}

/// The ports that the server itself holds, with the addresses that they use: `serve` on 127.0.0.1, and `tls.port` and
/// `tls.httpPort` on `tls.bind` when TLS is on.
fn server_ports(http_port: u16, tls: &TlsSettings) -> Vec<(&'static str, u16, Vec<IpAddr>)> {
    let mut held = vec![("the HTTP port", http_port, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])];
    if tls.on() {
        held.push(("tls.port", tls.port, tls.bind.clone()));
        if let TlsModeSetting::Acme { http_port, challenge: ferrobase_tls::acme::ChallengeKind::Http01, .. } = &tls.mode {
            held.push(("tls.httpPort", *http_port, tls.bind.clone()));
        }
    }
    held
}

/// Checks each bind (ruling 19; B22): the name is declared by an installed Rust package; a name is given one time, or its
/// ports differ; no nonzero port is used two times, or by the server, on overlapping addresses.
///
/// # Errors
/// `listener_unknown`, `listener_port_conflict`, or `invalid_config` for a name that is bound two times.
pub fn check_binds(app: &App, binds: &[ListenerBind], http_port: u16, tls: &TlsSettings) -> anyhow::Result<()> {
    let held = server_ports(http_port, tls);
    for (at, bind) in binds.iter().enumerate() {
        let full = format!("{}.{}", bind.package, bind.name);
        if declared(app, bind).is_none() {
            bail!("listener_unknown: no installed Rust package declares the listener {full}");
        }
        let (address, port) = (bind.address.ip(), bind.address.port());
        for other in &binds[..at] {
            let overlap = same_port(port, other.address.port()) && addresses_overlap(address, other.address.ip());
            if overlap {
                bail!(
                    "listener_port_conflict: the binds of {full} and of {}.{} use the port {port} on overlapping addresses",
                    other.package,
                    other.name
                );
            }
            if other.package == bind.package && other.name == bind.name {
                bail!("invalid_config: the listener {full} is bound two times in listeners.bind; give it one bind");
            }
        }
        for (what, held_port, addresses) in &held {
            if same_port(port, *held_port) && addresses.iter().any(|held_address| addresses_overlap(address, *held_address)) {
                bail!("listener_port_conflict: the bind of {full} uses the port {port}, which {what} uses on an overlapping address");
            }
        }
    }
    Ok(())
}

/// Checks the binds, then binds each one of an active package (non-blocking, so that the package can give it to its
/// runtime) and notes each one of an inactive package. Nothing binds before each check passed.
///
/// # Errors
/// An error of [`check_binds`], or `listener_bind` with the error of the OS.
pub fn bind(app: &App, binds: &[ListenerBind], states: &[PackageState], http_port: u16, tls: &TlsSettings) -> anyhow::Result<Bound> {
    check_binds(app, binds, http_port, tls)?;
    let mut bound = Bound::default();
    for bind in binds {
        let full = format!("{}.{}", bind.package, bind.name);
        let active = states.iter().any(|state| state.package == bind.package.to_string() && state.state == "active");
        if !active {
            tracing::info!(event = "listener_not_bound", name = %full, reason = "inactive", "listener_not_bound: the package {} is inactive, so {full} is not bound", bind.package);
            continue;
        }
        let socket = TcpListener::bind(bind.address)
            .and_then(|socket| socket.set_nonblocking(true).map(|()| socket))
            .map_err(|error| anyhow!("listener_bind: cannot bind {full} to {}: {error}", bind.address))?;
        let address = socket.local_addr().map_err(|error| anyhow!("listener_bind: cannot read the address of {full}: {error}"))?;
        tracing::info!(event = "listener_bound", name = %full, address = %address.ip(), port = address.port(), tls = false, "listener_bound: {full} listens on {address}");
        bound.ports.insert(full, address.port());
        bound.sockets.entry(bind.package.clone()).or_default().insert(bind.name.clone(), socket);
    }
    Ok(bound)
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
    use super::parse_binds;

    fn values(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    fn code_of(texts: &[&str]) -> String {
        let message = parse_binds(&values(texts)).map_or_else(|error| error.to_string(), |_| String::from("(passed)"));
        message.split(':').next().unwrap_or_default().to_owned()
    }

    /// N5: a bind of the loopback of each family passes, with its parts.
    #[test]
    fn a_loopback_bind_passes() {
        let binds = parse_binds(&values(&["fbtest.greet=[::1]:1993/plain", "fbtest.mail-in=127.0.0.1:0/plain"])).unwrap();
        assert_eq!(binds.len(), 2);
        assert_eq!(
            (binds[0].package.to_string(), binds[0].name.as_str(), binds[0].address.to_string()),
            ("fbtest".into(), "greet", "[::1]:1993".into())
        );
        assert_eq!((binds[1].name.as_str(), binds[1].address.port()), ("mail-in", 0));
        assert!(parse_binds(&[]).unwrap().is_empty());
    }

    /// N5: the forms that TLS will serve are `listener_needs_tls`.
    #[test]
    fn the_tls_forms_need_tls() {
        for text in [
            "fbtest.greet",
            "fbtest.greet=127.0.0.1:1993",
            "fbtest.greet=127.0.0.1:1993/tls",
            "fbtest.greet=0.0.0.0:1993/plain",
            "fbtest.greet=[::]:1993/plain",
            "fbtest.greet=10.0.0.5:1993/plain",
        ] {
            assert_eq!(code_of(&[text]), "listener_needs_tls", "{text}");
        }
    }

    /// N5: each other bad form is `invalid_config`.
    #[test]
    fn the_other_bad_forms_are_invalid() {
        for text in [
            "Fbtest.greet=127.0.0.1:1993/plain",
            "fbtest=127.0.0.1:1993/plain",
            "fbtest.=127.0.0.1:1993/plain",
            "fbtest.Greet=127.0.0.1:1993/plain",
            "fbtest.1greet=127.0.0.1:1993/plain",
            "fbtest.greet=127.0.0.1/plain",
            "fbtest.greet=localhost:1993/plain",
            "fbtest.greet=127.0.0.1:99999/plain",
            "fbtest.a.b=127.0.0.1:1993/plain",
            "=127.0.0.1:1993/plain",
        ] {
            assert_eq!(code_of(&[text]), "invalid_config", "{text}");
        }
    }

    /// N5: 64 values pass, 65 do not; the twin of the limit.
    #[test]
    fn at_most_64_values() {
        let one = "fbtest.greet=127.0.0.1:0/plain";
        assert_eq!(parse_binds(&vec![one.to_owned(); 64]).unwrap().len(), 64);
        let many = vec![one.to_owned(); 65];
        let error = parse_binds(&many).unwrap_err().to_string();
        assert!(error.starts_with("invalid_config"), "{error}");
    }
}
