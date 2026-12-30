//! The operator groups of the operator functions of an app (plan G16 PR 2, rulings 4 to 6).
//!
//! An operator function needs one group. The key `operator.permissions` gives each role of `auth.roles` its groups. A
//! superuser holds each group. The CLI, the server and a package hold no group here: the control socket has its own
//! rule. The key `api.tokenStepUp` says if an API token needs a step-up grant to make a change.
use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::WriteError;
use rusqlite::{OptionalExtension as _, Transaction, params};
use serde_json::Value;

use crate::{
    events::{EventFields, Source, record_in},
    service::{Actor, Auth},
    sessions::FailureBound,
};

/// The section of a `settings:` or `secrets:` group: each section (`*`), or one section by name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    /// `*`: each section.
    All,
    /// One section: `backup`, `upgrades`, `packages`, `auth`, `mail`, `api`, or `pkg.<name>` for the keys of a package.
    Named(String),
}

/// The sections that are not of a package.
const SECTIONS: [&str; 6] = ["backup", "upgrades", "packages", "auth", "mail", "api"];

impl Section {
    fn parse(text: &str) -> Option<Section> {
        if text == "*" {
            return Some(Section::All);
        }
        let known =
            SECTIONS.contains(&text) || text.strip_prefix("pkg.").is_some_and(|name| ferrobase_data::PackageName::parse(name).is_ok());
        known.then(|| Section::Named(text.to_string()))
    }

    fn name(&self) -> &str {
        match self {
            Section::All => "*",
            Section::Named(name) => name,
        }
    }
}

/// An operator group: the right to call the operator functions of one area.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OperatorGroup {
    /// `packages`: the package operations.
    Packages,
    /// `grants`: the grants of the packages.
    Grants,
    /// `backups`: the backups.
    Backups,
    /// `restore`: a restore from a backup.
    Restore,
    /// `settings:<section>`: the settings of a section that are not secrets.
    Settings(Section),
    /// `secrets:<section>`: the secrets of a section.
    Secrets(Section),
    /// `mfa`: the org setting `requireMfa`.
    Mfa,
}

impl OperatorGroup {
    /// The group of `text`, or `None` for a text that is not a group. A package name of a `pkg.<name>` section is
    /// checked for its form only, not against the installed packages, so a typo gives a group that holds nothing.
    #[must_use]
    pub fn parse(text: &str) -> Option<OperatorGroup> {
        match text {
            "packages" => Some(OperatorGroup::Packages),
            "grants" => Some(OperatorGroup::Grants),
            "backups" => Some(OperatorGroup::Backups),
            "restore" => Some(OperatorGroup::Restore),
            "mfa" => Some(OperatorGroup::Mfa),
            _ => {
                let (family, section) = text.split_once(':')?;
                let section = Section::parse(section)?;
                match family {
                    "settings" => Some(OperatorGroup::Settings(section)),
                    "secrets" => Some(OperatorGroup::Secrets(section)),
                    _ => None,
                }
            }
        }
    }

    /// The name of the group, as [`OperatorGroup::parse`] reads it.
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            OperatorGroup::Settings(section) => format!("settings:{}", section.name()),
            OperatorGroup::Secrets(section) => format!("secrets:{}", section.name()),
            other => other.family().to_string(),
        }
    }

    /// The family of the group: its name before the `:`. An event kind of an operator function has the family, not
    /// the section (`operator.settings.<fn>`).
    #[must_use]
    pub fn family(&self) -> &'static str {
        match self {
            OperatorGroup::Packages => "packages",
            OperatorGroup::Grants => "grants",
            OperatorGroup::Backups => "backups",
            OperatorGroup::Restore => "restore",
            OperatorGroup::Settings(_) => "settings",
            OperatorGroup::Secrets(_) => "secrets",
            OperatorGroup::Mfa => "mfa",
        }
    }
}

/// The groups that an actor holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupSet(BTreeSet<OperatorGroup>);

impl GroupSet {
    /// Each group: the groups of a superuser.
    #[must_use]
    pub fn all() -> GroupSet {
        GroupSet(BTreeSet::from([
            OperatorGroup::Packages,
            OperatorGroup::Grants,
            OperatorGroup::Backups,
            OperatorGroup::Restore,
            OperatorGroup::Settings(Section::All),
            OperatorGroup::Secrets(Section::All),
            OperatorGroup::Mfa,
        ]))
    }

    /// True when the set holds `group`: the set has it, or the group is of one section and the set has its family
    /// with `*`. No other group holds another, so `settings:*` is not held by `settings:backup`.
    #[must_use]
    pub fn holds(&self, group: &OperatorGroup) -> bool {
        if self.0.contains(group) {
            return true;
        }
        match group {
            OperatorGroup::Settings(Section::Named(_)) => self.0.contains(&OperatorGroup::Settings(Section::All)),
            OperatorGroup::Secrets(Section::Named(_)) => self.0.contains(&OperatorGroup::Secrets(Section::All)),
            _ => false,
        }
    }

    /// True when the set holds at least one group.
    #[must_use]
    pub fn holds_any(&self) -> bool {
        !self.0.is_empty()
    }

    /// True when the set holds a group of `family` (such as `settings`), of any section.
    #[must_use]
    pub fn holds_family(&self, family: &str) -> bool {
        self.0.iter().any(|group| group.family() == family)
    }

    /// The name of each group of the set.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.0.iter().map(OperatorGroup::name).collect()
    }

    /// The groups of the set for a read of the events of the groups: the names of the groups of one section (and of
    /// the groups with no section), and a prefix (`settings:`, `secrets:`) for each family with `*`.
    #[must_use]
    pub fn exact_and_prefixes(&self) -> (Vec<String>, Vec<String>) {
        let mut exact = Vec::new();
        let mut prefixes = Vec::new();
        for group in &self.0 {
            match group {
                OperatorGroup::Settings(Section::All) | OperatorGroup::Secrets(Section::All) => {
                    prefixes.push(format!("{}:", group.family()));
                }
                other => exact.push(other.name()),
            }
        }
        (exact, prefixes)
    }

    /// The groups of the set that `other` holds. A reader of the events keeps only the rights of the settings of the
    /// read.
    pub(crate) fn held_by(&self, other: &GroupSet) -> GroupSet {
        GroupSet(self.0.iter().filter(|group| other.holds(group)).cloned().collect())
    }

    pub(crate) fn insert(&mut self, group: OperatorGroup) -> bool {
        self.0.insert(group)
    }
}

/// The groups of each role (`operator.permissions`). It has no stored source: no screen can raise its own rights.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperatorPermissions(BTreeMap<String, GroupSet>);

impl OperatorPermissions {
    pub(crate) fn new(roles: BTreeMap<String, GroupSet>) -> OperatorPermissions {
        OperatorPermissions(roles)
    }

    /// The groups of `role`; none for a role that the key does not name.
    #[must_use]
    pub fn of_role(&self, role: &str) -> GroupSet {
        self.0.get(role).cloned().unwrap_or_default()
    }
}

/// `api.tokenStepUp`: if an API token needs a step-up grant to make an operator change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TokenStepUp {
    /// `required` (the default): a change with a token needs a grant.
    #[default]
    Required,
    /// `off`: an `admin` token whose user holds the group makes a change with no grant. A session still needs its
    /// step-up.
    Off,
}

impl TokenStepUp {
    /// The value of the text `required` or `off`.
    #[must_use]
    pub fn parse(text: &str) -> Option<TokenStepUp> {
        match text {
            "required" => Some(TokenStepUp::Required),
            "off" => Some(TokenStepUp::Off),
            _ => None,
        }
    }
}

impl Auth {
    /// The groups of `actor`: each group for a superuser, the groups of its role for another user, and none for each
    /// other actor. The caller reads the actor from the users row for each request, so a change of role applies at once.
    #[must_use]
    pub fn operator_groups(&self, actor: &Actor) -> GroupSet {
        groups_of(&self.settings.operator_permissions, actor)
    }
}

/// [`Auth::operator_groups`] for a write closure, which holds the settings and not the service.
pub(crate) fn groups_of(permissions: &OperatorPermissions, actor: &Actor) -> GroupSet {
    match actor {
        Actor::User { superuser: true, .. } => GroupSet::all(),
        Actor::User { role, .. } => permissions.of_role(role),
        Actor::Cli { .. } | Actor::System | Actor::Package { .. } => GroupSet::default(),
    }
}

/// The detail keys that the writer always puts in an operator event.
const BASE_KEYS: [&str; 3] = ["group", "fn", "outcome"];

/// Each operator event kind and the keys of its detail (plan G16 PR 2, rulings 11 and 13). The list is an allowlist.
/// The writer refuses a kind or a key that is not here. Thus a typo cannot put a secret into a row. A reader of the
/// events of a group shows only these keys.
pub const OPERATOR_EVENTS: &[(&str, &[&str])] = &[
    ("operator.grant.created", &["group", "fn", "outcome", "grantId", "singleUse", "expiresAt", "count"]),
    ("operator.grant.used", &["group", "fn", "outcome", "reason", "grantId", "count"]),
    ("operator.grant.revoked", &["group", "fn", "outcome", "grantId", "count"]),
    // The writes of stored settings and secrets, of `requireMfa`, and the automatic upgrades. No kind of a secret has a
    // key for a value.
    ("operator.settings.set", &["group", "fn", "outcome", "key", "value", "old", "changed", "truncated", "count"]),
    ("operator.settings.removed", &["group", "fn", "outcome", "key", "old", "changed", "truncated", "count"]),
    ("operator.settings.api_token_step_up", &["group", "fn", "outcome", "key", "old", "new", "changed", "truncated", "count"]),
    ("operator.secrets.set", &["group", "fn", "outcome", "key", "count"]),
    ("operator.secrets.removed", &["group", "fn", "outcome", "key", "count"]),
    ("operator.mfa.set", &["group", "fn", "outcome", "value", "count"]),
    ("operator.packages.auto_upgrade", &["group", "fn", "outcome", "runId", "reason", "count"]),
];

/// One operator event (plan G16 PR 2, ruling 11). It never holds a grant text, a secret value or a request body.
#[derive(Debug, Clone)]
pub struct OperatorEvent<'a> {
    /// The time, in milliseconds.
    pub at: i64,
    /// Who did it. For a user, the row names the user, and its session or its API token.
    pub actor: &'a Actor,
    /// The address and the user agent.
    pub source: &'a Source,
    /// The name of the group of the call, such as `settings:backup`. An empty text is a refusal before the group was
    /// read: the row has no group.
    pub group: &'a str,
    /// The function, when the call names one.
    pub function: Option<&'a str>,
    /// `ok`, `forbidden` or `reauth_required`.
    pub outcome: &'a str,
    /// The other keys of the detail: a JSON object (or `null`) whose keys are in [`OPERATOR_EVENTS`] for the kind.
    pub extra: Value,
}

/// The user of an operator event: the user of a user actor, else none.
fn event_user(actor: &Actor) -> Option<&str> {
    match actor {
        Actor::User { id, .. } => Some(id.as_str()),
        Actor::Cli { .. } | Actor::System | Actor::Package { .. } => None,
    }
}

/// The detail of `event` for `kind`, checked against [`OPERATOR_EVENTS`].
fn operator_detail(kind: &str, event: &OperatorEvent<'_>) -> Result<serde_json::Map<String, Value>, WriteError> {
    let Some((_, keys)) = OPERATOR_EVENTS.iter().find(|(name, _)| *name == kind) else {
        return Err(WriteError::Storage(format!("{kind:?} is not an operator event")));
    };
    // The readers of the events of a group match the group text of the row. A text that is not a group, such as
    // `settings:` with no section, must never reach a row. An empty text is no group: the row gets `null`, which no
    // group reader matches.
    if !event.group.is_empty() && OperatorGroup::parse(event.group).is_none() {
        return Err(WriteError::Storage(format!("the group of the operator event {kind} is not an operator group")));
    }
    let extra = match &event.extra {
        Value::Object(map) => map.clone(),
        Value::Null => serde_json::Map::new(),
        _ => return Err(WriteError::Storage("the extra detail of an operator event must be a JSON object".into())),
    };
    let mut detail = serde_json::Map::new();
    let group = if event.group.is_empty() { Value::Null } else { Value::from(event.group) };
    detail.insert("group".into(), group);
    detail.insert("fn".into(), event.function.map_or(Value::Null, Value::from));
    detail.insert("outcome".into(), Value::from(event.outcome));
    for (key, value) in extra {
        if BASE_KEYS.contains(&key.as_str()) || !keys.contains(&key.as_str()) {
            return Err(WriteError::Storage(format!("the key {key:?} is not a detail key of the event {kind}")));
        }
        detail.insert(key, value);
    }
    Ok(detail)
}

/// Writes the operator event `kind` in `tx` (plan G16 PR 2, ruling 11). The row's user is the user of the actor; its
/// session or its API token comes from the actor.
///
/// # Errors
///
/// `Storage`: a kind or a detail key that is not in [`OPERATOR_EVENTS`]. `Storage`: a group that
/// [`OperatorGroup::parse`] does not read. `Storage`: a database error.
pub fn record_operator_in(tx: &Transaction<'_>, kind: &str, event: OperatorEvent<'_>) -> Result<(), WriteError> {
    let detail = operator_detail(kind, &event)?;
    let (session, api_token) = match event.actor {
        Actor::User { session, api_token: false, .. } => (Some(session.as_str()), None),
        Actor::User { session, api_token: true, .. } => (None, Some(session.as_str())),
        Actor::Cli { .. } | Actor::System | Actor::Package { .. } => (None, None),
    };
    let fields = EventFields {
        at: event.at,
        user: event_user(event.actor),
        actor: Some(event.actor),
        session,
        api_token,
        source: event.source,
        detail: Value::Object(detail),
    };
    record_in(tx, kind, fields)
}

/// [`record_operator_in`] for a refused attempt (plan G16 PR 2, ruling 12). The bound is the bound of failed sign-ins.
/// A user has at most `bound.limit` such rows in `bound.window_ms`. The count includes all operator kinds together and
/// each outcome other than `ok`. Past the bound, the newest such row of the window adds one to `detail.count`. Thus a
/// script that loops cannot fill the log. So `count` is the number of more refused operator attempts of the user in the
/// window. They can be of another kind and group than the row. A row for each kind and group would not be bounded,
/// because the names of the package sections are not limited.
///
/// # Errors
///
/// The errors of [`record_operator_in`].
pub(crate) fn record_operator_refusal_in(
    tx: &Transaction<'_>,
    kind: &str,
    mut event: OperatorEvent<'_>,
    bound: FailureBound,
) -> Result<(), WriteError> {
    let Some(user) = event_user(event.actor) else { return record_operator_in(tx, kind, event) };
    // Check the kind and the keys before the count, so a wrong event is an error also past the bound.
    operator_detail(kind, &event)?;
    let since = event.at.saturating_sub(bound.window_ms);
    let recent: i64 = tx.query_row(
        "SELECT count(*) FROM _auth_events WHERE user = ?1 AND event LIKE 'operator.%' AND at > ?2 \
         AND coalesce(detail ->> '$.outcome', '') <> 'ok'",
        params![user, since],
        |row| row.get(0),
    )?;
    if recent >= bound.limit {
        let newest: Option<i64> = tx
            .query_row(
                "SELECT id FROM _auth_events WHERE user = ?1 AND event LIKE 'operator.%' AND at > ?2 \
                 AND coalesce(detail ->> '$.outcome', '') <> 'ok' ORDER BY id DESC LIMIT 1",
                params![user, since],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = newest {
            tx.execute(
                "UPDATE _auth_events SET detail = json_set(detail, '$.count', coalesce(detail ->> '$.count', 0) + 1) WHERE id = ?1",
                [id],
            )?;
            return Ok(());
        }
        // A bound of 0 has no row to count on: the first row starts the count.
        if let Value::Object(map) = &mut event.extra {
            map.insert("count".into(), Value::from(1));
        } else {
            event.extra = serde_json::json!({"count": 1});
        }
    }
    record_operator_in(tx, kind, event)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{OperatorEvent, record_operator_refusal_in};
    use crate::{events::Source, service::Actor, sessions::FailureBound};

    /// The refusal writer refuses a group that is not a group (`settings:` with no section) before its first SQL
    /// statement. So the refusal holds below the bound and past it (a bound of 0). The database has no table. Thus a
    /// valid group reaches the count and fails there: that is the twin.
    #[test]
    fn the_refusal_writer_refuses_a_group_with_no_section() {
        let actor = Actor::User {
            id: ferrobase_data::UserId::from("someone".to_string()),
            session: "a-session".to_string(),
            superuser: false,
            role: "member".to_string(),
            api_token: false,
        };
        let source = Source::default();
        let write = |group: &str, limit: i64| {
            let mut conn = ferrobase_data::connection::open_in_memory().map_err(|error| error.to_string())?;
            let tx = conn.transaction().map_err(|error| error.to_string())?;
            let event = OperatorEvent {
                at: 1_000,
                actor: &actor,
                source: &source,
                group,
                function: None,
                outcome: "forbidden",
                extra: Value::Null,
            };
            record_operator_refusal_in(&tx, "operator.grant.created", event, FailureBound { limit, window_ms: 60_000 })
                .map_err(|error| error.to_string())
        };
        for limit in [5, 0] {
            for group in ["settings:", "secrets:", "settings", "nope"] {
                let error = write(group, limit).expect_err(group);
                assert!(error.contains("is not an operator group"), "{group} (bound {limit}): {error}");
            }
            let error = write("settings:mail", limit).expect_err("no table");
            assert!(!error.contains("is not an operator group"), "the twin passes the check (bound {limit}): {error}");
            assert!(error.contains("_auth_events"), "the twin reaches the count (bound {limit}): {error}");
        }
    }
}
