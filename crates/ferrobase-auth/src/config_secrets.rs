//! The `Secrets` service (Task 9 of part 1e-1): the stored configuration secrets.
//!
//! The value in use of a secret key is the process environment, then the `.env` file, then the row of `_secrets`
//! (spec rulings 6 and 10). A row is sealed with the master key (label `ConfigSecret`), bound to its table and key. A
//! value is a `Zeroizing<String>` wherever Rust holds it. No log line, error message, `Debug` text or event holds a
//! value: each names the key.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
    sync::Arc,
};

use ferrobase_config::{EnvSource, EnvValues, Registry};
use ferrobase_data::WriteError;
use ferrobase_sync::auth::SessionKind;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde_json::json;
use tokio::sync::watch;
use zeroize::{Zeroize as _, Zeroizing};

use crate::{
    Actor, Auth, AuthError, AuthResult,
    events::Source,
    manage::{Refusal, actor_in},
    operator::{OperatorEvent, OperatorGroup, record_operator_in},
    operator_settings::{SecretCheck, WriteNeed, config_rows, refuse_limited_session, require, secret_keys_in},
    ops::note_from,
    secrets::{MasterKey, WrapLabel},
};

/// The most bytes of a secret value.
pub const MAX_SECRET_BYTES: usize = 65_536;

/// The key of the host of an item of a list key (the text before its `=`): two texts with one key are one host. `None`
/// when the text is not a host. The caller gives the function of the key (`packages.npmTokens` compares hosts as the
/// settings do).
pub type ItemKey = fn(&str) -> Option<String>;

/// The table of the stored secrets: the name is bound into each sealed value.
const TABLE: &str = "_secrets";

/// Where the value of a secret comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum SecretSource {
    /// The process environment.
    #[serde(rename = "env")]
    Env,
    /// The `.env` file.
    #[serde(rename = ".env")]
    EnvFile,
    /// The `_secrets` table.
    #[serde(rename = "database")]
    Database,
}

/// A secret as a list shows it: never its value.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretView {
    /// The key.
    pub key: String,
    /// Where the value in use comes from, or none when no source has one.
    pub source: Option<SecretSource>,
    /// When the stored value was written, in milliseconds.
    pub updated_at: Option<i64>,
    /// Who wrote the stored value: `cli`, or a user id.
    pub updated_by: Option<String>,
    /// The source that hides the stored value, when one does.
    pub hidden_by: Option<SecretSource>,
    /// True for a stored row whose key is not a secret key of this server (a key that a change took away): it can only
    /// be removed.
    pub unknown: bool,
    /// True when the value in use is an env value with no text: the start takes it as set, so it hides the stored value
    /// and a service that reads it gets an empty secret.
    pub empty: bool,
    /// True when the key is in a `required` list of an installed Rust package: the package reads its secrets at the
    /// start, so a new value takes effect after a restart.
    pub restart_needed: bool,
}

/// One write of the operator path.
struct SecretWrite<'a> {
    actor: &'a Actor,
    kind: SessionKind,
    key: &'a str,
    need: &'a WriteNeed,
    source: &'a Source,
    function: &'static str,
    event: &'static str,
}

/// The stored configuration secrets, and the env values of the same keys.
pub struct Secrets {
    /// The secret keys of the server: those of the start, and those that a package operation added
    /// ([`Secrets::add_keys`]).
    keys: std::sync::RwLock<BTreeSet<String>>,
    /// The keys whose change needs a restart.
    restart: BTreeSet<String>,
    /// The keys that hold a list of items, with the key function of the host of an item.
    repeat: BTreeMap<String, ItemKey>,
    /// The env values of the secret keys only (`FERROBASE_SECRET_KEY` is not kept), with where each came from.
    env: BTreeMap<String, (Zeroizing<String>, SecretSource)>,
    /// A number that grows at each change of a stored value. It holds no value.
    generation: watch::Sender<u64>,
}

impl Secrets {
    /// The service for `keys` (the secret keys of the registry of the server): it keeps the values of `env` whose names
    /// are the env names of these keys. `restart` holds the keys whose change needs a restart (the full keys of the
    /// `required` lists of the installed Rust packages).
    #[must_use]
    pub fn new(keys: Vec<String>, restart: BTreeSet<String>, repeat: BTreeMap<String, ItemKey>, env: &EnvValues) -> Secrets {
        let kept = keys
            .iter()
            .filter_map(|key| {
                let (value, from) = env.get(&Registry::env_name(key))?;
                // The env file of the supervisor is the environment of an org of a shard.
                let source = if from == EnvSource::File { SecretSource::EnvFile } else { SecretSource::Env };
                Some((key.clone(), (Zeroizing::new(value.to_string()), source)))
            })
            .collect();
        Secrets { keys: std::sync::RwLock::new(keys.into_iter().collect()), restart, repeat, env: kept, generation: watch::channel(0).0 }
    }

    /// The items in use of `key` and where they come from. A key that holds a list gives each item: the env value split
    /// on `,`, else the stored items. Any other key gives its value as the one item.
    ///
    /// # Errors
    ///
    /// As [`Secrets::get`].
    pub fn items(&self, auth: &Auth, key: &str) -> AuthResult<Option<(Vec<Zeroizing<String>>, SecretSource)>> {
        let Some((value, source)) = self.get(auth, key)? else { return Ok(None) };
        if !self.repeat.contains_key(key) {
            return Ok(Some((vec![value], source)));
        }
        let separator = if source == SecretSource::Database { '\n' } else { ',' };
        let items = value.split(separator).map(str::trim).filter(|item| !item.is_empty()).map(|item| Zeroizing::new(item.to_string()));
        Ok(Some((items.collect(), source)))
    }

    /// Removes the stored item of `host` from the list `key`; the row goes with its last item, and the event
    /// `secret.removed` (the key only) is written for each removal. True when an item went.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a key that does not hold a list; `forbidden` for a user who is not a superuser;
    /// `shard_level_key` in an org of a shard for a key that the service holds ([`Auth::supervise`]); `storage`.
    pub fn remove_item(&self, auth: &Auth, actor: &Actor, key: &str, host: &str) -> AuthResult<bool> {
        superuser_only(actor)?;
        auth.refuse_held_key(key)?;
        self.check_key(key)?;
        let Some(item_key) = self.repeat.get(key).copied() else {
            return Err(invalid(format!("{key} holds one value, not a list of items: remove the key")));
        };
        let Some(host_key) = host_key_of(host, item_key) else {
            return Err(invalid(format!("\"{}\" is not a host of the list {key}", clipped(host))));
        };
        let service = auth.arc()?;
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let (name, actor, now) = (key.to_string(), actor.clone(), auth.timer.now_ms());
        let written = auth.db.system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
            let actor = actor_in(tx, &actor, now).map_err(|error| kept.refuse(error))?;
            superuser_only(&actor).map_err(|error| kept.refuse(error))?;
            let master = service.master();
            let Some(current) = stored_in(tx, &master, &name).map_err(|error| kept.refuse(error))? else { return Ok(false) };
            let Some(rest) = without_host(&current, &host_key, item_key) else { return Ok(false) };
            if rest.is_empty() {
                tx.execute("DELETE FROM _secrets WHERE key = ?1", [&name])?;
            } else {
                let sealed = master
                    .wrap_key(WrapLabel::ConfigSecret)
                    .seal(TABLE, name.as_bytes(), rest.as_bytes())
                    .map_err(|error| kept.refuse(error))?;
                master.binding().write(tx).map_err(|error| WriteError::Storage(error.to_string()))?;
                tx.execute(
                    "UPDATE _secrets SET value = ?2, updated_at = ?3, updated_by = ?4 WHERE key = ?1",
                    params![name, sealed, now, updated_by(&actor)],
                )?;
            }
            note_from(tx, "secret.removed", None, &actor, now, json!({"key": name}), &Source::default())?;
            Ok(true)
        });
        let (_, gone) = written.map_err(|error| {
            refusal.or(error, |error| AuthError::storage(format!("an item of the secret {key} cannot be removed: {error}")))
        })?;
        if gone {
            self.generation.send_modify(|generation| *generation += 1);
            tracing::info!(key, "an item of a stored configuration secret was removed");
        }
        Ok(gone)
    }

    /// Adds `keys` to the secret keys of the server (plan 4c, ruling 41): the keys of a package that an operation installed
    /// on the running server. A stored value of them can then be set and read; an env value of them is not read (the env
    /// is read at the start only).
    pub fn add_keys(&self, keys: &[String]) {
        self.keys.write().unwrap_or_else(std::sync::PoisonError::into_inner).extend(keys.iter().cloned());
    }

    /// The secret keys now.
    fn key_set(&self) -> BTreeSet<String> {
        self.keys.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The value in use of `key` and where it comes from: the env value, then the `.env` value, then the stored value.
    /// `None` when no source has one.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a key that is not a secret key; `storage` when the database cannot be read or the stored
    /// value does not open with the master key.
    pub fn get(&self, auth: &Auth, key: &str) -> AuthResult<Option<(Zeroizing<String>, SecretSource)>> {
        self.check_key(key)?;
        if let Some((value, source)) = self.env.get(key) {
            return Ok(Some((value.clone(), *source)));
        }
        // A master key rotation that commits between the read of the key and the read of the row makes the first try
        // fail; the key has then changed, and the next try reads the new one.
        for _ in 0..3 {
            let master = auth.master();
            let name = key.to_string();
            let sealed: Option<Vec<u8>> = auth
                .db
                .auth_read(move |conn| conn.query_row("SELECT value FROM _secrets WHERE key = ?1", [name], |row| row.get(0)).optional())
                .map_err(|error| AuthError::storage(format!("the stored secrets cannot be read: {error}")))?;
            let Some(sealed) = sealed else { return Ok(None) };
            match master.wrap_key(WrapLabel::ConfigSecret).open(TABLE, key.as_bytes(), &sealed) {
                Ok(plain) => return text_of(plain, key).map(|text| Some((text, SecretSource::Database))),
                Err(_) if !Arc::ptr_eq(&auth.master(), &master) => {}
                Err(_) => break,
            }
        }
        Err(does_not_open(key))
    }

    /// Stores `value` for `key`: sealed on the writer with the master key that it reads there, with the check value of
    /// the key, the row and the event `secret.set` (the key only), in one write. After the commit the generation
    /// grows. The env value of the key still wins; the view says so.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a key that is not a secret key, or a value that is empty, longer than
    /// [`MAX_SECRET_BYTES`] or holds a NUL; `forbidden` for a user who is not a superuser; `shard_level_key` in an org
    /// of a shard for a key that the service holds ([`Auth::supervise`]); `storage`.
    pub fn set(&self, auth: &Auth, actor: &Actor, key: &str, value: Zeroizing<String>) -> AuthResult<SecretView> {
        self.check_key(key)?;
        check_value(&value)?;
        let repeat = self.repeat.get(key).copied();
        if let Some(item_key) = repeat {
            check_item(&value, item_key)?;
        }
        superuser_only(actor)?;
        auth.refuse_held_key(key)?;
        let service = auth.arc()?;
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let (name, actor, now) = (key.to_string(), actor.clone(), auth.timer.now_ms());
        let written = auth.db.system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
            let actor = actor_in(tx, &actor, now).map_err(|error| kept.refuse(error))?;
            superuser_only(&actor).map_err(|error| kept.refuse(error))?;
            // Sealed on the writer with the key of this moment: a rotation cannot commit between the seal and the write.
            let master = service.master();
            // A list key stores one item for each call: the item joins the items of the row, in the place of the item of
            // its host.
            let to_seal = if let Some(item_key) = repeat {
                let current = stored_in(tx, &master, &name).map_err(|error| kept.refuse(error))?;
                let merged = merge_item(current.as_ref().map(|text| text.as_str()), &value, item_key);
                check_value(&merged).map_err(|error| kept.refuse(error))?;
                merged
            } else {
                value
            };
            let by = seal_in(tx, &master, &name, &to_seal, &actor, now, &kept)?;
            note_from(tx, "secret.set", None, &actor, now, json!({"key": name}), &Source::default())?;
            Ok(by)
        });
        let (_, by) = written
            .map_err(|error| refusal.or(error, |error| AuthError::storage(format!("the secret {key} cannot be stored: {error}"))))?;
        self.generation.send_modify(|generation| *generation += 1);
        tracing::info!(key, "a stored configuration secret was set");
        // The answer of a set is about the stored value: its source is the database, and `hidden_by` says if an env value
        // hides it.
        Ok(SecretView { source: Some(SecretSource::Database), ..self.view(key, Some(&(now, by))) })
    }

    /// Removes the stored value of `key`, with the event `secret.removed` (the key only). True when a row went; the
    /// generation grows then, and only then.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a key that is not a secret key and has no stored row (a row of a key that the server does not
    /// read any more can be removed: it is the only way to clear it); `forbidden` for a user who is not a superuser;
    /// `shard_level_key` in an org of a shard for a key that the service holds ([`Auth::supervise`]); `storage`.
    pub fn remove(&self, auth: &Auth, actor: &Actor, key: &str) -> AuthResult<bool> {
        let not_a_key = self.check_key(key).err();
        superuser_only(actor)?;
        auth.refuse_held_key(key)?;
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let (name, actor, now) = (key.to_string(), actor.clone(), auth.timer.now_ms());
        let written = auth.db.system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
            let actor = actor_in(tx, &actor, now).map_err(|error| kept.refuse(error))?;
            superuser_only(&actor).map_err(|error| kept.refuse(error))?;
            if let Some(error) = not_a_key {
                let stored: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM _secrets WHERE key = ?1)", [&name], |row| row.get(0))?;
                if !stored {
                    return Err(kept.refuse(error));
                }
            }
            let gone = tx.execute("DELETE FROM _secrets WHERE key = ?1", [&name])? > 0;
            if gone {
                note_from(tx, "secret.removed", None, &actor, now, json!({"key": name}), &Source::default())?;
            }
            Ok(gone)
        });
        let (_, gone) = written
            .map_err(|error| refusal.or(error, |error| AuthError::storage(format!("the secret {key} cannot be removed: {error}"))))?;
        if gone {
            self.generation.send_modify(|generation| *generation += 1);
            tracing::info!(key, "a stored configuration secret was removed");
        }
        Ok(gone)
    }

    /// The set of the operator path (the settings screen of an app): the seal, the row, the check of the held keys and the
    /// generation of [`Secrets::set`], with `need` in place of the superuser rule and the event `operator.secrets.set`
    /// (the key only) in place of `secret.set`. A list key is not written here. The caller checks that a screen may write
    /// the key.
    ///
    /// # Errors
    ///
    /// - `not_allowed`: an impersonation or package session.
    /// - `invalid_request`: a key that is not a secret key or holds a list, or a value that [`Secrets::set`] refuses.
    /// - `forbidden`: the actor does not meet `need`, before the write or in it; with the bounded refusal event.
    /// - `set_by_deployment`: the env or the `.env` file has a value of the key.
    /// - `shard_level_key`: an org of a shard, for a key that the service holds ([`Auth::supervise`]).
    /// - `session_ended`, `invalid_token`, `user_disabled`: the session or the token of the actor ended, or the user is
    ///   disabled.
    /// - `storage`, `read_only`.
    #[allow(clippy::too_many_arguments, reason = "each is one part of one write")]
    pub fn operator_set(
        &self,
        auth: &Auth,
        actor: &Actor,
        kind: SessionKind,
        key: &str,
        value: Zeroizing<String>,
        need: &WriteNeed,
        source: &Source,
    ) -> AuthResult<SecretView> {
        refuse_limited_session(kind)?;
        self.check_key(key)?;
        check_value(&value)?;
        self.refuse_list_key(key)?;
        let write = SecretWrite { actor, kind, key, need, source, function: "set", event: "operator.secrets.set" };
        let service = auth.arc()?;
        let name = key.to_string();
        let row = self.operator_write(auth, write, move |tx, actor, now, kept| {
            let by = seal_in(tx, &service.master(), &name, &value, actor, now, kept)?;
            Ok((Some((now, by)), true))
        })?;
        self.generation.send_modify(|generation| *generation += 1);
        tracing::info!(key, "a stored configuration secret was set");
        Ok(SecretView { source: Some(SecretSource::Database), ..self.view(key, row.as_ref()) })
    }

    /// The remove of the operator path: [`Secrets::remove`] with the rules of [`Secrets::operator_set`] and the event
    /// `operator.secrets.removed`. A stale row of a key that the server does not read is not removed here. True when a
    /// row went; the event and the generation follow only then. `check` runs in the transaction before the row goes, so
    /// that no other write can come between the check and the remove.
    ///
    /// # Errors
    ///
    /// As [`Secrets::operator_set`], and the refusal of `check`.
    #[allow(clippy::too_many_arguments, reason = "each is one part of one write")]
    pub fn operator_remove(
        &self,
        auth: &Auth,
        actor: &Actor,
        kind: SessionKind,
        key: &str,
        need: &WriteNeed,
        check: SecretCheck,
        source: &Source,
    ) -> AuthResult<bool> {
        refuse_limited_session(kind)?;
        self.check_key(key)?;
        self.refuse_list_key(key)?;
        let write = SecretWrite { actor, kind, key, need, source, function: "remove", event: "operator.secrets.removed" };
        let name = key.to_string();
        let gone = self.operator_write(auth, write, move |tx, _, _, kept| {
            check(&config_rows(tx)?, &secret_keys_in(tx)?).map_err(|error| kept.refuse(error))?;
            let gone = tx.execute("DELETE FROM _secrets WHERE key = ?1", [&name])? > 0;
            Ok((gone, gone))
        })?;
        if gone {
            self.generation.send_modify(|generation| *generation += 1);
            tracing::info!(key, "a stored configuration secret was removed");
        }
        Ok(gone)
    }

    /// What [`Secrets::operator_set`] and [`Secrets::operator_remove`] check of the key, for a dry run of them: the key,
    /// and no value of the deployment. It gives the view of the key now. It checks no actor and writes nothing.
    ///
    /// # Errors
    ///
    /// `invalid_request` for a key that is not a secret key or holds a list; `set_by_deployment`; `storage`.
    pub fn operator_check(&self, auth: &Auth, key: &str) -> AuthResult<SecretView> {
        self.check_key(key)?;
        self.refuse_list_key(key)?;
        self.refuse_deployment(key)?;
        let name = key.to_string();
        let row: Option<(i64, String)> = auth
            .db
            .auth_read(move |conn| {
                conn.query_row("SELECT updated_at, updated_by FROM _secrets WHERE key = ?1", [name], |row| Ok((row.get(0)?, row.get(1)?)))
                    .optional()
            })
            .map_err(|error| AuthError::storage(format!("the stored secrets cannot be read: {error}")))?;
        Ok(self.view(key, row.as_ref()))
    }

    /// The source of the deployment that gives `key`: the env or the `.env` file. A screen cannot change such a key.
    #[must_use]
    pub fn deployment_source(&self, key: &str) -> Option<SecretSource> {
        self.env.get(key).map(|(_, source)| *source)
    }

    fn refuse_deployment(&self, key: &str) -> AuthResult<()> {
        let from = match self.deployment_source(key) {
            None | Some(SecretSource::Database) => return Ok(()),
            Some(SecretSource::Env) => "env",
            Some(SecretSource::EnvFile) => ".env",
        };
        Err(AuthError::new("set_by_deployment", 409, format!("the deployment sets {key} ({from}): change it there")))
    }

    fn refuse_list_key(&self, key: &str) -> AuthResult<()> {
        if self.repeat.contains_key(key) {
            return Err(invalid("a list secret is not written here".to_string()));
        }
        Ok(())
    }

    /// The one write transaction of the operator path. The need, the deployment and the held keys are checked before it;
    /// in it the actor is read again and the need and the deployment are checked again. `change` gives its result and
    /// true when it changed a row: only then the event is written. The need is first, so that a caller who may not write
    /// learns nothing of the deployment or of the held keys.
    fn operator_write<T: Send + 'static>(
        &self,
        auth: &Auth,
        write: SecretWrite<'_>,
        change: impl FnOnce(&Transaction<'_>, &Actor, i64, &Refusal) -> Result<(T, bool), WriteError> + Send + 'static,
    ) -> AuthResult<T> {
        let SecretWrite { actor, kind, key, need, source, function, event } = write;
        let refused = |error: AuthError| {
            if error.code == "forbidden" {
                auth.operator_refused(actor, event, need.call_group(), Some(function), source);
            }
            error
        };
        require(need, actor, kind, &auth.operator_groups(actor)).map_err(refused)?;
        self.refuse_deployment(key)?;
        auth.refuse_held_key(key)?;
        let service = auth.arc()?;
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let (name, acting, need_now, from) = (key.to_string(), actor.clone(), need.clone(), source.clone());
        let group = need.call_group().map_or_default(OperatorGroup::name);
        let written = auth.db.system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
            let now = service.timer.now_ms();
            let actor = actor_in(tx, &acting, now).map_err(|error| kept.refuse(error))?;
            require(&need_now, &actor, kind, &service.operator_groups(&actor)).map_err(|error| kept.refuse(error))?;
            service.secrets().refuse_deployment(&name).map_err(|error| kept.refuse(error))?;
            let (result, changed) = change(tx, &actor, now, &kept)?;
            if changed {
                let entry = OperatorEvent {
                    at: now,
                    actor: &actor,
                    source: &from,
                    group: &group,
                    function: Some(function),
                    outcome: "ok",
                    extra: json!({"key": name}),
                };
                record_operator_in(tx, event, entry)?;
            }
            Ok(result)
        });
        match written {
            Ok((_, result)) => Ok(result),
            Err(error) => {
                Err(refused(refusal.or(error, |error| AuthError::storage(format!("the secret {key} cannot be written: {error}")))))
            }
        }
    }

    /// Each secret key of the server with its source, and each stored row of a key that the server does not read (marked
    /// `unknown`), in key order. A value is never in a view.
    ///
    /// # Errors
    ///
    /// `storage` when the database cannot be read.
    pub fn list(&self, auth: &Auth) -> AuthResult<Vec<SecretView>> {
        let rows: BTreeMap<String, (i64, String)> = auth
            .db
            .auth_read(|conn| {
                conn.prepare("SELECT key, updated_at, updated_by FROM _secrets ORDER BY key")?
                    .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
                    .collect()
            })
            .map_err(|error| AuthError::storage(format!("the stored secrets cannot be read: {error}")))?;
        let keys = self.key_set();
        let mut views: Vec<SecretView> = keys.iter().map(|key| self.view(key, rows.get(key))).collect();
        views.extend(rows.iter().filter(|(key, _)| !keys.contains(key.as_str())).map(|(key, row)| SecretView {
            key: key.clone(),
            source: Some(SecretSource::Database),
            updated_at: Some(row.0),
            updated_by: Some(row.1.clone()),
            hidden_by: None,
            unknown: true,
            empty: false,
            restart_needed: false,
        }));
        views.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(views)
    }

    /// A receiver of the generation: it grows at each change of a stored value, so a reader of a secret reads it
    /// again at once.
    #[must_use]
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    fn view(&self, key: &str, row: Option<&(i64, String)>) -> SecretView {
        let env = self.env.get(key).map(|(_, source)| *source);
        SecretView {
            key: key.to_string(),
            source: env.or_else(|| row.map(|_| SecretSource::Database)),
            updated_at: row.map(|(at, _)| *at),
            updated_by: row.map(|(_, by)| by.clone()),
            hidden_by: row.and(env),
            unknown: false,
            empty: self.env.get(key).is_some_and(|(value, _)| value.is_empty()),
            restart_needed: self.restart.contains(key),
        }
    }

    fn check_key(&self, key: &str) -> AuthResult<()> {
        let known = self.key_set();
        if known.contains(key) {
            return Ok(());
        }
        let keys: Vec<&str> = known.iter().map(String::as_str).collect();
        // A text that is not of the form of a key can be a secret that was typed in the place of a key: it is not echoed.
        Err(invalid(format!(
            "{} is not a secret key of this server; the secret keys are: {}",
            ferrobase_config::shown_key(key),
            keys.join(", ")
        )))
    }
}

/// The keys only: a value can be a secret.
impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets").field("keys", &self.key_set()).field("env", &self.env.keys()).finish()
    }
}

/// The stored value of `key` in the data directory `data` with no server and no write: a read-only connection, and the
/// master key of the directory (`env` may give it). `None` when the database, the table or the row is not there. The
/// master key is read only when the row exists, so a directory with no stored value makes no key file. The value is the
/// stored text as it is: the items of a list key are separated by a new line. It does not read the env value of `key`.
///
/// # Errors
///
/// `storage` when the database cannot be read or the stored value does not open with the master key.
pub fn stored_secret_offline(data: &Path, env: &EnvValues, key: &str) -> AuthResult<Option<Zeroizing<String>>> {
    let file = ferrobase_data::database_file(&data.join(crate::secrets::DATABASE_DIR));
    let failed = |error: &dyn fmt::Display| AuthError::storage(format!("the database {} cannot be read: {error}", file.display()));
    match std::fs::symlink_metadata(&file) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(&error)),
    }
    // No `no_follow`: the data directory of this command may sit behind a link.
    let conn = ferrobase_data::connection::open_unchanged(&file, false).map_err(|error| failed(&error))?;
    let exists: bool = conn
        .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)", [TABLE], |row| row.get(0))
        .map_err(|error| failed(&error))?;
    if !exists {
        return Ok(None);
    }
    let sealed: Option<Vec<u8>> =
        conn.query_row("SELECT value FROM _secrets WHERE key = ?1", [key], |row| row.get(0)).optional().map_err(|error| failed(&error))?;
    let Some(sealed) = sealed else { return Ok(None) };
    // The `_secrets` row is a keyed row, so no key file is made here: the wrapped tables of the packages do not change
    // the answer.
    let (master, _) = crate::secrets::MasterKey::load_offline(data, env, &[])?;
    let plain = master.wrap_key(WrapLabel::ConfigSecret).open(TABLE, key.as_bytes(), &sealed).map_err(|_| does_not_open(key))?;
    text_of(plain, key).map(Some)
}

/// [`list_offline`], with a row marked `unknown` when its key is not in `keys` (the secret keys of the server).
///
/// # Errors
///
/// As [`list_offline`].
pub fn list_offline_for(data: &Path, keys: &[impl AsRef<str>]) -> AuthResult<Vec<SecretView>> {
    let mut views = list_offline(data)?;
    for view in &mut views {
        view.unknown = !keys.iter().any(|key| key.as_ref() == view.key);
    }
    Ok(views)
}

/// The stored value of `key` in the data directory `data`, opened with the key file of the directory (no env key). For
/// the tests of the CLI: they read back what a command stored.
///
/// # Panics
///
/// When the key file, the database or the row cannot be read.
#[cfg(feature = "test-support")]
#[must_use]
#[allow(clippy::expect_used, reason = "a helper of the tests")]
pub fn stored_value_for_tests(data: &Path, key: &str) -> Zeroizing<String> {
    let env = EnvValues::new(BTreeMap::new(), BTreeMap::new());
    let (master, _) = crate::secrets::MasterKey::load_offline(data, &env, &[]).expect("the master key");
    let file = ferrobase_data::database_file(&data.join(crate::secrets::DATABASE_DIR));
    // No `no_follow`: the data directory of this command may sit behind a link.
    let conn = ferrobase_data::connection::open_unchanged(&file, false).expect("the database");
    let sealed: Vec<u8> = conn.query_row("SELECT value FROM _secrets WHERE key = ?1", [key], |row| row.get(0)).expect("the row");
    let plain = master.wrap_key(WrapLabel::ConfigSecret).open(TABLE, key.as_bytes(), &sealed).expect("the value opens");
    text_of(plain, key).expect("text")
}

/// The keys and times of `_secrets` with no master key and no write (spec ruling 38): a read-only (`query_only`)
/// connection to `<data>/db`. A missing database or table is an empty list. `source` is `Database`; `hidden_by` is
/// none, as no env is read here.
///
/// # Errors
///
/// `storage` when the database exists and cannot be read.
pub fn list_offline(data: &Path) -> AuthResult<Vec<SecretView>> {
    let file = ferrobase_data::database_file(&data.join(crate::secrets::DATABASE_DIR));
    let failed = |error: &dyn fmt::Display| AuthError::storage(format!("the database {} cannot be read: {error}", file.display()));
    match std::fs::symlink_metadata(&file) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(failed(&error)),
    }
    // No `no_follow`: the data directory of this command may sit behind a link.
    let conn = ferrobase_data::connection::open_unchanged(&file, false).map_err(|error| failed(&error))?;
    let exists: bool = conn
        .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)", [TABLE], |row| row.get(0))
        .map_err(|error| failed(&error))?;
    if !exists {
        return Ok(Vec::new());
    }
    let rows = conn
        .prepare("SELECT key, updated_at, updated_by FROM _secrets ORDER BY key")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| {
                    Ok(SecretView {
                        key: row.get(0)?,
                        source: Some(SecretSource::Database),
                        updated_at: Some(row.get(1)?),
                        updated_by: Some(row.get(2)?),
                        hidden_by: None,
                        unknown: false,
                        empty: false,
                        restart_needed: false,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|error| failed(&error))?;
    Ok(rows)
}

fn invalid(message: String) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// A value of 1 to [`MAX_SECRET_BYTES`] bytes with no NUL. The message never holds the value.
fn check_value(value: &str) -> AuthResult<()> {
    if value.is_empty() || value.len() > MAX_SECRET_BYTES || value.contains('\0') {
        return Err(invalid(format!("a secret value is 1 to {MAX_SECRET_BYTES} bytes and has no NUL character")));
    }
    Ok(())
}

/// An item of a list key: `<host>=<token>` with a host, a token and no line break. The message never holds the item.
fn check_item(item: &str, item_key: ItemKey) -> AuthResult<()> {
    let well_formed = item
        .split_once('=')
        .is_some_and(|(host, token)| host_key_of(host, item_key).is_some() && !token.is_empty() && !token.contains(char::is_control));
    if well_formed {
        return Ok(());
    }
    Err(invalid("a list secret takes one item <host>=<token>, with a valid host, a token and no control character".to_string()))
}

/// The key of a host text, by the function of the list.
fn host_key_of(host: &str, item_key: ItemKey) -> Option<String> {
    item_key(host.trim())
}

/// The key of the host of a stored line (the text before its first `=`).
fn line_key(line: &str, item_key: ItemKey) -> Option<String> {
    host_key_of(line.split('=').next().unwrap_or_default(), item_key)
}

/// `text` cut at 60 characters and escaped, so a message never holds raw input.
fn clipped(text: &str) -> String {
    text.chars().take(60).flat_map(char::escape_debug).collect()
}

/// The stored items with `item` in the place of the item of its host (`h` and `h:443` are one host), or at the end. The
/// items are lines.
fn merge_item(current: Option<&str>, item: &str, item_key: ItemKey) -> Zeroizing<String> {
    let host = line_key(item, item_key);
    let mut lines: Vec<&str> = current.map_or_default(|text| text.split('\n').collect());
    match lines.iter().position(|line| line_key(line, item_key) == host) {
        Some(at) => lines[at] = item,
        None => lines.push(item),
    }
    Zeroizing::new(lines.join("\n"))
}

/// The stored items without the item whose host has the key `host_key`; `None` when no item has that host.
fn without_host(current: &str, host_key: &str, item_key: ItemKey) -> Option<Zeroizing<String>> {
    let lines: Vec<&str> = current.split('\n').collect();
    let kept: Vec<&str> = lines.iter().copied().filter(|line| line_key(line, item_key).as_deref() != Some(host_key)).collect();
    (kept.len() < lines.len()).then(|| Zeroizing::new(kept.join("\n")))
}

/// Seals `value` for `key` with `master` and writes its row, with the check value of the key. Gives `updated_by`.
fn seal_in(
    tx: &Transaction<'_>,
    master: &MasterKey,
    key: &str,
    value: &str,
    actor: &Actor,
    now: i64,
    kept: &Refusal,
) -> Result<String, WriteError> {
    let sealed =
        master.wrap_key(WrapLabel::ConfigSecret).seal(TABLE, key.as_bytes(), value.as_bytes()).map_err(|error| kept.refuse(error))?;
    master.binding().write(tx).map_err(|error| WriteError::Storage(error.to_string()))?;
    let by = updated_by(actor);
    tx.execute(
        "INSERT INTO _secrets (key, value, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at, \
         updated_by = excluded.updated_by",
        params![key, sealed, now, by],
    )?;
    Ok(by)
}

/// The opened stored value of `key`, read inside the write that changes it.
fn stored_in(tx: &rusqlite::Connection, master: &MasterKey, key: &str) -> AuthResult<Option<Zeroizing<String>>> {
    let sealed: Option<Vec<u8>> = tx
        .query_row("SELECT value FROM _secrets WHERE key = ?1", [key], |row| row.get(0))
        .optional()
        .map_err(|error| AuthError::storage(format!("the stored secrets cannot be read: {error}")))?;
    let Some(sealed) = sealed else { return Ok(None) };
    let plain = master.wrap_key(WrapLabel::ConfigSecret).open(TABLE, key.as_bytes(), &sealed).map_err(|_| does_not_open(key))?;
    text_of(plain, key).map(Some)
}

fn superuser_only(actor: &Actor) -> AuthResult<()> {
    match actor {
        Actor::User { superuser: false, .. } => Err(AuthError::new("forbidden", 403, "only a superuser can change the stored secrets")),
        // A package changes no stored secret (plan mail-1b, ruling 7: its one write is a disable).
        Actor::Package { .. } => Err(AuthError::new("not_allowed", 403, "a package cannot change the stored secrets")),
        _ => Ok(()),
    }
}

/// `updated_by` of a row (spec ruling 7): `cli`, or the id of the user.
fn updated_by(actor: &Actor) -> String {
    match actor {
        Actor::User { id, .. } => id.as_str().to_string(),
        Actor::Cli { .. } => "cli".to_string(),
        Actor::System => "system".to_string(),
        Actor::Package { name } => format!("package:{name}"),
    }
}

fn does_not_open(key: &str) -> AuthError {
    AuthError::storage(format!("the secret {key} does not open with the master key"))
}

/// The opened bytes as text with no plain copy: the vector moves into the string, and a vector that is not UTF-8 is
/// erased.
fn text_of(mut plain: Zeroizing<Vec<u8>>, key: &str) -> AuthResult<Zeroizing<String>> {
    let bytes = std::mem::take(&mut *plain);
    match String::from_utf8(bytes) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(error) => {
            error.into_bytes().zeroize();
            Err(does_not_open(key))
        }
    }
}
