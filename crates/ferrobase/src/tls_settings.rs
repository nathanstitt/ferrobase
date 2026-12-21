//! The settings of TLS (plan 1e-8 ruling 6): the keys `tls.*`, each a deployment value with no flag and no secret. A
//! refusal names the key, its source and the rule; it never holds a value, and never the email of the ACME account.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;

use anyhow::{Context as _, bail};
use ferrobase_config::{FileRule, KeySpec, Layers, Level, MAX_CONFIG_BYTES, Place, Raw, Registry, Source, read_checked_file};
use ferrobase_tls::{acme::ChallengeKind, error::TlsError, service::FileSource};
use url::{Host, Url};

use crate::{
    file_settings::refusal,
    serve_settings::{scalar, whole},
};

/// A key of TLS: of the shard (plan 9-1, ruling 8), as TLS ends in front of the orgs of a shard.
const fn tls_key(key: &'static str, repeat: bool) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat, level: Level::Shard }
}

/// The mode (`tls.mode`).
#[derive(Clone, PartialEq, Eq)]
pub enum TlsModeSetting {
    /// No TLS listener.
    Off,
    /// Certificates from an ACME service.
    Acme {
        /// The directory URL (`tls.acme.directory`, with `letsencrypt` and `staging` spelled out).
        directory: String,
        /// `tls.acme.email`: never printed.
        email: Option<String>,
        /// `tls.acme.challenge`.
        challenge: ChallengeKind,
        /// `tls.httpPort`: used with HTTP-01 only.
        http_port: u16,
    },
    /// A certificate and a key from files.
    Files {
        /// `tls.certFile`.
        cert: PathBuf,
        /// `tls.keyFile`.
        key: PathBuf,
    },
}

impl std::fmt::Debug for TlsModeSetting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TlsModeSetting::Off => f.write_str("Off"),
            TlsModeSetting::Acme { directory, email, challenge, http_port } => f
                .debug_struct("Acme")
                .field("directory", directory)
                .field("email", &email.as_ref().map(|_| "<set>"))
                .field("challenge", challenge)
                .field("http_port", http_port)
                .finish(),
            TlsModeSetting::Files { cert, key } => f.debug_struct("Files").field("cert", cert).field("key", key).finish(),
        }
    }
}

/// The settings of TLS (ruling 6). `Debug` hides the email (through the mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsSettings {
    /// `tls.mode` and the keys of the mode.
    pub mode: TlsModeSetting,
    /// `tls.port`.
    pub port: u16,
    /// `tls.bind`.
    pub bind: Vec<IpAddr>,
    /// True when `bind` is the default (ruling 7).
    pub default_bind: bool,
    /// `tls.domains`.
    pub domains: Vec<String>,
    /// A `tls.*` key is set while the mode is off.
    pub keys_unused: bool,
}

impl Default for TlsSettings {
    fn default() -> Self {
        TlsSettings {
            mode: TlsModeSetting::Off,
            port: 443,
            bind: vec![IpAddr::V4(Ipv4Addr::UNSPECIFIED), IpAddr::V6(Ipv6Addr::UNSPECIFIED)],
            default_bind: true,
            domains: Vec::new(),
            keys_unused: false,
        }
    }
}

impl TlsSettings {
    /// The ten keys (ruling 6).
    pub const KEYS: &'static [KeySpec] = &[
        tls_key("tls.mode", false),
        tls_key("tls.port", false),
        tls_key("tls.bind", true),
        tls_key("tls.domains", true),
        tls_key("tls.acme.directory", false),
        tls_key("tls.acme.email", false),
        tls_key("tls.acme.challenge", false),
        tls_key("tls.httpPort", false),
        tls_key("tls.certFile", false),
        tls_key("tls.keyFile", false),
    ];

    /// Resolves the keys; `http.publicUrl` is read from the layers (ruling 8).
    ///
    /// # Errors
    /// A bad value: the key, its source and the rule.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<TlsSettings> {
        let (kind, mode_source) = resolve_kind(layers, registry)?;
        let port = port_of(layers, registry, "tls.port", DEFAULT_PORT)?;
        let http_port = port_of(layers, registry, "tls.httpPort", DEFAULT_HTTP_PORT)?;
        let (bind, default_bind) = resolve_bind(layers, registry)?;
        let public = public_url(layers, registry)?;
        let domains = resolve_domains(layers, registry, public.as_ref().and_then(|(url, _)| url.as_ref()))?;
        let acme = (resolve_directory(layers, registry)?, resolve_email(layers, registry)?, resolve_challenge(layers, registry)?);
        let files = (path_of(layers, registry, "tls.certFile")?, path_of(layers, registry, "tls.keyFile")?);
        let why = format!("when tls.mode is {} ({})", kind.name(), mode_source.describe("tls.mode"));
        let mode = match kind {
            Kind::Off => TlsModeSetting::Off,
            Kind::Acme => {
                for (key, set) in [("tls.certFile", &files.0), ("tls.keyFile", &files.1)] {
                    if let Some((_, source)) = set {
                        return Err(refusal(key, source, &format!("must not be set {why}")));
                    }
                }
                let (directory, email, challenge) = acme;
                if challenge == ChallengeKind::Http01 && port.0 == http_port.0 && port.0 != 0 {
                    let source = http_port.1.as_ref().or(port.1.as_ref()).unwrap_or(&mode_source);
                    return Err(refusal("tls.httpPort", source, "must differ from tls.port when tls.acme.challenge is http-01"));
                }
                TlsModeSetting::Acme { directory, email, challenge, http_port: http_port.0 }
            }
            Kind::Files => {
                let cert = files.0.ok_or_else(|| refusal("tls.certFile", &mode_source, &format!("is required {why}")))?;
                let key = files.1.ok_or_else(|| refusal("tls.keyFile", &mode_source, &format!("is required {why}")))?;
                TlsModeSetting::Files { cert: cert.0, key: key.0 }
            }
        };
        let settings = TlsSettings {
            mode,
            port: port.0,
            bind,
            default_bind,
            domains,
            keys_unused: kind == Kind::Off && any_key_set(layers, registry),
        };
        match &public {
            Some((Some(url), source)) => check_public_url(&settings, kind, url, source, &why)?,
            Some((None, source)) if settings.on() => return Err(refusal("http.publicUrl", source, &format!("must be a URL {why}"))),
            None if settings.on() => bail!("the setting http.publicUrl: is required {why}"),
            _ => {}
        }
        Ok(settings)
    }

    /// True when `tls.mode` is not `off`.
    #[must_use]
    pub fn on(&self) -> bool {
        !matches!(self.mode, TlsModeSetting::Off)
    }

    /// Refuses `tls.port`, and `tls.httpPort` with HTTP-01, when one equals `http.port` (not 0, which is a free port).
    /// On Linux the second bind fails with no key in its message; on macOS both binds succeed and the loopback clients
    /// of that port reach the other listener.
    ///
    /// # Errors
    /// The key that clashes and the rule, with no value.
    pub fn check_http_port(&self, http_port: u16) -> anyhow::Result<()> {
        if http_port == 0 {
            return Ok(());
        }
        let port80 = match &self.mode {
            TlsModeSetting::Acme { challenge: ChallengeKind::Http01, http_port, .. } => Some(*http_port),
            _ => None,
        };
        for (key, port) in [("tls.port", self.on().then_some(self.port)), ("tls.httpPort", port80)] {
            if port == Some(http_port) {
                bail!("the setting {key}: must differ from http.port, which the loopback listener uses");
            }
        }
        Ok(())
    }
}

/// The two files of the files mode, read with the checks of ruling 19: the certificate file must not be writable by the
/// group or others, the key file must have no access for the group or others, each file is at most
/// [`MAX_CONFIG_BYTES`] (1 MiB), a link is followed one time, and a FIFO, a directory or a file of another owner is refused.
/// The service calls it at the start and at each reload. A refusal is the text of the check, with the path and the rule,
/// never file content.
pub fn file_source(cert: PathBuf, key: PathBuf) -> FileSource {
    Box::new(move || {
        let chain = read_checked_file(&cert, "TLS certificate file", FileRule { max_bytes: MAX_CONFIG_BYTES, private: false })
            .map_err(|error| TlsError::File(error.message))?;
        let key = read_checked_file(&key, "TLS key file", FileRule { max_bytes: MAX_CONFIG_BYTES, private: true })
            .map_err(|error| TlsError::File(error.message))?;
        Ok((chain, key))
    })
}

const DEFAULT_PORT: u16 = 443;
/// The default of `tls.httpPort`.
pub const DEFAULT_HTTP_PORT: u16 = 80;
/// The directory of the production service of Let's Encrypt (`tls.acme.directory = letsencrypt`).
const LETSENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
/// The directory of its staging service (`tls.acme.directory = staging`).
const STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Off,
    Acme,
    Files,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Off => "off",
            Kind::Acme => "acme",
            Kind::Files => "files",
        }
    }
}

fn resolve_kind(layers: &Layers, registry: &Registry) -> anyhow::Result<(Kind, Source)> {
    let Some((text, source)) = scalar(layers, registry, "tls.mode")? else { return Ok((Kind::Off, Source::Default)) };
    match text.as_str() {
        "off" => Ok((Kind::Off, source)),
        "acme" => Ok((Kind::Acme, source)),
        "files" => Ok((Kind::Files, source)),
        _ => Err(refusal("tls.mode", &source, "must be off, acme or files")),
    }
}

/// A port from 0 to 65 535 (0 is a free port, for the tests) and the source that gave it.
fn port_of(layers: &Layers, registry: &Registry, key: &str, default: u16) -> anyhow::Result<(u16, Option<Source>)> {
    match whole(layers, registry, key, 0, u64::from(u16::MAX))? {
        Some((value, source)) => Ok((u16::try_from(value).with_context(|| format!("the setting {key} is not a port"))?, Some(source))),
        None => Ok((default, None)),
    }
}

/// The items of a key that takes a list (a comma also splits an item, as `http.allowOrigin` does), with its source.
fn list_of(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Option<(Vec<String>, Source)>> {
    match layers.raw(registry, key) {
        None => Ok(None),
        Some((Raw::Texts(texts), source)) => {
            let items: Vec<String> =
                texts.iter().flat_map(|text| text.split(',')).map(|item| item.trim().to_owned()).filter(|item| !item.is_empty()).collect();
            if items.is_empty() {
                return Err(refusal(key, &source, "must name at least one value"));
            }
            Ok(Some((items, source)))
        }
        Some((Raw::Json(_), source)) => Err(refusal(key, &source, "must be a list of texts")),
    }
}

fn resolve_bind(layers: &Layers, registry: &Registry) -> anyhow::Result<(Vec<IpAddr>, bool)> {
    let Some((items, source)) = list_of(layers, registry, "tls.bind")? else {
        return Ok((TlsSettings::default().bind, true));
    };
    let bind = items
        .iter()
        .map(|item| item.parse::<IpAddr>().map_err(|_| refusal("tls.bind", &source, "must be a list of IP addresses")))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if bind.iter().enumerate().any(|(at, address)| bind[..at].contains(address)) {
        return Err(refusal("tls.bind", &source, "must list each address one time"));
    }
    Ok((bind, false))
}

/// `http.publicUrl` from the layers, when it is set: the URL (`None` when the text is not one) and its source. Auth checks
/// the key itself; this reads the scheme and the host only.
fn public_url(layers: &Layers, registry: &Registry) -> anyhow::Result<Option<(Option<Url>, Source)>> {
    let Some((Raw::Texts(texts), source)) = layers.raw(registry, "http.publicUrl") else { return Ok(None) };
    Ok(Some((texts.first().and_then(|text| Url::parse(text).ok()), source)))
}

/// The host of a URL as a name that `tls.domains` can list: a DNS name, or the text of an IP address.
fn host_of(url: &Url) -> Option<String> {
    match url.host()? {
        Host::Domain(name) => Some(name.to_ascii_lowercase()),
        Host::Ipv4(address) => Some(address.to_string()),
        Host::Ipv6(address) => Some(address.to_string()),
    }
}

fn resolve_domains(layers: &Layers, registry: &Registry, public: Option<&Url>) -> anyhow::Result<Vec<String>> {
    let Some((items, source)) = list_of(layers, registry, "tls.domains")? else {
        return Ok(public.and_then(host_of).into_iter().collect());
    };
    // DNS names are case-insensitive: an upper-case entry is its lower-case form.
    let items: Vec<String> = items.iter().map(|name| name.to_ascii_lowercase()).collect();
    for (at, name) in items.iter().enumerate() {
        if !is_domain(name) {
            return Err(refusal(
                "tls.domains",
                &source,
                "must list DNS names: lower case, 1 to 253 bytes, at least two labels of a-z, 0-9 and -, no `*` and no IP address",
            ));
        }
        if items[..at].contains(name) {
            return Err(refusal("tls.domains", &source, "must list each name one time"));
        }
    }
    Ok(items)
}

/// The domain rule of ruling 6. The static TLS names of the packages follow it too (mail-1a, ruling 14).
pub(crate) fn is_domain(name: &str) -> bool {
    if name.is_empty() || name.len() > 253 || name.parse::<IpAddr>().is_ok() {
        return false;
    }
    let label = |part: &str| {
        (1..=63).contains(&part.len())
            && !part.starts_with('-')
            && !part.ends_with('-')
            && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    };
    // A URL parser reads a last label of numbers as an IPv4 form (`1.2.3.256`, `0x7f.1`, `a.0x7f`, `a.0123`): the last
    // label must hold a letter, and a `0x` number is no letter form.
    let last = name.rsplit('.').next().unwrap_or_default();
    let hex_number = last.strip_prefix("0x").is_some_and(|rest| rest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let has_letter = last.bytes().any(|byte| byte.is_ascii_lowercase());
    name.split('.').count() >= 2 && name.split('.').all(label) && has_letter && !hex_number
}

fn resolve_directory(layers: &Layers, registry: &Registry) -> anyhow::Result<String> {
    let Some((text, source)) = scalar(layers, registry, "tls.acme.directory")? else { return Ok(LETSENCRYPT.to_owned()) };
    match text.as_str() {
        "letsencrypt" => Ok(LETSENCRYPT.to_owned()),
        "staging" => Ok(STAGING.to_owned()),
        _ => match Url::parse(&text) {
            Ok(url)
                if url.scheme() == "https"
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none() =>
            {
                Ok(text)
            }
            _ => Err(refusal("tls.acme.directory", &source, "must be letsencrypt, staging or an https URL")),
        },
    }
}

/// `tls.acme.email`: ASCII, at most 254 bytes, one `@` with text on both sides, no space or control character. A message
/// never holds the text.
fn resolve_email(layers: &Layers, registry: &Registry) -> anyhow::Result<Option<String>> {
    let Some((text, source)) = scalar(layers, registry, "tls.acme.email")? else { return Ok(None) };
    let mut parts = text.split('@');
    let sides = (parts.next(), parts.next(), parts.next());
    let one_at = matches!(sides, (Some(local), Some(domain), None) if !local.is_empty() && !domain.is_empty());
    let plain = text.len() <= 254 && text.bytes().all(|byte| byte.is_ascii_graphic());
    if !one_at || !plain {
        return Err(refusal("tls.acme.email", &source, "must be an email address: ASCII, at most 254 bytes, one @, no space"));
    }
    Ok(Some(text))
}

fn resolve_challenge(layers: &Layers, registry: &Registry) -> anyhow::Result<ChallengeKind> {
    let Some((text, source)) = scalar(layers, registry, "tls.acme.challenge")? else { return Ok(ChallengeKind::TlsAlpn01) };
    match text.as_str() {
        "tls-alpn-01" => Ok(ChallengeKind::TlsAlpn01),
        "http-01" => Ok(ChallengeKind::Http01),
        _ => Err(refusal("tls.acme.challenge", &source, "must be tls-alpn-01 or http-01")),
    }
}

/// An absolute path of `key`, with its source.
fn path_of(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Option<(PathBuf, Source)>> {
    let Some((text, source)) = scalar(layers, registry, key)? else { return Ok(None) };
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return Err(refusal(key, &source, "must be an absolute path"));
    }
    Ok(Some((path, source)))
}

/// A `tls.*` key other than `tls.mode` has a value in a layer.
fn any_key_set(layers: &Layers, registry: &Registry) -> bool {
    TlsSettings::KEYS.iter().filter(|spec| spec.key != "tls.mode").any(|spec| layers.raw(registry, spec.key).is_some())
}

/// The rule of ruling 8: with the mode on, the public URL is `https`, its host is one of `tls.domains`, and with `acme`
/// it is a DNS name.
fn check_public_url(settings: &TlsSettings, kind: Kind, url: &Url, source: &Source, why: &str) -> anyhow::Result<()> {
    if !settings.on() {
        return Ok(());
    }
    if url.scheme() != "https" {
        return Err(refusal("http.publicUrl", source, &format!("must be an https URL {why}")));
    }
    let host = host_of(url).unwrap_or_default();
    if kind == Kind::Acme && host.parse::<IpAddr>().is_ok() {
        return Err(refusal("http.publicUrl", source, &format!("must name a DNS host, not an IP address {why}")));
    }
    // The host of the URL is a managed name when `tls.domains` is not set: it passes the rule of a listed name (an IP
    // address passes with `files` only).
    if host.parse::<IpAddr>().is_err() && !is_domain(&host) {
        return Err(refusal("http.publicUrl", source, &format!("must have a host that is a valid DNS name for tls.domains {why}")));
    }
    if !settings.domains.contains(&host) {
        return Err(refusal("http.publicUrl", source, &format!("must have a host that tls.domains lists {why}")));
    }
    Ok(())
}
