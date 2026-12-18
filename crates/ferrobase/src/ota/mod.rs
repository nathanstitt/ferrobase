//! Over-the-air updates of native apps (spec `docs/specs/2026-12-07-build-5c-ota-design.md`): the update store
//! ([`Store`], section 8), the handler of `/ota/v1` ([`OtaService`], section 7), and the release of `serve` at start
//! ([`release_at_start`], section 9), the launcher patch of One ([`patch`], section 10), and the embedded manifest of a
//! binary ([`embed`], section 12).
mod at_start;
pub mod embed;
mod http;
pub mod patch;
mod store;

pub(crate) use at_start::app_fingerprint;
pub use at_start::{
    BuiltNative, NativeBuildInputs, StartUpdate, build_native_for, compiler_refusal, import_built, prebuilt_platforms, release_at_start,
    release_built,
};
pub use http::{
    MAX_REFUSAL_LOG, NO_UPDATE_MESSAGE, OtaService, REFUSAL_BODY_LIMIT, ServeBuildCheck, UNAVAILABLE_MESSAGE, UPDATE_APP_MESSAGE,
};
pub use store::{
    Channel, DEFAULT_CHANNEL, Damage, Generation, INDEX_FORMAT_VERSION, Imported, Index, Line, MAX_CHANNELS, MAX_FILE_BYTES, MAX_FILES,
    MAX_INDEX_BYTES, MAX_RELEASES, OtaError, PlainJs, Release, Released, Source, Store, rfc3339,
};
