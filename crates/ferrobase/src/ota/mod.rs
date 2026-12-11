//! Over-the-air updates of native apps (spec `docs/specs/2026-12-07-build-5c-ota-design.md`): the update store
//! ([`Store`], section 8) and the handler of `/ota/v1` ([`OtaService`], section 7).
mod http;
mod store;

pub use http::{MAX_REFUSAL_LOG, NO_UPDATE_MESSAGE, OtaService, REFUSAL_BODY_LIMIT, UPDATE_APP_MESSAGE};
pub use store::{
    Channel, DEFAULT_CHANNEL, Damage, INDEX_FORMAT_VERSION, Imported, Index, Line, MAX_CHANNELS, MAX_FILE_BYTES, MAX_FILES, MAX_RELEASES,
    OtaError, PlainJs, Release, Released, Source, Store, rfc3339,
};
