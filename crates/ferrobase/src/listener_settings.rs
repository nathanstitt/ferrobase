//! The listeners of Rust packages (plan 4b, ruling 19) and of JS packages (plan 3c-2): the key `listeners.bind`, its
//! parse, its checks against the installed packages, the listeners of the bundle and the ports of the server, and the
//! sockets that it binds; and the limits of the JS listeners (`listeners.*`, spec 8.10).
//!
//! No `static` holds any of it: the sockets are a value that the start hands to `start_rust_packages` and to the
//! listener service.
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::time::Duration;

use anyhow::{anyhow, bail};
use ferrobase_config::{KeySpec, Layers, Level, Place, Raw, Registry};
use ferrobase_data::PackageName;
use ferrobase_js::ListenerEntry;
use ferrobase_listen::TlsMode;
use ferrobase_packages::manifest::is_listener_name;
use ferrobase_packages::rust::{ListenerDecl, ListenerTls};

use crate::app::App;
use crate::rust_runtime::{Activity, PackageState};
use crate::tls_settings::{TlsModeSetting, TlsSettings};

/// The most values that `listeners.bind` takes.
const MAX_BINDS: usize = 64;

/// The key `listeners.bind` (ruling 19). `dev` reads it too. A key of the shard (plan 9-1, ruling 20): an org binds no
/// socket.
pub const KEYS: &[KeySpec] = &[KeySpec { key: "listeners.bind", place: Place::Deployment, repeat: true, level: Level::Shard }];

const fn limit_key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false, level: Level::Shard }
}

/// The keys of the limits of the JS listeners (spec 8.10), each a deployment value of `serve` and a key of the shard (plan
/// 9-1, ruling 8: the listeners of the process).
pub const LIMIT_KEYS: &[KeySpec] = &[
    limit_key("listeners.maxConnections"),
    limit_key("listeners.maxConnectionsPerAddress"),
    limit_key("listeners.calls"),
    limit_key("listeners.waitMs"),
    limit_key("listeners.callLimitMs"),
    limit_key("listeners.frameMs"),
    limit_key("listeners.bufferMb"),
];

/// The flag of each key of the listeners (plan 3c-2, ruling 4).
pub const FLAGS: &[(&str, &str)] = &[
    ("listeners.bind", "--listen"),
    ("listeners.maxConnections", "--listeners-max-connections"),
    ("listeners.maxConnectionsPerAddress", "--listeners-max-connections-per-address"),
    ("listeners.calls", "--listeners-calls"),
    ("listeners.waitMs", "--listeners-wait-ms"),
    ("listeners.callLimitMs", "--listeners-call-limit-ms"),
    ("listeners.frameMs", "--listeners-frame-ms"),
    ("listeners.bufferMb", "--listeners-buffer-mb"),
];

/// The largest `listeners.maxConnections`.
pub const MAX_CONNECTIONS: u64 = 100_000;
/// The largest `listeners.maxConnectionsPerAddress`.
pub const MAX_PER_ADDRESS: u64 = 10_000;
/// The largest `listeners.waitMs`: 1 minute.
pub const MAX_WAIT_MS: u64 = 60_000;
/// The largest `listeners.callLimitMs`: 10 minutes.
pub const MAX_CALL_LIMIT_MS: u64 = 600_000;
/// The largest `listeners.frameMs`: 10 minutes.
pub const MAX_FRAME_MS: u64 = 600_000;
/// The largest `listeners.bufferMb`.
pub const MAX_BUFFER_MB: u64 = 65_536;

/// The limits of the JS listeners (spec 8.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerSettings {
    /// `listeners.maxConnections`: the open connections of all JS listeners together, 1,024.
    pub max_connections: usize,
    /// `listeners.maxConnectionsPerAddress`: the open connections of one peer address on all JS listeners together, 32.
    pub max_per_address: usize,
    /// `listeners.calls`: the listener calls at one time; `None` is a quarter of the places of the shared threads.
    pub calls: Option<usize>,
    /// `listeners.waitMs`: the wait of a listener call for a place, 5 s.
    pub wait: Duration,
    /// `listeners.callLimitMs`: the time limit of one listener call, 10 s.
    pub call_limit: Duration,
    /// `listeners.frameMs`: the time from the first byte of a frame to its end, and of the rest of an output, 60 s.
    pub frame: Duration,
    /// `listeners.bufferMb`: the bytes of frames and output buffers of all connections, in MiB, 256.
    pub buffer_mb: usize,
}

impl Default for ListenerSettings {
    fn default() -> Self {
        ListenerSettings {
            max_connections: 1024,
            max_per_address: 32,
            calls: None,
            wait: Duration::from_secs(5),
            call_limit: Duration::from_secs(10),
            frame: Duration::from_secs(60),
            buffer_mb: 256,
        }
    }
}

impl ListenerSettings {
    /// The settings of the layers: a flag, the env, the `.env` file, the configuration file, else the default. `places`
    /// is the count of the places of the shared threads: the largest `listeners.calls`.
    ///
    /// # Errors
    /// A value that is not a whole number in the range of its key (the message names the key and its source).
    pub fn resolve(layers: &Layers, registry: &Registry, places: usize) -> anyhow::Result<ListenerSettings> {
        let defaults = ListenerSettings::default();
        let whole = |key: &str, min: u64, max: u64| crate::serve_settings::whole(layers, registry, key, min, max);
        let size = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
        let count = |key: &str, max: u64, default: usize| -> anyhow::Result<usize> {
            Ok(whole(key, 1, max)?.map_or(default, |(value, _)| size(value)))
        };
        let millis = |key: &str, min: u64, max: u64, default: Duration| -> anyhow::Result<Duration> {
            Ok(whole(key, min, max)?.map_or(default, |(value, _)| Duration::from_millis(value)))
        };
        let places = u64::try_from(places.max(1)).unwrap_or(u64::MAX);
        Ok(ListenerSettings {
            max_connections: count("listeners.maxConnections", MAX_CONNECTIONS, defaults.max_connections)?,
            max_per_address: count("listeners.maxConnectionsPerAddress", MAX_PER_ADDRESS, defaults.max_per_address)?,
            calls: whole("listeners.calls", 1, places)?.map(|(value, _)| size(value)),
            // A wait of 0 refuses a call at once when no place is free; a call limit or a frame limit of 0 would cut each
            // call or frame, so those are at least 1 ms (a test that needs the cut uses a test clock).
            wait: millis("listeners.waitMs", 0, MAX_WAIT_MS, defaults.wait)?,
            call_limit: millis("listeners.callLimitMs", 1, MAX_CALL_LIMIT_MS, defaults.call_limit)?,
            frame: millis("listeners.frameMs", 1, MAX_FRAME_MS, defaults.frame)?,
            buffer_mb: count("listeners.bufferMb", MAX_BUFFER_MB, defaults.buffer_mb)?,
        })
    }

    /// The bytes of `buffer_mb`.
    #[must_use]
    pub fn buffer_bytes(&self) -> usize {
        self.buffer_mb.saturating_mul(1024 * 1024)
    }
}

/// The flags of the listeners of `serve` (plan 3c-2, ruling 4). Each is a key: [`ListenerFlags::flags`] gives the pairs
/// that the layers read as flags, so a value is checked as the value of its key.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ListenerFlags {
    /// A bind of a listener (the key listeners.bind): `<package>.<name>=<loopback address>:<port>/plain` for a JS
    /// listener. Give the flag again for each bind (default: none).
    #[arg(long = "listen", value_name = "BIND")]
    pub listen: Vec<String>,
    /// The open connections of all JS listeners together (default 1024; at most 100000).
    #[arg(long, value_name = "N")]
    pub listeners_max_connections: Option<u64>,
    /// The open connections of one peer address on all JS listeners together (default 32; at most 10000).
    #[arg(long, value_name = "N")]
    pub listeners_max_connections_per_address: Option<u64>,
    /// The listener calls at one time (default: a quarter of the places of the shared threads; at most the places).
    #[arg(long, value_name = "N")]
    pub listeners_calls: Option<u64>,
    /// The longest wait of a listener call for a place, in ms; 0 refuses a call at once when no place is free (default
    /// 5000; at most 60000).
    #[arg(long, value_name = "MS")]
    pub listeners_wait_ms: Option<u64>,
    /// The time limit of one listener call, in ms (default 10000; 1 to 600000).
    #[arg(long, value_name = "MS")]
    pub listeners_call_limit_ms: Option<u64>,
    /// The time from the first byte of a frame to its end, in ms (default 60000; 1 to 600000).
    #[arg(long, value_name = "MS")]
    pub listeners_frame_ms: Option<u64>,
    /// The bytes of frames and output buffers that the server holds for all connections, in MiB (default 256; at most
    /// 65536).
    #[arg(long, value_name = "MB")]
    pub listeners_buffer_mb: Option<u64>,
}

impl ListenerFlags {
    /// The key and the value of each given flag, for the flags of the layers.
    #[must_use]
    pub fn flags(&self) -> Vec<(String, String)> {
        let pair = |key: &str, value: String| (key.to_string(), value);
        let mut flags: Vec<(String, String)> = self.listen.iter().map(|bind| pair("listeners.bind", bind.clone())).collect();
        let numbers = [
            ("listeners.maxConnections", self.listeners_max_connections),
            ("listeners.maxConnectionsPerAddress", self.listeners_max_connections_per_address),
            ("listeners.calls", self.listeners_calls),
            ("listeners.waitMs", self.listeners_wait_ms),
            ("listeners.callLimitMs", self.listeners_call_limit_ms),
            ("listeners.frameMs", self.listeners_frame_ms),
            ("listeners.bufferMb", self.listeners_buffer_mb),
        ];
        flags.extend(numbers.into_iter().filter_map(|(key, value)| value.map(|value| pair(key, value.to_string()))));
        flags
    }
}

/// The JS listeners that the bundle of the current generation defines, by full name (plan 3c-2, ruling 7).
pub type JsDefined = BTreeMap<String, ListenerEntry>;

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
    /// True for the default bind of a JS listener that no value names (plan 3c-2, ruling 5); false for a value of
    /// `listeners.bind`. The line `listener_bound` gives it as `source`.
    pub from_default: bool,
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
    /// The definition of a JS listener; `None` for a listener of a Rust package.
    pub js: Option<ListenerEntry>,
    /// True for the default bind of a JS listener ([`ListenerBind::from_default`]).
    pub from_default: bool,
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
    let Some(rest) = rest else { return Ok(ListenerBind { package, name, form: BindForm::Short, from_default: false }) };
    let (address, plain) = match rest.strip_suffix("/plain") {
        Some(address) => (address, true),
        None => (rest, false),
    };
    let address: SocketAddr =
        address.parse().map_err(|_| invalid(value, "must have an IP address and a port: <address>:<port> or <address>:<port>/plain"))?;
    if !plain {
        return Ok(ListenerBind { package, name, form: BindForm::Address(address), from_default: false });
    }
    if !address.ip().is_loopback() {
        return Err(anyhow!(
            "listener_needs_tls: the bind \"{value}\" of listeners.bind has an address that is not loopback: a plain listener is for the loopback only"
        ));
    }
    Ok(ListenerBind { package, name, form: BindForm::Plain(address), from_default: false })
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
    /// The bound sockets of the Rust packages, non-blocking, by package and short name (a name is only unique inside its
    /// package).
    pub sockets: Sockets,
    /// The bound sockets of each JS listener, with its definition, for the listener service.
    pub js: Vec<(ListenerEntry, Vec<TcpListener>)>,
    /// The port of each bound socket of both kinds, by full name (`fbtest.greet`, `notes.hello`).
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

/// What declares the listener of one bind.
enum Declared<'a> {
    /// A declaration of a Rust package.
    Rust(&'a ListenerDecl),
    /// A definition of the bundle.
    Js(&'a ListenerEntry),
    /// A JS package, before the bundle loaded: the second check decides (ruling 7).
    Later,
    /// Nothing declares it.
    Unknown,
}

/// The declaration of the listener of `bind`: a Rust package declares it in its code; a JS package defines it in the
/// bundle, so with no bundle yet (`js` is `None`) the bind of a JS package waits for the second check.
fn declared<'a>(app: &'a App, bind: &ListenerBind, js: Option<&'a JsDefined>) -> Declared<'a> {
    let Some(package) = app.packages.iter().find(|package| package.name == bind.package) else { return Declared::Unknown };
    if let Some(rust) = package.rust() {
        return rust.decl().listeners.iter().find(|listener| listener.name == bind.name).map_or(Declared::Unknown, Declared::Rust);
    }
    match js {
        None => Declared::Later,
        Some(js) => js.get(&bind.full()).filter(|entry| entry.package == bind.package).map_or(Declared::Unknown, Declared::Js),
    }
}

/// The text ` (key listeners.bind, value <value>)` of a refusal of `bind`.
fn key_of(bind: &ListenerBind) -> String {
    format!(" (key listeners.bind, value {})", bind.text())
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

/// The plan of each bind before the bundle loads (ruling 19): the name of a Rust package must be declared by it. The
/// bind of an installed JS package waits for [`plan_with`] and has no plan here (plan 3c-2, ruling 7). `Plain` keeps the
/// loopback rule of the parse. `Short` and `Address` need `tls.mode` `acme` or `files` and a declaration with a TLS
/// mode; the short form takes each address of `tls.bind` and the port of the declaration (with the default `tls.bind`,
/// the bind leaves out an IPv6 address that the host cannot bind; B6).
///
/// # Errors
/// `listener_unknown`, `listener_needs_tls`.
pub fn plan(app: &App, binds: &[ListenerBind], tls: &TlsSettings) -> anyhow::Result<Vec<BindPlan>> {
    Ok(planned(app, binds, tls, None)?.into_iter().map(|(_, plan)| plan).collect())
}

/// The plan of each bind with the JS listeners `js` of the bundle: as [`plan`], and a JS name must be a listener of
/// `js`; it takes the form `/plain` only, on a loopback address (plan 3c-2, ruling 3).
///
/// # Errors
/// `listener_unknown`, `listener_needs_tls`.
pub fn plan_with(app: &App, binds: &[ListenerBind], tls: &TlsSettings, js: &JsDefined) -> anyhow::Result<Vec<BindPlan>> {
    Ok(planned(app, binds, tls, Some(js))?.into_iter().map(|(_, plan)| plan).collect())
}

fn planned<'b>(
    app: &App,
    binds: &'b [ListenerBind],
    tls: &TlsSettings,
    js: Option<&JsDefined>,
) -> anyhow::Result<Vec<(&'b ListenerBind, BindPlan)>> {
    let mut plans = Vec::new();
    for bind in binds {
        if let Some(plan) = plan_one(app, bind, tls, js)? {
            plans.push((bind, plan));
        }
    }
    Ok(plans)
}

fn plan_one(app: &App, bind: &ListenerBind, tls: &TlsSettings, js: Option<&JsDefined>) -> anyhow::Result<Option<BindPlan>> {
    let full = bind.full();
    let needs_tls = |rule: &str| anyhow!("listener_needs_tls: the bind \"{}\" of listeners.bind {rule}{}", bind.text(), key_of(bind));
    let decl = match declared(app, bind, js) {
        Declared::Rust(decl) => decl,
        Declared::Later => return Ok(None),
        Declared::Unknown => bail!("listener_unknown: no installed package declares or defines the listener {full}{}", key_of(bind)),
        Declared::Js(entry) => {
            let BindForm::Plain(address) = bind.form else {
                return Err(needs_tls("is a TLS form, but a JS listener takes only the form <address>:<port>/plain on a loopback address"));
            };
            let js = Some(entry.clone());
            let from_default = bind.from_default;
            return Ok(Some(BindPlan { full, addresses: vec![address], mode: TlsMode::Plain, default_bind: false, js, from_default }));
        }
    };
    let address = match bind.form {
        BindForm::Plain(address) => {
            let plan =
                BindPlan { full, addresses: vec![address], mode: TlsMode::Plain, default_bind: false, js: None, from_default: false };
            return Ok(Some(plan));
        }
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
    Ok(Some(BindPlan { full, addresses, mode, default_bind, js: None, from_default: false }))
}

/// Plans and checks each bind (ruling 19; B22): a name is given one time, or its ports differ; no nonzero port is used
/// two times, or by the server, on overlapping addresses. Each address of each plan is compared. With `js` `None`, the
/// binds of JS packages wait for the second check, which compares all binds again.
fn checked<'b>(
    app: &App,
    binds: &'b [ListenerBind],
    http_port: u16,
    tls: &TlsSettings,
    js: Option<&JsDefined>,
) -> anyhow::Result<Vec<(&'b ListenerBind, BindPlan)>> {
    let plans = planned(app, binds, tls, js)?;
    let held = server_ports(http_port, tls);
    for (at, (bind, plan)) in plans.iter().enumerate() {
        for address in &plan.addresses {
            let (ip, port) = (address.ip(), address.port());
            for (_, other) in &plans[..at] {
                let overlap = other.addresses.iter().any(|taken| same_port(port, taken.port()) && addresses_overlap(ip, taken.ip()));
                if overlap {
                    bail!(
                        "listener_port_conflict: the binds of {} and of {} use the port {port} on overlapping addresses{}",
                        plan.full,
                        other.full,
                        key_of(bind)
                    );
                }
            }
            for (what, held_port, addresses) in &held {
                if same_port(port, *held_port) && addresses.iter().any(|held_address| addresses_overlap(ip, *held_address)) {
                    bail!(
                        "listener_port_conflict: the bind of {} uses the port {port}, which {what} uses on an overlapping address{}",
                        plan.full,
                        key_of(bind)
                    );
                }
            }
        }
        if plans[..at].iter().any(|(_, other)| other.full == plan.full) {
            return Err(crate::invalid_config(format!(
                "the listener {} is bound two times in listeners.bind; give it one bind",
                plan.full
            )));
        }
    }
    Ok(plans)
}

/// Checks each bind before the bundle loads (see [`plan`]; the conflicts of ports are checked for each address of each
/// plan). The binds of JS packages wait for [`check_js_binds`].
///
/// # Errors
/// `listener_unknown`, `listener_needs_tls`, `listener_port_conflict`, or `invalid_config` for a name that is bound two
/// times.
pub fn check_binds(app: &App, binds: &[ListenerBind], http_port: u16, tls: &TlsSettings) -> anyhow::Result<()> {
    checked(app, binds, http_port, tls, None).map(drop)
}

/// The second check (plan 3c-2, ruling 7): each bind again, with the JS listeners `js` that the bundle defines. It runs
/// after the first start of the pool and before the bind; a name that neither kind declares is `listener_unknown`.
///
/// # Errors
/// As [`check_binds`].
pub fn check_js_binds(app: &App, binds: &[ListenerBind], http_port: u16, tls: &TlsSettings, js: &JsDefined) -> anyhow::Result<()> {
    checked(app, binds, http_port, tls, Some(js)).map(drop)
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
        // `source`: a value of `listeners.bind`, or the default of a JS listener that no value names (ruling 5).
        let source = if plan.from_default { "default" } else { "value" };
        tracing::info!(event = "listener_bound", name = %full, address = %address.ip(), port = address.port(), tls = mode_name(plan.mode), source, "listener_bound: {full} listens on {address}");
        sockets.push(socket);
    }
    if sockets.is_empty() {
        bail!("listener_bind: no address of {full} was bound: this host cannot listen on IPv6, and tls.bind gives no other address");
    }
    Ok(sockets)
}

/// Checks the binds with the JS listeners `js` of the bundle, then binds each one of an active Rust package
/// (non-blocking, so that the package can give it to its runtime) and each one of a JS listener (for the listener
/// service), and notes each one of an inactive package. Nothing binds before each check passed.
///
/// # Errors
/// An error of [`check_js_binds`], or `listener_bind` with the error of the OS.
pub fn bind(
    app: &App,
    binds: &[ListenerBind],
    states: &[PackageState],
    http_port: u16,
    tls: &TlsSettings,
    js: &JsDefined,
) -> anyhow::Result<Bound> {
    let plans = checked(app, binds, http_port, tls, Some(js))?;
    let mut bound = Bound::default();
    for (bind, plan) in plans {
        let full = plan.full.clone();
        let active = states.iter().any(|state| state.package == bind.package.to_string() && state.state == Activity::Active);
        if plan.js.is_none() && !active {
            tracing::info!(event = "listener_not_bound", name = %full, reason = "inactive", "listener_not_bound: the package {} is inactive, so {full} is not bound", bind.package);
            continue;
        }
        let sockets = bind_plan(&plan, ferrobase_tls::listener::bind_std)?;
        if let Some(first) = sockets.first() {
            let port = first.local_addr().map_err(|error| anyhow!("listener_bind: cannot read the address of {full}: {error}"))?.port();
            bound.ports.insert(full, port);
        }
        match plan.js {
            Some(entry) => bound.js.push((entry, sockets)),
            None => {
                bound.sockets.entry(bind.package.clone()).or_default().insert(bind.name.clone(), (sockets, plan.mode));
            }
        }
    }
    Ok(bound)
}

/// The binds of `dev` and `test-server` (plan 3c-2, ruling 5; spec 8.13): `binds`, and `<package>.<name>=127.0.0.1:0/plain`
/// for each JS listener of `js` that no value of `binds` names. A value that names a JS listener wins; a Rust listener
/// gets no default (it is bound only when a value names it, plan 4b).
#[must_use]
pub fn with_defaults(binds: &[ListenerBind], js: &JsDefined) -> Vec<ListenerBind> {
    let mut all = binds.to_vec();
    all.extend(defaults_of(binds, js));
    all
}

/// The default bind of each JS listener of `js` that no value of `binds` names: `127.0.0.1:0/plain`.
fn defaults_of(binds: &[ListenerBind], js: &JsDefined) -> Vec<ListenerBind> {
    let named = |full: &str| binds.iter().any(|bind| bind.full() == full);
    js.values()
        .filter(|entry| !named(&entry.name))
        .filter_map(|entry| {
            // The load checks that a full name starts with its package and a dot (plan 3c-2, ruling 2).
            let name = entry.name.strip_prefix(entry.package.as_str())?.strip_prefix('.')?;
            let form = BindForm::Plain(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
            Some(ListenerBind { package: entry.package.clone(), name: name.to_owned(), form, from_default: true })
        })
        .collect()
}

/// The sockets of a `dev` session. The session keeps the sockets across the restarts of its backend, so that a client
/// keeps its port; each start of the packages gets a clone of each socket. A restart binds the values of Rust names
/// again only when the binds of the active packages changed. The values of JS names are bound at the first start and kept
/// for the session, as each JS listener that no value names has a default socket (plan 3c-2, ruling 5). A JS socket stays
/// bound for the whole session, also when a later bundle no longer defines its name (spec 8.9: a swap is never refused
/// because of listeners); its new connections then close with no byte.
#[derive(Debug)]
pub struct KeptListeners {
    binds: Vec<ListenerBind>,
    http_port: u16,
    wanted: Option<Vec<ListenerBind>>,
    /// The sockets and the ports of the values of Rust names.
    bound: Bound,
    /// The sockets of the values of JS names, with the definition of the start that bound them, and their ports.
    js_values: Vec<(ListenerEntry, Vec<TcpListener>)>,
    js_value_ports: BTreeMap<String, u16>,
    /// True after the first bind of the values: the values of JS names are bound, and only the Rust ones bind again.
    values_bound: bool,
    /// The default sockets of the JS listeners, by full name, with the last definition of the name and the port.
    defaults: BTreeMap<String, (ListenerEntry, Vec<TcpListener>, u16)>,
    /// `Settings::js_listener_defaults`: the session binds a default for each JS listener that no value names.
    with_defaults: bool,
}

/// The sockets of one start of the packages of `dev`: those of the Rust packages, and those of the JS listeners with the
/// definition of the bundle of the start.
pub type StartSockets = (Sockets, Vec<(ListenerEntry, Vec<TcpListener>)>);

impl KeptListeners {
    /// A session with the binds `binds`, whose HTTP listener has the port `http_port`; with `with_defaults`, each JS
    /// listener that no value names gets a default socket (plan 3c-2, ruling 5).
    #[must_use]
    pub fn new(binds: Vec<ListenerBind>, http_port: u16, with_defaults: bool) -> KeptListeners {
        KeptListeners {
            binds,
            http_port,
            wanted: None,
            bound: Bound::default(),
            js_values: Vec::new(),
            js_value_ports: BTreeMap::new(),
            values_bound: false,
            defaults: BTreeMap::new(),
            with_defaults,
        }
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
        let mut ports = self.bound.ports.clone();
        ports.extend(self.js_value_ports.iter().map(|(name, port)| (name.clone(), *port)));
        ports.extend(self.defaults.iter().map(|(name, (_, _, port))| (name.clone(), *port)));
        ports
    }

    /// The sockets for a start of the packages, with the JS listeners `js` of the bundle of the start: a clone of each
    /// kept socket, and each JS socket with the definition of `js`. At the first start the values are checked against
    /// `js`, as `serve` checks them (`listener_unknown`). At a later start a JS name that the session holds and `js` no
    /// longer defines keeps its socket, with its last definition (the service closes its new connections with no byte),
    /// and gets one `warn` line `listener_not_defined`: a restart is never refused because of listeners (spec 8.9). When
    /// the binds of the active Rust packages differ from the last start, only the old sockets of the Rust values close and
    /// the new ones bind first; the sockets of the JS values stay. Each JS listener that no value names and that has no socket yet is bound on `127.0.0.1` with a free
    /// port.
    ///
    /// # Errors
    /// An error of [`bind`], or a socket that cannot be cloned.
    pub fn sockets(&mut self, app: &App, states: &[PackageState], js: &JsDefined) -> anyhow::Result<StartSockets> {
        let held = self.js_values.iter().map(|(entry, _)| entry).chain(self.defaults.values().map(|(entry, _, _)| entry));
        let mut known = js.clone();
        for entry in held {
            if !js.contains_key(&entry.name) {
                tracing::warn!(
                    event = "listener_not_defined",
                    listener = %entry.name,
                    "listener_not_defined: the new server code does not define the listener {}; its socket stays open, and each new connection closes with no byte",
                    entry.name
                );
                known.insert(entry.name.clone(), entry.clone());
            }
        }
        // At the first start (no socket held yet) the bind of the values checks them against `js` alone, as `serve` does.
        let rust = self.rust_sockets(app, states, &known)?;
        let defaults = if self.with_defaults { defaults_of(&self.binds, js) } else { Vec::new() };
        for bind in defaults {
            let full = bind.full();
            let Some(entry) = js.get(&full) else { continue };
            if let Some((kept, _, _)) = self.defaults.get_mut(&full) {
                kept.clone_from(entry);
                continue;
            }
            let BindForm::Plain(address) = bind.form else { continue };
            let plan = BindPlan {
                full: full.clone(),
                addresses: vec![address],
                mode: TlsMode::Plain,
                default_bind: false,
                js: None,
                from_default: true,
            };
            let sockets = bind_plan(&plan, ferrobase_tls::listener::bind_std)?;
            let port = local_port(&full, &sockets)?;
            self.defaults.insert(full, (entry.clone(), sockets, port));
        }
        let named = self.js_values.iter().map(|(entry, sockets)| (&entry.name, sockets));
        let mut started = Vec::new();
        for (name, kept) in named.chain(self.defaults.iter().map(|(name, (_, sockets, _))| (name, sockets))) {
            // `known` has each name that the session holds: the bundle's definition, else the last one.
            let entry = known.get(name).ok_or_else(|| anyhow!("listener_unknown: no definition of the listener {name}"))?;
            started.push((entry.clone(), clones_of(name, kept)?));
        }
        Ok((rust, started))
    }

    fn rust_sockets(&mut self, app: &App, states: &[PackageState], js: &JsDefined) -> anyhow::Result<Sockets> {
        let active =
            |bind: &ListenerBind| states.iter().any(|state| state.package == bind.package.to_string() && state.state == Activity::Active);
        let is_rust = |bind: &ListenerBind| app.packages.iter().any(|package| package.name == bind.package && package.rust().is_some());
        // The values of JS names are bound in each state: a JS package has no state.
        let wanted: Vec<ListenerBind> = self.binds.iter().filter(|bind| !is_rust(bind) || active(bind)).cloned().collect();
        if self.wanted.as_ref() != Some(&wanted) {
            // The old sockets of the Rust values close first: a bind on a fixed port needs the old one gone. The first bind
            // takes each value, so that the checks of the values (their names, their ports) cover all of them; after it the
            // sockets of the JS values stay, and only the Rust values bind again.
            self.bound = Bound::default();
            self.wanted = None;
            let values: Vec<ListenerBind> =
                if self.values_bound { self.binds.iter().filter(|bind| is_rust(bind)).cloned().collect() } else { self.binds.clone() };
            let mut bound = bind(app, &values, states, self.http_port, &TlsSettings::default(), js)?;
            if !self.values_bound {
                for (entry, _) in &bound.js {
                    if let Some(port) = bound.ports.remove(&entry.name) {
                        self.js_value_ports.insert(entry.name.clone(), port);
                    }
                }
                self.js_values = std::mem::take(&mut bound.js);
                self.values_bound = true;
            }
            self.bound = bound;
            self.wanted = Some(wanted);
        }
        let mut sockets = Sockets::new();
        for (package, by_name) in &self.bound.sockets {
            for (name, (kept, mode)) in by_name {
                let clones = clones_of(&format!("{package}.{name}"), kept)?;
                sockets.entry(package.clone()).or_default().insert(name.clone(), (clones, *mode));
            }
        }
        Ok(sockets)
    }
}

/// A clone of each socket of the listener `full`.
fn clones_of(full: &str, kept: &[TcpListener]) -> anyhow::Result<Vec<TcpListener>> {
    kept.iter()
        .map(TcpListener::try_clone)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| anyhow!("listener_bind: cannot share the socket of {full}: {error}"))
}

/// The port of the first socket of the listener `full`.
fn local_port(full: &str, sockets: &[TcpListener]) -> anyhow::Result<u16> {
    let first = sockets.first().ok_or_else(|| anyhow!("listener_bind: no address of {full} was bound"))?;
    Ok(first.local_addr().map_err(|error| anyhow!("listener_bind: cannot read the address of {full}: {error}"))?.port())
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

    use super::{
        BindForm, BindPlan, JsDefined, KeptListeners, ListenerBind, bind_plan, check_binds, parse_binds, plan, plan_with, with_defaults,
    };
    use crate::app::App;
    use crate::rust_runtime::{Activity, PackageState};
    use crate::tls_settings::{TlsModeSetting, TlsSettings};

    fn values(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    /// A tempdir with mode 0700.
    fn private_dir() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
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
        exact_paths: &[],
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
    /// same, and binds again when they change: the twin is the session with no socket while the package is inactive.
    #[tokio::test]
    async fn kept_sockets_stay_until_the_active_binds_change() {
        let dir = private_dir();
        std::fs::write(dir.path().join("package.json"), serde_json::json!({"ferrobase": {"packages": ["listening"]}}).to_string()).unwrap();
        // No data directory: no operator rows.
        let rust = RustPackages::new(vec![Arc::new(Listening) as Arc<dyn RustPackage>]).unwrap();
        let app = App::load(dir.path(), &[], rust).await.unwrap();
        let binds = parse_binds(&values(&["listening.greet=127.0.0.1:0/plain"])).unwrap();
        let mut kept = KeptListeners::new(binds, 0, true);
        kept.check(&app).unwrap();
        assert!(kept.ports().is_empty(), "nothing is bound before the first start");

        let no_js = JsDefined::new();
        let (first, _) = kept.sockets(&app, &[state(Activity::Active)], &no_js).unwrap();
        let port = *kept.ports().get("listening.greet").expect("the active package is bound");
        assert!(port > 0);
        let package = PackageName::parse("listening").unwrap();
        assert!(first[&package].contains_key("greet"));
        drop(first);
        // The kept socket outlives the clone that a package dropped: the port still takes a connection.
        std::net::TcpStream::connect(("127.0.0.1", port)).expect("the kept socket stays open");

        let (second, _) = kept.sockets(&app, &[state(Activity::Active)], &no_js).unwrap();
        assert_eq!(kept.ports().get("listening.greet"), Some(&port), "the same binds keep the same socket");
        assert!(second[&package].contains_key("greet"));
        drop(second);

        let (none, _) = kept.sockets(&app, &[state(Activity::Inactive)], &no_js).unwrap();
        // The session holds no socket now. A connect to the old port is no proof: another test can bind that port.
        assert!(none.is_empty() && kept.ports().is_empty(), "an inactive package has no socket");

        drop(kept.sockets(&app, &[state(Activity::Active)], &no_js).unwrap());
        assert!(kept.ports().contains_key("listening.greet"), "the package is active again: bound again");
    }

    /// Plan 3c-2, ruling 5: each JS listener that no value names gets `127.0.0.1:0/plain`; a value that names one wins
    /// (here an IPv6 loopback address); a Rust listener gets no default. With no JS listener, the binds stay as given.
    #[test]
    fn each_js_listener_that_no_value_names_gets_a_free_loopback_port() {
        let mut js = defined("notes.hello");
        js.extend(defined("notes.second"));
        let given = binds_of(&["notes.hello=[::1]:0/plain", "listening.greet=127.0.0.1:0/plain"]);
        let all = with_defaults(&given, &js);
        let texts: Vec<String> = all.iter().map(ListenerBind::text).collect();
        assert_eq!(texts, ["notes.hello=[::1]:0/plain", "listening.greet=127.0.0.1:0/plain", "notes.second=127.0.0.1:0/plain"]);
        let defaults: Vec<bool> = all.iter().map(|bind| bind.from_default).collect();
        assert_eq!(defaults, [false, false, true], "only the default is marked as one");
        let none: Vec<String> =
            with_defaults(&binds_of(&["listening.greet=127.0.0.1:0/plain"]), &JsDefined::new()).iter().map(ListenerBind::text).collect();
        assert_eq!(none, ["listening.greet=127.0.0.1:0/plain"]);
    }

    /// The JS listeners of a `dev` session (plan 3c-2, ruling 5): each one of the bundle is bound on a free loopback port,
    /// and its socket is kept across the restarts while the bundle defines it, with the definition of the bundle of each
    /// start; a name that a new bundle adds is bound at that start, and a name that it drops keeps its socket with its last
    /// definition (spec 8.9). A Rust listener with no value is not bound (the test above is the twin: a value binds it).
    /// With no defaults (`serve`), the session binds no JS listener that no value names.
    #[tokio::test]
    async fn kept_js_sockets_follow_the_bundle() {
        let (_dir, app) = app().await;
        let active = [state(Activity::Active)];
        let mut off = KeptListeners::new(Vec::new(), 0, false);
        let (_, js) = off.sockets(&app, &active, &defined("notes.hello")).unwrap();
        assert!(js.is_empty() && off.ports().is_empty(), "no defaults: no JS socket");
        let mut kept = KeptListeners::new(Vec::new(), 0, true);
        let (rust, js) = kept.sockets(&app, &active, &defined("notes.hello")).unwrap();
        assert!(rust.is_empty(), "a Rust listener with no value is not bound");
        let names: Vec<&str> = js.iter().map(|(entry, _)| entry.name.as_str()).collect();
        assert_eq!(names, ["notes.hello"]);
        let hello = *kept.ports().get("notes.hello").expect("the JS listener is bound");
        assert!(hello > 0);
        drop(js);
        std::net::TcpStream::connect(("127.0.0.1", hello)).expect("the kept socket stays open");

        let mut next = defined("notes.hello");
        if let Some(entry) = next.get_mut("notes.hello") {
            entry.options.idle = std::time::Duration::from_secs(120);
        }
        next.extend(defined("notes.second"));
        let (_, js) = kept.sockets(&app, &active, &next).unwrap();
        let names: Vec<(&str, u64)> = js.iter().map(|(entry, _)| (entry.name.as_str(), entry.options.idle.as_secs())).collect();
        assert_eq!(names, [("notes.hello", 120), ("notes.second", 60)], "the definitions of the new bundle");
        assert_eq!(kept.ports().get("notes.hello"), Some(&hello), "the same name keeps its socket");
        let second = *kept.ports().get("notes.second").expect("an added name is bound at the start");
        drop(js);

        let (_, js) = kept.sockets(&app, &active, &defined("notes.second")).unwrap();
        let names: Vec<(&str, u64)> = js.iter().map(|(entry, _)| (entry.name.as_str(), entry.options.idle.as_secs())).collect();
        assert_eq!(names, [("notes.hello", 120), ("notes.second", 60)], "a dropped name keeps its last definition");
        assert_eq!(kept.ports().get("notes.second"), Some(&second));
        assert_eq!(kept.ports().get("notes.hello"), Some(&hello), "a dropped name keeps its socket");
    }

    /// The events `listener_not_defined` of a capture, with their level and listener.
    fn not_defined(capture: &ferrobase_testlog::Capturing) -> Vec<(tracing::Level, String)> {
        capture
            .all()
            .into_iter()
            .filter(|line| line.field("event") == Some("listener_not_defined"))
            .map(|line| (line.level, line.field("listener").unwrap_or_default().to_owned()))
            .collect()
    }

    /// Fix round 3 of Task 8: a change of the active Rust packages binds the Rust values again, and the socket of a JS
    /// value stays (the same port, also for a value with port 0). The test holds the clone of the first JS socket, so a
    /// bind again could not get that port. The twin: the Rust value loses its socket while its package is inactive and
    /// gets one again when it is active.
    #[tokio::test]
    async fn a_change_of_the_rust_packages_keeps_the_js_values() {
        let (_dir, app) = app().await;
        let values = binds_of(&["listening.greet=127.0.0.1:0/plain", "notes.hello=127.0.0.1:0/plain"]);
        let mut kept = KeptListeners::new(values, 0, false);
        let js = defined("notes.hello");
        let (rust, held) = kept.sockets(&app, &[state(Activity::Active)], &js).unwrap();
        assert!(!rust.is_empty(), "the active package has its socket");
        let hello = *kept.ports().get("notes.hello").expect("the JS value is bound");
        assert!(kept.ports().contains_key("listening.greet"));

        let (rust, _) = kept.sockets(&app, &[state(Activity::Inactive)], &js).unwrap();
        assert!(rust.is_empty() && !kept.ports().contains_key("listening.greet"), "the inactive package has no socket");
        assert_eq!(kept.ports().get("notes.hello"), Some(&hello), "the JS value keeps its socket");

        let (rust, js_sockets) = kept.sockets(&app, &[state(Activity::Active)], &js).unwrap();
        assert!(!rust.is_empty() && kept.ports().contains_key("listening.greet"), "the active package is bound again");
        assert_eq!(kept.ports().get("notes.hello"), Some(&hello), "the JS value keeps its socket");
        let names: Vec<&str> = js_sockets.iter().map(|(entry, _)| entry.name.as_str()).collect();
        assert_eq!(names, ["notes.hello"]);
        drop(held);
    }

    /// A value of `listeners.bind` for a JS name of a `dev` session wins over the default. At the first start a value
    /// whose name the bundle does not define is `listener_unknown`, as in `serve` (the twin: the bundle that defines it
    /// starts). At a later start a bundle that no longer defines the bound name is no refusal (spec 8.9): the socket
    /// stays, and the start writes one `warn` line `listener_not_defined`; the start before it wrote none.
    #[tokio::test]
    async fn a_kept_js_bind_is_checked_at_the_first_start() {
        let (_dir, app) = app().await;
        let binds = || binds_of(&["notes.hello=127.0.0.1:0/plain"]);
        let mut refused = KeptListeners::new(binds(), 0, true);
        assert_eq!(error_code(refused.sockets(&app, &[], &defined("notes.second"))), "listener_unknown");

        let mut two = defined("notes.hello");
        two.extend(defined("notes.second"));
        let capture = ferrobase_testlog::Capturing::start();
        let mut kept = KeptListeners::new(binds(), 0, true);
        let (_, js) = kept.sockets(&app, &[], &two).unwrap();
        assert_eq!(js.len(), 2, "the bound name and the default of the other");
        let hello = *kept.ports().get("notes.hello").expect("the value is bound");
        assert!(not_defined(&capture).is_empty(), "the bundle defines each name");
        let (_, js) = kept.sockets(&app, &[], &defined("notes.second")).unwrap();
        let names: Vec<&str> = js.iter().map(|(entry, _)| entry.name.as_str()).collect();
        assert_eq!(names, ["notes.hello", "notes.second"], "the bound name stays served");
        assert_eq!(kept.ports().get("notes.hello"), Some(&hello), "the socket of the value stays");
        assert_eq!(not_defined(&capture), [(tracing::Level::WARN, "notes.hello".to_owned())]);
    }

    /// An app with the Rust package `listening` and the JS package `notes`.
    async fn app() -> (tempfile::TempDir, App) {
        let dir = private_dir();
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

    /// The JS listener `name` of the package `notes`, as the bundle defines it.
    fn defined(name: &str) -> JsDefined {
        let entry = ferrobase_js::ListenerEntry {
            package: PackageName::parse("notes").unwrap(),
            name: name.to_owned(),
            options: ferrobase_js::ListenerOptions {
                port: 7000,
                max_line: 1024,
                max_frame: 1024,
                idle: std::time::Duration::from_secs(60),
                close_reply: Vec::new(),
                has_connect: false,
            },
            index: 0,
        };
        JsDefined::from([(name.to_owned(), entry)])
    }

    /// K6 (plan 3c-2, ruling 3; mail-1a ruling 21 said that this test changes when a JS package can define a listener): a
    /// JS name that the bundle defines takes the form `/plain` only, and its TLS forms are `listener_needs_tls`; a JS name
    /// that the bundle does not define is `listener_unknown` in each form, with the key. Before the bundle loads, the bind
    /// of an installed JS package waits for the second check; the bind of a package that is not installed does not.
    #[tokio::test]
    async fn a_js_listener_name_takes_plain_only() {
        let (_dir, app) = app().await;
        assert!(
            app.packages.iter().any(|package| package.name.as_str() == "notes" && package.rust().is_none()),
            "the JS package is installed"
        );
        let tls = tls_on(&["127.0.0.1"], 8443);
        let js = defined("notes.hello");
        let plain = plan_with(&app, &binds_of(&["notes.hello=127.0.0.1:0/plain"]), &tls, &js).unwrap();
        assert_eq!(plain.len(), 1);
        assert_eq!((plain[0].full.as_str(), plain[0].mode), ("notes.hello", TlsMode::Plain));
        assert_eq!(plain[0].js.as_ref().map(|entry| entry.name.as_str()), Some("notes.hello"), "the plan holds the definition");
        for text in ["notes.hello=0.0.0.0:0", "notes.hello", "notes.hello=127.0.0.1:0"] {
            let refused = plan_with(&app, &binds_of(&[text]), &tls, &js).map(drop).unwrap_err().to_string();
            assert!(refused.starts_with("listener_needs_tls") && refused.contains(&format!("value {text})")), "{refused}");
        }
        for text in ["notes.smtp=0.0.0.0:0", "notes.smtp", "notes.smtp=127.0.0.1:0/plain"] {
            let refused = plan_with(&app, &binds_of(&[text]), &tls, &js).map(drop).unwrap_err().to_string();
            assert!(refused.starts_with("listener_unknown") && refused.contains(&format!("value {text})")), "{refused}");
        }
        let waiting = plan(&app, &binds_of(&["notes.smtp=127.0.0.1:0/plain", "notes.hello"]), &tls).unwrap();
        assert!(waiting.is_empty(), "the binds of a JS package wait for the bundle: {waiting:?}");
        assert_eq!(error_code(plan(&app, &binds_of(&["absent.hello=127.0.0.1:0/plain"]), &tls)), "listener_unknown");
        assert_eq!(error_code(plan_with(&app, &binds_of(&["listening.secure=0.0.0.0:0"]), &tls, &js)), "(passed)");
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
