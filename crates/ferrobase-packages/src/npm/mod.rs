//! The npm source of packages: names, versions, ranges and specs.

mod name;
mod semver;
mod spec;

pub use name::{NpmName, parse_scope};
pub use semver::{NpmRange, NpmVersion};
pub use spec::{DepSpec, InstallSpec, Request};

/// The longest piece of input that an error message holds, in characters.
const CLIP_CHARS: usize = 120;

/// A refusal of the npm layer: a public code (ruling 24) and a message with no secret and no unclipped input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct NpmError {
    /// The public code, for example `npm_name`.
    pub code: &'static str,
    /// The text for the operator.
    pub message: String,
}

impl NpmError {
    /// An error with `code` and `message`.
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> NpmError {
        NpmError { code, message: message.into() }
    }
}

/// `text` cut at 120 characters and escaped, so an error message never holds unclipped or raw input.
pub(crate) fn clip(text: &str) -> String {
    let mut clipped: String = text.chars().take(CLIP_CHARS).flat_map(char::escape_debug).collect();
    if text.chars().nth(CLIP_CHARS).is_some() {
        clipped.push_str("...");
    }
    clipped
}
