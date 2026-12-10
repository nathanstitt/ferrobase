//! Over-the-air updates of native apps (spec `docs/specs/2026-12-07-build-5c-ota-design.md`): the update store
//! ([`Store`], section 8).
mod store;

pub use store::{
    Channel, DEFAULT_CHANNEL, INDEX_FORMAT_VERSION, Imported, Index, Line, MAX_CHANNELS, MAX_FILE_BYTES, MAX_FILES, MAX_RELEASES, OtaError,
    PlainJs, Release, Released, Source, Store, rfc3339,
};
