//! `route <METHOD> <path> [--body …] [--content-type T] [--output P|-]` (plan remote-cli-1, Task 15): a request to a
//! route of a package below `/api/<package>/`. The server keeps the scope rule of package routes (item H of the fix
//! lane): this command adds no rule of its own.
//!
//! `GET` and `HEAD` are reads, sent again after a cut, a 429 or a 503; each other method is never sent again (a cut is
//! `unknown_outcome`, exit 9). A body of a file (`@<path>`) streams. The document is `{status, contentType, body}`:
//! `body` is the JSON of a JSON answer, else the text, else `bodyBase64` for bytes that are not UTF-8. With `--output P`
//! the body goes to the file `P` in place of `body` (`path`); with `--output -` it goes to stdout, with no document.

use std::{io::Write, path::PathBuf};

use reqwest::{
    Method,
    header::{self, HeaderMap, HeaderValue},
};
use serde_json::{Map, Value};

use super::{
    Done, Form, Run, blocking,
    record::signed_in_client,
    target::{PartFile, StdoutSink, check_free},
};
use crate::{
    body::BodySource,
    cli::RouteArgs,
    error::RemoteError,
    http::{BodySink, Client, RawAnswer, RequestKind},
};

/// The type of a body when `--content-type` is not given.
const DEFAULT_TYPE: &str = "application/octet-stream";

/// Runs `route`.
///
/// # Errors
///
/// `usage` for a method that is not a token, a path that is not below `/api/<package>/` or is below `/api/ferrobase/`,
/// and a body that cannot be read; `file_exists` for an `--output` file that exists, with no `--force`; the errors of
/// the choice of the context and of the request (the status of an error answer sets the exit code).
pub async fn route(run: &mut Run<'_>, args: RouteArgs, stdout: &mut (dyn Write + Send)) -> Result<Done, RemoteError> {
    let method = Method::from_bytes(args.method.to_ascii_uppercase().as_bytes())
        .map_err(|_| RemoteError::usage("the method is not an HTTP method, such as GET or POST"))?;
    let kind = if method == Method::GET || method == Method::HEAD { RequestKind::Read } else { RequestKind::Once };
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    if let Some(content_type) = &args.content_type {
        let value = HeaderValue::from_str(content_type).map_err(|_| RemoteError::usage("--content-type is not a valid header value"))?;
        headers.insert(header::CONTENT_TYPE, value);
    }
    let client = signed_in_client(run).await?;
    package_path(&client, &args.path)?;
    let body = match &args.body {
        Some(body) => {
            let source = BodySource::parse(body)?;
            let stdin = run.stdin.take();
            Some(
                blocking(move || match stdin {
                    Some(mut stdin) => source.into_body(DEFAULT_TYPE, &mut stdin),
                    None => Err(RemoteError::usage("stdin is read one time only")),
                })
                .await?,
            )
        }
        None => None,
    };
    let request = (kind, headers);
    match args.output.as_deref() {
        None => {
            let answer = client.raw(method, &args.path, body.as_ref(), request, None).await?;
            Ok((document(&answer, None), Form::Json))
        }
        Some("-") => {
            let mut sink = StdoutSink::new(stdout);
            client.raw(method, &args.path, body.as_ref(), request, Some(&mut sink as &mut dyn BodySink)).await?;
            Ok((Map::new(), Form::Quiet))
        }
        Some(output) => {
            let target = PathBuf::from(output);
            check_free(&target, args.force)?;
            let dir = match target.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                _ => PathBuf::from("."),
            };
            let hint = target.file_name().map_or_else(|| "route".to_owned(), |name| name.to_string_lossy().into_owned());
            let mut part = blocking(move || PartFile::new_in(&dir, &hint)).await?;
            let answer = client.raw(method, &args.path, body.as_ref(), request, Some(&mut part as &mut dyn BodySink)).await?;
            let shown = target.display().to_string();
            let force = args.force;
            blocking(move || part.finish(&target, force)).await?;
            Ok((document(&answer, Some(shown)), Form::Json))
        }
    }
}

/// Refuses a path that is not below `/api/<package>/`, or that is below `/api/ferrobase/` (the v1 data API has its own
/// commands). The check reads the path of the URL, after its dot segments: `/api/x/../ferrobase/…` is refused too.
///
/// # Errors
///
/// `usage` for such a path.
fn package_path(client: &Client, path: &str) -> Result<(), RemoteError> {
    let url = client.origin().url_of(path)?;
    let segments: Vec<&str> = url.path().trim_start_matches('/').split('/').collect();
    let below_package = matches!(segments.as_slice(), ["api", package, _, ..] if !package.is_empty() && *package != "ferrobase");
    if !below_package {
        return Err(RemoteError::usage("a route path is below /api/<package>/, such as /api/notes/export")
            .with_hint("use `record`, `call` and `file` for the data API"));
    }
    Ok(())
}

/// The document of an answer: `{status, contentType, seq}`, and `path` (the body is in that file), or the body. `seq`
/// is the `Ferrobase-Seq` of the server: the commit of the last write of the route before its answer, or null.
fn document(answer: &RawAnswer, path: Option<String>) -> Map<String, Value> {
    let content_type = answer.headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let mut doc = Map::new();
    doc.insert("status".to_owned(), Value::from(answer.status));
    doc.insert("contentType".to_owned(), content_type.clone().map_or(Value::Null, Value::String));
    doc.insert("seq".to_owned(), crate::http::seq_of(&answer.headers).map_or(Value::Null, Value::from));
    if let Some(path) = path {
        doc.insert("path".to_owned(), Value::String(path));
        return doc;
    }
    let bytes = answer.body.as_deref().unwrap_or_default();
    let json = content_type.as_deref().is_some_and(is_json_type);
    match (json.then(|| ferrobase_json::from_slice::<Value>(bytes).ok()).flatten(), std::str::from_utf8(bytes)) {
        (Some(value), _) => doc.insert("body".to_owned(), value),
        (None, Ok(text)) => doc.insert("body".to_owned(), Value::String(text.to_owned())),
        (None, Err(_)) => doc.insert("bodyBase64".to_owned(), Value::String(data_encoding::BASE64.encode(bytes))),
    };
    doc
}

/// True for a JSON type: `application/json` or a type that ends with `+json`, with any parameter.
fn is_json_type(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    essence == "application/json" || essence.ends_with("+json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_types() {
        for (text, json) in [
            ("application/json", true),
            ("application/json; charset=utf-8", true),
            ("application/problem+json", true),
            ("text/plain", false),
            ("application/jsonl", false),
        ] {
            assert_eq!(is_json_type(text), json, "{text}");
        }
    }
}
