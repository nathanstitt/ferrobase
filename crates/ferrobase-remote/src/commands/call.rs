//! `call <package>.<name> [--data …]` (plan remote-cli-1, Task 15): `POST call/{name}` of the v1 data API. The body is
//! the arguments as JSON; the document is `{value, seq}`. A call is never sent again: a cut after the send is
//! `unknown_outcome` (exit 9), because the function can have written.

use reqwest::{Method, header::HeaderMap};
use serde_json::{Map, Value};

use super::{
    Done, Form, Run,
    record::{data_text, escape, signed_in_client},
};
use crate::{
    error::RemoteError,
    http::RequestKind,
    wire::{self, CallAnswer, V1},
};

/// Runs `call`: the arguments of `--data` (JSON text, `@file` or `@-`; `null` with no `--data`) go to the function
/// `name`.
///
/// # Errors
///
/// `usage` for a name that is not `<package>.<name>` and for `--data` that is not JSON; the errors of the choice of
/// the context and of the request (`insufficient_scope`, exit 5; `unknown_function`, exit 6).
pub async fn call(run: &mut Run<'_>, name: &str, data: Option<&str>) -> Result<Done, RemoteError> {
    let path = call_path(name)?;
    let args = match data {
        Some(data) => {
            let text = data_text(run, data).await?;
            Some(ferrobase_json::from_str::<Value>(&text).map_err(|_| RemoteError::usage("--data is not JSON text"))?)
        }
        None => None,
    };
    let client = signed_in_client(run).await?;
    let answer = client.json(Method::POST, &path, args, RequestKind::Once, HeaderMap::new()).await?;
    let answer: CallAnswer = wire::parse(answer.body, "POST call")?;
    let mut doc = Map::new();
    doc.insert("value".to_owned(), answer.value);
    doc.insert("seq".to_owned(), answer.seq.map_or(Value::Null, Value::from));
    Ok((doc, Form::Json))
}

/// The path of `POST call/<name>`.
///
/// # Errors
///
/// `usage` for a name that is not `<package>.<name>` (two parts that are not empty, joined by the first `.`).
pub fn call_path(name: &str) -> Result<String, RemoteError> {
    match name.split_once('.') {
        Some((package, function)) if !package.is_empty() && !function.is_empty() && !package.contains('/') => {
            Ok(format!("{V1}/call/{}", escape(name)))
        }
        _ => Err(RemoteError::usage("a function is <package>.<name>, such as notes.add")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name is `<package>.<name>`; each other byte of it is escaped, so it stays one segment of the path.
    #[test]
    fn the_path_of_a_call() {
        assert_eq!(call_path("rmt.echo").map_err(|error| error.code), Ok("/api/ferrobase/v1/call/rmt.echo".to_owned()));
        assert_eq!(call_path("rmt.a/b").map_err(|error| error.code), Ok("/api/ferrobase/v1/call/rmt.a%2Fb".to_owned()));
        for name in ["rmt", ".echo", "rmt.", "", "a/b.c"] {
            assert_eq!(call_path(name).map_err(|error| error.code), Err("usage".to_owned()), "{name}");
        }
    }
}
