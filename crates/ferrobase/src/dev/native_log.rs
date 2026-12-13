//! The terminal line of a `log` frame (spec 9 of 5e): text from a phone, written so that it cannot move the cursor,
//! change the title of the terminal or start a new line.
use super::frames::{ClientPlatform, LogLevel};

/// The stderr line of a `log` frame: `<platform> <first 8 characters of the client> <level> <message>`, with each
/// control character (also ESC, DEL, U+0080 to U+009F, U+2028, U+2029) and each bidi control (U+202A to U+202E, U+2066
/// to U+2069) as `\x..` or `\u{..}`, and a line end as `\n` text.
#[must_use]
pub fn terminal_line(platform: ClientPlatform, client: &str, level: LogLevel, message: &str) -> String {
    let mut line = format!("{} ", platform.as_str());
    escape_into(&mut line, client.chars().take(8));
    line.push(' ');
    line.push_str(level.as_str());
    line.push(' ');
    escape_into(&mut line, message.chars());
    line
}

/// The most `log` lines of one client in one [`LOG_WINDOW`] (spec 9).
pub const LOG_LINES_PER_WINDOW: u32 = 200;

/// The window of [`LOG_LINES_PER_WINDOW`].
pub const LOG_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

/// The count of the `log` lines of one client in the window of the clock that holds its last frame.
#[derive(Debug, Default)]
pub struct LogLimit {
    start: Option<std::time::Instant>,
    lines: u32,
    dropped: u64,
}

impl LogLimit {
    /// For a frame that came at `now`: the count of the lines that the window before dropped, when it dropped some (one
    /// line says so first), and whether the frame gets its own line.
    pub fn admit(&mut self, now: std::time::Instant) -> (Option<u64>, bool) {
        let mut before = None;
        if self.start.is_none_or(|start| now.saturating_duration_since(start) >= LOG_WINDOW) {
            before = self.finish();
            self.start = Some(now);
            self.lines = 0;
        }
        if self.lines < LOG_LINES_PER_WINDOW {
            self.lines += 1;
            (before, true)
        } else {
            self.dropped += 1;
            (before, false)
        }
    }

    /// At the end of the socket: the count of the lines that the last window dropped, when it dropped some.
    pub fn finish(&mut self) -> Option<u64> {
        let dropped = std::mem::take(&mut self.dropped);
        (dropped > 0).then_some(dropped)
    }
}

/// The line that says that `count` lines of a client were dropped.
#[must_use]
pub fn dropped_line(platform: ClientPlatform, client: &str, count: u64) -> String {
    let mut line = format!("{} ", platform.as_str());
    escape_into(&mut line, client.chars().take(8));
    line.push_str(&format!(" warn {count} log lines dropped"));
    line
}

/// Writes each character to `out`, and an escape for each character that a terminal can act on.
fn escape_into(out: &mut String, text: impl Iterator<Item = char>) {
    use std::fmt::Write;

    for c in text {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // C0 and DEL.
            '\0'..='\x1f' | '\x7f' => {
                let _ = write!(out, "\\x{:02x}", u32::from(c));
            }
            // C1 (with CSI, U+009B, which some terminals read as `ESC [`), the line and paragraph separators, and the
            // bidi controls that change the order of the text that follows them (Review 13).
            // The marks U+200E, U+200F and U+061C too (Review 14).
            '\u{80}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{61c}' => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::dev::frames::{ClientFrame, parse_client_frame};

    const CLIENT: &str = "0123abcd-0000-4000-8000-000000000000";

    /// No C0 byte (also no line end), no DEL, no C1 character, and no line or paragraph separator.
    fn is_safe(line: &str) -> bool {
        line.chars().all(|c| !c.is_control() && c != '\u{2028}' && c != '\u{2029}')
    }

    #[test]
    fn control_characters_are_escaped() {
        let rows = [
            ("\x1b]0;title\x07", "\\x1b]0;title\\x07"),
            ("\x1b[2J", "\\x1b[2J"),
            ("a\r\nb", "a\\r\\nb"),
            ("\u{9b}31m", "\\u{9b}31m"),
            ("\u{2028}", "\\u{2028}"),
            ("\u{2029}x\u{7f}", "\\u{2029}x\\x7f"),
            ("tab\there\0", "tab\\there\\x00"),
            ("\u{85}next", "\\u{85}next"),
        ];
        for (message, escaped) in rows {
            let line = terminal_line(ClientPlatform::Ios, CLIENT, LogLevel::Log, message);
            assert!(is_safe(&line), "{message:?} gave {line:?}");
            assert!(line.bytes().all(|byte| byte >= 0x20 && byte != 0x7f), "{line:?}");
            assert_eq!(line, format!("ios 0123abcd log {escaped}"));
        }
        // Text that only looks like an escape stays as it is, and so does text that is not a control character.
        let line = terminal_line(ClientPlatform::Android, CLIENT, LogLevel::Info, "\\x1b é 日本 😀");
        assert_eq!(line, "android 0123abcd info \\x1b é 日本 😀");
    }

    #[test]
    fn the_line_names_the_platform_the_client_and_the_level() {
        let rows = [
            (ClientPlatform::Ios, LogLevel::Log, "ios 0123abcd log hello"),
            (ClientPlatform::Android, LogLevel::Warn, "android 0123abcd warn hello"),
            (ClientPlatform::Ios, LogLevel::Error, "ios 0123abcd error hello"),
            (ClientPlatform::Android, LogLevel::Debug, "android 0123abcd debug hello"),
            (ClientPlatform::Ios, LogLevel::Info, "ios 0123abcd info hello"),
        ];
        for (platform, level, expected) in rows {
            assert_eq!(terminal_line(platform, CLIENT, level, "hello"), expected);
        }
        // A client id with a control character (the socket checks the form of the id first) is escaped too.
        assert_eq!(terminal_line(ClientPlatform::Ios, "ab\x1bcd", LogLevel::Log, "m"), "ios ab\\x1bcd log m");
    }

    #[test]
    fn a_lone_surrogate_cannot_come_in() {
        // The JSON escape of a lone surrogate: a Rust `String` cannot hold one, so the parse refuses it or gives U+FFFD.
        let texts = [
            r#"{"t":"log","level":"log","message":"\ud800"}"#,
            r#"{"t":"log","level":"log","message":"a\udc00b"}"#,
            r#"{"t":"log","level":"log","message":"\ud800A"}"#,
        ];
        for text in texts {
            match parse_client_frame(text) {
                Err(_) => {}
                Ok(ClientFrame::Log { level, message }) => {
                    assert!(message.contains('\u{fffd}'), "{message:?}");
                    let line = terminal_line(ClientPlatform::Ios, CLIENT, level, &message);
                    assert!(std::str::from_utf8(line.as_bytes()).is_ok() && is_safe(&line), "{line:?}");
                }
                Ok(other) => panic!("not a log frame: {other:?}"),
            }
        }
        // A pair of surrogates is one character, and it comes in as that character.
        let frame = parse_client_frame(r#"{"t":"log","level":"log","message":"😀"}"#).unwrap();
        assert_eq!(frame, ClientFrame::Log { level: LogLevel::Log, message: "😀".into() });
    }

    /// Review 13, item 4: a bidi control can show the text of a line in another order; each is escaped.
    #[test]
    fn bidi_controls_are_escaped() {
        // Review 14, item 5: the marks U+200E, U+200F and U+061C too.
        let controls = [
            '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{200e}',
            '\u{200f}', '\u{61c}',
        ];
        for c in controls {
            let line = terminal_line(ClientPlatform::Ios, CLIENT, LogLevel::Log, &format!("a{c}b"));
            assert_eq!(line, format!("ios 0123abcd log a\\u{{{:x}}}b", u32::from(c)));
        }
        let line = terminal_line(ClientPlatform::Ios, "ab\u{202e}cd", LogLevel::Log, "m");
        assert_eq!(line, "ios ab\\u{202e}cd log m");
    }

    /// Review 13, item 4: the lines of one client are limited by a count in each window of the clock; then one line
    /// says how many were dropped. No timer: the count is read at the next frame, or at the end of the socket.
    #[test]
    fn the_log_lines_of_a_client_are_limited_in_each_window() {
        let start = Instant::now();
        let mut limit = LogLimit::default();
        for n in 0..LOG_LINES_PER_WINDOW {
            assert_eq!(limit.admit(start + Duration::from_millis(u64::from(n))), (None, true), "frame {n}");
        }
        for _ in 0..5 {
            assert_eq!(limit.admit(start + Duration::from_millis(999)), (None, false));
        }
        // The first frame of the next window: the count of the dropped lines, then its own line.
        assert_eq!(limit.admit(start + LOG_WINDOW), (Some(5), true));
        assert_eq!(limit.admit(start + LOG_WINDOW), (None, true));
        assert_eq!(limit.finish(), None);
        // A socket that ends in a window with dropped lines says so once.
        let mut limit = LogLimit::default();
        for _ in 0..=LOG_LINES_PER_WINDOW {
            limit.admit(start);
        }
        assert_eq!(limit.finish(), Some(1));
        assert_eq!(limit.finish(), None);
        assert_eq!(dropped_line(ClientPlatform::Android, CLIENT, 7), "android 0123abcd warn 7 log lines dropped");
    }
}
