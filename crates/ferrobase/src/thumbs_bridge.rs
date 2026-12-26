//! The thumbnail of server code (`files.get` with `thumb`): [`AppThumbService`] gives the thumbnail work of the file
//! routes to each pool, as `ferrobase_js::AppThumbs`. So one `ThumbWork`, with its limits, serves the route and server
//! code. There is no access check here: server code has full authority.
use std::sync::Arc;

use ferrobase_data::Clock;
use ferrobase_data::files::{FileRecord, Files};
use ferrobase_js::{AppThumb, AppThumbFuture, AppThumbRefusal, AppThumbs};

use crate::thumbs_http::{ThumbFailure, ThumbWork, thumb_blob};

/// The thumbnail service of the pools: the one `ThumbWork` of the file routes, and the clock of its waits.
pub(crate) struct AppThumbService {
    pub(crate) work: Arc<ThumbWork>,
    pub(crate) clock: Arc<dyn Clock>,
}

impl AppThumbs for AppThumbService {
    fn thumb(&self, files: Arc<Files>, record: FileRecord, size: String) -> AppThumbFuture {
        let (work, clock) = (self.work.clone(), self.clock.clone());
        Box::pin(async move {
            match thumb_blob(&work, &clock, &files, &record, &size).await {
                Ok((hash, size)) => Ok(AppThumb { hash, size }),
                Err(failure) => Err(refusal(&record.id, failure)),
            }
        })
    }
}

/// The error of server code for `failure` of the file `file`. A fault writes its one log line here.
fn refusal(file: &str, failure: ThumbFailure) -> AppThumbRefusal {
    let (code, message) = match failure {
        ThumbFailure::NotFound => ("not_found", "the file has no thumbnail of this size"),
        ThumbFailure::Busy => ("server_busy", "too many thumbnails are being made: try again"),
        ThumbFailure::ReadOnly => ("read_only", "the app is read-only now; ask for the thumbnail again later"),
        ThumbFailure::Unsupported(message) => ("thumb_unsupported", message),
        ThumbFailure::Fault(cause) => {
            tracing::error!(%file, %cause, "a thumbnail request failed");
            ("server_error", "the server could not make the thumbnail")
        }
    };
    AppThumbRefusal { code, message: message.to_string() }
}

#[cfg(test)]
mod tests {
    use super::{ThumbFailure, refusal};

    /// Mutation: two failures share a code, or one has another code than the README → the list differs.
    #[test]
    fn each_failure_has_its_code_of_server_code() {
        let codes = [
            ThumbFailure::NotFound,
            ThumbFailure::Busy,
            ThumbFailure::ReadOnly,
            ThumbFailure::Unsupported("no thumbnail for this type"),
            ThumbFailure::Fault("a cause".to_string()),
        ]
        .map(|failure| refusal("a-file", failure).code);
        assert_eq!(codes, ["not_found", "server_busy", "read_only", "thumb_unsupported", "server_error"]);
    }
}
