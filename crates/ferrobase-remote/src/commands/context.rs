//! `context list | use <name> | remove <name>` (spec 2a, 2b).

use serde_json::{Map, Value, json};

use super::{
    Done, Form, Run, entry_of, load_contexts,
    logout::{Mode, sign_out},
    save_contexts,
};
use crate::{cli::ContextCommand, contexts::check_name, error::RemoteError};

/// Runs a context command.
///
/// # Errors
///
/// `usage` for a name that is not valid; `not_signed_in` for a context that does not exist; the errors of the store.
pub async fn context(run: &mut Run<'_>, command: ContextCommand) -> Result<Done, RemoteError> {
    match command {
        ContextCommand::List => list(run).await,
        ContextCommand::Use { name } => use_context(run, &name).await,
        ContextCommand::Remove { name } => remove(run, &name).await,
    }
}

/// `context remove <name>`: the sign-out of `logout` (the table of spec 2b), then the context leaves the file. When the
/// sign-out fails (for example with no server), the context and its copy stay.
async fn remove(run: &Run<'_>, name: &str) -> Result<Done, RemoteError> {
    check_name(name)?;
    let (config, mut file) = load_contexts(run.env).await?;
    let mut doc = sign_out(run, config.clone(), &file, name, Mode::Table).await?;
    file.contexts.remove(name);
    if file.current.as_deref() == Some(name) {
        file.current = None;
    }
    save_contexts(config, file).await?;
    doc.insert("removed".to_owned(), true.into());
    Ok((doc, Form::Lines))
}

/// `context list`: the current context and each context, with no credential.
async fn list(run: &Run<'_>) -> Result<Done, RemoteError> {
    let (_, file) = load_contexts(run.env).await?;
    let contexts: Vec<Value> = file
        .contexts
        .iter()
        .map(|(name, entry)| {
            json!({
                "name": name,
                "url": entry.url,
                "user": entry.user,
                "tokenStore": entry.token_store,
                "madeByLogin": entry.made_by_login,
                "current": file.current.as_deref() == Some(name.as_str()),
            })
        })
        .collect();
    let mut doc = Map::new();
    doc.insert("current".to_owned(), json!(file.current));
    doc.insert("contexts".to_owned(), Value::Array(contexts));
    Ok((doc, Form::Json))
}

/// `context use <name>`: the context becomes the current context.
async fn use_context(run: &Run<'_>, name: &str) -> Result<Done, RemoteError> {
    check_name(name)?;
    let (config, mut file) = load_contexts(run.env).await?;
    entry_of(&file, name)?;
    file.current = Some(name.to_owned());
    save_contexts(config, file).await?;
    let mut doc = Map::new();
    doc.insert("current".to_owned(), name.into());
    Ok((doc, Form::Lines))
}
