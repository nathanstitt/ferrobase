//! The nesting bound of the JSON text of a model. A docx model nests 7 levels for each nested table, and omnidoc reads 64
//! nested tables (`omnidoc_docx::MAX_NESTING`): 9 + 7 x 64 = 457 levels. That is over the recursion limit of
//! `serde_json` (128), so the parse of a model turns that limit off, and this scan bounds the depth before the parse.

/// The deepest nesting of arrays and objects in the JSON text of a model. It is over the 457 levels of a docx with 64
/// nested tables. `MAX_MODEL_DEPTH` of `ferrobase-js` (the JS half) has the same value.
pub const MAX_MODEL_DEPTH: usize = 512;

/// True when the arrays and objects of the JSON text `text` nest at most `limit` deep. The scan counts `[` and `{`
/// against `]` and `}` outside strings; in a string it skips the character after each `\`. It reads each byte once,
/// allocates nothing and cannot panic. It does not check that the text is JSON: the parse after it does. Up to the
/// first byte where the text is not JSON, the scan and the parser see the same nesting, so the parse never goes deeper
/// than the scan saw.
pub fn depth_within(text: &[u8], limit: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in text {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > limit {
                    return false;
                }
            }
            // A closer with no opener is not JSON; the parse refuses it. It never makes room for more openers.
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `levels` nested arrays around one number.
    fn arrays(levels: usize) -> Vec<u8> {
        let mut text = vec![b'['; levels];
        text.push(b'1');
        text.extend(std::iter::repeat_n(b']', levels));
        text
    }

    #[test]
    fn the_limit_holds_at_its_edge() {
        assert!(depth_within(&arrays(MAX_MODEL_DEPTH), MAX_MODEL_DEPTH), "512 levels pass");
        assert!(!depth_within(&arrays(MAX_MODEL_DEPTH + 1), MAX_MODEL_DEPTH), "513 levels are refused");
        assert!(depth_within(b"1", 0), "a scalar has no level");
        assert!(!depth_within(b"[]", 0));
    }

    #[test]
    fn objects_and_arrays_count_the_same() {
        let text = br#"{"a":[{"b":[1,{"c":{}}]}],"d":[]}"#;
        assert!(depth_within(text, 6));
        assert!(!depth_within(text, 5));
        // Siblings do not add up: a closed level is free again.
        assert!(depth_within(b"[[1],[2],[[3]]]", 3));
        assert!(!depth_within(b"[[1],[2],[[3]]]", 2));
    }

    #[test]
    fn brackets_in_strings_do_not_count() {
        assert!(depth_within(br#"["[[[[{{{{"]"#, 1));
        assert!(depth_within(br#"{"[[[":"{{{"}"#, 1));
        // An escaped quote does not end the string.
        assert!(depth_within(br#"["\"[[[[\"]"#, 1));
        // An escaped backslash does: the brackets after it count.
        assert!(!depth_within(br#"["\\",[[1]]]"#, 2));
        assert!(depth_within(br#"["\\",[[1]]]"#, 3));
        // An escaped backslash and then an escaped quote: still in the string.
        assert!(depth_within(br#"["\\\"[[[["]"#, 1));
    }

    #[test]
    fn a_text_that_is_not_json_does_not_panic() {
        for text in [&b"]]]]"[..], b"}", b"\"", b"\"\\", b"[\"", b"", b"[[[", b"\xff\xfe["] {
            let _ = depth_within(text, 2);
        }
        // Extra closers do not make room for more openers.
        assert!(!depth_within(b"]]][[[", 2));
    }
}
