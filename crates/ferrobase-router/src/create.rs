//! The create of an org (plan 9-2, ruling 21): the directories and the org files, the first build (on an empty data
//! directory, prep R-7), the open (the migrations run), and the first superuser through the shard's
//! `POST /org/control` (rulings 30 and 42). The admin op `org create` makes the `provisioning` row before and sets
//! `active` after; a create that stopped half way runs again with the same slug.
//!
//! The password of the first superuser is 32 random bytes that the router sends once in the body of `user.create` and
//! never stores or logs; the owner sets a password through the one-time link of `user.password_reset_link`, which is
//! only in the answer of the admin socket.
use std::sync::Arc;

use serde_json::{Value, json};

use crate::{
    admin::AdminError,
    org_files::OrgFiles,
    packages::OpsInner,
    settings::RouterSettings,
    store::OrgRow,
    supervise::client::{ShardClient, ShardRefusal},
};

/// The role of the first superuser when neither `auth.firstRole` nor `auth.roles` gives one (the default of
/// `auth.roles` in the core).
pub const DEFAULT_ROLE: &str = "member";

/// The note of an answer with a token and no link: the app has no URL template for the kind.
const TOKEN_NOTE: &str = "the app sets no URL template for a password reset link: give the token to the owner, who sets a password with POST /api/auth/password/reset/confirm";

/// The create of `org` with the first superuser `owner_email`; gives the result of the owner.
pub(crate) async fn create(inner: Arc<OpsInner>, org: OrgRow, owner_email: String) -> Result<Value, AdminError> {
    let settings = Arc::clone(&inner.settings);
    let app_dir = settings
        .app_dirs
        .get(&org.app)
        .cloned()
        .ok_or_else(|| AdminError::new("unknown_app", 400, format!("router.toml has no app {}", org.app)))?;
    let role = {
        let (row, settings) = (org.clone(), Arc::clone(&settings));
        ferrobase_spawn::spawn_blocking(move || first_role(&row, &settings))
            .await
            .map_err(|error| AdminError::new("stopped", 503, format!("the create stopped: {error}")))??
    };
    let hold = inner.lifecycle.hold(&org.slug).await;
    hold.close().await.map_err(|error| AdminError::new("unavailable", 503, format!("the org cannot close: {error}")))?;
    let row = inner.store.org_by_slug(&org.slug).await?.ok_or_else(|| AdminError::new("unknown_org", 404, "the org has no row"))?;
    inner.builds.build_for(&row, &app_dir).await.map_err(|error| {
        tracing::error!(org = %row.slug, code = error.code(), error = %error, "the first build of a new org failed");
        AdminError::new("build_failed", 500, format!("the first build failed ({}): {error}", error.code()))
    })?;
    let handle = hold.open().await.map_err(|error| {
        tracing::error!(org = %row.slug, error = %error, "a new org does not open");
        AdminError::new("open_failed", 503, format!("the new org does not open: {error}"))
    })?;
    let client = handle.client(Arc::clone(&inner.timer));
    let password = random_password()?;
    // SECURITY: a test seam of G1; it must never exist in a release build.
    #[cfg(feature = "test-support")]
    inner.tap_password(&password);
    let owner = first_superuser(&client, &row.slug, &owner_email, &role, password).await?;
    tracing::info!(org = %row.slug, "a new org has its first superuser");
    Ok(owner)
}

/// The role of the first superuser of `row`: `auth.firstRole`, else the first of `auth.roles`, else [`DEFAULT_ROLE`],
/// from the org's `set` and then its `operator.env`: the supervisor's layers, in the order of the core. The org's own
/// `<data>/.env` and `ferrobase.toml` rank below them and are not read here.
fn first_role(row: &OrgRow, settings: &RouterSettings) -> Result<String, AdminError> {
    let plan = settings
        .plans
        .get(&row.plan)
        .ok_or_else(|| AdminError::new("unknown_plan", 400, format!("router.toml has no plan {}", row.plan)))?;
    let contents = OrgFiles::contents(row, plan, settings).map_err(|error| AdminError::new("org_files", 500, error.to_string()))?;
    let value = |key: &str| -> Option<String> {
        let name = ferrobase_config::Registry::env_name(key);
        let from_env = contents.env.lines().filter_map(|line| line.split_once('=')).find(|(one, _)| *one == name).map(|(_, value)| value);
        // The order of the core: `set` before the env file (`ferrobase-config/src/layers.rs` `Layers::raw`).
        contents.set.get(key).map(String::as_str).or(from_env).map(str::trim).filter(|value| !value.is_empty()).map(str::to_string)
    };
    if let Some(role) = value("auth.firstRole") {
        return Ok(role);
    }
    let first = value("auth.roles").and_then(|roles| roles.split(',').map(str::trim).find(|role| !role.is_empty()).map(str::to_string));
    Ok(first.unwrap_or_else(|| DEFAULT_ROLE.to_string()))
}

/// A random password of 32 bytes, as 64 hex characters.
fn random_password() -> Result<String, AdminError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| AdminError::new("random", 500, "the system gives no random bytes"))?;
    let password = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    bytes.fill(0);
    Ok(password)
}

/// The error of the control op `op` with the code `code` (an answer can hold a link, so only the code).
fn control_failed(op: &str, code: &str) -> AdminError {
    tracing::error!(op, code, "a control op of the create failed");
    AdminError::new("control_failed", 502, format!("the control op {op} failed: {code}"))
}

/// The control op `op` of `slug` with `args` through the shard, and its result.
async fn call(client: &ShardClient, slug: &str, op: &str, args: Value) -> Result<Value, AdminError> {
    let answer =
        client.control(slug, op, args).await.map_err(|error: ShardRefusal| control_failed(op, error.code().unwrap_or("unreachable")))?;
    answer.result().map_err(|code| control_failed(op, &code))
}

/// `user.create` (a superuser with the random `password`, which is then cleared), `user.set_superuser` and
/// `user.password_reset_link` through the shard (ruling 42); gives the address and the one-time link (or the token and
/// a note).
async fn first_superuser(client: &ShardClient, slug: &str, email: &str, role: &str, mut password: String) -> Result<Value, AdminError> {
    let args = json!({ "email": email, "role": role, "superuser": true, "password": password });
    // The value of the JSON is a copy; the text goes now, and the copy goes with `args` after the call.
    password.clear();
    let created = call(client, slug, "user.create", args).await?;
    let user = created.pointer("/user/id").and_then(Value::as_str).ok_or_else(|| control_failed("user.create", "no_user_id"))?.to_string();
    call(client, slug, "user.set_superuser", json!({ "user": user, "on": true })).await?;
    let link = call(client, slug, "user.password_reset_link", json!({ "user": user })).await?;
    let expires = link.get("expiresAt").cloned().unwrap_or(Value::Null);
    Ok(match link.get("link").and_then(Value::as_str) {
        Some(url) => json!({ "email": email, "link": url, "expiresAt": expires }),
        None => {
            json!({ "email": email, "token": link.get("token").cloned().unwrap_or(Value::Null), "expiresAt": expires, "note": TOKEN_NOTE })
        }
    })
}
