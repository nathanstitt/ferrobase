//! `login` (spec 2b, "Sign-in, step 1"; decision 7). The secret comes from stdin only: a token with `--token-stdin`, or
//! a password (and the code of the second factor on the next line with `--mfa-code-stdin`). The client asks no
//! question.
//!
//! - With a password: R2 (sign-in), R24 with the code when the user has TOTP, R30 (a new API token named
//!   `ferrobase remote <context>`, scopes `read` and `write` by default, 90 days), then R4 ends the session, also when
//!   R30 failed. The context records `made_by_login = true`.
//! - With a token: R55 checks it. The context records `made_by_login = false`.
//! - The new credential is stored first. Then an older credential of the context that `login` made is revoked (R56),
//!   so repeated sign-ins do not fill the limit of live tokens; a failure of that revoke is a warning.
//! - A login that stops after the new token was made leaves no token of `login` valid with no local copy: it revokes
//!   the new token, and the old token that `login` made when its copy can be gone ([`old_copy_lost`]). When the
//!   contexts file cannot be saved, the new copy is deleted too.
//! - The password, the code and the refresh token go to the server in bodies that are erased on drop
//!   ([`RequestBody::Secret`]). The copy that `reqwest` sends and the JSON answers are not erased.

use reqwest::{Method, header::HeaderMap};
use serde::Serialize;
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use super::{
    Done, Form, Run, blocking, is_ended_credential, load_contexts, revoke_current, save_contexts, store_choice, store_of, token_current,
    user_value,
};
use crate::{
    cli::LoginArgs,
    contexts::{ContextEntry, check_name},
    error::RemoteError,
    exit::Exit,
    http::{Client, Origin, RequestBody, RequestKind},
    store::{Credential, CredentialStore, StoreKind, open_store, outcome_unknown},
    wire::TokenCurrent,
};

/// The context of `login` with no `--context`.
pub const DEFAULT_CONTEXT: &str = "default";

/// The `source` of the `login` document with no `--context`: the context is [`DEFAULT_CONTEXT`]. With `--context` the
/// source is `flag`, as in `status`.
pub const DEFAULT_SOURCE: &str = "default";

/// The life of a token that `login` makes, in days (decision 7).
pub const TOKEN_DAYS: u32 = 90;

/// How `login` gets its credential.
enum Way {
    /// A pasted API token.
    Token,
    /// A password (and a code) of `email`.
    Password { email: String, mfa: bool },
}

/// Runs `login`.
///
/// # Errors
///
/// `usage` for bad arguments or stdin; `mfa_required` (exit 4) for a TOTP user with no code; the errors of the server
/// and of the store.
pub async fn login(run: &mut Run<'_>, args: LoginArgs) -> Result<Done, RemoteError> {
    let name = run.global.context.clone().unwrap_or_else(|| DEFAULT_CONTEXT.to_owned());
    check_name(&name)?;
    let method = match (args.token_stdin, args.email) {
        (true, _) => Way::Token,
        (false, Some(email)) => Way::Password { email, mfa: args.mfa_code_stdin },
        (false, None) => {
            return Err(RemoteError::usage("login needs --token-stdin, or --email with --password-stdin"));
        }
    };
    let (config, mut file) = load_contexts(run.env).await?;
    let old = file.contexts.get(&name).cloned();
    let url = match (&args.url, &old) {
        (Some(url), _) => url.clone(),
        (None, Some(entry)) => entry.url.clone(),
        (None, None) => return Err(RemoteError::usage(format!("the context {name} is new: give --url"))),
    };
    let origin = Origin::parse(&url)?;
    let secrets = match &method {
        Way::Token => run.stdin_lines(1, "the API token").await?,
        Way::Password { mfa: true, .. } => run.stdin_lines(2, "the password and the code").await?,
        Way::Password { mfa: false, .. } => run.stdin_lines(1, "the password").await?,
    };

    // The new store, and the old credential (for its revoke), before any request: a store that fails stops the login
    // before a token is made.
    let choice = store_choice(run.global);
    let dir = config.clone();
    let opened = blocking(move || open_store(choice, &dir)).await?;
    if let Some(warning) = &opened.warning {
        run.note(warning);
    }
    let (store, kind): (std::sync::Arc<dyn CredentialStore>, StoreKind) = (std::sync::Arc::from(opened.store), opened.kind);
    let old_copy = match &old {
        Some(entry) => old_credential(run, &name, entry, config.clone()).await,
        None => None,
    };

    let (credential, made_by_login) = match method {
        Way::Token => (Credential::new(secrets[0].trim()), false),
        Way::Password { email, .. } => {
            let scopes = scopes_of(args.read_only, args.admin);
            let code = secrets.get(1).map(|code| Zeroizing::new(code.trim().to_owned()));
            (new_token(run, &origin, &email, &secrets[0], code, &scopes, &name).await?, true)
        }
    };
    let client = run.client(origin.clone(), Some(credential.clone()))?;
    let current = match token_current(&client).await {
        Ok(current) => current,
        Err(error) => {
            if made_by_login {
                forget_new(run, &client).await;
            }
            return Err(error);
        }
    };

    // The old copy goes first when it is in another store or under another origin: a keychain put of a new origin
    // leaves the entry of the old one.
    let origin_text = origin.as_str().to_owned();
    let mut old_deleted = false;
    if let (Some(entry), Some(_)) = (&old, &old_copy)
        && (entry.token_store != kind || entry.url != origin_text)
    {
        old_deleted = delete_old(run, &name, entry, config.clone()).await;
    }
    let put = {
        let (store, name, origin_text, credential) = (store.clone(), name.clone(), origin_text.clone(), credential.clone());
        blocking(move || store.put(&name, &origin_text, &credential)).await
    };
    let same_key = old.as_ref().is_some_and(|entry| entry.token_store == kind && entry.url == origin_text);
    if let Err(error) = put {
        let end = if outcome_unknown(&error) {
            run.note("warning: the keychain did not answer in time: it is not known if it stored the credential");
            PutEnd::Unknown
        } else {
            PutEnd::Refused
        };
        if made_by_login {
            forget_new(run, &client).await;
        }
        if old_copy_lost(same_key, old_deleted, end) {
            forget_old(run, old.as_ref(), old_copy, &credential).await;
        }
        return Err(error);
    }
    let email = current.user.email.clone();
    file.contexts.insert(name.clone(), ContextEntry { url: origin_text.clone(), user: email, made_by_login, token_store: kind });
    file.current = Some(name.clone());
    if let Err(error) = save_contexts(config, file).await {
        if made_by_login {
            forget_new(run, &client).await;
        }
        if old_copy_lost(same_key, old_deleted, PutEnd::Stored) {
            forget_old(run, old.as_ref(), old_copy, &credential).await;
        }
        // The contexts file does not name the new copy, so it goes too.
        let (name, origin_text) = (name.clone(), origin_text.clone());
        if let Err(deleted) = blocking(move || store.delete(&name, &origin_text)).await {
            run.note(&format!("warning: the new copy of the credential cannot be deleted: {}", deleted.message));
        }
        return Err(error);
    }
    // The new credential is stored: now the old one goes, when `login` made it (a pasted token can be in use by another
    // program). The same token pasted again is the new credential, so it stays.
    if let (Some(entry), Some(copy)) = (&old, old_copy)
        && entry.made_by_login
        && copy != credential
    {
        revoke_old(run, entry, copy).await;
    }

    let source = if run.global.context.is_some() { "flag" } else { DEFAULT_SOURCE };
    Ok((document(&name, &origin_text, &current, source, kind, made_by_login), Form::Lines))
}

/// The end of the put of the new copy of the credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutEnd {
    /// The store holds the new copy.
    Stored,
    /// The store refused the put and kept what it had.
    Refused,
    /// The put has no known end: the keychain did not answer in time and can still change the entry.
    Unknown,
}

/// Whether the old copy of the context can be gone after a login that stops with an error. `same_key` is true when the
/// new copy goes to the store and the origin of the old one, `old_deleted` when the login deleted the old copy, and
/// `put` is the end of the put of the new copy. A put of the same key replaces the old copy when it stores, and can
/// replace it when its end is not known; a refused put keeps it (the file store writes through a rename).
#[must_use]
pub fn old_copy_lost(same_key: bool, old_deleted: bool, put: PutEnd) -> bool {
    old_deleted || (same_key && put != PutEnd::Refused)
}

/// Revokes `copy`, the old credential of the context `entry`, when `login` made it and it is not `credential`: its local
/// copy can be gone, so no later `logout` can revoke it.
async fn forget_old(run: &Run<'_>, entry: Option<&ContextEntry>, copy: Option<Credential>, credential: &Credential) {
    if let (Some(entry), Some(copy)) = (entry, copy)
        && entry.made_by_login
        && copy != *credential
    {
        run.note("warning: the local copy of the old token can be gone, so the old token is revoked too: sign in again");
        revoke_old(run, entry, copy).await;
    }
}

/// The scopes of a token that `login` makes: `read` and `write`, or `read` only; `admin` with `--admin`.
fn scopes_of(read_only: bool, admin: bool) -> Vec<&'static str> {
    let mut scopes = if read_only { vec!["read"] } else { vec!["read", "write"] };
    if admin {
        scopes.push("admin");
    }
    scopes
}

/// The stored credential of the old context `entry`; `None` (with a note) when its store cannot be read.
async fn old_credential(run: &Run<'_>, name: &str, entry: &ContextEntry, config: std::path::PathBuf) -> Option<Credential> {
    let read = async {
        let store = store_of(entry.token_store, config).await?;
        let (name, url) = (name.to_owned(), entry.url.clone());
        blocking(move || store.get(&name, &url)).await
    };
    match read.await {
        Ok(copy) => copy,
        Err(error) => {
            run.note(&format!("warning: the old credential of the context cannot be read ({}); it is not revoked", error.message));
            None
        }
    }
}

/// Deletes the old copy of the context `entry` from its store, with its origin; `true` when it is deleted. A failure is
/// a warning.
async fn delete_old(run: &Run<'_>, name: &str, entry: &ContextEntry, config: std::path::PathBuf) -> bool {
    let delete = async {
        let store = store_of(entry.token_store, config).await?;
        let (name, url) = (name.to_owned(), entry.url.clone());
        blocking(move || store.delete(&name, &url)).await
    };
    match delete.await {
        Ok(deleted) => deleted,
        Err(error) => {
            run.note(&format!("warning: the old copy of the credential cannot be deleted: {}", error.message));
            false
        }
    }
}

/// Revokes `copy`, the old credential of the context `entry` that `login` made, at its own origin (R56). A token that
/// the server does not accept any more needs no revoke; another failure is a warning.
async fn revoke_old(run: &Run<'_>, entry: &ContextEntry, copy: Credential) {
    let revoke = async {
        let client = run.client(Origin::parse(&entry.url)?, Some(copy))?;
        revoke_current(&client).await
    };
    if let Err(error) = revoke.await
        && !is_ended_credential(&error)
    {
        run.note(&format!("warning: the old token of the context was not revoked ({}); it stays valid until its end date", error.message));
    }
}

/// Revokes the token of `client` that this login made and cannot keep; a failure is a warning, because the token then
/// stays valid until its end date.
async fn forget_new(run: &Run<'_>, client: &Client) {
    if let Err(error) = revoke_current(client).await
        && !is_ended_credential(&error)
    {
        run.note(&format!("warning: the new token cannot be revoked ({}); it stays valid for {TOKEN_DAYS} days", error.message));
    }
}

/// Signs in with the password (and the code), makes an API token with R30, and ends the session with R4.
async fn new_token(
    run: &Run<'_>,
    origin: &Origin,
    email: &str,
    password: &str,
    code: Option<Zeroizing<String>>,
    scopes: &[&str],
    context: &str,
) -> Result<Credential, RemoteError> {
    let client = run.client(origin.clone(), None)?;
    let body = secret_body(&SignInBody { name: email, password }, email.len() + password.len())?;
    let signed = client.stream_body(Method::POST, "/api/auth/sign-in", &body, RequestKind::Once, HeaderMap::new()).await?.body;
    drop(body);
    let (access, refresh) = match signed.get("pending") {
        Some(pending) => session_of(second_factor(&client, pending, code).await?)?,
        None => session_of(signed)?,
    };
    let session_client = run.client(origin.clone(), Some(Credential::new(access.as_str())))?;
    let body = json!({"name": format!("ferrobase remote {context}"), "scopes": scopes, "expiresInDays": TOKEN_DAYS});
    let made = session_client.json(Method::POST, "/api/auth/tokens", Some(body), RequestKind::Once, HeaderMap::new()).await;
    // The session ends also when R30 failed: it was made for this login only.
    let ended = async {
        let body = secret_body(&SignOutBody { refresh_token: refresh.as_str() }, refresh.len())?;
        session_client.stream_body(Method::POST, "/api/auth/sign-out", &body, RequestKind::Once, HeaderMap::new()).await
    };
    if let Err(error) = ended.await {
        run.note(&format!("warning: the sign-in session did not end ({}); it ends by itself", error.message));
    }
    let made = made?.body;
    made.get("token")
        .and_then(Value::as_str)
        .map(Credential::new)
        .ok_or_else(|| RemoteError::new("invalid_answer", "the answer of POST /api/auth/tokens has no token", Exit::Failure))
}

/// The body of R2. `Debug` is not derived: it holds the password.
#[derive(Serialize)]
struct SignInBody<'a> {
    name: &'a str,
    password: &'a str,
}

/// The body of R24. `Debug` is not derived: it holds the code and the pending token.
#[derive(Serialize)]
struct VerifyBody<'a> {
    pending: &'a str,
    code: &'a str,
}

/// The body of R4. `Debug` is not derived: it holds the refresh token.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SignOutBody<'a> {
    refresh_token: &'a str,
}

/// The JSON of `value` in bytes that are erased on drop. `secret_len` is the length of the secret text in it: the
/// buffer has room for each byte of it as a JSON escape, so that it does not grow and leave a copy that is not erased.
fn secret_body(value: &impl Serialize, secret_len: usize) -> Result<RequestBody, RemoteError> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(secret_len.saturating_mul(6).saturating_add(256)));
    serde_json::to_writer(&mut *bytes, value).map_err(|_| RemoteError::usage("the request body is not JSON"))?;
    Ok(RequestBody::Secret(bytes, "application/json"))
}

/// The access token and the refresh token of the session answer `answer`, which is dropped here.
fn session_of(answer: Value) -> Result<(Zeroizing<String>, Zeroizing<String>), RemoteError> {
    let text = |key: &str| answer.get(key).and_then(Value::as_str).map(|text| Zeroizing::new(text.to_owned()));
    match (text("accessToken"), text("refreshToken")) {
        (Some(access), Some(refresh)) => Ok((access, refresh)),
        _ => Err(RemoteError::new("invalid_answer", "the sign-in answer has no session", Exit::Failure)),
    }
}

/// The session of a pending step: R24 with `code` for `mfa_verify`. With no code, or for an enrolment step, the error
/// `mfa_required` (exit 4): no session and no token is made.
async fn second_factor(client: &Client, pending: &Value, code: Option<Zeroizing<String>>) -> Result<Value, RemoteError> {
    let purpose = pending.get("purpose").and_then(Value::as_str);
    let token = pending.get("token").and_then(Value::as_str);
    match (purpose, token, code) {
        (Some("mfa_verify"), Some(token), Some(code)) => {
            let body = secret_body(&VerifyBody { pending: token, code: code.as_str() }, token.len() + code.len())?;
            Ok(client.stream_body(Method::POST, "/api/auth/mfa/verify", &body, RequestKind::Once, HeaderMap::new()).await?.body)
        }
        (Some("mfa_verify"), _, None) => Err(RemoteError::new("mfa_required", "the user has a second factor: give its code", Exit::SignIn)
            .with_hint("give --mfa-code-stdin and the code on the second line of stdin")),
        (Some("mfa_enrol"), ..) => {
            Err(RemoteError::new("mfa_required", "the server requires a second factor that the user has not set up", Exit::SignIn)
                .with_hint("set up the second factor in the app, then sign in again"))
        }
        _ => Err(RemoteError::new("invalid_answer", "the sign-in answer has a pending step that the client does not know", Exit::Failure)),
    }
}

/// The document of `login`: the keys of `status` (spec 2c), then `tokenStore` and `madeByLogin`.
fn document(name: &str, origin: &str, current: &TokenCurrent, source: &str, kind: StoreKind, made_by_login: bool) -> Map<String, Value> {
    let mut doc = Map::new();
    doc.insert("context".to_owned(), name.into());
    doc.insert("url".to_owned(), origin.into());
    doc.insert("user".to_owned(), user_value(current));
    doc.insert("scopes".to_owned(), json!(current.token.scopes));
    doc.insert("expiresAt".to_owned(), json!(current.token.expires_at));
    doc.insert("source".to_owned(), source.into());
    doc.insert("tokenStore".to_owned(), json!(kind));
    doc.insert("madeByLogin".to_owned(), made_by_login.into());
    doc
}
