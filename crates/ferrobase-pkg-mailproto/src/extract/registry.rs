//! The call of `mailproto.extract` (spec 23.4, plan rulings 25 and 26): the app's own extractors. The input of an entry is
//! `{ type, name, size, bytes }` of one part (`bytes`: base64 of the decoded part); the job adds no address and no other
//! part. The bytes are the part as it is, also for a `message/rfc822` part, whose bytes hold the addresses of the inner
//! message: the code that the org installs reads the org's mail already. The first entry that answers `{ text }` wins.
//! An entry that is busy (no place of the registry calls) makes the part busy, the same as a busy convert service: the
//! message keeps its NULL (an entry for a type replaces the built-in extractor, spec 10.6). An entry that fails (a throw,
//! a limit) or gives an invalid answer (also an answer above 1 MiB of JSON, `MAX_REGISTRY_RESULT_BYTES`) gives no text
//! and one `debug` line; the next entry runs, then the built-in extractor or the worker.

use data_encoding::BASE64;
use ferrobase_js::{EntryOutcome, RegistryAnswer};
use ferrobase_packages::rust_package::PackagePool;
use serde_json::{Value, json};

use crate::registries::EXTRACT;
use crate::store::parse::PartEntry;

/// What the registry gave for one part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryText {
    /// The text of the first entry that answered `{ text }`.
    Text(String),
    /// No entry answered with a text: the built-in extractor or the worker runs.
    NoText,
    /// An entry before any text found no place: the part is busy, and its message keeps its NULL.
    Busy,
}

/// The input of an entry for the part `part` with the decoded bytes `bytes`.
#[must_use]
pub fn extract_input(part: &PartEntry, bytes: &[u8]) -> Value {
    json!({
        "type": part.part_type,
        "name": part.name,
        "size": bytes.len(),
        "bytes": BASE64.encode(bytes),
    })
}

/// The result of the answers of the entries, in registration order, for a part of the type `mime` (see the module text).
#[must_use]
pub fn registry_text(answers: Vec<RegistryAnswer>, mime: &str) -> RegistryText {
    for answer in answers {
        match answer.outcome {
            EntryOutcome::Answered(Value::Object(mut object)) => {
                if let Some(Value::String(text)) = object.remove("text") {
                    return RegistryText::Text(text);
                }
            }
            // `undefined`: the entry does not read this type.
            EntryOutcome::Answered(_) => {}
            // The entry could have answered: an entry before a text wins, so the part waits.
            EntryOutcome::Busy => return RegistryText::Busy,
            failed => {
                tracing::debug!(
                    event = "mail_extract_registry_failed",
                    code = failed.code().unwrap_or("registry_entry_failed"),
                    mime = mime,
                    "an entry of the extract registry gave no text"
                );
            }
        }
    }
    RegistryText::NoText
}

/// What the entries of `mailproto.extract` give for the part `part` (decoded bytes `bytes`). The call acts for no user:
/// it is a job of the package.
pub async fn call_extract(pool: &PackagePool, part: &PartEntry, bytes: &[u8]) -> RegistryText {
    let input = extract_input(part, bytes);
    // Withheld (ruling T12-b): the input holds the bytes of an attachment, and a throw of an entry can copy them into the
    // log line of the pool (security C50).
    match pool.call_registry_withheld(EXTRACT.name, &input, None).await {
        Ok(answers) => registry_text(answers, &part.part_type),
        Err(error) => {
            tracing::debug!(
                event = "mail_extract_registry_failed",
                code = error.code(),
                mime = part.part_type.as_str(),
                "the extract registry cannot be called"
            );
            RegistryText::NoText
        }
    }
}
