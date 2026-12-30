//! `GET operator/settings` (plan G16 PR 2, ruling 20, and PR 3, ruling 16): each key of the start whose section the
//! caller holds, with what a screen can write. A secret shows only that it is set and its source.
//!
//! A key that applies now shows the value in use. A key that applies at a restart shows the value of the start, and
//! `pending` when the stored values as they are now give another one.
use std::collections::{BTreeMap, BTreeSet};

use axum::response::Response;
use ferrobase_auth::config_secrets::{SecretSource, SecretView};
use ferrobase_auth::operator::{GroupSet, OperatorGroup};
use ferrobase_auth::operator_settings::need_holds;
use ferrobase_auth::{Auth, AuthError};
use ferrobase_config::Layers;
use serde::Serialize;
use serde_json::{Value, json};

use super::reads::unavailable;
use super::settings_write::{deployment_source, effective_all, needs, secret_pending, section_of, value_pending};
use super::{OperatorCaller, OperatorService, auth_refusal, stopped};
use crate::config_view::{ConfigSnapshot, KeyView, SourceKind, key_views, secret_view};
use crate::data_http::{Refusal, json_answer, run_held};
use crate::stored_settings::{AllowEntry, Applies, StoredRow, StoredRows, TOKEN_STEP_UP, allow_entry, rows_in};

/// One key of the answer.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Setting {
    key: String,
    /// `null` for a secret, and for a sensitive key when the caller may not write it.
    value: Option<Value>,
    secret: bool,
    set: bool,
    source: SourceKind,
    writable: bool,
    /// Why no caller can write the key: `supervisor`, `deployment` or `notAllowed`.
    lock: Option<&'static str>,
    stored: Option<Stored>,
    pending: bool,
    applies_at: &'static str,
}

/// The stored value of a key as it is now. A secret has no value here.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    value: Value,
    updated_at: i64,
    updated_by: Option<String>,
    /// True for the value that the start did not use.
    ignored: bool,
}

/// `GET operator/settings`: `{keys: [{key, value, secret, set, source, writable, lock, stored, pending, appliesAt}]}`, in
/// key order.
pub(crate) async fn settings(service: &OperatorService, checked: OperatorCaller, request_id: &str) -> Result<Response, Refusal> {
    let Some(config) = service.config.clone() else { return Err(unavailable()) };
    let supervised = service.supervised;
    let OperatorCaller { auth, caller, actor, groups, place, .. } = checked;
    let keys = run_held(place, move || {
        let mut bare = config.layers.clone();
        bare.stored.clear();
        let may_write = |key: &str, entry: &AllowEntry| need_holds(&needs(key, entry), &actor, caller.kind, &groups);
        let view = View { config: &config, bare, supervised, may_write: &may_write };
        view.keys(&auth, &groups)
    })
    .await
    .map_err(|error| stopped(&error, request_id))?
    .map_err(|error| auth_refusal(&error, request_id))?;
    Ok(json_answer(&json!({ "keys": keys })))
}

/// The text of the error can name a path of the server: it goes to the log only.
fn failed(cause: String) -> AuthError {
    AuthError::storage("the settings cannot be read").with_cause(cause)
}

/// What one answer is made from.
struct View<'a> {
    config: &'a ConfigSnapshot,
    /// The layers of the start with no stored row.
    bare: Layers,
    /// True for an org of a shard: it has no stored layer and takes no write.
    supervised: bool,
    /// True when the caller has the need of a write of the key.
    may_write: &'a dyn Fn(&str, &AllowEntry) -> bool,
}

impl View<'_> {
    /// The keys that `groups` may see.
    fn keys(&self, auth: &Auth, groups: &GroupSet) -> Result<Vec<Setting>, AuthError> {
        let mut rows = if self.supervised {
            StoredRows::default()
        } else {
            auth.database().auth_read(rows_in).map_err(|error| failed(format!("the stored settings cannot be read: {error}")))?
        };
        let secrets = auth.secrets().list(auth)?;
        let stored_secrets: BTreeSet<String> =
            secrets.iter().filter(|secret| secret.updated_at.is_some()).map(|secret| secret.key.clone()).collect();
        let mut values: BTreeMap<String, Value> = rows.rows.iter().map(|(key, row)| (key.clone(), row.value.clone())).collect();
        // Fail-closed, as at a start: a row of the step-up that is no JSON is `required`, not the value below it.
        if rows.not_json.contains_key(TOKEN_STEP_UP) {
            values.insert(TOKEN_STEP_UP.to_string(), Value::Null);
        }
        let mut live = effective_all(self.config, &values, &stored_secrets).map_err(|error| failed(format!("{error:#}")))?;
        rows.rows.append(&mut rows.not_json);

        let mut keys = Vec::new();
        for view in key_views(self.config).map_err(|error| failed(format!("{error:#}")))? {
            if holds(groups, &view.key, false) {
                let live = live.remove(&view.key);
                let row = rows.rows.remove(&view.key);
                keys.push(self.value_key(view, live, row));
            }
        }
        for secret in secrets.iter().filter(|secret| !secret.unknown && holds(groups, &secret.key, true)) {
            keys.push(self.secret_key(secret));
        }
        // What is left has no entry of its own: a row whose key the server does not have, such as one of a package that
        // went, is listed so that a screen can remove it.
        for (key, row) in rows.rows {
            if self.config.registry.spec(&key).is_none() && holds(groups, &key, false) {
                // A key with a stored secret: the value of its row may be that secret.
                let hidden = stored_secrets.contains(&key);
                keys.push(self.gone_key(key, row, hidden));
            }
        }
        keys.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(keys)
    }

    /// The entry of a key that is not a secret. `start` is its view of the start, `live` what the stored rows give now and
    /// `row` its stored row.
    fn value_key(&self, start: KeyView, live: Option<(Value, SourceKind)>, row: Option<StoredRow>) -> Setting {
        let entry = allow_entry(&start.key, &self.config.registry);
        let now = entry.as_ref().is_some_and(|entry| entry.applies == Applies::Now);
        let ignored = row.as_ref().is_some_and(|row| self.ignored(&start.key, row.updated_at));
        let (value, source, pending) = match live {
            Some((value, source)) if now => (Some(value), source, false),
            live => {
                let pending = start.value.as_ref().zip(live).is_some_and(|(start, (after, _))| value_pending(start, &after, ignored));
                (start.value, start.source, pending)
            }
        };
        let stored = row.map(|row| Stored { ignored, value: row.value, updated_at: row.updated_at, updated_by: row.updated_by });
        let mut setting = Setting {
            value,
            secret: false,
            set: source != SourceKind::Default,
            source,
            stored,
            pending,
            applies_at: if now { "now" } else { "restart" },
            ..self.write_fields(start.key, entry.as_ref())
        };
        // A sensitive value shows only to a caller who may write it (I12).
        if entry.is_some_and(|entry| entry.sensitive && !(self.may_write)(&setting.key, &entry)) {
            setting.value = None;
            if let Some(stored) = &mut setting.stored {
                stored.value = Value::Null;
            }
        }
        setting
    }

    fn secret_key(&self, secret: &SecretView) -> Setting {
        let view = secret_view(self.config, secret);
        let entry = allow_entry(&view.key, &self.config.registry);
        // A value of the deployment hides a stored one.
        let stored = secret.updated_at.filter(|_| secret.source == Some(SecretSource::Database)).map(|updated_at| Stored {
            value: Value::Null,
            updated_at,
            updated_by: secret.updated_by.clone(),
            ignored: self.ignored(&view.key, updated_at),
        });
        let pending = secret_pending(self.config, &view.key, secret.restart_needed, stored.as_ref().map(|stored| stored.updated_at));
        Setting {
            value: None,
            secret: true,
            set: view.set,
            source: view.source,
            stored,
            pending,
            applies_at: if secret.restart_needed { "restart" } else { "now" },
            ..self.write_fields(view.key, entry.as_ref())
        }
    }

    /// The entry of a stored row whose key the server does not have. No value is in use, and no start reads the row.
    /// `hidden` keeps its value out of the answer. Who sees the entry holds `settings:<section>`, who may remove it.
    fn gone_key(&self, key: String, row: StoredRow, hidden: bool) -> Setting {
        let value = if hidden { Value::Null } else { row.value };
        Setting {
            stored: Some(Stored { value, updated_at: row.updated_at, updated_by: row.updated_by, ignored: true }),
            ..self.write_fields(key, None)
        }
    }

    /// True when the start did not use the stored value of `key` that was written at `updated_at`. A later write is
    /// another value.
    fn ignored(&self, key: &str, updated_at: i64) -> bool {
        updated_at <= self.config.started_at && self.config.layers.stored_ignored.contains_key(key)
    }

    /// An entry of `key` with its `writable` and `lock`, and each other field empty.
    fn write_fields(&self, key: String, entry: Option<&AllowEntry>) -> Setting {
        let lock = match deployment_source(&self.config.registry, &self.bare, &key, entry) {
            Some((_, source)) if SourceKind::of(&source) == SourceKind::Supervisor => Some("supervisor"),
            Some(_) => Some("deployment"),
            None if entry.is_none() => Some("notAllowed"),
            None => None,
        };
        let writable = !self.supervised && lock.is_none() && entry.is_some_and(|entry| (self.may_write)(&key, entry));
        Setting {
            key,
            value: None,
            secret: false,
            set: false,
            source: SourceKind::Default,
            writable,
            lock,
            stored: None,
            pending: false,
            applies_at: "restart",
        }
    }
}

/// True when `groups` holds the group of the section of `key`: `settings:<section>`, or `secrets:<section>` for a secret.
/// A key of no section, such as `http.port`, is in no answer.
fn holds(groups: &GroupSet, key: &str, secret: bool) -> bool {
    let Some(section) = section_of(key) else { return false };
    let family = if secret { "secrets" } else { "settings" };
    OperatorGroup::parse(&format!("{family}:{section}")).is_some_and(|group| groups.holds(&group))
}
