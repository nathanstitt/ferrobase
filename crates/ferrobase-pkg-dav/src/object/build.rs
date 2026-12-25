//! The writing of the content lines of a text that `dav` builds or merges (RFC 5545 section 3.1, RFC 6350 section 3.2;
//! S11): the escape of a text value and the fold of a line at 75 octets with CRLF.

/// The most octets of one line of a text, without its CRLF (RFC 5545 section 3.1).
pub const LINE_OCTETS: usize = 75;

/// A text value with `\`, `;`, `,` and each line end (CR, LF or CRLF) escaped (RFC 5545 section 3.3.11), so that a web
/// value can never end its line or add a property. Each other control character but HTAB is left out: a TEXT value
/// cannot hold one.
#[must_use]
pub fn escape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(next) = chars.next() {
        match next {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            '\t' => out.push('\t'),
            other if other.is_control() => {}
            other => out.push(other),
        }
    }
    out
}

/// `line` folded at [`LINE_OCTETS`] octets (a fold never splits a UTF-8 character), each part ending with CRLF, each
/// part after the first starting with one space.
#[must_use]
pub fn fold(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + line.len() / LINE_OCTETS * 3 + 2);
    let mut rest = line;
    let mut limit = LINE_OCTETS;
    loop {
        if rest.len() <= limit {
            out.push_str(rest);
            out.push_str("\r\n");
            return out;
        }
        let mut cut = limit;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (part, after) = rest.split_at(cut);
        out.push_str(part);
        out.push_str("\r\n ");
        rest = after;
        // A part after the first has the space of the fold in its 75 octets.
        limit = LINE_OCTETS - 1;
    }
}

/// A parameter value (RFC 5545 section 3.2): quoted when it holds `:`, `;` or `,`. `None` for a value that a parameter
/// cannot hold (a `"` or a control character).
#[must_use]
pub fn param_value(value: &str) -> Option<String> {
    if value.is_empty() || value.chars().any(|c| c == '"' || c.is_control()) {
        return None;
    }
    Some(if value.contains([':', ';', ',']) { format!("\"{value}\"") } else { value.to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_special_character_is_escaped() {
        assert_eq!(escape_text("a\r\nb\rc\nd;e,f\\g\th\u{7}i"), "a\\nb\\nc\\nd\\;e\\,f\\\\g\thi");
    }

    #[test]
    fn a_fold_keeps_each_character_whole() {
        let line = format!("X:{}", "ü".repeat(60));
        let folded = fold(&line);
        let parts: Vec<&str> = folded.split("\r\n").filter(|part| !part.is_empty()).collect();
        assert!(parts.iter().all(|part| part.len() <= LINE_OCTETS), "{parts:?}");
        assert_eq!(parts.iter().enumerate().map(|(at, part)| if at == 0 { *part } else { &part[1..] }).collect::<String>(), line);
        assert_eq!(fold("A:b"), "A:b\r\n");
    }

    #[test]
    fn a_parameter_value_is_quoted_or_refused() {
        assert_eq!(param_value("Europe/Berlin").as_deref(), Some("Europe/Berlin"));
        assert_eq!(param_value("A: B").as_deref(), Some("\"A: B\""));
        assert_eq!(param_value("a\"b"), None);
        assert_eq!(param_value("a\r\nb"), None);
    }
}
