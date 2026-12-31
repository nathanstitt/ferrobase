//! The start-time settings of `serve` (spec section 24).
//!
//! A setting comes from the first layer that has it (`ferrobase-config`, spec 5.2): a flag of `serve` (`--public-url`,
//! `--trusted-proxy`, or `--set <key>=<value>`), the process env, the `.env` file, the configuration file, the key
//! `"ferrobase"` of the app's `package.json`, then the default. A wrong value, an unknown key and an unknown
//! `FERROBASE_AUTH_*`, `FERROBASE_HTTP_*`, `FERROBASE_OPERATOR_*` or `FERROBASE_API_*` name stop the start, with a
//! message that names the key and the source. A
//! secret is never read from `package.json`, the configuration file or `--set`, and a deployment value
//! (`http.publicUrl`, `http.trustedProxy`) is never read from `package.json`.
use std::{collections::BTreeMap, fmt};

use ferrobase_config::{AppKey, KeySpec, Layers, Level, NotAnObject, Place, Raw, Registry, Source, app_key, unknown_app_key};
use ipnet::IpNet;
use serde_json::Value;
use url::Url;
use zeroize::Zeroizing;

use crate::{
    app_link::AppLink,
    error::{AuthError, AuthResult},
    links::Template,
    operator::{GroupSet, OperatorGroup, OperatorPermissions, TokenStepUp},
    secrets::{EnvSource, EnvValues},
};

/// The type and the rule of a setting's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    /// The public URL: an `http` or `https` origin with no path.
    PublicUrl,
    /// A list of CIDR ranges.
    Cidrs,
    /// `email` or `username`.
    SignInWith,
    /// A list of role names, at least one, each once.
    Roles,
    /// A list of role names of `auth.roles`.
    RoleList,
    /// One role name of `auth.roles`; empty means the first of them.
    Role,
    /// A prefix of API tokens: `[a-z][a-z0-9_]*`, at most 16 characters.
    Prefix,
    /// A text of at most 64 characters; empty means the host of the public URL.
    Name,
    /// A URL template of the public URL's origin, with `{token}` after `#`.
    Template,
    /// A URL template of a private-use scheme with a period, with `{token}` after `#`.
    NativeTemplate,
    /// A whole number in a range.
    Int {
        /// The least value.
        min: u32,
        /// The largest value.
        max: u32,
    },
    /// `true` or `false`.
    Bool,
    /// Added sources of the content security policy, by directive (JSON).
    Csp,
    /// The scheme of the native app (`auth.app.scheme`); empty means no hand-off to the app.
    AppScheme,
    /// The link template of the native app (`auth.app.link`), with `{page}` and `{server}`.
    AppLink,
    /// The operator groups of each role (`operator.permissions`): an object of roles of `auth.roles` to lists of group
    /// names (JSON).
    OperatorPermissions,
    /// `required` or `off` (`api.tokenStepUp`).
    TokenStepUp,
}

/// One start-time setting of spec 24.3.
#[derive(Debug, Clone, Copy)]
pub struct SettingKey {
    /// The key, such as `auth.passwordMinLength`.
    pub key: &'static str,
    /// The type and the rule of the value.
    pub kind: SettingKind,
    /// The default as text; empty when there is none or it is derived (see the kind).
    pub default: &'static str,
    /// False for a deployment value, which `package.json` cannot give.
    pub from_package_json: bool,
}

const fn key(key: &'static str, kind: SettingKind, default: &'static str) -> SettingKey {
    SettingKey { key, kind, default, from_package_json: true }
}

const fn int(name: &'static str, default: &'static str, min: u32, max: u32) -> SettingKey {
    key(name, SettingKind::Int { min, max }, default)
}

/// The directives that `http.csp` cannot change (spec 11.2).
const FIXED_DIRECTIVES: [&str; 3] = ["frame-ancestors", "object-src", "base-uri"];

/// The directives that `http.csp` can add sources to.
const CSP_DIRECTIVES: [&str; 9] =
    ["default-src", "script-src", "style-src", "img-src", "font-src", "connect-src", "form-action", "media-src", "worker-src"];

/// The last part of a key that names a secret: such a key is refused in `package.json` and `--set`.
const SECRET_NAMES: [&str; 2] = ["secretKey", "clientSecret"];

/// The largest value of `auth.impersonation.minutes`. A retired signing key verifies for at least this time
/// ([`RETIRED_LIFE_MS`](crate::keys::RETIRED_LIFE_MS); review 31, item 3), so an impersonation token never outlives
/// the key that signed it.
pub const IMPERSONATION_MAX_MINUTES: u32 = 60;

/// The typed settings of `serve`: one field for each start-time key of spec 24.3.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthSettings {
    /// `http.publicUrl`: the origin that users type (a URL with the path `/`).
    pub public_url: Url,
    /// `http.trustedProxy`.
    pub trusted_proxies: Vec<IpNet>,
    /// `auth.signInWith`.
    pub sign_in_with: SignInWith,
    /// `auth.roles`, the highest first.
    pub roles: Vec<String>,
    /// `auth.managerRoles`.
    pub manager_roles: Vec<String>,
    /// `auth.firstRole`.
    pub first_role: String,
    /// The owner role of the last-owner rule (plan mail-1b, ruling R20): `auth.firstRole` when the settings set it,
    /// else `None` (the rule is off, and the last-superuser guard stays). The default of `first_role` does not count.
    pub owner_role: Option<String>,
    /// `auth.apiTokenPrefix`.
    pub api_token_prefix: String,
    /// `auth.issuerName`.
    pub issuer_name: String,
    /// `auth.urls.*`.
    pub urls: AuthUrls,
    /// `auth.accessTokenSeconds`.
    pub access_token_seconds: u32,
    /// `auth.refreshGraceSeconds`: the window of each refresh candidate, and the late window after its confirmation
    /// (G114). It must be at least 2 × the client's refresh timeout (25 s) + 10 s, so that the client's one retry comes
    /// inside the window; the default 60 carries the rule, as the server cannot check it. 0 is strict rotation: no
    /// replay, no reissue, no late window.
    pub refresh_grace_seconds: u32,
    /// `auth.refreshPreviousMaxSeconds`: the cap of an open anchor, from its rotation (G114).
    pub refresh_previous_max_seconds: u32,
    /// `auth.sessionIdleDays`.
    pub session_idle_days: u32,
    /// `auth.sessionMaxDays`.
    pub session_max_days: u32,
    /// `auth.sessionKeepDays`.
    pub session_keep_days: u32,
    /// `auth.eventKeepDays`.
    pub event_keep_days: u32,
    /// `auth.passwordMinLength`.
    pub password_min_length: u32,
    /// `auth.argon2.memoryKiB`.
    pub argon2_memory_kib: u32,
    /// `auth.argon2.iterations`.
    pub argon2_iterations: u32,
    /// `auth.argon2.lanes`.
    pub argon2_lanes: u32,
    /// `auth.hashConcurrency`.
    pub hash_concurrency: u32,
    /// `auth.throttle.accountFailures`.
    pub throttle_account_failures: u32,
    /// `auth.throttle.addressFailures`.
    pub throttle_address_failures: u32,
    /// `auth.throttle.windowMinutes`.
    pub throttle_window_minutes: u32,
    /// `auth.throttle.mailsPerHour`.
    pub throttle_mails_per_hour: u32,
    /// `auth.throttle.packageSessions`: class K by client address, in 15 minutes.
    pub throttle_package_sessions: u32,
    /// `auth.throttle.packageCodesPerEmail`: class K by normal-form email, in `auth.throttle.windowMinutes`.
    pub throttle_package_codes_per_email: u32,
    /// `auth.packageSessions.maxPerUser`: the most live package sessions of one user and one package (R21). A start
    /// over it ends the oldest.
    pub package_sessions_max_per_user: u32,
    /// `auth.resetMinutes`.
    pub reset_minutes: u32,
    /// `auth.verifyHours`.
    pub verify_hours: u32,
    /// `auth.emailChangeMinutes`.
    pub email_change_minutes: u32,
    /// `auth.inviteDays`.
    pub invite_days: u32,
    /// `auth.otp.enabled`.
    pub otp_enabled: bool,
    /// `auth.otp.minutes`.
    pub otp_minutes: u32,
    /// `auth.mfa.verifyMinutes`.
    pub mfa_verify_minutes: u32,
    /// `auth.mfa.enrolMinutes`.
    pub mfa_enrol_minutes: u32,
    /// `auth.stepUpMinutes`.
    pub step_up_minutes: u32,
    /// `auth.impersonation.minutes`.
    pub impersonation_minutes: u32,
    /// `auth.impersonation.notice`.
    pub impersonation_notice: bool,
    /// `auth.apiTokens.defaultDays`.
    pub api_tokens_default_days: u32,
    /// `auth.apiTokens.maxPerUser`.
    pub api_tokens_max_per_user: u32,
    /// `http.csp`: the added sources of each directive.
    pub csp: BTreeMap<String, Vec<String>>,
    /// `auth.app.scheme` and `auth.app.link`: the hand-off of a mail link to the native app; `None` when it is off.
    pub app: Option<AppLink>,
    /// `operator.permissions`: the operator groups of each role.
    pub operator_permissions: OperatorPermissions,
    /// `api.tokenStepUp`.
    pub api_token_step_up: TokenStepUp,
    /// The client secrets of `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET` (spec 20.1): not a setting of spec 24.3, and
    /// never stored.
    pub provider_secrets: ProviderSecrets,
}

/// How a person signs in (`auth.signInWith`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInWith {
    /// With the email address.
    Email,
    /// With the username.
    Username,
}

/// The URL templates of `auth.urls.*`, each checked by [`Template::parse`]; `None` when the app set none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthUrls {
    /// `auth.urls.reset`.
    pub reset: Option<Template>,
    /// `auth.urls.verify`.
    pub verify: Option<Template>,
    /// `auth.urls.emailChange`.
    pub email_change: Option<Template>,
    /// `auth.urls.invite`.
    pub invite: Option<Template>,
    /// `auth.urls.setup`.
    pub setup: Option<Template>,
    /// `auth.urls.oauthReturn`.
    pub oauth_return: Option<Template>,
    /// `auth.urls.oauthReturnNative`.
    pub oauth_return_native: Option<Template>,
}

/// A parsed value.
#[derive(Debug, Clone)]
enum Parsed {
    None,
    Int(u32),
    Bool(bool),
    Text(String),
    Template(Template),
    List(Vec<String>),
    Cidrs(Vec<IpNet>),
    Csp(BTreeMap<String, Vec<String>>),
    Permissions(OperatorPermissions),
    StepUp(TokenStepUp),
}

fn problem(key: &str, source: &Source, what: impl std::fmt::Display) -> AuthError {
    AuthError::invalid_config(format!("the setting {key} ({}): {what}", source.describe(key)))
}

/// True for a role name: `[a-z][a-z0-9_]*`, at most 32 characters.
fn is_role(name: &str) -> bool {
    name.len() <= 32
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl AuthSettings {
    /// The 52 start-time keys: the 50 keys of spec 24.3 (the rows 1, 2, 4 to 45, and 49 to 54, in row order, but row 54,
    /// `auth.refreshPreviousMaxSeconds`, comes after row 18), then the two keys of the operator functions (plan G16
    /// PR 2), `operator.permissions` and `api.tokenStepUp`. The parse of `operator.permissions` reads `auth.roles`, so
    /// it comes after it.
    pub const KEYS: &'static [SettingKey] = &[
        SettingKey { key: "http.publicUrl", kind: SettingKind::PublicUrl, default: "", from_package_json: false },
        SettingKey { key: "http.trustedProxy", kind: SettingKind::Cidrs, default: "", from_package_json: false },
        key("auth.signInWith", SettingKind::SignInWith, "email"),
        key("auth.roles", SettingKind::Roles, "member"),
        key("auth.managerRoles", SettingKind::RoleList, ""),
        key("auth.firstRole", SettingKind::Role, ""),
        key("auth.apiTokenPrefix", SettingKind::Prefix, "fb_pat"),
        key("auth.issuerName", SettingKind::Name, ""),
        key("auth.urls.reset", SettingKind::Template, ""),
        key("auth.urls.verify", SettingKind::Template, ""),
        key("auth.urls.emailChange", SettingKind::Template, ""),
        key("auth.urls.invite", SettingKind::Template, ""),
        key("auth.urls.setup", SettingKind::Template, ""),
        key("auth.urls.oauthReturn", SettingKind::Template, ""),
        key("auth.urls.oauthReturnNative", SettingKind::NativeTemplate, ""),
        int("auth.accessTokenSeconds", "600", 60, 3600),
        int("auth.refreshGraceSeconds", "60", 0, 120),
        int("auth.refreshPreviousMaxSeconds", "604800", 0, 2_592_000),
        int("auth.sessionIdleDays", "30", 1, 3650),
        int("auth.sessionMaxDays", "180", 1, 3650),
        int("auth.sessionKeepDays", "30", 1, 3650),
        int("auth.eventKeepDays", "365", 1, 3650),
        int("auth.passwordMinLength", "12", 8, 256),
        int("auth.argon2.memoryKiB", "19456", 19456, 4_194_304),
        int("auth.argon2.iterations", "2", 2, 100),
        int("auth.argon2.lanes", "1", 1, 16),
        int("auth.hashConcurrency", "2", 1, 16),
        int("auth.throttle.accountFailures", "10", 1, 1000),
        int("auth.throttle.addressFailures", "30", 1, 10_000),
        int("auth.throttle.windowMinutes", "15", 1, 1440),
        int("auth.throttle.mailsPerHour", "3", 1, 100),
        int("auth.resetMinutes", "30", 1, 1440),
        int("auth.verifyHours", "24", 1, 720),
        int("auth.emailChangeMinutes", "30", 1, 1440),
        int("auth.inviteDays", "7", 1, 365),
        key("auth.otp.enabled", SettingKind::Bool, "false"),
        int("auth.otp.minutes", "10", 1, 10),
        int("auth.mfa.verifyMinutes", "5", 1, 60),
        int("auth.mfa.enrolMinutes", "15", 1, 60),
        int("auth.stepUpMinutes", "10", 1, 60),
        int("auth.impersonation.minutes", "60", 1, IMPERSONATION_MAX_MINUTES),
        key("auth.impersonation.notice", SettingKind::Bool, "true"),
        int("auth.apiTokens.defaultDays", "90", 1, 3650),
        int("auth.apiTokens.maxPerUser", "50", 1, 1000),
        key("http.csp", SettingKind::Csp, "{}"),
        key("auth.app.scheme", SettingKind::AppScheme, ""),
        key("auth.app.link", SettingKind::AppLink, ""),
        int("auth.throttle.packageSessions", "30", 1, 100_000),
        int("auth.throttle.packageCodesPerEmail", "5", 1, 1000),
        int("auth.packageSessions.maxPerUser", "1000", 1, 100_000),
        key("operator.permissions", SettingKind::OperatorPermissions, "{}"),
        key("api.tokenStepUp", SettingKind::TokenStepUp, "required"),
    ];

    /// The env name of a key: `FERROBASE_`, then each part in capitals with `_` between, and `_` before each capital
    /// of a camel-case part (`auth.passwordMinLength` is `FERROBASE_AUTH_PASSWORD_MIN_LENGTH`).
    #[must_use]
    pub fn env_name(key: &str) -> String {
        ferrobase_config::Registry::env_name(key)
    }

    /// The variable of the client secret of the provider `id` (spec 20.1): `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET`.
    #[must_use]
    pub fn provider_secret_env(id: &str) -> String {
        format!("{PROVIDER_SECRET_PREFIX}{}{PROVIDER_SECRET_SUFFIX}", id.to_ascii_uppercase())
    }

    /// The origin of the public URL, such as `https://app.example.com:8443`.
    #[must_use]
    pub fn public_origin(&self) -> String {
        self.public_url.origin().ascii_serialization()
    }

    /// The trusted proxy ranges that hold each address of their family (`0.0.0.0/0`, `::/0`): with one, each client
    /// can set its own address in `X-Forwarded-For`. `serve` logs a warning for each at start.
    #[must_use]
    pub fn open_trusted_proxies(&self) -> Vec<String> {
        self.trusted_proxies.iter().filter(|range| range.prefix_len() == 0).map(ToString::to_string).collect()
    }

    /// The rank of a role: its index in `auth.roles` (0 is the highest), or `roles.len()` for a role not in the list.
    #[must_use]
    pub fn role_rank(&self, role: &str) -> usize {
        self.roles.iter().position(|each| each == role).unwrap_or(self.roles.len())
    }

    /// Loads the settings from `sources`, in the order of spec 24.1.
    ///
    /// # Errors
    ///
    /// `invalid_config`, with a message that names the key and the source: a value of a wrong type or out of its range,
    /// an unknown key, an unknown `FERROBASE_AUTH_*`, `FERROBASE_HTTP_*`, `FERROBASE_OPERATOR_*` or `FERROBASE_API_*`
    /// name, a secret in `package.json` or `--set`, and a deployment value in `package.json`. `invalid_request` for a missing public URL.
    pub fn load(layers: &Layers, registry: &Registry) -> AuthResult<AuthSettings> {
        check_secret_names(layers)?;
        check_package_shape(&layers.package_json)?;
        layers.check(registry).map_err(|error| AuthError::invalid_config(error.message))?;
        let raw = |key: &str| layers.raw(registry, key);
        let settings = Self::from_raw(&raw, provider_secrets(&layers.env)?)?;
        // Owner answer O7: the app itself can turn the step-up of API tokens off. The operator of the deployment did
        // not choose it, so the start says it.
        let step_up_key = "api.tokenStepUp";
        let chosen_by = match raw(step_up_key) {
            Some((_, Source::Package)) => Some("package.json"),
            Some((_, Source::Stored)) => Some("the database"),
            _ => None,
        };
        if let (TokenStepUp::Off, Some(source)) = (settings.api_token_step_up, chosen_by) {
            tracing::warn!(
                event = "api_token_step_up_off",
                key = step_up_key,
                source,
                "api_token_step_up_off: the setting {step_up_key} is off in {source}: an API token with the scope admin \
                 makes operator changes with no step-up grant"
            );
        }
        Ok(settings)
    }

    /// The `KeySpec` of each key of [`Self::KEYS`]. `http.trustedProxy` and `http.publicUrl` are keys of the shard (plan
    /// 9-1, ruling 8 and the final ruling M6): the supervisor is the proxy of each org of a shard, and it owns the host
    /// name of each org. Each other key is of the org.
    pub fn key_specs() -> impl Iterator<Item = KeySpec> {
        Self::KEYS.iter().map(|setting| KeySpec {
            key: setting.key,
            place: if setting.from_package_json { Place::Start } else { Place::Deployment },
            repeat: setting.key == "http.trustedProxy",
            level: if matches!(setting.key, "http.trustedProxy" | "http.publicUrl") { Level::Shard } else { Level::Org },
        })
    }

    /// The named flags of `serve` for the keys of auth, by key: the layers name the flag in a message.
    #[must_use]
    pub fn flag_names() -> BTreeMap<String, String> {
        [("http.publicUrl", "--public-url"), ("http.trustedProxy", "--trusted-proxy")]
            .into_iter()
            .map(|(key, flag)| (key.to_string(), flag.to_string()))
            .collect()
    }

    /// The registry of the keys of auth and the family of the provider secrets.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn test_registry() -> Registry {
        let mut registry = Registry::new(Self::key_specs()).unwrap_or_else(|error| panic!("{}", error.message));
        registry.allow_env_family(PROVIDER_SECRET_PREFIX, PROVIDER_SECRET_SUFFIX);
        registry
    }

    fn from_raw(raw: &dyn Fn(&str) -> Option<(Raw, Source)>, provider_secrets: ProviderSecrets) -> AuthResult<AuthSettings> {
        let mut parsed: BTreeMap<&'static str, Parsed> = BTreeMap::new();
        // The public URL first: the templates and the issuer name depend on it.
        let public = match raw("http.publicUrl") {
            Some((value, source)) => parse_public_url(&value, &source)?,
            None => {
                // A missing input of the operator, not a storage failure (review 11, item 6).
                return Err(AuthError::new(
                    "invalid_request",
                    400,
                    // Not every command has the flag (`seed` has none): the message names the setting first.
                    "the public URL (the setting http.publicUrl) is not set: set FERROBASE_HTTP_PUBLIC_URL, or publicUrl in \
                     the [http] section of the configuration file; serve and the commands that have the flag also take \
                     --public-url <url>",
                ));
            }
        };
        let mut context = Context { public: &public, roles: Vec::new() };
        for setting in Self::KEYS {
            if setting.key == "http.publicUrl" {
                continue;
            }
            let (value, source) = match raw(setting.key) {
                Some(found) => found,
                None => {
                    (Raw::Texts(if setting.default.is_empty() { Vec::new() } else { vec![setting.default.to_string()] }), Source::Default)
                }
            };
            let value = parse(setting, &value, &source, &context)?;
            if let (SettingKind::Roles, Parsed::List(roles)) = (setting.kind, &value) {
                context.roles.clone_from(roles);
            }
            parsed.insert(setting.key, value);
        }
        let int = |key: &str| match parsed.get(key) {
            Some(Parsed::Int(value)) => *value,
            _ => 0,
        };
        let flag = |key: &str| matches!(parsed.get(key), Some(Parsed::Bool(true)));
        let text = |key: &str| match parsed.get(key) {
            Some(Parsed::Text(value)) => Some(value.clone()),
            _ => None,
        };
        let template = |key: &str| match parsed.get(key) {
            Some(Parsed::Template(value)) => Some(value.clone()),
            _ => None,
        };
        let list = |key: &str| match parsed.get(key) {
            Some(Parsed::List(value)) => value.clone(),
            _ => Vec::new(),
        };
        let roles = list("auth.roles");
        let app = app_link(raw, text("auth.app.scheme"), text("auth.app.link"), &public)?;
        let settings = AuthSettings {
            trusted_proxies: match parsed.get("http.trustedProxy") {
                Some(Parsed::Cidrs(value)) => value.clone(),
                _ => Vec::new(),
            },
            sign_in_with: if text("auth.signInWith").as_deref() == Some("username") { SignInWith::Username } else { SignInWith::Email },
            first_role: text("auth.firstRole").or_else(|| roles.first().cloned()).unwrap_or_default(),
            owner_role: text("auth.firstRole"),
            manager_roles: list("auth.managerRoles"),
            roles,
            api_token_prefix: text("auth.apiTokenPrefix").unwrap_or_default(),
            issuer_name: text("auth.issuerName").unwrap_or_else(|| public.host_str().unwrap_or_default().to_string()),
            urls: AuthUrls {
                reset: template("auth.urls.reset"),
                verify: template("auth.urls.verify"),
                email_change: template("auth.urls.emailChange"),
                invite: template("auth.urls.invite"),
                setup: template("auth.urls.setup"),
                oauth_return: template("auth.urls.oauthReturn"),
                oauth_return_native: template("auth.urls.oauthReturnNative"),
            },
            access_token_seconds: int("auth.accessTokenSeconds"),
            refresh_grace_seconds: int("auth.refreshGraceSeconds"),
            refresh_previous_max_seconds: int("auth.refreshPreviousMaxSeconds"),
            session_idle_days: int("auth.sessionIdleDays"),
            session_max_days: int("auth.sessionMaxDays"),
            session_keep_days: int("auth.sessionKeepDays"),
            event_keep_days: int("auth.eventKeepDays"),
            password_min_length: int("auth.passwordMinLength"),
            argon2_memory_kib: int("auth.argon2.memoryKiB"),
            argon2_iterations: int("auth.argon2.iterations"),
            argon2_lanes: int("auth.argon2.lanes"),
            hash_concurrency: int("auth.hashConcurrency"),
            throttle_account_failures: int("auth.throttle.accountFailures"),
            throttle_address_failures: int("auth.throttle.addressFailures"),
            throttle_window_minutes: int("auth.throttle.windowMinutes"),
            throttle_mails_per_hour: int("auth.throttle.mailsPerHour"),
            throttle_package_sessions: int("auth.throttle.packageSessions"),
            throttle_package_codes_per_email: int("auth.throttle.packageCodesPerEmail"),
            package_sessions_max_per_user: int("auth.packageSessions.maxPerUser"),
            reset_minutes: int("auth.resetMinutes"),
            verify_hours: int("auth.verifyHours"),
            email_change_minutes: int("auth.emailChangeMinutes"),
            invite_days: int("auth.inviteDays"),
            otp_enabled: flag("auth.otp.enabled"),
            otp_minutes: int("auth.otp.minutes"),
            mfa_verify_minutes: int("auth.mfa.verifyMinutes"),
            mfa_enrol_minutes: int("auth.mfa.enrolMinutes"),
            step_up_minutes: int("auth.stepUpMinutes"),
            impersonation_minutes: int("auth.impersonation.minutes"),
            impersonation_notice: flag("auth.impersonation.notice"),
            api_tokens_default_days: int("auth.apiTokens.defaultDays"),
            api_tokens_max_per_user: int("auth.apiTokens.maxPerUser"),
            csp: match parsed.get("http.csp") {
                Some(Parsed::Csp(value)) => value.clone(),
                _ => BTreeMap::new(),
            },
            app,
            operator_permissions: match parsed.get("operator.permissions") {
                Some(Parsed::Permissions(value)) => value.clone(),
                _ => OperatorPermissions::default(),
            },
            api_token_step_up: match parsed.get("api.tokenStepUp") {
                Some(Parsed::StepUp(value)) => *value,
                _ => TokenStepUp::Required,
            },
            public_url: public,
            provider_secrets,
        };
        if settings.session_idle_days > settings.session_max_days {
            let source = raw("auth.sessionIdleDays").map_or(Source::Default, |(_, source)| source);
            return Err(problem("auth.sessionIdleDays", &source, "is above auth.sessionMaxDays"));
        }
        Ok(settings)
    }
}

/// The hand-off to the app of the parsed `auth.app.scheme` and `auth.app.link`: both or neither. With one and not the
/// other, the start fails: a scheme with no link, or a link with no scheme, would send no mail to the app, and the
/// operator would not see why.
fn app_link(
    raw: &dyn Fn(&str) -> Option<(Raw, Source)>,
    scheme: Option<String>,
    link: Option<String>,
    public: &Url,
) -> AuthResult<Option<AppLink>> {
    let (scheme_key, link_key) = ("auth.app.scheme", "auth.app.link");
    let source = |key: &str| raw(key).map_or(Source::Default, |(_, source)| source);
    match (scheme, link) {
        (None, None) => Ok(None),
        (Some(_), None) => Err(problem(scheme_key, &source(scheme_key), "is set, but auth.app.link is not: set both, or neither")),
        (None, Some(_)) => Err(problem(link_key, &source(link_key), "is set, but auth.app.scheme is not: set both, or neither")),
        (Some(scheme), Some(link)) => {
            let origin = public.origin().ascii_serialization();
            let app = AppLink::parse(&scheme, &link, &origin).map_err(|error| problem(link_key, &source(link_key), error.message))?;
            Ok(Some(app))
        }
    }
}

/// What the parse of a value needs to know about the other settings.
struct Context<'a> {
    public: &'a Url,
    roles: Vec<String>,
}

fn setting_of(key: &str) -> Option<&'static SettingKey> {
    AuthSettings::KEYS.iter().find(|setting| setting.key == key)
}

/// Refuses a key of a flag, of the configuration file or of `package.json` whose last part names a secret, also below
/// an unknown key such as `auth.providers.<id>` (spec 20.1). It runs before the checks of the layers, which would name
/// an unknown key first. The messages name the key and the source, never the value.
///
/// # Errors
///
/// `invalid_config`, with the 1c text "is a secret", for a secret key in a flag, in `--set` or in the file.
pub fn check_secret_names(layers: &Layers) -> AuthResult<()> {
    for (name, _) in layers.flags.iter().chain(&layers.set_flags) {
        if is_secret(name) {
            let source = Source::Flag(format!("--set {name}"));
            return Err(AuthError::invalid_config(format!(
                "the setting {name} ({}) is a secret: give it in the environment or the .env file, not on the command line",
                source.describe(name)
            )));
        }
    }
    let secret_in_file = layers.file.as_ref().and_then(|file| file.entries().keys().find(|name| is_secret(name)).map(|name| (file, name)));
    if let Some((file, name)) = secret_in_file {
        let source = Source::File(file.path().to_path_buf());
        return Err(AuthError::invalid_config(format!(
            "the setting {name} ({}) is a secret: give it in the environment or the .env file, not in the configuration file",
            source.describe(name)
        )));
    }
    Ok(())
}

fn is_secret(key: &str) -> bool {
    key.rsplit('.').next().is_some_and(|last| SECRET_NAMES.contains(&last))
}

/// The path of the first secret key at `path` or below it in `value`, or `None`.
fn secret_below(path: &str, value: &Value) -> Option<String> {
    if is_secret(path) {
        return Some(path.to_string());
    }
    value.as_object()?.iter().find_map(|(name, child)| secret_below(&format!("{path}.{name}"), child))
}

/// The prefix and the suffix of the variable of a provider's client secret (spec 20.1).
pub const PROVIDER_SECRET_PREFIX: &str = "FERROBASE_AUTH_PROVIDER_";
/// See [`PROVIDER_SECRET_PREFIX`].
pub const PROVIDER_SECRET_SUFFIX: &str = "_CLIENT_SECRET";

/// The client secrets of the providers from the process env and the `.env` file (spec 20.1), by provider id. They win
/// over a stored secret and are never stored. The `Debug` text has the ids only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProviderSecrets(BTreeMap<String, Zeroizing<String>>);

impl ProviderSecrets {
    /// The secret of the provider `id`.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Zeroizing<String>> {
        self.0.get(id)
    }

    /// True when no variable gives a secret.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ProviderSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

/// The provider secrets of `env`. A name of the form of a provider secret whose middle part is not a provider id in
/// capitals stops the load.
fn provider_secrets(env: &EnvValues) -> AuthResult<ProviderSecrets> {
    let mut found = BTreeMap::new();
    for (name, source) in env.names() {
        let Some(rest) = name.strip_prefix(PROVIDER_SECRET_PREFIX) else { continue };
        if !name.ends_with(PROVIDER_SECRET_SUFFIX) {
            continue;
        }
        let place = match source {
            EnvSource::Process => "the process environment",
            EnvSource::Supervisor => "the env file of the supervisor",
            EnvSource::File => "the .env file",
        };
        let id = rest.strip_suffix(PROVIDER_SECRET_SUFFIX).map(str::to_ascii_lowercase);
        let fits =
            id.as_deref().is_some_and(|id| crate::oidc::providers::is_provider_id(id) && rest.bytes().all(|b| !b.is_ascii_lowercase()));
        let Some(id) = id.filter(|_| fits) else {
            return Err(AuthError::invalid_config(format!(
                "{name} of {place} does not name a provider id: the form is {PROVIDER_SECRET_PREFIX}<ID>{PROVIDER_SECRET_SUFFIX}, with the id in capitals ([A-Z][A-Z0-9_]{{0,31}})"
            )));
        };
        if found.contains_key(&id) {
            continue;
        }
        // The process env first.
        if let Some((value, _)) = env.get(name) {
            found.insert(id, Zeroizing::new(value.to_string()));
        }
    }
    Ok(ProviderSecrets(found))
}

/// The shape of `"ferrobase"` in `package.json`: a `ferrobase` that is not an object, a key that is not in
/// [`AppKey::ALL`], a secret at any depth and an unknown setting are refused. The layers read the values; the places of
/// the keys (a deployment value) are theirs.
fn check_package_shape(package_json: &Value) -> AuthResult<()> {
    let not_an_object = |_: NotAnObject| AuthError::invalid_config("package.json ferrobase must be an object");
    // Each key that a part of Ferrobase reads; another key is a mistake, such as a setting in the wrong place.
    if let Some(unknown) = unknown_app_key(package_json).map_err(not_an_object)? {
        let names: Vec<&str> = AppKey::ALL.iter().map(|key| key.name()).collect();
        return Err(AuthError::invalid_config(format!(
            "package.json ferrobase.{unknown} is not a known key (the keys are {})",
            names.join(", ")
        )));
    }
    if let Some(auth) = app_key(package_json, AppKey::Auth).map_err(not_an_object)? {
        package_leaves("auth", auth)?;
    }
    // Each member of these sections is one setting: an object below one is a value (`http.csp`), not more keys.
    for section in [AppKey::Http, AppKey::Operator, AppKey::Api] {
        let Some(value) = app_key(package_json, section).map_err(not_an_object)? else { continue };
        let name = section.name();
        let Some(fields) = value.as_object() else {
            return Err(AuthError::invalid_config(format!("package.json ferrobase.{name} must be an object")));
        };
        for member in fields.keys() {
            let path = format!("{name}.{member}");
            if setting_of(&path).is_none() {
                return Err(AuthError::invalid_config(format!("package.json ferrobase.{path} is not a known setting")));
            }
        }
    }
    Ok(())
}

/// The settings in `ferrobase.auth` of `package.json`: each known key is a leaf, each other object is walked.
fn package_leaves(path: &str, value: &Value) -> AuthResult<()> {
    // A secret at any depth is named as a secret, also below an unknown key such as `auth.providers.<id>` (spec 20.1).
    if let Some(secret) = secret_below(path, value) {
        return Err(AuthError::invalid_config(format!(
            "package.json ferrobase.{secret} is a secret: give it in the environment or the .env file, never in package.json"
        )));
    }
    if setting_of(path).is_some() {
        return Ok(());
    }
    match value.as_object() {
        Some(fields) if path == "auth" || AuthSettings::KEYS.iter().any(|setting| setting.key.starts_with(&format!("{path}."))) => {
            fields.iter().try_for_each(|(name, child)| package_leaves(&format!("{path}.{name}"), child))
        }
        _ => Err(AuthError::invalid_config(format!("the setting {path} (package.json ferrobase.{path}) is not a known setting"))),
    }
}

/// Refuses URL text with a control character or a backslash. The URL parser drops a tab or a line end and reads a
/// backslash as `/`, so the text that an operator sees would not be the URL that the server uses.
fn plain_url_text(key: &str, text: &str, source: &Source) -> AuthResult<()> {
    if text.chars().any(|c| c.is_control() || c == '\\') {
        return Err(problem(key, source, "has a control character or a backslash; write the URL with neither"));
    }
    Ok(())
}

fn parse_public_url(raw: &Raw, source: &Source) -> AuthResult<Url> {
    let key = "http.publicUrl";
    let text = one_text(key, raw, source)?;
    plain_url_text(key, &text, source)?;
    let url = Url::parse(&text).map_err(|error| problem(key, source, format!("is not a URL ({error}); the flag is --public-url")))?;
    let fit = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    if !fit {
        return Err(problem(
            key,
            source,
            "must be an http or https origin with no path, such as https://app.example.com (the flag is --public-url)",
        ));
    }
    Ok(url)
}

/// The one text of a value that is not a list.
fn one_text(key: &str, raw: &Raw, source: &Source) -> AuthResult<String> {
    match raw {
        Raw::Texts(texts) if texts.len() > 1 => Err(problem(key, source, "takes one value, not a list")),
        Raw::Texts(texts) => Ok(texts.first().cloned().unwrap_or_default()),
        Raw::Json(Value::String(text)) => Ok(text.clone()),
        Raw::Json(Value::Number(number)) => Ok(number.to_string()),
        Raw::Json(Value::Bool(value)) => Ok(value.to_string()),
        Raw::Json(_) => Err(problem(key, source, "must be a text, a number or true or false")),
    }
}

/// A range in IPv4-mapped IPv6 form (`::ffff:a.b.c.d/96+n`) as the IPv4 range (`a.b.c.d/n`): the rule reads the canonical
/// form of a peer, so only the IPv4 range matches an IPv4 peer. A range wider than the mapped block stays as written.
fn canonical_range(range: IpNet) -> IpNet {
    let IpNet::V6(v6) = range else { return range };
    let Some(prefix) = v6.prefix_len().checked_sub(96) else { return range };
    let Some(address) = v6.network().to_ipv4_mapped() else { return range };
    ipnet::Ipv4Net::new(address, prefix).map_or(range, IpNet::V4)
}

/// The items of a list: the texts with `,` between, or a JSON array of texts.
fn list_items(key: &str, raw: &Raw, source: &Source) -> AuthResult<Vec<String>> {
    match raw {
        Raw::Texts(texts) => {
            Ok(texts.iter().flat_map(|text| text.split(',')).map(str::trim).filter(|item| !item.is_empty()).map(str::to_string).collect())
        }
        Raw::Json(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string).ok_or_else(|| problem(key, source, "must be a list of texts")))
            .collect(),
        Raw::Json(_) => Err(problem(key, source, "must be a list of texts")),
    }
}

fn parse(setting: &SettingKey, raw: &Raw, source: &Source, context: &Context<'_>) -> AuthResult<Parsed> {
    let key = setting.key;
    let empty = matches!(raw, Raw::Texts(texts) if texts.iter().all(String::is_empty));
    Ok(match setting.kind {
        // `load` parses the public URL first, apart from the others.
        SettingKind::PublicUrl => {
            parse_public_url(raw, source)?;
            Parsed::None
        }
        SettingKind::Cidrs => Parsed::Cidrs(
            list_items(key, raw, source)?
                .iter()
                .map(|item| {
                    item.parse::<IpNet>()
                        .map(canonical_range)
                        .map_err(|_| problem(key, source, format!("{item:?} is not a CIDR range such as 10.0.0.0/8")))
                })
                .collect::<AuthResult<_>>()?,
        ),
        SettingKind::SignInWith => {
            let text = one_text(key, raw, source)?;
            if !matches!(text.as_str(), "email" | "username") {
                return Err(problem(key, source, "must be email or username"));
            }
            Parsed::Text(text)
        }
        SettingKind::Roles => {
            let roles = list_items(key, raw, source)?;
            if roles.is_empty() {
                return Err(problem(key, source, "must name at least one role"));
            }
            check_roles(key, &roles, source)?;
            Parsed::List(roles)
        }
        SettingKind::RoleList => {
            let roles = list_items(key, raw, source)?;
            check_roles(key, &roles, source)?;
            if let Some(unknown) = roles.iter().find(|role| !context.roles.contains(role)) {
                return Err(problem(key, source, format!("{unknown:?} is not one of auth.roles")));
            }
            Parsed::List(roles)
        }
        SettingKind::Role if empty => Parsed::None,
        SettingKind::Role => {
            let role = one_text(key, raw, source)?;
            if !context.roles.contains(&role) {
                return Err(problem(key, source, format!("{role:?} is not one of auth.roles")));
            }
            Parsed::Text(role)
        }
        SettingKind::Prefix => {
            let prefix = one_text(key, raw, source)?;
            // Spec 22: `[a-z][a-z0-9_]{1,15}`, so 2 to 16 characters (review 28, item 3).
            let fit = (2..=16).contains(&prefix.len())
                && prefix.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                && prefix.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !fit {
                return Err(problem(key, source, "must match [a-z][a-z0-9_]{1,15}"));
            }
            Parsed::Text(prefix)
        }
        SettingKind::Name if empty => Parsed::None,
        SettingKind::Name => {
            let name = one_text(key, raw, source)?;
            if name.trim().is_empty() || name.chars().count() > 64 {
                return Err(problem(key, source, "must be a text of 1 to 64 characters"));
            }
            // The name goes into authenticator apps and mail; a control character could change what they show.
            if name.chars().any(char::is_control) {
                return Err(problem(key, source, "has a control character"));
            }
            Parsed::Text(name)
        }
        SettingKind::Template | SettingKind::NativeTemplate if empty => Parsed::None,
        SettingKind::Template | SettingKind::NativeTemplate => {
            let text = one_text(key, raw, source)?;
            let native = setting.kind == SettingKind::NativeTemplate;
            Parsed::Template(Template::parse(&text, context.public, native).map_err(|error| problem(key, source, error.message))?)
        }
        SettingKind::Int { min, max } => {
            let text = one_text(key, raw, source)?;
            let value: u32 =
                text.trim().parse().map_err(|_| problem(key, source, format!("must be a whole number from {min} to {max}")))?;
            if value < min || value > max {
                return Err(problem(key, source, format!("{value} is not in {min} to {max}")));
            }
            Parsed::Int(value)
        }
        SettingKind::Bool => match one_text(key, raw, source)?.as_str() {
            "true" => Parsed::Bool(true),
            "false" => Parsed::Bool(false),
            _ => return Err(problem(key, source, "must be true or false")),
        },
        SettingKind::Csp => Parsed::Csp(parse_csp(key, raw, source)?),
        SettingKind::AppScheme | SettingKind::AppLink if empty => Parsed::None,
        SettingKind::AppScheme => {
            let text = one_text(key, raw, source)?;
            Parsed::Text(crate::app_link::parse_scheme(&text).map_err(|error| problem(key, source, error.message))?)
        }
        // `from_raw` checks the link with the scheme, after each key is read.
        SettingKind::AppLink => Parsed::Text(one_text(key, raw, source)?),
        SettingKind::OperatorPermissions => Parsed::Permissions(parse_permissions(key, raw, source, context)?),
        SettingKind::TokenStepUp => {
            Parsed::StepUp(TokenStepUp::parse(&one_text(key, raw, source)?).ok_or_else(|| problem(key, source, "must be required or off"))?)
        }
    })
}

fn check_roles(key: &str, roles: &[String], source: &Source) -> AuthResult<()> {
    if let Some(bad) = roles.iter().find(|role| !is_role(role)) {
        return Err(problem(key, source, format!("{bad:?} is not a role name ([a-z][a-z0-9_]*, at most 32 characters)")));
    }
    for (index, role) in roles.iter().enumerate() {
        if roles[..index].contains(role) {
            return Err(problem(key, source, format!("{role:?} is in the list more than one time")));
        }
    }
    Ok(())
}

/// True for a source that `script-src` may take: `'self'`, a hash (`'sha256-…'`, `'sha384-…'`, `'sha512-…'`), or an
/// https host with no wildcard and no user name. A browser reads CSP keywords with no case, so the check has none.
/// Each other source (`*`, a scheme such as `https:` or `data:`, `'unsafe-…'`, `'strict-dynamic'`, a nonce) is refused.
fn script_source_ok(item: &str) -> bool {
    let lower = item.to_ascii_lowercase();
    if lower == "'self'" {
        return true;
    }
    for prefix in ["'sha256-", "'sha384-", "'sha512-"] {
        if let Some(rest) = lower.strip_prefix(prefix).and_then(|rest| rest.strip_suffix('\'')) {
            return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_'));
        }
    }
    if !lower.starts_with("https://") || item.contains(['*', '@']) {
        return false;
    }
    Url::parse(item).is_ok_and(|url| {
        url.scheme() == "https" && url.host_str().is_some_and(|host| !host.is_empty()) && url.query().is_none() && url.fragment().is_none()
    })
}

fn parse_csp(key: &str, raw: &Raw, source: &Source) -> AuthResult<BTreeMap<String, Vec<String>>> {
    let value = match raw {
        Raw::Texts(texts) if texts.len() > 1 => return Err(problem(key, source, "takes one JSON string, not a list")),
        Raw::Texts(texts) => {
            let text = texts.first().map_or("{}", String::as_str);
            ferrobase_json::from_str::<Value>(text).map_err(|_| problem(key, source, "must be a JSON object"))?
        }
        Raw::Json(value) => value.clone(),
    };
    let Some(fields) = value.as_object() else { return Err(problem(key, source, "must be an object of directives")) };
    let mut out = BTreeMap::new();
    for (directive, sources_value) in fields {
        if FIXED_DIRECTIVES.contains(&directive.as_str()) {
            return Err(problem(key, source, format!("cannot change the directive {directive}")));
        }
        if !CSP_DIRECTIVES.contains(&directive.as_str()) {
            return Err(problem(key, source, format!("{directive:?} is not a directive that it can add sources to")));
        }
        let Some(items) = sources_value.as_array() else {
            return Err(problem(key, source, format!("the sources of {directive} must be a list of texts")));
        };
        let mut list = Vec::new();
        for item in items {
            let Some(item) = item.as_str() else {
                return Err(problem(key, source, format!("the sources of {directive} must be a list of texts")));
            };
            // Printable ASCII only (a CSP source has no other character), and no separator of the header.
            if item.is_empty() || item.chars().any(|c| !c.is_ascii_graphic() || matches!(c, ';' | ',' | '"')) {
                return Err(problem(key, source, format!("{item:?} is not one source of {directive}")));
            }
            if directive == "script-src" && !script_source_ok(item) {
                return Err(problem(
                    key,
                    source,
                    format!(
                        "cannot add {item:?} to script-src: it takes only 'self', a hash ('sha256-…', 'sha384-…', 'sha512-…') \
                         and an https host with no wildcard"
                    ),
                ));
            }
            list.push(item.to_string());
        }
        out.insert(directive.clone(), list);
    }
    Ok(out)
}

/// The members of a JSON object in text order, a key two times included: a `Value` keeps only the last of two, so a
/// role two times would pass in silence.
struct Members(Vec<(String, Value)>);

impl<'de> serde::Deserialize<'de> for Members {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Members, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Members;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Members, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry::<String, Value>()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

/// The groups of each role of `operator.permissions`: one JSON text, or an object of `package.json`. A refusal names the
/// key and the source, and no role or group of the value (ruling 5).
fn parse_permissions(key: &str, raw: &Raw, source: &Source, context: &Context<'_>) -> AuthResult<OperatorPermissions> {
    let shape = "must be an object of roles to lists of groups";
    let roles: Vec<(String, Value)> = match raw {
        Raw::Texts(texts) if texts.len() > 1 => return Err(problem(key, source, "takes one JSON string, not a list")),
        Raw::Texts(texts) => {
            let text = texts.first().map_or("{}", String::as_str);
            ferrobase_json::from_str::<Members>(text).map_err(|_| problem(key, source, shape))?.0
        }
        // A `package.json` object has each key one time: its parse kept the last of two.
        Raw::Json(Value::Object(fields)) => fields.iter().map(|(role, groups)| (role.clone(), groups.clone())).collect(),
        Raw::Json(_) => return Err(problem(key, source, shape)),
    };
    let mut out = BTreeMap::new();
    for (role, groups) in &roles {
        if !context.roles.contains(role) {
            return Err(problem(key, source, "names a role that is not in auth.roles"));
        }
        if out.contains_key(role) {
            return Err(problem(key, source, "names a role two times"));
        }
        let Some(names) = groups.as_array() else { return Err(problem(key, source, shape)) };
        let mut set = GroupSet::default();
        for name in names {
            let Some(name) = name.as_str() else { return Err(problem(key, source, shape)) };
            let Some(group) = OperatorGroup::parse(name) else {
                return Err(problem(key, source, "names a group that is not known"));
            };
            if !set.insert(group) {
                return Err(problem(key, source, "names a group two times"));
            }
        }
        out.insert(role.clone(), set);
    }
    Ok(OperatorPermissions::new(out))
}

/// The org settings: rows of `_settings`, which a superuser changes while the server runs (spec 24.2).
pub struct OrgSettings;

impl OrgSettings {
    /// The org setting `requireMfa` (spec 19.2); false with no row.
    ///
    /// # Errors
    ///
    /// `storage` on a database error, or a stored value that is not a bool.
    pub fn require_mfa(db: &ferrobase_data::Database) -> AuthResult<bool> {
        db.auth_read(|conn| Ok(Self::require_mfa_in(conn)))
            .map_err(|error| AuthError::storage(format!("the org setting requireMfa cannot be read: {error}")))?
    }

    /// [`OrgSettings::require_mfa`], read on `conn` (a write transaction of the caller).
    ///
    /// # Errors
    ///
    /// As [`OrgSettings::require_mfa`].
    pub(crate) fn require_mfa_in(conn: &rusqlite::Connection) -> AuthResult<bool> {
        use rusqlite::OptionalExtension as _;
        let stored: Option<String> = conn
            .query_row("SELECT value FROM _settings WHERE key = 'requireMfa'", [], |r| r.get(0))
            .optional()
            .map_err(|error| AuthError::storage(format!("the org setting requireMfa cannot be read: {error}")))?;
        match stored.map(|text| ferrobase_json::from_str::<Value>(&text)) {
            None => Ok(false),
            Some(Ok(Value::Bool(on))) => Ok(on),
            Some(_) => Err(AuthError::storage("the org setting requireMfa is not a bool")),
        }
    }

    /// Writes the org setting `key` in the transaction `tx`, at the time `now` (milliseconds).
    ///
    /// # Errors
    ///
    /// `storage` on a database error.
    pub fn set(tx: &rusqlite::Transaction<'_>, key: &str, value: &Value, now: i64) -> AuthResult<()> {
        tx.execute(
            "INSERT INTO _settings (key, value, updated_at, updated_by) VALUES (?1, ?2, ?3, NULL)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at, updated_by = NULL",
            rusqlite::params![key, value.to_string(), now],
        )
        .map_err(|error| AuthError::storage(format!("the org setting {key} cannot be written: {error}")))?;
        Ok(())
    }
}
