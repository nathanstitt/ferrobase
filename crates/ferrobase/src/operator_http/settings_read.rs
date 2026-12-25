//! `GET operator/settings` (plan G16 PR 2, ruling 20): each key of the start whose section the caller holds. A secret
//! shows only that it is set and its source.
use axum::response::Response;
use ferrobase_auth::operator::{GroupSet, OperatorGroup};
use ferrobase_auth::{Auth, AuthError};
use serde_json::{Value, json};

use super::reads::unavailable;
use super::{OperatorCaller, OperatorService, auth_refusal, stopped};
use crate::config_view::{ConfigSnapshot, KeyView, key_views, secret_view};
use crate::data_http::{Refusal, json_answer, run_held};

/// `GET operator/settings`: `{keys: [{key, value, secret, set, source, writable, appliesAt}]}`, in key order.
pub(crate) async fn settings(service: &OperatorService, checked: OperatorCaller, request_id: &str) -> Result<Response, Refusal> {
    let Some(config) = service.config.clone() else { return Err(unavailable()) };
    let OperatorCaller { auth, groups, place, .. } = checked;
    let keys = run_held(place, move || visible_keys(&config, &auth, &groups))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    Ok(json_answer(&json!({ "keys": keys })))
}

/// The keys that `groups` may see. No stored source exists yet, so no key is writable.
fn visible_keys(config: &ConfigSnapshot, auth: &Auth, groups: &GroupSet) -> Result<Vec<Value>, AuthError> {
    // The text of the error can name a path of the server: it goes to the log only.
    let failed = |cause: String| AuthError::storage("the settings cannot be read").with_cause(cause);
    let mut keys: Vec<(KeyView, &str)> =
        key_views(config).map_err(|error| failed(format!("{error:#}")))?.into_iter().map(|view| (view, "restart")).collect();
    for secret in auth.secrets().list(auth)? {
        if !secret.unknown {
            keys.push((secret_view(config, &secret), if secret.restart_needed { "restart" } else { "now" }));
        }
    }
    keys.retain(|(view, _)| holds(groups, &view.key, view.secret));
    keys.sort_by(|(a, _), (b, _)| a.key.cmp(&b.key));
    Ok(keys
        .into_iter()
        .map(|(view, applies_at)| {
            json!({
                "key": view.key,
                "value": view.value,
                "secret": view.secret,
                "set": view.set,
                "source": view.source,
                "writable": false,
                "appliesAt": applies_at,
            })
        })
        .collect())
}

/// True when `groups` holds the group of the section of `key`: `settings:<section>`, or `secrets:<section>` for a secret.
/// A key of no section, such as `http.port`, is in no answer.
fn holds(groups: &GroupSet, key: &str, secret: bool) -> bool {
    let mut parts = key.split('.');
    let section = match (parts.next(), parts.next()) {
        (Some("pkg"), Some(package)) => format!("pkg.{package}"),
        (Some(first), _) => first.to_string(),
        (None, _) => return false,
    };
    let family = if secret { "secrets" } else { "settings" };
    OperatorGroup::parse(&format!("{family}:{section}")).is_some_and(|group| groups.holds(&group))
}
