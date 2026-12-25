//! The output forms of the remote commands (spec 2c, "Rules for agents"): stdout holds the result only; `--json`
//! gives exactly one document; `--ndjson` gives a stream whose last line is `{"end":…}` or `{"error":…}`; notes and
//! the text of an error go to stderr.

use std::io::{self, Write};

use serde_json::{Map, Value, json};

use crate::{error::RemoteError, io::Io};

/// The `format` of each success document and of each `end` line. A removed key, or a new meaning, is a new format.
pub const FORMAT: u64 = 1;

/// The one document of an error: `{"error": {code, message, hint, status, requestId, seq}}`. Each of the six keys is
/// always there; a value that the client does not know is `null`. `seq` is the commit of a request that failed after
/// it wrote (owner decision D13).
pub struct ErrorDoc;

impl ErrorDoc {
    /// The document of `error`.
    #[must_use]
    pub fn of(error: &RemoteError) -> Value {
        json!({"error": ErrorDoc::body(error)})
    }

    /// The object below the `error` key.
    fn body(error: &RemoteError) -> Value {
        json!({
            "code": error.code,
            "message": error.message,
            "hint": error.hint,
            "status": error.status,
            "requestId": error.request_id,
            "seq": error.seq,
        })
    }
}

/// The output of a command that gives one result: one JSON document with `--json`, else indented JSON with no
/// `format` key (ruling 25).
pub struct Out<'a> {
    io: &'a mut Io,
    json: bool,
}

impl<'a> Out<'a> {
    /// The output on `io`; `json` is true for `--json` and `--ndjson`.
    pub fn new(io: &'a mut Io, json: bool) -> Out<'a> {
        Out { io, json }
    }

    /// Writes the success document `doc`. With `--json` the document gets `"format": 1`.
    ///
    /// # Errors
    ///
    /// The error of the write to stdout.
    pub fn success(&mut self, mut doc: Map<String, Value>) -> io::Result<()> {
        if self.json {
            doc.insert("format".to_owned(), FORMAT.into());
            let doc = Value::Object(doc);
            return line(self.io.stdout.as_mut(), &doc);
        }
        // JSON escapes only U+0000 to U+001F: DEL and the C1 controls of a text of the server need the escape too.
        let text = serde_json::to_string_pretty(&Value::Object(doc)).map_err(io::Error::other)?;
        writeln!(self.io.stdout, "{}", terminal_safe(&text))?;
        self.io.stdout.flush()
    }

    /// Writes the success document `doc` as one `key: value` line for each key (ruling 25: the text of `status`,
    /// `login` and `logout`): a text value as it is, `null` as `-`, another value as compact JSON, each through
    /// [`terminal_safe`]. With `--json` it is [`Out::success`].
    ///
    /// # Errors
    ///
    /// The error of the write to stdout.
    pub fn success_lines(&mut self, doc: Map<String, Value>) -> io::Result<()> {
        if self.json {
            return self.success(doc);
        }
        for (key, value) in &doc {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Null => "-".to_owned(),
                other => other.to_string(),
            };
            writeln!(self.io.stdout, "{key}: {}", terminal_safe(&text))?;
        }
        self.io.stdout.flush()
    }

    /// Writes `error`: with `--json` its document on stdout first, then its text on stderr.
    ///
    /// # Errors
    ///
    /// With `--json` the error of the write to stdout (the document is the contract, so a failed stderr does not
    /// count); else the error of the write to stderr.
    pub fn error(&mut self, error: &RemoteError) -> io::Result<()> {
        if self.json {
            line(self.io.stdout.as_mut(), &ErrorDoc::of(error))?;
            // The text is a note for a person; the document is already out.
            let _ = error_text(self.io.stderr.as_mut(), error);
            return Ok(());
        }
        error_text(self.io.stderr.as_mut(), error)
    }
}

/// The output of a stream (`--ndjson`): one JSON value on each line. [`Ndjson::end`] and [`Ndjson::error`] take the
/// stream, so the last line that a stream writes is always `{"end":…}` or `{"error":…}`.
pub struct Ndjson<'a> {
    io: &'a mut Io,
}

impl<'a> Ndjson<'a> {
    /// The stream on the stdout of `io`.
    pub fn new(io: &'a mut Io) -> Ndjson<'a> {
        Ndjson { io }
    }

    /// Writes the line `{"record": record}`.
    ///
    /// # Errors
    ///
    /// The error of the write to stdout.
    pub fn record(&mut self, record: &Value) -> io::Result<()> {
        line(self.io.stdout.as_mut(), &json!({"record": record}))
    }

    /// Writes the line `{"out": text}`.
    ///
    /// # Errors
    ///
    /// The error of the write to stdout.
    pub fn out(&mut self, text: &str) -> io::Result<()> {
        line(self.io.stdout.as_mut(), &json!({"out": text}))
    }

    /// Writes the last line `{"end": end}`; an object gets `"format": 1`.
    ///
    /// # Errors
    ///
    /// The error of the write to stdout.
    pub fn end(self, end: Value) -> io::Result<()> {
        let end = match end {
            Value::Object(mut object) => {
                object.insert("format".to_owned(), FORMAT.into());
                Value::Object(object)
            }
            other => other,
        };
        line(self.io.stdout.as_mut(), &json!({"end": end}))
    }

    /// Writes the last line `{"error": …}` (the object of [`ErrorDoc`]), then the text of `error` on stderr.
    ///
    /// # Errors
    ///
    /// The error of the write to stdout. A failed write of the text to stderr does not count: the line is the
    /// contract.
    pub fn error(self, error: &RemoteError) -> io::Result<()> {
        line(self.io.stdout.as_mut(), &ErrorDoc::of(error))?;
        // The text is a note for a person; the last line is already out.
        let _ = error_text(self.io.stderr.as_mut(), error);
        Ok(())
    }
}

/// `text` with each control character but `\n` and `\t` as a `\u{…}` escape, so that a text of the server cannot
/// move the cursor or change the terminal.
#[must_use]
pub fn terminal_safe(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() && character != '\n' && character != '\t' {
            safe.extend(character.escape_unicode());
        } else {
            safe.push(character);
        }
    }
    safe
}

/// Writes `value` as one line of compact JSON and flushes.
fn line(writer: &mut (dyn Write + Send), value: &Value) -> io::Result<()> {
    let text = serde_json::to_string(value).map_err(io::Error::other)?;
    writeln!(writer, "{text}")?;
    writer.flush()
}

/// Writes `error: <message>` and the hint on stderr, through [`terminal_safe`].
fn error_text(writer: &mut (dyn Write + Send), error: &RemoteError) -> io::Result<()> {
    writeln!(writer, "error: {}", terminal_safe(&error.message))?;
    if let Some(hint) = &error.hint {
        writeln!(writer, "hint: {}", terminal_safe(hint))?;
    }
    writer.flush()
}
