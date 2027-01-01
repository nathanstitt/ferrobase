//! The keys of `serve` and the configuration file (Task 6 of part 1e-1): library tests, no server.
use std::os::unix::fs::PermissionsExt as _;

use ferrobase::{
    AuthStart,
    serve_settings::{self, ServeGiven},
};

/// A start whose data directory holds `ferrobase.toml` with `text`.
fn config(dir: &std::path::Path, text: &str) -> AuthStart {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    AuthStart { flags: vec![("http.publicUrl".into(), "https://a.example".into())], env_file: None, config: None, ..Default::default() }
}

#[test]
fn s1_the_file_sets_serve_and_server_code_and_a_flag_wins() {
    let dir = ferrobase_testlog::private_tempdir();
    let start = config(
        dir.path(),
        "[http]\nport = 9001\nsourceMaps = true\n[serverCode]\nwriteRuntimes = 3\nsharedThreads = 1\n[retention]\ntombstoneDays = 30\n",
    );
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let values = serve_settings::resolve(&ServeGiven::default(), &layers, &registry).unwrap();
    assert_eq!(values.port, 9001);
    assert!(values.source_maps);
    assert_eq!(values.retention.tombstones, std::time::Duration::from_secs(30 * 24 * 3600));
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let code = flags.settings_with_sources(&filled).unwrap();
    assert_eq!((code.write_runtimes, code.shared_threads), (3, 1));
    let given = ServeGiven { port: Some(9100), ..ServeGiven::default() };
    assert_eq!(serve_settings::resolve(&given, &layers, &registry).unwrap().port, 9100);
    let prebuilt = ServeGiven { prebuilt: true, ..ServeGiven::default() };
    let error = format!("{:#}", serve_settings::resolve(&prebuilt, &layers, &registry).err().unwrap());
    assert!(error.contains("http.sourceMaps") && error.contains("--prebuilt") && error.contains("ferrobase.toml"), "{error}");
}

#[test]
fn s2_a_wrong_value_names_the_key_and_the_file() {
    let dir = ferrobase_testlog::private_tempdir();
    let start = config(dir.path(), "[serverCode]\nwriteRuntimes = 0\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let error = format!("{:#}", flags.fill_from(&layers, &registry).err().unwrap());
    assert!(error.contains("serverCode.writeRuntimes") && error.contains("ferrobase.toml"), "{error}");
    let start = config(dir.path(), "[serverCode]\njobRetryBaseMs = 5000\njobRetryMaxMs = 1000\n");
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let error = format!("{:#}", flags.settings_with_sources(&filled).err().unwrap());
    assert!(error.contains("--job-retry-base-ms") && error.contains("(from ") && error.contains("ferrobase.toml"), "{error}");
    // The twin: `settings()` has no source, so the same values give the message of today.
    let plain = format!("{:#}", flags.settings().err().unwrap());
    assert!(plain.contains("--job-retry-base-ms") && !plain.contains("(from "), "{plain}");
}

/// Each key of the registries, one line each in key order: the key, its place, its level, whether it repeats, its flag
/// (`-` for none), and how `dev` takes it (`dev` reads it, `ignored` is a `serve` env name that `dev` does not refuse,
/// `-` for neither).
fn key_table() -> String {
    let registry = serve_settings::registry().unwrap();
    let dev = serve_settings::dev_registry().unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let flags = serve_settings::layers(dir.path(), None, None, &AuthStart::default()).unwrap().flag_names;
    let mut keys: std::collections::BTreeSet<String> = registry.keys().map(|spec| spec.key.to_string()).collect();
    keys.extend(dev.keys().map(|spec| spec.key.to_string()));
    keys.extend(flags.keys().cloned());
    let mut table = String::new();
    for key in keys {
        let spec = registry.spec(&key).or_else(|| dev.spec(&key));
        let (place, level, repeat) = spec.map_or_else(
            || ("-".to_string(), "-".to_string(), "-".to_string()),
            |spec| (format!("{:?}", spec.place), format!("{:?}", spec.level), spec.repeat.to_string()),
        );
        let flag = flags.get(&key).map_or("-", String::as_str);
        let in_dev = if dev.spec(&key).is_some() {
            "dev"
        } else if dev.is_ignored_env_name(&ferrobase_config::Registry::env_name(&key)) {
            "ignored"
        } else {
            "-"
        };
        table.push_str(&format!("{key} {place} {level} {repeat} {flag} {in_dev}\n"));
    }
    table
}

/// The registries and the flags of the keys are the ones of `fixtures/keys.txt`: one line for each key, so a failure
/// names the key that is missing, extra or changed. A new key adds its line there, in key order, so two changes that
/// each add a key change different lines.
#[test]
fn s3_the_keys_are_the_ones_of_the_fixture() {
    let table = key_table();
    let expected = include_str!("fixtures/keys.txt");
    let actual: Vec<&str> = table.lines().collect();
    let wanted: Vec<&str> = expected.lines().collect();
    let missing: Vec<&&str> = wanted.iter().filter(|line| !actual.contains(line)).collect();
    let extra: Vec<&&str> = actual.iter().filter(|line| !wanted.contains(line)).collect();
    assert!(missing.is_empty() && extra.is_empty(), "missing: {missing:#?}\nextra: {extra:#?}");
    assert_eq!(table, expected, "the lines of fixtures/keys.txt are in key order");
}

/// Fix G: the layers read `package.json` only below a top key of the one list, so the section of each key that
/// `package.json` may set is a key of the list.
#[test]
fn each_section_of_a_start_key_is_an_app_key() {
    let listed: std::collections::BTreeSet<&str> = ferrobase_config::AppKey::ALL.iter().map(|key| key.name()).collect();
    for registry in [serve_settings::registry().unwrap(), serve_settings::dev_registry().unwrap()] {
        let sections: std::collections::BTreeSet<&str> = registry
            .keys()
            .filter(|info| info.place == ferrobase_config::Place::Start)
            .filter_map(|info| info.key.split('.').next())
            .collect();
        let missing: Vec<&&str> = sections.difference(&listed).collect();
        assert!(missing.is_empty(), "the sections {missing:?} are not keys of AppKey::ALL");
    }
}

/// The keys of the S3 store resolve with their defaults; a `files.s3.*` key with the local store is noted.
#[test]
fn s13_the_keys_of_the_store() {
    use ferrobase::file_settings::{FileSettings, StoreChoice};
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        layers.check(&registry).unwrap();
        FileSettings::resolve(&layers, &registry).unwrap()
    };
    let files = resolve(
        "[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\nbucket = \"b-13\"\naccessKeyId = \"AKIA13\"\nprefix = \"app/x\"\npathStyle = true\nredirect = false\n",
    );
    let StoreChoice::S3(keys) = &files.store else { panic!("not s3: {:?}", files.store) };
    assert_eq!(keys.config.endpoint().as_str(), "https://s3.example/");
    assert_eq!((keys.config.bucket(), keys.config.prefix(), keys.config.region()), ("b-13", "app/x", "us-east-1"));
    assert_eq!((keys.config.access_key_id(), keys.config.path_style(), keys.redirect), ("AKIA13", true, false));
    assert!(!files.s3_keys_unused);
    let defaults = FileSettings::resolve(&ferrobase_config::Layers::default(), &registry).unwrap();
    assert_eq!((defaults.store, defaults.s3_keys_unused), (StoreChoice::Local, false));
    let unused = resolve("[files.s3]\nbucket = \"b\"\n");
    assert_eq!((unused.store, unused.s3_keys_unused), (StoreChoice::Local, true));
    let redirect =
        resolve("[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\nbucket = \"b-13\"\naccessKeyId = \"AKIA13\"\n");
    let StoreChoice::S3(keys) = &redirect.store else { panic!("not s3") };
    assert!(keys.redirect && !keys.config.path_style() && keys.config.prefix().is_empty());
}

/// Each bad value of the S3 keys stops with the key and the file, and never prints the value.
#[test]
fn s14_store_refusals() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        layers.check(&registry).unwrap();
        ferrobase::file_settings::FileSettings::resolve(&layers, &registry)
    };
    const FULL: &str =
        "[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\nbucket = \"b-14\"\naccessKeyId = \"AKIA14\"\n";
    let refused = [
        ("[files]\nstore = \"mk-14\"\n", "files.store"),
        ("[files]\nstore = \"s3\"\n[files.s3]\nbucket = \"b-14\"\naccessKeyId = \"AKIA14\"\n", "files.s3.endpoint"),
        ("[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\naccessKeyId = \"AKIA14\"\n", "files.s3.bucket"),
        ("[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\nbucket = \"b-14\"\n", "files.s3.accessKeyId"),
        (
            "[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"http://mk-14.example\"\nbucket = \"b-14\"\naccessKeyId = \"AKIA14\"\n",
            "files.s3.endpoint",
        ),
        (
            "[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\nbucket = \"MK_14\"\naccessKeyId = \"AKIA14\"\n",
            "files.s3.bucket",
        ),
        (
            "[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\nbucket = \"b-14\"\naccessKeyId = \"AKIA14\"\nprefix = \"/mk14\"\n",
            "files.s3.prefix",
        ),
        (
            "[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\nbucket = \"b-14\"\naccessKeyId = \"mk 14\"\n",
            "files.s3.accessKeyId",
        ),
        (
            "[files]\nstore = \"s3\"\n[files.s3]\nendpoint = \"https://s3.example\"\nbucket = \"b-14\"\naccessKeyId = \"AKIA14\"\npathStyle = \"yes\"\n",
            "files.s3.pathStyle",
        ),
    ];
    for (text, key) in refused {
        let error = format!("{:#}", resolve(text).expect_err(text));
        assert!(error.contains(key) && error.contains("ferrobase.toml"), "{text}: {error}");
        assert!(
            !error.contains("mk-14") && !error.contains("mk14") && !error.contains("MK_14") && !error.contains("mk 14"),
            "{text}: {error}"
        );
    }
    // The twin: the full set resolves.
    assert!(resolve(FULL).is_ok());
    // A secret in the file stops the check with the 1c refusal and not the value.
    let start = config(dir.path(), "[files.s3]\nsecretAccessKey = \"mk-secret-14\"\n");
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let error = format!("{:#}", serve_settings::check(&layers, &registry).unwrap_err());
    assert!(error.contains("files.s3.secretAccessKey") && error.contains("FERROBASE_FILES_S3_SECRET_ACCESS_KEY"), "{error}");
    assert!(error.contains("ferrobase config secret set") && !error.contains("mk-secret-14"), "{error}");
    // `dev` does not stop for the env name of the store key.
    let dev = serve_settings::dev_registry().unwrap();
    let start = AuthStart { no_config: true, ..Default::default() };
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.env = ferrobase_config::EnvValues::new([("FERROBASE_FILES_STORE".to_string(), "s3".to_string())].into(), Default::default());
    serve_settings::check(&layers, &dev).unwrap();
}

#[test]
fn s11_the_keys_of_the_log() {
    let dir = ferrobase_testlog::private_tempdir();
    let start =
        config(dir.path(), "[log]\nsqliteLevel = \"debug\"\nkeepDays = 30\n[log.sentry]\nenvironment = \"staging-2\"\nsampleRate = 0.25\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.check(&registry).unwrap();
    let log = ferrobase::log_settings::LogSettings::resolve(&layers, &registry).unwrap();
    assert_eq!(log.sqlite_level, tracing::level_filters::LevelFilter::DEBUG);
    assert_eq!((log.keep_days, log.sentry_environment.as_str(), log.sentry_sample_rate), (30, "staging-2", 0.25));
    let defaults = ferrobase::log_settings::LogSettings::resolve(&ferrobase_config::Layers::default(), &registry).unwrap();
    assert_eq!(defaults, ferrobase::log_settings::LogSettings::default());
    assert!(defaults.database().is_some());
}

/// Each file stops `resolve` with a message that holds the key and the file.
#[test]
fn s12_log_refusals() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        layers.check(&registry).unwrap();
        ferrobase::log_settings::LogSettings::resolve(&layers, &registry)
    };
    let long = format!("[log.sentry]\nenvironment = \"{}\"\n", "a".repeat(65));
    let refused = [
        ("[log]\nsqliteLevel = \"verbose\"\n", "log.sqliteLevel"),
        ("[log]\nsqliteLevel = \"INFO\"\n", "log.sqliteLevel"),
        ("[log]\nkeepDays = 0\n", "log.keepDays"),
        ("[log]\nkeepDays = 3651\n", "log.keepDays"),
        ("[log.sentry]\nsampleRate = 1.5\n", "log.sentry.sampleRate"),
        ("[log.sentry]\nsampleRate = \"x\"\n", "log.sentry.sampleRate"),
        ("[log.sentry]\nsampleRate = -0.1\n", "log.sentry.sampleRate"),
        ("[log.sentry]\nsampleRate = \"NaN\"\n", "log.sentry.sampleRate"),
        ("[log.sentry]\nsampleRate = \" 0.5\"\n", "log.sentry.sampleRate"),
        ("[log]\nsqliteLevel = \" info\"\n", "log.sqliteLevel"),
        ("[log.sentry]\nenvironment = \"prod \"\n", "log.sentry.environment"),
        ("[log]\nkeepDays = 3e1\n", "log.keepDays"),
        ("[log]\nkeepDays = 30.0\n", "log.keepDays"),
        ("[log.sentry]\nenvironment = \"a b\"\n", "log.sentry.environment"),
        ("[log.sentry]\nenvironment = \"\"\n", "log.sentry.environment"),
        (long.as_str(), "log.sentry.environment"),
    ];
    for (text, key) in refused {
        let error = format!("{:#}", resolve(text).expect_err(text));
        assert!(error.contains(key) && error.contains("ferrobase.toml"), "{text}: {error}");
    }
    // The twins: the edges of each range resolve, and `off` has no database.
    assert!(resolve("[log]\nkeepDays = 3650\n[log.sentry]\nsampleRate = 0\nenvironment = \"a_B.c-9\"\n").is_ok());
    assert_eq!(resolve("[log.sentry]\nsampleRate = 1\n").unwrap().sentry_sample_rate, 1.0);
    let off = resolve("[log]\nsqliteLevel = \"off\"\n").unwrap();
    assert_eq!(off.sqlite_level, tracing::level_filters::LevelFilter::OFF);
    assert!(off.database().is_none());
    // Negative zero is stored as zero.
    let zero = resolve("[log.sentry]\nsampleRate = -0.0\n").unwrap();
    assert!(zero.sentry_sample_rate == 0.0 && zero.sentry_sample_rate.is_sign_positive());
    // A float for an integer key of serve is refused by the key.
    for text in ["[http]\nport = 8080.0\n", "[http]\nport = 1e3\n"] {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        let error = format!("{:#}", serve_settings::resolve(&ServeGiven::default(), &layers, &registry).expect_err(text));
        assert!(error.contains("http.port") && error.contains("ferrobase.toml"), "{text}: {error}");
    }
    // A DSN in the file stops the check with the 1c refusal and not the value.
    let start = config(dir.path(), "[log.sentry]\ndsn = \"https://mk-dsn-12@o.example/1\"\n");
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let error = format!("{:#}", serve_settings::check(&layers, &registry).unwrap_err());
    assert!(error.contains("log.sentry.dsn") && error.contains("FERROBASE_LOG_SENTRY_DSN"), "{error}");
    assert!(error.contains("ferrobase config secret set") && !error.contains("mk-dsn-12"), "{error}");
    // `dev` does not stop for the env name of a key of the log.
    let dev = serve_settings::dev_registry().unwrap();
    let start = AuthStart { no_config: true, ..Default::default() };
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.env =
        ferrobase_config::EnvValues::new([("FERROBASE_LOG_SQLITE_LEVEL".to_string(), "debug".to_string())].into(), Default::default());
    serve_settings::check(&layers, &dev).unwrap();
}

#[test]
fn s9_the_keys_of_mail() {
    let dir = ferrobase_testlog::private_tempdir();
    let start = config(
        dir.path(),
        "[mail]\ntransport = \"smtp\"\nfrom = \"Acme <noreply@a.example>\"\n[mail.smtp]\nhost = \"smtp.a.example\"\nsecurity = \"tls\"\npool = 3\n",
    );
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.check(&registry).unwrap();
    let mail = ferrobase::mail_settings::MailSettings::resolve(&layers, &registry).unwrap();
    assert_eq!(mail.transport, ferrobase::mail_settings::MailTransport::Smtp);
    assert_eq!((mail.port, mail.pool, mail.timeout_seconds, mail.sends_per_minute), (465, 3, 30, 60));
    let smtp = mail.smtp_config("a.example").unwrap();
    assert_eq!(smtp.host, "smtp.a.example");
    assert!(!format!("{mail:?}").contains("noreply"), "Debug holds no address");
}

/// The four limit keys of `mail.send` have their defaults, and the values at the bounds (the twins of the refusals in
/// `s10_mail_refusals`) resolve.
#[test]
fn s9b_the_limit_keys_of_mail() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        layers.check(&registry).unwrap();
        ferrobase::mail_settings::MailSettings::resolve(&layers, &registry).unwrap()
    };
    let limits = |mail: &ferrobase::mail_settings::MailSettings| {
        (mail.max_recipients, mail.max_attachments, mail.max_attachment_bytes, mail.max_message_bytes)
    };
    assert_eq!(limits(&resolve("")), (50, 10, 10_485_760, 20_971_520));
    let bounds = resolve("[mail]\nmaxRecipients = 500\nmaxAttachments = 0\nmaxAttachmentBytes = 26214400\nmaxMessageBytes = 1048576\n");
    assert_eq!(limits(&bounds), (500, 0, 26_214_400, 1_048_576));
}

/// Final fix M2 (owner ruling): `mail.packageSendsPerMinute` is half of `mail.sendsPerMinute` (rounded down, at least 1)
/// when no layer gives it, and the value of the layer when one does.
#[test]
fn s9c_the_package_rate_of_mail() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        layers.check(&registry).unwrap();
        ferrobase::mail_settings::MailSettings::resolve(&layers, &registry).unwrap()
    };
    let rates =
        |mail: &ferrobase::mail_settings::MailSettings| (mail.sends_per_minute, mail.package_sends_per_minute, mail.package_limit());
    assert_eq!(rates(&resolve("")), (60, None, 30));
    assert_eq!(rates(&resolve("[mail]\nsendsPerMinute = 7\n")), (7, None, 3));
    assert_eq!(rates(&resolve("[mail]\nsendsPerMinute = 1\n")), (1, None, 1));
    assert_eq!(rates(&resolve("[mail]\npackageSendsPerMinute = 10\n")), (60, Some(10), 10));
    assert_eq!(rates(&resolve("[mail]\npackageSendsPerMinute = 10000\n")), (60, Some(10_000), 10_000));
    assert_eq!(rates(&resolve("[mail]\npackageSendsPerMinute = 1\n")), (60, Some(1), 1));
}

/// Each file stops `resolve` with a message that holds the key and the file and not the marker.
#[test]
fn s10_mail_refusals() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        layers.check(&registry).unwrap();
        ferrobase::mail_settings::MailSettings::resolve(&layers, &registry)
    };
    let refused = [
        ("[mail]\ntransport = \"smtp\"\n[mail.smtp]\nhost = \"smtp.a.example\"\n", "mail.from"),
        ("[mail]\ntransport = \"smtp\"\nfrom = \"a@b.example\"\n", "mail.smtp.host"),
        ("[mail.smtp]\nhost = \"mk-77.example\"\nsecurity = \"none\"\n", "mail.smtp.security"),
        ("[mail.smtp]\nsecurity = \"ssl\"\n", "mail.smtp.security"),
        ("[mail.smtp]\nport = 0\n", "mail.smtp.port"),
        ("[mail.smtp]\npool = 65\n", "mail.smtp.pool"),
        ("[mail.smtp]\ntimeoutSeconds = 301\n", "mail.smtp.timeoutSeconds"),
        ("[mail]\nsendsPerMinute = 10001\n", "mail.sendsPerMinute"),
        ("[mail]\npackageSendsPerMinute = 10001\n", "mail.packageSendsPerMinute"),
        ("[mail]\npackageSendsPerMinute = 0\n", "mail.packageSendsPerMinute"),
        ("[mail]\nmaxRecipients = 501\n", "mail.maxRecipients"),
        ("[mail]\nmaxRecipients = 0\n", "mail.maxRecipients"),
        ("[mail]\nmaxAttachments = 51\n", "mail.maxAttachments"),
        ("[mail]\nmaxAttachmentBytes = 26214401\n", "mail.maxAttachmentBytes"),
        ("[mail]\nmaxMessageBytes = 36700161\n", "mail.maxMessageBytes"),
        ("[mail]\nmaxMessageBytes = 1048575\n", "mail.maxMessageBytes"),
        ("[mail]\ntransport = \"mk-77\"\n", "mail.transport"),
        ("[mail]\nfrom = \"mk-77 \\r\\n<a@b.example>\"\n", "mail.from"),
        ("[mail]\nreplyTo = \"mk-77@b.example, c@d.example\"\n", "mail.replyTo"),
        ("[mail]\nreplyTo = \"Mk <mk-77@b.example>\"\n", "mail.replyTo"),
        ("[mail.smtp]\nhost = \"mk-77/x\"\n", "mail.smtp.host"),
        ("[mail.smtp]\nhost = \"mk-77 x\"\n", "mail.smtp.host"),
        ("[mail.smtp]\nusername = \"mk-77\\u0001\"\n", "mail.smtp.username"),
        ("[mail.smtp]\nusername = \"\"\n", "mail.smtp.username"),
        ("[mail.smtp]\nhost = \"\"\n", "mail.smtp.host"),
        ("[mail.smtp]\nhost = \"[::1]\"\n", "mail.smtp.host"),
        ("[mail.smtp]\nhost = \"mk-77.example:25\"\n", "mail.smtp.host"),
        ("[mail.smtp]\nhost = \"mk-77.example\\u200b\"\n", "mail.smtp.host"),
        ("[mail.smtp]\nhost = \"mk-77@example\"\n", "mail.smtp.host"),
        ("[mail.smtp]\ntimeoutSeconds = 0\n", "mail.smtp.timeoutSeconds"),
        ("[mail.smtp]\nhost = \"localhost.\"\nsecurity = \"none\"\n", "mail.smtp.security"),
        ("[mail.smtp]\nhost = \"0.0.0.0\"\nsecurity = \"none\"\n", "mail.smtp.security"),
    ];
    for (text, key) in refused {
        let error = format!("{:#}", resolve(text).expect_err(text));
        assert!(error.contains(key) && error.contains("ferrobase.toml"), "{text}: {error}");
        assert!(!error.contains("mk-77"), "{text}: {error}");
    }
    // The twin: a loopback host with `none` resolves, with port 587.
    let mail = resolve("[mail.smtp]\nhost = \"127.0.0.1\"\nsecurity = \"none\"\n").unwrap();
    assert_eq!((mail.port, mail.security), (587, ferrobase_mail::smtp::Security::None));
    let mail = resolve("[mail.smtp]\nhost = \"::1\"\nsecurity = \"none\"\n").unwrap();
    assert_eq!(mail.host.as_deref(), Some("::1"));
    // A secret in the file stops the check with the 1c refusal and not the value.
    let start = config(dir.path(), "[mail.smtp]\npassword = \"mk-77\"\n");
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let error = format!("{:#}", serve_settings::check(&layers, &registry).unwrap_err());
    assert!(error.contains("mail.smtp.password") && error.contains("FERROBASE_MAIL_SMTP_PASSWORD"), "{error}");
    assert!(error.contains("ferrobase config secret set") && !error.contains("mk-77"), "{error}");
    // A list of one for a key of one value is refused, with the key and the file.
    let error = format!("{:#}", resolve("[mail]\nreplyTo = [\"mk-77@b.example\"]\n").unwrap_err());
    assert!(error.contains("mail.replyTo") && error.contains("ferrobase.toml") && error.contains("list"), "{error}");
    // The password in `--set` is refused with no value.
    let mut start = config(dir.path(), "");
    start.set = vec![("mail.smtp.password".into(), "mk-77".into())];
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let error = format!("{:#}", serve_settings::check(&layers, &registry).unwrap_err());
    assert!(error.contains("mail.smtp.password") && !error.contains("mk-77"), "{error}");
    // The twin: a plain IPv6 literal and a name with hyphens are accepted.
    assert!(resolve("[mail.smtp]\nhost = \"2001:db8::1\"\n").is_ok());
    assert!(resolve("[mail.smtp]\nhost = \"smtp-1.a.example\"\n").is_ok());
    // `dev` does not stop for the env name of a key of mail.
    let dev = serve_settings::dev_registry().unwrap();
    let start = AuthStart { no_config: true, ..Default::default() };
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.env = ferrobase_config::EnvValues::new([("FERROBASE_MAIL_SMTP_HOST".to_string(), "x".to_string())].into(), Default::default());
    serve_settings::check(&layers, &dev).unwrap();
}

/// `smtp_config` is an error for `capture`.
#[test]
fn s10_smtp_config_refuses_capture() {
    let error = ferrobase::mail_settings::MailSettings::default().smtp_config("a.example").unwrap_err();
    assert!(error.to_string().contains("capture"), "{error}");
}

#[test]
fn s8_the_keys_of_files() {
    let dir = ferrobase_testlog::private_tempdir();
    let start = config(dir.path(), "[files]\nmaxUploadMb = 5\nuploadsPerUser = 2\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.check(&registry).unwrap();
    let files = ferrobase::file_settings::FileSettings::resolve(&layers, &registry).unwrap();
    assert_eq!(files.max_upload_mb, 5);
    assert_eq!(files.uploads_per_user, 2);
    assert_eq!((files.url_minutes, files.unattached_hours, files.uploads), (60, 24, 64));
    assert_eq!(files.limits().max_upload_bytes, 5 * 1024 * 1024);
    let wrong = config(dir.path(), "[files]\nuploads = 4\nuploadsPerUser = 8\n");
    let layers = serve_settings::layers(dir.path(), None, None, &wrong).unwrap();
    let error = format!("{:#}", ferrobase::file_settings::FileSettings::resolve(&layers, &registry).unwrap_err());
    assert!(error.contains("files.uploadsPerUser") && error.contains("ferrobase.toml"), "{error}");
}

/// The default of `files.uploadsPerUser` is 8 and never over `files.uploads`.
#[test]
fn s8_the_default_per_user_is_never_over_uploads() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        ferrobase::file_settings::FileSettings::resolve(&layers, &registry).unwrap()
    };
    let small = resolve("[files]\nuploads = 4\n");
    assert_eq!((small.uploads, small.uploads_per_user), (4, 4));
    let large = resolve("[files]\nuploads = 100\n");
    assert_eq!((large.uploads, large.uploads_per_user), (100, 8));
}

/// Each key of `files` refuses 0, a value over its largest and a text that is no whole number, and names key and file.
#[test]
fn s8_each_key_of_files_refuses_a_value_out_of_its_range() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let largest =
        [("maxUploadMb", 102_400_u64), ("urlMinutes", 10_080), ("unattachedHours", 8_760), ("uploads", 4_096), ("uploadsPerUser", 64)];
    for (key, max) in largest {
        let wrong = [("0".to_string()), (max + 1).to_string(), "\"ten\"".to_string(), "1.5".to_string()];
        for value in wrong {
            // `uploadsPerUser` is held to `uploads`, so its largest is the default of `uploads`.
            let start = config(dir.path(), &format!("[files]\n{key} = {value}\n"));
            // A value that the file reader refuses (not a finite float) stops the layers, the others stop the key.
            let error = match serve_settings::layers(dir.path(), None, None, &start) {
                Err(error) => format!("{error:#}"),
                Ok(layers) => {
                    let error = ferrobase::file_settings::FileSettings::resolve(&layers, &registry).err();
                    format!("{:#}", error.unwrap_or_else(|| panic!("files.{key} = {value} was accepted")))
                }
            };
            assert!(error.contains(&format!("files.{key}")) && error.contains("ferrobase.toml"), "{key} = {value}: {error}");
        }
        let start = config(dir.path(), &format!("[files]\n{key} = {max}\n"));
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        assert!(ferrobase::file_settings::FileSettings::resolve(&layers, &registry).is_ok(), "the twin: files.{key} = {max}");
    }
}

/// `rpc.maxInFlight` is a key of `serve`: its default is 16, the flag wins over the file, and a value out of 1 to 1000 (or no
/// whole number) is refused with the key and the file. The twins are the ends of the range.
#[test]
fn s15_rpc_max_in_flight_is_a_key_with_a_range() {
    let dir = ferrobase_testlog::private_tempdir();
    // The umask of the Linux build machine is 002: a data directory must be private.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str, given: &ServeGiven| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        serve_settings::resolve(given, &layers, &registry).map(|values| values.max_calls_in_flight)
    };
    assert!(registry.spec("rpc.maxInFlight").is_some());
    assert_eq!(resolve("", &ServeGiven::default()).unwrap(), 16);
    assert_eq!(resolve("[rpc]\nmaxInFlight = 40\n", &ServeGiven::default()).unwrap(), 40);
    assert_eq!(resolve("[rpc]\nmaxInFlight = 40\n", &ServeGiven { rpc_max_in_flight: Some(2), ..ServeGiven::default() }).unwrap(), 2);
    for ends in [1, 1000] {
        assert_eq!(resolve(&format!("[rpc]\nmaxInFlight = {ends}\n"), &ServeGiven::default()).unwrap(), ends);
    }
    for wrong in ["0", "1001", "\"ten\"", "1.5"] {
        let start = config(dir.path(), &format!("[rpc]\nmaxInFlight = {wrong}\n"));
        let error = match serve_settings::layers(dir.path(), None, None, &start) {
            Err(error) => format!("{error:#}"),
            Ok(layers) => {
                let error = serve_settings::resolve(&ServeGiven::default(), &layers, &registry).err();
                format!("{:#}", error.unwrap_or_else(|| panic!("rpc.maxInFlight = {wrong} was accepted")))
            }
        };
        assert!(error.contains("rpc.maxInFlight") && error.contains("ferrobase.toml"), "{wrong}: {error}");
    }
}

/// The four keys `channels.*` (spec 2d section 19): each has its default, the file sets it, the flag wins over the file,
/// the ends of its range pass, and a value out of the range is refused with the key and the file. A `--set` of a key whose
/// flag is given is refused, and `dev` ignores the env names.
#[test]
fn s16_the_channel_keys_have_a_range() {
    use ferrobase::channel_settings::{ChannelFlags, ChannelSettings};
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str, given: &ServeGiven| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        serve_settings::resolve(given, &layers, &registry).map(|values| values.channels)
    };
    let defaults = resolve("", &ServeGiven::default()).unwrap();
    assert_eq!(defaults, ChannelSettings { max_subscriptions: 64, max_message_bytes: 16_384, publish_per_second: 10, queue_messages: 256 });
    let pick = |settings: &ChannelSettings, key: &str| -> u64 {
        let value = match key {
            "maxSubscriptions" => settings.max_subscriptions,
            "maxMessageBytes" => settings.max_message_bytes,
            "publishPerSecond" => usize::try_from(settings.publish_per_second).unwrap(),
            _ => settings.queue_messages,
        };
        u64::try_from(value).unwrap()
    };
    let flag_of = |key: &str, value: u32| -> ChannelFlags {
        match key {
            "maxSubscriptions" => ChannelFlags { channels_max_subscriptions: Some(value), ..ChannelFlags::default() },
            "maxMessageBytes" => ChannelFlags { channels_max_message_bytes: Some(value), ..ChannelFlags::default() },
            "publishPerSecond" => ChannelFlags { channels_publish_per_second: Some(value), ..ChannelFlags::default() },
            _ => ChannelFlags { channels_queue_messages: Some(value), ..ChannelFlags::default() },
        }
    };
    let ranges = [("maxSubscriptions", 1_000), ("maxMessageBytes", 65_536), ("publishPerSecond", 50), ("queueMessages", 65_536)];
    for (key, max) in ranges {
        assert!(registry.spec(&format!("channels.{key}")).is_some(), "{key}");
        let file = format!("[channels]\n{key} = 3\n");
        assert_eq!(pick(&resolve(&file, &ServeGiven::default()).unwrap(), key), 3, "{key}: the file sets it");
        let given = ServeGiven { channels: flag_of(key, 2), ..ServeGiven::default() };
        assert_eq!(pick(&resolve(&file, &given).unwrap(), key), 2, "{key}: the flag wins");
        for ends in [1, max] {
            assert_eq!(pick(&resolve(&format!("[channels]\n{key} = {ends}\n"), &ServeGiven::default()).unwrap(), key), ends, "{key}");
        }
        for wrong in ["0".to_string(), (max + 1).to_string(), "\"ten\"".to_string()] {
            let start = config(dir.path(), &format!("[channels]\n{key} = {wrong}\n"));
            let error = match serve_settings::layers(dir.path(), None, None, &start) {
                Err(error) => format!("{error:#}"),
                Ok(layers) => {
                    let error = serve_settings::resolve(&ServeGiven::default(), &layers, &registry).err();
                    format!("{:#}", error.unwrap_or_else(|| panic!("channels.{key} = {wrong} was accepted")))
                }
            };
            assert!(error.contains(&format!("channels.{key}")) && error.contains("ferrobase.toml"), "{key} = {wrong}: {error}");
        }
        let doubled = ServeGiven { channels: flag_of(key, 2), ..ServeGiven::default() };
        let set = vec![(format!("channels.{key}"), "4".to_string())];
        let message = serve_settings::refuse_doubled(&doubled, &ferrobase::ServerCodeFlags::default(), &set).err().unwrap().to_string();
        assert!(message.contains(&format!("channels.{key}")) && message.contains("--channels-"), "{message}");
        serve_settings::refuse_doubled(&ServeGiven::default(), &ferrobase::ServerCodeFlags::default(), &set).unwrap();
    }
    let dev = serve_settings::dev_registry().unwrap();
    for spec in ferrobase::channel_settings::KEYS {
        assert!(dev.spec(spec.key).is_none(), "{} is not a key of dev", spec.key);
    }
}

/// S2: each `convert.*` key is refused at one step outside its range (the message names the key and the file) and
/// taken at both ends; a value that is no whole number is refused; a flag wins over the file.
#[test]
fn a_value_out_of_range_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let registry = serve_settings::registry().unwrap();
    let resolve = |text: &str, given: &ServeGiven| -> anyhow::Result<ferrobase_convert::service::ConvertSettings> {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start)?;
        serve_settings::resolve(given, &layers, &registry).map(|values| values.convert)
    };
    let defaults = ferrobase_convert::service::ConvertSettings::default();
    assert_eq!(resolve("", &ServeGiven::default()).unwrap(), defaults);
    // key, lowest, highest.
    let ranges = [
        ("workers", 1, 64),
        ("waitMs", 0, 600_000),
        ("memoryMb", 64, 65_536),
        ("cpuMs", 1_000, 3_600_000),
        ("timeoutMs", 1_000, 3_600_000),
    ];
    let value_of = |key: &str, settings: &ferrobase_convert::service::ConvertSettings| -> u64 {
        match key {
            "workers" => u64::try_from(settings.workers).unwrap(),
            "waitMs" => u64::try_from(settings.wait.as_millis()).unwrap(),
            "memoryMb" => settings.memory_mb,
            "cpuMs" => settings.cpu_ms,
            _ => u64::try_from(settings.timeout.as_millis()).unwrap(),
        }
    };
    for (key, low, high) in ranges {
        for ends in [low, high] {
            let settings = resolve(&format!("[convert]\n{key} = {ends}\n"), &ServeGiven::default()).unwrap();
            assert_eq!(value_of(key, &settings), ends, "the twin: convert.{key} = {ends}");
        }
        // `low - 1` is below zero for a key that starts at 0: only the end above is outside then.
        let outside = low.checked_sub(1).into_iter().chain([high + 1]);
        for wrong in outside.map(|number| number.to_string()).chain(["\"ten\"".to_string(), "1.5".to_string()]) {
            let error = resolve(&format!("[convert]\n{key} = {wrong}\n"), &ServeGiven::default())
                .err()
                .unwrap_or_else(|| panic!("convert.{key} = {wrong} was accepted"));
            let error = format!("{error:#}");
            assert!(error.contains(&format!("convert.{key}")) && error.contains("ferrobase.toml"), "{wrong}: {error}");
        }
    }
    let given = ServeGiven {
        convert: ferrobase::convert_settings::ConvertGiven { workers: Some(3), ..Default::default() },
        ..ServeGiven::default()
    };
    assert_eq!(resolve("[convert]\nworkers = 9\n", &given).unwrap().workers, 3);
}

/// A `FERROBASE_FILES_*` env name sets its key (and wins over the file), and `dev` ignores that name.
#[test]
fn s8_an_env_name_sets_a_key_of_files_and_dev_ignores_it() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let start = config(dir.path(), "[files]\nmaxUploadMb = 5\n");
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let name = ferrobase_config::Registry::env_name("files.maxUploadMb");
    assert_eq!(name, "FERROBASE_FILES_MAX_UPLOAD_MB");
    layers.env = ferrobase_config::EnvValues::new([(name.clone(), "7".to_string())].into(), Default::default());
    layers.check(&registry).unwrap();
    assert_eq!(ferrobase::file_settings::FileSettings::resolve(&layers, &registry).unwrap().max_upload_mb, 7);

    let dev = serve_settings::dev_registry().unwrap();
    let start = AuthStart { no_config: true, ..Default::default() };
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.env = ferrobase_config::EnvValues::new([(name, "7".to_string())].into(), Default::default());
    layers.check(&dev).unwrap();
}

#[test]
fn s4_an_env_typo_of_server_code_stops_and_the_env_wins_over_the_file() {
    let dir = ferrobase_testlog::private_tempdir();
    let start = config(dir.path(), "[serverCode]\nhookDepth = 4\n");
    let registry = serve_settings::registry().unwrap();
    let mut layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.env =
        ferrobase_config::EnvValues::new([("FERROBASE_SERVER_CODE_HOOK_DEPTH".to_string(), "6".to_string())].into(), Default::default());
    layers.check(&registry).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    assert_eq!(flags.settings_with_sources(&filled).unwrap().hook_depth, 6);
    layers.env =
        ferrobase_config::EnvValues::new([("FERROBASE_SERVER_CODE_HOOK_DEPT".to_string(), "6".to_string())].into(), Default::default());
    assert!(layers.check(&registry).err().unwrap().message.contains("FERROBASE_SERVER_CODE_HOOK_DEPT"));
}

/// `writes.drainChunkRows`: 1000 with no value; 0 is refused with the key.
#[test]
fn the_drain_chunk_has_a_default_and_a_minimum() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let settings = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        let mut flags = ferrobase::ServerCodeFlags::default();
        let filled = flags.fill_from(&layers, &registry)?;
        flags.settings_with_sources(&filled)
    };
    assert_eq!(settings("").unwrap().drain_chunk_rows, 1000);
    assert_eq!(settings("[writes]\ndrainChunkRows = 1\n").unwrap().drain_chunk_rows, 1);
    let error = format!("{:#}", settings("[writes]\ndrainChunkRows = 0\n").expect_err("zero rows"));
    assert!(error.contains("writes.drainChunkRows") && error.contains("ferrobase.toml"), "{error}");
}

/// `writes.maxChangeBytes`: 256 MiB with no value; a value under 1 MiB is refused with the key and the minimum.
#[test]
fn the_cap_on_change_bytes_has_a_default_and_a_minimum() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let settings = |text: &str| {
        let start = config(dir.path(), text);
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        let mut flags = ferrobase::ServerCodeFlags::default();
        let filled = flags.fill_from(&layers, &registry).unwrap();
        flags.settings_with_sources(&filled)
    };
    assert_eq!(settings("").unwrap().max_change_bytes, 256 * 1024 * 1024);
    assert_eq!(settings("[writes]\nmaxChangeBytes = 1048576\n").unwrap().max_change_bytes, 1024 * 1024);
    let error = format!("{:#}", settings("[writes]\nmaxChangeBytes = 1048575\n").expect_err("under 1 MiB"));
    assert!(error.contains("writes.maxChangeBytes") && error.contains("1048576") && error.contains("ferrobase.toml"), "{error}");
}

#[test]
fn s6_a_set_flag_is_named_as_set_and_a_named_flag_as_itself() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let load = |start: &AuthStart| {
        let layers = serve_settings::layers(dir.path(), None, None, start).unwrap();
        ferrobase_auth::settings::AuthSettings::load(&layers, &registry).err().unwrap().message
    };
    let named = AuthStart { flags: vec![("http.publicUrl".into(), "nope".into())], ..Default::default() };
    let message = load(&named);
    assert!(message.contains("the flag --public-url"), "{message}");
    let set = AuthStart { set: vec![("http.publicUrl".into(), "nope".into())], ..Default::default() };
    let message = load(&set);
    assert!(message.contains("the flag --set http.publicUrl") && !message.contains("the flag --public-url"), "{message}");
    let both = AuthStart {
        flags: vec![("http.publicUrl".into(), "https://a.example".into())],
        set: vec![("http.publicUrl".into(), "https://b.example".into())],
        ..Default::default()
    };
    let message = load(&both);
    assert!(message.contains("http.publicUrl") && message.contains("more than one time"), "{message}");
}

/// I2: the 1c refusal of a secret (its text) runs through `serve_settings::check`, which `serve` calls first.
#[test]
fn s8_a_secret_in_a_flag_or_the_file_has_the_text_of_a_secret() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let key = "auth.providers.google.clientSecret";
    let marker = "fb-marker-client-secret-7c22";
    let named = AuthStart { flags: vec![(key.into(), marker.into())], ..Default::default() };
    let set = AuthStart { set: vec![(key.into(), marker.into())], ..Default::default() };
    for start in [named, set] {
        let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
        let message = serve_settings::check(&layers, &registry).err().unwrap().to_string();
        assert!(message.contains("is a secret") && message.contains(key) && !message.contains(marker), "{message}");
    }
    let start = config(dir.path(), &format!("[auth.providers.google]\nclientSecret = \"{marker}\"\n"));
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    let message = serve_settings::check(&layers, &registry).err().unwrap().to_string();
    assert!(message.contains("is a secret") && message.contains(key) && message.contains("ferrobase.toml"), "{message}");
    assert!(!message.contains(marker), "{message}");
    // The twin: a layer with no secret passes.
    let clean = AuthStart { no_config: true, ..AuthStart::default() };
    serve_settings::check(&serve_settings::layers(dir.path(), None, None, &clean).unwrap(), &registry).unwrap();
}

/// A `ServerCodeFlags` of the command line `--<flag> 1` for each flag.
/// A value that the flag takes: 1, and a range for the list of `--fetch-allow-cidr`.
fn value_of_flag(flag: &str) -> &'static str {
    if flag == "fetch-allow-cidr" { "10.0.0.0/8" } else { "1" }
}

fn all_flags_given() -> ferrobase::ServerCodeFlags {
    use clap::{Args as _, FromArgMatches as _};
    let command = ferrobase::ServerCodeFlags::augment_args(clap::Command::new("t"));
    let flags: Vec<String> = command.get_arguments().filter_map(|arg| arg.get_long().map(str::to_string)).collect();
    let mut args = vec!["t".to_string()];
    for flag in flags {
        args.push(format!("--{flag}"));
        args.push(value_of_flag(&flag).to_string());
    }
    let matches = command.try_get_matches_from(args).unwrap();
    ferrobase::ServerCodeFlags::from_arg_matches(&matches).unwrap()
}

/// I3 (ruling 40): a named flag and `--set` of the same key are refused, for a flag of serve and one of server code.
#[test]
fn s9_a_named_flag_and_set_of_one_key_are_refused() {
    let set = |key: &str| vec![(key.to_string(), "10".to_string())];
    let none = ferrobase::ServerCodeFlags::default();
    let given = ServeGiven { port: Some(9), ..ServeGiven::default() };
    let message = serve_settings::refuse_doubled(&given, &none, &set("http.port")).err().unwrap().to_string();
    assert!(message.contains("http.port") && message.contains("--port") && message.contains("more than one time"), "{message}");
    let code = ferrobase::ServerCodeFlags { write_runtimes: Some(3), ..Default::default() };
    let message =
        serve_settings::refuse_doubled(&ServeGiven::default(), &code, &set("serverCode.writeRuntimes")).err().unwrap().to_string();
    assert!(message.contains("serverCode.writeRuntimes") && message.contains("--write-runtimes"), "{message}");
    // The twins: a `--set` with no flag of its key, and a flag with no `--set`.
    serve_settings::refuse_doubled(&given, &code, &set("sync.maxConnections")).unwrap();
    serve_settings::refuse_doubled(&given, &code, &[]).unwrap();
    let origin = ServeGiven { allow_origin: vec!["https://a.example".into()], ..ServeGiven::default() };
    assert!(serve_settings::refuse_doubled(&origin, &none, &set("http.allowOrigin")).is_err(), "a list key is counted too");
    // Each flag of server code is counted.
    let all = all_flags_given();
    for spec in ferrobase::ServerCodeSettings::KEYS {
        assert!(serve_settings::refuse_doubled(&ServeGiven::default(), &all, &set(spec.key)).is_err(), "{}", spec.key);
    }
}

/// Minor 6: each key of the `fill!` lines is in `KEYS`, and the layers fill its flag; `given_keys` has the same keys.
#[test]
fn s10_each_server_code_key_is_filled_and_counted() {
    let registry = serve_settings::registry().unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let names = ferrobase::ServerCodeSettings::flag_names();
    for spec in ferrobase::ServerCodeSettings::KEYS {
        let mut layers = serve_settings::layers(dir.path(), None, None, &AuthStart::default()).unwrap();
        let env = ferrobase_auth::settings::AuthSettings::env_name(spec.key);
        let value = if spec.repeat { "10.0.0.0/8" } else { "1" };
        layers.env = ferrobase_config::EnvValues::new([(env, value.to_string())].into(), Default::default());
        let mut flags = ferrobase::ServerCodeFlags::default();
        let filled = flags.fill_from(&layers, &registry).unwrap();
        assert_eq!(filled.0.keys().copied().collect::<Vec<_>>(), [names[spec.key].as_str()], "{}", spec.key);
        assert_eq!(flags.given_keys(), [spec.key], "{}", spec.key);
    }
    let mut keys = all_flags_given().given_keys();
    keys.sort_unstable();
    let mut expected: Vec<&str> = ferrobase::ServerCodeSettings::KEYS.iter().map(|spec| spec.key).collect();
    expected.sort_unstable();
    assert_eq!(keys, expected);
}

/// I1 (ruling 12): `dev` reads no file, and refuses a `--set` of a key that it does not use.
#[test]
fn s11_dev_reads_no_configuration_file_and_refuses_the_keys_of_serve() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut start = config(dir.path(), "[http]\nport = 9001\n");
    assert!(serve_settings::layers(dir.path(), None, None, &start).unwrap().file.is_some(), "the twin: serve finds the file");
    start.no_config = true;
    assert!(serve_settings::layers(dir.path(), None, None, &start).unwrap().file.is_none());
    start.config = Some(dir.path().join("ferrobase.toml"));
    assert!(serve_settings::layers(dir.path(), None, None, &start).unwrap().file.is_none(), "also with a given path");
    let registry = serve_settings::dev_registry().unwrap();
    let set = AuthStart { set: vec![("sync.maxConnections".into(), "5".into())], no_config: true, ..Default::default() };
    let layers = serve_settings::layers(dir.path(), None, None, &set).unwrap();
    let message = layers.check(&registry).err().unwrap().message;
    assert!(message.contains("sync.maxConnections"), "{message}");
    let auth = AuthStart { set: vec![("auth.otp.enabled".into(), "true".into())], no_config: true, ..Default::default() };
    serve_settings::layers(dir.path(), None, None, &auth).unwrap().check(&registry).unwrap();
}

/// Final review M1: `dev` starts when the env names of the keys of `serve` are set (a shell that is set up for `serve`),
/// and it still stops for a name of a section that is no key at all.
#[test]
fn s12_dev_ignores_the_env_names_of_the_keys_of_serve() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::dev_registry().unwrap();
    let write_env = |text: &str| {
        let path = dir.path().join(".env");
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    let start = AuthStart { no_config: true, ..Default::default() };
    let serve_only: Vec<&str> = serve_settings::SERVE_KEYS
        .iter()
        .chain(ferrobase::ServerCodeSettings::KEYS)
        .map(|spec| spec.key)
        .filter(|key| registry.spec(key).is_none())
        .collect();
    assert!(serve_only.contains(&"http.port") && serve_only.contains(&"sync.maxConnections"), "{serve_only:?}");
    let names: String = serve_only.iter().map(|key| format!("{}=1\n", ferrobase_config::Registry::env_name(key))).collect();
    write_env(&names);
    serve_settings::layers(dir.path(), None, None, &start).unwrap().check(&registry).unwrap();
    // The twin: a name of the section `http` that is no key stops.
    write_env("FERROBASE_HTTP_NOT_A_KEY=1\n");
    let message = serve_settings::layers(dir.path(), None, None, &start).unwrap().check(&registry).err().unwrap().message;
    assert!(message.contains("FERROBASE_HTTP_NOT_A_KEY"), "{message}");
}

#[test]
fn s7_each_flag_of_server_code_is_a_key() {
    use clap::Args as _;
    let command = ferrobase::ServerCodeFlags::augment_args(clap::Command::new("t"));
    let flags: Vec<String> = command.get_arguments().filter_map(|arg| arg.get_long().map(str::to_string)).collect();
    assert!(!flags.is_empty());
    let registry = serve_settings::registry().unwrap();
    let dir = ferrobase_testlog::private_tempdir();
    let layers = serve_settings::layers(dir.path(), None, None, &AuthStart::default()).unwrap();
    for flag in &flags {
        assert!(layers.flag_names.values().any(|named| named == &format!("--{flag}")), "--{flag} has no key");
    }
    for spec in ferrobase::ServerCodeSettings::KEYS {
        assert!(registry.spec(spec.key).is_some());
        assert!(
            layers.flag_names.get(spec.key).is_some_and(|named| flags.iter().any(|flag| named == &format!("--{flag}"))),
            "{} has no flag",
            spec.key
        );
    }
}

/// The keys of routes and of `fetch` reach the settings of server code from the configuration file; the flag wins, and
/// a range that opens every address is refused as it is for the flag.
#[test]
fn s13_the_routes_and_fetch_keys_of_the_file_reach_the_server_code_settings() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let text = "[serverCode]\nmigrationStepLimitMs = 1234\n[routes]\ncalls = 7\nwaitMs = 250\nbodyLimitMb = 3\n\
                [fetch]\nallowCidr = [\"10.0.0.0/8\", \"192.168.1.0/24\"]\ncalls = 2\n";
    let layers = serve_settings::layers(dir.path(), None, None, &config(dir.path(), text)).unwrap();
    serve_settings::check(&layers, &registry).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let code = flags.settings_with_sources(&filled).unwrap();
    assert_eq!(code.migration_step_limit, std::time::Duration::from_millis(1234));
    assert_eq!((code.route_calls, code.route_wait, code.route_body_limit_mb), (7, std::time::Duration::from_millis(250), 3));
    assert_eq!(code.fetch_calls, 2);
    let ranges: Vec<String> = code.fetch_allow_cidr.iter().map(ToString::to_string).collect();
    assert_eq!(ranges, ["10.0.0.0/8", "192.168.1.0/24"]);
    // The twin: a flag wins over the file.
    let mut flags = ferrobase::ServerCodeFlags::default();
    flags.routes.route_calls = Some(9);
    flags.routes.fetch_allow_cidr = vec!["172.16.0.0/12".parse().unwrap()];
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let code = flags.settings_with_sources(&filled).unwrap();
    assert_eq!(code.route_calls, 9);
    assert_eq!(code.fetch_allow_cidr.iter().map(ToString::to_string).collect::<Vec<_>>(), ["172.16.0.0/12"]);
    // A range of every address and a value above the largest value stop, with the key and the file.
    let open = config(dir.path(), "[fetch]\nallowCidr = [\"0.0.0.0/0\"]\n");
    let layers = serve_settings::layers(dir.path(), None, None, &open).unwrap();
    let error = format!("{:#}", ferrobase::ServerCodeFlags::default().fill_from(&layers, &registry).err().unwrap());
    assert!(error.contains("fetch.allowCidr") && error.contains("ferrobase.toml"), "{error}");
    let high = config(dir.path(), "[routes]\nwaitMs = 600000\n");
    let layers = serve_settings::layers(dir.path(), None, None, &high).unwrap();
    let mut flags = ferrobase::ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, &registry).unwrap();
    let error = format!("{:#}", flags.settings_with_sources(&filled).err().unwrap());
    assert!(error.contains("--route-wait-ms") && error.contains("largest"), "{error}");
}

/// A start with `--set` of each pair of `set`, with no configuration file.
fn set_start(set: &[(&str, &str)]) -> AuthStart {
    AuthStart {
        flags: vec![("http.publicUrl".into(), "https://a.example".into())],
        set: set.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect(),
        no_config: true,
        ..Default::default()
    }
}

/// Mail-1b ruling R38: the default port is a value of the given flags. With `default_port` 0 (the test server), a
/// `--set http.port` value is the port, and no value gives 0. The twin: with no default (`serve`), no value gives 8080.
/// Nothing binds a port.
#[test]
fn s18_the_default_port_is_given_by_the_caller() {
    let dir = ferrobase_testlog::private_tempdir();
    let registry = serve_settings::registry().unwrap();
    let test_server = ServeGiven { default_port: Some(0), ..ServeGiven::default() };
    let port = |given: &ServeGiven, set: &[(&str, &str)]| {
        let layers = serve_settings::layers(dir.path(), None, None, &set_start(set)).unwrap();
        serve_settings::resolve(given, &layers, &registry).unwrap().port
    };
    assert_eq!(port(&test_server, &[("http.port", "40000")]), 40000, "a value of http.port is the port");
    assert_eq!(port(&test_server, &[]), 0, "no value: the default of the test server");
    assert_eq!(port(&ServeGiven::default(), &[]), 8080, "the twin: no value, the default of serve");
    let flag = ServeGiven { port: Some(9100), ..test_server };
    assert_eq!(port(&flag, &[]), 9100, "a flag wins over the default");
}

/// Mail-1b ruling R38: the check of the TLS ports compares with the port that the server binds. With `default_port` 0
/// and no value of `http.port`, `tls.port = 8080` is not refused. The twin: with the default of `serve` (8080), the same
/// layers are refused for `tls.port`.
#[test]
fn s19_the_tls_port_check_sees_the_default_port() {
    let (data, app) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let read = |given: &ServeGiven| {
        let start = set_start(&[("tls.mode", "acme"), ("tls.port", "8080")]);
        let paths = (data.path(), app.path(), None);
        serve_settings::read(
            given,
            ferrobase::ServerCodeFlags::default(),
            start,
            paths,
            serve_settings::registry().unwrap(),
            Default::default(),
        )
    };
    let test_server = read(&ServeGiven { default_port: Some(0), ..ServeGiven::default() });
    assert_eq!(test_server.as_ref().map(|read| read.port).map_err(|error| format!("{error:#}")), Ok(0), "the test server");
    let serve = format!("{:#}", read(&ServeGiven::default()).err().expect("serve refuses tls.port = http.port"));
    assert!(serve.contains("tls.port") && serve.contains("http.port"), "{serve}");
}
