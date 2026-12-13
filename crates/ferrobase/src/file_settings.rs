//! The settings of files (spec 6.1, plan ruling 23): five keys `files.*`, each a deployment value with no flag.
use std::time::Duration;

use anyhow::Context as _;
use ferrobase_config::{KeySpec, Layers, Place, Registry};
use ferrobase_data::files::FileLimits;

use crate::serve_settings::whole;

/// The largest `files.maxUploadMb`: 100 GiB.
const MAX_UPLOAD_MB: u64 = 102_400;
/// The largest `files.urlMinutes`: 7 days.
const MAX_URL_MINUTES: u64 = 10_080;
/// The largest `files.unattachedHours`: 365 days.
const MAX_UNATTACHED_HOURS: u64 = 8_760;
/// The largest `files.uploads`.
const MAX_UPLOADS: u64 = 4_096;

const fn file_key(key: &'static str) -> KeySpec {
    KeySpec { key, place: Place::Deployment, repeat: false }
}

/// The settings of files (spec 6.1, ruling 23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSettings {
    /// `files.maxUploadMb`: the largest upload, 100.
    pub max_upload_mb: u64,
    /// `files.urlMinutes`: the life of a signed URL, 60.
    pub url_minutes: u64,
    /// `files.unattachedHours`: how long an unattached file stays, 24.
    pub unattached_hours: u64,
    /// `files.uploads`: the uploads at one time in all, 64.
    pub uploads: usize,
    /// `files.uploadsPerUser`: the uploads at one time for one user, 8.
    pub uploads_per_user: usize,
}

impl Default for FileSettings {
    fn default() -> Self {
        FileSettings { max_upload_mb: 100, url_minutes: 60, unattached_hours: 24, uploads: 64, uploads_per_user: 8 }
    }
}

impl FileSettings {
    /// The keys `files.*`, each a deployment value with no flag.
    pub const KEYS: &'static [KeySpec] = &[
        file_key("files.maxUploadMb"),
        file_key("files.urlMinutes"),
        file_key("files.unattachedHours"),
        file_key("files.uploads"),
        file_key("files.uploadsPerUser"),
    ];

    /// The settings from the layers: a key that no layer gives has its default.
    ///
    /// # Errors
    /// A value that is not a whole number in its range; the message names the key, the source and the range, and holds
    /// no other value.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<FileSettings> {
        let defaults = FileSettings::default();
        let number = |key: &str, max: u64, default: u64| -> anyhow::Result<u64> {
            Ok(whole(layers, registry, key, 1, max)?.map_or(default, |(value, _)| value))
        };
        let size = |value: u64, key: &str| -> anyhow::Result<usize> {
            usize::try_from(value).with_context(|| format!("the setting {key} does not fit this machine"))
        };
        let uploads = number("files.uploads", MAX_UPLOADS, size_u64(defaults.uploads))?;
        Ok(FileSettings {
            max_upload_mb: number("files.maxUploadMb", MAX_UPLOAD_MB, defaults.max_upload_mb)?,
            url_minutes: number("files.urlMinutes", MAX_URL_MINUTES, defaults.url_minutes)?,
            unattached_hours: number("files.unattachedHours", MAX_UNATTACHED_HOURS, defaults.unattached_hours)?,
            uploads: size(uploads, "files.uploads")?,
            uploads_per_user: size(
                number("files.uploadsPerUser", uploads, size_u64(defaults.uploads_per_user).min(uploads))?,
                "files.uploadsPerUser",
            )?,
        })
    }

    /// The limits of the files service.
    #[must_use]
    pub fn limits(&self) -> FileLimits {
        FileLimits {
            max_upload_bytes: self.max_upload_mb.saturating_mul(1024 * 1024),
            url_life: Duration::from_secs(self.url_minutes.saturating_mul(60)),
            unattached: Duration::from_secs(self.unattached_hours.saturating_mul(3600)),
        }
    }
}

fn size_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}
