//! The configuration of a deployment: the file, the registry of keys and the order of the sources
//! (docs/specs/2026-12-12-services-1e-design.md, section 5).

mod env;
mod registry;

pub use env::{EnvSource, EnvValues};
#[cfg(feature = "test-support")]
pub use registry::test_keys;
pub use registry::{ConfigError, KeySpec, Place, Registry};

// The later tasks of part 1e-1 use these crates; the lint of unused dependencies needs one use until then.
use serde as _;
use serde_json as _;
use toml as _;
