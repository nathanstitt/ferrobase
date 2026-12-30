//! The start-time settings (spec section 24): five sources in order, the names in the environment, the defaults, the
//! bounds, the refusal of secrets and deployment values in `package.json`, and the rules of the `.env` file.
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Path};

use ferrobase_auth::{
    app_link::AppLink,
    envfile,
    secrets::EnvValues,
    settings::{AuthSettings, SignInWith},
};
use ferrobase_config::{AppKey, Layers};
use serde_json::{Value, json};

const PUBLIC: &str = "https://app.example.test";

fn flags(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect()
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())).collect()
}

/// Layers with the public URL as a flag, and the given others. `file` is the `.env` file.
fn layers(more_flags: &[(&str, &str)], process: &[(&str, &str)], file: &[(&str, &str)], package_json: Value) -> Layers {
    let mut all = flags(&[("http.publicUrl", PUBLIC)]);
    all.extend(flags(more_flags));
    bare(all, EnvValues::new(map(process), map(file)), package_json)
}

/// Layers of exactly the given flags, env and `package.json`.
fn bare(flags: Vec<(String, String)>, env: EnvValues, package_json: Value) -> Layers {
    Layers { flags, flag_names: AuthSettings::flag_names(), env, package_json, ..Layers::default() }
}

fn load(layers: &Layers) -> AuthSettings {
    AuthSettings::load(layers, &AuthSettings::test_registry()).unwrap_or_else(|error| panic!("the settings do not load: {}", error.message))
}

fn refused(layers: &Layers) -> String {
    match AuthSettings::load(layers, &AuthSettings::test_registry()) {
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
    let all = layers(&[(key, "20")], &[(env, "19")], &[(env, "18")], pkg.clone());
    assert_eq!(load(&all).password_min_length, 20, "the flag wins");
    let no_flag = layers(&[], &[(env, "19")], &[(env, "18")], pkg.clone());
    assert_eq!(load(&no_flag).password_min_length, 19, "the process env wins over the .env file");
    let no_process = layers(&[], &[], &[(env, "18")], pkg.clone());
    assert_eq!(load(&no_process).password_min_length, 18, "the .env file wins over package.json");
    let only_package = layers(&[], &[], &[], pkg);
    assert_eq!(load(&only_package).password_min_length, 17, "package.json wins over the default");
    assert_eq!(load(&layers(&[], &[], &[], Value::Null)).password_min_length, 12, "the default");
    // A list from each source.
    let roles = layers(&[], &[("FERROBASE_AUTH_ROLES", "owner, admin,member")], &[], package(json!({ "roles": ["x"] })));
    assert_eq!(load(&roles).roles, ["owner", "admin", "member"]);
    assert_eq!(load(&layers(&[], &[], &[], package(json!({ "roles": ["owner", "member"] })))).roles, ["owner", "member"]);
    // The public URL from the environment, when no flag gives it.
    let from_env =
        bare(Vec::new(), EnvValues::new(map(&[("FERROBASE_HTTP_PUBLIC_URL", "https://env.example.test")]), BTreeMap::new()), Value::Null);
    assert_eq!(load(&from_env).public_url.as_str(), "https://env.example.test/");
}

#[test]
fn the_public_url_is_required_and_is_an_origin() {
    let none = bare(Vec::new(), EnvValues::default(), Value::Null);
    let message = refused(&none);
    assert!(message.contains("--public-url") && message.contains("FERROBASE_HTTP_PUBLIC_URL"), "{message}");
    for bad in [
        "app.example.test",
        "ftp://app.example.test",
        "https://app.example.test/base",
        "https://app.example.test/?q=1",
        "https://u@app.example.test",
    ] {
        let layers = bare(flags(&[("http.publicUrl", bad)]), EnvValues::default(), Value::Null);
        let message = refused(&layers);
        assert!(message.contains("http.publicUrl") && message.contains("--public-url"), "{bad}: {message}");
    }
    for good in ["https://app.example.test", "https://app.example.test/", "http://localhost:4200", "https://app.example.test:8443"] {
        load(&bare(flags(&[("http.publicUrl", good)]), EnvValues::default(), Value::Null));
    }
    let settings = load(&layers(&[], &[], &[], Value::Null));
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
        ("auth.refreshPreviousMaxSeconds", "FERROBASE_AUTH_REFRESH_PREVIOUS_MAX_SECONDS"),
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
        ("auth.app.scheme", "FERROBASE_AUTH_APP_SCHEME"),
        ("auth.app.link", "FERROBASE_AUTH_APP_LINK"),
        ("auth.throttle.packageSessions", "FERROBASE_AUTH_THROTTLE_PACKAGE_SESSIONS"),
        ("auth.throttle.packageCodesPerEmail", "FERROBASE_AUTH_THROTTLE_PACKAGE_CODES_PER_EMAIL"),
        ("auth.packageSessions.maxPerUser", "FERROBASE_AUTH_PACKAGE_SESSIONS_MAX_PER_USER"),
        ("operator.permissions", "FERROBASE_OPERATOR_PERMISSIONS"),
        ("api.tokenStepUp", "FERROBASE_API_TOKEN_STEP_UP"),
    ];
    let keys: Vec<&str> = AuthSettings::KEYS.iter().map(|key| key.key).collect();
    assert_eq!(keys, expected.iter().map(|(key, _)| *key).collect::<Vec<_>>());
    for (key, name) in expected {
        assert_eq!(AuthSettings::env_name(key), name);
    }
    // An unknown name of a section stops the load and is named, from each env source.
    for name in ["FERROBASE_AUTH_X", "FERROBASE_HTTP_X", "FERROBASE_OPERATOR_X", "FERROBASE_API_X"] {
        for source in [layers(&[], &[(name, "1")], &[], Value::Null), layers(&[], &[], &[(name, "1")], Value::Null)] {
            let message = refused(&source);
            assert!(message.contains(name), "{message}");
        }
    }
    // The positive control: a provider secret and a name of another section are not settings and stop nothing.
    load(&layers(&[], &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", "s"), ("FERROBASE_OTHER", "1")], &[], Value::Null));
}

#[test]
fn settings_defaults() {
    // The row of spec 24.3, the key and its default.
    let rows: &[(u32, &str, &str)] = &[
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
        (54, "auth.refreshPreviousMaxSeconds", "604800"),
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
        (49, "auth.app.scheme", ""),
        (50, "auth.app.link", ""),
        (51, "auth.throttle.packageSessions", "30"),
        (52, "auth.throttle.packageCodesPerEmail", "5"),
        (53, "auth.packageSessions.maxPerUser", "1000"),
        // Not rows of spec 24.3: the keys of the operator functions (plan G16 PR 2).
        (0, "operator.permissions", "{}"),
        (0, "api.tokenStepUp", "required"),
    ];
    let listed: std::collections::BTreeSet<&str> = rows.iter().map(|(_, key, _)| *key).collect();
    let keys: std::collections::BTreeSet<&str> = AuthSettings::KEYS.iter().map(|setting| setting.key).collect();
    assert_eq!(keys, listed, "the keys are the rows of the table");
    for ((row, key, default), setting) in rows.iter().zip(AuthSettings::KEYS) {
        assert_eq!((setting.key, setting.default), (*key, *default), "row {row}");
        assert_eq!(setting.from_package_json, !key.starts_with("http.") || *key == "http.csp", "row {row}: package.json");
    }
    let s = load(&layers(&[], &[], &[], Value::Null));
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
    assert_eq!(s.refresh_previous_max_seconds, 604800);
    assert_eq!([s.password_min_length, s.argon2_memory_kib, s.argon2_iterations, s.argon2_lanes, s.hash_concurrency], [12, 19456, 2, 1, 2]);
    assert_eq!(
        [s.throttle_account_failures, s.throttle_address_failures, s.throttle_window_minutes, s.throttle_mails_per_hour],
        [10, 30, 15, 3]
    );
    assert_eq!([s.throttle_package_sessions, s.throttle_package_codes_per_email, s.package_sessions_max_per_user], [30, 5, 1000]);
    assert_eq!([s.reset_minutes, s.verify_hours, s.email_change_minutes, s.invite_days], [30, 24, 30, 7]);
    assert!(!s.otp_enabled && s.impersonation_notice);
    assert_eq!([s.otp_minutes, s.mfa_verify_minutes, s.mfa_enrol_minutes, s.step_up_minutes, s.impersonation_minutes], [10, 5, 15, 10, 60]);
    assert_eq!([s.api_tokens_default_days, s.api_tokens_max_per_user], [90, 50]);
    assert!(s.csp.is_empty());
    assert!(s.app.is_none(), "the hand-off to the app is off");
}

#[test]
fn settings_bounds() {
    // Each pair: a value that is refused, then the nearest good value (the positive control).
    let cases: [(&str, &str, &str); 15] = [
        // Review 28, item 3: the prefix matches `[a-z][a-z0-9_]{1,15}` (spec 22): 2 to 16 characters.
        ("auth.apiTokenPrefix", "a", "ab"),
        ("auth.apiTokenPrefix", "abcdefghijklmnopq", "abcdefghijklmnop"),
        ("auth.apiTokenPrefix", "1b", "b1"),
        ("auth.passwordMinLength", "7", "8"),
        ("auth.accessTokenSeconds", "59", "60"),
        ("auth.accessTokenSeconds", "3601", "3600"),
        ("auth.refreshGraceSeconds", "121", "120"),
        ("auth.refreshPreviousMaxSeconds", "2592001", "2592000"),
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
        let message = refused(&layers(&[(key, bad)], &[], &[], Value::Null));
        assert!(message.contains(key) && message.contains("--set"), "{key}={bad}: {message}");
        load(&layers(&[(key, good)], &[], &[], Value::Null));
        // From the process env: the message names the variable.
        let name = AuthSettings::env_name(key);
        let message = refused(&layers(&[], &[(&name, bad)], &[], Value::Null));
        assert!(message.contains(key) && message.contains(&name) && message.contains("process"), "{key}={bad}: {message}");
        load(&layers(&[], &[(&name, good)], &[], Value::Null));
    }
    // From package.json: the message names the place in package.json.
    let message = refused(&layers(&[], &[], &[], package(json!({ "otp": { "minutes": 11 } }))));
    assert!(message.contains("auth.otp.minutes") && message.contains("package.json"), "{message}");
    load(&layers(&[], &[], &[], package(json!({ "otp": { "minutes": 10 } }))));
    // A native return template needs a scheme with a period.
    let key = "auth.urls.oauthReturnNative";
    let message = refused(&layers(&[(key, "myapp:/oauth#code={token}")], &[], &[], Value::Null));
    assert!(message.contains(key), "{message}");
    load(&layers(&[(key, "com.example.app:/oauth#code={token}")], &[], &[], Value::Null));
    // A mail template has the origin of the public URL.
    let message = refused(&layers(&[("auth.urls.invite", "https://evil.example.test/i#t={token}")], &[], &[], Value::Null));
    assert!(message.contains("auth.urls.invite"), "{message}");
    load(&layers(&[("auth.urls.invite", "https://app.example.test/i#t={token}")], &[], &[], Value::Null));
    // An unknown key, from --set and from package.json.
    let message = refused(&layers(&[("auth.nope", "1")], &[], &[], Value::Null));
    assert!(message.contains("auth.nope"), "{message}");
    let message = refused(&layers(&[], &[], &[], package(json!({ "nope": 1 }))));
    assert!(message.contains("auth.nope") && message.contains("package.json"), "{message}");
    // The first role must be one of the roles; so must each manager role.
    let message = refused(&layers(&[("auth.roles", "owner,member"), ("auth.firstRole", "admin")], &[], &[], Value::Null));
    assert!(message.contains("auth.firstRole"), "{message}");
    let message = refused(&layers(&[("auth.roles", "owner,member"), ("auth.managerRoles", "admin")], &[], &[], Value::Null));
    assert!(message.contains("auth.managerRoles"), "{message}");
    let settings = load(&layers(
        &[("auth.roles", "owner,admin,member"), ("auth.firstRole", "owner"), ("auth.managerRoles", "owner,admin")],
        &[],
        &[],
        Value::Null,
    ));
    assert_eq!((settings.first_role.as_str(), settings.manager_roles.len()), ("owner", 2));
    assert_eq!((settings.role_rank("owner"), settings.role_rank("member"), settings.role_rank("guest")), (0, 2, 3));
    // A key given two times by flags is refused; a list key takes each.
    let message = refused(&layers(&[("auth.otp.minutes", "5"), ("auth.otp.minutes", "6")], &[], &[], Value::Null));
    assert!(message.contains("auth.otp.minutes"), "{message}");
    let proxies = load(&layers(&[("http.trustedProxy", "10.0.0.0/8"), ("http.trustedProxy", "fd00::/8")], &[], &[], Value::Null));
    assert_eq!(proxies.trusted_proxies.len(), 2);
    let message = refused(&layers(&[("http.trustedProxy", "10.0.0.0/33")], &[], &[], Value::Null));
    assert!(message.contains("--trusted-proxy"), "{message}");
    // The content security policy: no unsafe script source, and no change of the fixed directives.
    for bad in [
        json!({ "script-src": ["'unsafe-inline'"] }),
        json!({ "script-src": ["'unsafe-eval'"] }),
        json!({ "frame-ancestors": ["https://x"] }),
        json!({ "img-src": "x" }),
    ] {
        let message = refused(&layers(&[], &[], &[], json!({ "ferrobase": { "http": { "csp": bad } } })));
        assert!(message.contains("http.csp"), "{message}");
    }
    let csp = load(&layers(&[], &[], &[], json!({ "ferrobase": { "http": { "csp": { "img-src": ["https://images.example.test"] } } } })));
    assert_eq!(csp.csp["img-src"], ["https://images.example.test"]);
}

/// `auth.app.scheme` and `auth.app.link` (the hand-off of a mail link to the app): both or neither; a bad value stops
/// the start, with a message that names the key and the source.
#[test]
fn app_settings() {
    let (scheme, link) = ("auth.app.scheme", "auth.app.link");
    let good_link = "tinycld://a/{page}?server={server}";
    let app = load(&layers(&[(scheme, "TinyCld"), (link, good_link)], &[], &[], Value::Null)).app;
    assert_eq!(app.as_ref().map(AppLink::scheme), Some("tinycld"), "the positive control, in lower case");
    // One of the two with no other.
    let message = refused(&layers(&[(scheme, "tinycld")], &[], &[], Value::Null));
    assert!(message.contains(scheme) && message.contains(link) && message.contains("--set"), "{message}");
    let message = refused(&layers(&[(link, good_link)], &[], &[], Value::Null));
    assert!(message.contains(link) && message.contains(scheme) && message.contains("--set"), "{message}");
    // A bad scheme, from a flag and from the process env.
    for bad in ["https", "JavaScript", "ms-settings", "1ab", "a b", " "] {
        let message = refused(&layers(&[(scheme, bad), (link, good_link)], &[], &[], Value::Null));
        assert!(message.contains(scheme) && message.contains("--set"), "{bad:?}: {message}");
    }
    let name = AuthSettings::env_name(scheme);
    let message = refused(&layers(&[(link, "http://a/{page}")], &[(&name, "http")], &[], Value::Null));
    assert!(message.contains(scheme) && message.contains(&name), "{message}");
    // A bad link: another scheme, a fragment, the token, no page.
    for bad in ["other://a/{page}", "tinycld://a/{page}#x", "tinycld://a/{page}?t={token}", "tinycld://a/"] {
        let message = refused(&layers(&[(scheme, "tinycld"), (link, bad)], &[], &[], Value::Null));
        assert!(message.contains(link) && message.contains("--set"), "{bad:?}: {message}");
    }
    // From package.json, as the other keys of auth.
    let from_package = load(&layers(&[], &[], &[], package(json!({ "app": { "scheme": "tinycld", "link": good_link } })))).app;
    assert_eq!(from_package.as_ref().map(AppLink::scheme), Some("tinycld"));
    let message = refused(&layers(&[], &[], &[], package(json!({ "app": { "scheme": "tinycld" } }))));
    assert!(message.contains(link) && message.contains("package.json"), "{message}");
}

#[test]
fn secrets_not_in_package_json() {
    let message = refused(&layers(&[], &[], &[], package(json!({ "secretKey": "x" }))));
    assert!(message.contains("secretKey") && message.contains("package.json"), "{message}");
    assert!(!message.contains("\"x\""), "the message holds the secret: {message}");
    let message = refused(&layers(&[("secretKey", "x")], &[], &[], Value::Null));
    assert!(message.contains("secretKey") && message.contains("--set"), "{message}");
    let message = refused(&layers(&[("auth.provider.google.clientSecret", "x")], &[], &[], Value::Null));
    assert!(message.contains("clientSecret"), "{message}");
}

/// Spec 20.1 and 24.1 `provider_secret_sources`: a provider `clientSecret` in `package.json` (at any depth) or in `--set`
/// stops the start, and the message names the key and never the value. The variable
/// `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET` of the process env or the `.env` file gives the secret of the provider
/// `<id>`, the process env first; a name whose id is not a provider id stops the start.
#[test]
fn provider_secret_sources() {
    for auth in [
        json!({ "providers": { "google": { "clientSecret": "MARKs" } } }),
        json!({ "provider": { "clientSecret": "MARKs" } }),
        json!({ "clientSecret": "MARKs" }),
    ] {
        let message = refused(&layers(&[], &[], &[], package(auth.clone())));
        assert!(message.contains("clientSecret") && message.contains("package.json"), "{auth}: {message}");
        assert!(!message.contains("MARK"), "the message holds the secret: {message}");
    }
    let message = refused(&layers(&[("auth.providers.google.clientSecret", "MARKs")], &[], &[], Value::Null));
    assert!(message.contains("clientSecret") && message.contains("--set") && !message.contains("MARK"), "{message}");
    let loaded = load(&layers(
        &[],
        &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", "from-process")],
        &[("FERROBASE_AUTH_PROVIDER_GOOGLE_CLIENT_SECRET", "from-file"), ("FERROBASE_AUTH_PROVIDER_MY_IDP_CLIENT_SECRET", "idp")],
        Value::Null,
    ));
    assert_eq!(loaded.provider_secrets.get("google").map(|secret| secret.as_str()), Some("from-process"), "the process env first");
    assert_eq!(loaded.provider_secrets.get("my_idp").map(|secret| secret.as_str()), Some("idp"));
    assert_eq!(loaded.provider_secrets.get("other").map(|secret| secret.as_str()), None);
    assert!(!format!("{loaded:?}").contains("from-process"), "the Debug text holds no secret");
    assert_eq!(AuthSettings::provider_secret_env("my_idp"), "FERROBASE_AUTH_PROVIDER_MY_IDP_CLIENT_SECRET");
    for name in ["FERROBASE_AUTH_PROVIDER__CLIENT_SECRET", "FERROBASE_AUTH_PROVIDER_9X_CLIENT_SECRET"] {
        let message = refused(&layers(&[], &[(name, "MARKs")], &[], Value::Null));
        assert!(message.contains(name) && !message.contains("MARK"), "{message}");
    }
    // The positive control: with no secret anywhere, the settings load.
    assert!(load(&layers(&[], &[], &[], package(json!({})))).provider_secrets.is_empty());
}

#[test]
fn deployment_values_not_in_package_json() {
    for http in [json!({ "publicUrl": "https://other.example.test" }), json!({ "trustedProxy": ["10.0.0.0/8"] })] {
        let message = refused(&layers(&[], &[], &[], json!({ "ferrobase": { "http": http } })));
        assert!(message.contains("package.json") && message.contains("http."), "{message}");
    }
    // The positive control: http.csp may be in package.json.
    load(&layers(&[], &[], &[], json!({ "ferrobase": { "http": { "csp": {} } } })));
}

fn write(path: &Path, text: &str, mode: u32) {
    std::fs::write(path, text).expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn env_file_rules() {
    let dir = ferrobase_testlog::private_tempdir();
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

/// A `.env` file that breaks a rule (its place, mode, type, names, size, text or lines) is a mistake in the
/// configuration: `invalid_config` (400), not a fault of the storage.
#[test]
fn a_bad_env_file_is_invalid_config() {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    let data = dir.path().join("data");
    for each in [&app, &data] {
        std::fs::create_dir(each).expect("mkdir");
    }
    let mut cases = Vec::new();
    let open = data.join("open.env");
    write(&open, "FERROBASE_A=1\n", 0o644);
    cases.push(open);
    let inside = app.join(".env");
    write(&inside, "FERROBASE_A=1\n", 0o600);
    cases.push(inside);
    cases.push(data.clone());
    let linked = data.join("linked.env");
    write(&linked, "FERROBASE_A=1\n", 0o600);
    std::fs::hard_link(&linked, data.join("second-name.env")).expect("a hard link");
    cases.push(linked);
    let large = data.join("large.env");
    write(&large, &"#".repeat(1024 * 1024 + 1), 0o600);
    cases.push(large);
    let binary = data.join("binary.env");
    std::fs::write(&binary, [0xff, 0xfe, b'\n']).expect("write");
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    cases.push(binary);
    for (name, text) in [("no-equals.env", "FERROBASE_A\n"), ("no-name.env", "1A=x\n")] {
        let bad = data.join(name);
        write(&bad, text, 0o600);
        cases.push(bad);
    }
    for path in &cases {
        let error = envfile::read(path, &app, None).expect_err("a bad .env file was taken");
        assert_eq!((error.code, error.status), ("invalid_config", 400), "{}: {}", path.display(), error.message);
    }
    // The twin: a file that keeps the rules is read.
    let good = data.join("good.env");
    write(&good, "FERROBASE_A=1\n", 0o600);
    envfile::read(&good, &app, None).expect("the positive control");
}

// ---- The settings review of Task 4 ----

/// A CSP for `script-src` with the one source `item`, in package.json.
fn script_src(item: &str) -> Layers {
    layers(&[], &[], &[], json!({ "ferrobase": { "http": { "csp": { "script-src": [item] } } } }))
}

/// Settings review 1: CSP keywords have no case, and `script-src` takes only `'self'`, hashes and https hosts.
#[test]
fn csp_script_src_takes_only_self_hashes_and_https_hosts() {
    let refused_sources = [
        "'Unsafe-Eval'",
        "'UNSAFE-INLINE'",
        "'unsafe-hashes'",
        "'Strict-Dynamic'",
        "'wasm-unsafe-eval'",
        "'nonce-abc'",
        "*",
        "data:",
        "blob:",
        "https:",
        "HTTP:",
        "http://cdn.example.test",
        "cdn.example.test",
        "https://*.example.test",
        "https://user@cdn.example.test",
    ];
    for item in refused_sources {
        let message = refused(&script_src(item));
        assert!(message.contains("http.csp") && message.contains("script-src"), "{item}: {message}");
    }
    // The positive controls.
    let hash = "'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='";
    for item in ["'self'", "'SELF'", hash, "'sha384-abc'", "'sha512-abc'", "https://cdn.example.test", "https://cdn.example.test:8443/js/"]
    {
        let settings = load(&script_src(item));
        assert_eq!(settings.csp["script-src"], [item], "{item}");
    }
    // Another directive keeps its wider sources.
    let images = load(&layers(&[], &[], &[], json!({ "ferrobase": { "http": { "csp": { "img-src": ["data:", "https:"] } } } })));
    assert_eq!(images.csp["img-src"], ["data:", "https:"]);
}

/// Settings review 3: a CSP source with a control character, `"`, `;` or `,` is refused in each directive.
#[test]
fn csp_sources_with_control_characters_or_separators_are_refused() {
    for item in ["https://a.example.test\u{7}", "https://a.example.test\u{7f}", "'self'\"", "https://a.example.test;", "https://a,b"] {
        for directive in ["img-src", "script-src"] {
            let package = json!({ "ferrobase": { "http": { "csp": { directive: [item] } } } });
            let message = refused(&layers(&[], &[], &[], package));
            assert!(message.contains("http.csp"), "{directive} {item:?}: {message}");
        }
    }
}

/// Task 5 review 1: a CSP source is printable ASCII only. A line separator or a no-break space is not stored.
#[test]
fn csp_sources_are_printable_ascii_only() {
    for item in
        ["https://cdn.example.test/\u{2028}", "https://cdn.example.test/\u{a0}", "'self'\u{a0}", "https://a\u{a0}b", "data:\u{2028}"]
    {
        for directive in ["img-src", "script-src"] {
            let package = json!({ "ferrobase": { "http": { "csp": { directive: [item] } } } });
            let message = refused(&layers(&[], &[], &[], package));
            assert!(message.contains("http.csp"), "{directive} {item:?}: {message}");
        }
    }
    // The positive control: a printable ASCII source.
    let package = json!({ "ferrobase": { "http": { "csp": { "img-src": ["https://cdn.example.test/"] } } } });
    assert_eq!(load(&layers(&[], &[], &[], package)).csp["img-src"], ["https://cdn.example.test/"]);
}

/// Settings review 4: each template and URL is stored as the URL parser gives it, and refuses user info, control
/// characters and backslashes.
#[test]
fn templates_and_urls_are_stored_parsed_and_refuse_odd_text() {
    let key = "auth.urls.reset";
    let settings = load(&layers(&[(key, "HTTPS://APP.example.test/reset#token={token}")], &[], &[], Value::Null));
    assert_eq!(settings.urls.reset.as_deref(), Some("https://app.example.test/reset#token={token}"));
    let native = "auth.urls.oauthReturnNative";
    let settings = load(&layers(&[(native, "com.example.app:/oauth#code={token}")], &[], &[], Value::Null));
    assert_eq!(settings.urls.oauth_return_native.as_deref(), Some("com.example.app:/oauth#code={token}"));
    for bad in [
        "https://u:p@app.example.test/reset#token={token}",
        "https://u@app.example.test/reset#token={token}",
        "https://app.example.test/re\tset#token={token}",
        "https://app.example.test/re\u{1}set#token={token}",
        "https://app.example.test\\reset#token={token}",
        "https://app.example.test/reset#token={token}\n",
    ] {
        let message = refused(&layers(&[(key, bad)], &[], &[], Value::Null));
        assert!(message.contains(key), "{bad:?}: {message}");
    }
    for bad in
        ["com.example.app://u@x/oauth#code={token}", "com.example.app:/o\\auth#code={token}", "com.example.app:/o\tauth#code={token}"]
    {
        let message = refused(&layers(&[(native, bad)], &[], &[], Value::Null));
        assert!(message.contains(native), "{bad:?}: {message}");
    }
    for bad in ["https://app.example.test\\", "https://app.exa\tmple.test", "https://app.example.test\u{0}"] {
        let message = refused(&bare(flags(&[("http.publicUrl", bad)]), EnvValues::default(), Value::Null));
        assert!(message.contains("http.publicUrl"), "{bad:?}: {message}");
    }
}

/// Settings review 5: the issuer name refuses control characters.
#[test]
fn the_issuer_name_refuses_control_characters() {
    for bad in ["Example\u{1b}[31m", "Exa\nmple", "Example\u{7f}", "Ex\u{85}ample"] {
        let message = refused(&layers(&[("auth.issuerName", bad)], &[], &[], Value::Null));
        assert!(message.contains("auth.issuerName"), "{bad:?}: {message}");
    }
    assert_eq!(load(&layers(&[("auth.issuerName", "Example Notes")], &[], &[], Value::Null)).issuer_name, "Example Notes");
}

/// Settings review 10: a trusted proxy range that holds each address is named for the warning at start, and an
/// unknown key under `ferrobase` of package.json stops the load.
#[test]
fn open_proxy_ranges_are_named_and_unknown_package_keys_are_refused() {
    let wide = load(&layers(
        &[("http.trustedProxy", "0.0.0.0/0"), ("http.trustedProxy", "::/0"), ("http.trustedProxy", "10.0.0.0/8")],
        &[],
        &[],
        Value::Null,
    ));
    assert_eq!(wide.open_trusted_proxies(), ["0.0.0.0/0", "::/0"]);
    assert!(load(&layers(&[("http.trustedProxy", "10.0.0.0/8")], &[], &[], Value::Null)).open_trusted_proxies().is_empty());
    let message = refused(&layers(&[], &[], &[], json!({ "ferrobase": { "nope": 1 } })));
    assert!(message.contains("package.json") && message.contains("ferrobase.nope"), "{message}");
    // The positive control: each key of the one list of the keys that parts of Ferrobase read.
    let known: serde_json::Map<String, Value> = AppKey::ALL.iter().map(|key| (key.name().to_string(), json!({}))).collect();
    load(&layers(&[], &[], &[], json!({ "ferrobase": known })));
}

/// A refusal of a mistake in the configuration is `invalid_config` (400), not a fault of the storage.
#[test]
fn a_mistake_in_the_configuration_is_invalid_config() {
    let cases = [
        layers(&[("auth.passwordMinLength", "many")], &[], &[], Value::Null),
        layers(&[], &[], &[], json!({ "ferrobase": { "nope": 1 } })),
        layers(&[], &[], &[], json!({ "ferrobase": [] })),
        layers(&[], &[], &[], json!({ "ferrobase": { "http": 1 } })),
        layers(&[], &[], &[], json!({ "ferrobase": { "http": { "nope": 1 } } })),
        layers(&[], &[], &[], json!({ "ferrobase": { "auth": { "nope": 1 } } })),
        layers(&[], &[], &[], json!({ "ferrobase": { "api": { "nope": 1 } } })),
        layers(&[], &[], &[], json!({ "ferrobase": { "operator": { "nope": 1 } } })),
        layers(&[], &[], &[], json!({ "ferrobase": { "api": "off" } })),
        layers(&[], &[], &[], package(json!({ "secretKey": "x" }))),
        layers(&[("secretKey", "x")], &[], &[], Value::Null),
        layers(&[], &[], &[], json!({ "ferrobase": { "http": { "publicUrl": "https://other.example.test" } } })),
    ];
    for each in &cases {
        let Err(error) = AuthSettings::load(each, &AuthSettings::test_registry()) else { panic!("the settings were taken") };
        assert_eq!((error.code, error.status), ("invalid_config", 400), "{}", error.message);
    }
}

/// Fix G: the keys of `ferrobase` in package.json that other parts of Ferrobase read (`pkg`, `iosBundleId`, `seed`)
/// do not stop the load, and a `ferrobase` that is not an object is refused.
#[test]
fn package_json_keys_that_ferrobase_reads_load() {
    for value in [
        json!({ "ferrobase": { "pkg": {} } }),
        json!({ "ferrobase": { "iosBundleId": "org.example.app" } }),
        json!({ "ferrobase": { "seed": { "clock": "today" } } }),
    ] {
        load(&layers(&[], &[], &[], value));
    }
    let message = refused(&layers(&[], &[], &[], json!({ "ferrobase": [] })));
    assert!(message.contains("package.json ferrobase must be an object"), "{message}");
}

/// Settings review 9: the `.env` file is opened one time and checked on the open file, as the key file is: no
/// link, a regular file, mode 0600 exactly, and no second name (a hard link can be a file of the app).
#[test]
fn env_file_is_checked_on_the_open_file() {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().join("app");
    let data = dir.path().join("data");
    for each in [&app, &data] {
        std::fs::create_dir(each).expect("mkdir");
    }
    let text = "FERROBASE_AUTH_OTP_ENABLED=true\n";
    let good = data.join("good.env");
    write(&good, text, 0o600);
    envfile::read(&good, &app, None).expect("the positive control");
    // A link to a good file.
    let link = data.join("link.env");
    std::os::unix::fs::symlink(&good, &link).expect("symlink");
    let error = envfile::read(&link, &app, None).expect_err("a link was taken");
    assert!(error.message.contains(&link.display().to_string()), "{}", error.message);
    // Task 5 review 2 (ruling): mode 0400 is taken too; a mode with a bit for the group or others, or with an execute
    // bit, is not.
    let read_only = data.join("read-only.env");
    write(&read_only, text, 0o400);
    envfile::read(&read_only, &app, None).expect("a file of mode 0400 is taken");
    for mode in [0o640, 0o604, 0o700, 0o644] {
        let other = data.join(format!("mode-{mode:o}.env"));
        write(&other, text, mode);
        let error = envfile::read(&other, &app, None).expect_err("a wider mode was taken");
        assert!(error.message.contains("0600") && error.message.contains("0400"), "{mode:o}: {}", error.message);
    }
    // A FIFO: refused at once, with no wait for a writer.
    let fifo = data.join("fifo.env");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).expect("mkfifo");
    let error = envfile::read(&fifo, &app, None).expect_err("a FIFO was taken");
    assert!(error.message.contains("not a file"), "{}", error.message);
    // A second name of a file of the app.
    let in_app = app.join("config.txt");
    write(&in_app, text, 0o600);
    let linked = data.join("linked.env");
    std::fs::hard_link(&in_app, &linked).expect("hard link");
    let error = envfile::read(&linked, &app, None).expect_err("a hard link of a file of the app was taken");
    assert!(error.message.contains(&linked.display().to_string()) && error.message.contains("link"), "{}", error.message);
}

/// Spec 20.1 (plan Task 34): the `.env` file has one line for each value, so Apple's key (the secret of an Apple
/// provider) is on one line with `\n` escapes. It is read as it is, with its `=` padding, and it signs a client secret.
#[test]
fn apple_key_on_one_line_of_the_env_file() {
    let dir = ferrobase_testlog::private_tempdir();
    let (app, data) = (dir.path().join("app"), dir.path().join("data"));
    for each in [&app, &data] {
        std::fs::create_dir(each).expect("mkdir");
    }
    let key = ferrobase_auth::test_provider::TestEcKey::new();
    let one_line = key.pem().replace('\n', "\\n");
    let file = data.join(".env");
    write(&file, &format!("FERROBASE_AUTH_PROVIDER_APPLE_CLIENT_SECRET=\"{one_line}\"\n"), 0o600);
    let read = envfile::read(&file, &app, None).expect("the file is read");
    let settings = load(&bare(flags(&[("http.publicUrl", PUBLIC)]), EnvValues::new(BTreeMap::new(), read), Value::Null));
    let secret = settings.provider_secrets.get("apple").expect("the secret of the provider apple");
    assert_eq!(secret.as_str(), one_line, "the value as it is in the file");
    let signed = ferrobase_auth::oidc::apple::client_secret("TEAM123456", "KEY7654321", "com.example.app.web", secret, 1_700_000_000_000)
        .expect("the key of one line signs");
    assert_eq!(signed.split('.').count(), 3);
}

/// A configuration file with `text`, mode 0600.
fn config_file(dir: &Path, text: &str) -> ferrobase_config::ConfigFile {
    let path = dir.join("ferrobase.toml");
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    ferrobase_config::ConfigFile::read(&path).unwrap()
}

#[test]
fn the_configuration_file_is_between_dotenv_and_package_json() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut layers = layers(&[], &[], &[], package(json!({"passwordMinLength": 30})));
    layers.flags.retain(|(key, _)| key != "http.publicUrl");
    layers.file = Some(config_file(dir.path(), "[auth]\npasswordMinLength = 20\n[http]\npublicUrl = \"https://file.example\"\n"));
    let settings = load(&layers);
    assert_eq!(settings.password_min_length, 20);
    assert_eq!(settings.public_url.as_str(), "https://file.example/");
    layers.env = EnvValues::new(map(&[]), map(&[("FERROBASE_AUTH_PASSWORD_MIN_LENGTH", "25")]));
    assert_eq!(load(&layers).password_min_length, 25);
}

#[test]
fn a_secret_of_auth_in_the_file_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut layers = layers(&[], &[], &[], Value::Null);
    layers.file = Some(config_file(dir.path(), "[auth.providers.google]\nclientSecret = \"fb-marker-client-secret-7c22\"\n"));
    let message = refused(&layers);
    assert!(message.contains("auth.providers.google.clientSecret") && !message.contains("fb-marker-client-secret-7c22"), "{message}");
    assert!(message.contains("ferrobase.toml"), "{message}");
}

#[test]
fn the_csp_in_the_file_is_one_json_string() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut layers = layers(&[], &[], &[], Value::Null);
    layers.file = Some(config_file(dir.path(), "[http]\ncsp = '{\"img-src\": [\"https://img.example\"]}'\n"));
    assert_eq!(load(&layers).csp["img-src"], vec!["https://img.example".to_string()]);
}

#[test]
fn a_list_of_the_file_for_a_key_of_one_value_is_refused() {
    let dir = ferrobase_testlog::private_tempdir();
    let mut layers = layers(&[], &[], &[], Value::Null);
    layers.file = Some(config_file(dir.path(), "[auth]\nsignInWith = [\"email\", \"username\"]\n"));
    let message = refused(&layers);
    assert!(message.contains("auth.signInWith") && message.contains("one value"), "{message}");
    layers.file = Some(config_file(dir.path(), "[auth]\nroles = [\"owner\", \"member\"]\n"));
    assert_eq!(load(&layers).roles, ["owner", "member"], "the twin: a list key takes an array");
}

/// A range in IPv4-mapped IPv6 form is the IPv4 range, so that it matches the canonical peer (`to_canonical`). A range
/// that is wider than the mapped block, and a range that is not mapped, stay as written.
#[test]
fn a_mapped_ipv6_proxy_range_is_the_ipv4_range() {
    let s = load(&layers(
        &[
            ("http.trustedProxy", "::ffff:10.0.0.0/104"),
            ("http.trustedProxy", "::ffff:192.0.2.9/128"),
            ("http.trustedProxy", "2001:db8::/32"),
            ("http.trustedProxy", "::ffff:0:0/80"),
        ],
        &[],
        &[],
        Value::Null,
    ));
    let ranges: Vec<String> = s.trusted_proxies.iter().map(ToString::to_string).collect();
    assert_eq!(ranges, ["10.0.0.0/8", "192.0.2.9/32", "2001:db8::/32", "::ffff:0.0.0.0/80"]);
}
