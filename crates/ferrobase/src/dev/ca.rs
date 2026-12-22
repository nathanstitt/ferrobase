//! The development CA of a user and the server certificates of `ferrobase dev --tls` (spec 14).
//!
//! One CA for each user of the machine, in [`ca_dir`]: `ca.pem` (the certificate) and `ca.key` (its key). The directory
//! has the mode 0700 and the key file 0600, and the user owns both; a symbolic link is refused. The CA is made on first
//! use, in a temporary directory beside its place, and then moved there with one rename, so that no reader sees half a
//! CA and two processes cannot make two CAs. A temporary directory that an interrupted creation left is removed at the
//! next load (only a directory of this user with the mode 0700).
//!
//! The name constraints of the CA (critical) permit only `localhost`, the names below `local`, and the loopback,
//! private and link-local address ranges: a certificate that the CA signs for a public name does not verify, and
//! [`DevCa::server_certificate`] refuses such a name before it signs. The CA
//! signs only the server certificates of the dev server, which stay in memory. No key is written to a log or an error.
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer,
    KeyPair, KeyUsagePurpose, NameConstraints, PKCS_ECDSA_P256_SHA256, PublicKeyData, SanType,
};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use time::{Duration, OffsetDateTime};

/// The days that the CA is valid (`notAfter - notBefore`).
pub const CA_DAYS: i64 = 730;
/// The days that a server certificate is valid (`notAfter - notBefore`).
pub const SERVER_DAYS: i64 = 90;
/// A CA with fewer days left than this gives a warning at each start of the dev server.
pub const CA_WARN_DAYS: i64 = 30;

const KEY_FILE: &str = "ca.key";
/// The copy of the CA certificate that `ferrobase dev trust` gives to `security`, `simctl` and `adb`: the certificate
/// that was checked, encoded again, in a private file of the private CA directory (Trust review, item 1).
pub const INSTALL_FILE: &str = "ca.install.pem";
/// The file of the CA certificate in the CA directory (the file that `ferrobase dev trust` installs).
pub const CERT_FILE: &str = "ca.pem";
/// A CA file is a few hundred bytes; a larger file is not read into memory.
const FILE_LIMIT: u64 = 64 * 1024;
/// The DNS names that the CA permits: `localhost` and each name below `local` (a constraint permits its subdomains).
const PERMITTED_DNS: [&str; 2] = ["localhost", "local"];
/// The address ranges that the CA permits (spec 14).
const PERMITTED_IPS: [(IpAddr, u8); 8] = [
    (IpAddr::V4(Ipv4Addr::new(127, 0, 0, 0)), 8),
    (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)), 8),
    (IpAddr::V4(Ipv4Addr::new(172, 16, 0, 0)), 12),
    (IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0)), 16),
    (IpAddr::V4(Ipv4Addr::new(169, 254, 0, 0)), 16),
    (IpAddr::V6(Ipv6Addr::LOCALHOST), 128),
    (IpAddr::V6(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0)), 7),
    (IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0)), 10),
];

/// The directory of the CA: `FERROBASE_DEV_CA_DIR`, else `<config>/ferrobase/dev-ca` (spec 14). `<config>` is
/// `~/Library/Application Support` on macOS, else `$XDG_CONFIG_HOME` (when it is an absolute path) or `~/.config`.
///
/// # Errors
/// `FERROBASE_DEV_CA_DIR` is not an absolute path: a relative path depends on the directory of the process, and a path
/// that starts with `-` would go to a program as an option (Trust review, item 4).
pub fn ca_dir(env: impl Fn(&str) -> Option<String>, home: &Path, macos: bool) -> Result<PathBuf, CaError> {
    let dir = match env("FERROBASE_DEV_CA_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let config = if macos {
                home.join("Library").join("Application Support")
            } else {
                env("XDG_CONFIG_HOME").map(PathBuf::from).filter(|dir| dir.has_root()).unwrap_or_else(|| home.join(".config"))
            };
            config.join("ferrobase").join("dev-ca")
        }
    };
    // Review 36, item 1: also a relative home directory gives a relative path.
    if dir.is_absolute() { Ok(dir) } else { Err(CaError::RelativeDir(dir)) }
}

/// An error of the development CA. No variant holds key material.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
    /// The directory of the CA is a relative path (`FERROBASE_DEV_CA_DIR`, or the home directory).
    #[error("the directory of the development CA ({}) must be an absolute path; set FERROBASE_DEV_CA_DIR to one", .0.display())]
    RelativeDir(PathBuf),
    /// The key file has a mode that gives other users access.
    #[error("the key file {0} can be read by other users (mode {1:o}); it must be 0600")]
    KeyNotPrivate(PathBuf, u32),
    /// The directory of the CA has a mode that gives other users access.
    #[error("the directory {0} of the development CA can be opened by other users (mode {1:o}); it must be 0700")]
    DirNotPrivate(PathBuf, u32),
    /// The directory or a file of the CA belongs to another user.
    #[error("{0} belongs to another user; the development CA must belong to you")]
    NotOwned(PathBuf),
    /// The directory or a file of the CA is a symbolic link.
    #[error("{0} is a symbolic link; the development CA does not follow links")]
    Link(PathBuf),
    /// The CA ended (its `notAfter` is past).
    #[error("the development CA in {0} ended on {1}; run `ferrobase dev trust --remove`, then `ferrobase dev trust`")]
    Ended(PathBuf, String),
    /// A file of the CA is missing, damaged, or does not agree with the other file. The files are not replaced.
    #[error("the development CA in {0} cannot be read: {1}")]
    Unreadable(PathBuf, String),
    /// A read or a write failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The certificate could not be made.
    #[error("cannot make a certificate: {0}")]
    Make(String),
    /// A name of a server certificate is outside the name constraints of the CA: a client would refuse the
    /// certificate.
    #[error(
        "the development CA cannot sign a certificate for {0}: it signs only localhost, the names below .local, and the loopback, private and link-local addresses"
    )]
    NotPermitted(String),
    /// The CA is of an older or another form: not the extended key usage `serverAuth` only, a path length other than 0,
    /// other name constraints, or a lifetime over [`CA_DAYS`]. [`DevCa::load_or_create`] makes a new CA in its place.
    #[error("the development CA in {0} is of an older form; run `ferrobase dev trust --remove`, then `ferrobase dev trust`")]
    Outdated(PathBuf),
    /// A parent directory of the CA directory belongs to another user (not root), or other users can write to it
    /// (with no sticky bit): such a user could put another directory in the place of the CA.
    #[error(
        "the directory {0} above the development CA can be changed by another user; use a directory that only you (or root) can change, or set FERROBASE_DEV_CA_DIR"
    )]
    ParentNotPrivate(PathBuf),
}

/// The CA of this user.
pub struct DevCa {
    cert_pem: String,
    cert_der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
    not_after: OffsetDateTime,
}

impl fmt::Debug for DevCa {
    // The key is not in the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevCa").field("not_after", &self.not_after).finish_non_exhaustive()
    }
}

impl DevCa {
    /// Reads the CA of `dir`, or makes it (the directory with mode 0700, `ca.key` with 0600, written in a temporary
    /// directory and moved to `dir` with a rename).
    ///
    /// # Errors
    /// Each error of [`DevCa::load`]; a damaged CA is an error and is not replaced. An I/O error when the CA is made.
    pub fn load_or_create(dir: &Path, now: OffsetDateTime) -> Result<DevCa, CaError> {
        let loaded = match Self::load(dir, now) {
            Err(CaError::Outdated(_)) => {
                // No release exists, so a CA of the older form has no upgrade path: it is made again.
                tracing::warn!(
                    "the development CA in {} is of another form (its extended key usage, path length, name constraints or lifetime): a new CA replaces it; run `ferrobase dev trust` again",
                    dir.display()
                );
                Self::remove(dir)?;
                None
            }
            other => other?,
        };
        let ca = match loaded {
            Some(ca) => ca,
            None => {
                remove_leftover_install_file(dir)?;
                create(dir, now)?;
                Self::load(dir, now)?.ok_or_else(|| unreadable(dir, "the new CA is not in the directory"))?
            }
        };
        // Only now that the CA is in its place: a creation of another process that this removes ends in `create` as a
        // lost race, and its `load` reads the CA that is in the place.
        remove_stale_temporaries(dir);
        Ok(ca)
    }

    /// Reads the CA of `dir`; `Ok(None)` when the directory does not exist or has no file of a CA.
    ///
    /// # Errors
    /// A symbolic link, a directory or a key file that other users can open or that another user owns, one file
    /// without the other, a damaged file, a key that is not the key of the certificate, or a CA that ended.
    pub fn load(dir: &Path, now: OffsetDateTime) -> Result<Option<DevCa>, CaError> {
        check_parents(dir)?;
        if !check_dir(dir)? {
            return Ok(None);
        }
        let key = read_file(&dir.join(KEY_FILE), true)?;
        let cert = read_file(&dir.join(CERT_FILE), false)?;
        match (key, cert) {
            (None, None) => Ok(None),
            (Some(key), Some(cert)) => Self::from_pem(dir, &cert, &key, now).map(Some),
            (None, Some(_)) => Err(unreadable(dir, "ca.pem has no ca.key")),
            (Some(_), None) => Err(unreadable(dir, "ca.key has no ca.pem")),
        }
    }

    fn from_pem(dir: &Path, cert_pem: &str, key_pem: &str, now: OffsetDateTime) -> Result<DevCa, CaError> {
        let key = KeyPair::from_pem(key_pem).map_err(|_| unreadable(dir, "ca.key is not a key"))?;
        let cert_der = only_certificate(cert_pem).ok_or_else(|| unreadable(dir, "ca.pem is not exactly one certificate"))?;
        let not_after = {
            let (rest, cert) =
                x509_parser::parse_x509_certificate(&cert_der).map_err(|_| unreadable(dir, "ca.pem is not a certificate"))?;
            if !rest.is_empty() {
                return Err(unreadable(dir, "ca.pem has bytes after its certificate"));
            }
            if cert.public_key().raw != key.subject_public_key_info().as_slice() {
                return Err(unreadable(dir, "ca.key is not the key of ca.pem"));
            }
            let is_ca = cert.basic_constraints().ok().flatten().is_some_and(|basic| basic.value.ca);
            if !is_ca {
                return Err(unreadable(dir, "ca.pem is not a CA"));
            }
            let server_auth_only = cert.extended_key_usage().ok().flatten().is_some_and(|eku| {
                let eku = &eku.value;
                eku.server_auth
                    && !(eku.any || eku.client_auth || eku.code_signing || eku.email_protection || eku.time_stamping || eku.ocsp_signing)
                    && eku.other.is_empty()
            });
            // TLS review, item 3: the CA must be of the form of `ca_params`: path length 0, the name constraints (and no
            // other), and a lifetime of at most CA_DAYS. A CA of another form is made again, as an older form.
            let path_len_0 = cert.basic_constraints().ok().flatten().is_some_and(|basic| basic.value.path_len_constraint == Some(0));
            let validity = cert.validity();
            let lifetime_ok = validity.not_after.to_datetime() - validity.not_before.to_datetime() <= Duration::days(CA_DAYS);
            if !server_auth_only || !path_len_0 || !lifetime_ok || !has_the_name_constraints(&cert) {
                return Err(CaError::Outdated(dir.to_path_buf()));
            }
            cert.validity().not_after.to_datetime()
        };
        if now >= not_after {
            return Err(CaError::Ended(dir.to_path_buf(), day(not_after)));
        }
        let issuer = Issuer::from_ca_cert_der(&cert_der, key).map_err(|_| unreadable(dir, "ca.pem is not a CA"))?;
        // The text that this CA gives out is the checked certificate encoded again, not the text of the file.
        Ok(DevCa { cert_pem: pem_of_der(&cert_der), cert_der, issuer, not_after })
    }

    /// Writes [`INSTALL_FILE`] in `dir` (mode 0600, in the private directory) with the PEM of this CA, in place of an
    /// older file, and gives its path. The installers read these bytes, which this CA checked: no later change of
    /// `ca.pem` reaches them.
    ///
    /// # Errors
    /// `dir` is not a private directory of this user, or the file cannot be written.
    pub fn write_install_file(&self, dir: &Path) -> Result<PathBuf, CaError> {
        write_install_file(dir, &self.cert_pem)
    }

    /// For `dev trust --remove`: the PEM of the CA in `dir`, when `ca.pem` is one certificate of the form of our CA (a
    /// CA with our name; also one that ended or is of an older form, which [`DevCa::load`] refuses). `Ok(None)`: the
    /// directory has no `ca.pem`.
    ///
    /// # Errors
    /// The directory is a link, belongs to another user or can be opened by other users, or `ca.pem` is not one
    /// certificate of our CA: nothing is removed from a trust store then.
    pub fn removable_pem(dir: &Path) -> Result<Option<String>, CaError> {
        check_parents(dir)?;
        if !check_dir(dir)? {
            return Ok(None);
        }
        let Some(text) = read_file(&dir.join(CERT_FILE), false)? else { return Ok(None) };
        let der = only_certificate(&text).ok_or_else(|| unreadable(dir, "ca.pem is not exactly one certificate"))?;
        let (rest, cert) = x509_parser::parse_x509_certificate(&der).map_err(|_| unreadable(dir, "ca.pem is not a certificate"))?;
        let ours = cert.subject().iter_common_name().any(|name| name.as_str().is_ok_and(|name| name == CA_NAME));
        let is_ca = cert.basic_constraints().ok().flatten().is_some_and(|basic| basic.value.ca);
        if !rest.is_empty() || !ours || !is_ca {
            return Err(unreadable(dir, "ca.pem is not the certificate of the development CA"));
        }
        Ok(Some(pem_of_der(&der)))
    }

    /// The certificate of the CA as PEM text (not the key).
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// The certificate of the CA as DER.
    pub fn cert_der(&self) -> &CertificateDer<'static> {
        &self.cert_der
    }

    /// The SHA-256 fingerprint of the certificate (TLS review, item 1): upper-case hex pairs with colons, as a phone
    /// shows it. A user compares it on the phone before trusting a CA that came over plain HTTP.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        fingerprint_of_der(&self.cert_der)
    }

    /// The whole days until the end of the CA, for the warning of [`CA_WARN_DAYS`].
    pub fn days_left(&self, now: OffsetDateTime) -> i64 {
        (self.not_after - now).whole_days()
    }

    /// A server certificate for `names` (DNS names and IP addresses), valid for [`SERVER_DAYS`], with its new key.
    /// The chain is the server certificate and then the CA. Nothing is written.
    ///
    /// # Errors
    /// A name outside the name constraints of the CA (`NotPermitted`), a DNS name that a certificate cannot hold, or a
    /// failure of the key generation or of the signature.
    pub fn server_certificate(&self, names: &[ServerName], now: OffsetDateTime) -> Result<ServerCertificate, CaError> {
        if let Some(name) = names.iter().find(|name| !permitted(name)) {
            return Err(CaError::NotPermitted(match name {
                ServerName::Dns(dns) => dns.clone(),
                ServerName::Ip(ip) => ip.to_string(),
            }));
        }
        self.sign(names, now)
    }

    /// Signs a server certificate for `names` with no check of the names.
    fn sign(&self, names: &[ServerName], now: OffsetDateTime) -> Result<ServerCertificate, CaError> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(make)?;
        let mut params = CertificateParams::default();
        params.distinguished_name = distinguished_name("ferrobase dev server");
        params.subject_alt_names = names
            .iter()
            .map(|name| match name {
                ServerName::Dns(dns) => dns.clone().try_into().map(SanType::DnsName).map_err(make),
                ServerName::Ip(ip) => Ok(SanType::IpAddress(*ip)),
            })
            .collect::<Result<_, _>>()?;
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        (params.not_before, params.not_after) = validity(now, SERVER_DAYS);
        // A leaf ends no later than its CA (CA review, item 4).
        params.not_after = params.not_after.min(self.not_after);
        let cert = params.signed_by(&key, &self.issuer).map_err(make)?;
        Ok(ServerCertificate {
            chain: vec![cert.der().clone(), self.cert_der.clone()],
            key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        })
    }

    /// Deletes the two files and the directory. A directory that does not exist is no error; a symbolic link is.
    ///
    /// # Errors
    /// `dir` is a symbolic link or not a directory, or a delete failed.
    pub fn remove(dir: &Path) -> io::Result<()> {
        let meta = match fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not the directory of a CA", dir.display())));
        }
        // TLS review, item 4: a directory with another file is not only a CA (a wrong FERROBASE_DEV_CA_DIR): nothing
        // is deleted.
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            if name != KEY_FILE && name != CERT_FILE && name != INSTALL_FILE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "the CA directory {} holds other files than ca.key, ca.pem and ca.install.pem (for example {}): nothing is deleted",
                        dir.display(),
                        name.to_string_lossy()
                    ),
                ));
            }
        }
        for file in [KEY_FILE, CERT_FILE, INSTALL_FILE] {
            match fs::remove_file(dir.join(file)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        fs::remove_dir(dir)
    }
}

/// A name of a server certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerName {
    /// A DNS name, such as `localhost`.
    Dns(String),
    /// An IP address.
    Ip(IpAddr),
}

/// A server certificate and its key, in memory.
pub struct ServerCertificate {
    /// The server certificate, then the CA.
    pub chain: Vec<CertificateDer<'static>>,
    /// The key of the server certificate (PKCS #8).
    pub key: PrivateKeyDer<'static>,
}

impl fmt::Debug for ServerCertificate {
    // The key is not in the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerCertificate").field("chain", &self.chain.len()).finish_non_exhaustive()
    }
}

/// The names of the server certificate of `dev --tls`: `localhost`, `127.0.0.1`, `::1`, `10.0.2.2` (the host as the
/// Android emulator sees it), and the LAN address.
pub fn server_names(lan: Option<IpAddr>) -> Vec<ServerName> {
    let mut names = vec![
        ServerName::Dns("localhost".to_string()),
        ServerName::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ServerName::Ip(IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ServerName::Ip(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2))),
    ];
    if let Some(lan) = lan.map(ServerName::Ip).filter(|lan| !names.contains(lan)) {
        names.push(lan);
    }
    names
}

/// Whether the name constraints of the CA permit `name`: a DNS name that is a permitted name or a name below one (any
/// case), or an address in a permitted range of its own family.
fn permitted(name: &ServerName) -> bool {
    match name {
        ServerName::Dns(dns) => {
            let dns = dns.to_ascii_lowercase();
            PERMITTED_DNS
                .iter()
                .any(|base| dns == *base || dns.strip_suffix(base).is_some_and(|head| head.len() > 1 && head.ends_with('.')))
        }
        ServerName::Ip(ip) => PERMITTED_IPS.iter().any(|(base, prefix)| in_range(*ip, *base, *prefix)),
    }
}

/// The fingerprint of [`DevCa::fingerprint`] for the first certificate of a PEM text, or `None` when it has none.
#[must_use]
pub fn fingerprint_of_pem(pem: &str) -> Option<String> {
    CertificateDer::from_pem_slice(pem.as_bytes()).ok().map(|der| fingerprint_of_der(&der))
}

/// The SHA-256 of `der`, in upper-case hex pairs with colons.
fn fingerprint_of_der(der: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(der).iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(":")
}

/// Whether `cert` has exactly the name constraints of [`ca_params`]: critical, the permitted DNS names and address
/// ranges in their order, and no excluded subtree.
fn has_the_name_constraints(cert: &x509_parser::certificate::X509Certificate<'_>) -> bool {
    use x509_parser::extensions::GeneralName;
    let Ok(Some(constraints)) = cert.name_constraints() else { return false };
    if !constraints.critical || constraints.value.excluded_subtrees.is_some() {
        return false;
    }
    let Some(permitted) = constraints.value.permitted_subtrees.as_ref() else { return false };
    let ranges: Vec<Vec<u8>> = PERMITTED_IPS.iter().map(|(base, prefix)| range_bytes(*base, *prefix)).collect();
    let want: Vec<GeneralName<'_>> = PERMITTED_DNS
        .iter()
        .map(|name| GeneralName::DNSName(name))
        .chain(ranges.iter().map(|bytes| GeneralName::IPAddress(bytes)))
        .collect();
    permitted.len() == want.len() && permitted.iter().zip(&want).all(|(subtree, want)| subtree.base == *want)
}

/// The bytes of a range in a name constraint: the address, then the mask.
fn range_bytes(base: IpAddr, prefix: u8) -> Vec<u8> {
    match base {
        IpAddr::V4(v4) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
            [v4.octets(), mask.to_be_bytes()].concat()
        }
        IpAddr::V6(v6) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
            [v6.octets(), mask.to_be_bytes()].concat()
        }
    }
}

/// Whether `ip` is in `base/prefix` (the same family only).
fn in_range(ip: IpAddr, base: IpAddr, prefix: u8) -> bool {
    match (ip, base) {
        (IpAddr::V4(ip), IpAddr::V4(base)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
            u32::from(ip) & mask == u32::from(base) & mask
        }
        (IpAddr::V6(ip), IpAddr::V6(base)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
            u128::from(ip) & mask == u128::from(base) & mask
        }
        _ => false,
    }
}

/// Removes the temporary directories that an interrupted [`create`] left beside `dir` (`.<name>.<16 hex>.tmp`): each
/// holds the key of a CA that is not used. Only a directory (not a link) that this user owns with the mode 0700 is
/// removed, so no directory of another user or program is touched. A failure is a warning: the CA is good.
fn remove_stale_temporaries(dir: &Path) {
    let (Some(name), Some(parent)) = (dir.file_name(), dir.parent()) else { return };
    let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
    let prefix = format!(".{}.", name.to_string_lossy());
    let Ok(entries) = fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(random) = file_name.to_str().and_then(|text| text.strip_prefix(&prefix)).and_then(|rest| rest.strip_suffix(".tmp")) else {
            continue;
        };
        if random.len() != 16 || !random.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.is_dir() || !private_to_user(&meta) {
            continue;
        }
        // `remove_dir_all` does not follow a link that takes the place of the directory after the check.
        match fs::remove_dir_all(&path) {
            Ok(()) => tracing::info!("removed a temporary directory of an interrupted creation of the development CA: {}", path.display()),
            Err(error) => tracing::warn!(%error, "cannot remove the temporary directory {}", path.display()),
        }
    }
}

/// Unix: this user owns it and its mode is 0700. Elsewhere: never (nothing is removed).
fn private_to_user(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == nix::unistd::getuid().as_raw() && meta.mode() & 0o777 == 0o700
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn unreadable(dir: &Path, why: &str) -> CaError {
    CaError::Unreadable(dir.to_path_buf(), why.to_string())
}

fn make(error: impl fmt::Display) -> CaError {
    CaError::Make(error.to_string())
}

fn distinguished_name(common_name: &str) -> DistinguishedName {
    let mut name = DistinguishedName::new();
    name.push(DnType::OrganizationName, "ferrobase dev");
    name.push(DnType::CommonName, common_name);
    name
}

/// The common name of the development CA.
const CA_NAME: &str = "ferrobase development CA";

/// The certificate of `text`, when `text` is exactly one CERTIFICATE block with nothing else but white space around it
/// (no other block, no comment). A file that holds more is not the CA that this program made.
fn only_certificate(text: &str) -> Option<CertificateDer<'static>> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let body = text.trim();
    if !body.starts_with(BEGIN)
        || !body.ends_with(END)
        || body.matches("-----BEGIN ").count() != 1
        || body.matches("-----END ").count() != 1
    {
        return None;
    }
    CertificateDer::from_pem_slice(body.as_bytes()).ok()
}

/// `der` as one PEM block: lines of 64 characters, `\n` line ends.
fn pem_of_der(der: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut base64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let bits = chunk.iter().enumerate().fold(0u32, |bits, (index, byte)| bits | (u32::from(*byte) << (16 - 8 * index)));
        for index in 0..4 {
            if index <= chunk.len() {
                base64.push(char::from(ALPHABET[((bits >> (18 - 6 * index)) & 63) as usize]));
            } else {
                base64.push('=');
            }
        }
    }
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in base64.as_bytes().chunks(64) {
        pem.push_str(&String::from_utf8_lossy(line));
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem
}

/// Writes [`INSTALL_FILE`] in the private directory `dir`: the older file (or link) is removed first, and the new file
/// is created with `O_EXCL` and the mode 0600.
pub(super) fn write_install_file(dir: &Path, pem: &str) -> Result<PathBuf, CaError> {
    if !check_dir(dir)? {
        return Err(unreadable(dir, "the directory does not exist"));
    }
    let path = dir.join(INSTALL_FILE);
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    write_new(&path, pem.as_bytes(), 0o600)?;
    Ok(path)
}

/// `notBefore` is one day before `now` (a device clock that is a little behind); `notAfter - notBefore` is `days`.
fn validity(now: OffsetDateTime, days: i64) -> (OffsetDateTime, OffsetDateTime) {
    let not_before = now - Duration::days(1);
    (not_before, not_before + Duration::days(days))
}

fn day(at: OffsetDateTime) -> String {
    format!("{:04}-{:02}-{:02}", at.year(), u8::from(at.month()), at.day())
}

/// The certificate and the key of a new CA, as PEM text.
fn make_ca(now: OffsetDateTime) -> Result<(String, String), CaError> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(make)?;
    let cert = ca_params(now).self_signed(&key).map_err(make)?;
    Ok((cert.pem(), key.serialize_pem()))
}

/// The fields of the certificate of a CA made at `now`.
fn ca_params(now: OffsetDateTime) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = distinguished_name(CA_NAME);
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    // A platform that applies the EKU of a CA to its leaves (Apple, Windows, Firefox) then accepts only TLS servers
    // below it, never an S/MIME or a code-signing leaf (CA review, item 2).
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let dns = PERMITTED_DNS.iter().map(|name| GeneralSubtree::DnsName((*name).to_string()));
    let ips = PERMITTED_IPS.iter().map(|(addr, prefix)| GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(*addr, *prefix)));
    params.name_constraints = Some(NameConstraints { permitted_subtrees: dns.chain(ips).collect(), excluded_subtrees: Vec::new() });
    (params.not_before, params.not_after) = validity(now, CA_DAYS);
    params
}

/// Makes a CA in a new temporary directory beside `dir`, and moves that directory to `dir`. When another process
/// made the CA first, its CA stays and this one is deleted.
fn create(dir: &Path, now: OffsetDateTime) -> Result<(), CaError> {
    let name = dir.file_name().ok_or_else(|| unreadable(dir, "the path has no directory name"))?;
    let parent = dir.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    // The parents that do not exist are made private; the parents that exist passed `check_parents`.
    let mut parents = fs::DirBuilder::new();
    parents.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut parents, 0o700);
    parents.create(parent)?;
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let random: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let tmp = parent.join(format!(".{}.{random}.tmp", name.to_string_lossy()));
    private_dir(&tmp)?;
    let made = make_ca(now).and_then(|(cert_pem, key_pem)| {
        write_new(&tmp.join(KEY_FILE), key_pem.as_bytes(), 0o600)?;
        write_new(&tmp.join(CERT_FILE), cert_pem.as_bytes(), 0o644)?;
        Ok(fs::rename(&tmp, dir)?)
    });
    if made.is_err() {
        // The key of a CA that is not used must not stay on the disk; a failed delete leaves a private directory.
        let _ = fs::remove_dir_all(&tmp);
    }
    match made {
        // Only a lost race is no error, and `load` then reads the CA of the other process: the rename found `dir` with
        // files of the other CA, or the other process removed this temporary directory (`remove_stale_temporaries`)
        // after it made the CA. Each other I/O error is the error (CA review, item 6).
        Err(CaError::Io(error)) if lost_race(&error, dir) => Ok(()),
        other => other,
    }
}

/// A directory with no CA that still holds [`INSTALL_FILE`] (a `dev trust` that ended before it deleted the file): the
/// file is a copy that nothing reads, and it would make the rename of a new CA fail.
fn remove_leftover_install_file(dir: &Path) -> Result<(), CaError> {
    if !check_dir(dir)? {
        return Ok(());
    }
    match fs::remove_file(dir.join(INSTALL_FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Whether `error` of a creation comes from another process that made the CA at the same time.
fn lost_race(error: &io::Error, dir: &Path) -> bool {
    let kind = matches!(error.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound);
    kind && dir.join(KEY_FILE).exists() && dir.join(CERT_FILE).exists()
}

/// Checks each parent of `dir` that exists (CA review, item 5): it must belong to this user or to root, and no other
/// user may write to it, unless it has the sticky bit (as `/tmp`), which keeps other users from moving an entry of this
/// user. Else another user could put a directory of their own in the place of the CA. A link is followed: its parent is
/// checked too.
fn check_parents(dir: &Path) -> Result<(), CaError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let absolute = std::path::absolute(dir)?;
        let uid = nix::unistd::getuid().as_raw();
        for parent in absolute.ancestors().skip(1) {
            let meta = match fs::metadata(parent) {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let owner_ok = meta.uid() == uid || meta.uid() == 0;
            let sticky = meta.mode() & 0o1000 != 0;
            if !owner_ok || (meta.mode() & 0o022 != 0 && !sticky) {
                return Err(CaError::ParentNotPrivate(parent.to_path_buf()));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// A new directory with the mode 0700 (Unix). It fails when the path exists.
fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// Writes a new file with `mode` (Unix). It fails when the path exists, also when it is a symbolic link (`O_EXCL`).
fn write_new(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// `Ok(false)` when `dir` does not exist. The checks: no symbolic link, a directory, and (Unix) the user owns it and
/// no other user can open it.
fn check_dir(dir: &Path) -> Result<bool, CaError> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() {
        return Err(CaError::Link(dir.to_path_buf()));
    }
    if !meta.is_dir() {
        return Err(unreadable(dir, "it is not a directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::getuid().as_raw() {
            return Err(CaError::NotOwned(dir.to_path_buf()));
        }
        if meta.mode() & 0o077 != 0 {
            return Err(CaError::DirNotPrivate(dir.to_path_buf(), meta.mode() & 0o777));
        }
    }
    Ok(true)
}

/// Reads a file of the CA; `Ok(None)` when it does not exist. A symbolic link is refused. A `private` file (the key)
/// must (Unix) belong to the user and have no access for other users.
fn read_file(path: &Path, private: bool) -> Result<Option<String>, CaError> {
    let link_meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if link_meta.file_type().is_symlink() {
        return Err(CaError::Link(path.to_path_buf()));
    }
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(CaError::Unreadable(path.to_path_buf(), "it is not a file".to_string()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // The file that is open is the file that was checked (no link put in its place between the two calls).
        if (meta.dev(), meta.ino()) != (link_meta.dev(), link_meta.ino()) {
            return Err(CaError::Link(path.to_path_buf()));
        }
        if private && meta.uid() != nix::unistd::getuid().as_raw() {
            return Err(CaError::NotOwned(path.to_path_buf()));
        }
        if private && meta.mode() & 0o077 != 0 {
            return Err(CaError::KeyNotPrivate(path.to_path_buf(), meta.mode() & 0o777));
        }
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut text = String::new();
    file.take(FILE_LIMIT).read_to_string(&mut text).map_err(|_| CaError::Unreadable(path.to_path_buf(), "it is not text".to_string()))?;
    Ok(Some(text))
}

#[cfg(test)]
mod tests {

    use super::*;
    use std::collections::BTreeSet;
    use std::time::Duration;

    use rustls_pki_types::UnixTime;
    use x509_parser::certificate::X509Certificate;
    use x509_parser::extensions::GeneralName;

    /// The held clock of the tests: 2027-01-15 08:00:00 UTC.
    fn now() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap()
    }

    fn days(n: i64) -> time::Duration {
        time::Duration::days(n)
    }

    fn parse<'a>(der: &'a CertificateDer<'_>) -> X509Certificate<'a> {
        let (rest, cert) = x509_parser::parse_x509_certificate(der).unwrap();
        assert!(rest.is_empty());
        cert
    }

    fn ca_in(tmp: &tempfile::TempDir) -> (PathBuf, DevCa) {
        let dir = tmp.path().join("dev-ca");
        let ca = DevCa::load_or_create(&dir, now()).unwrap();
        (dir, ca)
    }

    /// Verifies `cert` for `name` at `at`, with the CA as the only trust anchor and no intermediate.
    fn verify(ca: &DevCa, cert: &ServerCertificate, name: &str, at: OffsetDateTime) -> Result<(), webpki::Error> {
        let anchor = webpki::anchor_from_trusted_cert(ca.cert_der())?;
        let leaf = webpki::EndEntityCert::try_from(&cert.chain[0])?;
        let time = UnixTime::since_unix_epoch(Duration::from_secs(u64::try_from(at.unix_timestamp()).unwrap()));
        leaf.verify_for_usage(webpki::ALL_VERIFICATION_ALGS, &[anchor], &[], time, webpki::KeyUsage::server_auth(), None, None)?;
        let name = rustls_pki_types::ServerName::try_from(name.to_string()).unwrap();
        leaf.verify_is_valid_for_subject_name(&name)
    }

    fn listing(dir: &Path) -> BTreeSet<String> {
        std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn the_ca_is_made_one_time_and_read_again() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, first) = ca_in(&tmp);
        let second = DevCa::load_or_create(&dir, now() + days(1)).unwrap();
        assert_eq!(first.cert_der(), second.cert_der());
        assert_eq!(first.cert_pem(), second.cert_pem());
        assert!(first.cert_pem().starts_with("-----BEGIN CERTIFICATE-----"));
        assert_eq!(listing(&dir), BTreeSet::from(["ca.key".to_string(), "ca.pem".to_string()]));
        assert_eq!(listing(tmp.path()), BTreeSet::from(["dev-ca".to_string()]), "no temporary file stays");
    }

    #[test]
    fn the_ca_is_a_ca_with_path_length_0_for_730_days() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        let cert = parse(ca.cert_der());
        let basic = cert.basic_constraints().unwrap().expect("basicConstraints");
        assert!(basic.critical);
        assert!(basic.value.ca);
        assert_eq!(basic.value.path_len_constraint, Some(0));
        let usage = cert.key_usage().unwrap().expect("keyUsage");
        assert!(usage.critical);
        assert!(usage.value.key_cert_sign());
        assert_eq!(usage.value.flags, 1 << 5, "keyCertSign only");
        // CA review, item 2: serverAuth only (the test of the chains has the other usages).
        assert!(cert.extended_key_usage().unwrap().is_some_and(|eku| eku.value.server_auth && !eku.critical));
        let validity = cert.validity();
        assert_eq!(validity.not_before.to_datetime(), now() - days(1));
        assert_eq!(validity.not_after.to_datetime() - validity.not_before.to_datetime(), days(CA_DAYS));
        assert_eq!(cert.public_key().algorithm.algorithm, x509_parser::oid_registry::OID_KEY_TYPE_EC_PUBLIC_KEY);
    }

    #[test]
    fn the_ca_has_the_name_constraints() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        let cert = parse(ca.cert_der());
        let constraints = cert.name_constraints().unwrap().expect("nameConstraints");
        assert!(constraints.critical);
        assert!(constraints.value.excluded_subtrees.is_none());
        let mut dns = Vec::new();
        let mut ips = Vec::new();
        for subtree in constraints.value.permitted_subtrees.as_ref().unwrap() {
            match &subtree.base {
                GeneralName::DNSName(name) => dns.push((*name).to_string()),
                GeneralName::IPAddress(bytes) => ips.push(bytes.to_vec()),
                other => panic!("a permitted subtree that is not a DNS name or an IP range: {other:?}"),
            }
        }
        assert_eq!(dns, ["localhost", "local"]);
        let want: Vec<Vec<u8>> = vec![
            vec![127, 0, 0, 0, 255, 0, 0, 0],
            vec![10, 0, 0, 0, 255, 0, 0, 0],
            vec![172, 16, 0, 0, 255, 240, 0, 0],
            vec![192, 168, 0, 0, 255, 255, 0, 0],
            vec![169, 254, 0, 0, 255, 255, 0, 0],
            [Ipv6Addr::LOCALHOST.octets(), [0xff; 16]].concat(),
            [[0xfc, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], [0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]].concat(),
            [[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], [0xff, 0xc0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]].concat(),
        ];
        assert_eq!(ips, want);
    }

    #[test]
    fn a_certificate_for_a_public_name_does_not_verify() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        let at = now() + days(1);
        let good = [
            ("localhost", ServerName::Dns("localhost".into())),
            ("dev.local", ServerName::Dns("dev.local".into())),
            ("192.168.1.20", ServerName::Ip("192.168.1.20".parse().unwrap())),
            ("10.0.2.2", ServerName::Ip("10.0.2.2".parse().unwrap())),
        ];
        for (text, name) in good {
            let cert = ca.server_certificate(&[name], now()).unwrap();
            assert_eq!(verify(&ca, &cert, text, at), Ok(()), "{text} must verify");
        }
        let public = [
            ("example.com", ServerName::Dns("example.com".into())),
            ("8.8.8.8", ServerName::Ip("8.8.8.8".parse().unwrap())),
            ("2001:4860:4860::8888", ServerName::Ip("2001:4860:4860::8888".parse().unwrap())),
        ];
        // The test signs these with the CA key and no check of the names (`server_certificate` refuses them).
        for (text, name) in public {
            let cert = ca.sign(&[name], now()).unwrap();
            assert_eq!(verify(&ca, &cert, text, at), Err(webpki::Error::NameConstraintViolation), "{text} must not verify");
        }
        // A public name beside a permitted one: the whole certificate is refused, also for the permitted name.
        let mixed = ca.sign(&[ServerName::Dns("localhost".into()), ServerName::Dns("example.com".into())], now()).unwrap();
        assert_eq!(verify(&ca, &mixed, "localhost", at), Err(webpki::Error::NameConstraintViolation));
    }

    /// Ruling into Task 32: `server_certificate` refuses a name that the name constraints do not permit, so that
    /// `dev --tls` stops at start with a clear message, not with a TLS error on the client. Each name that it accepts
    /// verifies.
    #[test]
    fn server_certificate_refuses_a_name_outside_the_constraints() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        let dns = |text: &str| ServerName::Dns(text.to_string());
        let ip = |text: &str| ServerName::Ip(text.parse().unwrap());
        let refused = [
            ("example.com", dns("example.com")),
            ("localhost.evil.com", dns("localhost.evil.com")),
            ("notlocal", dns("notlocal")),
            ("evil-localhost", dns("evil-localhost")),
            ("8.8.8.8", ip("8.8.8.8")),
            ("11.0.0.1", ip("11.0.0.1")),
            ("172.32.0.1", ip("172.32.0.1")),
            ("192.169.0.1", ip("192.169.0.1")),
            ("2001:4860:4860::8888", ip("2001:4860:4860::8888")),
            ("::ffff:192.168.1.20", ip("::ffff:192.168.1.20")),
            ("0.0.0.0", ip("0.0.0.0")),
        ];
        for (text, name) in refused {
            match ca.server_certificate(&[dns("localhost"), name], now()) {
                Err(error @ CaError::NotPermitted(_)) => assert!(error.to_string().contains(text), "{error}"),
                other => panic!("{text} must be refused, got {:?}", other.map(|_| "a certificate")),
            }
        }
        let accepted = [
            ("localhost", dns("localhost")),
            ("LocalHost", dns("LocalHost")),
            ("dev.local", dns("dev.local")),
            ("a.localhost", dns("a.localhost")),
            ("127.8.9.10", ip("127.8.9.10")),
            ("10.1.2.3", ip("10.1.2.3")),
            ("172.31.255.255", ip("172.31.255.255")),
            ("192.168.1.20", ip("192.168.1.20")),
            ("169.254.1.1", ip("169.254.1.1")),
            ("::1", ip("::1")),
            ("fd00::7", ip("fd00::7")),
            ("fe80::7", ip("fe80::7")),
        ];
        for (text, name) in accepted {
            let cert = ca.server_certificate(&[name], now()).unwrap_or_else(|error| panic!("{text}: {error}"));
            assert_eq!(verify(&ca, &cert, &text.to_ascii_lowercase(), now()), Ok(()), "{text}");
        }
    }

    /// A leaf with `eku` and `san`, signed by `issuer` (a CA certificate and its key).
    fn leaf(issuer: &Issuer<'_, KeyPair>, eku: ExtendedKeyUsagePurpose, san: SanType) -> CertificateDer<'static> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::default();
        params.distinguished_name = distinguished_name("a leaf");
        params.subject_alt_names = vec![san];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![eku];
        (params.not_before, params.not_after) = validity(now(), SERVER_DAYS);
        params.signed_by(&key, issuer).unwrap().der().clone()
    }

    /// CA review, item 2: the CA has the extended key usage `serverAuth` only, so a client that applies the EKU of a CA
    /// to its leaves (Apple, Windows, Firefox) refuses an S/MIME or a code-signing leaf that the CA key signs. webpki
    /// reads no EKU of a trust anchor, so the test puts the CA (the same fields, the same key) below a root of the test,
    /// as an intermediate, where webpki applies its EKU.
    #[test]
    fn the_ca_has_server_auth_only_so_a_leaf_of_another_usage_does_not_chain() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, ca) = ca_in(&tmp);
        let root_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut root = CertificateParams::default();
        root.distinguished_name = distinguished_name("a root of the test");
        root.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        root.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        (root.not_before, root.not_after) = validity(now(), CA_DAYS);
        let root_der = root.self_signed(&root_key).unwrap().der().clone();
        let ca_key = || KeyPair::from_pem(&std::fs::read_to_string(dir.join("ca.key")).unwrap()).unwrap();
        let root_issuer = Issuer::from_ca_cert_der(&root_der, root_key).unwrap();
        let middle = ca_params(now()).signed_by(&ca_key(), &root_issuer).unwrap().der().clone();
        let issuer = Issuer::from_ca_cert_der(&middle, ca_key()).unwrap();
        let anchor = webpki::anchor_from_trusted_cert(&root_der).unwrap();
        let time = UnixTime::since_unix_epoch(Duration::from_secs(u64::try_from(now().unix_timestamp()).unwrap()));
        let chains = |leaf: &CertificateDer<'_>, usage: webpki::KeyUsage| {
            let leaf = webpki::EndEntityCert::try_from(leaf).unwrap();
            let (anchors, middles) = (std::slice::from_ref(&anchor), std::slice::from_ref(&middle));
            leaf.verify_for_usage(webpki::ALL_VERIFICATION_ALGS, anchors, middles, time, usage, None, None).map(|_| ())
        };
        let server = leaf(&issuer, ExtendedKeyUsagePurpose::ServerAuth, SanType::DnsName("localhost".try_into().unwrap()));
        assert_eq!(chains(&server, webpki::KeyUsage::server_auth()), Ok(()), "a server leaf chains");
        // id-kp-emailProtection and id-kp-codeSigning.
        const EMAIL: &[u8] = &[0x2b, 6, 1, 5, 5, 7, 3, 4];
        const CODE: &[u8] = &[0x2b, 6, 1, 5, 5, 7, 3, 3];
        let email = leaf(&issuer, ExtendedKeyUsagePurpose::EmailProtection, SanType::Rfc822Name("ceo@example.com".try_into().unwrap()));
        let code = leaf(&issuer, ExtendedKeyUsagePurpose::CodeSigning, SanType::DnsName("localhost".try_into().unwrap()));
        let refused = |result: Result<(), webpki::Error>| matches!(result, Err(webpki::Error::RequiredEkuNotFoundContext(_)));
        // "Required if present": a certificate with no EKU passes (the form of the CA before the review), as on the
        // platforms that apply the EKU of a CA.
        let email = chains(&email, webpki::KeyUsage::required_if_present(EMAIL));
        assert!(refused(email.clone()), "an S/MIME leaf must not chain: {email:?}");
        let code = chains(&code, webpki::KeyUsage::required_if_present(CODE));
        assert!(refused(code.clone()), "a code-signing leaf must not chain: {code:?}");
        let cert = parse(ca.cert_der());
        let eku = cert.extended_key_usage().unwrap().expect("the CA has an extended key usage").value;
        assert!(eku.server_auth);
        assert!(!eku.any && !eku.client_auth && !eku.code_signing && !eku.email_protection && eku.other.is_empty());
    }

    /// CA review, item 2: a CA of the older form (no extended key usage) is replaced at the next start; nothing is
    /// live, so there is no upgrade path.
    #[test]
    fn a_ca_with_no_extended_key_usage_is_made_again() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join("ca.key")).unwrap()).unwrap();
        let mut old = ca_params(now());
        old.extended_key_usages.clear();
        std::fs::remove_file(dir.join("ca.pem")).unwrap();
        std::fs::write(dir.join("ca.pem"), old.self_signed(&key).unwrap().pem()).unwrap();
        let old_pem = std::fs::read_to_string(dir.join("ca.pem")).unwrap();
        let ca = DevCa::load_or_create(&dir, now()).unwrap();
        assert_ne!(ca.cert_pem(), old_pem, "the CA of the older form must be replaced");
        assert!(parse(ca.cert_der()).extended_key_usage().unwrap().is_some_and(|eku| eku.value.server_auth));
        assert_eq!(listing(&dir), BTreeSet::from(["ca.key".to_string(), "ca.pem".to_string()]));
    }

    /// CA review, item 4: a server certificate ends no later than the CA.
    #[test]
    fn a_server_certificate_ends_no_later_than_the_ca() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        let late = now() + days(700);
        let server = ca.server_certificate(&server_names(None), late).unwrap();
        let ca_end = parse(ca.cert_der()).validity().not_after.to_datetime();
        assert_eq!(parse(&server.chain[0]).validity().not_after.to_datetime(), ca_end);
        let early = ca.server_certificate(&server_names(None), now()).unwrap();
        assert_eq!(parse(&early.chain[0]).validity().not_after.to_datetime(), now() - days(1) + days(SERVER_DAYS));
    }

    /// CA review, item 5: each parent of the CA directory must belong to the user or root, and other users must not
    /// write to it (a sticky directory such as `/tmp` is good). Parents that the load makes have the mode 0700.
    #[cfg(unix)]
    #[test]
    fn a_parent_that_another_user_can_change_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = ferrobase_testlog::private_tempdir();
        for mode in [0o777, 0o775, 0o757] {
            let open = tmp.path().join(format!("open-{mode:o}"));
            std::fs::create_dir(&open).unwrap();
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(mode)).unwrap();
            let dir = open.join("deeper").join("dev-ca");
            match DevCa::load_or_create(&dir, now()) {
                Err(CaError::ParentNotPrivate(path)) => assert_eq!(path, open),
                other => panic!("mode {mode:o}: want ParentNotPrivate, got {:?}", other.map(|_| "a CA")),
            }
            assert!(!open.join("deeper").exists(), "nothing is made below a parent that is refused");
            assert!(matches!(DevCa::load(&dir, now()), Err(CaError::ParentNotPrivate(_))));
        }
        let sticky = tmp.path().join("sticky");
        std::fs::create_dir(&sticky).unwrap();
        std::fs::set_permissions(&sticky, std::fs::Permissions::from_mode(0o1777)).unwrap();
        DevCa::load_or_create(&sticky.join("a").join("b").join("dev-ca"), now()).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&sticky.join("a")), 0o700);
        assert_eq!(mode(&sticky.join("a").join("b")), 0o700);
    }

    /// CA review, item 6: an I/O error of the creation is the error, also when the CA directory exists (here, empty,
    /// in a parent that the user cannot write to).
    #[cfg(unix)]
    #[test]
    fn an_io_error_of_the_creation_is_not_hidden() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = ferrobase_testlog::private_tempdir();
        let parent = tmp.path().join("parent");
        std::fs::create_dir(&parent).unwrap();
        let dir = parent.join("dev-ca");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = DevCa::load_or_create(&dir, now());
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        match result {
            Err(CaError::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::PermissionDenied),
            other => panic!("want the I/O error, got {:?}", other.map(|_| "a CA")),
        }
    }

    /// Ruling into Task 32: a start removes the temporary directories that an interrupted creation of the CA left
    /// beside it (`.<name>.<16 hex>.tmp`), but only a directory of this user with the mode 0700 that is not a link.
    #[cfg(unix)]
    #[test]
    fn the_stale_temporary_directories_of_this_user_are_removed() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = ferrobase_testlog::private_tempdir();
        let dir = tmp.path().join("dev-ca");
        let made = |name: &str, mode: u32| {
            let path = tmp.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("ca.key"), "a key").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        // Stale: the form of `create`, of this user, 0700.
        made(".dev-ca.0123456789abcdef.tmp", 0o700);
        made(".dev-ca.fedcba9876543210.tmp", 0o700);
        // Kept: another mode, another name, another form.
        made(".dev-ca.1111111111111111.tmp", 0o755);
        made(".other.2222222222222222.tmp", 0o700);
        made(".dev-ca.33.tmp", 0o700);
        made(".dev-ca.ABCDEF0123456789.tmp", 0o700);
        made("dev-ca.4444444444444444.tmp", 0o700);
        std::fs::write(tmp.path().join(".dev-ca.5555555555555555.tmp"), "a file").unwrap();
        // A link of the right name to a private directory: the link and its target stay.
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(target.join("keep"), "x").unwrap();
        std::os::unix::fs::symlink(&target, tmp.path().join(".dev-ca.6666666666666666.tmp")).unwrap();

        DevCa::load_or_create(&dir, now()).unwrap();
        let want: BTreeSet<String> = [
            "dev-ca",
            ".dev-ca.1111111111111111.tmp",
            ".other.2222222222222222.tmp",
            ".dev-ca.33.tmp",
            ".dev-ca.ABCDEF0123456789.tmp",
            "dev-ca.4444444444444444.tmp",
            ".dev-ca.5555555555555555.tmp",
            "target",
            ".dev-ca.6666666666666666.tmp",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(listing(tmp.path()), want);
        assert_eq!(listing(&target), BTreeSet::from(["keep".to_string()]));
        // A second start with a CA that exists removes a stale directory too.
        made(".dev-ca.0123456789abcdef.tmp", 0o700);
        DevCa::load_or_create(&dir, now()).unwrap();
        assert_eq!(listing(tmp.path()), want);
    }

    #[cfg(unix)]
    #[test]
    fn the_key_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.join("ca.key")), 0o600);
        assert_eq!(mode(&dir), 0o700);
        std::fs::set_permissions(dir.join("ca.key"), std::fs::Permissions::from_mode(0o644)).unwrap();
        match DevCa::load(&dir, now()) {
            Err(CaError::KeyNotPrivate(path, 0o644)) => assert_eq!(path, dir.join("ca.key")),
            other => panic!("want KeyNotPrivate, got {:?}", other.map(|ca| ca.is_some())),
        }
        assert!(matches!(DevCa::load_or_create(&dir, now()), Err(CaError::KeyNotPrivate(..))));
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_that_other_users_can_open_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = DevCa::load(&dir, now()).expect_err("an error");
        assert!(matches!(error, CaError::DirNotPrivate(_, 0o755)), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(matches!(DevCa::load(&link, now()), Err(CaError::Link(_))));
        assert!(matches!(DevCa::load_or_create(&link, now()), Err(CaError::Link(_))));
        assert!(DevCa::remove(&link).is_err());
        assert_eq!(listing(&dir), BTreeSet::from(["ca.key".to_string(), "ca.pem".to_string()]));

        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::rename(dir.join("ca.key"), other.join("ca.key")).unwrap();
        std::os::unix::fs::symlink(other.join("ca.key"), dir.join("ca.key")).unwrap();
        assert!(matches!(DevCa::load(&dir, now()), Err(CaError::Link(_))));
    }

    #[test]
    fn a_ca_that_ended_is_an_error_that_names_the_command() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        let error = DevCa::load(&dir, now() + days(731)).expect_err("an error");
        assert!(matches!(error, CaError::Ended(..)), "{error}");
        let text = error.to_string();
        assert!(text.contains("ferrobase dev trust --remove"), "{text}");
        assert!(text.contains("2029-01-13"), "{text}");
        assert!(matches!(DevCa::load_or_create(&dir, now() + days(731)), Err(CaError::Ended(..))));
    }

    #[test]
    fn days_left_is_for_the_warning() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        assert_eq!(ca.days_left(now()), CA_DAYS - 1);
        assert!(ca.days_left(now() + days(700)) < CA_WARN_DAYS);
        assert_eq!(ca.days_left(now() + days(700)), 29);
        assert!(ca.days_left(now() + days(699)) >= CA_WARN_DAYS);
    }

    #[test]
    fn a_server_certificate_is_for_90_days_with_server_auth_and_its_names() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        let names = server_names(Some("192.168.1.20".parse().unwrap()));
        let server = ca.server_certificate(&names, now()).unwrap();
        assert_eq!(server.chain.len(), 2);
        assert_eq!(&server.chain[1], ca.cert_der());
        let cert = parse(&server.chain[0]);
        let validity = cert.validity();
        assert_eq!(validity.not_before.to_datetime(), now() - days(1));
        assert_eq!(validity.not_after.to_datetime() - validity.not_before.to_datetime(), days(SERVER_DAYS));
        let basic = cert.basic_constraints().unwrap().expect("basicConstraints");
        assert!(!basic.value.ca);
        let eku = cert.extended_key_usage().unwrap().expect("extendedKeyUsage").value;
        assert!(eku.server_auth);
        assert!(!eku.any && !eku.client_auth && !eku.code_signing && !eku.email_protection);
        assert!(!eku.time_stamping && !eku.ocsp_signing && eku.other.is_empty());
        let usage = cert.key_usage().unwrap().expect("keyUsage").value;
        assert!(usage.digital_signature());
        assert!(!usage.key_cert_sign());
        let mut sans = Vec::new();
        for name in &cert.subject_alternative_name().unwrap().expect("subjectAltName").value.general_names {
            match name {
                GeneralName::DNSName(dns) => sans.push(ServerName::Dns((*dns).to_string())),
                GeneralName::IPAddress(bytes) if bytes.len() == 4 => {
                    sans.push(ServerName::Ip(IpAddr::from(<[u8; 4]>::try_from(&bytes[..]).unwrap())));
                }
                GeneralName::IPAddress(bytes) => {
                    sans.push(ServerName::Ip(IpAddr::from(<[u8; 16]>::try_from(&bytes[..]).unwrap())));
                }
                other => panic!("an odd name: {other:?}"),
            }
        }
        assert_eq!(sans, names);
        let key = match &server.key {
            PrivateKeyDer::Pkcs8(key) => rcgen::KeyPair::try_from(key.secret_pkcs8_der()).unwrap(),
            _ => panic!("the key is not PKCS #8"),
        };
        assert_eq!(rcgen::PublicKeyData::subject_public_key_info(&key), cert.public_key().raw);
        for name in ["localhost", "127.0.0.1", "::1", "10.0.2.2", "192.168.1.20"] {
            assert_eq!(verify(&ca, &server, name, now()), Ok(()), "{name}");
        }
        let after = now() - days(1) + days(SERVER_DAYS) + time::Duration::seconds(1);
        assert_eq!(
            verify(&ca, &server, "localhost", after),
            Err(webpki::Error::CertExpired {
                time: UnixTime::since_unix_epoch(Duration::from_secs(u64::try_from(after.unix_timestamp()).unwrap())),
                not_after: UnixTime::since_unix_epoch(Duration::from_secs(
                    u64::try_from((after - time::Duration::seconds(1)).unix_timestamp()).unwrap()
                )),
            })
        );
    }

    #[test]
    fn two_server_certificates_have_two_keys() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        let names = server_names(None);
        let one = ca.server_certificate(&names, now()).unwrap();
        let two = ca.server_certificate(&names, now()).unwrap();
        assert_ne!(one.key.secret_der(), two.key.secret_der());
        assert_ne!(one.chain[0], two.chain[0]);
        assert_ne!(parse(&one.chain[0]).raw_serial(), parse(&two.chain[0]).raw_serial());
    }

    #[test]
    fn server_certificate_writes_no_file() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, ca) = ca_in(&tmp);
        let before = (listing(tmp.path()), listing(&dir), std::fs::read(dir.join("ca.key")).unwrap());
        ca.server_certificate(&server_names(None), now()).unwrap();
        let after = (listing(tmp.path()), listing(&dir), std::fs::read(dir.join("ca.key")).unwrap());
        assert_eq!(before, after);
    }

    #[test]
    fn the_names_of_the_server_certificate() {
        let base = vec![
            ServerName::Dns("localhost".into()),
            ServerName::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            ServerName::Ip(IpAddr::V6(Ipv6Addr::LOCALHOST)),
            ServerName::Ip(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2))),
        ];
        assert_eq!(server_names(None), base);
        let lan: IpAddr = "192.168.1.20".parse().unwrap();
        assert_eq!(server_names(Some(lan)), [base.clone(), vec![ServerName::Ip(lan)]].concat());
        assert_eq!(server_names(Some(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2)))), base, "no name two times");
    }

    #[test]
    fn ca_dir_takes_the_env_value_first() {
        let env = |name: &str| (name == "FERROBASE_DEV_CA_DIR").then(|| "/tmp/my-ca".to_string());
        assert_eq!(ca_dir(env, Path::new("/home/u"), true).unwrap(), PathBuf::from("/tmp/my-ca"));
        assert_eq!(ca_dir(env, Path::new("/home/u"), false).unwrap(), PathBuf::from("/tmp/my-ca"));
        let empty = |name: &str| (name == "FERROBASE_DEV_CA_DIR").then(String::new);
        assert_eq!(ca_dir(empty, Path::new("/home/u"), false).unwrap(), PathBuf::from("/home/u/.config/ferrobase/dev-ca"));
    }

    /// Trust review, item 4: a relative `FERROBASE_DEV_CA_DIR` (also one that starts with `-`) is refused.
    #[test]
    fn a_relative_ca_dir_from_the_env_is_refused() {
        for value in ["dev-ca", "./dev-ca", "-p", "../x"] {
            let env = |name: &str| (name == "FERROBASE_DEV_CA_DIR").then(|| value.to_string());
            let error = ca_dir(env, Path::new("/home/u"), false).unwrap_err();
            assert!(matches!(error, CaError::RelativeDir(_)), "{value}: {error:?}");
            assert!(error.to_string().contains("absolute"), "{error}");
        }
    }

    /// Review 36, item 1: a directory that is not absolute is refused whatever gives it: also a home directory that is
    /// relative or starts with `-`.
    #[test]
    fn a_relative_home_gives_no_ca_dir() {
        let none = |_: &str| None;
        for home in ["-p", "rel", ""] {
            for macos in [true, false] {
                let error = ca_dir(none, Path::new(home), macos).unwrap_err();
                assert!(matches!(error, CaError::RelativeDir(_)), "{home:?} {macos}: {error:?}");
            }
        }
    }

    /// Review 36, item 2: a directory that holds only a leftover install file has no CA: the file is deleted and the CA is
    /// made.
    #[cfg(unix)]
    #[test]
    fn a_directory_with_only_a_leftover_install_file_gets_a_new_ca() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, ca) = ca_in(&tmp);
        ca.write_install_file(&dir).unwrap();
        std::fs::remove_file(dir.join(KEY_FILE)).unwrap();
        std::fs::remove_file(dir.join(CERT_FILE)).unwrap();
        DevCa::load_or_create(&dir, now()).unwrap();
        assert!(dir.join(KEY_FILE).exists() && dir.join(CERT_FILE).exists());
        assert!(!dir.join(INSTALL_FILE).exists());
    }

    /// Trust review, item 1: the install file holds the PEM that was checked, with the mode 0600, and replaces an older
    /// file or a link at its place; `remove` deletes it with the CA.
    #[cfg(unix)]
    #[test]
    fn the_install_file_is_private_and_holds_the_checked_pem() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, ca) = ca_in(&tmp);
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::write(&elsewhere, "unchanged").unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join(INSTALL_FILE)).unwrap();
        let path = ca.write_install_file(&dir).unwrap();
        assert_eq!(path, dir.join(INSTALL_FILE));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), ca.cert_pem());
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "unchanged", "the link was followed");
        ca.write_install_file(&dir).unwrap();
        DevCa::remove(&dir).unwrap();
        assert!(!dir.exists());
    }

    /// Trust review, items 1 and 3: the removal reads `ca.pem` only when it is one certificate with our name, also when
    /// the CA ended; a directory that other users can open is refused.
    #[cfg(unix)]
    #[test]
    fn the_removal_reads_only_a_certificate_of_our_ca_in_a_private_directory() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, ca) = ca_in(&tmp);
        assert_eq!(DevCa::removable_pem(&dir).unwrap().as_deref(), Some(ca.cert_pem()));
        // An ended CA is still ours.
        assert!(DevCa::load(&dir, now() + days(800)).is_err());
        assert_eq!(DevCa::removable_pem(&dir).unwrap().as_deref(), Some(ca.cert_pem()));
        let foreign = {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
            let mut params = ca_params(now());
            params.distinguished_name = distinguished_name("another CA");
            params.self_signed(&key).unwrap().pem()
        };
        for text in ["not our CA".to_string(), foreign, format!("{}{}", ca.cert_pem(), ca.cert_pem())] {
            std::fs::write(dir.join("ca.pem"), &text).unwrap();
            assert!(matches!(DevCa::removable_pem(&dir), Err(CaError::Unreadable(..))), "{text:?}");
        }
        std::fs::write(dir.join("ca.pem"), ca.cert_pem()).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(DevCa::removable_pem(&dir), Err(CaError::DirNotPrivate(..))));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_file(dir.join("ca.pem")).unwrap();
        assert_eq!(DevCa::removable_pem(&dir).unwrap(), None);
        assert_eq!(DevCa::removable_pem(&tmp.path().join("none")).unwrap(), None);
    }

    #[test]
    fn ca_dir_on_macos_is_in_application_support() {
        let env = |name: &str| (name == "XDG_CONFIG_HOME").then(|| "/x".to_string());
        assert_eq!(
            ca_dir(env, Path::new("/Users/u"), true).unwrap(),
            PathBuf::from("/Users/u/Library/Application Support/ferrobase/dev-ca")
        );
    }

    #[test]
    fn ca_dir_on_linux_is_in_the_config_directory() {
        let xdg = |name: &str| (name == "XDG_CONFIG_HOME").then(|| "/x/config".to_string());
        assert_eq!(ca_dir(xdg, Path::new("/home/u"), false).unwrap(), PathBuf::from("/x/config/ferrobase/dev-ca"));
        let none = |_: &str| None;
        assert_eq!(ca_dir(none, Path::new("/home/u"), false).unwrap(), PathBuf::from("/home/u/.config/ferrobase/dev-ca"));
        // The XDG specification: a relative path is not valid and is ignored.
        let relative = |name: &str| (name == "XDG_CONFIG_HOME").then(|| "config".to_string());
        assert_eq!(ca_dir(relative, Path::new("/home/u"), false).unwrap(), PathBuf::from("/home/u/.config/ferrobase/dev-ca"));
    }

    /// Trust review, item 1: `ca.pem` is exactly one CERTIFICATE block. Another block (another root, a key) or any text
    /// around it is refused, because `dev trust` and the CA download would otherwise hand it out with our CA.
    #[test]
    fn a_ca_file_with_more_than_the_one_certificate_is_refused() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, ca) = ca_in(&tmp);
        let one = ca.cert_pem().to_string();
        let other = {
            let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
            (ca_params(now()).self_signed(&key).unwrap().pem(), key.serialize_pem())
        };
        let texts = [
            format!("{one}{}", other.0),
            format!("{one}{}", other.1),
            format!("{}{one}", other.1),
            format!("{one}trailing text\n"),
            format!("a comment\n{one}"),
            format!("{one}-----BEGIN CERTIFICATE-----\n"),
        ];
        for text in texts {
            std::fs::write(dir.join("ca.pem"), &text).unwrap();
            let error = DevCa::load(&dir, now()).map(|_| ()).unwrap_err();
            assert!(matches!(error, CaError::Unreadable(..)), "{text:?} gave {error:?}");
        }
    }

    /// Trust review, item 1: the text that the CA gives out is the certificate encoded again, not the text of the file.
    #[test]
    fn the_pem_of_the_ca_is_the_certificate_encoded_again() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, ca) = ca_in(&tmp);
        let canonical = ca.cert_pem().to_string();
        let padded = format!("\r\n\r\n{}\r\n\r\n", canonical.trim_end().replace('\n', "\r\n"));
        std::fs::write(dir.join("ca.pem"), padded).unwrap();
        let loaded = DevCa::load(&dir, now()).unwrap().unwrap();
        assert_eq!(loaded.cert_pem(), canonical);
        assert_eq!(CertificateDer::from_pem_slice(loaded.cert_pem().as_bytes()).unwrap(), *loaded.cert_der());
    }

    #[test]
    fn a_damaged_ca_file_is_unreadable_not_a_new_ca() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        std::fs::write(dir.join("ca.pem"), "garbage").unwrap();
        assert!(matches!(DevCa::load(&dir, now()), Err(CaError::Unreadable(..))));
        assert!(matches!(DevCa::load_or_create(&dir, now()), Err(CaError::Unreadable(..))));
        assert_eq!(std::fs::read_to_string(dir.join("ca.pem")).unwrap(), "garbage");
    }

    #[test]
    fn a_ca_with_one_file_or_another_key_is_unreadable() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        let other_tmp = ferrobase_testlog::private_tempdir();
        let (other, _) = ca_in(&other_tmp);
        std::fs::copy(other.join("ca.pem"), dir.join("ca.pem")).unwrap();
        assert!(matches!(DevCa::load(&dir, now()), Err(CaError::Unreadable(..))), "a certificate of another key");
        std::fs::remove_file(dir.join("ca.pem")).unwrap();
        assert!(matches!(DevCa::load(&dir, now()), Err(CaError::Unreadable(..))), "a key with no certificate");
        assert!(matches!(DevCa::load_or_create(&dir, now()), Err(CaError::Unreadable(..))));
        assert_eq!(listing(&dir), BTreeSet::from(["ca.key".to_string()]));
    }

    #[test]
    fn the_key_is_not_in_the_debug_text() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, ca) = ca_in(&tmp);
        let key = std::fs::read_to_string(dir.join("ca.key")).unwrap();
        let body: String = key.lines().filter(|line| !line.starts_with("-----")).collect();
        assert!(!body.is_empty());
        let server = ca.server_certificate(&server_names(None), now()).unwrap();
        for text in [format!("{ca:?}"), format!("{server:?}")] {
            assert!(!text.contains(&body[..24]), "{text}");
            assert!(!text.contains("PRIVATE"), "{text}");
        }
    }

    #[test]
    fn remove_deletes_the_files() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        DevCa::remove(&dir).unwrap();
        assert!(!dir.exists());
        assert!(listing(tmp.path()).is_empty());
        DevCa::remove(&dir).unwrap();
        assert!(DevCa::load(&dir, now()).unwrap().is_none());
    }

    /// Puts a CA certificate of the fields `params` (signed with the key of the CA of `dir`) in the place of `ca.pem`.
    fn replace_cert(dir: &Path, params: &CertificateParams) -> String {
        let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join("ca.key")).unwrap()).unwrap();
        let pem = params.self_signed(&key).unwrap().pem();
        std::fs::remove_file(dir.join("ca.pem")).unwrap();
        std::fs::write(dir.join("ca.pem"), &pem).unwrap();
        pem
    }

    /// TLS review, item 3: a CA that is not of the form of `ca_params` (other name constraints or none, another path
    /// length, a lifetime over 730 days) is made again with a warning, as a CA of an older form.
    #[test]
    fn a_ca_of_another_form_is_made_again() {
        type Change = fn(&mut CertificateParams);
        let forms: [(&str, Change); 5] = [
            ("no name constraints", |params| params.name_constraints = None),
            ("a permitted public name", |params| {
                if let Some(constraints) = params.name_constraints.as_mut() {
                    constraints.permitted_subtrees.push(GeneralSubtree::DnsName("example.com".to_string()));
                }
            }),
            ("an excluded subtree only", |params| {
                params.name_constraints = Some(NameConstraints {
                    permitted_subtrees: Vec::new(),
                    excluded_subtrees: vec![GeneralSubtree::DnsName("example.com".to_string())],
                });
            }),
            ("no path length", |params| params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained)),
            ("ten years", |params| params.not_after = params.not_before + days(3650)),
        ];
        for (form, change) in forms {
            let tmp = ferrobase_testlog::private_tempdir();
            let (dir, _) = ca_in(&tmp);
            let mut params = ca_params(now());
            change(&mut params);
            let other = replace_cert(&dir, &params);
            assert!(matches!(DevCa::load(&dir, now()), Err(CaError::Outdated(_))), "{form}: the CA is not refused as another form");
            let ca = DevCa::load_or_create(&dir, now()).unwrap();
            assert_ne!(ca.cert_pem(), other, "{form}: the CA must be made again");
        }
    }

    /// TLS review, item 1: the fingerprint that a user compares on a phone is the SHA-256 of the DER of the CA
    /// certificate, in upper-case hex pairs with colons (as iOS and Android show it).
    #[test]
    fn the_fingerprint_is_the_sha_256_of_the_certificate() {
        use sha2::Digest;
        let tmp = ferrobase_testlog::private_tempdir();
        let (_, ca) = ca_in(&tmp);
        let want: Vec<String> = sha2::Sha256::digest(ca.cert_der()).iter().map(|byte| format!("{byte:02X}")).collect();
        assert_eq!(ca.fingerprint(), want.join(":"));
        assert_eq!(fingerprint_of_pem(ca.cert_pem()).as_deref(), Some(want.join(":").as_str()));
    }

    /// TLS review, item 4: the re-make of a CA of another form, and the removal, delete nothing when the directory holds
    /// more than `ca.key` and `ca.pem`; the error names the directory.
    #[test]
    fn a_ca_directory_with_other_files_is_not_deleted() {
        let tmp = ferrobase_testlog::private_tempdir();
        let (dir, _) = ca_in(&tmp);
        let mut old = ca_params(now());
        old.extended_key_usages.clear();
        replace_cert(&dir, &old);
        std::fs::write(dir.join("notes.txt"), "mine").unwrap();
        let before = listing(&dir);
        let error = DevCa::load_or_create(&dir, now()).expect_err("a directory with another file");
        assert!(error.to_string().contains(&dir.display().to_string()), "{error}");
        assert_eq!(listing(&dir), before, "a file was deleted");
        let error = DevCa::remove(&dir).expect_err("a directory with another file");
        assert!(error.to_string().contains(&dir.display().to_string()), "{error}");
        assert_eq!(listing(&dir), before, "a file was deleted");
    }
}
