//! The errors of a load, and what a script threw, read inside its context.
use std::time::Duration;

use rquickjs::Ctx;

use crate::call::CallEnd;

/// The largest text of a thrown value in an error (the message and the stack): 8 KiB. Longer text is cut.
pub(crate) const MAX_THROWN_BYTES: usize = 8 * 1024;

/// Why a load failed: `evaluate_pure`, `RuntimeThread::start` or `Registrations::check`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LoadError {
    /// QuickJS itself failed: making the runtime, the context or the console.
    #[error("the QuickJS engine failed")]
    Engine(#[from] rquickjs::Error),
    /// The script threw, or did not parse. The message is the thrown value's text; for a server bundle it also has
    /// the stack. A pool maps the stack through the source map of the bundle (spec 12.3).
    #[error("the script failed: {}", escaped(.0))]
    Bundle(String),
    /// The script ran past its time limit, which is given.
    #[error("the script ran past its time limit of {} ms", .0.as_millis())]
    Timeout(Duration),
    /// The script ran past the memory limit of the runtime of `evaluate_pure`. QuickJS throws
    /// `null` when it has no memory left for an error object, so a script's own `throw null` also gives this error.
    #[error("the script ran out of memory: the limit is 64 MiB (a thrown null also reads as this)")]
    OutOfMemory,
    /// The server bundle ran past the memory limit of its runtime (`RuntimeSettings::memory_bytes`). A thrown
    /// `null` also reads as this, as for `OutOfMemory`.
    #[error("the server code ran past the memory limit of {bytes} bytes (a thrown null also reads as this)")]
    MemoryLimit {
        /// The memory limit of the runtime, in bytes.
        bytes: usize,
    },
    /// The value of a pure script is not a JSON value, or the script left asynchronous work.
    #[error("the result of the script cannot be used: {}", escaped(.0))]
    BadResult(String),
    /// The JSON text of a pure script's result is larger than `MAX_RESULT_BYTES`.
    #[error("the result of the script is {size} bytes of JSON, more than the limit of {limit} bytes")]
    TooLarge {
        /// The size of the JSON text in bytes.
        size: usize,
        /// The limit in bytes.
        limit: usize,
    },
    /// The fixed glue script, or the module `ferrobase:server`, failed to load: a bug in this crate, or a bundle that
    /// broke a global that the glue needs.
    #[error("hook glue failed to load: {}", escaped(.0))]
    Glue(String),
    /// A thread panicked while it held the deadline lock.
    #[error("the deadline lock is poisoned")]
    Poisoned,
    /// A registration of the server bundle is refused (spec 6.1): the message names the collection or the job. It
    /// is also the error of a load with more than `MAX_REGISTRATIONS` registrations.
    // The message and the position are escaped where they are made (`table.rs`, the runtime): an escape here again
    // would double each backslash.
    #[error("{message} (at {position})")]
    Registration {
        /// What is wrong, with the collection or the job; each text of server code in it is escaped.
        message: String,
        /// The position of the registration call: `server/index.js:12:7` as QuickJS gives it, which a pool maps
        /// through the source map of the bundle (`server/index.ts:5:1`).
        position: String,
    },
    /// Two runtimes of one bundle gave different registration tables (spec 7.2): the load used a random value or
    /// the clock to decide what to register.
    #[error("the runtimes of the bundle registered different tables: the load must register the same hooks and jobs each time")]
    RegistrationDiffers,
    /// The runtime thread could not start, or it ended before its load ended.
    #[error("the runtime thread failed: {0}")]
    Thread(String),
    /// The source map of the server bundle does not parse (`StackMap::parse`).
    #[error("the source map of the server bundle does not parse: {}", escaped(.0))]
    SourceMap(String),
}

impl LoadError {
    /// The stable code of the error, for the log and for a test.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            LoadError::Engine(_) => "engine",
            LoadError::Bundle(_) => "bundle",
            LoadError::Timeout(_) => "timeout",
            LoadError::OutOfMemory | LoadError::MemoryLimit { .. } => "out_of_memory",
            LoadError::BadResult(_) => "bad_result",
            LoadError::TooLarge { .. } => "too_large",
            LoadError::Glue(_) => "glue",
            LoadError::Poisoned => "poisoned",
            LoadError::Registration { .. } => "registration",
            LoadError::RegistrationDiffers => "registration_differs",
            LoadError::Thread(_) => "thread",
            LoadError::SourceMap(_) => "source_map",
        }
    }
}

/// What a script that failed threw, read inside the context.
pub(crate) enum Thrown {
    /// QuickJS threw its own out-of-memory error, or `null`.
    OutOfMemory,
    /// The thrown value's text.
    Message(String),
}

impl Thrown {
    /// The thrown value of `error`: the message of an exception.
    pub(crate) fn of(ctx: &Ctx<'_>, error: rquickjs::Error) -> Thrown {
        if !matches!(error, rquickjs::Error::Exception) {
            return Thrown::Message(error.to_string());
        }
        Thrown::read(ctx.catch(), false)
    }

    /// As `of`, with the name and the stack of an exception, cut at `MAX_THROWN_BYTES`.
    pub(crate) fn with_stack(ctx: &Ctx<'_>, error: rquickjs::Error) -> Thrown {
        if !matches!(error, rquickjs::Error::Exception) {
            return Thrown::Message(cut(error.to_string(), MAX_THROWN_BYTES));
        }
        Thrown::read(ctx.catch(), true)
    }

    /// A thrown value: a rejection reason, or the exception of a failed job.
    pub(crate) fn read(thrown: rquickjs::Value<'_>, stack: bool) -> Thrown {
        // QuickJS throws `null` when it has no memory left to make the error object. A script's own
        // `throw null` cannot be told apart from it, and a schema has no reason to throw `null`.
        if thrown.is_null() {
            return Thrown::OutOfMemory;
        }
        if let Some(exception) = thrown.as_exception() {
            let name: Option<String> = exception.get("name").ok();
            let message = exception.message();
            if name.as_deref() == Some("InternalError") && message.as_deref() == Some("out of memory") {
                return Thrown::OutOfMemory;
            }
            if stack {
                let mut text = match (name, message) {
                    (Some(name), Some(message)) => format!("{name}: {message}"),
                    (None, Some(message)) => message,
                    (Some(name), None) => name,
                    (None, None) => "the script threw an error with no message".to_string(),
                };
                if let Some(frames) = exception.stack().filter(|frames| !frames.is_empty()) {
                    text.push('\n');
                    text.push_str(frames.trim_end());
                }
                return Thrown::Message(cut(text, MAX_THROWN_BYTES));
            }
            if let Some(message) = message {
                return Thrown::Message(message);
            }
        }
        let text = thrown_text(thrown);
        Thrown::Message(if stack { cut(text, MAX_THROWN_BYTES) } else { text })
    }

    /// A thrown value after an interrupt is the interrupt's own error: the deadline passed.
    pub(crate) fn into_load_error(self, interrupted: bool, limit: Duration) -> LoadError {
        match self {
            _ if interrupted => LoadError::Timeout(limit),
            Thrown::OutOfMemory => LoadError::OutOfMemory,
            Thrown::Message(message) => LoadError::Bundle(message),
        }
    }
}

/// The end of a call whose function threw or rejected with `thrown`: `OutOfMemory` for the two forms of the memory
/// limit (`null`, and `InternalError: out of memory`; a call's own `throw null` reads as this too), else `Thrown` with
/// the message and the stack, and `code`, `reason` and `field` of a `FerrobaseError`. Each text is cut at
/// `MAX_THROWN_BYTES`.
pub(crate) fn call_end_of(thrown: rquickjs::Value<'_>) -> CallEnd {
    let ctx = thrown.ctx().clone();
    let end = read_end(thrown);
    // A getter or a `toString` of the value that threw left its exception in the context; it is not the error of a
    // later step.
    drop(ctx.catch());
    end
}

/// The reading of `call_end_of`. Each read of the value can run JS of the call (`toString`, a getter): the engine reads
/// it inside the turn of the call, under its limits. A read that throws gives a fixed text.
fn read_end(thrown: rquickjs::Value<'_>) -> CallEnd {
    if matches!(Thrown::read(thrown.clone(), false), Thrown::OutOfMemory) {
        return CallEnd::OutOfMemory;
    }
    let Some(exception) = thrown.as_exception() else {
        return CallEnd::Thrown {
            code: None,
            reason: None,
            field: None,
            message: cut(thrown_text(thrown), MAX_THROWN_BYTES),
            stack: String::new(),
        };
    };
    let name: Option<String> = exception.get("name").ok();
    let ferrobase = name.as_deref() == Some("FerrobaseError");
    let text = |key: &str| -> Option<String> {
        if !ferrobase {
            return None;
        }
        exception.get::<_, Option<String>>(key).ok().flatten().map(|text| cut(text, MAX_THROWN_BYTES))
    };
    let message = exception.message().or(name).unwrap_or_else(|| "the script threw an error with no message".to_string());
    CallEnd::Thrown {
        code: text("code"),
        reason: text("reason"),
        field: text("field"),
        message: cut(message, MAX_THROWN_BYTES),
        stack: cut(exception.stack().unwrap_or_default(), MAX_THROWN_BYTES),
    }
}

/// The end of a call whose function failed with `error`, read inside the context: the thrown value of an exception.
pub(crate) fn call_end_of_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> CallEnd {
    if matches!(error, rquickjs::Error::Exception) {
        return call_end_of(ctx.catch());
    }
    CallEnd::Thrown { code: None, reason: None, field: None, message: cut(error.to_string(), MAX_THROWN_BYTES), stack: String::new() }
}

fn thrown_text(thrown: rquickjs::Value<'_>) -> String {
    if thrown.is_undefined() {
        return "the script threw undefined".into();
    }
    thrown.get::<rquickjs::Coerced<String>>().map_or_else(|_| "the script threw a value with no text".into(), |text| text.0)
}

/// The message of a thrown JS value, or the Rust-side error text when nothing was thrown.
pub(crate) fn describe(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    if !matches!(error, rquickjs::Error::Exception) {
        return error.to_string();
    }
    let thrown = ctx.catch();
    if let Some(message) = thrown.as_exception().and_then(rquickjs::Exception::message) {
        return message;
    }
    thrown.into_string().and_then(|s| s.to_string().ok()).unwrap_or_else(|| "hook threw a non-error value".into())
}

/// `text` with each control character escaped, so that a text of server code cannot start a new line or send a
/// terminal command in the log or in an error message: a backslash becomes `\\`; a line feed becomes the two
/// characters `\n`; each other
/// character of the C0 and C1 sets, DEL, U+2028 and U+2029 becomes `\u{..}`. The result has at most `limit` bytes; it
/// never ends in a part of an escape.
pub(crate) fn escape_control(text: &str, limit: usize) -> String {
    escape_cut(text, limit).0
}

/// `escape_control`, and true when the limit cut the text.
pub(crate) fn escape_cut(text: &str, limit: usize) -> (String, bool) {
    let mut escaped = String::with_capacity(text.len().min(limit));
    for character in text.chars() {
        let piece = match character {
            // A backslash of the text is escaped too: else the text `\n` reads as an escaped line feed.
            '\\' => "\\\\".to_string(),
            '\n' => "\\n".to_string(),
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => format!("\\u{{{:x}}}", u32::from(c)),
            c => c.to_string(),
        };
        if escaped.len() + piece.len() > limit {
            return (escaped, true);
        }
        escaped.push_str(&piece);
    }
    (escaped, false)
}

/// `text` with its control characters escaped, for the `Display` of an error.
fn escaped(text: &str) -> String {
    escape_control(text, usize::MAX)
}

/// `text`, cut to at most `limit` bytes at a character boundary.
pub(crate) fn cut(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review 4 of 3a, item 4: a backslash of server code is escaped, so that the text `\n` (two characters) and a line
    /// feed give two different results. Mutation: no escape of a backslash → the two results are equal.
    #[test]
    fn a_backslash_is_escaped_so_that_an_escape_cannot_be_forged() {
        assert_eq!(escape_control("a\\nb", usize::MAX), "a\\\\nb");
        assert_eq!(escape_control("a\nb", usize::MAX), "a\\nb");
        assert_ne!(escape_control("x\\u{1b}", usize::MAX), escape_control("x\u{1b}", usize::MAX));
        // A cut never ends in a part of the escape of a backslash.
        assert_eq!(escape_cut("ab\\", 3), ("ab".to_string(), true));
    }
}
