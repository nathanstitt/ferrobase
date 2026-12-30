//! The operator writes of settings (plan G16 PR 3). Each write runs on the change gate (`gate`): the group, the body,
//! the check of the value, then the dry run or the step-up check and the write.
//!
//! The check of a value (`Judge`) runs two times. It runs before the step-up, on the rows as they are, so that a refusal
//! and a dry run need no step-up. It runs again inside the write transaction, on the rows of the transaction, so that
//! two writes cannot together make a set of rows that stops the next start.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::http::request::Parts;
use axum::response::Response;
use bytes::Bytes;
use ferrobase_auth::config_secrets::{MAX_SECRET_BYTES, SecretSource};
use ferrobase_auth::operator::{OperatorGroup, TokenStepUp};
use ferrobase_auth::operator_grants::StepUpNeed;
use ferrobase_auth::operator_settings::{MAX_SETTING_JSON, SecretCheck, SettingChange, SettingCheck, SettingWrite, WriteNeed};
use ferrobase_auth::ops::{operator_mfa_check, operator_mfa_set};
use ferrobase_auth::{Auth, AuthError};
use ferrobase_config::{EnvValues, Layers, Registry, Source};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use tokio::sync::watch;
use zeroize::{Zeroize as _, Zeroizing};

use super::gate::{self, GateGroup, Gated};
use super::reads::unavailable;
use super::{Logged, OpRoute, OperatorCaller, OperatorService, auth_refusal, invalid, query_of, stopped};
use crate::config_command::{Entry, entries_in_use};
use crate::config_view::{ConfigSnapshot, SourceKind};
use crate::data_http::errors::ApiError;
use crate::data_http::{DataApi, Refusal, json_answer, run_held};
use crate::stored_settings::{
    AllowEntry, Applies, CheckContext, CheckError, CheckSection, TOKEN_STEP_UP, allow_entry, check_section, deployment_secret,
    locked_endpoints, raw_of, rows_in, sections_to_drop, token_step_up_of,
};
use crate::upgrade_settings::UpgradeSettings;

/// The most bytes of the key of a path.
const MAX_KEY_BYTES: usize = 256;

/// The live values of `upgrades.*` with the order of the write that set them. The scheduler subscribes to it.
pub(crate) type UpgradeWatch = watch::Sender<(u64, UpgradeSettings)>;

/// Sets the live upgrade settings, as [`Auth::set_token_step_up`] does for its value: a value whose order is not newer
/// than that of the live value is dropped, so two writes that end at the same time leave the value of the later commit.
fn send_upgrades(cell: &UpgradeWatch, order: u64, value: UpgradeSettings) {
    cell.send_if_modified(|live| {
        let newer = order > live.0;
        if newer {
            *live = (order, value);
        }
        newer
    });
}

/// Who may write `key` (plan G16 PR 3, ruling 9).
pub(crate) fn needs(key: &str, entry: &AllowEntry) -> WriteNeed {
    let section = entry.section.name();
    // A name that is no group leaves the list short of it: an empty list is held by nobody.
    let groups = |names: &[String]| -> Vec<OperatorGroup> {
        names.iter().map(|name| OperatorGroup::parse(name)).collect::<Option<Vec<_>>>().unwrap_or_default()
    };
    let settings = format!("settings:{section}");
    let secrets = format!("secrets:{section}");
    if key == TOKEN_STEP_UP {
        WriteNeed::SuperuserSession
    } else if entry.section == CheckSection::Upgrades {
        WriteNeed::Groups(groups(&[settings, "packages".to_string()]))
    } else if entry.endpoint {
        WriteNeed::SuperuserOr(groups(&[settings, secrets]))
    } else if entry.secret {
        WriteNeed::Groups(groups(&[secrets]))
    } else {
        WriteNeed::Groups(groups(&[settings]))
    }
}

/// The section of `key`, as the operator groups name it: `pkg.<package>`, else the first part.
pub(super) fn section_of(key: &str) -> Option<String> {
    let mut parts = key.split('.');
    match (parts.next(), parts.next()) {
        (Some("pkg"), Some(package)) => Some(format!("pkg.{package}")),
        (first, _) => first.map(str::to_string),
    }
}

/// True when a restart gives a key that is not a secret another value: `start` is its value of the start and `after` the
/// one with the stored rows of now. A stored row that the start did not use (`ignored`) is never pending. `pending` of
/// the read and of each write answer comes from here or from [`secret_pending`], so that they agree.
pub(super) fn value_pending(start: &Value, after: &Value, ignored: bool) -> bool {
    !ignored && start != after
}

/// True when a restart gives the secret `key` another value. `restart` is true for a secret that the start reads, and
/// `stored_at` is the time of its stored value of now, `None` for none. No value is compared: a value that was written
/// after the start is pending, and so is the remove of a value that the start used.
pub(super) fn secret_pending(config: &ConfigSnapshot, key: &str, restart: bool, stored_at: Option<i64>) -> bool {
    // A value of the deployment is in use, whatever is stored.
    restart
        && config.layers.secret_source(&config.registry, key).is_none()
        && match stored_at {
            Some(at) => at > config.started_at,
            None => config.stored_secrets.contains(key) && !config.layers.stored_ignored.contains_key(key),
        }
}

/// The source above the stored values that locks `key`, in `bare`, the layers of the start with no stored row. For an
/// endpoint key it can be the source of a secret of its section (C1): then the first value is the key of that secret.
pub(super) fn deployment_source<'a>(
    registry: &'a Registry,
    bare: &Layers,
    key: &str,
    entry: Option<&AllowEntry>,
) -> Option<(Option<&'a str>, Source)> {
    let own = bare.secret_source(registry, key).or_else(|| bare.raw(registry, key).map(|(_, source)| source));
    if let Some(source) = own.filter(|source| *source != Source::Package) {
        return Some((None, source));
    }
    let entry = entry.filter(|entry| entry.endpoint)?;
    deployment_secret(registry, bare, &entry.section).map(|(secret, source)| (Some(secret), source))
}

/// The layers of the start with the stored rows `rows` in place of those of the start. A row off the allowlist is in no
/// layer, and neither is an endpoint that [`locked_endpoints`] leaves out.
fn layers_with(snapshot: &ConfigSnapshot, rows: &BTreeMap<String, Value>) -> Layers {
    let mut layers = snapshot.layers.clone();
    layers.stored = rows
        .iter()
        .filter(|(key, _)| allow_entry(key, &snapshot.registry).is_some_and(|entry| !entry.secret))
        .map(|(key, value)| (key.clone(), raw_of(value)))
        .collect();
    let sections: BTreeSet<CheckSection> =
        layers.stored.keys().filter_map(|key| allow_entry(key, &snapshot.registry).map(|entry| entry.section)).collect();
    let locked = locked_endpoints(&layers, &snapshot.registry, &sections.into_iter().collect::<Vec<_>>());
    for (_, keys) in locked {
        layers.drop_stored(&keys.iter().map(String::as_str).collect::<Vec<_>>());
    }
    layers
}

fn public_host(snapshot: &ConfigSnapshot) -> &str {
    snapshot.auth.public_url.host_str().unwrap_or("localhost")
}

/// `secrets` are the keys that have a stored secret.
fn check_context<'a>(snapshot: &'a ConfigSnapshot, env: &'a EnvValues, secrets: &'a BTreeSet<String>) -> CheckContext<'a> {
    CheckContext {
        data: &snapshot.data,
        env,
        public_host: Some(public_host(snapshot)),
        packages: &snapshot.packages,
        stored_secrets: secrets,
    }
}

fn check(snapshot: &ConfigSnapshot, section: &CheckSection, layers: &Layers, secrets: &BTreeSet<String>) -> Result<(), CheckError> {
    check_section(section, layers, &snapshot.registry, &check_context(snapshot, &layers.env, secrets))
}

fn in_section(snapshot: &ConfigSnapshot, key: &str, section: &CheckSection) -> bool {
    allow_entry(key, &snapshot.registry).is_some_and(|entry| entry.section == *section)
}

/// The layers of the start with the stored rows of `section` replaced by those of `rows`. The other sections keep the
/// rows that the start used, so a bad row of one of them has no part in the answer for `section`.
fn section_layers(snapshot: &ConfigSnapshot, rows: &BTreeMap<String, Value>, section: &CheckSection) -> Layers {
    let mut layers = snapshot.layers.clone();
    layers.stored.retain(|key, _| !in_section(snapshot, key, section));
    let written = layers_with(snapshot, rows).stored;
    layers.stored.extend(written.into_iter().filter(|(key, _)| in_section(snapshot, key, section)));
    layers
}

/// Does to the stored values of `section` what a start does: the rows that [`sections_to_drop`] names are not in use,
/// and a bad `api.tokenStepUp` is `required`.
fn settle(snapshot: &ConfigSnapshot, layers: &mut Layers, section: &CheckSection, secrets: &BTreeSet<String>) {
    if *section == CheckSection::Api {
        if layers.stored.get(TOKEN_STEP_UP).is_some_and(|raw| token_step_up_of(raw).is_none()) {
            layers.stored.insert(TOKEN_STEP_UP.to_string(), raw_of(&Value::from("required")));
        }
        return;
    }
    let ctx = check_context(snapshot, &layers.env, secrets);
    let drops = sections_to_drop(layers, &snapshot.registry, &ctx, std::slice::from_ref(section));
    for (_, keys) in drops {
        layers.drop_stored(&keys.iter().map(String::as_str).collect::<Vec<_>>());
    }
}

/// The value and the source of each key that is not a secret, as `layers` give them. A section that does not resolve (the
/// deployment or a directory changed under the server) is no error: its keys have the value of their layer, else `null`.
fn values_in(snapshot: &ConfigSnapshot, layers: &Layers) -> anyhow::Result<BTreeMap<String, (Value, SourceKind)>> {
    let entries = entries_in_use(layers, &snapshot.registry, &snapshot.data, snapshot.auth.clone(), &snapshot.packages)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Value { key, value, source, .. } => Some((key, (value, SourceKind::of(&source)))),
            Entry::Secret { .. } => None,
        })
        .collect())
}

fn value_in(snapshot: &ConfigSnapshot, layers: &Layers, key: &str) -> anyhow::Result<(Value, SourceKind)> {
    values_in(snapshot, layers)?.remove(key).ok_or_else(|| anyhow::anyhow!("the key {key} has no value entry"))
}

/// The value of `key` that a start with the stored rows `rows` and the stored secrets `secrets` would use, and its
/// source. It reads the rows of the section of the key only. For many keys, use [`effective_all`].
///
/// # Errors
/// A value of another layer that does not fit its key.
pub(crate) fn effective(
    snapshot: &ConfigSnapshot,
    rows: &BTreeMap<String, Value>,
    secrets: &BTreeSet<String>,
    key: &str,
) -> anyhow::Result<(Value, SourceKind)> {
    let layers = match allow_entry(key, &snapshot.registry) {
        Some(entry) => {
            let mut layers = section_layers(snapshot, rows, &entry.section);
            settle(snapshot, &mut layers, &entry.section, secrets);
            layers
        }
        // No write stores such a key.
        None => snapshot.layers.clone(),
    };
    value_in(snapshot, &layers, key)
}

/// [`effective`] for each key that is not a secret, in one pass: each section is checked one time.
///
/// # Errors
/// As [`effective`].
pub(crate) fn effective_all(
    snapshot: &ConfigSnapshot,
    rows: &BTreeMap<String, Value>,
    secrets: &BTreeSet<String>,
) -> anyhow::Result<BTreeMap<String, (Value, SourceKind)>> {
    let mut layers = layers_with(snapshot, rows);
    let sections: BTreeSet<CheckSection> =
        layers.stored.keys().filter_map(|key| allow_entry(key, &snapshot.registry).map(|entry| entry.section)).collect();
    for section in sections {
        settle(snapshot, &mut layers, &section, secrets);
    }
    values_in(snapshot, &layers)
}

/// What a write does, for its answer and for the live values after the commit.
struct Outcome {
    /// The source in use after the write.
    source: SourceKind,
    /// A restart key whose value after the write is not the value of the start.
    pending: bool,
}

/// One write of a key, and the checks of its value.
struct Judge {
    config: Arc<ConfigSnapshot>,
    key: String,
    entry: AllowEntry,
    change: SettingChange,
}

fn storage(cause: &anyhow::Error) -> AuthError {
    // The text of the error can name a path of the server: it goes to the log only.
    AuthError::storage("the settings cannot be read").with_cause(format!("{cause:#}"))
}

fn set_by_deployment(message: String) -> AuthError {
    AuthError::new("set_by_deployment", 409, message)
}

/// The refusal of a value that does not pass the check of its section. It names the written key, and the key that the
/// check refused with a word of a closed set. No text of the check goes in: it can quote a value.
fn invalid_value(key: &str, error: &CheckError) -> AuthError {
    let why = error.fault.as_ref().map_or_default(|(failing, reason)| format!(": {failing} {}", reason.word()));
    AuthError::new("invalid_value", 400, format!("the setting {key} does not pass its check{why}"))
}

/// The source in words with no name of a flag, a variable or a path.
fn source_words(source: &Source) -> &'static str {
    match SourceKind::of(source) {
        SourceKind::Flag => "a flag of the command line",
        SourceKind::Supervisor => "the supervisor",
        SourceKind::Env => "the environment",
        SourceKind::Dotenv => "the .env file",
        SourceKind::File => "the configuration file",
        SourceKind::PackageJson | SourceKind::Database | SourceKind::Default => "the deployment",
    }
}

impl Judge {
    /// The checks of the write on the stored rows `rows` as they are after it; `previous` is the value that the row of the
    /// key held before; `secrets` are the keys of the stored secrets. It gives the value that was in use before the write.
    /// The write runs it in its transaction, so it does only what must be atomic with the rows.
    fn check(
        &self,
        rows: &BTreeMap<String, Value>,
        previous: Option<&Value>,
        secrets: &BTreeSet<String>,
    ) -> Result<Option<Value>, AuthError> {
        let Judge { config, key, entry, change } = self;
        if matches!(change, SettingChange::Set(value) if value.to_string().len() > MAX_SETTING_JSON) {
            let message = format!("the value of {key} has more than {MAX_SETTING_JSON} bytes of JSON");
            return Err(AuthError::new("invalid_value", 400, message));
        }
        let layers = section_layers(config, rows, &entry.section);
        self.check_deployment(&layers)?;
        // A stored `null` gives no parser a value: a remove is the way to take a stored value away.
        if matches!(change, SettingChange::Set(Value::Null)) {
            return Err(AuthError::new("invalid_value", 400, format!("the value of {key} is null; DELETE removes a stored value")));
        }
        let mut before = rows.clone();
        match previous {
            Some(value) => before.insert(key.clone(), value.clone()),
            None => before.remove(key),
        };
        if let Err(error) = check(config, &entry.section, &layers, secrets) {
            // A DELETE in a section that fails already goes on: else two bad rows of one section would block each other.
            let removes_from_a_bad_section = *change == SettingChange::Remove
                && check(config, &entry.section, &section_layers(config, &before, &entry.section), secrets).is_err();
            if !removes_from_a_bad_section {
                return Err(invalid_value(key, &error));
            }
        }
        let (old, _) = effective(config, &before, secrets, key).map_err(|error| storage(&error))?;
        Ok(Some(old).filter(|old| !old.is_null()))
    }

    /// The value of the key at the start, which `pending` compares with; `None` for a key that applies now.
    fn start_value(&self) -> Result<Option<Value>, AuthError> {
        match self.entry.applies {
            Applies::Now => Ok(None),
            Applies::Restart => {
                let (value, _) = value_in(&self.config, &self.config.layers, &self.key).map_err(|error| storage(&error))?;
                Ok(Some(value))
            }
        }
    }

    /// The layers that the stored rows `rows` after the write give.
    fn written_layers(&self, rows: &BTreeMap<String, Value>, secrets: &BTreeSet<String>) -> Layers {
        let mut layers = section_layers(&self.config, rows, &self.entry.section);
        settle(&self.config, &mut layers, &self.entry.section, secrets);
        layers
    }

    /// The live values of `layers`: `api.tokenStepUp`, and `upgrades.*` for a key of them. This cannot fail, so a write
    /// that is committed always reaches them.
    fn live_values(&self, layers: &Layers) -> (TokenStepUp, Option<UpgradeSettings>) {
        let Judge { config, entry, .. } = self;
        let step_up = layers.raw(&config.registry, TOKEN_STEP_UP).and_then(|(raw, _)| token_step_up_of(&raw));
        let upgrades = match entry.section {
            // A deployment value that does not resolve leaves the live settings as they are.
            CheckSection::Upgrades => UpgradeSettings::resolve(layers, &config.registry).ok(),
            CheckSection::Api | CheckSection::Backup | CheckSection::Mail | CheckSection::Package(_) => None,
        };
        (step_up.unwrap_or(TokenStepUp::Required), upgrades)
    }

    /// The answer for `layers` after the write; `start` is [`Judge::start_value`].
    fn outcome(&self, layers: &Layers, start: Option<&Value>) -> Result<Outcome, AuthError> {
        let (value, source) = value_in(&self.config, layers, &self.key).map_err(|error| storage(&error))?;
        Ok(Outcome {
            source,
            // The row of the key is the written one or gone: the start dropped neither.
            pending: start.is_some_and(|start| value_pending(start, &value, false)),
        })
    }

    /// Refuses a key that a source above the stored values sets, and a write of an endpoint key while such a source sets a
    /// secret of its section (C1): else a write could send that secret to a host of the writer. A remove passes that rule:
    /// it takes away a row that no start uses.
    fn check_deployment(&self, layers: &Layers) -> Result<(), AuthError> {
        let Judge { config, key, entry, .. } = self;
        let mut bare = layers.clone();
        bare.stored.clear();
        match deployment_source(&config.registry, &bare, key, Some(entry)) {
            Some((None, source)) => Err(set_by_deployment(format!("the setting {key} is set by {}", source_words(&source)))),
            Some((Some(secret), source)) if self.change != SettingChange::Remove => {
                Err(set_by_deployment(format!("the setting {key} can send the secret {secret}, which is set by {}", source_words(&source))))
            }
            Some((Some(_), _)) | None => Ok(()),
        }
    }
}

/// The body of `PUT settings/{key}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Put {
    value: Value,
    #[serde(default)]
    dry_run: bool,
}

/// The body of `PUT settings/{key}` of a secret.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PutSecret {
    #[serde(deserialize_with = "erased_on_drop")]
    value: Zeroizing<String>,
    #[serde(default)]
    dry_run: bool,
}

fn erased_on_drop<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(deserializer).map(Zeroizing::new)
}

/// The query of `DELETE settings/{key}`: true for a dry run.
fn dry_run_of(parts: &Parts) -> Result<bool, Refusal> {
    let [dry_run] = query_of(&parts.uri, ["dryRun"])?;
    match dry_run.as_deref() {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(invalid("dryRun is true or false")),
    }
}

/// The key of the path `.../settings/{key}`: one segment, decoded.
fn key_of(path: &str) -> Result<String, Refusal> {
    path.rsplit_once('/')
        .and_then(|(_, segment)| percent_decode_str(segment).decode_utf8().ok())
        .filter(|key| key.len() <= MAX_KEY_BYTES && !key.contains('/'))
        .map(std::borrow::Cow::into_owned)
        .ok_or_else(|| invalid("the key of the path is at most 256 bytes with no slash"))
}

fn refusal(status: u16, code: &'static str, message: &str) -> Refusal {
    Box::new(ApiError::new(status, code, message).response())
}

/// `PUT operator/settings/{key} {value, dryRun?}` and `DELETE operator/settings/{key}?dryRun=true|false`.
pub(super) async fn setting(
    api: &DataApi,
    service: &OperatorService,
    checked: OperatorCaller,
    route: OpRoute,
    parts: &Parts,
    body: &mut Option<Body>,
    (request_id, logged): (&str, &mut Logged),
) -> Result<Response, Refusal> {
    // An org of a shard takes its settings from the supervisor only (I3).
    if service.supervised {
        return Err(refusal(409, "settings_supervised", "the supervisor of this server owns its settings"));
    }
    let Some(config) = service.config.clone() else { return Err(unavailable()) };
    let key = key_of(parts.uri.path())?;
    if config.registry.spec(&key).is_none() {
        // A stored row whose key went can be removed, and nothing else.
        if route != OpRoute::SettingsRemove {
            return Err(unknown_setting());
        }
        return remove_gone(api, checked, key, parts, body, (request_id, logged)).await;
    }
    let not_writable = || refusal(403, "setting_not_writable", "no write of this setting is possible");
    let Some(entry) = allow_entry(&key, &config.registry) else { return Err(not_writable()) };

    let removes = route == OpRoute::SettingsRemove;
    let function = if removes { "remove" } else { "set" };
    let kind = match (entry.secret, removes) {
        (true, false) => "operator.secrets.set",
        (true, true) => "operator.secrets.removed",
        (false, true) => "operator.settings.removed",
        (false, false) if key == TOKEN_STEP_UP => "operator.settings.api_token_step_up",
        (false, false) => "operator.settings.set",
    };
    let family = if entry.secret { "secrets" } else { "settings" };
    let Some(call_group) = OperatorGroup::parse(&format!("{family}:{}", entry.section.name())) else {
        return Err(not_writable());
    };
    let need = needs(&key, &entry);
    let group = GateGroup::Before { need: need.clone(), call_group: call_group.clone(), event: kind, function };
    let gated = gate::open(api, checked, route, parts, body, group, logged).await?;
    // A secret is not a row of `_settings`, and its value is never read back.
    if entry.secret {
        return secret(gated, parts, SecretTarget { config, key, section: entry.section }, need, removes, request_id).await;
    }

    let (change, dry_run) = if removes {
        (SettingChange::Remove, dry_run_of(parts)?)
    } else {
        let [] = query_of(&parts.uri, [])?;
        let Put { value, dry_run } =
            ferrobase_json::from_slice(&gated.bytes).map_err(|_| invalid("the body is {value, dryRun?} with no other key"))?;
        (SettingChange::Set(value), dry_run)
    };
    let applies_at = match entry.applies {
        Applies::Now => "now",
        Applies::Restart => "restart",
    };
    let sensitive = entry.sensitive;
    let judge = Arc::new(Judge { config, key: key.clone(), entry, change: change.clone() });

    let (checking, auth) = (judge.clone(), gated.caller.auth.clone());
    let (previous, start, outcome) = ferrobase_log::spawn_blocking(move || check_now(&checking, &auth))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    if dry_run {
        return Ok(answer(&key, &change, applies_at, &outcome, previous.is_some(), true));
    }

    let need_of_step_up = if key == TOKEN_STEP_UP { StepUpNeed::SessionOnly } else { StepUpNeed::Grantable };
    let (OperatorCaller { auth, caller, actor, source, place, .. }, _) = gated.step_up(&parts.headers, need_of_step_up, request_id).await?;
    let write = SettingWrite { key: key.clone(), change: change.clone(), need, call_group, sensitive, kind };
    let upgrades = service.upgrades.clone();
    let no_scheduler = service.no_scheduler;
    let sets_step_up = key == TOKEN_STEP_UP;
    // The live values change on the thread of the write: a client that goes away cannot stop it between the two.
    let (outcome, removed) = run_held(place, move || {
        let seen = Arc::new(OnceLock::new());
        let (found, checking) = (seen.clone(), judge.clone());
        let check: SettingCheck = Box::new(move |rows, previous, secrets| {
            let old = checking.check(rows, previous, secrets)?;
            // The check runs one time, so the cell is empty.
            let _ = found.set((rows.clone(), secrets.clone()));
            Ok(old)
        });
        let written = auth.operator_setting_write(&caller, &actor, write, check, &source)?;
        // The rest runs off the writer, on the rows of the transaction; `written.order` keeps the live values in the
        // order of the commits.
        let (rows, secrets) = seen.get().ok_or_else(|| AuthError::storage("the write ran no check"))?;
        let layers = judge.written_layers(rows, secrets);
        let (step_up, live_upgrades) = judge.live_values(&layers);
        if sets_step_up {
            auth.set_token_step_up(written.order, step_up);
        }
        if let (Some(value), Some(reason)) = (&live_upgrades, no_scheduler) {
            crate::upgrades::warn_not_here(value, reason);
        }
        if let (Some(cell), Some(value)) = (upgrades, live_upgrades) {
            send_upgrades(&cell, written.order, value);
        }
        Ok((judge.outcome(&layers, start.as_ref())?, written.removed))
    })
    .await
    .map_err(|error| stopped(&error, request_id))?
    .map_err(|error: AuthError| auth_refusal(&error, request_id))?;
    Ok(answer(&key, &change, applies_at, &outcome, removed, false))
}

fn unknown_setting() -> Refusal {
    refusal(404, "unknown_setting", "the server has no setting of this key")
}

/// `DELETE operator/settings/{key}` of a stored row whose key the server does not have, such as a key of a package that
/// went: its `settings:<section>` group (and `packages` for `upgrades`), the dry run or the step-up check, then the
/// remove. No value was in use, so the answer and the event have none.
async fn remove_gone(
    api: &DataApi,
    checked: OperatorCaller,
    key: String,
    parts: &Parts,
    body: &mut Option<Body>,
    (request_id, logged): (&str, &mut Logged),
) -> Result<Response, Refusal> {
    let Some(call_group) = section_of(&key).and_then(|section| OperatorGroup::parse(&format!("settings:{section}"))) else {
        return Err(unknown_setting());
    };
    let mut groups = vec![call_group.clone()];
    if section_of(&key).as_deref() == Some("upgrades") {
        groups.push(OperatorGroup::Packages);
    }
    let need = WriteNeed::Groups(groups);

    let kind = "operator.settings.removed";
    let group = GateGroup::Before { need: need.clone(), call_group: call_group.clone(), event: kind, function: "remove" };
    let gated = gate::open(api, checked, OpRoute::SettingsRemove, parts, body, group, logged).await?;
    // The group comes first: a caller without it does not learn which rows exist.
    let (auth, wanted) = (gated.caller.auth.clone(), key.clone());
    let found = ferrobase_log::spawn_blocking(move || {
        let rows = auth.database().auth_read(rows_in).map_err(|error| storage(&error.into()))?;
        Ok(rows.rows.contains_key(&wanted) || rows.not_json.contains_key(&wanted))
    })
    .await
    .map_err(|error| stopped(&error, request_id))?
    .map_err(|error: AuthError| auth_refusal(&error, request_id))?;
    if !found {
        return Err(unknown_setting());
    }

    let dry_run = dry_run_of(parts)?;
    let answer = |removed: bool| {
        json_answer(&json!({
            "key": key, "removed": removed, "source": SourceKind::Default, "appliesAt": "restart", "pending": false,
            "dryRun": dry_run,
        }))
    };
    if dry_run {
        return Ok(answer(true));
    }
    let (OperatorCaller { auth, caller, actor, source, place, .. }, _) =
        gated.step_up(&parts.headers, StepUpNeed::Grantable, request_id).await?;
    let write = SettingWrite { key: key.clone(), change: SettingChange::Remove, need, call_group, sensitive: false, kind };
    let written = run_held(place, move || auth.operator_setting_write(&caller, &actor, write, Box::new(|_, _, _| Ok(None)), &source))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    Ok(answer(written.removed))
}

/// The secret that a request writes.
struct SecretTarget {
    config: Arc<ConfigSnapshot>,
    key: String,
    section: CheckSection,
}

/// Refuses the remove of a secret that the next start needs with the stored rows `rows`; `stored` are the keys of the
/// stored secrets before the remove. It goes on when the section fails also with the secret, as a remove of a row does.
fn check_secret_remove(target: &SecretTarget, rows: &BTreeMap<String, Value>, stored: &BTreeSet<String>) -> Result<(), AuthError> {
    let SecretTarget { config, key, section } = target;
    let layers = section_layers(config, rows, section);
    let mut after = stored.clone();
    after.remove(key);
    match check(config, section, &layers, &after) {
        Err(error) if check(config, section, &layers, stored).is_ok() => Err(invalid_value(key, &error)),
        _ => Ok(()),
    }
}

/// Zeroes the body of a secret write. A buffer that the transport still shares is left as it is, and so are the copies
/// that the transport made: the value can stay in memory until the server uses that memory again.
fn erase(body: Bytes) {
    if let Ok(mut own) = body.try_into_mut() {
        own.as_mut().zeroize();
    }
}

/// The write of a secret, from the body to the answer. A dry run checks the key, the form of the value, the sources of
/// the deployment and, for a remove, the checks of the next start; the group was checked before the body.
async fn secret(
    mut gated: Gated,
    parts: &Parts,
    target: SecretTarget,
    need: WriteNeed,
    removes: bool,
    request_id: &str,
) -> Result<Response, Refusal> {
    let body = std::mem::take(&mut gated.bytes);
    let (value, dry_run) = if removes {
        (None, dry_run_of(parts)?)
    } else {
        let [] = query_of(&parts.uri, [])?;
        let parsed = ferrobase_json::from_slice::<PutSecret>(&body);
        erase(body);
        // The error of the parse can quote the body: it is not in the answer and not in a log.
        let PutSecret { value, dry_run } =
            parsed.map_err(|_| invalid("the body is {value, dryRun?} with a text value and no other key"))?;
        if value.is_empty() || value.len() > MAX_SECRET_BYTES || value.contains('\0') {
            let message = format!("a secret value is 1 to {MAX_SECRET_BYTES} bytes and has no NUL character");
            return Err(refusal(400, "invalid_value", &message));
        }
        (Some(value), dry_run)
    };

    let target = Arc::new(target);
    let (auth, checking) = (gated.caller.auth.clone(), target.clone());
    let stored = ferrobase_log::spawn_blocking(move || {
        let stored = auth.secrets().operator_check(&auth, &checking.key)?;
        if removes {
            check_secret_remove(&checking, &auth.operator_setting_rows()?, &auth.operator_secret_keys()?)?;
        }
        Ok(stored)
    })
    .await
    .map_err(|error| stopped(&error, request_id))?
    .map_err(|error: AuthError| auth_refusal(&error, request_id))?;
    let key = target.key.clone();
    let restart = stored.restart_needed;
    let config = target.config.clone();
    let answer = |removed: Option<bool>, stored_at: Option<i64>, dry_run: bool| {
        secret_answer(&key, restart, secret_pending(&config, &key, restart, stored_at), removed, dry_run)
    };
    if dry_run {
        let removed = removes.then(|| stored.source == Some(SecretSource::Database));
        // A value of a dry run would be newer than the start.
        return Ok(answer(removed, (!removes).then_some(i64::MAX), true));
    }

    let (OperatorCaller { auth, caller, actor, source, place, .. }, _) =
        gated.step_up(&parts.headers, StepUpNeed::Grantable, request_id).await?;
    let (removed, stored_at) = run_held(place, move || match value {
        Some(value) => auth
            .secrets()
            .operator_set(&auth, &actor, caller.kind, &target.key, value, &need, &source)
            .map(|written| (None, written.updated_at)),
        None => {
            let writing = target.clone();
            let check: SecretCheck = Box::new(move |rows, stored| check_secret_remove(&writing, rows, stored));
            auth.secrets().operator_remove(&auth, &actor, caller.kind, &target.key, &need, check, &source).map(|gone| (Some(gone), None))
        }
    })
    .await
    .map_err(|error| stopped(&error, request_id))?
    .map_err(|error: AuthError| auth_refusal(&error, request_id))?;
    Ok(answer(removed, stored_at, false))
}

/// The answer of a write of a secret, with no value. `removed` is `None` for a `PUT`, and for a `DELETE` it is true when
/// there was a stored value. `pending` is that of [`secret_pending`].
fn secret_answer(key: &str, restart: bool, pending: bool, removed: Option<bool>, dry_run: bool) -> Response {
    let applies_at = if restart { "restart" } else { "now" };
    let answer = match removed {
        None => json!({"key": key, "source": SourceKind::Database, "appliesAt": applies_at, "pending": pending, "dryRun": dry_run}),
        // A remove that the deployment does not refuse leaves no source.
        Some(removed) => json!({
            "key": key, "removed": removed, "source": SourceKind::Default, "appliesAt": applies_at, "pending": pending,
            "dryRun": dry_run,
        }),
    };
    json_answer(&answer)
}

/// The value that the row of the key has, the start value and what the write does.
type Checked = (Option<Value>, Option<Value>, Outcome);

/// The check of the write on the rows as they are now.
fn check_now(judge: &Judge, auth: &Auth) -> Result<Checked, AuthError> {
    let mut rows = auth.operator_setting_rows()?;
    let previous = match &judge.change {
        SettingChange::Set(value) => rows.insert(judge.key.clone(), value.clone()),
        SettingChange::Remove => rows.remove(&judge.key),
    };
    let secrets = auth.operator_secret_keys()?;
    judge.check(&rows, previous.as_ref(), &secrets)?;
    let start = judge.start_value()?;
    let outcome = judge.outcome(&judge.written_layers(&rows, &secrets), start.as_ref())?;
    Ok((previous, start, outcome))
}

fn answer(key: &str, change: &SettingChange, applies_at: &str, outcome: &Outcome, removed: bool, dry_run: bool) -> Response {
    let pending = outcome.pending;
    match change {
        SettingChange::Set(value) => json_answer(&json!({
            "key": key, "value": value, "source": SourceKind::Database, "appliesAt": applies_at, "pending": pending,
            "dryRun": dry_run,
        })),
        SettingChange::Remove => json_answer(&json!({
            "key": key, "removed": removed, "source": outcome.source, "appliesAt": applies_at, "pending": pending,
            "dryRun": dry_run,
        })),
    }
}

/// The body of `PUT mfa`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Mfa {
    require_mfa: bool,
    #[serde(default)]
    dry_run: bool,
}

/// `PUT operator/mfa {requireMfa, dryRun?}`: the org setting `requireMfa`, for a holder of `mfa`.
pub(super) async fn mfa_set(
    api: &DataApi,
    checked: OperatorCaller,
    parts: &Parts,
    body: &mut Option<Body>,
    request_id: &str,
    logged: &mut Logged,
) -> Result<Response, Refusal> {
    let group = GateGroup::Before {
        need: WriteNeed::Groups(vec![OperatorGroup::Mfa]),
        call_group: OperatorGroup::Mfa,
        event: "operator.mfa.set",
        function: "set",
    };
    let gated = gate::open(api, checked, OpRoute::MfaSet, parts, body, group, logged).await?;
    let Mfa { require_mfa, dry_run } = ferrobase_json::from_slice(&gated.bytes)
        .map_err(|_| Box::new(ApiError::invalid_request("the body is {requireMfa, dryRun?} with no other key").response()))?;
    operator_mfa_check(&gated.caller.auth).map_err(|error| auth_refusal(&error, request_id))?;
    let answer = json!({"requireMfa": require_mfa, "dryRun": dry_run});
    if dry_run {
        return Ok(json_answer(&answer));
    }
    let (OperatorCaller { auth, caller, actor, source, place, .. }, _) =
        gated.step_up(&parts.headers, StepUpNeed::Grantable, request_id).await?;
    run_held(place, move || operator_mfa_set(&auth, &actor, caller.kind, require_mfa, &source))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    Ok(json_answer(&answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_upgrade_settings_keep_the_value_of_the_later_commit() {
        let cell = UpgradeWatch::new((0, UpgradeSettings::default()));
        let on = UpgradeSettings { auto: true, ..UpgradeSettings::default() };
        send_upgrades(&cell, 2, on.clone());
        send_upgrades(&cell, 1, UpgradeSettings::default());
        assert_eq!(*cell.borrow(), (2, on));
    }
}
