//! The compressors of `CompressionStream` (G65): one table for each runtime, keyed by a handle number. A compression
//! runs on the JS thread, one piece of at most [`CHUNK_BYTES`] for each call of the native, so that one native call is
//! short (a native cannot be interrupted) and the limits of the turn and of the call apply between pieces.
//!
//! The state of a compressor is outside the memory limit of QuickJS, so [`MAX_COMPRESSORS`] bounds it. A compressor is
//! of the call that opened it: another call cannot use it, and it is freed at the end of that call.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use flate2::{Compress, Compression, FlushCompress, Status};

use crate::side::CHUNK_BYTES;

/// The most compressors that one call has open.
pub(crate) const MAX_COMPRESSORS: usize = 16;

/// About the memory of the zlib state of one compressor: what it counts in the bytes that Rust holds for its call.
pub(crate) const COMPRESSOR_BYTES: usize = 300 * 1024;

/// The room that the output gets for each step of zlib.
const OUTPUT_STEP: usize = 32 * 1024;

/// What the tests read of the compressors of all runtimes of one start of the server.
#[derive(Debug, Default)]
pub(crate) struct CompressorCounts {
    open: AtomicUsize,
    pieces: AtomicUsize,
}

impl CompressorCounts {
    /// (the compressors that are open now, the pieces that were compressed)
    #[cfg(feature = "test-support")]
    pub(crate) fn read(&self) -> (usize, usize) {
        (self.open.load(Ordering::SeqCst), self.pieces.load(Ordering::SeqCst))
    }
}

/// Why the table refuses an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The format is not one of `deflate-raw`, `deflate` and `gzip`.
    Format,
    /// The call has [`MAX_COMPRESSORS`] open.
    Limit,
    /// No compressor of this call has the handle.
    Handle,
    /// The piece is larger than [`CHUNK_BYTES`].
    Size,
    /// zlib did not take the piece; the compressor is freed.
    Stream,
}

impl Refusal {
    /// The word that the JS half reads.
    pub(crate) fn code(self) -> &'static str {
        match self {
            Refusal::Format => "format",
            Refusal::Limit => "limit",
            Refusal::Handle => "handle",
            Refusal::Size => "size",
            Refusal::Stream => "stream",
        }
    }
}

struct Open {
    call: u64,
    stream: Compress,
    counts: Arc<CompressorCounts>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.counts.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The open compressors of one runtime.
#[derive(Default)]
pub(crate) struct Compressors {
    /// The handle given last: a handle is never given again.
    last: u32,
    open: HashMap<u32, Open>,
}

impl Compressors {
    /// The compressors that are open.
    pub(crate) fn len(&self) -> usize {
        self.open.len()
    }

    /// Opens a compressor of `format` (level 6) for the call `call`, and gives its handle.
    pub(crate) fn open(&mut self, call: u64, format: &str, counts: &Arc<CompressorCounts>) -> Result<u32, Refusal> {
        let level = Compression::default();
        if !matches!(format, "deflate-raw" | "deflate" | "gzip") {
            return Err(Refusal::Format);
        }
        if self.open.values().filter(|open| open.call == call).count() >= MAX_COMPRESSORS {
            return Err(Refusal::Limit);
        }
        let handle = self.last.checked_add(1).ok_or(Refusal::Limit)?;
        let stream = match format {
            "deflate-raw" => Compress::new(level, false),
            "deflate" => Compress::new(level, true),
            _ => Compress::new_gzip(level, 15),
        };
        self.last = handle;
        counts.open.fetch_add(1, Ordering::SeqCst);
        self.open.insert(handle, Open { call, stream, counts: counts.clone() });
        Ok(handle)
    }

    /// Compresses `input` and gives the output that is ready, which can be empty. With `finish` it gives all the rest
    /// and frees the compressor.
    pub(crate) fn push(&mut self, call: u64, handle: u32, input: &[u8], finish: bool) -> Result<Vec<u8>, Refusal> {
        if input.len() > CHUNK_BYTES {
            return Err(Refusal::Size);
        }
        let open = self.open.get_mut(&handle).filter(|open| open.call == call).ok_or(Refusal::Handle)?;
        open.counts.pieces.fetch_add(1, Ordering::SeqCst);
        let output = run(&mut open.stream, input, finish);
        if finish || output.is_err() {
            self.open.remove(&handle);
        }
        output
    }

    /// Frees the compressor `handle` of the call `call`; false when the call has none of that handle.
    pub(crate) fn release(&mut self, call: u64, handle: u32) -> bool {
        let own = self.open.get(&handle).is_some_and(|open| open.call == call);
        if own {
            self.open.remove(&handle);
        }
        own
    }

    /// Frees each compressor of the call `call`, at its end.
    pub(crate) fn end_call(&mut self, call: u64) {
        self.open.retain(|_, open| open.call != call);
    }
}

/// Takes all of `input` into `stream`, and at `finish` ends the compressed stream. Each step of the loop takes input or
/// gives output; a step that does neither ends it with an error.
fn run(stream: &mut Compress, input: &[u8], finish: bool) -> Result<Vec<u8>, Refusal> {
    let flush = if finish { FlushCompress::Finish } else { FlushCompress::None };
    let start = stream.total_in();
    let mut output = Vec::new();
    loop {
        output.reserve(OUTPUT_STEP);
        let taken = usize::try_from(stream.total_in() - start).map_err(|_| Refusal::Stream)?;
        let rest = input.get(taken..).ok_or(Refusal::Stream)?;
        let before = (stream.total_in(), stream.total_out());
        let status = stream.compress_vec(rest, &mut output, flush).map_err(|_| Refusal::Stream)?;
        let all_taken = stream.total_in() - start == input.len() as u64;
        // With room left in the output, zlib holds nothing that it can give now.
        let done = if finish { status == Status::StreamEnd } else { all_taken && output.len() < output.capacity() };
        if done {
            return Ok(output);
        }
        if before == (stream.total_in(), stream.total_out()) {
            return Err(Refusal::Stream);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::sync::Arc;

    use super::{CompressorCounts, Compressors, MAX_COMPRESSORS, Refusal};
    use crate::side::CHUNK_BYTES;

    /// Bytes that compress badly, so that one piece gives more output than one step has room for.
    fn noise(length: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect()
    }

    #[test]
    fn the_pieces_of_a_gzip_stream_inflate_to_the_input() {
        let (mut table, counts) = (Compressors::default(), Arc::new(CompressorCounts::default()));
        let handle = table.open(1, "gzip", &counts).unwrap();
        let input = noise(3 * CHUNK_BYTES);
        let mut output = Vec::new();
        for piece in input.chunks(CHUNK_BYTES) {
            output.extend(table.push(1, handle, piece, false).unwrap());
        }
        output.extend(table.push(1, handle, &[], true).unwrap());
        let mut inflated = Vec::new();
        flate2::read::GzDecoder::new(output.as_slice()).read_to_end(&mut inflated).unwrap();
        assert!(inflated == input, "the inflated bytes are the input");
        assert_eq!(table.len(), 0);
        assert_eq!(table.push(1, handle, &[], false), Err(Refusal::Handle), "a finished handle");
    }

    #[test]
    fn a_compressor_is_of_one_call() {
        let (mut table, counts) = (Compressors::default(), Arc::new(CompressorCounts::default()));
        let handle = table.open(1, "deflate", &counts).unwrap();
        assert_eq!(table.push(2, handle, b"x", false), Err(Refusal::Handle));
        assert!(!table.release(2, handle));
        table.end_call(2);
        assert_eq!(table.len(), 1);
        table.end_call(1);
        assert_eq!(table.len(), 0);
    }

    #[test]
    fn a_call_has_a_bounded_number_of_compressors_and_a_bounded_piece() {
        let (mut table, counts) = (Compressors::default(), Arc::new(CompressorCounts::default()));
        let handles: Vec<u32> = (0..MAX_COMPRESSORS).map(|_| table.open(1, "deflate-raw", &counts).unwrap()).collect();
        assert_eq!(table.open(1, "gzip", &counts), Err(Refusal::Limit));
        assert!(table.open(2, "gzip", &counts).is_ok(), "another call has its own count");
        assert!(table.release(1, handles[0]));
        assert!(table.open(1, "gzip", &counts).is_ok());
        assert_eq!(table.open(1, "br", &counts), Err(Refusal::Format));
        assert_eq!(table.push(1, handles[1], &vec![0; CHUNK_BYTES + 1], false), Err(Refusal::Size));
    }
}
