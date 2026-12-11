//! The start-time settings (spec section 24): five sources in order, the names in the environment, the defaults, the
//! bounds, the refusal of secrets and deployment values in `package.json`, and the rules of the `.env` file.
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Path};

use ferrobase_auth::{
    envfile,
    secrets::EnvValues,
    settings::{AuthSettings, SignInWith, Sources},
};
use serde_json::{Value, json};

const PUBLIC: &str = "https://app.example.test";

fn flags(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect()
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect()
}

/// Sources with the public URL as a flag, and the given others.
fn sources(more_flags: &[(&str, &str)], process: &[(&str, &str)], file: &[(&str, &str)], package_json: Value) -> Sources {
    let mut all = flags(&[("http.publicUrl", PUBLIC)]);
    all.extend(flags(more_flags));
    Sources { flags: all, env: EnvValues::new(map(process), map(file)), package_json }
}

fn load(sources: &Sources) -> AuthSettings {
    AuthSettings::load(sources).unwrap_or_else(|error| panic!("the settings do not load: {}", error.message))
}

fn refused(sources: &Sources) -> String {
    match AuthSettings::load(sources) {
        Ok(_) => panic!("the settings were taken"),
        Err(error) => error.message,
    }
}

fn package(auth: Value) -> Value {
    json!({ "name": "app", "ferrobase": { "auth": auth } })
}

#[test]
fn settings_precedence() {
    let key = "auth.passwordMinLength";
    let env = "FERROBASE_AUTH_PASSWORD_MIN_LENGTH";
    let pkg = package(json!({ "passwordMinLength": 17 }));
    let all = sources(&[(key, "20")], &[(env, "19")], &[(env, "18")], pkg.clone());
    assert_eq!(load(&all).password_min_length, 20, "the flag wins");
    let no_flag = sources(&[], &[(env, "19")], &[(env, "18")], pkg.clone());
    assert_eq!(load(&no_flag).password_min_length, 19, "the process env wins over the .env file");
    let no_process = sources(&[], &[], &[(env, "18")], pkg.clone());
    assert_eq!(load(&no_process).password_min_length, 18, "the .env file wins over package.json");
    let only_package = sources(&[], &[], &[], pkg);
    assert_eq!(load(&only_package).password_min_length, 17, "package.json wins over the default");
    assert_eq!(load(&sources(&[], &[], &[], Value::Null)).password_min_length, 12, "the default");
    // A list from each source.
    let roles = sources(&[], &[("FERROBASE_AUTH_ROLES", "owner, admin,member")], &[], package(json!({ "roles": ["x"] })));
    assert_eq!(load(&roles).roles, ["owner", "admin", "member"]);
    assert_eq!(load(&sources(&[], &[], &[], package(json!({ "roles": ["owner", "member"] })))).roles, ["owner", "member"]);
    // The public URL from the environment, when no flag gives it.
    let from_env = Sources {
        flags: Vec::new(),
        env: EnvValues::new(map(&[("FERROBASE_HTTP_PUBLIC_URL", "https://env.example.test")]), BTreeMap::new()),
        package_json: Value::Null,
    };
    assert_eq!(load(&from_env).public_url.as_str(), "https://env.example.test/");
}

#[test]
fn the_public_url_is_required_and_is_an_origin() {
    let none = Sources { flags: Vec::new(), env: EnvValues::default(), package_json: Value::Null };
    let message = refused(&none);
    assert!(message.contains("--public-url") && message.contains("FERROBASE_HTTP_PUBLIC_URL"), "{message}");
    for bad in [
        "app.example.test",
        "ftp://app.example.test",
        "https://app.example.test/base",
        "https://app.example.test/?q=1",
        "https://u@app.example.test",
    ] {
        let sources = Sources { flags: flags(&[("http.publicUrl", bad)]), env: EnvValues::default(), package_json: Value::Null };
        let message = refused(&sources);
        assert!(message.contains("http.publicUrl") && message.contains("--public-url"), "{bad}: {message}");
    }
    for good in ["https://app.example.test", "https://app.example.test/", "http://localhost:4200", "https://app.example.test:8443"] {
        let sources = Sources { flags: flags(&[("http.publicUrl", good)]), env: EnvValues::default(), package_json: Value::Null };
        load(&sources);
    }
    let settings = load(&sources(&[], &[], &[], Value::Null));
    assert_eq!(settings.public_origin(), "https://app.example.test");
    assert_eq!(settings.issuer_name, "app.example.test", "the issuer name defaults to the host of the public URL");
}

#[test]
fn settings_env_names() {
    let expected = [
        ("http.publicUrl", "FERROBASE_HTTP_PUBLIC_URL"),
        ("http.trustedProxy", "FERROBASE_HTTP_TRUSTED_PROXY"),
        ("auth.signInWith", "FERROBASE_AUTH_SIGN_IN_WITH"),
        ("auth.roles", "FERROBASE_AUTH_ROLES"),
        ("auth.managerRoles", "FERROBASE_AUTH_MANAGER_ROLES"),
        ("auth.firstRole", "FERROBASE_AUTH_FIRST_ROLE"),
        ("auth.apiTokenPrefix", "FERROBASE_AUTH_API_TOKEN_PREFIX"),
        ("auth.issuerName", "FERROBASE_AUTH_ISSUER_NAME"),
        ("auth.urls.reset", "FERROBASE_AUTH_URLS_RESET"),
        ("auth.urls.verify", "FERROBASE_AUTH_URLS_VERIFY"),
        ("auth.urls.emailChange", "FERROBASE_AUTH_URLS_EMAIL_CHANGE"),
        ("auth.urls.invite", "FERROBASE_AUTH_URLS_INVITE"),
        ("auth.urls.setup", "FERROBASE_AUTH_URLS_SETUP"),
        ("auth.urls.oauthReturn", "FERROBASE_AUTH_URLS_OAUTH_RETURN"),
        ("auth.urls.oauthReturnNative", "FERROBASE_AUTH_URLS_OAUTH_RETURN_NATIVE"),
        ("auth.accessTokenSeconds", "FERROBASE_AUTH_ACCESS_TOKEN_SECONDS"),
        ("auth.refreshGraceSeconds", "FERROBASE_AUTH_REFRESH_GRACE_SECONDS"),
        ("auth.sessionIdleDays", "FERROBASE_AUTH_SESSION_IDLE_DAYS"),
        ("auth.sessionMaxDays", "FERROBASE_AUTH_SESSION_MAX_DAYS"),
        ("auth.sessionKeepDays", "FERROBASE_AUTH_SESSION_KEEP_DAYS"),
        ("auth.eventKeepDays", "FERROBASE_AUTH_EVENT_KEEP_DAYS"),
        ("auth.passwordMinLength", "FERROBASE_AUTH_PASSWORD_MIN_LENGTH"),
        ("auth.argon2.memoryKiB", "FERROBASE_AUTH_ARGON2_MEMORY_KIB"),
        ("auth.argon2.iterations", "FERROBASE_AUTH_ARGON2_ITERATIONS"),
        ("auth.argon2.lanes", "FERROBASE_AUTH_ARGON2_LANES"),
        ("auth.hashConcurrency", "FERROBASE_AUTH_HASH_CONCURRENCY"),
        ("auth.throttle.accountFailures", "FERROBASE_AUTH_THROTTLE_ACCOUNT_FAILURES"),
        ("auth.throttle.addressFailures", "FERROBASE_AUTH_THROTTLE_ADDRESS_FAILURES"),
        ("auth.throttle.windowMinutes", "FERROBASE_AUTH_THROTTLE_WINDOW_MINUTES"),
        ("auth.throttle.mailsPerHour", "FERROBASE_AUTH_THROTTLE_MAILS_PER_HOUR"),
        ("auth.resetMinutes", "FERROBASE_AUTH_RESET_MINUTES"),
        ("auth.verifyHours", "FERROBASE_AUTH_VERIFY_HOURS"),
        ("auth.emailChangeMinutes", "FERROBASE_AUTH_EMAIL_CHANGE_MINUTES"),
        ("auth.inviteDays", "FERROBASE_AUTH_INVITE_DAYS"),
        ("auth.otp.enabled", "FERROBASE_AUTH_OTP_ENABLED"),
        ("auth.otp.minutes", "FERROBASE_AUTH_OTP_MINUTES"),
        ("auth.mfa.verifyMinutes", "FERROBASE_AUTH_MFA_VERIFY_MINUTES"),
        ("auth.mfa.enrolMinutes", "FERROBASE_AUTH_MFA_ENROL_MINUTES"),
        ("auth.stepUpMinutes", "FERROBASE_AUTH_STEP_UP_MINUTES"),
        ("auth.impersonation.minutes", "FERROBASE_AUTH_IMPERSONATION_MINUTES"),
        ("auth.impersonation.notice", "FERROBASE_AUTH_IMPERSONATION_NOTICE"),
        ("auth.apiTokens.defaultDays", "FERROBASE_AUTH_API_TOKENS_DEFAULT_DAYS"),
        ("auth.apiTokens.maxPerUser", "FERROBASE_AUTH_API_TOKENS_MAX_PER_USER"),
        ("http.csp", "FERROBASE_HTTP_CSP"),
    ];
    assert_eq!(expected.len(), 44);
    let keys: Vec<&str> = AuthSettings::KEYS.iter().map(|key| key.key).collect();
    assert_eq!(keys, expected.iter().map(|(key, _)| *key).collect::<Vec<_>>());
    for (key, name) in expected {
        assert_eq!(AuthSettings::env_name(key), name);
    }
    // An unknown name of the two sections stops the load and is named, from each env source.
    for name in ["FERROBASE_AUTH_X", "FERROBASE_HTTP_X"] {
        for source in [sources(&[], &[(name, "1")], &[], Value::Null), sources(&[], &[], &[(name, "1")], Value::Null)] {
            let message = refused(&source);
            assert!(message.contains(name), "{message}");
        }
    }
    // The positive control: a provider secret and a name of another section are not settings and stop nothing.
    load(&sources(&[], &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", "s"), ("FERROBASE_OTHER", "1")], &[], Value::Null));
}

#[test]
fn settings_defaults() {
    // The row of spec 24.3, the key and its default.
    let rows: [(u32, &str, &str); 44] = [
        (1, "http.publicUrl", ""),
        (2, "http.trustedProxy", ""),
        (4, "auth.signInWith", "email"),
        (5, "auth.roles", "member"),
        (6, "auth.managerRoles", ""),
        (7, "auth.firstRole", ""),
        (8, "auth.apiTokenPrefix", "fb_pat"),
        (9, "auth.issuerName", ""),
        (10, "auth.urls.reset", ""),
        (11, "auth.urls.verify", ""),
        (12, "auth.urls.emailChange", ""),
        (13, "auth.urls.invite", ""),
        (14, "auth.urls.setup", ""),
        (15, "auth.urls.oauthReturn", ""),
        (16, "auth.urls.oauthReturnNative", ""),
        (17, "auth.accessTokenSeconds", "600"),
        (18, "auth.refreshGraceSeconds", "30"),
        (19, "auth.sessionIdleDays", "30"),
        (20, "auth.sessionMaxDays", "180"),
        (21, "auth.sessionKeepDays", "30"),
        (22, "auth.eventKeepDays", "365"),
        (23, "auth.passwordMinLength", "12"),
        (24, "auth.argon2.memoryKiB", "19456"),
        (25, "auth.argon2.iterations", "2"),
        (26, "auth.argon2.lanes", "1"),
        (27, "auth.hashConcurrency", "2"),
        (28, "auth.throttle.accountFailures", "10"),
        (29, "auth.throttle.addressFailures", "30"),
        (30, "auth.throttle.windowMinutes", "15"),
        (31, "auth.throttle.mailsPerHour", "3"),
        (32, "auth.resetMinutes", "30"),
        (33, "auth.verifyHours", "24"),
        (34, "auth.emailChangeMinutes", "30"),
        (35, "auth.inviteDays", "7"),
        (36, "auth.otp.enabled", "false"),
        (37, "auth.otp.minutes", "10"),
        (38, "auth.mfa.verifyMinutes", "5"),
        (39, "auth.mfa.enrolMinutes", "15"),
        (40, "auth.stepUpMinutes", "10"),
        (41, "auth.impersonation.minutes", "60"),
        (42, "auth.impersonation.notice", "true"),
        (43, "auth.apiTokens.defaultDays", "90"),
        (44, "auth.apiTokens.maxPerUser", "50"),
        (45, "http.csp", "{}"),
    ];
    assert_eq!(AuthSettings::KEYS.len(), 44);
    for ((row, key, default), setting) in rows.iter().zip(AuthSettings::KEYS) {
        assert_eq!((setting.key, setting.default), (*key, *default), "row {row}");
        assert_eq!(setting.from_package_json, !key.starts_with("http.") || *key == "http.csp", "row {row}: package.json");
    }
    let s = load(&sources(&[], &[], &[], Value::Null));
    assert!(s.trusted_proxies.is_empty());
    assert_eq!(s.sign_in_with, SignInWith::Email);
    assert_eq!(
        (s.roles.clone(), s.manager_roles.clone(), s.first_role.clone()),
        (vec!["member".to_string()], Vec::new(), "member".to_string())
    );
    assert_eq!((s.api_token_prefix.as_str(), s.issuer_name.as_str()), ("fb_pat", "app.example.test"));
    let urls = &s.urls;
    assert!(
        [&urls.reset, &urls.verify, &urls.email_change, &urls.invite, &urls.setup, &urls.oauth_return, &urls.oauth_return_native]
            .iter()
            .all(|url| url.is_none())
    );
    assert_eq!(
        [s.access_token_seconds, s.refresh_grace_seconds, s.session_idle_days, s.session_max_days, s.session_keep_days, s.event_keep_days],
        [600, 30, 30, 180, 30, 365]
    );
    assert_eq!([s.password_min_length, s.argon2_memory_kib, s.argon2_iterations, s.argon2_lanes, s.hash_concurrency], [12, 19456, 2, 1, 2]);
    assert_eq!(
        [s.throttle_account_failures, s.throttle_address_failures, s.throttle_window_minutes, s.throttle_mails_per_hour],
        [10, 30, 15, 3]
    );
    assert_eq!([s.reset_minutes, s.verify_hours, s.email_change_minutes, s.invite_days], [30, 24, 30, 7]);
    assert!(!s.otp_enabled && s.impersonation_notice);
    assert_eq!([s.otp_minutes, s.mfa_verify_minutes, s.mfa_enrol_minutes, s.step_up_minutes, s.impersonation_minutes], [10, 5, 15, 10, 60]);
    assert_eq!([s.api_tokens_default_days, s.api_tokens_max_per_user], [90, 50]);
    assert!(s.csp.is_empty());
}

#[test]
fn settings_bounds() {
    // Each pair: a value that is refused, then the nearest good value (the positive control).
    let cases: [(&str, &str, &str); 11] = [
        ("auth.passwordMinLength", "7", "8"),
        ("auth.accessTokenSeconds", "59", "60"),
        ("auth.accessTokenSeconds", "3601", "3600"),
        ("auth.refreshGraceSeconds", "121", "120"),
        ("auth.hashConcurrency", "0", "1"),
        ("auth.hashConcurrency", "17", "16"),
        ("auth.otp.minutes", "11", "10"),
        ("auth.impersonation.minutes", "61", "60"),
        ("auth.argon2.memoryKiB", "19455", "19456"),
        ("auth.argon2.iterations", "1", "2"),
        ("auth.urls.reset", "https://app.example.test/reset?t={token}#x", "https://app.example.test/reset#token={token}"),
    ];
    for (key, bad, good) in cases {
        // From a flag: the message names the key and the flag.
        let message = refused(&sources(&[(key, bad)], &[], &[], Value::Null));
        assert!(message.contains(key) && message.contains("--set"), "{key}={bad}: {message}");
        load(&sources(&[(key, good)], &[], &[], Value::Null));
        // From the process env: the message names the variable.
        let name = AuthSettings::env_name(key);
        let message = refused(&sources(&[], &[(&name, bad)], &[], Value::Null));
        assert!(message.contains(key) && message.contains(&name) && message.contains("process"), "{key}={bad}: {message}");
        load(&sources(&[], &[(&name, good)], &[], Value::Null));
    }
    // From package.json: the message names the place in package.json.
    let message = refused(&sources(&[], &[], &[], package(json!({ "otp": { "minutes": 11 } }))));
    assert!(message.contains("auth.otp.minutes") && message.contains("package.json"), "{message}");
    load(&sources(&[], &[], &[], package(json!({ "otp": { "minutes": 10 } }))));
    // A native return template needs a scheme with a period.
    let key = "auth.urls.oauthReturnNative";
    let message = refused(&sources(&[(key, "myapp:/oauth#code={token}")], &[], &[], Value::Null));
    assert!(message.contains(key), "{message}");
    load(&sources(&[(key, "com.example.app:/oauth#code={token}")], &[], &[], Value::Null));
    // A mail template has the origin of the public URL.
    let message = refused(&sources(&[("auth.urls.invite", "https://evil.example.test/i#t={token}")], &[], &[], Value::Null));
    assert!(message.contains("auth.urls.invite"), "{message}");
    load(&sources(&[("auth.urls.invite", "https://app.example.test/i#t={token}")], &[], &[], Value::Null));
    // An unknown key, from --set and from package.json.
    let message = refused(&sources(&[("auth.nope", "1")], &[], &[], Value::Null));
    assert!(message.contains("auth.nope"), "{message}");
    let message = refused(&sources(&[], &[], &[], package(json!({ "nope": 1 }))));
    assert!(message.contains("auth.nope") && message.contains("package.json"), "{message}");
    // The first role must be one of the roles; so must each manager role.
    let message = refused(&sources(&[("auth.roles", "owner,member"), ("auth.firstRole", "admin")], &[], &[], Value::Null));
    assert!(message.contains("auth.firstRole"), "{message}");
    let message = refused(&sources(&[("auth.roles", "owner,member"), ("auth.managerRoles", "admin")], &[], &[], Value::Null));
    assert!(message.contains("auth.managerRoles"), "{message}");
    let settings = load(&sources(
        &[("auth.roles", "owner,admin,member"), ("auth.firstRole", "owner"), ("auth.managerRoles", "owner,admin")],
        &[],
        &[],
        Value::Null,
    ));
    assert_eq!((settings.first_role.as_str(), settings.manager_roles.len()), ("owner", 2));
    assert_eq!((settings.role_rank("owner"), settings.role_rank("member"), settings.role_rank("guest")), (0, 2, 3));
    // A key given two times by flags is refused; a list key takes each.
    let message = refused(&sources(&[("auth.otp.minutes", "5"), ("auth.otp.minutes", "6")], &[], &[], Value::Null));
    assert!(message.contains("auth.otp.minutes"), "{message}");
    let proxies = load(&sources(&[("http.trustedProxy", "10.0.0.0/8"), ("http.trustedProxy", "fd00::/8")], &[], &[], Value::Null));
    assert_eq!(proxies.trusted_proxies.len(), 2);
    let message = refused(&sources(&[("http.trustedProxy", "10.0.0.0/33")], &[], &[], Value::Null));
    assert!(message.contains("--trusted-proxy"), "{message}");
    // The content security policy: no unsafe script source, and no change of the fixed directives.
    for bad in [
        json!({ "script-src": ["'unsafe-inline'"] }),
        json!({ "script-src": ["'unsafe-eval'"] }),
        json!({ "frame-ancestors": ["https://x"] }),
        json!({ "img-src": "x" }),
    ] {
        let message = refused(&sources(&[], &[], &[], json!({ "ferrobase": { "http": { "csp": bad } } })));
        assert!(message.contains("http.csp"), "{message}");
    }
    let csp = load(&sources(&[], &[], &[], json!({ "ferrobase": { "http": { "csp": { "img-src": ["https://images.example.test"] } } } })));
    assert_eq!(csp.csp["img-src"], ["https://images.example.test"]);
}

#[test]
fn secrets_not_in_package_json() {
    let message = refused(&sources(&[], &[], &[], package(json!({ "secretKey": "x" }))));
    assert!(message.contains("secretKey") && message.contains("package.json"), "{message}");
    assert!(!message.contains("\"x\""), "the message holds the secret: {message}");
    let message = refused(&sources(&[("secretKey", "x")], &[], &[], Value::Null));
    assert!(message.contains("secretKey") && message.contains("--set"), "{message}");
    let message = refused(&sources(&[("auth.provider.google.clientSecret", "x")], &[], &[], Value::Null));
    assert!(message.contains("clientSecret"), "{message}");
}

#[test]
fn deployment_values_not_in_package_json() {
    for http in [json!({ "publicUrl": "https://other.example.test" }), json!({ "trustedProxy": ["10.0.0.0/8"] })] {
        let message = refused(&sources(&[], &[], &[], json!({ "ferrobase": { "http": http } })));
        assert!(message.contains("package.json") && message.contains("http."), "{message}");
    }
    // The positive control: http.csp may be in package.json.
    load(&sources(&[], &[], &[], json!({ "ferrobase": { "http": { "csp": {} } } })));
}

fn write(path: &Path, text: &str, mode: u32) {
    std::fs::write(path, text).expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn env_file_rules() {
    let dir = tempfile::tempdir().expect("tempdir");
    let app = dir.path().join("app");
    let prebuilt = dir.path().join("web");
    let data = dir.path().join("data");
    for each in [&app, &prebuilt, &data] {
        std::fs::create_dir(each).expect("mkdir");
    }
    let text = "# FERROBASE_AUTH_COMMENTED=1\n\nFERROBASE_AUTH_OTP_ENABLED=true\nFERROBASE_A=\"x y\"\nFERROBASE_B='z'\nFERROBASE_C=$HOME\nOTHER_NAME=1\nFERROBASE_TEST_ENVFILE_ONLY=here\n";
    let good = data.join(".env");
    write(&good, text, 0o600);
    let read = envfile::read(&good, &app, Some(&prebuilt)).expect("the file is read");
    assert_eq!(
        read,
        map(&[
            ("FERROBASE_AUTH_OTP_ENABLED", "true"),
            ("FERROBASE_A", "x y"),
            ("FERROBASE_B", "z"),
            ("FERROBASE_C", "$HOME"),
            ("FERROBASE_TEST_ENVFILE_ONLY", "here")
        ])
    );
    assert!(std::env::var_os("FERROBASE_TEST_ENVFILE_ONLY").is_none(), "the file changed the process env");
    // A file that another user can read.
    write(&good, text, 0o644);
    let error = envfile::read(&good, &app, Some(&prebuilt)).expect_err("a file of mode 0644 was taken");
    assert!(error.message.contains(&good.display().to_string()) && error.message.contains("0600"), "{}", error.message);
    // A file inside the app directory or the prebuilt directory.
    for inside in [app.join(".env"), prebuilt.join(".env")] {
        write(&inside, text, 0o600);
        let error = envfile::read(&inside, &app, Some(&prebuilt)).expect_err("a file inside the app or the prebuilt directory was taken");
        assert!(error.message.contains(&inside.display().to_string()), "{}", error.message);
    }
    // A line with no `=` names its line, not its text.
    let bad = data.join("bad.env");
    write(&bad, "FERROBASE_OK=1\nFERROBASE_SECRET_NO_EQUALS\n", 0o600);
    let error = envfile::read(&bad, &app, None).expect_err("a line with no = was taken");
    assert!(error.message.contains("line 2") && !error.message.contains("SECRET_NO_EQUALS"), "{}", error.message);
}
