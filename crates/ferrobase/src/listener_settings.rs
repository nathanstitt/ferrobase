//! The listeners of Rust packages (plan 4b, ruling 19): the key `listeners.bind`, its parse, its checks against the
//! installed packages and the ports of the server, and the sockets that it binds for the active packages.
//!
//! No `static` holds any of it: the sockets are a value that the start hands to `start_rust_packages`.
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};

use anyhow::{anyhow, bail};
use ferrobase_config::{KeySpec, Layers, Level, Place, Raw, Registry};
use ferrobase_data::PackageName;
use ferrobase_listen::TlsMode;
use ferrobase_packages::manifest::is_listener_name;
use ferrobase_packages::rust::{ListenerDecl, ListenerTls};

use crate::app::App;
use crate::rust_runtime::{Activity, PackageState};
use crate::tls_settings::{TlsModeSetting, TlsSettings};

/// The most values that `listeners.bind` takes.
const MAX_BINDS: usize = 64;

/// The key `listeners.bind` (ruling 19). A key of the shard (plan 9-1, ruling 20): an org binds no socket.
pub const KEYS: &[KeySpec] = &[KeySpec { key: "listeners.bind", place: Place::Deployment, repeat: true, level: Level::Shard }];

/// The three forms of one bind (spec 8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindForm {
    /// `<package>.<name>`: each address of `tls.bind`, on the port of the declaration, with TLS.
    Short,
    /// `<package>.<name>=<address>:<port>`: one address, with TLS.
    Address(SocketAddr),
    /// `<package>.<name>=<address>:<port>/plain`: one loopback address, no TLS.
    Plain(SocketAddr),
}

/// One bind of `listeners.bind`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerBind {
    /// The package that declares the listener.
    pub package: PackageName,
    /// The short name of the listener.
    pub name: String,
    /// The form of the bind.
    pub form: BindForm,
}

impl ListenerBind {
    /// The full name of the listener, `<package>.<name>`.
    #[must_use]
    pub fn full(&self) -> String {
        format!("{}.{}", self.package, self.name)
    }

    /// The text of the value, as the operator wrote it.
    #[must_use]
    pub fn text(&self) -> String {
        match self.form {
            BindForm::Short => self.full(),
            BindForm::Address(address) => format!("{}={address}", self.full()),
            BindForm::Plain(address) => format!("{}={address}/plain", self.full()),
        }
    }
}

/// The addresses, the port and the mode of one bind, from its form, its declaration and the TLS settings (ruling 19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindPlan {
    /// The full name of the listener, `<package>.<name>`.
    pub full: String,
    /// One socket address for each socket to bind (the port 0 is a free port).
    pub addresses: Vec<SocketAddr>,
    /// The mode of the listener.
    pub mode: TlsMode,
    /// True when the addresses are the default of `tls.bind` (the short form, and no `tls.bind` is set): an IPv6 address
    /// that the host cannot bind is then left out, as `tls.port` does (B6).
    pub default_bind: bool,
}

/// Parses the values of `listeners.bind`. The checks that need the declaration or the TLS settings come in [`plan`].
///
/// # Errors
/// `listener_needs_tls` (a `/plain` address that is not loopback); `invalid_config` for another bad form; more than 64
/// values.
pub fn parse_binds(values: &[String]) -> anyhow::Result<Vec<ListenerBind>> {
    if values.len() > MAX_BINDS {
        return Err(crate::invalid_config(format!("listeners.bind takes at most {MAX_BINDS} values")));
    }
    values.iter().map(|value| parse_one(value)).collect()
}

fn invalid(value: &str, rule: &str) -> anyhow::Error {
    crate::invalid_config(format!("the bind \"{value}\" of listeners.bind {rule}"))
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
    let name = name.to_owned();
    let Some(rest) = rest else { return Ok(ListenerBind { package, name, form: BindForm::Short }) };
    let (address, plain) = match rest.strip_suffix("/plain") {
        Some(address) => (address, true),
        None => (rest, false),
    };
    let address: SocketAddr =
        address.parse().map_err(|_| invalid(value, "must have an IP address and a port: <address>:<port> or <address>:<port>/plain"))?;
    if !plain {
        return Ok(ListenerBind { package, name, form: BindForm::Address(address) });
    }
    if !address.ip().is_loopback() {
        return Err(anyhow!(
            "listener_needs_tls: the bind \"{value}\" of listeners.bind has an address that is not loopback: a plain listener is for the loopback only"
        ));
    }
    Ok(ListenerBind { package, name, form: BindForm::Plain(address) })
}

/// The binds of the layers: the values of `listeners.bind`, each text split at commas (an env value has one text).
///
/// # Errors
/// The error of [`parse_binds`], with the source of the value; a value that is not a list of texts.
pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<Vec<ListenerBind>> {
    let Some((raw, source)) = layers.raw(registry, "listeners.bind") else { return Ok(Vec::new()) };
    let Raw::Texts(texts) = raw else {
        return Err(crate::invalid_config(format!("listeners.bind must be a list of texts ({})", source.describe("listeners.bind"))));
    };
    let values: Vec<String> =
        texts.iter().flat_map(|text| text.split(',')).map(|item| item.trim().to_owned()).filter(|item| !item.is_empty()).collect();
    // The source joins the message; a refusal keeps its type, so that a shard reads its code.
    parse_binds(&values).map_err(|error| match error.downcast_ref::<crate::StartRefusal>() {
        Some(refusal) => {
            crate::StartRefusal::new(refusal.code, format!("{} ({})", refusal.message, source.describe("listeners.bind"))).into()
        }
        None => anyhow!("{error} ({})", source.describe("listeners.bind")),
    })
}

/// What the start holds after the binds: the sockets for `start_rust_packages` and the ports for the ready line.
#[derive(Debug, Default)]
pub struct Bound {
    /// The bound sockets, non-blocking, by package and short name (a name is only unique inside its package).
    pub sockets: Sockets,
    /// The port of each bound socket, by full name (`fbtest.greet`).
    pub ports: BTreeMap<String, u16>,
}

/// The sockets of each package, by package and short name, with the mode of each listener: what `start_rust_packages`
/// takes. A name has one socket for each address of its bind.
pub type Sockets = BTreeMap<PackageName, BTreeMap<String, (Vec<TcpListener>, TlsMode)>>;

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

/// The plan of each bind (ruling 19): the name must be declared by an installed Rust package (a JS package declares no
/// listener, ruling 21). `Plain` keeps the loopback rule of the parse. `Short` and `Address` need `tls.mode` `acme` or
/// `files` and a declaration with a TLS mode; the short form takes each address of `tls.bind` and the port of the
/// declaration (with the default `tls.bind`, the bind leaves out an IPv6 address that the host cannot bind; B6).
///
/// # Errors
/// `listener_unknown`, `listener_needs_tls`.
pub fn plan(app: &App, binds: &[ListenerBind], tls: &TlsSettings) -> anyhow::Result<Vec<BindPlan>> {
    binds.iter().map(|bind| plan_one(app, bind, tls)).collect()
}

fn plan_one(app: &App, bind: &ListenerBind, tls: &TlsSettings) -> anyhow::Result<BindPlan> {
    let full = bind.full();
    let Some(decl) = declared(app, bind) else {
        bail!("listener_unknown: no installed Rust package declares the listener {full}");
    };
    let needs_tls = |rule: &str| {
        anyhow!("listener_needs_tls: the bind \"{}\" of listeners.bind {rule} (key listeners.bind, value {})", bind.text(), bind.text())
    };
    let address = match bind.form {
        BindForm::Plain(address) => return Ok(BindPlan { full, addresses: vec![address], mode: TlsMode::Plain, default_bind: false }),
        BindForm::Address(address) => Some(address),
        BindForm::Short => None,
    };
    let mode = match decl.tls {
        ListenerTls::None => return Err(needs_tls("is a TLS form, but the listener has no TLS mode: it takes the /plain form only")),
        ListenerTls::Implicit => TlsMode::Implicit,
        ListenerTls::StartTls => TlsMode::StartTls,
    };
    if !tls.on() {
        return Err(needs_tls("is a TLS form: it needs tls.mode acme or files"));
    }
    let (addresses, default_bind) = match address {
        Some(address) => (vec![address], false),
        None => (tls.bind.iter().map(|ip| SocketAddr::new(*ip, decl.port)).collect(), tls.default_bind),
    };
    Ok(BindPlan { full, addresses, mode, default_bind })
}

/// Plans and checks each bind (ruling 19; B22): a name is given one time, or its ports differ; no nonzero port is used
/// two times, or by the server, on overlapping addresses. Each address of each plan is compared.
fn checked(app: &App, binds: &[ListenerBind], http_port: u16, tls: &TlsSettings) -> anyhow::Result<Vec<BindPlan>> {
    let plans = plan(app, binds, tls)?;
    let held = server_ports(http_port, tls);
    for (at, plan) in plans.iter().enumerate() {
        for address in &plan.addresses {
            let (ip, port) = (address.ip(), address.port());
            for other in &plans[..at] {
                let overlap = other.addresses.iter().any(|taken| same_port(port, taken.port()) && addresses_overlap(ip, taken.ip()));
                if overlap {
                    bail!(
                        "listener_port_conflict: the binds of {} and of {} use the port {port} on overlapping addresses",
                        plan.full,
                        other.full
                    );
                }
            }
            for (what, held_port, addresses) in &held {
                if same_port(port, *held_port) && addresses.iter().any(|held_address| addresses_overlap(ip, *held_address)) {
                    bail!(
                        "listener_port_conflict: the bind of {} uses the port {port}, which {what} uses on an overlapping address",
                        plan.full
                    );
                }
            }
        }
        if plans[..at].iter().any(|other| other.full == plan.full) {
            return Err(crate::invalid_config(format!(
                "the listener {} is bound two times in listeners.bind; give it one bind",
                plan.full
            )));
        }
    }
    Ok(plans)
}

/// Checks each bind (see [`plan`]; the conflicts of ports are checked for each address of each plan).
///
/// # Errors
/// `listener_unknown`, `listener_needs_tls`, `listener_port_conflict`, or `invalid_config` for a name that is bound two
/// times.
pub fn check_binds(app: &App, binds: &[ListenerBind], http_port: u16, tls: &TlsSettings) -> anyhow::Result<()> {
    checked(app, binds, http_port, tls).map(drop)
}

/// The text of the mode for the line `listener_bound`.
fn mode_name(mode: TlsMode) -> &'static str {
    match mode {
        TlsMode::Implicit => "implicit",
        TlsMode::StartTls => "starttls",
        TlsMode::Plain => "plain",
    }
}

/// The error of a failed bind. A port below 1024 that the OS refuses gets the hint of the capability.
fn bind_error(full: &str, address: SocketAddr, error: &std::io::Error) -> anyhow::Error {
    let hint = if error.kind() == std::io::ErrorKind::PermissionDenied && address.port() < 1024 {
        "; a port below 1024 needs CAP_NET_BIND_SERVICE"
    } else {
        ""
    };
    anyhow!("listener_bind: cannot bind {full} to {address}: {error}{hint}")
}

/// Binds each address of `plan` with `bind_one` (`bind_std` in the server; a test gives its own). An IPv6 address of the
/// default `tls.bind` that the host cannot bind is left out with one `warn` line `tls_ipv6_unavailable`, as `tls.port`
/// does (B6); each other failure stops the bind.
///
/// # Errors
/// `listener_bind`: a failure that is not left out, or no address of the plan was bound.
fn bind_plan(plan: &BindPlan, bind_one: impl Fn(SocketAddr) -> std::io::Result<TcpListener>) -> anyhow::Result<Vec<TcpListener>> {
    let full = &plan.full;
    let mut sockets = Vec::new();
    for requested in &plan.addresses {
        let socket = match bind_one(*requested) {
            Ok(socket) => socket,
            Err(error) if ferrobase_tls::listener::skips_unavailable_ipv6(requested.ip(), plan.default_bind, &error) => {
                tracing::warn!(
                    event = "tls_ipv6_unavailable",
                    name = %full,
                    "this host cannot listen on IPv6: the listener {full} has no IPv6 address"
                );
                continue;
            }
            Err(error) => return Err(bind_error(full, *requested, &error)),
        };
        let address = socket.local_addr().map_err(|error| anyhow!("listener_bind: cannot read the address of {full}: {error}"))?;
        tracing::info!(event = "listener_bound", name = %full, address = %address.ip(), port = address.port(), tls = mode_name(plan.mode), "listener_bound: {full} listens on {address}");
        sockets.push(socket);
    }
    if sockets.is_empty() {
        bail!("listener_bind: no address of {full} was bound: this host cannot listen on IPv6, and tls.bind gives no other address");
    }
    Ok(sockets)
}

/// Checks the binds, then binds each one of an active package (non-blocking, so that the package can give it to its
/// runtime) and notes each one of an inactive package. Nothing binds before each check passed.
///
/// # Errors
/// An error of [`check_binds`], or `listener_bind` with the error of the OS.
pub fn bind(app: &App, binds: &[ListenerBind], states: &[PackageState], http_port: u16, tls: &TlsSettings) -> anyhow::Result<Bound> {
    let plans = checked(app, binds, http_port, tls)?;
    let mut bound = Bound::default();
    for (bind, plan) in binds.iter().zip(plans) {
        let full = plan.full.clone();
        let active = states.iter().any(|state| state.package == bind.package.to_string() && state.state == Activity::Active);
        if !active {
            tracing::info!(event = "listener_not_bound", name = %full, reason = "inactive", "listener_not_bound: the package {} is inactive, so {full} is not bound", bind.package);
            continue;
        }
        let sockets = bind_plan(&plan, ferrobase_tls::listener::bind_std)?;
        if let Some(first) = sockets.first() {
            let port = first.local_addr().map_err(|error| anyhow!("listener_bind: cannot read the address of {full}: {error}"))?.port();
            bound.ports.insert(full, port);
        }
        bound.sockets.entry(bind.package.clone()).or_default().insert(bind.name.clone(), (sockets, plan.mode));
    }
    Ok(bound)
}

/// The sockets of a `dev` session. The session keeps the sockets across the restarts of its backend, so that a client
/// keeps its port; each start of the packages gets a clone of each socket. A restart binds again only when the binds of
/// the active packages changed.
#[derive(Debug)]
pub struct KeptListeners {
    binds: Vec<ListenerBind>,
    http_port: u16,
    wanted: Option<Vec<ListenerBind>>,
    bound: Bound,
}

impl KeptListeners {
    /// A session with the binds `binds`, whose HTTP listener has the port `http_port`.
    #[must_use]
    pub fn new(binds: Vec<ListenerBind>, http_port: u16) -> KeptListeners {
        KeptListeners { binds, http_port, wanted: None, bound: Bound::default() }
    }

    /// Checks the binds against the packages of `app` (the checks that run before the database opens).
    ///
    /// # Errors
    /// An error of [`check_binds`].
    pub fn check(&self, app: &App) -> anyhow::Result<()> {
        check_binds(app, &self.binds, self.http_port, &TlsSettings::default())
    }

    /// The port of each bound socket, by full name.
    #[must_use]
    pub fn ports(&self) -> BTreeMap<String, u16> {
        self.bound.ports.clone()
    }

    /// The sockets for a start of the packages: a clone of each kept socket. The old sockets close and the new ones bind
    /// first when the binds of the active packages differ from the last start.
    ///
    /// # Errors
    /// An error of [`bind`], or a socket that cannot be cloned.
    pub fn sockets(&mut self, app: &App, states: &[PackageState]) -> anyhow::Result<Sockets> {
        let active =
            |bind: &ListenerBind| states.iter().any(|state| state.package == bind.package.to_string() && state.state == Activity::Active);
        let wanted: Vec<ListenerBind> = self.binds.iter().filter(|bind| active(bind)).cloned().collect();
        if self.wanted.as_ref() != Some(&wanted) {
            // The old sockets close first: a bind on a fixed port needs the old one gone.
            self.bound = Bound::default();
            self.wanted = None;
            self.bound = bind(app, &self.binds, states, self.http_port, &TlsSettings::default())?;
            self.wanted = Some(wanted);
        }
        let mut sockets = Sockets::new();
        for (package, by_name) in &self.bound.sockets {
            for (name, (kept, mode)) in by_name {
                let clones = kept
                    .iter()
                    .map(TcpListener::try_clone)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| anyhow!("listener_bind: cannot share the socket of {package}.{name}: {error}"))?;
                sockets.entry(package.clone()).or_default().insert(name.clone(), (clones, *mode));
            }
        }
        Ok(sockets)
    }
}

#[cfg(test)]
mod tests {
    //! Test rules: no sleep, no poll with a deadline, no bound on elapsed time, no random input.
    use std::sync::Arc;

    use ferrobase_data::PackageName;
    use ferrobase_packages::rust::{CapabilitiesDecl, ListenerDecl, ListenerTls, PackageDecl};
    use ferrobase_packages::rust_package::{PackageContext, PackageError, PackageFuture, PackageHandle, RustPackage, RustPackages};

    use std::net::{IpAddr, SocketAddr};

    use ferrobase_listen::TlsMode;

    use super::{BindForm, BindPlan, KeptListeners, ListenerBind, bind_plan, check_binds, parse_binds, plan};
    use crate::app::App;
    use crate::rust_runtime::{Activity, PackageState};
    use crate::tls_settings::{TlsModeSetting, TlsSettings};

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
        assert_eq!((binds[0].package.to_string(), binds[0].name.as_str()), ("fbtest".into(), "greet"));
        assert_eq!(binds[0].form, BindForm::Plain("[::1]:1993".parse().unwrap()));
        assert_eq!((binds[1].name.as_str(), binds[1].form), ("mail-in", BindForm::Plain("127.0.0.1:0".parse().unwrap())));
        assert!(parse_binds(&[]).unwrap().is_empty());
    }

    fn form_of(text: &str) -> BindForm {
        parse_binds(&values(&[text])).unwrap().remove(0).form
    }

    /// K1: each of the three forms parses to its form; a `/plain` address that is not loopback is `listener_needs_tls`
    /// (the twin is the loopback `/plain` of the same shape).
    #[test]
    fn each_form_parses() {
        assert_eq!(form_of("fbtest.secure"), BindForm::Short);
        assert_eq!(form_of("fbtest.secure=0.0.0.0:0"), BindForm::Address("0.0.0.0:0".parse().unwrap()));
        assert_eq!(form_of("fbtest.secure=[::1]:0/plain"), BindForm::Plain("[::1]:0".parse().unwrap()));
        for text in ["fbtest.secure=0.0.0.0:0/plain", "fbtest.greet=[::]:1993/plain", "fbtest.greet=10.0.0.5:1993/plain"] {
            assert_eq!(code_of(&[text]), "listener_needs_tls", "{text}");
        }
        assert_eq!(form_of("fbtest.secure=127.0.0.1:0/plain"), BindForm::Plain("127.0.0.1:0".parse().unwrap()));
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
            "fbtest.greet=127.0.0.1:1993/tls",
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

    const LISTENING: PackageDecl = PackageDecl {
        name: "listening",
        version: "0.0.1",
        crate_name: "test-crate",
        description: "A package with one listener, for the tests of the kept sockets",
        peer_versions: &[],
        schema: None,
        migrations: &[],
        private_tables: &[],
        registries: &[],
        config: &[],
        secrets: &[],
        required: &[],
        listeners: &[
            ListenerDecl { name: "greet", port: 7070, tls: ListenerTls::None },
            ListenerDecl { name: "secure", port: 7071, tls: ListenerTls::StartTls },
        ],
        top_level_paths: &[],
        capabilities: CapabilitiesDecl { fetch: &[], sql: false },
        has_seed: false,
        client: None,
        wrapped_tables: &[],
    };

    struct Listening;

    impl RustPackage for Listening {
        fn decl(&self) -> &'static PackageDecl {
            &LISTENING
        }

        fn router(&self, _cx: &Arc<PackageContext>) -> axum::Router {
            axum::Router::new()
        }

        fn start(&self, _cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
            Box::pin(async { Ok(PackageHandle::none()) })
        }
    }

    fn state(state: Activity) -> PackageState {
        PackageState { package: "listening".to_owned(), state, missing: Vec::new() }
    }

    /// A session keeps its sockets (the same port, and a socket that works) while the packages that are active stay the
    /// same, and binds again when they change: the twin is the port that is closed while the package is inactive.
    #[tokio::test]
    async fn kept_sockets_stay_until_the_active_binds_change() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), serde_json::json!({"ferrobase": {"packages": ["listening"]}}).to_string()).unwrap();
        // No data directory: no operator rows.
        let rust = RustPackages::new(vec![Arc::new(Listening) as Arc<dyn RustPackage>]).unwrap();
        let app = App::load(dir.path(), &[], rust).await.unwrap();
        let binds = parse_binds(&values(&["listening.greet=127.0.0.1:0/plain"])).unwrap();
        let mut kept = KeptListeners::new(binds, 0);
        kept.check(&app).unwrap();
        assert!(kept.ports().is_empty(), "nothing is bound before the first start");

        let first = kept.sockets(&app, &[state(Activity::Active)]).unwrap();
        let port = *kept.ports().get("listening.greet").expect("the active package is bound");
        assert!(port > 0);
        let package = PackageName::parse("listening").unwrap();
        assert!(first[&package].contains_key("greet"));
        drop(first);
        // The kept socket outlives the clone that a package dropped: the port still takes a connection.
        std::net::TcpStream::connect(("127.0.0.1", port)).expect("the kept socket stays open");

        let second = kept.sockets(&app, &[state(Activity::Active)]).unwrap();
        assert_eq!(kept.ports().get("listening.greet"), Some(&port), "the same binds keep the same socket");
        assert!(second[&package].contains_key("greet"));
        drop(second);

        let none = kept.sockets(&app, &[state(Activity::Inactive)]).unwrap();
        assert!(none.is_empty() && kept.ports().is_empty(), "an inactive package has no socket");
        let refused = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused, "{refused}");

        drop(kept.sockets(&app, &[state(Activity::Active)]).unwrap());
        assert!(kept.ports().contains_key("listening.greet"), "the package is active again: bound again");
    }

    /// An app with the Rust package `listening` and the JS package `notes`.
    async fn app() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), serde_json::json!({"ferrobase": {"packages": ["listening"]}}).to_string()).unwrap();
        std::fs::create_dir_all(dir.path().join("packages/notes")).unwrap();
        std::fs::write(
            dir.path().join("packages/notes/manifest.ts"),
            "export default { name: 'notes', version: '1.0.0', description: 'Test package notes', peerVersions: { ferrobase: '*' } }\n",
        )
        .unwrap();
        let rust = RustPackages::new(vec![Arc::new(Listening) as Arc<dyn RustPackage>]).unwrap();
        let app = App::load(dir.path(), &[], rust).await.unwrap();
        (dir, app)
    }

    /// TLS on (`files`; the files are never read here), on the addresses `bind` and the port `port`.
    fn tls_on(bind: &[&str], port: u16) -> TlsSettings {
        TlsSettings {
            mode: TlsModeSetting::Files { cert: "chain.pem".into(), key: "key.pem".into() },
            port,
            bind: bind.iter().map(|ip| ip.parse::<IpAddr>().unwrap()).collect(),
            default_bind: false,
            ..TlsSettings::default()
        }
    }

    fn binds_of(texts: &[&str]) -> Vec<ListenerBind> {
        parse_binds(&values(texts)).unwrap()
    }

    fn error_code<T>(result: anyhow::Result<T>) -> String {
        match result {
            Ok(_) => String::from("(passed)"),
            Err(error) => error.to_string().split(':').next().unwrap_or_default().to_owned(),
        }
    }

    /// K2: with `tls.mode` off the short form and the address form are `listener_needs_tls`, and the text names the key and
    /// the value; with `files` both plan (the twin).
    #[tokio::test]
    async fn a_tls_form_needs_tls_mode() {
        let (_dir, app) = app().await;
        for text in ["listening.secure", "listening.secure=0.0.0.0:0"] {
            let off = plan(&app, &binds_of(&[text]), &TlsSettings::default()).unwrap_err().to_string();
            assert!(off.starts_with("listener_needs_tls"), "{off}");
            assert!(off.contains("listeners.bind") && off.contains(&format!("value {text})")), "{off}");
            let on = plan(&app, &binds_of(&[text]), &tls_on(&["127.0.0.1"], 8443)).unwrap();
            assert_eq!(on.len(), 1, "{text}");
            assert_eq!(on[0].mode, TlsMode::StartTls, "{text}");
        }
    }

    /// K3: the short form binds each address of `tls.bind` on the port of the declaration, with the mode of the declaration.
    #[tokio::test]
    async fn the_short_form_uses_tls_bind_and_the_decl_port() {
        let (_dir, app) = app().await;
        let plans = plan(&app, &binds_of(&["listening.secure"]), &tls_on(&["127.0.0.1", "::1"], 8443)).unwrap();
        let wanted: Vec<SocketAddr> = vec!["127.0.0.1:7071".parse().unwrap(), "[::1]:7071".parse().unwrap()];
        assert_eq!(plans.len(), 1);
        assert_eq!((plans[0].full.as_str(), &plans[0].addresses, plans[0].mode), ("listening.secure", &wanted, TlsMode::StartTls));
        let one = plan(&app, &binds_of(&["listening.secure=0.0.0.0:0"]), &tls_on(&["127.0.0.1", "::1"], 8443)).unwrap();
        assert_eq!(one[0].addresses, vec!["0.0.0.0:0".parse::<SocketAddr>().unwrap()], "the address form ignores tls.bind");
    }

    /// K4: a declaration with no TLS mode takes `/plain` only: a TLS form is `listener_needs_tls` with TLS on, and
    /// `/plain` plans with the mode `Plain` (the twin).
    #[tokio::test]
    async fn a_decl_with_no_tls_takes_plain_only() {
        let (_dir, app) = app().await;
        let tls = tls_on(&["127.0.0.1"], 8443);
        for text in ["listening.greet=127.0.0.1:0", "listening.greet"] {
            assert_eq!(error_code(plan(&app, &binds_of(&[text]), &tls)), "listener_needs_tls", "{text}");
        }
        let plain = plan(&app, &binds_of(&["listening.greet=127.0.0.1:0/plain"]), &tls).unwrap();
        assert_eq!(plain[0].mode, TlsMode::Plain);
        let both = plan(&app, &binds_of(&["listening.secure=127.0.0.1:0/plain"]), &TlsSettings::default()).unwrap();
        assert_eq!(both[0].mode, TlsMode::Plain, "a TLS decl in the /plain form has the mode Plain, with TLS off");
    }

    /// K5 (B6): `[::]` and `0.0.0.0` take one port together, because the IPv6 socket is `V6ONLY`. A host with no IPv6 fails
    /// the bind of `[::]` with `EAFNOSUPPORT` or `EADDRNOTAVAIL`, and the test then runs the IPv4 path only.
    #[test]
    fn bind_std_sets_v6only() {
        use ferrobase_tls::listener::bind_std;
        use nix::errno::Errno;
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        let any: SocketAddr = "[::]:0".parse().unwrap();
        match bind_std(any) {
            Ok(six) => {
                let port = six.local_addr().unwrap().port();
                let four = bind_std(SocketAddr::new(IpAddr::from([0, 0, 0, 0]), port)).expect("V6ONLY leaves the port free for IPv4");
                assert_eq!(four.local_addr().unwrap().port(), port);
                let status = OFlag::from_bits_truncate(fcntl(&six, FcntlArg::F_GETFL).unwrap());
                assert!(status.contains(OFlag::O_NONBLOCK), "bind_std gives a non-blocking socket: {status:?}");
            }
            Err(error) => {
                let no_ipv6 = [Errno::EAFNOSUPPORT, Errno::EADDRNOTAVAIL].iter().any(|errno| error.raw_os_error() == Some(*errno as i32));
                assert!(no_ipv6, "not a host with no IPv6: {error}");
                assert!(bind_std("0.0.0.0:0".parse().unwrap()).is_ok());
            }
        }
    }

    /// TLS on (`files`), with the default `tls.bind` (`0.0.0.0` and `::`).
    fn tls_default_bind() -> TlsSettings {
        TlsSettings {
            mode: TlsModeSetting::Files { cert: "chain.pem".into(), key: "key.pem".into() },
            port: 8443,
            ..TlsSettings::default()
        }
    }

    /// A bind of a test: an IPv6 address fails with `errno` (a host with no IPv6, made without one), and an IPv4 address
    /// binds a free port of the loopback (never the port of the plan).
    fn no_ipv6(errno: nix::errno::Errno) -> impl Fn(SocketAddr) -> std::io::Result<std::net::TcpListener> {
        move |address: SocketAddr| match address {
            SocketAddr::V6(_) => Err(std::io::Error::from(errno)),
            SocketAddr::V4(_) => std::net::TcpListener::bind("127.0.0.1:0"),
        }
    }

    /// B6: the short form with the default `tls.bind` leaves out an IPv6 address that the host cannot bind, with one warn
    /// line, and binds the IPv4 address; when no address binds, it is `listener_bind`.
    #[tokio::test]
    async fn the_short_form_with_the_default_bind_skips_an_unavailable_ipv6() {
        use nix::errno::Errno;
        let (_dir, app) = app().await;
        let plans = plan(&app, &binds_of(&["listening.secure"]), &tls_default_bind()).unwrap();
        assert!(plans[0].default_bind, "the short form takes the default tls.bind");
        for errno in [Errno::EAFNOSUPPORT, Errno::EADDRNOTAVAIL] {
            let log = ferrobase_testlog::Capturing::start();
            let sockets = bind_plan(&plans[0], no_ipv6(errno)).unwrap();
            assert_eq!(sockets.len(), 1, "{errno}: the IPv4 socket only");
            assert!(sockets[0].local_addr().unwrap().is_ipv4());
            let warned: Vec<_> = log.all().into_iter().filter(|line| line.field("event") == Some("tls_ipv6_unavailable")).collect();
            assert_eq!(warned.len(), 1, "{errno}: {warned:?}");
            assert_eq!(warned[0].level, tracing::Level::WARN);
        }
        // No address binds: the start stops.
        let ipv6_only = BindPlan { addresses: vec!["[::]:0".parse().unwrap()], ..plans[0].clone() };
        assert_eq!(error_code(bind_plan(&ipv6_only, no_ipv6(Errno::EAFNOSUPPORT))), "listener_bind");
    }

    /// B6, the twins: an address that the operator gives (the address form, or a `tls.bind` that is set) is never left out:
    /// the same error is `listener_bind`.
    #[tokio::test]
    async fn an_operator_ipv6_address_is_never_skipped() {
        use nix::errno::Errno;
        let (_dir, app) = app().await;
        let address_form = plan(&app, &binds_of(&["listening.secure=[::]:0"]), &tls_default_bind()).unwrap();
        let operator_bind = plan(&app, &binds_of(&["listening.secure"]), &tls_on(&["0.0.0.0", "::"], 8443)).unwrap();
        for plans in [address_form, operator_bind] {
            assert!(!plans[0].default_bind, "{:?}", plans[0]);
            let error = bind_plan(&plans[0], no_ipv6(Errno::EAFNOSUPPORT)).map(drop).unwrap_err().to_string();
            assert!(error.starts_with("listener_bind: cannot bind listening.secure to [::]"), "{error}");
        }
    }

    /// K6 (ruling 21): no JS package declares a listener, so a bind of a JS package is `listener_unknown`, in each form.
    /// This test must change when a JS package can declare a listener (3c-3).
    #[tokio::test]
    async fn a_js_listener_name_is_unknown() {
        let (_dir, app) = app().await;
        assert!(
            app.packages.iter().any(|package| package.name.as_str() == "notes" && package.rust().is_none()),
            "the JS package is installed"
        );
        for text in ["notes.smtp=0.0.0.0:0", "notes.smtp", "notes.smtp=127.0.0.1:0/plain"] {
            assert_eq!(error_code(plan(&app, &binds_of(&[text]), &tls_on(&["127.0.0.1"], 8443))), "listener_unknown", "{text}");
        }
        assert_eq!(error_code(plan(&app, &binds_of(&["listening.secure=0.0.0.0:0"]), &tls_on(&["127.0.0.1"], 8443))), "(passed)");
    }

    /// K7: the short form takes the port of the declaration on each address of `tls.bind`: the same port as `tls.port` on an
    /// overlapping address is `listener_port_conflict`; the twin is another port, and an address that does not overlap.
    #[tokio::test]
    async fn conflicts_cover_each_address() {
        let (_dir, app) = app().await;
        let short = binds_of(&["listening.secure"]);
        let hit = check_binds(&app, &short, 0, &tls_on(&["127.0.0.1", "::1"], 7071)).unwrap_err().to_string();
        assert!(hit.starts_with("listener_port_conflict") && hit.contains("tls.port"), "{hit}");
        check_binds(&app, &short, 0, &tls_on(&["127.0.0.1", "::1"], 7072)).unwrap();
        // The listener on `tls.bind` is `[::1]`, and the bind is on the IPv4 address: no overlap.
        check_binds(&app, &binds_of(&["listening.secure=127.0.0.1:7071"]), 0, &tls_on(&["::1"], 7071)).unwrap();
        // Two binds: the address form of one name and the short form of another, on the same nonzero port.
        let two = binds_of(&["listening.secure", "listening.greet=127.0.0.1:7071/plain"]);
        assert_eq!(error_code(check_binds(&app, &two, 0, &tls_on(&["127.0.0.1"], 8443))), "listener_port_conflict");
        // The same name two times, on ports that do not overlap, is `invalid_config` (B22).
        let twice = binds_of(&["listening.secure=127.0.0.1:0", "listening.secure=127.0.0.1:0"]);
        assert_eq!(error_code(check_binds(&app, &twice, 0, &tls_on(&["127.0.0.1"], 8443))), "invalid_config");
    }
}
