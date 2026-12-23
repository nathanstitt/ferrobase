//! The content lines of a stored text, for a merge that keeps each line that it does not change byte for byte (spec
//! 16.3; ruling 7). A line is its bytes as stored (with its folds and its line end) and its unfolded text.

use super::build::fold;

/// One content line of a stored text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentLine {
    /// The bytes as stored: each physical line with its line end.
    pub raw: String,
    /// The unfolded text, with no line end.
    pub text: String,
}

impl ContentLine {
    /// A new line of `text`, folded with CRLF.
    #[must_use]
    pub fn new(text: &str) -> ContentLine {
        ContentLine { raw: fold(text), text: text.to_string() }
    }

    /// The name of the property in upper case: the text before the first `;` or `:`.
    #[must_use]
    pub fn name(&self) -> String {
        self.text.split([';', ':']).next().unwrap_or_default().to_ascii_uppercase()
    }

    /// The parameters of the property as written, with their first `;`, before the `:` of the value: empty for none. A
    /// `:` in a quoted parameter value is not the end.
    #[must_use]
    pub fn params(&self) -> &str {
        let start = self.text.find([';', ':']).unwrap_or(self.text.len());
        let mut quoted = false;
        for (at, c) in self.text.char_indices().skip_while(|(at, _)| *at < start) {
            match c {
                '"' => quoted = !quoted,
                ':' if !quoted => return self.text.get(start..at).unwrap_or_default(),
                _ => {}
            }
        }
        ""
    }

    /// The value of a BEGIN or END line in upper case (the component name); `None` for another line.
    #[must_use]
    pub fn boundary(&self) -> Option<(bool, String)> {
        let name = self.name();
        let begin = match name.as_str() {
            "BEGIN" => true,
            "END" => false,
            _ => return None,
        };
        let (_, value) = self.text.split_once(':')?;
        Some((begin, value.trim().to_ascii_uppercase()))
    }
}

/// The content lines of `raw`: a physical line that starts with a space or a tab continues the line before it (RFC 5545
/// section 3.1). The lines together are `raw` again, byte for byte.
#[must_use]
pub fn content_lines(raw: &str) -> Vec<ContentLine> {
    let mut out: Vec<ContentLine> = Vec::new();
    for physical in raw.split_inclusive('\n') {
        let body = physical.strip_suffix('\n').map_or(physical, |rest| rest.strip_suffix('\r').unwrap_or(rest));
        match (body.strip_prefix([' ', '\t']), out.last_mut()) {
            (Some(rest), Some(last)) => {
                last.raw.push_str(physical);
                last.text.push_str(rest);
            }
            _ => out.push(ContentLine { raw: physical.to_string(), text: body.to_string() }),
        }
    }
    out
}

/// One component of a text: the index of its BEGIN line and of its END line, its name, and its depth (1 for a component
/// directly below the root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// The index of the BEGIN line.
    pub begin: usize,
    /// The index of the END line.
    pub end: usize,
    /// The component name in upper case.
    pub name: String,
    /// 0 for the root, 1 for a component directly below it.
    pub depth: usize,
}

/// The components of `lines` in the order of their BEGIN lines. `None` when a BEGIN has no END of its name, or an END
/// no BEGIN (the structure check of a PUT refuses such a text; a text that the web app wrote can have one).
#[must_use]
pub fn blocks(lines: &[ContentLine]) -> Option<Vec<Block>> {
    let mut open: Vec<usize> = Vec::new();
    let mut out: Vec<Block> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        match line.boundary() {
            Some((true, name)) => {
                open.push(out.len());
                out.push(Block { begin: at, end: at, name, depth: open.len() - 1 });
            }
            Some((false, name)) => {
                let block = out.get_mut(open.pop()?)?;
                if block.name != name {
                    return None;
                }
                block.end = at;
            }
            None => {}
        }
    }
    open.is_empty().then_some(out)
}

/// The indexes of the property lines of `block` itself: the lines between its BEGIN and END that are not in a component
/// below it.
#[must_use]
pub fn own_lines(lines: &[ContentLine], block: &Block) -> Vec<usize> {
    let mut depth = 0usize;
    let mut out = Vec::new();
    for at in block.begin + 1..block.end {
        match lines.get(at).and_then(ContentLine::boundary) {
            Some((true, _)) => depth += 1,
            Some((false, _)) => depth = depth.saturating_sub(1),
            None if depth == 0 => out.push(at),
            None => {}
        }
    }
    out
}

/// The text of `lines`: their stored bytes, one after the other.
#[must_use]
pub fn join(lines: &[ContentLine]) -> String {
    lines.iter().map(|line| line.raw.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_give_the_text_again() {
        let raw = "BEGIN:VCALENDAR\r\nSUMMARY:a\r\n b\nX;P=\"a:b\":c\r\nEND:VCALENDAR";
        let lines = content_lines(raw);
        assert_eq!(join(&lines), raw);
        let texts: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["BEGIN:VCALENDAR", "SUMMARY:ab", "X;P=\"a:b\":c", "END:VCALENDAR"]);
        assert_eq!(lines[2].params(), ";P=\"a:b\"");
        assert_eq!(lines[1].params(), "");
        let blocks = blocks(&lines).unwrap();
        assert_eq!(blocks, vec![Block { begin: 0, end: 3, name: "VCALENDAR".to_string(), depth: 0 }]);
        assert_eq!(own_lines(&lines, &blocks[0]), vec![1, 2]);
    }

    #[test]
    fn a_begin_with_no_end_has_no_blocks() {
        assert_eq!(blocks(&content_lines("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nEND:VCALENDAR\r\n")), None);
    }
}
