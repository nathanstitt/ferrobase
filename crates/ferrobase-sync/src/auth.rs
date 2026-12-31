//! What the sync server knows of auth (part 1c, spec 9): an identity for a token ([`Authenticator`]), and the way a
//! revoke reaches the sockets ([`Sockets`]). The sync crate has no dependency on the auth tables; the auth crate
//! implements [`Authenticator`], and the hub implements [`Sockets`] (part 1c, Task 15). [`NoSockets`] stands in where
//! no hub runs (the CLI with no server).
use ferrobase_data::{CommitMark, SessionKindValue, SessionValues, User, UserId};

/// The kind of a session (spec 22a, `session.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionKind {
    /// A person signed in.
    User,
    /// A script with an API token.
    ApiToken,
    /// A superuser who acts as another user.
    Impersonation,
    /// A session that a package started for one of its users.
    Package,
}

impl SessionKind {
    /// The text of the kind: `user`, `api_token`, `impersonation` or `package` (the `kind` column of `_sessions`, the
    /// `knd` claim of an access token and the rule value).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            SessionKind::User => "user",
            SessionKind::ApiToken => "api_token",
            SessionKind::Impersonation => "impersonation",
            SessionKind::Package => "package",
        }
    }

    /// The kind of the text `text`, the exact text of [`SessionKind::as_str`]; `None` for any other text. A caller
    /// refuses a session whose kind text gives `None` (fail closed): an unknown kind is never a session of kind `user`.
    #[must_use]
    pub fn parse(text: &str) -> Option<SessionKind> {
        match text {
            "user" => Some(SessionKind::User),
            "api_token" => Some(SessionKind::ApiToken),
            "impersonation" => Some(SessionKind::Impersonation),
            "package" => Some(SessionKind::Package),
            _ => None,
        }
    }

    /// The value of `session.kind` in a rule. A session is never of the kind `server` (spec 22a).
    #[must_use]
    pub fn rule_value(self) -> SessionKindValue {
        match self {
            SessionKind::User => SessionKindValue::User,
            SessionKind::ApiToken => SessionKindValue::ApiToken,
            SessionKind::Impersonation => SessionKindValue::Impersonation,
            SessionKind::Package => SessionKindValue::Package,
        }
    }
}

/// The user of a token as the rules see it: the id, the role, and the session values of `kind` and `mfa` (spec 22a).
/// `session.mfa` is true only for a session of kind `user` that proved a second factor: false for an API token, for
/// impersonation and for a package session. `package` and `reason` are kept only for a session of kind `package`:
/// for another kind they are `None`.
#[must_use]
pub fn session_user(id: UserId, role: String, kind: SessionKind, mfa: bool, package: Option<String>, reason: Option<String>) -> User {
    let (package, reason) = if kind == SessionKind::Package { (package, reason) } else { (None, None) };
    User { id, role, session: SessionValues { kind: kind.rule_value(), mfa: mfa && kind == SessionKind::User, package, reason } }
}

/// The scopes of an API token (spec 22).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Scopes {
    /// Subscribe and query.
    pub read: bool,
    /// Write.
    pub write: bool,
    /// The admin routes.
    pub admin: bool,
}

impl Scopes {
    /// The names of the scopes that are on, in the order `read`, `write`, `admin` (the `scopes` of `ready.auth`).
    #[must_use]
    pub fn names(self) -> Vec<&'static str> {
        [(self.read, "read"), (self.write, "write"), (self.admin, "admin")]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect()
    }

    /// The first scope of the need that is off, `read` before `write`: `None` when the token has each scope that the
    /// need names. The need is `read` when `read` is true, and `write` when `write` is true.
    #[must_use]
    pub fn lacks(self, read: bool, write: bool) -> Option<&'static str> {
        if read && !self.read {
            Some("read")
        } else if write && !self.write {
            Some("write")
        } else {
            None
        }
    }
}

/// What a connection is bound to: the end of it closes the connection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Binding {
    /// A session id, and the generation of the token that bound the connection (G114).
    Session {
        /// The session id.
        id: String,
        /// The `gen` of the access token.
        generation: i64,
    },
    /// An API token id.
    ApiToken(String),
}

/// The tag of a user: a random text, made with the user row and gone with the account. A client keys its kept writes by
/// it (G147). It identifies the account, so only the user's own session answers and `ready` carry it, and no log does.
#[derive(Clone, PartialEq, Eq, serde::Serialize)]
pub struct UserTag(String);

impl UserTag {
    /// The tag with the stored text `text`.
    #[must_use]
    pub fn new(text: String) -> UserTag {
        UserTag(text)
    }
}

impl std::fmt::Debug for UserTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UserTag(..)")
    }
}

/// Who a token is.
#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    /// The user and the role. Its session values are those of `kind` and `mfa`: the hub sets them from these two
    /// fields (spec 22a).
    pub user: User,
    /// The kind of the session.
    pub kind: SessionKind,
    /// True when the session used a second factor.
    pub mfa: bool,
    /// The scopes of an API token; `None` for a session.
    pub scopes: Option<Scopes>,
    /// What the connection is bound to.
    pub binding: Binding,
    /// When the token stops working, in milliseconds; `None` for no end.
    pub expires_at: Option<i64>,
    /// The mark of each write of the connection: `Some` for an impersonation session (spec 21), whose commits each
    /// write a row of `_impersonation_commits`; `None` else.
    pub mark: Option<CommitMark>,
    /// The tag of `user` for `ready`; `None` for an impersonation session, whose holder is not the user.
    pub user_tag: Option<UserTag>,
}

/// Why a token is refused. Each maps to a code of spec 11.3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthRefusal {
    /// The token does not verify (`invalid_token`).
    InvalidToken,
    /// The access token is past `exp` (`token_expired`).
    TokenExpired,
    /// The session ended (`session_ended`).
    SessionEnded,
    /// The user is disabled (`user_disabled`).
    UserDisabled,
    /// A database error (`storage`). The text is for the log only; the client gets a fixed message.
    Storage(String),
    /// A read that a stop round of the WAL ceiling stopped (`server_busy`, spec 8.10 of 3a): the client connects again.
    Busy,
}

impl AuthRefusal {
    /// The code of spec 11.3.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            AuthRefusal::InvalidToken => "invalid_token",
            AuthRefusal::TokenExpired => "token_expired",
            AuthRefusal::SessionEnded => "session_ended",
            AuthRefusal::UserDisabled => "user_disabled",
            AuthRefusal::Storage(_) => "storage",
            AuthRefusal::Busy => "server_busy",
        }
    }

    /// The refusal of a read of the database for a token that failed with `error`: [`AuthRefusal::Busy`] for a read that
    /// a stop round stopped, else [`AuthRefusal::Storage`] with `what` and the error.
    #[must_use]
    pub fn of_read(what: &str, error: &ferrobase_data::QueryError) -> AuthRefusal {
        match error {
            ferrobase_data::QueryError::Stopped => AuthRefusal::Busy,
            other => AuthRefusal::Storage(format!("{what}: {other}")),
        }
    }
}

/// A token in, an identity out (spec 9). The hub calls it at `hello` and for the `token` frame (from Task 13).
pub trait Authenticator: Send + Sync {
    /// The identity of `token`.
    ///
    /// # Errors
    ///
    /// The refusal of the token.
    fn authenticate(&self, token: &str) -> Result<Identity, AuthRefusal>;

    /// The identity of a connection that is bound to `binding`, read again from the row of the binding (the session row
    /// or the API token row), as [`Authenticator::authenticate`] reads it after the check of the token. The `hello` token
    /// is not checked again: the socket lives for its row, not for the token (spec 2d 8.2 step 6, the recheck of a caller
    /// before each write of a call).
    ///
    /// # Errors
    ///
    /// The refusal: the session or the API token ended, the user is disabled or gone, or the row cannot be read.
    fn recheck(&self, binding: &Binding) -> Result<Identity, AuthRefusal>;

    /// A new access token for the connection of `binding`, and its expiry in milliseconds (for the `token` frame).
    ///
    /// # Errors
    ///
    /// The refusal: the session or the token ended.
    fn access_token(&self, binding: &Binding) -> Result<(String, i64), AuthRefusal>;

    /// The check of an impersonation connection (1c spec section 21) before each of its frames that reads or writes:
    /// `mark` is the mark of its identity. The default allows each frame.
    ///
    /// # Errors
    ///
    /// The refusal: the session ended, or its actor may no longer act (`session_ended`).
    fn check_actor(&self, _mark: &CommitMark) -> Result<(), AuthRefusal> {
        Ok(())
    }
}

/// How a revoke reaches the sockets (spec 9.4; decision P2).
pub trait Sockets: Send + Sync {
    /// Closes the connections of these sessions with 4003.
    fn end_sessions(&self, sessions: &[String]);
    /// Closes each connection of the user with 4003, API tokens included.
    fn end_user(&self, user: &UserId);
    /// Closes the connections of the API token with 4003.
    fn end_api_token(&self, id: &str);
    /// Closes each connection of the user that an API token opened, with 4003; the connections of sessions stay
    /// (review 29: the stale path of a disable).
    fn end_user_api_tokens(&self, user: &UserId);
    /// Closes each connection of the user with 4004: the client connects again with a current token.
    fn refresh_user(&self, user: &UserId);
    /// Closes the connections of these sessions with 4004.
    fn refresh_sessions(&self, sessions: &[String]);
    /// Closes with 4002 each connection of a session whose binding generation is in `low..=high` (G114, R2): the client
    /// gets a new token by its refresh.
    fn refuse_generations(&self, dead: &[(String, i64, i64)]);
}

/// [`Sockets`] that does nothing: the CLI with no server, where no socket is open.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSockets;

impl Sockets for NoSockets {
    fn end_sessions(&self, _sessions: &[String]) {}
    fn end_user(&self, _user: &UserId) {}
    fn end_api_token(&self, _id: &str) {}
    fn end_user_api_tokens(&self, _user: &UserId) {}
    fn refresh_user(&self, _user: &UserId) {}
    fn refresh_sessions(&self, _sessions: &[String]) {}
    fn refuse_generations(&self, _dead: &[(String, i64, i64)]) {}
}

/// The close code of a refused `hello` token (1c spec section 9.3).
pub const CLOSE_AUTH: u16 = 4002;
/// The close code of an ended session, a disabled or a deleted user.
pub const CLOSE_SESSION_ENDED: u16 = 4003;
/// The close code of a changed role or MFA state: the client connects again at once.
pub const CLOSE_SESSION_CHANGED: u16 = 4004;

#[cfg(test)]
mod tests {
    use super::Scopes;

    /// `lacks` names the first scope of the need that is off, `read` before `write`; `admin` never counts.
    #[test]
    fn lacks_names_the_first_missing_scope() {
        let none = Scopes::default();
        let read = Scopes { read: true, ..none };
        let write = Scopes { write: true, ..none };
        let both = Scopes { read: true, write: true, ..none };
        let admin = Scopes { admin: true, ..none };
        assert_eq!(none.lacks(false, false), None, "no need");
        assert_eq!(none.lacks(true, true), Some("read"), "read first");
        assert_eq!(write.lacks(true, true), Some("read"));
        assert_eq!(read.lacks(true, true), Some("write"));
        assert_eq!(read.lacks(true, false), None);
        assert_eq!(write.lacks(false, true), None);
        assert_eq!(both.lacks(true, true), None);
        assert_eq!(admin.lacks(true, false), Some("read"), "admin is not read");
        assert_eq!(admin.lacks(false, true), Some("write"), "admin is not write");
    }
}
