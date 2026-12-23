//! The configuration of a deployment: the file, the registry of keys and the order of the sources
//! (docs/specs/2026-12-12-services-1e-design.md, section 5).

mod app_keys;
mod cron_spec;
mod env;
#[cfg(unix)]
mod file;
#[cfg(unix)]
mod layers;
mod registry;

pub use app_keys::{AppKey, NotAnObject, app_key, unknown_app_key};
// `ferrobase_js` exports these again; the router of plan 9-2 uses them with no JS engine (prep R-6).
pub use cron_spec::{CronError, CronSpec};
pub use env::{EnvSource, EnvValues, unquoted_env_value};
#[cfg(unix)]
pub use file::{CONFIG_FILE, ConfigFile, FileRule, FileValue, MAX_CONFIG_BYTES, read_checked_file};
#[cfg(unix)]
pub use layers::{ConfigWarning, Layers, Raw, Source};
#[cfg(feature = "test-support")]
pub use registry::test_keys;
pub use registry::{ConfigError, KeyInfo, KeySpec, Level, PackageKey, Place, Registry, shown_key};

// The later tasks of part 1e-1 use this crate; the lint of unused dependencies needs one use until then.
use serde as _;
