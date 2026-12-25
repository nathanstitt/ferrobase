//! The seed call (plan 4d, Task 4): what a seed of a package needs from the binary (`SeedServices`), the types of its
//! arguments and answers, and the side requests `seed.users.*` and `seed.asset` that serve `ctx.users` and `ctx.assets`.
//!
//! A seed call is a top-level call `TopTarget::Seed`. Only its attempt serves these requests, and it takes the package
//! and the run from the call, never from the JS: a seed of one package cannot act for another one, or for another run.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ::bytes::Bytes;
use ferrobase_data::PackageName;
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use crate::side::{SideContext, SideKind, error_message, unavailable_here};

/// The name of an environment (ruling 13): `^[a-z][a-z0-9-]{0,31}$`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SeedEnv(String);

/// The most bytes of the name of an environment.
const MAX_ENV_BYTES: usize = 32;

impl SeedEnv {
    /// The name `text`.
    ///
    /// # Errors
    ///
    /// `seed_env_name` with the rule, when `text` does not match `^[a-z][a-z0-9-]{0,31}$`.
    pub fn parse(text: &str) -> Result<SeedEnv, SeedServiceError> {
        let mut bytes = text.bytes();
        let first = bytes.next().is_some_and(|byte| byte.is_ascii_lowercase());
        let rest = bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if first && rest && text.len() <= MAX_ENV_BYTES {
            return Ok(SeedEnv(text.to_string()));
        }
        Err(SeedServiceError::new(
            "seed_env_name",
            "the name of an environment is 1 to 32 characters: a lower-case letter, then lower-case letters, digits and hyphens",
        ))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a seed call knows of its run: the environment, the run number of `_seed_runs` and the anchor of the seed clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedRunInfo {
    /// The environment of the run.
    pub env: SeedEnv,
    /// The number of the run in `_seed_runs`.
    pub run: i64,
    /// The anchor of `ctx.clock`: the same for each package of the run.
    pub clock: SeedClockInfo,
}

/// The anchor of the seed clock of a run (plan seed dates, ruling 10). A JS seed gets it as `ctx.clock`; the JS checks
/// each value again when a seed calls `ctx.clock.at` or `ctx.clock.dayAt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedClockInfo {
    /// The anchor day, `YYYY-MM-DD`: the UTC day of the start of the seed clock.
    pub day: String,
    /// Midnight of the anchor day is UTC midnight minus this number of minutes (`seed.utcOffsetMinutes`).
    pub utc_offset_minutes: i16,
}

/// A future that the seed services give.
pub type SeedFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The arguments of `ctx.users.create` (ruling 12). Its `Debug` shows no password.
pub struct SeedUserArgs {
    /// The id of the user; `None` gives `seed_user_id(email)`.
    pub id: Option<String>,
    /// The email address.
    pub email: String,
    /// The role of the user.
    pub role: String,
    /// The display name.
    pub name: Option<String>,
    /// The user name.
    pub username: Option<String>,
    /// True for a superuser.
    pub superuser: bool,
    /// True for a demo user of the seed's package (the package-sessions design, R10): the user gets the demo marker.
    pub demo: bool,
    /// The password; zeroed at its drop. Only a demo user may have none.
    pub password: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for SeedUserArgs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SeedUserArgs")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("role", &self.role)
            .field("name", &self.name)
            .field("username", &self.username)
            .field("superuser", &self.superuser)
            .field("demo", &self.demo)
            .finish_non_exhaustive()
    }
}

/// A user, as `ctx.users` gives it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SeedUser {
    /// The id.
    pub id: String,
    /// The email address.
    pub email: String,
    /// The display name.
    pub name: String,
    /// The user name.
    pub username: Option<String>,
    /// The role.
    pub role: String,
    /// True for a superuser.
    pub superuser: bool,
}

/// A user of a page of `ctx.users.list`, and whether some (package, environment) owns it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SeedUserListed {
    /// The user.
    #[serde(flatten)]
    pub user: SeedUser,
    /// True when some (package, environment) owns the user in `_seeded`.
    pub seeded: bool,
}

/// A refusal of the seed services: a stable code and a text that never holds a password.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct SeedServiceError {
    /// The stable code.
    pub code: String,
    /// What is wrong.
    pub message: String,
}

impl SeedServiceError {
    /// An error with `code` and `message`.
    #[must_use]
    pub fn new(code: &str, message: &str) -> SeedServiceError {
        SeedServiceError { code: code.to_string(), message: message.to_string() }
    }
}

/// What the binary gives a seed call (rulings 11, 12).
pub trait SeedServices: Send + Sync {
    /// Creates or sets back the user, and marks it in `_seeded` for (`package`, `run.env`). A deleted row that holds the id
    /// is purged first when (`package`, `run.env`) is one of its seed owners; else `seed_user_seeded_by_other`, or
    /// `seed_user_deleted` when no seed made it.
    fn create_user(&self, package: PackageName, run: SeedRunInfo, args: SeedUserArgs) -> SeedFuture<Result<SeedUser, SeedServiceError>>;

    /// The user with the email address `email`, or `None`.
    fn user(&self, email: String) -> SeedFuture<Result<Option<SeedUser>, SeedServiceError>>;

    /// A page of users in id order, at most `limit` (1 to 1000); `seeded: Some(false)` gives the users that no (package,
    /// env) owns, `Some(true)` the ones that some (package, env) owns (ruling 36).
    fn users(&self, seeded: Option<bool>, after: Option<String>, limit: u16) -> SeedFuture<Result<Vec<SeedUserListed>, SeedServiceError>>;

    /// Deletes the user `email` (`seed_user_seeded_by_other` when another (package, env) than (`package`, `run.env`)
    /// owns it; `Ok(false)` for no such user).
    fn delete_user(&self, package: PackageName, run: SeedRunInfo, email: String) -> SeedFuture<Result<bool, SeedServiceError>>;

    /// The bytes of `packages/<package>/seed-assets/<path>`.
    fn asset(&self, package: PackageName, path: String) -> SeedFuture<Result<Bytes, SeedServiceError>>;
}

/// What the attempt of a seed call gives the side requests of `ctx.users` and `ctx.assets`: the package and the run of the
/// call. `services` is `None` when the pool has none attached.
pub(crate) struct SeedAttempt {
    pub(crate) package: PackageName,
    pub(crate) run: SeedRunInfo,
    pub(crate) services: Option<Arc<dyn SeedServices>>,
}

/// The answer of a seed request: its text and the bytes of an asset.
pub(crate) type Served = (String, Option<Bytes>);

/// A seed request that passed the checks that need no services: the work that answers it.
pub(crate) type Work = SeedFuture<Served>;

/// The refusal of a seed request of a call that is no seed.
pub(crate) fn only_a_seed() -> String {
    unavailable_here("only a seed can call ctx.users and ctx.assets".to_string())
}

/// The refusal of a request that a seed does not make: it must give the same rows at each run.
pub(crate) fn refused_in_a_seed(kind: SideKind) -> String {
    unavailable_here(format!("{} does not work in a seed: a seed must give the same rows at each run", kind.name()))
}

/// True for the kinds that a seed call refuses (ruling 10).
pub(crate) fn is_refused_in_a_seed(kind: SideKind) -> bool {
    matches!(kind, SideKind::Fetch | SideKind::Timer | SideKind::MailSend | SideKind::MailLimits | SideKind::PushSend)
}

fn invalid(message: &str) -> String {
    error_message("invalid_request", message)
}

fn refusal(error: &SeedServiceError) -> String {
    error_message(&error.code, &error.message)
}

/// The text field `field` of `json`: `None` when absent or null; a refusal for any other value than a text.
fn optional_text(json: &Map<String, Value>, field: &str, most: usize) -> Result<Option<String>, String> {
    match json.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if text.len() <= most => Ok(Some(text.clone())),
        Some(Value::String(_)) => Err(invalid(&format!("{field} is at most {most} bytes"))),
        Some(_) => Err(invalid(&format!("{field} is a text"))),
    }
}

/// The text field `field` of `json`, of 1 to `most` bytes.
fn required_text(json: &Map<String, Value>, field: &str, most: usize) -> Result<String, String> {
    match optional_text(json, field, most)? {
        Some(text) if !text.is_empty() => Ok(text),
        _ => Err(invalid(&format!("{field} is a text of 1 to {most} bytes"))),
    }
}

/// The fields that each seed request has besides its own: the `op` and the handle.
const COMMON_FIELDS: [&str; 2] = ["op", "h"];

/// Refuses a field of `json` that is not in `own` or `COMMON_FIELDS`.
fn only_fields(json: &Map<String, Value>, own: &[&str]) -> Result<(), String> {
    match json.keys().find(|key| !own.contains(&key.as_str()) && !COMMON_FIELDS.contains(&key.as_str())) {
        Some(key) => Err(invalid(&format!("a seed request has no field {key}"))),
        None => Ok(()),
    }
}

/// Checks the request `text` of `kind` and gives the work that answers it, or the answer of a refusal.
pub(crate) fn prepare(kind: SideKind, text: &str, context: &SideContext) -> Result<Work, String> {
    let Some(seed) = &context.seed else { return Err(only_a_seed()) };
    let Some(services) = seed.services.clone() else {
        return Err(unavailable_here("a seed needs the seed services of the binary".to_string()));
    };
    let Some(Value::Object(mut json)) = ferrobase_json::from_str::<Value>(text).ok() else {
        return Err(invalid("a seed request is a JSON object"));
    };
    let (package, run) = (seed.package.clone(), seed.run.clone());
    match kind {
        SideKind::SeedUserCreate => create(&mut json, services, package, run),
        SideKind::SeedUserGet => get(&json, services),
        SideKind::SeedUserList => list(&json, services),
        SideKind::SeedUserDelete => delete(&json, services, package, run),
        SideKind::SeedAsset => asset(&json, services, package),
        _ => Err(invalid("the request is not a seed request")),
    }
}

/// `seed.users.create`: the fields `email`, `role`, `password` (texts of 1 to 320, 1 to 64 and 1 to 1024 bytes), `name`,
/// `username` and `id` (optional texts), and `superuser` and `demo` (optional booleans); another field is
/// `invalid_request`. With `demo: true` the password may be absent (the package-sessions design, controller ruling).
fn create(json: &mut Map<String, Value>, services: Arc<dyn SeedServices>, package: PackageName, run: SeedRunInfo) -> Result<Work, String> {
    only_fields(json, &["email", "role", "password", "name", "username", "id", "superuser", "demo"])?;
    let flag = |key: &str| match json.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(invalid(&format!("{key} is true or false"))),
    };
    let (superuser, demo) = (flag("superuser")?, flag("demo")?);
    // The password moves out of the parsed request into a `Zeroizing`, so the copy that this half keeps is zeroed at its
    // drop. The request text that the caller owns, and the JS string, still hold it until their own drops: they are not
    // logged (S4), and this code cannot zero them.
    let password = match json.remove("password") {
        Some(Value::String(text)) if !text.is_empty() && text.len() <= 1024 => Some(Zeroizing::new(text)),
        None | Some(Value::Null) if demo => None,
        _ => return Err(invalid("password is a text of 1 to 1024 bytes")),
    };
    let args = SeedUserArgs {
        id: optional_text(json, "id", 64)?,
        email: required_text(json, "email", 320)?,
        role: required_text(json, "role", 64)?,
        name: optional_text(json, "name", 1024)?,
        username: optional_text(json, "username", 1024)?,
        superuser,
        demo,
        password,
    };
    Ok(Box::pin(async move {
        match services.create_user(package, run, args).await {
            Ok(user) => (json!(user).to_string(), None),
            Err(error) => (refusal(&error), None),
        }
    }))
}

/// `seed.users.get`: `{ "user": <the user or null> }`.
fn get(json: &Map<String, Value>, services: Arc<dyn SeedServices>) -> Result<Work, String> {
    only_fields(json, &["email"])?;
    let email = required_text(json, "email", 320)?;
    Ok(Box::pin(async move {
        match services.user(email).await {
            Ok(user) => (json!({ "user": user }).to_string(), None),
            Err(error) => (refusal(&error), None),
        }
    }))
}

/// The most users of one page of `seed.users.list`.
const MAX_LIST_PAGE: u64 = 1000;

/// `seed.users.list`: `seeded` (a boolean or null), `after` (an id or null) and `limit` (1 to 1000, 1000 when null);
/// `{ "users": [...] }`.
fn list(json: &Map<String, Value>, services: Arc<dyn SeedServices>) -> Result<Work, String> {
    only_fields(json, &["seeded", "after", "limit"])?;
    let seeded = match json.get("seeded") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => return Err(invalid("seeded is true or false")),
    };
    let after = optional_text(json, "after", 64)?;
    let limit = match json.get("limit") {
        None | Some(Value::Null) => MAX_LIST_PAGE,
        Some(value) => value
            .as_u64()
            .filter(|limit| (1..=MAX_LIST_PAGE).contains(limit))
            .ok_or_else(|| invalid("limit is a whole number from 1 to 1000"))?,
    };
    let limit = u16::try_from(limit).map_err(|_| invalid("limit is a whole number from 1 to 1000"))?;
    Ok(Box::pin(async move {
        match services.users(seeded, after, limit).await {
            Ok(users) => (json!({ "users": users }).to_string(), None),
            Err(error) => (refusal(&error), None),
        }
    }))
}

/// `seed.users.delete`: `{ "deleted": <true when a user was deleted> }`.
fn delete(json: &Map<String, Value>, services: Arc<dyn SeedServices>, package: PackageName, run: SeedRunInfo) -> Result<Work, String> {
    only_fields(json, &["email"])?;
    let email = required_text(json, "email", 320)?;
    Ok(Box::pin(async move {
        match services.delete_user(package, run, email).await {
            Ok(deleted) => (json!({ "deleted": deleted }).to_string(), None),
            Err(error) => (refusal(&error), None),
        }
    }))
}

/// `seed.asset`: the bytes of the file, with the text `{}`. The binary checks the path (ruling 11).
fn asset(json: &Map<String, Value>, services: Arc<dyn SeedServices>, package: PackageName) -> Result<Work, String> {
    only_fields(json, &["path"])?;
    let path = required_text(json, "path", 255)?;
    Ok(Box::pin(async move {
        match services.asset(package, path).await {
            Ok(bytes) => ("{}".to_string(), Some(bytes)),
            Err(error) => (refusal(&error), None),
        }
    }))
}
