//! The framer of a listener connection (spec 8.4). It splits the bytes of one connection into frames and never decodes
//! text.

/// The form of the next frame (spec 8.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextFrame {
    /// The bytes up to the next LF, without the LF and a CR just before it.
    Line,
    /// Exactly this number of bytes.
    Bytes(usize),
    /// The lines up to the first line that equals this text, with their line ends. The terminator line is not in the
    /// frame.
    Until(Vec<u8>),
}

/// The limits of one listener: `maxLine` and `maxFrame`.
#[derive(Debug, Clone, Copy)]
pub struct FrameLimits {
    /// The most bytes of a line without its end (the LF and a CR just before it).
    pub max_line: usize,
    /// The most bytes of an `Until` frame before its terminator.
    pub max_frame: usize,
}

/// What the framer found in the bytes that it holds.
#[derive(Debug, PartialEq, Eq)]
pub enum FrameEvent {
    /// A complete frame.
    Frame(Vec<u8>),
    /// The frame is not complete.
    NeedMore,
    /// The frame is over its limit. The framer holds no more bytes.
    Overflow,
}

/// Splits the bytes of one connection into frames. It never decodes text.
pub struct Framer {
    buffer: Vec<u8>,
    next: NextFrame,
    limits: FrameLimits,
    /// The bytes before this index hold no LF that the scan did not see, so a scan starts here.
    searched: usize,
    /// For `Until`: the start of the first line that is not yet known to be a line of the frame.
    line_start: usize,
}

impl Framer {
    /// A framer whose first frame is a [`NextFrame::Line`].
    pub fn new(limits: FrameLimits) -> Framer {
        Framer { buffer: Vec::new(), next: NextFrame::Line, limits, searched: 0, line_start: 0 }
    }

    /// Sets the form of the next frame.
    pub fn set_next(&mut self, next: NextFrame) {
        self.next = next;
        self.searched = 0;
        self.line_start = 0;
    }

    /// Adds bytes that the socket gave.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// The next frame, or `NeedMore`, or `Overflow` (the framer then holds no more bytes).
    pub fn next_frame(&mut self) -> FrameEvent {
        match &self.next {
            NextFrame::Line => self.next_line(),
            NextFrame::Bytes(count) => self.next_bytes(*count),
            NextFrame::Until(text) => {
                let text = text.clone();
                self.next_until(&text)
            }
        }
    }

    /// True when the current frame has its first byte (the frame time limit runs).
    pub fn started(&self) -> bool {
        !self.buffer.is_empty()
    }

    /// Bytes held, for the byte budget.
    pub fn held(&self) -> usize {
        self.buffer.len()
    }

    fn overflow(&mut self) -> FrameEvent {
        self.buffer = Vec::new();
        self.searched = 0;
        self.line_start = 0;
        FrameEvent::Overflow
    }

    /// `maxLine` counts the line without its end (spec 7): a CR just before the LF, or a last CR that can still get its
    /// LF, does not count.
    fn next_line(&mut self) -> FrameEvent {
        let Some(lf) = self.find_lf(self.searched) else {
            let data = self.buffer.len() - usize::from(self.buffer.last() == Some(&b'\r'));
            if data > self.limits.max_line {
                return self.overflow();
            }
            self.searched = self.buffer.len();
            return FrameEvent::NeedMore;
        };
        let data = lf - usize::from(lf > 0 && self.buffer[lf - 1] == b'\r');
        if data > self.limits.max_line {
            return self.overflow();
        }
        let line = self.take_line(lf);
        FrameEvent::Frame(line)
    }

    fn next_bytes(&mut self, count: usize) -> FrameEvent {
        if self.buffer.len() < count {
            return FrameEvent::NeedMore;
        }
        FrameEvent::Frame(self.buffer.drain(..count).collect())
    }

    fn next_until(&mut self, text: &[u8]) -> FrameEvent {
        // `line_start` is the start of the first line that is not yet known to be a line of the frame.
        let mut line_start = self.line_start;
        loop {
            let Some(lf) = self.find_lf(self.searched.max(line_start)) else {
                // A partial line that is longer than the terminator cannot be the terminator.
                let partial = self.buffer.len() - line_start;
                if partial > text.len() + 1 && self.buffer.len() > self.limits.max_frame {
                    return self.overflow();
                }
                self.line_start = line_start;
                self.searched = self.buffer.len();
                return FrameEvent::NeedMore;
            };
            let line = &self.buffer[line_start..lf];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line == text {
                let frame = self.buffer[..line_start].to_vec();
                self.buffer.drain(..=lf);
                self.searched = 0;
                self.line_start = 0;
                return FrameEvent::Frame(frame);
            }
            line_start = lf + 1;
            self.searched = line_start;
            if line_start > self.limits.max_frame {
                return self.overflow();
            }
        }
    }

    /// The index of the first LF at or after `from`.
    fn find_lf(&self, from: usize) -> Option<usize> {
        let rest = self.buffer.get(from..)?;
        rest.iter().position(|byte| *byte == b'\n').map(|at| from + at)
    }

    /// Removes the line that ends at `lf` and its LF, and gives the line without the CR before the LF.
    fn take_line(&mut self, lf: usize) -> Vec<u8> {
        let mut line: Vec<u8> = self.buffer.drain(..=lf).collect();
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        self.searched = 0;
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: FrameLimits = FrameLimits { max_line: 8, max_frame: 16 };

    fn framer() -> Framer {
        Framer::new(LIMITS)
    }

    fn frame(bytes: &[u8]) -> FrameEvent {
        FrameEvent::Frame(bytes.to_vec())
    }

    #[test]
    fn f1_a_line_split_over_many_pushes() {
        let mut f = framer();
        for byte in b"abc" {
            f.push(&[*byte]);
            assert_eq!(f.next_frame(), FrameEvent::NeedMore);
        }
        f.push(b"\n");
        assert_eq!(f.next_frame(), frame(b"abc"));
        assert_eq!(f.next_frame(), FrameEvent::NeedMore);
    }

    #[test]
    fn f2_crlf_and_lf_both_end_a_line() {
        let mut f = framer();
        f.push(b"one\r\ntwo\nthree\r\n");
        assert_eq!(f.next_frame(), frame(b"one"));
        assert_eq!(f.next_frame(), frame(b"two"));
        assert_eq!(f.next_frame(), frame(b"three"));
        assert_eq!(f.next_frame(), FrameEvent::NeedMore);
        assert_eq!(f.held(), 0);
    }

    #[test]
    fn f3_a_cr_in_the_middle_stays() {
        let mut f = framer();
        f.push(b"a\rb\r\r\n");
        assert_eq!(f.next_frame(), frame(b"a\rb\r"));
    }

    #[test]
    fn f4_a_line_of_max_line_passes_and_one_more_overflows() {
        let mut f = framer();
        f.push(b"12345678\n");
        assert_eq!(f.next_frame(), frame(b"12345678"));

        let mut f = framer();
        f.push(b"123456789\n");
        assert_eq!(f.next_frame(), FrameEvent::Overflow);
        assert_eq!(f.held(), 0);

        // The overflow is known before the LF comes.
        let mut f = framer();
        f.push(b"123456789");
        assert_eq!(f.next_frame(), FrameEvent::Overflow);
        assert_eq!(f.held(), 0);

        // Exactly max_line bytes with no LF yet is not an overflow.
        let mut f = framer();
        f.push(b"12345678");
        assert_eq!(f.next_frame(), FrameEvent::NeedMore);
    }

    /// Spec 7: `maxLine` counts a line without its end, so a CR just before the LF does not count.
    #[test]
    fn f12_max_line_counts_no_cr_of_the_line_end() {
        // A CRLF line of max_line data bytes passes, also when its CR waits for the LF.
        let mut f = framer();
        f.push(b"12345678\r\n");
        assert_eq!(f.next_frame(), frame(b"12345678"));
        let mut f = framer();
        f.push(b"12345678\r");
        assert_eq!(f.next_frame(), FrameEvent::NeedMore);
        f.push(b"\n");
        assert_eq!(f.next_frame(), frame(b"12345678"));

        // An LF line of max_line data bytes passes.
        let mut f = framer();
        f.push(b"12345678\n");
        assert_eq!(f.next_frame(), frame(b"12345678"));

        // max_line + 1 data bytes overflow, with a CRLF end, with a CR that waits, and with a CR that is data.
        let mut f = framer();
        f.push(b"123456789\r\n");
        assert_eq!(f.next_frame(), FrameEvent::Overflow);
        let mut f = framer();
        f.push(b"123456789\r");
        assert_eq!(f.next_frame(), FrameEvent::Overflow);
        let mut f = framer();
        f.push(b"12345678\rx");
        assert_eq!(f.next_frame(), FrameEvent::Overflow);
        assert_eq!(f.held(), 0);
    }

    #[test]
    fn f5_bytes_from_one_byte_pushes() {
        let mut f = framer();
        f.set_next(NextFrame::Bytes(5));
        for byte in b"hello" {
            assert_eq!(f.next_frame(), FrameEvent::NeedMore);
            f.push(&[*byte]);
        }
        assert_eq!(f.next_frame(), frame(b"hello"));
        f.push(b"xy");
        f.set_next(NextFrame::Bytes(2));
        assert_eq!(f.next_frame(), frame(b"xy"));
    }

    #[test]
    fn f6_until_ends_in_the_middle_of_a_push_and_the_rest_is_the_next_line() {
        let mut f = framer();
        f.set_next(NextFrame::Until(b".".to_vec()));
        f.push(b"abc\r\nde\n.\r\nNEXT\n");
        assert_eq!(f.next_frame(), frame(b"abc\r\nde\n"));
        f.set_next(NextFrame::Line);
        assert_eq!(f.next_frame(), frame(b"NEXT"));
    }

    #[test]
    fn f7_until_is_not_ended_by_a_line_that_only_starts_with_the_text() {
        let mut f = framer();
        f.set_next(NextFrame::Until(b".".to_vec()));
        f.push(b"a\n...\n..\n.\n");
        assert_eq!(f.next_frame(), frame(b"a\n...\n..\n"));
    }

    #[test]
    fn f8_until_over_max_frame_overflows() {
        // 16 bytes before the terminator pass.
        let mut f = framer();
        f.set_next(NextFrame::Until(b".".to_vec()));
        f.push(b"1234567\n1234567\n.\n");
        assert_eq!(f.next_frame(), frame(b"1234567\n1234567\n"));

        // 17 bytes before the terminator overflow.
        let mut f = framer();
        f.set_next(NextFrame::Until(b".".to_vec()));
        f.push(b"1234567\n1234567\nx\n.\n");
        assert_eq!(f.next_frame(), FrameEvent::Overflow);
        assert_eq!(f.held(), 0);

        // A long partial line overflows before its LF.
        let mut f = framer();
        f.set_next(NextFrame::Until(b".".to_vec()));
        f.push(b"12345678901234567");
        assert_eq!(f.next_frame(), FrameEvent::Overflow);
        assert_eq!(f.held(), 0);
    }

    #[test]
    fn f10_until_over_several_pushes_keeps_its_scan_state() {
        let mut f = framer();
        f.set_next(NextFrame::Until(b".".to_vec()));
        for part in [&b"a\n"[..], b".", b"\r"] {
            f.push(part);
            assert_eq!(f.next_frame(), FrameEvent::NeedMore);
        }
        f.push(b"\n");
        assert_eq!(f.next_frame(), frame(b"a\n"));
        assert_eq!(f.held(), 0);
    }

    #[test]
    fn f11_until_from_one_byte_pushes_then_a_line() {
        let mut f = framer();
        f.set_next(NextFrame::Until(b".".to_vec()));
        let input = b"ab\n...\ncd\r\n.\r\nNEXT\n";
        let end = input.len() - b"NEXT\n".len();
        for byte in &input[..end - 1] {
            f.push(&[*byte]);
            assert_eq!(f.next_frame(), FrameEvent::NeedMore);
        }
        f.push(&input[end - 1..end]);
        assert_eq!(f.next_frame(), frame(b"ab\n...\ncd\r\n"));
        f.set_next(NextFrame::Line);
        for byte in &input[end..input.len() - 1] {
            f.push(&[*byte]);
            assert_eq!(f.next_frame(), FrameEvent::NeedMore);
        }
        f.push(b"\n");
        assert_eq!(f.next_frame(), frame(b"NEXT"));
    }

    #[test]
    fn f9_started_is_false_at_a_boundary_and_true_after_one_byte() {
        let mut f = framer();
        assert!(!f.started());
        f.push(b"a");
        assert!(f.started());
        f.push(b"\n");
        assert_eq!(f.next_frame(), frame(b"a"));
        assert!(!f.started());
    }
}
