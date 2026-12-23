//! `logout` (spec 2b, "Sign-out" and its table):
//!
//! | Credential | `logout` |
//! |---|---|
//! | Made by `login` | Revokes it on the server (R56), then deletes the local copy |
//! | Pasted with `--token-stdin` | Deletes the local copy only, and says so with its end date; `--revoke` revokes it also |
//! | From the environment | Changes nothing, and says so |
//!
//! When the revoke cannot reach the server, the local copy stays and the exit code is 8; `--local-only` deletes it with
//! no revoke, and warns that the token stays valid. `context remove` runs the same sign-out first.

use std::path::PathBuf;

use serde_json::{Map, Value};

use super::{Done, Form, Run, blocking, end_text, entry_of, is_ended_credential, revoke_current, store_of, token_current};
use crate::{
    cli::LogoutArgs,
    contexts::{Choice, ContextsFile, choose},
    env::{ENV_TOKEN, ENV_URL},
    error::RemoteError,
    http::Origin,
};

/// What a sign-out does with the credential of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The table: revoke a credential that `login` made, keep a pasted one valid.
    Table,
    /// `--revoke`: revoke also a pasted credential.
    Revoke,
    /// `--local-only`: no revoke.
    LocalOnly,
}

/// Runs `logout`.
///
/// # Errors
///
/// The errors of the choice of the context and of the store; the error of the revoke (the local copy then stays).
pub async fn logout(run: &mut Run<'_>, args: LogoutArgs) -> Result<Done, RemoteError> {
    let (config, file) = match run.env.config_dir() {
        Ok(_) => {
            let (config, file) = super::load_contexts(run.env).await?;
            (Some(config), file)
        }
        // The pair of the environment needs no configuration directory.
        Err(_) => (None, ContextsFile::default()),
    };
    let mode = match (args.revoke, args.local_only) {
        (true, _) => Mode::Revoke,
        (false, true) => Mode::LocalOnly,
        (false, false) => Mode::Table,
    };
    match (choose(&file, run.env, run.global.context.as_deref())?, config) {
        (Choice::Stored { name, .. }, Some(config)) => Ok((sign_out(run, config, &file, &name, mode).await?, Form::Lines)),
        (Choice::Stored { name, .. }, None) => Err(RemoteError::not_signed_in(format!("there is no context named {name}"))),
        (Choice::Env, _) => {
            run.note(&format!(
                "note: the credential comes from {ENV_URL} and {ENV_TOKEN}: logout changes nothing; unset them to stop using it"
            ));
            let mut doc = Map::new();
            doc.insert("context".to_owned(), Value::Null);
            doc.insert("revoked".to_owned(), false.into());
            doc.insert("deleted".to_owned(), false.into());
            Ok((doc, Form::Lines))
        }
    }
}

/// Signs out of the stored context `name` of `file` by `mode`, and gives the document `{context, url, revoked,
/// deleted}`. The local copy is deleted only after the revoke that `mode` asks for.
///
/// # Errors
///
/// `not_signed_in` for a context that does not exist; the errors of the store; the error of the revoke, with the local
/// copy kept (exit 8 when the server cannot be reached).
pub async fn sign_out(
    run: &Run<'_>,
    config: PathBuf,
    file: &ContextsFile,
    name: &str,
    mode: Mode,
) -> Result<Map<String, Value>, RemoteError> {
    let entry = entry_of(file, name)?.clone();
    let store = store_of(entry.token_store, config).await?;
    let mut doc = Map::new();
    doc.insert("context".to_owned(), name.into());
    doc.insert("url".to_owned(), entry.url.clone().into());
    let copy = {
        let (store, name, url) = (store.clone(), name.to_owned(), entry.url.clone());
        blocking(move || store.get(&name, &url)).await?
    };
    let Some(credential) = copy else {
        run.note(&format!("note: the context {name} has no stored credential"));
        doc.insert("revoked".to_owned(), false.into());
        doc.insert("deleted".to_owned(), false.into());
        return Ok(doc);
    };
    let revoke = match mode {
        Mode::Table => entry.made_by_login,
        Mode::Revoke => true,
        Mode::LocalOnly => false,
    };
    let mut revoked = false;
    if revoke {
        let client = run.client(Origin::parse(&entry.url)?, Some(credential))?;
        match revoke_current(&client).await {
            Ok(()) => revoked = true,
            Err(error) if is_ended_credential(&error) => {
                run.note("note: the server did not accept the token any more (revoked or past its end date)");
            }
            // The copy stays: the token can still be valid, and a later logout revokes it.
            Err(error) => return Err(error.with_hint("the local copy is kept; to delete it with no revoke, give --local-only")),
        }
    } else if mode == Mode::LocalOnly {
        run.note("warning: the token is not revoked: it stays valid until its end date");
    } else {
        let client = run.client(Origin::parse(&entry.url)?, Some(credential))?;
        let end = match token_current(&client).await {
            Ok(current) => end_text(current.token.expires_at),
            Err(_) => "its end date (the server did not give it now)".to_owned(),
        };
        run.note(&format!(
            "note: the token is not revoked, because another program can use the same token: it stays valid until {end}; give \
             --revoke to revoke it"
        ));
    }
    let deleted = {
        let (name, url) = (name.to_owned(), entry.url.clone());
        blocking(move || store.delete(&name, &url)).await?
    };
    doc.insert("revoked".to_owned(), revoked.into());
    doc.insert("deleted".to_owned(), deleted.into());
    Ok(doc)
}
