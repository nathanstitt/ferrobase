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
    /// The load of the server bundle ran past the most loaded size of a runtime
    /// (`RuntimeSettings::loaded_memory_max_bytes`). A thrown `null` also reads as this, as for `OutOfMemory`.
    #[error(
        "the load of the server code ran past the most loaded size of a runtime, {bytes} bytes \
         (serverCode.loadedMemoryMaxMb, --loaded-memory-max-mb; in a shard: shard.org.loadedMemoryMaxMb; a thrown null also \
         reads as this)"
    )]
    MemoryLimit {
        /// The most loaded size of a runtime, in bytes.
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
        /// The stable code: `registration`, `collection_not_a_peer`, `migration_step_package`, `seed_twice`,
        /// `listener_definition` (a refused `listeners.define`) or `capability_missing` (a listener with no `listen` grant).
        code: &'static str,
        /// What is wrong, with the collection or the job; each text of server code in it is escaped.
        message: String,
        /// The position of the registration call: `server/index.js:12:7` as QuickJS gives it, which a pool maps
        /// through the source map of the bundle (`server/index.ts:5:1`).
        position: String,
    },
    /// A `registries.provide` call is refused (part 3c-1): the catalogue has no such registry, a registry of one entry
    /// gets a second one, or a data value fails its check. The message names the registry and the path of a fault; each
    /// text of server code in it is escaped.
    #[error("{message} (at {position})")]
    Registry {
        /// Which refusal.
        refusal: RegistryRefusal,
        /// What is wrong.
        message: String,
        /// The position of the call, mapped through the source map of the bundle when it has one.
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
    /// An import that the resolver refuses (plan 4a-2, ruling 3): a package module that names the instance of another
    /// package, the runtime module, or a name outside the graph of the bundle. The message names the importer and the
    /// import.
    #[error("{}", escaped(.0))]
    ImportRefused(String),
    /// The load of the module of one package failed (the entry module or a chunk that it brought): the inner error, with
    /// the package that it came from. The code is the code of the inner error.
    #[error("the package {package} failed to load: {error}")]
    Package {
        /// The package whose entry module failed.
        package: ferrobase_data::PackageName,
        /// What failed.
        error: Box<LoadError>,
    },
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
            LoadError::Registration { code, .. } => code,
            LoadError::Registry { refusal, .. } => refusal.code(),
            LoadError::RegistrationDiffers => "registration_differs",
            LoadError::Thread(_) => "thread",
            LoadError::SourceMap(_) => "source_map",
            LoadError::ImportRefused(_) => "import_refused",
            LoadError::Package { error, .. } => error.code(),
        }
    }
}

/// Why a `registries.provide` call is refused (spec 3c, section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryRefusal {
    /// `unknown_registry`: the catalogue has no registry of the name, or the name is not a text of at most 64 bytes.
    Unknown,
    /// `registry_conflict`: a second entry for a registry of cardinality `One`.
    Conflict,
    /// `registry_value`: a data value fails its check, or the form of the entry is not the form of the registry.
    Value,
    /// `registry_not_a_peer`: the registry belongs to an installed package that is no peer of the package that gives
    /// the entry.
    NotAPeer,
}

impl RegistryRefusal {
    /// The stable code.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            RegistryRefusal::NotAPeer => "registry_not_a_peer",
            RegistryRefusal::Unknown => "unknown_registry",
            RegistryRefusal::Conflict => "registry_conflict",
            RegistryRefusal::Value => "registry_value",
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

/// The cause of `error`, an error of rquickjs. rquickjs gives `Error::Unknown` when QuickJS gives no text for a JS
/// string (a read into Rust: an argument of a native, a value that the engine reads). That read fails only when QuickJS
/// cannot allocate the copy, and QuickJS has then thrown its out-of-memory error. So `Unknown` becomes `Exception`:
/// each reader reads that pending error, and a native that returns it leaves it as the exception of the call. With no
/// pending exception it becomes `Allocation`, which rquickjs throws as the out-of-memory error. Never the text
/// "unknown error".
pub(crate) fn with_cause(ctx: &Ctx<'_>, error: rquickjs::Error) -> rquickjs::Error {
    match error {
        rquickjs::Error::Unknown if ctx.has_exception() => rquickjs::Error::Exception,
        rquickjs::Error::Unknown => rquickjs::Error::Allocation,
        other => other,
    }
}

/// A string argument of a native, read with [`with_cause`]: a copy that does not fit ends the call `out_of_memory`.
/// A value that is not a string is a `TypeError` that names the types, as for `String`.
pub(crate) struct Text(pub(crate) String);

impl<'js> rquickjs::FromJs<'js> for Text {
    fn from_js(ctx: &Ctx<'js>, value: rquickjs::Value<'js>) -> rquickjs::Result<Self> {
        let text = <rquickjs::String<'js> as rquickjs::FromJs<'js>>::from_js(ctx, value)?;
        text.to_string().map(Text).map_err(|error| with_cause(ctx, error))
    }
}

impl Thrown {
    /// The thrown value of `error`: the message of an exception.
    pub(crate) fn of(ctx: &Ctx<'_>, error: rquickjs::Error) -> Thrown {
        match with_cause(ctx, error) {
            rquickjs::Error::Exception => Thrown::read(ctx.catch(), false),
            rquickjs::Error::Allocation => Thrown::OutOfMemory,
            other => Thrown::Message(other.to_string()),
        }
    }

    /// As `of`, with the name and the stack of an exception, cut at `MAX_THROWN_BYTES`.
    pub(crate) fn with_stack(ctx: &Ctx<'_>, error: rquickjs::Error) -> Thrown {
        match with_cause(ctx, error) {
            rquickjs::Error::Exception => Thrown::read(ctx.catch(), true),
            rquickjs::Error::Allocation => Thrown::OutOfMemory,
            other => Thrown::Message(cut(other.to_string(), MAX_THROWN_BYTES)),
        }
    }

    /// A thrown value: a rejection reason, or the exception of a failed job.
    pub(crate) fn read(thrown: rquickjs::Value<'_>, stack: bool) -> Thrown {
        // QuickJS throws `null` when it has no memory left to make the error object. A script's own
        // `throw null` cannot be told apart from it, and a schema has no reason to throw `null`.
        if thrown.is_null() {
            return Thrown::OutOfMemory;
        }
        if let Some(exception) = thrown.as_exception() {
            let name = property_text(exception, "name");
            let message = property_text(exception, "message");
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
                if let Some(frames) = property_text(exception, "stack").filter(|frames| !frames.is_empty()) {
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
    let name = property_text(exception, "name");
    let ferrobase = name.as_deref() == Some("FerrobaseError");
    let text = |key: &str| -> Option<String> {
        if !ferrobase {
            return None;
        }
        property_text(exception, key).map(|text| cut(text, MAX_THROWN_BYTES))
    };
    let message = property_text(exception, "message").or(name).unwrap_or_else(|| "the script threw an error with no message".to_string());
    CallEnd::Thrown {
        code: text("code"),
        reason: text("reason"),
        field: text("field"),
        message: cut(message, MAX_THROWN_BYTES),
        stack: cut(property_text(exception, "stack").unwrap_or_default(), MAX_THROWN_BYTES),
    }
}

/// The text of the property `key` of `object` when it is a string, with each lone surrogate as U+FFFD (review 6 of 3a,
/// item 6); `None` for another value, or when the read throws.
fn property_text(object: &rquickjs::Object<'_>, key: &str) -> Option<String> {
    object.get::<_, rquickjs::Value>(key).ok().and_then(|value| value.as_string().and_then(lossy_text))
}

/// The text of a JS string, with each lone surrogate as one U+FFFD. QuickJS writes a lone surrogate as its three bytes
/// of WTF-8 (`ED A0..BF ..`), which a strict UTF-8 read refuses. `None` when the engine gives no text.
pub(crate) fn lossy_text(text: &rquickjs::String<'_>) -> Option<String> {
    let converted = text.clone().to_cstring().ok()?;
    Some(wtf8_lossy(converted.as_bytes()))
}

/// `bytes` of WTF-8 as text: each encoded surrogate becomes one U+FFFD, and each other byte that is not UTF-8 as
/// `String::from_utf8_lossy` reads it.
pub(crate) fn wtf8_lossy(bytes: &[u8]) -> String {
    let mut clean = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == 0xED && bytes.get(at + 1).is_some_and(|next| (0xA0..=0xBF).contains(next)) && bytes.get(at + 2).is_some() {
            clean.extend_from_slice("\u{FFFD}".as_bytes());
            at += 3;
        } else {
            clean.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&clean).into_owned()
}

/// The end of a call whose function failed with `error`, read inside the context: the thrown value of an exception.
pub(crate) fn call_end_of_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> CallEnd {
    match with_cause(ctx, error) {
        rquickjs::Error::Exception => call_end_of(ctx.catch()),
        rquickjs::Error::Allocation => CallEnd::OutOfMemory,
        other => CallEnd::Thrown {
            code: None,
            reason: None,
            field: None,
            message: cut(other.to_string(), MAX_THROWN_BYTES),
            stack: String::new(),
        },
    }
}

fn thrown_text(thrown: rquickjs::Value<'_>) -> String {
    if thrown.is_undefined() {
        return "the script threw undefined".into();
    }
    thrown
        .get::<rquickjs::Coerced<rquickjs::String>>()
        .ok()
        .and_then(|text| lossy_text(&text.0))
        .unwrap_or_else(|| "the script threw a value with no text".into())
}

/// The message of a thrown JS value, or the Rust-side error text when nothing was thrown.
pub(crate) fn describe(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    match with_cause(ctx, error) {
        rquickjs::Error::Exception => {}
        rquickjs::Error::Allocation => return "out of memory".into(),
        other => return other.to_string(),
    }
    let thrown = ctx.catch();
    if let Some(message) = thrown.as_exception().and_then(|exception| property_text(exception, "message")) {
        return message;
    }
    thrown.as_string().and_then(lossy_text).unwrap_or_else(|| "hook threw a non-error value".into())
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

    /// Review 6 of 3a, item 6: each encoded surrogate of WTF-8 is one U+FFFD; other text stays.
    #[test]
    fn a_lone_surrogate_is_one_replacement_character() {
        assert_eq!(wtf8_lossy(b"t\xED\xA0\x80x\xED\xBF\xBF end"), "t\u{FFFD}x\u{FFFD} end");
        assert_eq!(wtf8_lossy("é😀".as_bytes()), "é😀");
        assert_eq!(wtf8_lossy(b"a\xED\xA0"), "a\u{FFFD}\u{FFFD}");
    }
}
