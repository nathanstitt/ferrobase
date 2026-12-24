//! The structure check of a vCard text before `calcard` reads it (R-C2; S15), as `caldav::scan` does for a calendar.
//! The lenient parser of `calcard` accepts a cut text and gives only the first of two cards, and it has no bound on the
//! count of properties. So `dav` reads the unfolded lines of the text one time first: the first line is
//! `BEGIN:VCARD`, the card has its `END:VCARD`, no BEGIN is inside it (vCard 3.0 and 4.0 have no components), nothing
//! comes after the END, each line is a property with a value, and the card has at most [`MAX_PROPERTIES`] properties.
//! Each failure is 400 `valid-address-data`.

use crate::{DavError, Precondition};

/// The most properties of one card (R-C2). The BEGIN and END lines are not properties.
pub const MAX_PROPERTIES: usize = 10_000;

/// 400 `valid-address-data` ([`VCARD_INVALID`]).
#[must_use]
pub fn invalid_card() -> DavError {
    DavError::Status { status: 400, precondition: Some(Precondition::carddav("valid-address-data")), code: VCARD_INVALID }
}

/// The code of [`invalid_card`]: also the reason of the refusal of the write guard of cards for a text that does not
/// parse (plan dav-4, Task 3c) on each other write path.
pub const VCARD_INVALID: &str = "dav_vcard_invalid";

/// [`scan_with`] with at most [`MAX_PROPERTIES`] properties.
///
/// # Errors
/// 400 `valid-address-data` as [`scan_with`] says.
pub fn scan(text: &str) -> Result<(), DavError> {
    scan_with(text, MAX_PROPERTIES)
}

/// The structure check of `text` with at most `max_properties` properties. The work is one pass over the text.
///
/// # Errors
/// 400 `valid-address-data` for a text whose first line is not `BEGIN:VCARD`, a BEGIN inside the card, a card with no
/// END (a cut text too), a line after the END (a second card too), a line that is not a property, and more than
/// `max_properties` properties.
pub fn scan_with(text: &str, max_properties: usize) -> Result<(), DavError> {
    let (mut open, mut ended, mut properties) = (false, false, 0_usize);
    for line in unfolded(text) {
        if line.is_empty() {
            continue;
        }
        if ended {
            return Err(invalid_card());
        }
        let (name, value) = split_line(&line).ok_or_else(invalid_card)?;
        // A property may have a group: `item1.EMAIL`. BEGIN and END have none.
        if name.eq_ignore_ascii_case("BEGIN") {
            if open || !value.trim().eq_ignore_ascii_case("VCARD") {
                return Err(invalid_card());
            }
            open = true;
            continue;
        }
        if !open {
            return Err(invalid_card());
        }
        if name.eq_ignore_ascii_case("END") {
            if !value.trim().eq_ignore_ascii_case("VCARD") {
                return Err(invalid_card());
            }
            ended = true;
            continue;
        }
        properties += 1;
        if properties > max_properties {
            return Err(invalid_card());
        }
    }
    if ended { Ok(()) } else { Err(invalid_card()) }
}

/// The lines of `text` with the folds undone (RFC 6350 section 3.2): a line that starts with a space or a tab goes on the
/// line before it, with no first character. A line ends with CRLF or LF.
fn unfolded(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(raw.to_string()),
        }
    }
    lines
}

/// The name and the value of a content line: the name ends at the first `;` or `:`, and the value starts after the
/// first `:` that is not in a quoted parameter value. `None` for a line with no value.
fn split_line(line: &str) -> Option<(&str, &str)> {
    let name_end = line.find([';', ':'])?;
    let mut quoted = false;
    for (at, character) in line.char_indices().skip_while(|(at, _)| *at < name_end) {
        match character {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some((&line[..name_end], &line[at + 1..])),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(properties: usize) -> String {
        let mut text = String::from("BEGIN:VCARD\r\nVERSION:4.0\r\n");
        for at in 1..properties {
            text.push_str(&format!("EMAIL:a{at}@example.test\r\n"));
        }
        text.push_str("END:VCARD\r\n");
        text
    }

    /// R-C2: a card of the most properties passes, and one more property is refused.
    #[test]
    fn the_count_of_properties_has_a_bound() {
        assert!(scan_with(&card(5), 5).is_ok());
        assert!(scan_with(&card(6), 5).is_err());
        assert!(scan(&card(MAX_PROPERTIES)).is_ok());
        assert!(scan(&card(MAX_PROPERTIES + 1)).is_err());
    }

    #[test]
    fn a_group_and_a_quoted_colon_are_a_property() {
        assert!(scan("BEGIN:VCARD\r\nitem1.EMAIL;X=\"a:b\":x@example.test\r\nEND:VCARD\r\n").is_ok());
        assert!(scan("BEGIN:VCARD\r\nNOVALUE\r\nEND:VCARD\r\n").is_err());
        assert!(scan("VERSION:4.0\r\nBEGIN:VCARD\r\nEND:VCARD\r\n").is_err());
    }
}
