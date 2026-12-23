//! `status` (spec 2b): the context, the server, the user, the scopes and the end date of the credential, from R55.
//! With no connection, or with a server that does not describe the credential (404, or `not_allowed` for a session
//! token from the environment), `user`, `scopes` and `expiresAt` are null and a note on stderr says why: the client
//! never guesses them. A credential that the server refuses (401) is an error (exit 4).

use serde_json::{Map, Value, json};

use super::{Done, Form, Run, signed_in, source_name, token_current, user_value};
use crate::{error::RemoteError, http::Origin};

/// Runs `status`.
///
/// # Errors
///
/// The errors of the choice of the context; `not_signed_in`, `invalid_token` or `token_expired` (exit 4) for a
/// credential that is not valid; each other error of R55 but the ones above.
pub async fn status(run: &mut Run<'_>) -> Result<Done, RemoteError> {
    let resolved = signed_in(run).await?;
    let origin = Origin::parse(&resolved.origin)?;
    let mut doc = Map::new();
    doc.insert("context".to_owned(), json!(resolved.name));
    doc.insert("url".to_owned(), origin.as_str().into());
    let client = run.client(origin, Some(resolved.credential))?;
    let (user, scopes, expires_at) = match token_current(&client).await {
        Ok(current) => (user_value(&current), json!(current.token.scopes), json!(current.token.expires_at)),
        Err(error) if unknown_here(&error) => {
            run.note(&format!(
                "note: the server does not describe this credential ({}): user, scopes and expiresAt are not known",
                error.message
            ));
            (Value::Null, Value::Null, Value::Null)
        }
        Err(error) => return Err(error),
    };
    doc.insert("user".to_owned(), user);
    doc.insert("scopes".to_owned(), scopes);
    doc.insert("expiresAt".to_owned(), expires_at);
    doc.insert("source".to_owned(), source_name(resolved.source).into());
    Ok((doc, Form::Lines))
}

/// `true` for the errors after which `status` gives nulls: no connection, a server with no R55 (404), and a credential
/// that R55 does not describe (`not_allowed`: a session token).
fn unknown_here(error: &RemoteError) -> bool {
    error.code == "network" || error.status == Some(404) || (error.status == Some(403) && error.code == "not_allowed")
}
