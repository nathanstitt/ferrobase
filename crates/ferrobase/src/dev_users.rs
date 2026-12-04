//! The users that `--dev-user <id>[:<role>]` adds at start, for development with unverified user ids.
//!
//! `alice:admin` creates `alice` with the role `admin`, or sets the role of an existing `alice`.
//! `alice` creates `alice` with the default role (`member`, the default of `users.role`) and never
//! changes the role of an existing `alice`.
use ferrobase_data::UserId;

/// The longest role, in characters.
pub const ROLE_LIMIT: usize = 32;

/// The rule of a role, as the argument errors state it.
const ROLE_RULE: &str = "a role matches [a-z][a-z0-9_]* and has at most 32 characters";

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevUser {
    /// The user id. It is not empty and has no `:`.
    pub id: UserId,
    /// The role to create the user with or to set; `None` creates the user with the default role and
    /// leaves the role of an existing user.
    pub role: Option<String>,
}

impl DevUser {
    /// Parses `<id>` or `<id>:<role>`. The id is the text before the first `:`, so it cannot hold a
    /// `:`; the text after it must be a valid role ([`is_valid_role`]).
    ///
    /// # Errors
    ///
    /// An empty id, an id with a `:` (the text after the first `:` has another `:`), or a role that is
    /// not valid. The message names the rule; clap adds the flag and the argument.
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

/// Adds the users that `users` lacks and sets the given roles, in one transaction, with bound values.
/// It runs before any client connects, with change capture off, so no commit goes out.
pub(crate) fn apply(conn: &mut rusqlite::Connection, users: &[DevUser]) -> rusqlite::Result<Applied> {
    let tx = conn.transaction()?;
    let mut applied = Applied::default();
    for user in users {
        let id = user.id.as_str();
        match &user.role {
            None => applied.added += tx.execute("INSERT INTO users (id) VALUES (?1) ON CONFLICT (id) DO NOTHING", [id])?,
            Some(role) => {
                let role = role.as_str();
                let inserted = tx.execute("INSERT INTO users (id, role) VALUES (?1, ?2) ON CONFLICT (id) DO NOTHING", [id, role])?;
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
    fn two_different_roles_for_one_id_conflict_and_a_bare_id_does_not() {
        let (alice, bob) = (test_id("alice"), test_id("bob"));
        let users = |args: &[String]| args.iter().map(|arg| DevUser::parse(arg).unwrap()).collect::<Vec<_>>();
        let same = [format!("{alice}:admin"), bob.clone(), format!("{alice}:admin"), alice.clone()];
        assert_eq!(conflicting_roles(&users(&same)), None);
        let message = conflicting_roles(&users(&[format!("{alice}:admin"), format!("{bob}:x"), format!("{alice}:member")])).unwrap();
        assert!(message.contains(&format!("{alice:?}")) && message.contains("two roles"), "{message}");
    }
}
