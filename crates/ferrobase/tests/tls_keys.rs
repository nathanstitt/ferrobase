//! The keys `tls.*` (plan 1e-8, Task 7, a security task): the defaults, each rule with its refusal, the env names, and
//! the email that never reaches a message or a `Debug` text.
//!
//! Test rules: no sleep, no poll, no bound on elapsed time, no random input; a configuration file has mode 0600.
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt as _, path::Path};

use ferrobase::{
    AuthStart,
    tls_settings::{TlsModeSetting, TlsSettings, file_source},
};
use ferrobase_config::EnvValues;
use ferrobase_tls::{acme::ChallengeKind, error::TlsError};

const LETSENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
const STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

fn start(dir: &Path, public_url: &str, text: &str) -> AuthStart {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    AuthStart { flags: vec![("http.publicUrl".into(), public_url.into())], env_file: None, config: None, ..Default::default() }
}

fn resolve_at(public_url: &str, text: &str) -> anyhow::Result<TlsSettings> {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = ferrobase::serve_settings::registry().unwrap();
    let layers = ferrobase::serve_settings::layers(dir.path(), None, None, &start(dir.path(), public_url, text))?;
    layers.check(&registry)?;
    TlsSettings::resolve(&layers, &registry)
}

fn resolve(text: &str) -> anyhow::Result<TlsSettings> {
    resolve_at("https://a.example", text)
}

fn acme_of(settings: &TlsSettings) -> (&str, Option<&str>, ChallengeKind, u16) {
    match &settings.mode {
        TlsModeSetting::Acme { directory, email, challenge, http_port } => (directory, email.as_deref(), *challenge, *http_port),
        other => panic!("not acme: {other:?}"),
    }
}

/// G2: with no key the mode is off, the port is 443, the bind is both wildcards (by default), and the one domain is the
/// host of the public URL.
#[test]
fn the_defaults() {
    let settings = resolve("").unwrap();
    assert_eq!(settings.mode, TlsModeSetting::Off);
    assert_eq!(settings.port, 443);
    assert_eq!(settings.bind, vec!["0.0.0.0".parse::<std::net::IpAddr>().unwrap(), "::".parse().unwrap()]);
    assert!(settings.default_bind);
    assert_eq!(settings.domains, vec!["a.example".to_owned()]);
    assert!(!settings.keys_unused);
    assert!(!settings.on());
    assert_eq!(settings, TlsSettings { domains: vec!["a.example".into()], ..TlsSettings::default() });
    assert_eq!(TlsSettings::KEYS.len(), 10);
    assert!(TlsSettings::KEYS.iter().all(|spec| spec.key.starts_with("tls.")));
}

/// G3: each rule refuses with the key and its source, no message holds a marker value, and each twin passes.
#[test]
fn each_rule() {
    let long = format!("{}.example", ["a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(54)].join("."));
    assert_eq!(long.len(), 254, "the long name is 254 bytes");
    let files = "tls.mode = \"files\"\ntls.certFile = \"/etc/mk-g3/c.pem\"\ntls.keyFile = \"/etc/mk-g3/k.pem\"\n";
    let refused: Vec<(&str, String, &str)> = vec![
        ("https://a.example", "tls.mode = \"mk-g3-mode\"\n".into(), "tls.mode"),
        ("http://a.example", "tls.mode = \"acme\"\n".into(), "http.publicUrl"),
        ("http://a.example", files.into(), "http.publicUrl"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"b.example\"]\n".into(), "http.publicUrl"),
        ("https://192.0.2.7", "tls.mode = \"acme\"\n".into(), "http.publicUrl"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"*.a.example\"]\n".into(), "tls.domains"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"a_b.example\"]\n".into(), "tls.domains"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"localhost\"]\n".into(), "tls.domains"),
        ("https://a.example", format!("tls.mode = \"acme\"\ntls.domains = [{long:?}]\n"), "tls.domains"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"a.example\", \"192.0.2.7\"]\n".into(), "tls.domains"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"A.example\", \"a.EXAMPLE\"]\n".into(), "tls.domains"),
        ("https://localhost", "tls.mode = \"acme\"\n".into(), "http.publicUrl"),
        ("https://a_b.example", "tls.mode = \"acme\"\n".into(), "http.publicUrl"),
        (
            "https://localhost",
            "tls.mode = \"files\"\ntls.certFile = \"/etc/mk-g3/c.pem\"\ntls.keyFile = \"/etc/mk-g3/k.pem\"\n".into(),
            "http.publicUrl",
        ),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"a.example\", \"1.2.3.256\"]\n".into(), "tls.domains"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"a.example\", \"0x7f.1\"]\n".into(), "tls.domains"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"a.example\", \"a.0123\"]\n".into(), "tls.domains"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"a.example\", \"a.0x7f\"]\n".into(), "tls.domains"),
        ("https://a.example", "tls.bind = [\"0.0.0.0\", \"0.0.0.0\"]\n".into(), "tls.bind"),
        (
            "https://a.example",
            "tls.mode = \"acme\"\ntls.acme.directory = \"https://mk-u:mk-p@ca.example/dir\"\n".into(),
            "tls.acme.directory",
        ),
        ("https://a.example", "tls.mode = \"acme\"\ntls.acme.directory = \"https://ca.example/dir#mk-f\"\n".into(), "tls.acme.directory"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.domains = [\"-a.example\"]\n".into(), "tls.domains"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.acme.directory = \"http://mk-g3.example/dir\"\n".into(), "tls.acme.directory"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.acme.directory = \"mk-g3-name\"\n".into(), "tls.acme.directory"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.acme.email = \"mk-g3 mail@x.example\"\n".into(), "tls.acme.email"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.acme.email = \"mk-g3-mail-no-at\"\n".into(), "tls.acme.email"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.acme.email = \"mk-g3@a@x.example\"\n".into(), "tls.acme.email"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.acme.challenge = \"mk-g3-dns\"\n".into(), "tls.acme.challenge"),
        ("https://a.example", "tls.mode = \"files\"\ntls.certFile = \"/etc/mk-g3/c.pem\"\n".into(), "tls.keyFile"),
        ("https://a.example", "tls.mode = \"files\"\ntls.keyFile = \"/etc/mk-g3/k.pem\"\n".into(), "tls.certFile"),
        (
            "https://a.example",
            "tls.mode = \"files\"\ntls.certFile = \"mk-g3/c.pem\"\ntls.keyFile = \"/etc/mk-g3/k.pem\"\n".into(),
            "tls.certFile",
        ),
        ("https://a.example", "tls.mode = \"acme\"\ntls.certFile = \"/etc/mk-g3/c.pem\"\n".into(), "tls.certFile"),
        ("https://a.example", "tls.mode = \"acme\"\ntls.keyFile = \"/etc/mk-g3/k.pem\"\n".into(), "tls.keyFile"),
        (
            "https://a.example",
            "tls.mode = \"acme\"\ntls.acme.challenge = \"http-01\"\ntls.port = 8443\ntls.httpPort = 8443\n".into(),
            "tls.httpPort",
        ),
        ("https://a.example", "tls.mode = \"acme\"\ntls.port = 65536\n".into(), "tls.port"),
        ("https://a.example", "tls.bind = \"a\"\n".into(), "tls.bind"),
        ("https://a.example", "tls.bind = [\"0.0.0.0\", \"mk-g3-host\"]\n".into(), "tls.bind"),
    ];
    for (url, text, key) in &refused {
        let error = format!("{:#}", resolve_at(url, text).expect_err(text));
        assert!(error.contains(key), "{key}: {error}");
        assert!(error.contains("ferrobase.toml"), "the source of {key}: {error}");
        assert!(!error.contains("mk-g3"), "a value in the message of {key}: {error}");
    }
    let doubled = format!(
        "{:#}",
        resolve("tls.mode = \"acme\"\ntls.acme.challenge = \"http-01\"\ntls.port = 8443\ntls.httpPort = 8443\n").unwrap_err()
    );
    assert!(doubled.contains("tls.port") && doubled.contains("tls.httpPort"), "a refusal names both keys: {doubled}");

    // The twins: the same keys with a good value.
    let staging = resolve("tls.mode = \"acme\"\ntls.acme.directory = \"staging\"\n").unwrap();
    assert_eq!(acme_of(&staging), (STAGING, None, ChallengeKind::TlsAlpn01, 80));
    let live = resolve("tls.mode = \"acme\"\n").unwrap();
    assert_eq!(acme_of(&live), (LETSENCRYPT, None, ChallengeKind::TlsAlpn01, 80));
    let custom = resolve("tls.mode = \"acme\"\ntls.acme.directory = \"https://ca.example/dir\"\n").unwrap();
    assert_eq!(acme_of(&custom).0, "https://ca.example/dir");
    let two = resolve("tls.mode = \"acme\"\ntls.domains = [\"a.example\", \"b.example\"]\n").unwrap();
    assert_eq!(two.domains, vec!["a.example".to_owned(), "b.example".to_owned()]);
    let second = resolve_at("https://b.example", "tls.mode = \"acme\"\ntls.domains = [\"a.example\", \"b.example\"]\n").unwrap();
    assert_eq!(second.domains.len(), 2, "the public host may be any listed name");
    let ip = resolve_at("https://192.0.2.7", files).unwrap();
    assert!(matches!(ip.mode, TlsModeSetting::Files { .. }) && ip.on(), "an IP host passes with files: {ip:?}");
    let paths = resolve(files).unwrap();
    assert_eq!(
        paths.mode,
        TlsModeSetting::Files { cert: "/etc/mk-g3/c.pem".into(), key: "/etc/mk-g3/k.pem".into() },
        "files with two absolute paths"
    );
    let http01 = resolve("tls.mode = \"acme\"\ntls.acme.challenge = \"http-01\"\ntls.port = 8443\ntls.httpPort = 8080\n").unwrap();
    assert_eq!(acme_of(&http01), (LETSENCRYPT, None, ChallengeKind::Http01, 8080));
    let tls_alpn = resolve("tls.mode = \"acme\"\ntls.port = 8443\ntls.httpPort = 8443\n").unwrap();
    assert_eq!(acme_of(&tls_alpn).3, 8443, "tls-alpn-01 uses no HTTP port: the same number is no clash");
    let free = resolve("tls.mode = \"acme\"\ntls.acme.challenge = \"http-01\"\ntls.port = 0\ntls.httpPort = 0\n").unwrap();
    assert_eq!(free.port, 0, "two free ports differ after the bind");
    let bind = resolve("tls.bind = [\"127.0.0.1\", \"::1\"]\n").unwrap();
    assert_eq!(bind.bind, vec!["127.0.0.1".parse::<std::net::IpAddr>().unwrap(), "::1".parse().unwrap()]);
    assert!(!bind.default_bind && bind.keys_unused);
}

/// `tls.port` and (with HTTP-01) `tls.httpPort` must differ from `http.port`; the refusal names both keys and no value.
#[test]
fn the_tls_ports_must_differ_from_the_http_port() {
    let files = "tls.mode = \"acme\"\ntls.port = 18443\n";
    let clash = resolve(files).unwrap().check_http_port(18443).expect_err("tls.port equals http.port").to_string();
    assert!(clash.contains("tls.port") && clash.contains("http.port") && !clash.contains("18443"), "{clash}");
    assert!(resolve(files).unwrap().check_http_port(8080).is_ok(), "the twin: another port");

    let http01 = resolve("tls.mode = \"acme\"\ntls.acme.challenge = \"http-01\"\ntls.port = 18443\ntls.httpPort = 18080\n").unwrap();
    let clash = http01.check_http_port(18080).expect_err("tls.httpPort equals http.port").to_string();
    assert!(clash.contains("tls.httpPort") && clash.contains("http.port") && !clash.contains("18080"), "{clash}");

    let alpn = resolve("tls.mode = \"acme\"\ntls.port = 18443\ntls.httpPort = 18080\n").unwrap();
    assert!(alpn.check_http_port(18080).is_ok(), "tls-alpn-01 has no port 80 listener");
    let free = resolve("tls.mode = \"acme\"\ntls.port = 0\n").unwrap();
    assert!(free.check_http_port(0).is_ok(), "two free ports differ after the bind");
    assert!(resolve("tls.port = 18443\n").unwrap().check_http_port(18443).is_ok(), "the mode is off");
}

/// Fix round 1: an upper-case domain is lowered; a last label with a letter and a name of numbers are told apart; a
/// public URL that does not parse is its own fault with its own source.
#[test]
fn lowered_domains_and_a_bad_public_url() {
    let lowered = resolve("tls.mode = \"acme\"\ntls.domains = [\"A.Example\", \"B.example\"]\n").unwrap();
    assert_eq!(lowered.domains, vec!["a.example".to_owned(), "b.example".to_owned()]);
    let ok = resolve("tls.mode = \"acme\"\ntls.domains = [\"a.example\", \"a.x1\", \"b.0x7fz\"]\n").unwrap();
    assert_eq!(ok.domains.len(), 3, "the twin: a last label with a letter passes");
    let error = format!("{:#}", resolve_at("not a url", "tls.mode = \"acme\"\n").unwrap_err());
    assert!(error.contains("http.publicUrl") && error.contains("--public-url") && error.contains("must be a URL"), "{error}");
    assert!(!error.contains("is required") && !error.contains("not a url"), "{error}");
    assert!(resolve_at("not a url", "").is_ok(), "the twin: with the mode off, auth reports the URL");
}

/// The email: used, never printed by a message or by `Debug`.
#[test]
fn the_email_is_not_printed() {
    let settings = resolve("tls.mode = \"acme\"\ntls.acme.email = \"mk-g5-ops@x.example\"\n").unwrap();
    assert_eq!(acme_of(&settings).1, Some("mk-g5-ops@x.example"));
    let shown = format!("{settings:?} {:?}", settings.mode);
    assert!(!shown.contains("mk-g5") && !shown.contains("x.example"), "{shown}");
    assert!(shown.contains("Acme"), "the mode is still named: {shown}");
}

/// G4: the env names `FERROBASE_TLS_*` are read, a typo stops the start, and a `tls.*` key with the mode off is noted.
#[test]
fn env_names_and_unused() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = ferrobase::serve_settings::registry().unwrap();
    let layers_with = |name: &str, value: &str| {
        let mut layers = ferrobase::serve_settings::layers(dir.path(), None, None, &start(dir.path(), "https://a.example", "")).unwrap();
        let process: BTreeMap<String, String> = [(name.to_owned(), value.to_owned())].into();
        layers.env = EnvValues::new(process, BTreeMap::new());
        layers
    };
    let layers = layers_with("FERROBASE_TLS_MODE", "acme");
    layers.check(&registry).unwrap();
    let settings = TlsSettings::resolve(&layers, &registry).unwrap();
    assert!(matches!(settings.mode, TlsModeSetting::Acme { .. }), "{settings:?}");
    let layers = layers_with("FERROBASE_TLS_ACME_CHALLENGE", "http-01");
    layers.check(&registry).unwrap();
    assert!(matches!(TlsSettings::resolve(&layers, &registry).unwrap().mode, TlsModeSetting::Off), "off with a key set");

    let typo = layers_with("FERROBASE_TLS_PORTS", "8443");
    let error = format!("{:#}", typo.check(&registry).expect_err("a typo of an env name"));
    assert!(error.contains("FERROBASE_TLS_PORTS"), "{error}");

    let unused = resolve("tls.port = 8443\n").unwrap();
    assert!(unused.keys_unused && !unused.on() && unused.port == 8443, "{unused:?}");
    assert!(!resolve("tls.mode = \"off\"\n").unwrap().keys_unused, "the mode itself is no unused key");
    assert!(!resolve("tls.mode = \"acme\"\ntls.port = 8443\n").unwrap().keys_unused, "the twin: a mode that is on uses the keys");
}

fn put(path: &Path, bytes: &[u8], mode: u32) {
    if path.exists() {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn refusal_of(source: &ferrobase_tls::service::FileSource) -> String {
    match source() {
        Err(TlsError::File(text)) => text,
        Err(other) => panic!("not a file error: {other}"),
        Ok(_) => panic!("the files were read"),
    }
}

/// G3 (files): the files mode reads the certificate and the key with the checks of ruling 19: a key that the group or
/// others can read, a certificate that they can write, a link to a link, a FIFO, a directory and a file over 1 MiB are
/// refused with the path and the rule (never file content); the same files with good modes are read. The modes are set
/// by the test, so the result does not depend on the umask.
#[test]
fn the_files_source_checks_each_file() {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let cert = dir.path().join("chain.pem");
    let key = dir.path().join("key.pem");
    put(&cert, b"mk-g3-chain", 0o644);
    put(&key, b"mk-g3-key", 0o600);
    let (chain_bytes, key_bytes) = file_source(cert.clone(), key.clone())().unwrap();
    assert_eq!((chain_bytes.as_slice(), key_bytes.as_slice()), (&b"mk-g3-chain"[..], &b"mk-g3-key"[..]), "the twin: good modes");

    for mode in [0o640, 0o604, 0o660, 0o606, 0o644] {
        put(&key, b"mk-g3-key", mode);
        let text = refusal_of(&file_source(cert.clone(), key.clone()));
        assert!(text.contains("TLS key file") && text.contains("key.pem") && text.contains("no access"), "{mode:o}: {text}");
        assert!(!text.contains("mk-g3-key"), "no file content in a message");
    }
    put(&key, b"mk-g3-key", 0o400);
    assert!(file_source(cert.clone(), key.clone())().is_ok(), "the twin: a key that only its owner reads");
    put(&key, b"mk-g3-key", 0o600);

    for mode in [0o664, 0o646, 0o666] {
        put(&cert, b"mk-g3-chain", mode);
        let text = refusal_of(&file_source(cert.clone(), key.clone()));
        assert!(
            text.contains("TLS certificate file") && text.contains("chain.pem") && text.contains("must not write it"),
            "{mode:o}: {text}"
        );
    }
    put(&cert, b"mk-g3-chain", 0o600);
    assert!(file_source(cert.clone(), key.clone())().is_ok(), "the twin: a private certificate file passes");

    put(&key, &vec![b'x'; 1024 * 1024 + 1], 0o600);
    let text = refusal_of(&file_source(cert.clone(), key.clone()));
    assert!(text.contains("larger than 1 MiB") && text.contains("key.pem"), "{text}");
    put(&key, &vec![b'x'; 1024 * 1024], 0o600);
    assert!(file_source(cert.clone(), key.clone())().is_ok(), "the twin: 1 MiB is the limit itself");
    put(&key, b"mk-g3-key", 0o600);

    let first = dir.path().join("first.pem");
    let second = dir.path().join("second.pem");
    std::os::unix::fs::symlink(&key, &first).unwrap();
    std::os::unix::fs::symlink(&first, &second).unwrap();
    assert!(file_source(cert.clone(), first)().is_ok(), "the twin: one link is followed");
    let text = refusal_of(&file_source(cert.clone(), second));
    assert!(text.contains("second.pem") && text.contains("link to a link"), "{text}");

    let fifo = dir.path().join("fifo.pem");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let text = refusal_of(&file_source(cert.clone(), fifo));
    assert!(text.contains("fifo.pem") && text.contains("not a file"), "{text}");
    let text = refusal_of(&file_source(dir.path().to_path_buf(), key.clone()));
    assert!(text.contains("TLS certificate file") && text.contains("not a file"), "a directory: {text}");
    let text = refusal_of(&file_source(dir.path().join("missing.pem"), key));
    assert!(text.contains("missing.pem") && text.contains("cannot be read"), "{text}");
}
