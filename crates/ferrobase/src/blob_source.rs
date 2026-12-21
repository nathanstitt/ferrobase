//! The blobs of the files service as a [`BlobSource`] for a backup set (task 5 of part 4c, ruling 15).

use bytes::Bytes;
use ferrobase_backup::target::BlobSource;
use ferrobase_data::files::{BlobStore, Files};
use std::io::ErrorKind;
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::sync::mpsc::Sender;

/// What the read task tells the blocking caller.
enum Message {
    Chunk(Bytes),
    End,
    Missing,
    Failed(String),
}

/// Reads the blob of a hash through the store of the files service: the same read path as a download, so a local store and
/// an S3 store both work. A blob goes to the caller in chunks and is never held whole.
///
/// The read runs as a task on the runtime of `handle`, which the value takes at its construction. A call waits for the
/// chunks on its own thread, so it must come from a plain thread (the writer thread of the database, a blocking task) and
/// never from a thread of a runtime: such a call would stop that runtime thread, and on a `current_thread` runtime it would
/// never end.
pub struct FilesBlobSource {
    store: Arc<dyn BlobStore>,
    handle: Handle,
}

impl FilesBlobSource {
    /// A source over the store of `files` that reads on the runtime of `handle`.
    #[must_use]
    pub fn new(files: Arc<Files>, handle: Handle) -> FilesBlobSource {
        FilesBlobSource { store: files.store().clone(), handle }
    }

    /// A source over `store`, the store that the files service of the data directory uses, that reads on the runtime of
    /// `handle`: the operation with no server (plan 4c, Task 11) opens the store and no files service.
    #[must_use]
    pub fn of_store(store: Arc<dyn BlobStore>, handle: Handle) -> FilesBlobSource {
        FilesBlobSource { store, handle }
    }
}

impl BlobSource for FilesBlobSource {
    fn read_blob(&self, hash: &str, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<bool, String> {
        let (store, hash) = (self.store.clone(), hash.to_string());
        // Two chunks in flight: the task reads ahead by one chunk, not by the blob.
        let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
        ferrobase_log::spawn_on(&self.handle, async move { pump(store.as_ref(), &hash, &sender).await });
        loop {
            match receiver.blocking_recv() {
                Some(Message::Chunk(chunk)) => sink(&chunk)?,
                Some(Message::End) => return Ok(true),
                Some(Message::Missing) => return Ok(false),
                Some(Message::Failed(text)) => return Err(text),
                None => return Err("the read of a blob was cut".to_string()),
            }
        }
    }
}

/// Reads the blob of `hash` and sends its chunks. The task ends when the caller drops its end. The text of an error is the
/// kind of the error: the store can name a place or a bucket in its own text.
async fn pump(store: &dyn BlobStore, hash: &str, sender: &Sender<Message>) {
    let mut stream = match store.open(hash, None).await {
        Ok(stream) => stream,
        Err(error) => {
            // The caller is gone when the send fails: no one needs the answer.
            let _ = sender.send(failure(&error)).await;
            return;
        }
    };
    loop {
        let message = match stream.next_chunk().await {
            Ok(Some(chunk)) => Message::Chunk(chunk),
            Ok(None) => Message::End,
            Err(error) => failure(&error),
        };
        let last = !matches!(message, Message::Chunk(_));
        // The caller is gone when the send fails: no one needs the rest.
        if sender.send(message).await.is_err() || last {
            return;
        }
    }
}

/// A blob that is not there, or that goes while it is read, is a lost blob; another fault is a failed read.
fn failure(error: &std::io::Error) -> Message {
    if error.kind() == ErrorKind::NotFound { Message::Missing } else { Message::Failed(format!("store read failed: {:?}", error.kind())) }
}
