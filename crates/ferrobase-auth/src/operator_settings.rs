//! The write of a stored setting by an operator (the settings screen of an app), and the event writer of the system.
//!
//! The auth crate owns the table `_settings`, the re-read of the actor and the events. The binary owns the checks of the
//! value: it gives them as a [`SettingCheck`], which runs inside the write transaction.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::Ordering,
};

use ferrobase_sync::auth::SessionKind;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::{
    Actor, Auth, AuthError, AuthResult, Caller,
    events::Source,
    manage::{Refusal, actor_in},
    operator::{GroupSet, OperatorEvent, OperatorGroup, TokenStepUp, groups_of, record_operator_in},
};

/// The event of a write of `api.tokenStepUp`: its detail names the value `new`.
const STEP_UP_EVENT: &str = "operator.settings.api_token_step_up";

/// The most bytes of the JSON text of a stored value that is not a secret.
pub const MAX_SETTING_JSON: usize = 16 * 1024;

/// The most bytes of the JSON text of a value in an event.
pub const EVENT_VALUE_BYTES: usize = 1024;

/// What a write does to the stored row of a key.
#[derive(Clone, PartialEq)]
pub enum SettingChange {
    /// Stores this value.
    Set(Value),
    /// Deletes the row.
    Remove,
}

/// No value: a sensitive one would come into a log line through the `Debug` of a write (I12).
impl std::fmt::Debug for SettingChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingChange::Set(_) => f.write_str("Set(..)"),
            SettingChange::Remove => f.write_str("Remove"),
        }
    }
}

/// Who may do a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteNeed {
    /// A superuser in a signed-in session.
    SuperuserSession,
    /// Each of these groups. An empty list is held by nobody.
    Groups(Vec<OperatorGroup>),
    /// A superuser, or each of these groups.
    SuperuserOr(Vec<OperatorGroup>),
}

/// True when `actor`, whose groups are `groups`, meets `need`.
#[must_use]
pub fn need_holds(need: &WriteNeed, actor: &Actor, caller_kind: SessionKind, groups: &GroupSet) -> bool {
    let superuser = matches!(actor, Actor::User { superuser: true, .. });
    let each = |needed: &[OperatorGroup]| !needed.is_empty() && needed.iter().all(|group| groups.holds(group));
    match need {
        WriteNeed::SuperuserSession => superuser && caller_kind == SessionKind::User,
        WriteNeed::Groups(needed) => each(needed),
        WriteNeed::SuperuserOr(needed) => superuser || each(needed),
    }
}

impl WriteNeed {
    /// The group of the call, for the step-up and the event: the first group of the need.
    pub(crate) fn call_group(&self) -> Option<&OperatorGroup> {
        match self {
            WriteNeed::SuperuserSession => None,
            WriteNeed::Groups(needed) | WriteNeed::SuperuserOr(needed) => needed.first(),
        }
    }
}

/// [`need_holds`] as a refusal: `forbidden`.
pub(crate) fn require(need: &WriteNeed, actor: &Actor, kind: SessionKind, groups: &GroupSet) -> AuthResult<()> {
    if need_holds(need, actor, kind, groups) {
        return Ok(());
    }
    Err(AuthError::new("forbidden", 403, "the operator groups of the user do not allow this change"))
}

/// An impersonation or package session changes no setting, secret or org setting.
pub(crate) fn refuse_limited_session(kind: SessionKind) -> AuthResult<()> {
    if matches!(kind, SessionKind::Impersonation | SessionKind::Package) {
        return Err(AuthError::new("not_allowed", 403, "this kind of session cannot change a setting"));
    }
    Ok(())
}

/// One write of a stored setting.
#[derive(Debug, Clone)]
pub struct SettingWrite {
    /// The config key.
    pub key: String,
    /// The change.
    pub change: SettingChange,
    /// Who may do it.
    pub need: WriteNeed,
    /// The group of the call: the group of the step-up and of the event.
    pub call_group: OperatorGroup,
    /// True for a key whose value no event holds.
    pub sensitive: bool,
    /// The event: `operator.settings.set`, `operator.settings.removed` or `operator.settings.api_token_step_up`.
    pub kind: &'static str,
}

/// The checks of the binary. It takes the stored config rows as they are after the change, the value that the row of the
/// key held before (`None` for no row) and the keys of the stored secrets, and gives the value that was in use before the
/// write, or a refusal. It runs inside the write transaction, so it reads no database.
pub type SettingCheck =
    Box<dyn FnOnce(&BTreeMap<String, Value>, Option<&Value>, &BTreeSet<String>) -> Result<Option<Value>, AuthError> + Send>;

/// The check of the binary for the remove of a secret. It takes the stored config rows and the keys of the stored secrets
/// as they are before the remove, or gives a refusal. It runs inside the write transaction, so it reads no database.
pub type SecretCheck = Box<dyn FnOnce(&BTreeMap<String, Value>, &BTreeSet<String>) -> Result<(), AuthError> + Send>;

/// What a write did.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingWritten {
    /// True when the write deleted a row.
    pub removed: bool,
    /// The value that was in use before the write.
    pub old: Option<Value>,
    /// The place of the write among the setting writes of this start: a later commit has a larger number. A live value
    /// takes it, so that an earlier write cannot replace a later one.
    pub order: u64,
}

impl Auth {
    /// The write of one stored setting by an operator, in one write transaction. It reads the actor again from its
    /// session or token row, checks `write.need` with the groups of that actor, gives `check` the stored config rows as
    /// they are after the change, then writes the row and its event. A `forbidden` rolls all back and writes the bounded
    /// refusal event in its own write.
    ///
    /// The live value of a key (such as [`Auth::set_token_step_up`]) is not changed here.
    ///
    /// # Errors
    ///
    /// - `not_allowed`: an impersonation or package session, or an actor that is not the caller.
    /// - `invalid_request`: a key with no `.` (an org setting, which has its own rules).
    /// - `invalid_value`: a value of more than [`MAX_SETTING_JSON`] bytes of JSON text.
    /// - `session_ended`, `invalid_token`, `user_disabled`: the session or the token of the actor ended, or the user is
    ///   disabled.
    /// - `forbidden`: the actor does not meet `write.need` now.
    /// - The error of `check`.
    /// - `storage`, `read_only`.
    pub fn operator_setting_write(
        &self,
        caller: &Caller,
        actor: &Actor,
        write: SettingWrite,
        check: SettingCheck,
        source: &Source,
    ) -> AuthResult<SettingWritten> {
        refuse_limited_session(caller.kind)?;
        let api_token = caller.kind == SessionKind::ApiToken;
        let own_session = matches!(actor, Actor::User { id, session, api_token: token, .. }
            if *id == caller.user && *session == caller.session && *token == api_token);
        if !own_session {
            return Err(AuthError::new("not_allowed", 403, "the actor is not the caller"));
        }
        // The rows of the org settings have no `.`: this write would skip their own rules.
        if !write.key.contains('.') {
            return Err(AuthError::new("invalid_request", 400, "the key is not a config key"));
        }
        if matches!(&write.change, SettingChange::Set(value) if value.to_string().len() > MAX_SETTING_JSON) {
            let message = format!("the value of {} has more than {MAX_SETTING_JSON} bytes of JSON", write.key);
            return Err(AuthError::new("invalid_value", 400, message));
        }

        let function = match write.change {
            SettingChange::Set(_) => "set",
            SettingChange::Remove => "remove",
        };
        let (kind, call_group) = (write.kind, write.call_group.clone());
        let refusal = Refusal::default();
        let kept = refusal.clone();
        let (settings, timer, orders) = (self.settings.clone(), self.timer.clone(), self.setting_orders.clone());
        let (caller_kind, acting, from) = (caller.kind, actor.clone(), source.clone());
        let written = self.db.system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
            let now = timer.now_ms();
            let actor = actor_in(tx, &acting, now).map_err(|error| kept.refuse(error))?;
            require(&write.need, &actor, caller_kind, &groups_of(&settings.operator_permissions, &actor))
                .map_err(|error| kept.refuse(error))?;
            let mut rows = config_rows(tx)?;
            let previous = match &write.change {
                SettingChange::Set(value) => rows.insert(write.key.clone(), value.clone()),
                SettingChange::Remove => rows.remove(&write.key),
            };
            let old = check(&rows, previous.as_ref(), &secret_keys_in(tx)?).map_err(|error| kept.refuse(error))?;
            let removed = match &write.change {
                SettingChange::Set(value) => {
                    let user = match &actor {
                        Actor::User { id, .. } => Some(id.as_str()),
                        Actor::Cli { .. } | Actor::System | Actor::Package { .. } => None,
                    };
                    tx.execute(
                        "INSERT INTO _settings (key, value, updated_at, updated_by) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (key) \
                         DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
                        params![write.key, value.to_string(), now, user],
                    )?;
                    false
                }
                SettingChange::Remove => tx.execute("DELETE FROM _settings WHERE key = ?1", [&write.key])? > 0,
            };
            let group = write.call_group.name();
            let event = OperatorEvent {
                at: now,
                actor: &actor,
                source: &from,
                group: &group,
                function: Some(function),
                outcome: "ok",
                extra: event_detail(&write, old.as_ref()),
            };
            record_operator_in(tx, write.kind, event)?;
            // The one writer thread runs this closure and commits it before the next one: this is the commit order.
            let order = orders.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(SettingWritten { removed, old, order })
        });
        match written {
            Ok((_, written)) => Ok(written),
            Err(error) => {
                let error = refusal.or(error, |error| AuthError::storage(format!("the setting cannot be written: {error}")));
                if error.code == "forbidden" {
                    self.operator_refused(actor, kind, Some(&call_group), Some(function), source);
                }
                Err(error)
            }
        }
    }

    /// The stored config rows as they are now: the check of a change before its write, such as a dry run.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn operator_setting_rows(&self) -> AuthResult<BTreeMap<String, Value>> {
        self.db.auth_read(config_rows).map_err(|error| AuthError::storage(format!("the stored settings cannot be read: {error}")))
    }

    /// The keys that have a stored secret now, with no value: the check of a change before its write.
    ///
    /// # Errors
    ///
    /// `storage`.
    pub fn operator_secret_keys(&self) -> AuthResult<BTreeSet<String>> {
        self.db.auth_read(secret_keys_in).map_err(|error| AuthError::storage(format!("the stored secrets cannot be read: {error}")))
    }

    /// The live value of `api.tokenStepUp`: the step-up check of each operator change reads it.
    #[must_use]
    pub fn token_step_up(&self) -> TokenStepUp {
        self.token_step_up.borrow().1
    }

    /// Sets the live value of `api.tokenStepUp`. Call it after the commit of the change, with the `order` of its
    /// [`SettingWritten`]. A value whose order is not newer than that of the live value is dropped, so two writes that
    /// end at the same time leave the value of the later commit.
    pub fn set_token_step_up(&self, order: u64, value: TokenStepUp) {
        self.token_step_up.send_if_modified(|live| {
            let newer = order > live.0;
            if newer {
                *live = (order, value);
            }
            newer
        });
    }

    /// Writes the operator event `kind` in its own write: an event of a change that the server makes with no request,
    /// such as an automatic upgrade.
    ///
    /// # Errors
    ///
    /// `storage` (also a kind, a detail key or a group that [`record_operator_in`] refuses), `read_only`.
    pub fn operator_event(&self, kind: &str, event: OperatorEvent<'_>) -> AuthResult<()> {
        let (kind, actor, source) = (kind.to_string(), event.actor.clone(), event.source.clone());
        let (group, function, outcome) = (event.group.to_string(), event.function.map(str::to_string), event.outcome.to_string());
        let (at, extra) = (event.at, event.extra);
        self.db
            .system_write_as(actor.audit_kind(), Vec::new(), move |tx| {
                let event = OperatorEvent {
                    at,
                    actor: &actor,
                    source: &source,
                    group: &group,
                    function: function.as_deref(),
                    outcome: &outcome,
                    extra,
                };
                record_operator_in(tx, &kind, event)
            })
            .map(|_| ())
            .map_err(|error| AuthError::storage(format!("the operator event cannot be written: {error}")))
    }
}

/// The stored config rows: the rows of `_settings` whose key has a `.`. A row whose text is not JSON is left out, as at
/// the start, so that it cannot stop the write that replaces or removes it.
pub(crate) fn config_rows(conn: &Connection) -> rusqlite::Result<BTreeMap<String, Value>> {
    let mut statement = conn.prepare("SELECT key, value FROM _settings WHERE instr(key, '.') > 0")?;
    let mut read = statement.query([])?;
    let mut rows = BTreeMap::new();
    while let Some(row) = read.next()? {
        let (key, text): (String, String) = (row.get(0)?, row.get(1)?);
        if let Ok(value) = ferrobase_json::from_str::<Value>(&text) {
            rows.insert(key, value);
        }
    }
    Ok(rows)
}

/// The keys of the rows of `_secrets`.
pub(crate) fn secret_keys_in(conn: &Connection) -> rusqlite::Result<BTreeSet<String>> {
    conn.prepare("SELECT key FROM _secrets")?.query_map([], |row| row.get(0))?.collect()
}

/// The detail of the event of `write`, beside the base keys. A sensitive key has `changed` and no value.
fn event_detail(write: &SettingWrite, old: Option<&Value>) -> Value {
    let mut detail = serde_json::Map::new();
    detail.insert("key".into(), Value::from(write.key.clone()));
    if write.sensitive {
        detail.insert("changed".into(), Value::from(true));
        return Value::Object(detail);
    }
    // The event of `api.tokenStepUp` names its value `new`.
    let name = if write.kind == STEP_UP_EVENT { "new" } else { "value" };
    let value = match &write.change {
        SettingChange::Set(value) => Some(value),
        SettingChange::Remove => None,
    };
    for (name, value) in [(name, value), ("old", old)] {
        let Some(value) = value else { continue };
        let text = value.to_string();
        if text.len() <= EVENT_VALUE_BYTES {
            detail.insert(name.into(), value.clone());
        } else {
            detail.insert(name.into(), Value::from(&text[..text.floor_char_boundary(EVENT_VALUE_BYTES)]));
            detail.insert("truncated".into(), Value::from(true));
        }
    }
    Value::Object(detail)
}
