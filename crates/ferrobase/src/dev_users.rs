//! The users that `--dev-user <id>[:<role>]` adds at start, for development with unverified user ids.
//!
//! The id is a ULID, as every row id. `<id>:admin` creates the user with the role `admin`, or sets the
//! role of an existing user. `<id>` creates the user with the default role (`member`, the default of
//! `users.role`) and never changes the role of an existing user.
use ferrobase_data::{UserId, is_ulid};

/// The longest role, in characters.
pub const ROLE_LIMIT: usize = 32;

/// The rule of a role, as the argument errors state it.
const ROLE_RULE: &str = "a role matches [a-z][a-z0-9_]* and has at most 32 characters";

/// The rule of a user id, as the argument error states it. It does not hold the value.
const ULID_RULE: &str =
    "a user id must be a ULID: 26 characters of upper-case Crockford base 32 (0-9 and A-Z without I, L, O, U), the first one 0 to 7";

/// True for a role: text of `[a-z][a-z0-9_]*`, at most [`ROLE_LIMIT`] characters. A role is not an
/// enum of the schema: each app names its own roles.
#[must_use]
pub fn is_valid_role(text: &str) -> bool {
    let mut bytes = text.bytes();
    text.len() <= ROLE_LIMIT
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// One `--dev-user` argument: a user id, and the role to give the user, if any.
///
/// [`DevUser::parse`] is the only way to make one, so its id is always a ULID and its role is valid:
///
/// ```compile_fail,E0451
/// use ferrobase::dev_users::DevUser;
/// let user = DevUser { id: "alice".into(), role: None };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevUser {
    id: UserId,
    role: Option<String>,
}

impl DevUser {
    /// The user id, a ULID.
    #[must_use]
    pub fn id(&self) -> &UserId {
        &self.id
    }

    /// The role to create the user with or to set; `None` creates the user with the default role and
    /// leaves the role of an existing user.
    #[must_use]
    pub fn role(&self) -> Option<&str> {
        self.role.as_deref()
    }

    /// Parses `<id>` or `<id>:<role>`. The id is the text before the first `:`, so it cannot hold a
    /// `:`; the text after it must be a valid role ([`is_valid_role`]).
    ///
    /// # Errors
    ///
    /// An empty id, an id with a `:` (the text after the first `:` has another `:`), a role that is
    /// not valid, or an id that is no ULID. The message names the rule; clap adds the flag and the argument.
    pub fn parse(text: &str) -> Result<DevUser, String> {
        let (id, role) = match text.split_once(':') {
            Some((id, role)) => (id, Some(role)),
            None => (text, None),
        };
        if id.is_empty() {
            return Err("a user id cannot be empty".into());
        }
        match role {
            Some(role) if role.contains(':') => {
                Err("a user id given to --dev-user cannot contain ':'; the text after the first ':' is the role".into())
            }
            Some(role) if !is_valid_role(role) => Err(format!("the role {role:?} is not valid: {ROLE_RULE}")),
            _ if !is_ulid(id) => Err(ULID_RULE.into()),
            _ => Ok(DevUser { id: UserId::from(id), role: role.map(str::to_string) }),
        }
    }
}

/// The message of an argument error when one id has two different roles in `users`; `None` when none
/// has. An id given once with a role and once without is no conflict: the bare id changes no role.
#[must_use]
pub fn conflicting_roles(users: &[DevUser]) -> Option<String> {
    users.iter().enumerate().find_map(|(index, user)| {
        let role = user.role.as_ref()?;
        users[index + 1..].iter().find_map(|later| match &later.role {
            Some(other) if later.id == user.id && other != role => {
                Some(format!("--dev-user gives the user {:?} two roles, {role:?} and {other:?}; give each user one role", user.id.as_str()))
            }
            _ => None,
        })
    })
}

/// How many users [`apply`] added, and how many it gave a new role.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Applied {
    /// The users that `users` did not have.
    pub(crate) added: usize,
    /// The existing users whose role changed. The change raises the row's `_version`.
    pub(crate) changed: usize,
}

/// Inserts the user `?1` with the role `?2`. Its `_version` is 1 above the version that a tombstone of the id
/// keeps, else 1, as an insert of the write path (spec 2b, section 11.4): the version of an id never goes down
/// while the server remembers the id.
const INSERT_WITH_ROLE: &str = "INSERT INTO users (id, role, _version)
     VALUES (?1, ?2, COALESCE((SELECT version FROM _tombstones WHERE collection = 'users' AND id = ?1), 0) + 1)
     ON CONFLICT (id) DO NOTHING";

/// Inserts the user `?1` with the default role, and the `_version` of `INSERT_WITH_ROLE`.
const INSERT: &str = "INSERT INTO users (id, _version)
     VALUES (?1, COALESCE((SELECT version FROM _tombstones WHERE collection = 'users' AND id = ?1), 0) + 1)
     ON CONFLICT (id) DO NOTHING";

/// Adds the users that `users` lacks and sets the given roles, in one transaction, with bound values.
/// It runs before any client connects, with change capture off, so no commit goes out. These writes do not go
/// through the write path, so they apply its version rule themselves (`INSERT`, `INSERT_WITH_ROLE`).
pub(crate) fn apply(conn: &mut rusqlite::Connection, users: &[DevUser]) -> rusqlite::Result<Applied> {
    let tx = conn.transaction()?;
    let mut applied = Applied::default();
    for user in users {
        let id = user.id.as_str();
        match &user.role {
            None => applied.added += tx.execute(INSERT, [id])?,
            Some(role) => {
                let role = role.as_str();
                let inserted = tx.execute(INSERT_WITH_ROLE, [id, role])?;
                applied.added += inserted;
                if inserted == 0 {
                    applied.changed +=
                        tx.execute("UPDATE users SET role = ?2, _version = _version + 1 WHERE id = ?1 AND role <> ?2", [id, role])?;
                }
            }
        }
    }
    tx.commit()?;
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use ferrobase_data::test_id;

    use super::*;

    #[test]
    fn a_role_is_a_lower_case_letter_then_letters_digits_and_underscores_up_to_32() {
        for role in ["admin", "a", "team_lead2", &"a".repeat(32)] {
            assert!(is_valid_role(role), "{role}");
        }
        for role in ["", "Admin", "1st", "_x", "a-b", "a b", "é", &"a".repeat(33)] {
            assert!(!is_valid_role(role), "{role}");
        }
    }

    #[test]
    fn parse_splits_at_the_first_colon() {
        let alice = test_id("alice");
        assert_eq!(DevUser::parse(&alice), Ok(DevUser { id: alice.clone().into(), role: None }));
        assert_eq!(DevUser::parse(&format!("{alice}:admin")), Ok(DevUser { id: alice.clone().into(), role: Some("admin".into()) }));
        assert!(DevUser::parse("").unwrap_err().contains("cannot be empty"));
        assert!(DevUser::parse(":admin").unwrap_err().contains("cannot be empty"));
        assert!(DevUser::parse(&format!("team:{alice}:admin")).unwrap_err().contains("cannot contain ':'"));
        assert!(DevUser::parse(&format!("{alice}:")).unwrap_err().contains("[a-z][a-z0-9_]*"));
    }

    #[test]
    fn an_id_that_is_no_ulid_is_refused_with_the_rule() {
        let lower = test_id("alice").to_lowercase();
        let refused = [
            "alice",
            lower.as_str(),
            "01ARYZ6S41TSV4RRFFQ69G5FA",
            "01ARYZ6S41TSV4RRFFQ69G5FAVX",
            "01ARYZ6S41TSV4RRFFQ69G5FAI",
            "01ARYZ6S41TSV4RRFFQ69G5FAL",
            "01ARYZ6S41TSV4RRFFQ69G5FAO",
            "01ARYZ6S41TSV4RRFFQ69G5FAU",
            "8ZZZZZZZZZZZZZZZZZZZZZZZZZ",
        ];
        for id in refused {
            for text in [id.to_string(), format!("{id}:admin")] {
                let message = DevUser::parse(&text).unwrap_err();
                assert!(message.contains("ULID") && message.contains("26 characters"), "{message}");
                assert!(!message.contains(id), "the message holds the value: {message}");
            }
        }
    }

    #[test]
    fn two_different_roles_for_one_id_conflict_and_a_bare_id_does_not() {
        let (alice, bob) = (test_id("alice"), test_id("bob"));
        let users = |args: &[String]| args.iter().map(|arg| DevUser::parse(arg).unwrap()).collect::<Vec<_>>();
        let same = [format!("{alice}:admin"), bob.clone(), format!("{alice}:admin"), alice.clone()];
        assert_eq!(conflicting_roles(&users(&same)), None);
        let message = conflicting_roles(&users(&[format!("{alice}:admin"), format!("{bob}:x"), format!("{alice}:member")])).unwrap();
        assert!(message.contains(&format!("{alice:?}")) && message.contains("two roles"), "{message}");
    }

    /// The version of each user row, by id.
    fn versions(conn: &rusqlite::Connection) -> Vec<(String, i64)> {
        let mut statement = conn.prepare("SELECT id, _version FROM users ORDER BY id").unwrap();
        statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
    }

    /// A dev user whose id has a tombstone starts above the tombstone's version, as an insert of the write
    /// path does (spec 2b, section 11.4); a new id starts at 1.
    #[test]
    fn a_dev_user_whose_id_has_a_tombstone_starts_above_its_version() {
        let mut conn = ferrobase_data::connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id TEXT PRIMARY KEY, role TEXT NOT NULL DEFAULT 'member', _version INTEGER NOT NULL DEFAULT 1);
             CREATE TABLE _tombstones (collection TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL,
                 version INTEGER NOT NULL, PRIMARY KEY (collection, id));",
        )
        .unwrap();
        let (alice, bob, carol) = (test_id("alice"), test_id("bob"), test_id("carol"));
        for (id, version) in [(&alice, 4), (&carol, 7)] {
            conn.execute("INSERT INTO _tombstones VALUES ('users', ?1, 1, 0, ?2)", rusqlite::params![id, version]).unwrap();
        }
        // A tombstone of the same id in another collection does not count.
        conn.execute("INSERT INTO _tombstones VALUES ('app/users', ?1, 1, 0, 9)", [&bob]).unwrap();
        let users = [DevUser::parse(&alice).unwrap(), DevUser::parse(&bob).unwrap(), DevUser::parse(&format!("{carol}:admin")).unwrap()];
        let applied = apply(&mut conn, &users).unwrap();
        assert_eq!((applied.added, applied.changed), (3, 0));
        let mut expected = vec![(alice, 5), (bob, 1), (carol, 8)];
        expected.sort();
        assert_eq!(versions(&conn), expected);
    }
}
