//! The convert service as a Rust package sees it (plan 2d-4, ruling 19).
use std::sync::Arc;

use ferrobase_convert::service::Convert;

/// The convert service of the app, as a Rust package sees it. It is the one service of the process: each package shares
/// its set of places.
#[derive(Clone)]
pub struct PackageConvert(Arc<Convert>);

impl PackageConvert {
    /// The handle over the convert service `convert` of the app.
    #[must_use]
    pub fn new(convert: Arc<Convert>) -> PackageConvert {
        PackageConvert(convert)
    }

    /// The convert service: `file`, `text`, `read` and `write`.
    #[must_use]
    pub fn convert(&self) -> &Convert {
        &self.0
    }
}
