//! Text helpers that the build and the `ferrobase` command share: the compare of a generated file with its text, and a
//! command-line argument as a message shows it.

/// True when `bytes` (a file on disk) is the generated `expected` text. Each CRLF of the file counts as LF, so that a
/// checkout with `core.autocrlf=true` is current. A lone CR is not a line end that a checkout makes: it stays, and the
/// file differs.
#[must_use]
pub fn same_generated_text(bytes: &[u8], expected: &str) -> bool {
    let mut file = bytes.iter().copied().peekable();
    let mut text = expected.bytes();
    loop {
        let byte = match file.next() {
            Some(b'\r') if file.peek() == Some(&b'\n') => file.next(),
            other => other,
        };
        match (byte, text.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if a == b => {}
            _ => return false,
        }
    }
}

/// `text` as one word for a POSIX shell, to show in a message: the text as it is when the shell leaves it as it is,
/// else in single quotes (a `'` in it becomes `'\''`). Each control character is written as `\u{..}` first, so a
/// message never holds a line end or a terminal escape of a path.
#[must_use]
pub fn shell_word(text: &str) -> String {
    let shown: String = text.chars().map(|c| if c.is_control() { format!("\\u{{{:x}}}", u32::from(c)) } else { c.to_string() }).collect();
    let plain = !shown.is_empty()
        && !text.chars().any(char::is_control)
        && shown.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '@' | '%' | '+' | ',' | '='));
    if plain { shown } else { format!("'{}'", shown.replace('\'', r"'\''")) }
}
