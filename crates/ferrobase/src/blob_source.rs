//! The blobs of the files service as a [`BlobSource`] for a backup set (task 5 of part 4c, ruling 15).

use ferrobase_backup::target::BlobSource;
use ferrobase_data::files::Files;
use std::io::ErrorKind;
use std::sync::Arc;

/// Reads the blob of a hash through the store of the files service: the same read path as a download, so a local store and
/// an S3 store both work.
///
/// A call blocks its thread until the read ends, and the read runs on the runtime of the caller's context. The caller is a
/// thread that may block: a blocking task, or the writer thread of the database inside the context of the runtime.
pub struct FilesBlobSource(pub Arc<Files>);

impl BlobSource for FilesBlobSource {
    fn read_blob(&self, hash: &str) -> Result<Option<Vec<u8>>, String> {
        let handle = tokio::runtime::Handle::try_current().map_err(|_| "no runtime for the read of a blob".to_string())?;
        let (files, hash) = (self.0.clone(), hash.to_string());
        let (sender, receiver) = std::sync::mpsc::channel();
        // The read is a task of the runtime, and this thread waits on a channel: it never enters the runtime a second time.
        handle.spawn(async move {
            // The caller is gone when the send fails: no one needs the answer.
            let _ = sender.send(read_all(&files, &hash).await);
        });
        receiver.recv().map_err(|_| "the read of a blob was cut".to_string())?
    }
}

/// The bytes of the blob of `hash`: `Ok(None)` when the store says it has no such blob. The text of an error is the kind of
/// the error: the store can name a place or a bucket in its own text.
async fn read_all(files: &Files, hash: &str) -> Result<Option<Vec<u8>>, String> {
    let mut stream = match files.store().open(hash, None).await {
        Ok(stream) => stream,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("store read failed: {:?}", error.kind())),
    };
    let mut bytes = Vec::new();
    loop {
        match stream.next_chunk().await {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            Ok(None) => return Ok(Some(bytes)),
            // A blob that goes while it is read is a lost blob, as one that is not there.
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("store read failed: {:?}", error.kind())),
        }
    }
}
