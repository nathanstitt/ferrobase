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
const CERT_FILE: &str = "ca.pem";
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
pub fn ca_dir(env: impl Fn(&str) -> Option<String>, home: &Path, macos: bool) -> PathBuf {
    if let Some(dir) = env("FERROBASE_DEV_CA_DIR").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    let config = if macos {
        home.join("Library").join("Application Support")
    } else {
        env("XDG_CONFIG_HOME").map(PathBuf::from).filter(|dir| dir.has_root()).unwrap_or_else(|| home.join(".config"))
    };
    config.join("ferrobase").join("dev-ca")
}

/// An error of the development CA. No variant holds key material.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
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
        let ca = match Self::load(dir, now)? {
            Some(ca) => ca,
            None => {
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
        let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes()).map_err(|_| unreadable(dir, "ca.pem is not a certificate"))?;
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
            cert.validity().not_after.to_datetime()
        };
        if now >= not_after {
            return Err(CaError::Ended(dir.to_path_buf(), day(not_after)));
        }
        let issuer = Issuer::from_ca_cert_der(&cert_der, key).map_err(|_| unreadable(dir, "ca.pem is not a CA"))?;
        Ok(DevCa { cert_pem: cert_pem.to_string(), cert_der, issuer, not_after })
    }

    /// The certificate of the CA as PEM text (not the key).
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// The certificate of the CA as DER.
    pub fn cert_der(&self) -> &CertificateDer<'static> {
        &self.cert_der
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
        for file in [KEY_FILE, CERT_FILE] {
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
    let mut params = CertificateParams::default();
    params.distinguished_name = distinguished_name("ferrobase development CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let dns = PERMITTED_DNS.iter().map(|name| GeneralSubtree::DnsName((*name).to_string()));
    let ips = PERMITTED_IPS.iter().map(|(addr, prefix)| GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(*addr, *prefix)));
    params.name_constraints = Some(NameConstraints { permitted_subtrees: dns.chain(ips).collect(), excluded_subtrees: Vec::new() });
    (params.not_before, params.not_after) = validity(now, CA_DAYS);
    let cert = params.self_signed(&key).map_err(make)?;
    Ok((cert.pem(), key.serialize_pem()))
}

/// Makes a CA in a new temporary directory beside `dir`, and moves that directory to `dir`. When another process
/// made the CA first, its CA stays and this one is deleted.
fn create(dir: &Path, now: OffsetDateTime) -> Result<(), CaError> {
    let name = dir.file_name().ok_or_else(|| unreadable(dir, "the path has no directory name"))?;
    let parent = dir.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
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
        // The rename failed because `dir` exists now: another process made the CA. `load` reads it.
        Err(CaError::Io(_)) if dir.exists() => Ok(()),
        other => other,
    }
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        assert!(cert.extended_key_usage().unwrap().is_none(), "the CA has no extended key usage");
        let validity = cert.validity();
        assert_eq!(validity.not_before.to_datetime(), now() - days(1));
        assert_eq!(validity.not_after.to_datetime() - validity.not_before.to_datetime(), days(CA_DAYS));
        assert_eq!(cert.public_key().algorithm.algorithm, x509_parser::oid_registry::OID_KEY_TYPE_EC_PUBLIC_KEY);
    }

    #[test]
    fn the_ca_has_the_name_constraints() {
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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

    /// Ruling into Task 32: a start removes the temporary directories that an interrupted creation of the CA left
    /// beside it (`.<name>.<16 hex>.tmp`), but only a directory of this user with the mode 0700 that is not a link.
    #[cfg(unix)]
    #[test]
    fn the_stale_temporary_directories_of_this_user_are_removed() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
        let (dir, _) = ca_in(&tmp);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = DevCa::load(&dir, now()).expect_err("an error");
        assert!(matches!(error, CaError::DirNotPrivate(_, 0o755)), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
        let (_, ca) = ca_in(&tmp);
        assert_eq!(ca.days_left(now()), CA_DAYS - 1);
        assert!(ca.days_left(now() + days(700)) < CA_WARN_DAYS);
        assert_eq!(ca.days_left(now() + days(700)), 29);
        assert!(ca.days_left(now() + days(699)) >= CA_WARN_DAYS);
    }

    #[test]
    fn a_server_certificate_is_for_90_days_with_server_auth_and_its_names() {
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        assert_eq!(ca_dir(env, Path::new("/home/u"), true), PathBuf::from("/tmp/my-ca"));
        assert_eq!(ca_dir(env, Path::new("/home/u"), false), PathBuf::from("/tmp/my-ca"));
        let empty = |name: &str| (name == "FERROBASE_DEV_CA_DIR").then(String::new);
        assert_eq!(ca_dir(empty, Path::new("/home/u"), false), PathBuf::from("/home/u/.config/ferrobase/dev-ca"));
    }

    #[test]
    fn ca_dir_on_macos_is_in_application_support() {
        let env = |name: &str| (name == "XDG_CONFIG_HOME").then(|| "/x".to_string());
        assert_eq!(ca_dir(env, Path::new("/Users/u"), true), PathBuf::from("/Users/u/Library/Application Support/ferrobase/dev-ca"));
    }

    #[test]
    fn ca_dir_on_linux_is_in_the_config_directory() {
        let xdg = |name: &str| (name == "XDG_CONFIG_HOME").then(|| "/x/config".to_string());
        assert_eq!(ca_dir(xdg, Path::new("/home/u"), false), PathBuf::from("/x/config/ferrobase/dev-ca"));
        let none = |_: &str| None;
        assert_eq!(ca_dir(none, Path::new("/home/u"), false), PathBuf::from("/home/u/.config/ferrobase/dev-ca"));
        // The XDG specification: a relative path is not valid and is ignored.
        let relative = |name: &str| (name == "XDG_CONFIG_HOME").then(|| "config".to_string());
        assert_eq!(ca_dir(relative, Path::new("/home/u"), false), PathBuf::from("/home/u/.config/ferrobase/dev-ca"));
    }

    #[test]
    fn a_damaged_ca_file_is_unreadable_not_a_new_ca() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, _) = ca_in(&tmp);
        std::fs::write(dir.join("ca.pem"), "garbage").unwrap();
        assert!(matches!(DevCa::load(&dir, now()), Err(CaError::Unreadable(..))));
        assert!(matches!(DevCa::load_or_create(&dir, now()), Err(CaError::Unreadable(..))));
        assert_eq!(std::fs::read_to_string(dir.join("ca.pem")).unwrap(), "garbage");
    }

    #[test]
    fn a_ca_with_one_file_or_another_key_is_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, _) = ca_in(&tmp);
        let other_tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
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
        let tmp = tempfile::tempdir().unwrap();
        let (dir, _) = ca_in(&tmp);
        DevCa::remove(&dir).unwrap();
        assert!(!dir.exists());
        assert!(listing(tmp.path()).is_empty());
        DevCa::remove(&dir).unwrap();
        assert!(DevCa::load(&dir, now()).unwrap().is_none());
    }
}
