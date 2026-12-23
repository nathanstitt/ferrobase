//! `file upload` and `file download` (plan remote-cli-1, Task 15; ruling 26): `POST files` and `GET files/{id}` of the
//! v1 data API.
//!
//! An upload streams the file with its name in `X-File-Name` and is never sent again (a cut is `unknown_outcome`,
//! exit 9). A download is a read: it goes to a temp file beside the target, which is renamed at the end (see
//! [`super::target`]). The name that the server gives is only a default, with each path part removed; an existing target
//! is replaced only with `--force`.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use reqwest::{
    Method,
    header::{self, HeaderMap, HeaderValue},
};
use serde_json::{Map, Value, json};

use super::{
    Done, Form, Run, blocking,
    record::{escape, signed_in_client},
    target::{PartFile, StdoutSink, check_free, local_name},
};
use crate::{
    error::RemoteError,
    http::{BodySink, RequestBody, RequestKind},
    output::terminal_safe,
    wire::{self, FileAnswer, V1},
};

/// The type that an upload claims; the server finds the type of the bytes itself.
const UPLOAD_TYPE: &str = "application/octet-stream";

/// Runs `file upload`: the file `path`, with the name `name` (default: the name of the file). The document is
/// `{file: {id, name, size, type}}`.
///
/// # Errors
///
/// `usage` for a path that is not a file that can be read, and for a path with no file name and no `--name`; the errors
/// of the choice of the context and of the request.
pub async fn upload(run: &mut Run<'_>, path: &str, name: Option<String>) -> Result<Done, RemoteError> {
    let source = PathBuf::from(path);
    let shown = terminal_safe(path);
    let name = match name {
        Some(name) => name,
        None => source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| RemoteError::usage(format!("{shown} has no file name; give --name")))?,
    };
    if name.is_empty() {
        return Err(RemoteError::usage("the name of a file is not empty"));
    }
    let checked = source.clone();
    blocking(move || match std::fs::metadata(&checked) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        _ => Err(RemoteError::usage(format!("{shown} is not a file that can be read"))),
    })
    .await?;
    let mut headers = HeaderMap::new();
    let value = HeaderValue::from_str(&escape(&name)).map_err(|_| RemoteError::usage("the name of the file is not valid"))?;
    headers.insert("x-file-name", value);
    let client = signed_in_client(run).await?;
    let body = RequestBody::File(source, UPLOAD_TYPE);
    let answer = client.stream_body(Method::POST, &format!("{V1}/files"), &body, RequestKind::Once, headers).await?;
    let file: FileAnswer = wire::parse(answer.body, "POST files")?;
    let mut doc = Map::new();
    doc.insert("file".to_owned(), json!(file));
    Ok((doc, Form::Json))
}

/// Where `file download` writes the bytes.
enum Target {
    /// Standard output (`--output -`).
    Stdout,
    /// The path of `--output`.
    Given(PathBuf),
    /// The current directory, with the name that the server gives.
    Served,
}

/// Runs `file download`: the bytes of the file `id` go to `--output` (a file, or `-` for `stdout`), or to the current
/// directory with the name of the server. The document is `{file: {id, name, size, type}, path}`; with `--output -`
/// there is no document.
///
/// # Errors
///
/// `usage` for an id that is not one path segment; `file_exists` (exit 1) for a target that exists, with no
/// `--force`; `file_write` when the bytes cannot be written; the errors of the choice of the context and of the request
/// (`not_found`, exit 6, for a file that the user cannot read).
pub async fn download(
    run: &mut Run<'_>,
    id: &str,
    (output, force): (Option<&str>, bool),
    stdout: &mut (dyn Write + Send),
) -> Result<Done, RemoteError> {
    let path = file_path(id)?;
    let target = match output {
        Some("-") => Target::Stdout,
        Some(given) => Target::Given(PathBuf::from(given)),
        None => Target::Served,
    };
    let client = signed_in_client(run).await?;
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    let (dir, hint) = match &target {
        Target::Stdout => {
            let mut sink = StdoutSink::new(stdout);
            client.raw(Method::GET, &path, None, (RequestKind::Read, headers), Some(&mut sink as &mut dyn BodySink)).await?;
            return Ok((Map::new(), Form::Quiet));
        }
        Target::Given(given) => {
            check_free(given, force)?;
            let hint = given.file_name().map_or_else(|| "download".to_owned(), |name| name.to_string_lossy().into_owned());
            (directory_of(given), hint)
        }
        Target::Served => (PathBuf::from("."), "download".to_owned()),
    };
    let mut part = blocking(move || PartFile::new_in(&dir, &hint)).await?;
    let answer = client.raw(Method::GET, &path, None, (RequestKind::Read, headers), Some(&mut part as &mut dyn BodySink)).await?;
    let served = served_name(&answer.headers);
    let local = match target {
        Target::Given(given) => given,
        Target::Stdout | Target::Served => PathBuf::from(local_name(served.as_deref().unwrap_or(""), id)),
    };
    let size = part.written();
    let shown = local.display().to_string();
    blocking(move || part.finish(&local, force)).await?;
    let file_type = answer.headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let mut doc = Map::new();
    doc.insert("file".to_owned(), json!({"id": id, "name": served, "size": size, "type": file_type}));
    doc.insert("path".to_owned(), Value::String(shown));
    Ok((doc, Form::Json))
}

/// The directory of `path`: its parent, or `.` for a bare name.
fn directory_of(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// The path of `GET files/<id>`.
///
/// # Errors
///
/// `usage` for an id that is empty, `.` or `..` (a URL reads them as dot segments, also when escaped).
pub fn file_path(id: &str) -> Result<String, RemoteError> {
    if id.is_empty() || id == "." || id == ".." {
        return Err(RemoteError::usage("the id of the file is not valid"));
    }
    Ok(format!("{V1}/files/{}", escape(id)))
}

/// The name of the file in `Content-Disposition`: the UTF-8 `filename*`, else `filename`. `None` when there is none.
#[must_use]
pub fn served_name(headers: &HeaderMap) -> Option<String> {
    let text = headers.get(header::CONTENT_DISPOSITION)?.to_str().ok()?;
    let mut plain = None;
    for param in text.split(';').skip(1) {
        let Some((key, value)) = param.trim().split_once('=') else { continue };
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let value = value.trim();
                let encoded = value.get(..7).filter(|charset| charset.eq_ignore_ascii_case("utf-8''")).and(value.get(7..));
                if let Some(name) = encoded.and_then(percent_decode) {
                    return Some(name);
                }
            }
            "filename" => plain = Some(value.trim().trim_matches('"').to_owned()),
            _ => {}
        }
    }
    plain
}

/// `text` with each `%XX` as its byte, read as UTF-8. `None` for a bad escape or bytes that are not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disposition(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static(value));
        headers
    }

    /// The UTF-8 name comes first; the ASCII name is the fallback; no header gives no name.
    #[test]
    fn the_name_of_a_disposition() {
        let both = disposition("attachment; filename=\"_.txt\"; filename*=UTF-8''%C3%A9.txt");
        assert_eq!(served_name(&both).as_deref(), Some("é.txt"));
        let path = disposition("attachment; filename=\".._.._x\"; filename*=UTF-8''..%2F..%2Fx");
        assert_eq!(served_name(&path).as_deref(), Some("../../x"));
        assert_eq!(served_name(&disposition("inline; filename=\"a b.png\"")).as_deref(), Some("a b.png"));
        assert_eq!(served_name(&disposition("attachment; filename*=UTF-8''%ZZ; filename=\"plain\"")).as_deref(), Some("plain"));
        assert_eq!(served_name(&HeaderMap::new()), None);
    }

    /// An id is one segment: dot segments and an empty id are refused, and a `/` is escaped.
    #[test]
    fn the_path_of_a_file() {
        assert_eq!(file_path("01ABC").map_err(|error| error.code), Ok("/api/ferrobase/v1/files/01ABC".to_owned()));
        assert_eq!(file_path("a/b").map_err(|error| error.code), Ok("/api/ferrobase/v1/files/a%2Fb".to_owned()));
        for id in ["", ".", ".."] {
            assert_eq!(file_path(id).map_err(|error| error.code), Err("usage".to_owned()), "{id:?}");
        }
    }
}
