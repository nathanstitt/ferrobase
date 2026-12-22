//! The decode of a part body in pieces (spec 10.3): the transfer encoding (base64, quoted-printable), then, for a text
//! part, its charset to UTF-8. Each decoder takes the chunks of the blob stream one at a time and holds back only the
//! bytes that the next chunk can complete, at most [`MAX_CARRY`] bytes, so the memory of a decode does not grow with the
//! size of the part.

use mail_parser::Encoding;
use mail_parser::decoders::charsets::Charset;

/// The most bytes that a decoder holds back while it waits for the end of a line. A longer line is decoded in pieces of
/// this size.
pub(crate) const MAX_CARRY: usize = 64 * 1024;

/// The transfer encoding of a part entry (`encoding`, lower case): `base64`, `quoted-printable`, else none.
fn encoding_of(name: Option<&str>) -> Encoding {
    match name.map(str::trim) {
        Some("base64") => Encoding::Base64,
        Some("quoted-printable") => Encoding::QuotedPrintable,
        _ => Encoding::None,
    }
}

/// True for a symbol of the base64 alphabet, and for the pad `=`.
fn is_base64_symbol(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=')
}

/// The decoder of a transfer encoding, in pieces.
#[derive(Debug)]
pub(crate) struct TransferDecoder {
    encoding: Encoding,
    /// The bytes that the next chunk completes: base64 symbols that are not yet a group of four, or the end of a line of
    /// quoted-printable.
    carry: Vec<u8>,
}

impl TransferDecoder {
    /// A decoder of the encoding `name` (the `encoding` of a part entry).
    pub(crate) fn new(name: Option<&str>) -> TransferDecoder {
        TransferDecoder { encoding: encoding_of(name), carry: Vec::new() }
    }

    /// Decodes `chunk`, appending the bytes that are complete to `out`.
    pub(crate) fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        match self.encoding {
            Encoding::None => out.extend_from_slice(chunk),
            Encoding::Base64 => {
                // Line ends and other bytes that are not symbols do not count: a group is four symbols.
                self.carry.extend(chunk.iter().copied().filter(|byte| is_base64_symbol(*byte)));
                let whole = self.carry.len() / 4 * 4;
                if whole > 0 {
                    let group: Vec<u8> = self.carry.drain(..whole).collect();
                    Encoding::Base64.decode_append(&group, out);
                }
            }
            Encoding::QuotedPrintable => {
                self.carry.extend_from_slice(chunk);
                let cut = match self.carry.iter().rposition(|byte| *byte == b'\n') {
                    Some(end) => end.saturating_add(1),
                    // A line with no end: decode it in pieces, but never between `=` and its two hex digits.
                    None if self.carry.len() >= MAX_CARRY => {
                        let tail = self.carry.len().saturating_sub(2);
                        self.carry.iter().skip(tail).position(|byte| *byte == b'=').map_or(self.carry.len(), |at| tail.saturating_add(at))
                    }
                    None => 0,
                };
                if cut > 0 {
                    let lines: Vec<u8> = self.carry.drain(..cut).collect();
                    Encoding::QuotedPrintable.decode_append(&lines, out);
                }
            }
        }
    }

    /// Decodes the bytes held back, at the end of the part.
    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) {
        if !self.carry.is_empty() {
            let rest = std::mem::take(&mut self.carry);
            self.encoding.decode_append(&rest, out);
        }
    }
}

/// The charset decoder of a text part, in pieces, to UTF-8. A byte sequence that is not valid in the charset becomes
/// U+FFFD. An unknown charset is read as UTF-8.
#[derive(Debug)]
pub(crate) struct TextDecoder {
    charset: Charset,
    /// The bytes that the next chunk completes.
    carry: Vec<u8>,
    /// True until the first bytes of a `UTF-16` part with a byte order mark were read.
    first: bool,
}

/// True for the UTF-16 charsets, whose code units are two bytes: a line end is not one byte there.
fn is_utf16(charset: Charset) -> bool {
    matches!(charset, Charset::Utf16 | Charset::Utf16Le | Charset::Utf16Be)
}

impl TextDecoder {
    /// A decoder of the charset `label` (the `charset` of a part entry); UTF-8 when it is `None` or unknown.
    pub(crate) fn new(label: Option<&str>) -> TextDecoder {
        let charset = label.and_then(|label| Charset::from_label(label.trim().as_bytes())).unwrap_or(Charset::Utf8);
        TextDecoder { charset, carry: Vec::new(), first: true }
    }

    /// Decodes `bytes`, appending the text that is complete to `out`.
    pub(crate) fn push(&mut self, bytes: &[u8], out: &mut String) {
        self.carry.extend_from_slice(bytes);
        if is_utf16(self.charset) {
            self.push_utf16(out);
            return;
        }
        // In UTF-8, UTF-7 and each charset that keeps ASCII, the byte 0x0A is a line end and never a part of another
        // character: the text up to the last line end is complete.
        let cut = match self.carry.iter().rposition(|byte| *byte == b'\n') {
            Some(end) => end.saturating_add(1),
            None if self.carry.len() >= MAX_CARRY => self.carry.len(),
            None => 0,
        };
        if cut > 0 {
            let lines: Vec<u8> = self.carry.drain(..cut).collect();
            self.charset.decode_append(&lines, out);
        }
    }

    /// The UTF-16 step of [`TextDecoder::push`]: the byte order mark of the first two bytes, then whole code units, with
    /// a last high surrogate held back for the next chunk.
    fn push_utf16(&mut self, out: &mut String) {
        if self.first {
            if self.carry.len() < 2 {
                return;
            }
            self.first = false;
            if self.charset == Charset::Utf16 {
                let (charset, mark) = match self.carry.get(..2) {
                    Some([0xFE, 0xFF]) => (Charset::Utf16Be, 2),
                    Some([0xFF, 0xFE]) => (Charset::Utf16Le, 2),
                    // With no mark, `Charset::Utf16` is little-endian.
                    _ => (Charset::Utf16Le, 0),
                };
                self.charset = charset;
                self.carry.drain(..mark);
            }
        }
        let mut cut = self.carry.len() / 2 * 2;
        let last = cut.checked_sub(2).and_then(|at| self.carry.get(at..cut));
        let high = match (self.charset, last) {
            (Charset::Utf16Be, Some([first, _])) | (Charset::Utf16Le, Some([_, first])) => (0xD8..=0xDB).contains(first),
            _ => false,
        };
        if high {
            cut = cut.saturating_sub(2);
        }
        if cut > 0 {
            let units: Vec<u8> = self.carry.drain(..cut).collect();
            self.charset.decode_append(&units, out);
        }
    }

    /// Decodes the bytes held back, at the end of the part.
    pub(crate) fn finish(&mut self, out: &mut String) {
        if self.first && self.charset == Charset::Utf16 {
            self.charset = Charset::Utf16Le;
        }
        if !self.carry.is_empty() {
            let rest = std::mem::take(&mut self.carry);
            self.charset.decode_append(&rest, out);
        }
    }
}

/// The decoders of one part: the transfer encoding, then the charset of a text part.
#[derive(Debug)]
pub(crate) struct PartDecoder {
    transfer: TransferDecoder,
    text: Option<TextDecoder>,
}

impl PartDecoder {
    /// The decoders of a part with the transfer encoding `encoding`; with `charset` `Some`, the text is changed to UTF-8
    /// (`Some(None)`: a text part with no charset, read as UTF-8).
    pub(crate) fn new(encoding: Option<&str>, charset: Option<Option<&str>>) -> PartDecoder {
        PartDecoder { transfer: TransferDecoder::new(encoding), text: charset.map(TextDecoder::new) }
    }

    /// The decoders of the bytes as they are (a raw blob, a cache file).
    pub(crate) fn identity() -> PartDecoder {
        PartDecoder::new(None, None)
    }

    /// The decoded bytes of `chunk` that are complete.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(chunk.len());
        self.transfer.push(chunk, &mut bytes);
        self.text_step(bytes, false)
    }

    /// The decoded bytes held back, at the end of the part.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.transfer.finish(&mut bytes);
        self.text_step(bytes, true)
    }

    fn text_step(&mut self, bytes: Vec<u8>, last: bool) -> Vec<u8> {
        let Some(text) = self.text.as_mut() else {
            return bytes;
        };
        let mut out = String::with_capacity(bytes.len());
        text.push(&bytes, &mut out);
        if last {
            text.finish(&mut out);
        }
        out.into_bytes()
    }
}
