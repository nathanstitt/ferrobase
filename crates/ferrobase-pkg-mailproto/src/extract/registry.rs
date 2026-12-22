//! The call of `mailproto.extract` (spec 23.4, plan rulings 25 and 26): the app's own extractors. The input of an entry is
//! `{ type, name, size, bytes }` of one part (`bytes`: base64 of the decoded part); it holds no address and no other
//! part. The first entry that answers `{ text }` wins. An entry that fails, is busy, or gives an invalid answer (also an
//! answer above 1 MiB of JSON, `MAX_REGISTRY_RESULT_BYTES`) gives no text and one `debug` line; the next entry runs.

use data_encoding::BASE64;
use ferrobase_js::EntryOutcome;
use ferrobase_packages::rust_package::PackagePool;
use serde_json::{Value, json};

use crate::registries::EXTRACT;
use crate::store::parse::PartEntry;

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

/// The text of the first entry of `mailproto.extract` that answers `{ text }` for the part `part` (decoded bytes
/// `bytes`); `None` when no entry answers with a text. The call acts for no user: it is a job of the package.
pub async fn call_extract(pool: &PackagePool, part: &PartEntry, bytes: &[u8]) -> Option<String> {
    let input = extract_input(part, bytes);
    let answers = match pool.call_registry(EXTRACT.name, &input, None).await {
        Ok(answers) => answers,
        Err(error) => {
            tracing::debug!(
                event = "mail_extract_registry_failed",
                code = error.code(),
                mime = part.part_type.as_str(),
                "the extract registry cannot be called"
            );
            return None;
        }
    };
    for answer in answers {
        match answer.outcome {
            EntryOutcome::Answered(Value::Object(mut object)) => {
                if let Some(Value::String(text)) = object.remove("text") {
                    return Some(text);
                }
            }
            // `undefined`: the entry does not read this type.
            EntryOutcome::Answered(_) => {}
            failed => {
                tracing::debug!(
                    event = "mail_extract_registry_failed",
                    code = failed.code().unwrap_or("registry_entry_failed"),
                    mime = part.part_type.as_str(),
                    "an entry of the extract registry gave no text"
                );
            }
        }
    }
    None
}
