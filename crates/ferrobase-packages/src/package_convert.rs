//! The convert service as a Rust package sees it (plan 2d-4, ruling 19; ruling 24 of plan mail-2).
use std::sync::Arc;
use std::time::Duration;

use ferrobase_convert::service::{BackgroundGate, Convert, ConvertError, ConvertedText};

/// The convert service of the app, as a Rust package sees it. It is the one service of the process: each package shares
/// its set of places. It holds the org gate of its backend too, so the background calls of one org run one at a time.
#[derive(Clone)]
pub struct PackageConvert {
    convert: Arc<Convert>,
    gate: BackgroundGate,
}

impl PackageConvert {
    /// The handle over the convert service `convert` of the app, with the org gate `gate` of the backend (made one time
    /// for each backend, so each package of one org has the same gate).
    #[must_use]
    pub fn new(convert: Arc<Convert>, gate: BackgroundGate) -> PackageConvert {
        PackageConvert { convert, gate }
    }

    /// The convert service: `file`, `text`, `read` and `write` (the foreground pool).
    #[must_use]
    pub fn convert(&self) -> &Convert {
        &self.convert
    }

    /// The text of `bytes`, a file of `format`, in the background pool with the org gate. The call never waits: `Busy`
    /// when no background place is free or the org already runs a background call. The wall time of the worker is
    /// `min(timeout, convert.timeoutMs)`.
    ///
    /// # Errors
    /// See [`ConvertError`].
    pub async fn text_background(&self, bytes: Vec<u8>, format: &str, timeout: Duration) -> Result<ConvertedText, ConvertError> {
        self.convert.text_background(&self.gate, bytes, format, timeout).await
    }

    /// A counter that rises each time a background place or an org gate is freed: a caller that got `Busy` waits for a
    /// change of it, then tries again.
    #[must_use]
    pub fn background_freed(&self) -> tokio::sync::watch::Receiver<u64> {
        self.convert.background_freed()
    }
}
