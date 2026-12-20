//! The frames of the worker pipe: an 8-byte big-endian length, then that many bytes. A reader refuses a length over
//! its limit before it allocates.
use std::io::{Read, Write};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The longest JSON header frame.
pub const MAX_HEADER_BYTES: u64 = 64 * 1024;
/// The longest data frame of a request.
pub const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
/// The longest data frame of an answer.
pub const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;

/// The failure of a frame read or write.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The pipe failed.
    #[error("pipe error: {0}")]
    Io(#[from] std::io::Error),
    /// The length of the frame is over the limit.
    #[error("frame of {length} bytes is over the limit of {limit} bytes")]
    TooLong {
        /// The length that the frame gave.
        length: u64,
        /// The limit of the reader.
        limit: u64,
    },
    /// The input ended inside a frame.
    #[error("the pipe closed inside a frame")]
    Closed,
}

/// Write one frame.
///
/// # Errors
/// [`FrameError::Io`] when the pipe fails.
pub fn write_frame(out: &mut impl Write, bytes: &[u8]) -> Result<(), FrameError> {
    out.write_all(&(bytes.len() as u64).to_be_bytes())?;
    out.write_all(bytes)?;
    Ok(())
}

/// Read one frame of at most `limit` bytes.
///
/// # Errors
/// [`FrameError::TooLong`] when the length is over `limit` (nothing is allocated), [`FrameError::Closed`] when the
/// input ends inside the frame, [`FrameError::Io`] when the pipe fails.
pub fn read_frame(input: &mut impl Read, limit: u64) -> Result<Vec<u8>, FrameError> {
    let mut length = [0u8; 8];
    input.read_exact(&mut length).map_err(closed_on_eof)?;
    let length = checked_length(length, limit)?;
    // `take` + `read_to_end` grows the buffer as bytes arrive, so a peer that claims a long frame and sends little
    // does not make us allocate the claim.
    let mut bytes = Vec::new();
    input.take(length).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != length {
        return Err(FrameError::Closed);
    }
    Ok(bytes)
}

fn closed_on_eof(err: std::io::Error) -> FrameError {
    if err.kind() == std::io::ErrorKind::UnexpectedEof { FrameError::Closed } else { FrameError::Io(err) }
}

fn checked_length(raw: [u8; 8], limit: u64) -> Result<u64, FrameError> {
    let length = u64::from_be_bytes(raw);
    if length > limit {
        return Err(FrameError::TooLong { length, limit });
    }
    Ok(length)
}

/// Write one frame to an async pipe.
///
/// # Errors
/// [`FrameError::Io`] when the pipe fails.
pub async fn write_frame_async(out: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> Result<(), FrameError> {
    out.write_all(&(bytes.len() as u64).to_be_bytes()).await?;
    out.write_all(bytes).await?;
    Ok(())
}

/// Read one frame of at most `limit` bytes from an async pipe.
///
/// # Errors
/// As [`read_frame`].
pub async fn read_frame_async(input: &mut (impl AsyncRead + Unpin), limit: u64) -> Result<Vec<u8>, FrameError> {
    let mut length = [0u8; 8];
    input.read_exact(&mut length).await.map_err(closed_on_eof)?;
    let length = checked_length(length, limit)?;
    let mut bytes = Vec::new();
    input.take(length).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 != length {
        return Err(FrameError::Closed);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        write_frame(&mut out, bytes).unwrap();
        out
    }

    // F1
    #[test]
    fn a_frame_round_trips() {
        for len in [0usize, 1, 70_000] {
            let bytes: Vec<u8> = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
            let wire = framed(&bytes);
            assert_eq!(wire.len(), 8 + len);
            assert_eq!(wire[..8], (len as u64).to_be_bytes());
            assert_eq!(read_frame(&mut wire.as_slice(), MAX_INPUT_BYTES).unwrap(), bytes);
        }
    }

    #[tokio::test]
    async fn an_async_frame_round_trips() {
        for len in [0usize, 1, 70_000] {
            let bytes: Vec<u8> = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
            let mut wire = Vec::new();
            write_frame_async(&mut wire, &bytes).await.unwrap();
            assert_eq!(wire, framed(&bytes));
            let got = read_frame_async(&mut wire.as_slice(), MAX_INPUT_BYTES).await.unwrap();
            assert_eq!(got, bytes);
        }
    }

    /// Gives the length `u64::MAX`, then panics when it is read again.
    struct LengthThenPanic(bool);

    impl Read for LengthThenPanic {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            assert!(!self.0, "the reader read after the length");
            self.0 = true;
            buf[..8].copy_from_slice(&u64::MAX.to_be_bytes());
            Ok(8)
        }
    }

    // F2
    #[test]
    fn a_long_length_is_refused_before_reading() {
        let err = read_frame(&mut LengthThenPanic(false), MAX_INPUT_BYTES).unwrap_err();
        assert!(matches!(err, FrameError::TooLong { length: u64::MAX, limit: MAX_INPUT_BYTES }));
    }

    #[test]
    fn a_length_at_the_limit_passes() {
        let wire = framed(&[7; 10]);
        assert_eq!(read_frame(&mut wire.as_slice(), 10).unwrap(), vec![7; 10]);
        let err = read_frame(&mut wire.as_slice(), 9).unwrap_err();
        assert!(matches!(err, FrameError::TooLong { length: 10, limit: 9 }));
    }

    #[tokio::test]
    async fn an_async_long_length_is_refused() {
        let wire = u64::MAX.to_be_bytes();
        let err = read_frame_async(&mut wire.as_slice(), MAX_INPUT_BYTES).await.unwrap_err();
        assert!(matches!(err, FrameError::TooLong { length: u64::MAX, .. }));
    }

    // F3
    #[test]
    fn a_short_frame_is_closed() {
        let wire = framed(&[1, 2, 3, 4]);
        let cut = &wire[..wire.len() - 1];
        assert!(matches!(read_frame(&mut &cut[..], MAX_INPUT_BYTES), Err(FrameError::Closed)));
        let cut_length = &wire[..5];
        assert!(matches!(read_frame(&mut &cut_length[..], MAX_INPUT_BYTES), Err(FrameError::Closed)));
        assert!(matches!(read_frame(&mut &[][..], MAX_INPUT_BYTES), Err(FrameError::Closed)));
    }

    #[tokio::test]
    async fn an_async_short_frame_is_closed() {
        let wire = framed(&[1, 2, 3, 4]);
        let cut = &wire[..wire.len() - 1];
        let err = read_frame_async(&mut &cut[..], MAX_INPUT_BYTES).await.unwrap_err();
        assert!(matches!(err, FrameError::Closed));
        // A cut inside the 8-byte length.
        let cut_length = &wire[..5];
        let err = read_frame_async(&mut &cut_length[..], MAX_INPUT_BYTES).await.unwrap_err();
        assert!(matches!(err, FrameError::Closed), "{err:?}");
        let err = read_frame_async(&mut &[][..], MAX_INPUT_BYTES).await.unwrap_err();
        assert!(matches!(err, FrameError::Closed));
    }
}
