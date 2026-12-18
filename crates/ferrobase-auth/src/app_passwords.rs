//! App passwords (plan dav-1a; spec of the DAV package, section 8.1): a password of a user for one device, which a
//! client of a protocol (`dav`, `mail`) sends with HTTP Basic. The text is 20 characters of [`ALPHABET`] in 5 groups of
//! 4, joined by `-`, and is shown one time, in the answer of R54. The metadata (`user`, `name`, `scopes`, `created`,
//! `last_used`) is a row of the core collection `app_passwords`, which syncs to the owner's clients. The secret is a row
//! of `_api_tokens` with `kind = 'app_password'` and the same id, which holds only the keyed hash of the normal form of
//! the text (the sub-key `ferrobase/1/mac/app-password`). It never syncs.
use ferrobase_data::{CollectionName, Op, Row, Value as DataValue, WriteError};
use ferrobase_sync::auth::SessionKind;
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    api_tokens::NAME_CHARS,
    events::{EventFields, Source, record_in},
    manage::Refusal,
    random,
    secrets::MacLabel,
    service::{Actor, Auth, Caller},
    sessions::storage,
};

/// The characters of an app password: the lower-case ASCII letters and the digits, with no `i`, `l`, `o`, `0` and `1`
/// (plan dav-1a, ruling 8).
pub const ALPHABET: &[u8; 31] = b"abcdefghjkmnpqrstuvwxyz23456789";

/// The count of characters of an app password, with no `-`.
pub const TEXT_CHARS: usize = 20;

/// The most app passwords of one user (a 51st create is `app_password_limit`).
pub const MAX_LIVE: i64 = 50;

/// The characters of one group of the shown text.
const GROUP_CHARS: usize = 4;

/// A random byte at or above this value is drawn again, so that each character of [`ALPHABET`] has the same chance
/// (248 = 8 × 31).
const REJECT_FROM: u8 = 248;

/// A protocol that an app password is good for (plan dav-1a, ruling 21). The stored text is its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BasicProtocol {
    /// CalDAV and CardDAV.
    Dav,
    /// IMAP and SMTP.
    Mail,
}

impl BasicProtocol {
    /// Each protocol, in the order of the stored text.
    const ALL: [BasicProtocol; 2] = [BasicProtocol::Dav, BasicProtocol::Mail];

    /// The name: `dav` or `mail`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            BasicProtocol::Dav => "dav",
            BasicProtocol::Mail => "mail",
        }
    }

    /// The protocol of the name `text`; `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<BasicProtocol> {
        BasicProtocol::ALL.into_iter().find(|protocol| protocol.as_str() == text)
    }
}

/// The normal form of an app password text (plan dav-1a, ruling 8): each ASCII letter in lower case, each `-` and each
/// space removed. `None` when the result is not 20 characters of [`ALPHABET`]: then the text is not an app password.
#[must_use]
pub fn normal_text(text: &str) -> Option<Zeroizing<String>> {
    let mut normal = Zeroizing::new(String::with_capacity(TEXT_CHARS));
    for character in text.chars().filter(|character| *character != '-' && *character != ' ') {
        let byte = u8::try_from(character.to_ascii_lowercase()).ok()?;
        if normal.len() == TEXT_CHARS || !ALPHABET.contains(&byte) {
            return None;
        }
        normal.push(char::from(byte));
    }
    (normal.len() == TEXT_CHARS).then_some(normal)
}

/// The body of R54. With no `scopes`, the app password is good for each protocol.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAppPassword {
    /// The name of the device, 1 to 100 characters after a trim, with no control character.
    pub name: String,
    /// The protocols: one or more of `dav`, `mail`, each one time.
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
}

/// The answer of R54. `password` is shown this one time; `Debug` leaves it out.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedAppPassword {
    /// The text, in 5 groups of 4 characters joined by `-`.
    pub password: String,
    /// The id of the collection row (and of the secret row).
    pub id: String,
    /// The name.
    pub name: String,
    /// The protocols, in the order `dav`, `mail`.
    pub scopes: Vec<&'static str>,
    /// When it was made, in milliseconds.
    pub created: i64,
}

impl std::fmt::Debug for CreatedAppPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedAppPassword")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("scopes", &self.scopes)
            .field("created", &self.created)
            .finish_non_exhaustive()
    }
}

/// The name of the core collection `app_passwords`.
///
/// # Errors
///
/// `storage` (the name is fixed and valid).
pub(crate) fn app_passwords() -> AuthResult<CollectionName> {
    CollectionName::parse("app_passwords").map_err(|error| AuthError::storage(error.to_string()))
}

fn invalid_scope(message: &str) -> AuthError {
    AuthError::new("invalid_scope", 422, message.to_string())
}

/// The protocols of R54, checked: one or more known names, each one time; each protocol when `names` is `None`.
fn checked_scopes(names: Option<&[String]>) -> AuthResult<Vec<BasicProtocol>> {
    let Some(names) = names else { return Ok(BasicProtocol::ALL.to_vec()) };
    if names.is_empty() {
        return Err(invalid_scope("an app password needs one or more scopes: dav, mail"));
    }
    let mut found = Vec::with_capacity(names.len());
    for name in names {
        let Some(protocol) = BasicProtocol::parse(name) else { return Err(invalid_scope("a scope is dav or mail")) };
        if found.contains(&protocol) {
            return Err(invalid_scope("each scope is given one time"));
        }
        found.push(protocol);
    }
    found.sort_unstable();
    Ok(found)
}

/// A new text in its normal form: 20 characters of [`ALPHABET`], each from a random byte by rejection.
fn new_normal_text() -> AuthResult<Zeroizing<String>> {
    let mut normal = Zeroizing::new(String::with_capacity(TEXT_CHARS));
    while normal.len() < TEXT_CHARS {
        let bytes = Zeroizing::new(random::bytes::<32>()?);
        for byte in bytes.iter().filter(|byte| **byte < REJECT_FROM) {
            if normal.len() < TEXT_CHARS {
                normal.push(char::from(ALPHABET[usize::from(byte % 31)]));
            }
        }
    }
    Ok(normal)
}

/// The shown text of `normal`: groups of 4 characters joined by `-`.
fn grouped(normal: &str) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::with_capacity(TEXT_CHARS + TEXT_CHARS / GROUP_CHARS));
    for (index, character) in normal.chars().enumerate() {
        if index > 0 && index % GROUP_CHARS == 0 {
            text.push('-');
        }
        text.push(character);
    }
    text
}

impl Auth {
    /// R54 (plan dav-1a, ruling 12): a new app password of the caller's user, with the event `app_password.created`.
    /// The route checks step-up. One transaction counts the user's rows of `app_passwords` (before the insert: a user
    /// has at most [`MAX_LIVE`]), inserts the collection row with full authority (so it syncs to the user's clients),
    /// the secret row and the event. The text is in the answer only.
    ///
    /// # Errors
    ///
    /// `not_allowed` (not a session of a user), `invalid_request` (the name), `invalid_scope`, `app_password_limit`
    /// (409), `storage`.
    pub fn app_password_create(&self, caller: &Caller, args: NewAppPassword) -> AuthResult<CreatedAppPassword> {
        if caller.kind != SessionKind::User {
            return Err(AuthError::new("not_allowed", 403, "only a signed-in session makes an app password"));
        }
        let name = args.name.trim().to_string();
        if name.is_empty() || name.chars().count() > NAME_CHARS || name.chars().any(char::is_control) {
            return Err(AuthError::new(
                "invalid_request",
                400,
                format!("the name has 1 to {NAME_CHARS} characters and no control characters"),
            ));
        }
        let protocols = checked_scopes(args.scopes.as_deref())?;
        let scopes: Vec<&'static str> = protocols.iter().map(|protocol| protocol.as_str()).collect();
        let stored = scopes.join(" ");
        let now = self.timer.now_ms();
        let id = random::ulid(now)?;
        let normal = new_normal_text()?;
        let password = grouped(&normal);
        let service = self.arc()?;
        let user = caller.user.to_string();
        let row: Row = [
            ("id".to_string(), DataValue::Text(id.clone())),
            ("user".to_string(), DataValue::Text(user.clone())),
            ("name".to_string(), DataValue::Text(name.clone())),
            ("scopes".to_string(), DataValue::Text(stored.clone())),
            ("created".to_string(), DataValue::Int(now)),
        ]
        .into_iter()
        .collect();
        let refusal = Refusal::default();
        // The count runs before the op, so it does not see the new row.
        let first = {
            let (user, kept) = (user.clone(), refusal.clone());
            move |tx: &Transaction<'_>| -> Result<(), WriteError> {
                let live: i64 = tx.query_row("SELECT count(*) FROM app_passwords WHERE user = ?1", [&user], |row| row.get(0))?;
                if live >= MAX_LIVE {
                    return Err(kept.refuse(AuthError::new(
                        "app_password_limit",
                        409,
                        format!("a user has at most {MAX_LIVE} app passwords"),
                    )));
                }
                Ok(())
            }
        };
        let session = caller.session.clone();
        // The event names the caller as the actor; only its id is written.
        let actor =
            Actor::User { id: caller.user.clone(), session: session.clone(), superuser: false, role: String::new(), api_token: false };
        let (row_id, row_name, row_scopes) = (id.clone(), name.clone(), stored);
        self.db
            .system_write_checked(first, vec![Op::Insert { collection: app_passwords()?, row }], move |tx| {
                // The keyed hash is made in the write, so a master key rotation between the check and the write
                // cannot leave a hash of the old key: a rotation takes the same writer.
                let hash = service.master().mac_key(MacLabel::AppPassword).mac(&[normal.as_bytes()]);
                tx.execute(
                    "INSERT INTO _api_tokens (id, user, kind, name, hash, scopes, created_at, expires_at) \
                     VALUES (?1, ?2, 'app_password', ?3, ?4, ?5, ?6, NULL)",
                    params![row_id, user, row_name, hash.as_slice(), row_scopes, now],
                )?;
                let source = Source::default();
                let fields = EventFields {
                    at: now,
                    user: Some(&user),
                    actor: Some(&actor),
                    session: Some(&session),
                    api_token: None,
                    source: &source,
                    detail: json!({"appPasswordId": row_id, "name": row_name, "scopes": row_scopes}),
                };
                record_in(tx, "app_password.created", fields)?;
                Ok(())
            })
            .map_err(|error| refusal.or(error, storage))?;
        Ok(CreatedAppPassword { password: password.to_string(), id, name, scopes, created: now })
    }
}
