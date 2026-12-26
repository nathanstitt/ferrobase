//! `files` of server code (plan 1e-2, Task 12; ruling 25): the side requests `files.put`, `files.get`, `files.url` and
//! `files.delete`, which act with full authority on the files service of the pool.
//!
//! The JS half sends only primitive values in an object with no prototype (`web/files.js`). This half reads each field
//! again and trusts none: an id is a ULID before it reaches the service (so no id is a path, SQL text or a MAC input of
//! the app), the end of a signed URL is computed here from a count of minutes that is checked (1 to 7 days) with checked
//! arithmetic, and the size limit is the one of the service, on the bytes that it counts. No name, type or byte of a file
//! goes into a log line.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ::bytes::Bytes;
use ferrobase_data::files::{BlobStream, FileRecord, Files, PutError, PutFile, check_claim};
use ferrobase_data::{DbError, is_ulid};
use serde_json::{Value, json};

use crate::side::{
    Incoming, OUTGOING_CHUNKS, OutgoingBody, Permits, SideContext, SideKind, StreamError, Taken, error_message, unavailable_here,
};

/// The most minutes of a signed URL: 7 days.
const MAX_URL_MINUTES: i64 = 7 * 24 * 60;

/// The chunks that the task of a file that the JS reads holds that the JS did not read yet.
const FILE_CHUNKS: usize = 4;

/// The name of a file that came with no name.
const DEFAULT_NAME: &str = "file";

/// The thumbnail service of `files.get` with `thumb`: the binary gives it to the pool (`Pool::attach_thumbs`).
pub trait AppThumbs: Send + Sync {
    /// The thumbnail of `record` in the size `size` (`<w>x<h>`): made now if no request made it before. It checks no
    /// access; it checks the size against the field that holds the file.
    fn thumb(&self, files: Arc<Files>, record: FileRecord, size: String) -> AppThumbFuture;
}

/// The future of [`AppThumbs::thumb`].
pub type AppThumbFuture = Pin<Box<dyn Future<Output = Result<AppThumb, AppThumbRefusal>> + Send + 'static>>;

/// A stored thumbnail: the hash and the length of its blob.
pub struct AppThumb {
    /// The hash of the blob in the file store.
    pub hash: String,
    /// The length of the blob in bytes.
    pub size: u64,
}

/// Why there is no thumbnail: the code and the message of the error that server code gets.
pub struct AppThumbRefusal {
    /// The code of the `FerrobaseError`.
    pub code: &'static str,
    /// The message of the `FerrobaseError`: no byte and no name of a file.
    pub message: String,
}

/// A request that passed the checks that need no disk: the work that answers it.
pub(crate) type Work = Pin<Box<dyn Future<Output = String> + Send>>;

/// The answer of a `files.*` request when no files service is attached to the pool.
pub(crate) fn unavailable() -> String {
    unavailable_here("files need a server with a data directory".to_string())
}

fn invalid(message: &str) -> String {
    error_message("invalid_request", message)
}

fn refusal(error: &DbError) -> String {
    error_message(error.code, &error.message)
}

/// Checks the request `text` of `kind` and gives the work that answers it, or the answer of a refusal.
pub(crate) fn prepare(kind: SideKind, text: &str, bytes: Option<Bytes>, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let Some(files) = context.files.clone() else { return Err(unavailable()) };
    let Some(json) = ferrobase_json::from_str::<Value>(text).ok().filter(Value::is_object) else {
        return Err(invalid("a files request is a JSON object"));
    };
    match kind {
        SideKind::FilesPut => put(files, &json, bytes, context, taken),
        SideKind::FilesGet => get(files, &json, context, taken),
        SideKind::FilesUrl => url(files, &json),
        SideKind::FilesDelete => delete(files, &json),
        _ => Err(invalid("the request is not a files request")),
    }
}

/// The id of a file in the request: a ULID, nothing else. This is the one check that stands between a value of the app and
/// the table of files, and the signature of a URL.
fn id_field(json: &Value) -> Result<String, String> {
    match json.get("id").and_then(Value::as_str) {
        Some(id) if is_ulid(id) => Ok(id.to_string()),
        _ => Err(invalid("the id of a file is a ULID")),
    }
}

/// The text field `field`: `None` when it is absent or null; a refusal for any other value.
fn optional_text(json: &Value, field: &str) -> Result<Option<String>, String> {
    match json.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid(&format!("{field} is a text"))),
    }
}

/// Runs the blocking work `work` on the files service off the thread of the call.
async fn blocking<T: Send + 'static>(
    files: &Arc<Files>,
    work: impl FnOnce(&Files) -> Result<T, DbError> + Send + 'static,
) -> Result<T, DbError> {
    let files = files.clone();
    match ferrobase_log::spawn_blocking(move || work(&files)).await {
        Ok(result) => result,
        Err(_) => Err(DbError { code: "storage", message: "a file task failed".to_string(), field: None, reason: None }),
    }
}

/// The file as the JS gets it: no hash, no owner, no place.
fn file_json(record: &FileRecord) -> Value {
    json!({ "id": record.id, "size": record.size, "type": record.file_type, "name": record.name, "createdAt": record.created_at })
}

/// Where the bytes of an upload come from.
enum Source {
    Empty,
    Bytes(Bytes),
    Stream(OutgoingBody),
}

/// `{ op: 'files.put', h, name, type, body }`: `body` is `"none"`, `"bytes"` (the bytes go with the request) or the id of
/// a stream of the call that the JS writes. The answer is `{ file }`.
fn put(files: Arc<Files>, json: &Value, bytes: Option<Bytes>, context: &SideContext, taken: Taken) -> Result<Work, String> {
    // The body stream is taken first: a request that a later check refuses drops it, and does not leave it in the table.
    let source = match json.get("body") {
        Some(Value::String(kind)) if kind == "none" => Source::Empty,
        Some(Value::String(kind)) if kind == "bytes" => Source::Bytes(bytes.unwrap_or_default()),
        Some(Value::Number(id)) => match id.as_u64().and_then(|id| context.streams.take_body(id)) {
            Some(body) => Source::Stream(body),
            None => return Err(invalid("the upload has no valid body stream")),
        },
        _ => return Err(invalid("the upload has no valid body")),
    };
    let name = optional_text(json, "name")?.unwrap_or_else(|| DEFAULT_NAME.to_string());
    let claimed = optional_text(json, "type")?;
    if let Some(claim) = &claimed {
        check_claim(claim).map_err(|message| invalid(&message))?;
    }
    // Server code is not a user, so the count of one user does not apply; the count of the process does, as for the
    // upload route, and so does the count of the call. Both are held until the put ends or its call does.
    let call = call_permit(taken)?;
    let slot = files.upload_slot().ok_or_else(no_upload_slot)?;
    Ok(Box::pin(async move {
        let _held = (call, slot);
        let put = PutFile { owner: None, name: &name, claimed_type: claimed.as_deref() };
        let result = match source {
            Source::Empty => files.put(put, closed_channel(None)).await,
            Source::Bytes(bytes) => files.put(put, closed_channel(Some(bytes))).await,
            Source::Stream(body) => upload_stream(&files, put, body).await,
        };
        put_answer(result)
    }))
}

/// A body that holds at most one chunk and is ended.
fn closed_channel(chunk: Option<Bytes>) -> tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>> {
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    if let Some(chunk) = chunk.filter(|chunk| !chunk.is_empty()) {
        // A new channel of one place takes one chunk, so this cannot fail; a failure would be an empty body.
        let _ = sender.try_send(Ok(chunk));
    }
    receiver
}

/// An upload whose body is a stream of the call. The body is passed on as it comes, and a body that was cut passes its
/// `Err`, so that the service never takes a cut body as a complete one.
async fn upload_stream(files: &Files, put: PutFile<'_>, mut body: OutgoingBody) -> Result<FileRecord, PutError> {
    let (sender, receiver) = tokio::sync::mpsc::channel(OUTGOING_CHUNKS);
    let upload = files.put(put, receiver);
    tokio::pin!(upload);
    let feed = async move {
        while let Some(item) = body.next().await {
            let cut = item.is_err();
            if sender.send(item).await.is_err() || cut {
                break;
            }
        }
    };
    tokio::pin!(feed);
    let mut feeding = true;
    loop {
        tokio::select! {
            result = &mut upload => return result,
            () = &mut feed, if feeding => feeding = false,
        }
    }
}

fn no_upload_slot() -> String {
    error_message("limit_exceeded", "too many uploads are running in this server: try the upload again when one ends")
}

/// The store of the output of `convert.file` with `store`: `bytes` as `files.put` of bytes stores them, with its upload
/// slot, limits and checks. The slot is taken here, after the conversion: a conversion can take minutes, and an upload
/// must not wait for it. The call already holds the permit of the conversion. The answer is `{ file, warnings }`.
pub(crate) async fn store_output(files: &Files, name: Option<&str>, bytes: Bytes, warnings: Value) -> String {
    let Some(_slot) = files.upload_slot() else { return no_upload_slot() };
    let put = PutFile { owner: None, name: name.unwrap_or(DEFAULT_NAME), claimed_type: None };
    match files.put(put, closed_channel(Some(bytes))).await {
        Ok(record) => json!({ "file": file_json(&record), "warnings": warnings }).to_string(),
        Err(error) => put_refusal(error),
    }
}

fn put_answer(result: Result<FileRecord, PutError>) -> String {
    match result {
        Ok(record) => json!({ "file": file_json(&record) }).to_string(),
        Err(error) => put_refusal(error),
    }
}

fn put_refusal(error: PutError) -> String {
    match error {
        PutError::TooLarge { limit } => error_message("too_large", &format!("a file is at most {limit} bytes")),
        PutError::Cut => error_message("upload_cut", "the upload was cut: its body did not end"),
        PutError::Invalid(message) => invalid(&message),
        PutError::NoSpace => error_message("no_space", "the file store has no space left"),
        PutError::ReadOnly => error_message("read_only", "the app is read-only now; send the upload again later"),
        PutError::Storage(message) => {
            // The text names a kind of failure only, never a name or a path.
            tracing::warn!(event = "files_put_failed", detail = %message, "an upload of server code failed");
            error_message("storage", &message)
        }
    }
}

/// The permit of one open file of a call. A call keeps at most as many bodies open as it may keep fetches: the permit is
/// one of the same set, and it is freed when the body ends or the call does.
fn call_permit(taken: Taken) -> Result<tokio::sync::OwnedSemaphorePermit, String> {
    taken.ok_or_else(|| {
        error_message(
            "limit_exceeded",
            "a call has too many files and fetches open: read each body to its end or cancel it before the next one",
        )
    })
}

/// The thumbnail that a `files.get` asks for: the service of the pool and the size.
type Asked = Option<(Arc<dyn AppThumbs>, String)>;

/// The form `^[0-9]{1,4}x[0-9]{1,4}$` of a thumbnail size.
fn is_thumb_size(text: &str) -> bool {
    let is_number = |part: &str| (1..=4).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit());
    text.split_once('x').is_some_and(|(width, height)| is_number(width) && is_number(height))
}

/// The `thumb` of the request: `None` for the file itself. The JS half checks the form too; the check here is for the
/// service, which gets no other text. The service checks the size against the field of the file.
fn asked_thumb(json: &Value, thumbs: Option<&Arc<dyn AppThumbs>>) -> Result<Asked, String> {
    let Some(size) = optional_text(json, "thumb")? else { return Ok(None) };
    if !is_thumb_size(&size) {
        return Err(invalid("thumb must be a size such as '200x200'"));
    }
    match thumbs {
        Some(thumbs) => Ok(Some((thumbs.clone(), size))),
        None => Err(unavailable()),
    }
}

/// `{ op: 'files.get', h, id, thumb }`: the answer is `{ file, stream }` with `stream` the id of a stream that the JS
/// reads. With a `thumb`, the stream and `file.type` and `file.size` are those of the thumbnail.
fn get(files: Arc<Files>, json: &Value, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let id = id_field(json)?;
    let asked = asked_thumb(json, context.thumbs.as_ref())?;
    let permit = call_permit(taken)?;
    let streams = context.streams.clone();
    Ok(Box::pin(async move {
        let record = match blocking(&files, move |files| files.get(&id)).await {
            Ok(Some(record)) => record,
            Ok(None) => return error_message("not_found", "no file has this id"),
            Err(error) => return refusal(&error),
        };
        let mut file = file_json(&record);
        let (hash, size) = match asked {
            None => (record.hash.clone(), record.size),
            Some((thumbs, size)) => match thumbs.thumb(files.clone(), record, size).await {
                Ok(thumb) => {
                    file["type"] = json!("image/webp");
                    file["size"] = json!(thumb.size);
                    (thumb.hash, thumb.size)
                }
                Err(refusal) => return error_message(refusal.code, &refusal.message),
            },
        };
        let blob = match files.store().open(&hash, None).await {
            Ok(blob) => blob,
            Err(error) => {
                tracing::warn!(event = "files_get_failed", kind = ?error.kind(), "the blob of a file cannot be opened");
                return error_message("storage", "the file store failed");
            }
        };
        let stream = streams.add_incoming(pump(blob, size, Permits::new(vec![permit])).await);
        json!({ "file": file, "stream": stream }).to_string()
    }))
}

/// The bytes of a file as a stream of the call. A task reads the blob and keeps the permit until the body ends (the
/// permit is freed before the stream shows its end) or the stream is dropped (a cancel, the end of the call).
///
/// The stream comes back when the task has read the whole blob and freed the permit, or when the buffer is full and the
/// task waits for the JS. So a file that the buffer holds whole has freed its permit before the answer of `files.get`
/// goes to the JS, and the next request of the call finds it free, in any order of the threads.
async fn pump(mut blob: BlobStream, size: u64, permits: Arc<Permits>) -> Incoming {
    let (sender, chunks) = tokio::sync::mpsc::channel(FILE_CHUNKS);
    let held = permits.clone();
    // The drop of `ready` without a send (the end of the blob, after the release) also ends the wait below.
    let (ready, waited) = tokio::sync::oneshot::channel::<()>();
    let task = ferrobase_log::spawn(async move {
        let mut ready = Some(ready);
        let mut sent = 0_u64;
        let failure = loop {
            match blob.next_chunk().await {
                Ok(Some(chunk)) => {
                    sent = sent.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
                    let chunk = match sender.try_send(Ok(chunk)) {
                        Ok(()) => continue,
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break None,
                        Err(tokio::sync::mpsc::error::TrySendError::Full(chunk)) => chunk,
                    };
                    // The buffer is full: the rest waits for the JS, which gets its answer now.
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(());
                    }
                    if sender.send(chunk).await.is_err() {
                        break None;
                    }
                }
                // A blob that ends before the size of its row is damaged: the end must not look like a whole file.
                Ok(None) if sent < size => break Some(StreamError::Cut),
                Ok(None) => break None,
                Err(_) => break Some(StreamError::Cut),
            }
        };
        held.release();
        drop(ready);
        if let Some(failure) = failure {
            let _ = sender.send(Err(failure)).await;
        }
    });
    let incoming = Incoming::new(chunks, size).pumped_by(task.abort_handle(), permits);
    // An error is a task that ended (or was aborted) without a send: the permit is free either way.
    let _ = waited.await;
    incoming
}

/// `{ op: 'files.url', h, id, minutes }`: `minutes` is null or an integer from 1 to 10 080 (7 days). A file that a public
/// field holds has a URL with no end (a signature would protect nothing); each other file has a signed URL that ends in
/// `minutes` (by default the life of URLs of the service). The answer is `{ url }`.
fn url(files: Arc<Files>, json: &Value) -> Result<Work, String> {
    let id = id_field(json)?;
    let minutes = match json.get("minutes") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_i64().filter(|minutes| (1..=MAX_URL_MINUTES).contains(minutes)) {
            Some(minutes) => Some(minutes),
            None => return Err(invalid(&format!("minutes is an integer from 1 to {MAX_URL_MINUTES} (7 days)"))),
        },
    };
    Ok(Box::pin(async move {
        let record = match blocking(&files, {
            let id = id.clone();
            move |files| files.get(&id)
        })
        .await
        {
            Ok(Some(record)) => record,
            Ok(None) => return error_message("not_found", "no file has this id"),
            Err(error) => return refusal(&error),
        };
        let made = if record.is_public_and_held() {
            files.url(&id, None)
        } else {
            match url_end(&files, minutes) {
                Some(end) => files.url(&id, Some(end)),
                None => return invalid("the end of the URL is out of range"),
            }
        };
        match made {
            Ok(url) => json!({ "url": url }).to_string(),
            Err(error) => refusal(&error),
        }
    }))
}

/// The end of a signed URL in milliseconds: now plus `minutes` (by default the life of URLs of the service). `None` when
/// the minutes are not 1 to 7 days or the sum does not fit. The start of the server refuses a `files.urlMinutes` over 7
/// days, so the default is in range there; this check is the last one before a signature.
fn url_end(files: &Files, minutes: Option<i64>) -> Option<i64> {
    let default = i64::try_from(files.limits().url_life.as_secs() / 60).ok();
    let minutes = minutes.or(default).filter(|minutes| (1..=MAX_URL_MINUTES).contains(minutes))?;
    files.now_ms().checked_add(minutes.checked_mul(60_000)?)
}

/// `{ op: 'files.delete', h, id }`: the answer is `{ deleted: true }`; `not_found` for no file and `conflict` for a file
/// that a record holds.
fn delete(files: Arc<Files>, json: &Value) -> Result<Work, String> {
    let id = id_field(json)?;
    Ok(Box::pin(async move {
        match blocking(&files, move |files| files.delete_unattached(&id)).await {
            Ok(()) => r#"{"deleted":true}"#.to_string(),
            Err(error) => refusal(&error),
        }
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ::bytes::Bytes;
    use ferrobase_data::files::BlobStream;
    use tokio::sync::Semaphore;

    use super::{FILE_CHUNKS, asked_thumb, pump};
    use crate::side::Permits;

    /// A side request with a text that is not a size is refused here, before any service gets it. With no service
    /// attached, a size of the right form is `unavailable_here`.
    ///
    /// Mutation: no check of the form → each bad text answers `unavailable_here`.
    #[test]
    fn a_thumb_that_is_no_size_is_an_invalid_request() {
        let code_of = |thumb: &str| asked_thumb(&serde_json::json!({ "thumb": thumb }), None).map(|_| ()).err().unwrap_or_default();
        for bad in ["big", "20x", "x20", "20x20x20", "12345x1", "20X20", " 20x20", "-1x2", ""] {
            assert!(code_of(bad).contains("invalid_request"), "{bad:?}: {}", code_of(bad));
        }
        assert!(code_of("9999x0").contains("unavailable_here"), "{}", code_of("9999x0"));
    }

    /// A whole blob of `chunks` chunks of 10 bytes, and its size.
    fn blob(chunks: usize) -> (BlobStream, u64) {
        let (sender, receiver) = tokio::sync::mpsc::channel(chunks.max(1));
        for _ in 0..chunks {
            if sender.try_send(Ok(Bytes::from_static(b"0123456789"))).is_err() {
                panic!("the channel of the test blob has room for each chunk");
            }
        }
        (BlobStream::from_chunks(receiver, None), u64::try_from(chunks * 10).unwrap_or(u64::MAX))
    }

    /// The permit of a file that the buffer of its stream holds whole is free when the answer of `files.get` goes to the
    /// JS, so the next request of the call finds it free in any order of the threads. On a runtime of one thread, the
    /// task that `pump` spawns runs only when the code waits, and the test does not wait after `pump`.
    ///
    /// Mutation: the answer does not wait for the task (the task frees the permit later) → the permit is taken.
    #[tokio::test(flavor = "current_thread")]
    async fn a_file_that_the_buffer_holds_whole_frees_its_permit_before_the_answer() {
        let permits = Arc::new(Semaphore::new(1));
        let Ok(permit) = permits.clone().try_acquire_owned() else { panic!("the one permit is free") };
        let (blob, size) = blob(FILE_CHUNKS);
        let incoming = pump(blob, size, Permits::new(vec![permit])).await;
        assert_eq!(permits.available_permits(), 1, "the permit of a file read whole is free at the answer");
        drop(incoming);
    }

    /// The twin: a file larger than the buffer keeps its permit at the answer (the task waits for the JS), and the answer
    /// does not wait for the JS.
    ///
    /// Mutation: the answer waits for the end of the blob → the test hangs (nothing reads the stream).
    #[tokio::test(flavor = "current_thread")]
    async fn a_file_larger_than_the_buffer_keeps_its_permit_at_the_answer() {
        let permits = Arc::new(Semaphore::new(1));
        let Ok(permit) = permits.clone().try_acquire_owned() else { panic!("the one permit is free") };
        let (blob, size) = blob(FILE_CHUNKS + 2);
        let incoming = pump(blob, size, Permits::new(vec![permit])).await;
        assert_eq!(permits.available_permits(), 0, "the permit of a file that is not read whole is taken at the answer");
        drop(incoming);
        assert_eq!(permits.available_permits(), 1, "the drop of the stream frees the permit");
    }
}
