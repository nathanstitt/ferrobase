//! The body argument of a command (`--data`, `call <name> <args>`): text, `@file`, or `@-` for stdin.

use std::{io::Read, path::PathBuf};

use crate::{
    error::RemoteError,
    http::{MAX_TEXT_BODY, RequestBody},
};

/// Where the body of a request comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodySource {
    /// The text of the argument.
    Text(String),
    /// The bytes of this file (`@<path>`). They stream to the server.
    File(PathBuf),
    /// The bytes of stdin (`@-`), at most [`MAX_TEXT_BODY`].
    Stdin,
}

impl BodySource {
    /// The source that `argument` names: `@-` is stdin, `@<path>` a file, each other text the text itself.
    ///
    /// # Errors
    ///
    /// `usage` for `@` with no path.
    pub fn parse(argument: &str) -> Result<BodySource, RemoteError> {
        match argument.strip_prefix('@') {
            Some("-") => Ok(BodySource::Stdin),
            Some("") => Err(RemoteError::usage("`@` needs a file path, or `-` for stdin")),
            Some(path) => Ok(BodySource::File(PathBuf::from(path))),
            None => Ok(BodySource::Text(argument.to_owned())),
        }
    }

    /// The body of a request with the type `content_type`: the text, the file (it streams), or the bytes of `stdin`.
    ///
    /// # Errors
    ///
    /// `usage` when stdin cannot be read or holds more than [`MAX_TEXT_BODY`] bytes.
    pub fn into_body(self, content_type: &'static str, stdin: &mut dyn Read) -> Result<RequestBody, RemoteError> {
        match self {
            BodySource::Text(text) => Ok(RequestBody::Bytes(text.into_bytes(), content_type)),
            BodySource::File(path) => Ok(RequestBody::File(path, content_type)),
            BodySource::Stdin => {
                let mut bytes = Vec::new();
                // One byte more than the limit shows that stdin holds more.
                let limit = u64::try_from(MAX_TEXT_BODY).map_or(u64::MAX, |limit| limit + 1);
                stdin.take(limit).read_to_end(&mut bytes).map_err(|_| RemoteError::usage("stdin cannot be read"))?;
                if bytes.len() > MAX_TEXT_BODY {
                    return Err(RemoteError::usage("stdin holds more than 16 MiB; give a file with @<path>"));
                }
                Ok(RequestBody::Bytes(bytes, content_type))
            }
        }
    }
}
