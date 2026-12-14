//! A walk over the marker segments of a JPEG file, for two things that the decoder of `image` does not give:
//! whether the file is whole, and the facts of its frame header (for the memory estimate).

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

/// What the walk found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JpegScan {
    /// True when an end-of-image marker follows at least one scan, at the level of the marker segments. Bytes after
    /// that first end-of-image marker (a trailer, for example the video of a motion photo) are not read.
    pub complete: bool,
    /// The first frame header, if the walk reached it.
    pub frame: Option<JpegFrame>,
}

/// The facts of the frame header (`SOFn`) that the memory estimate needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JpegFrame {
    /// True for a progressive frame (`SOF2`, `SOF6`, `SOF10`, `SOF14`).
    pub progressive: bool,
    /// The sampling of each component: `(horizontal, vertical)`, each 1 to 4.
    pub sampling: Vec<(u8, u8)>,
}

impl JpegFrame {
    /// The samples of all components for each pixel of the image, as `(numerator, denominator)`.
    pub fn samples_per_pixel(&self) -> (u64, u64) {
        let h_max = self.sampling.iter().map(|&(h, _)| u64::from(h)).max().unwrap_or(1).max(1);
        let v_max = self.sampling.iter().map(|&(_, v)| u64::from(v)).max().unwrap_or(1).max(1);
        let sum: u64 = self.sampling.iter().map(|&(h, v)| u64::from(h.max(1)) * u64::from(v.max(1))).sum();
        (sum, h_max * v_max)
    }
}

/// Walks the file from its start, then sets it back to its start.
///
/// # Errors
/// An I/O error of the read. A file that ends early or has a broken marker is not an error: `complete` is false.
pub fn scan(file: &mut File) -> std::io::Result<JpegScan> {
    file.seek(SeekFrom::Start(0))?;
    let result = walk(&mut BufReader::with_capacity(64 * 1024, &mut *file));
    file.seek(SeekFrom::Start(0))?;
    match result {
        Ok(scan) => Ok(scan),
        // The end of the file inside a segment: the file is cut.
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(JpegScan { complete: false, frame: None }),
        Err(error) => Err(error),
    }
}

fn read_u8<R: Read>(reader: &mut R) -> std::io::Result<u8> {
    let mut byte = [0u8; 1];
    reader.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn read_u16<R: Read>(reader: &mut R) -> std::io::Result<u16> {
    let mut bytes = [0u8; 2];
    reader.read_exact(&mut bytes)?;
    Ok(u16::from_be_bytes(bytes))
}

/// The next marker after the end of a segment or of the entropy data: its code, or `None` when the bytes are not a
/// marker. Fill bytes (`FF` repeated) are skipped.
fn next_marker<R: Read>(reader: &mut R) -> std::io::Result<Option<u8>> {
    if read_u8(reader)? != 0xFF {
        return Ok(None);
    }
    loop {
        match read_u8(reader)? {
            0xFF => {}
            code => return Ok(Some(code)),
        }
    }
}

/// Skips the entropy data of a scan: stops at the first marker that is not a stuffed `FF00` or a restart marker, and
/// gives its code.
fn skip_entropy<R: BufRead>(reader: &mut R) -> std::io::Result<u8> {
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        match buffer.iter().position(|&byte| byte == 0xFF) {
            None => {
                let length = buffer.len();
                reader.consume(length);
            }
            Some(at) => {
                reader.consume(at + 1);
                // `FF` fill bytes may repeat before the code.
                let code = loop {
                    match read_u8(reader)? {
                        0xFF => {}
                        code => break code,
                    }
                };
                if code != 0x00 && !(0xD0..=0xD7).contains(&code) {
                    return Ok(code);
                }
            }
        }
    }
}

fn skip<R: Read>(reader: &mut R, length: u64) -> std::io::Result<()> {
    let copied = std::io::copy(&mut reader.take(length), &mut std::io::sink())?;
    if copied == length { Ok(()) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) }
}

fn walk<R: BufRead>(reader: &mut R) -> std::io::Result<JpegScan> {
    let mut scan = JpegScan { complete: false, frame: None };
    if read_u16(reader)? != 0xFFD8 {
        return Ok(scan);
    }
    let mut scanned = false;
    let mut next = next_marker(reader)?;
    loop {
        let Some(code) = next else { return Ok(scan) };
        match code {
            0xD9 => {
                scan.complete = scanned;
                return Ok(scan);
            }
            // Markers with no segment.
            0x01 | 0xD0..=0xD8 => next = next_marker(reader)?,
            _ => {
                let length = u64::from(read_u16(reader)?);
                if length < 2 {
                    return Ok(scan);
                }
                let body = length - 2;
                let is_frame = matches!(code, 0xC0..=0xCF) && !matches!(code, 0xC4 | 0xC8 | 0xCC);
                if is_frame && scan.frame.is_none() {
                    scan.frame = Some(read_frame(reader, code, body)?);
                } else {
                    skip(reader, body)?;
                }
                if code == 0xDA {
                    scanned = true;
                    next = Some(skip_entropy(reader)?);
                } else {
                    next = next_marker(reader)?;
                }
            }
        }
    }
}

fn read_frame<R: Read>(reader: &mut R, code: u8, body: u64) -> std::io::Result<JpegFrame> {
    // Precision (1), height (2), width (2), count (1), then 3 bytes for each component.
    let _precision = read_u8(reader)?;
    let _height = read_u16(reader)?;
    let _width = read_u16(reader)?;
    let count = read_u8(reader)?;
    let mut sampling = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let _id = read_u8(reader)?;
        let packed = read_u8(reader)?;
        let _quantization = read_u8(reader)?;
        sampling.push((packed >> 4, packed & 0x0F));
    }
    let used = 6 + 3 * u64::from(count);
    skip(reader, body.saturating_sub(used))?;
    Ok(JpegFrame { progressive: matches!(code, 0xC2 | 0xC6 | 0xCA | 0xCE), sampling })
}
