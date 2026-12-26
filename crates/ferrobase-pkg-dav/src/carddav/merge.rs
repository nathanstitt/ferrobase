//! The merge of web edits into a stored card (spec 16.3; ruling 6; S11). The merge compares each mapped index value of
//! the row with the value that the stored text gives, and sets only the properties of the values that differ:
//!
//! - `fullName` → FN; `familyName` and `givenName` → the first and the second part of N (the other parts stay);
//! - `email` → the value of the EMAIL that ruling 3 chooses (its group and parameters stay), a new `EMAIL` when there
//!   is none, or that EMAIL removed when the new value is empty; `phone` the same for TEL;
//! - `org` → the first part of ORG; `title` → TITLE; `note` → NOTE;
//! - `kind` → `KIND:group` in 4.0 or `X-ADDRESSBOOKSERVER-KIND:group` in 3.0; `individual` removes the kind line.
//!
//! Each other line stays byte for byte (a PHOTO, the other emails, the Apple `item1.` lines). `uid` has no property that
//! the merge sets: a change of only `uid` gives the raw bytes. Each web value is escaped. The work is linear in the
//! count of lines.

use std::collections::{BTreeMap, BTreeSet};

use calcard::vcard::{VCardProperty, VCardVersion};
use serde_json::Value;

use super::build::{kind_line, text_of};
use super::index::{APPLE_KIND, chosen, parse_card};
use super::scan::invalid_card;
use crate::DavError;
use crate::object::IndexValues;
use crate::object::build::{escape_text, fold};
use crate::object::merge::{ContentLine, blocks, content_lines, own_lines};

/// A value with null and an empty text as one value.
fn plain(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(text)) if text.is_empty() => Value::Null,
        Some(value) => value.clone(),
    }
}

/// The name of the property of `line` in upper case, with no group (`item1.EMAIL` → `EMAIL`).
fn property(line: &ContentLine) -> String {
    let name = line.name();
    name.rsplit('.').next().unwrap_or_default().to_string()
}

/// The text of `line` before the `:` of its value: the group, the name and the parameters as written.
fn prefix(line: &ContentLine) -> String {
    let name = line.text.split([';', ':']).next().unwrap_or_default();
    format!("{name}{}", line.params())
}

/// The value of `line` as written (escaped).
fn value(line: &ContentLine) -> &str {
    let start = prefix(line).len() + 1;
    line.text.get(start..).unwrap_or_default()
}

/// The parts of a structured value (N, ORG), split at each `;` that no `\` escapes. The parts stay escaped.
fn parts(value: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut escaped = false;
    for c in value.chars() {
        match c {
            ';' if !escaped => out.push(String::new()),
            _ => {
                escaped = c == '\\' && !escaped;
                if let Some(last) = out.last_mut() {
                    last.push(c);
                }
            }
        }
    }
    out
}

/// The changes to the lines of a text.
#[derive(Default)]
struct Plan {
    /// Lines that go.
    dropped: BTreeSet<usize>,
    /// Lines that are replaced by a new line (an unfolded text).
    replaced: BTreeMap<usize, String>,
    /// New property lines, before `END:VCARD`.
    added: Vec<String>,
}

/// The lines of the card and its own property lines.
struct Card<'a> {
    lines: &'a [ContentLine],
    own: Vec<usize>,
}

impl Card<'_> {
    /// The own lines of the property `name` (no group), in text order.
    fn named(&self, name: &str) -> Vec<usize> {
        self.own.iter().copied().filter(|at| self.lines.get(*at).is_some_and(|line| property(line) == name)).collect()
    }

    /// The line `at`.
    fn line(&self, at: usize) -> Option<&ContentLine> {
        self.lines.get(at)
    }
}

impl Plan {
    /// Sets the value of the line `at` to `text` (escaped already), with its group and parameters.
    fn set_value(&mut self, card: &Card<'_>, at: usize, text: &str) {
        if let Some(line) = card.line(at) {
            self.replaced.insert(at, format!("{}:{text}", prefix(line)));
        }
    }

    /// Sets the single property `name` to `new`: the first line of the name gets the value, a null removes it, and a
    /// card with no line of the name gets a new one.
    fn set_single(&mut self, card: &Card<'_>, name: &str, new: &Value) {
        let first = card.named(name).first().copied();
        match (first, new.as_str()) {
            (Some(at), Some(text)) => self.set_value(card, at, &escape_text(text)),
            (Some(at), None) => {
                self.dropped.insert(at);
            }
            (None, Some(text)) => self.added.push(format!("{name}:{}", escape_text(text))),
            (None, None) => {}
        }
    }

    /// Sets each part of `edits` (a position and a value; null: an empty part) of the structured property `name`. A
    /// card with no line of the name gets one with `count` parts. An ORG whose parts are all empty then goes.
    fn set_part(&mut self, card: &Card<'_>, name: &str, edits: &[(usize, &Value)], count: usize) {
        let first = card.named(name).first().copied();
        let mut list = match first.and_then(|at| card.line(at)) {
            Some(line) => parts(value(line)),
            None => vec![String::new(); count],
        };
        for (at, new) in edits {
            while list.len() <= *at {
                list.push(String::new());
            }
            if let Some(part) = list.get_mut(*at) {
                *part = new.as_str().map_or_default(escape_text);
            }
        }
        let empty = list.iter().all(String::is_empty);
        match first {
            Some(at) if empty && name == "ORG" => {
                self.dropped.insert(at);
            }
            Some(at) => self.set_value(card, at, &list.join(";")),
            None if empty => {}
            None => self.added.push(format!("{name}:{}", list.join(";"))),
        }
    }

    /// Sets the value of the line of `name` at `chosen` (ruling 3) to `new`: a null removes it, and none gets a new
    /// line.
    fn set_chosen(&mut self, card: &Card<'_>, name: &str, chosen: Option<usize>, new: &Value) {
        let at = chosen.and_then(|nth| card.named(name).get(nth).copied());
        match (at, new.as_str()) {
            (Some(at), Some(text)) => self.set_value(card, at, &escape_text(text)),
            (Some(at), None) => {
                self.dropped.insert(at);
            }
            (None, Some(text)) => self.added.push(format!("{name}:{}", escape_text(text))),
            (None, None) => {}
        }
    }

    /// Sets the kind: a group has the kind line of `version`, an individual none.
    fn set_kind(&mut self, card: &Card<'_>, group: bool, version: VCardVersion) {
        let mut found = card.named("KIND");
        found.extend(card.named(APPLE_KIND));
        found.sort_unstable();
        let mut found = found.into_iter();
        match (found.next(), group) {
            (Some(first), true) => {
                self.replaced.insert(first, kind_line(version));
            }
            (Some(first), false) => {
                self.dropped.insert(first);
            }
            (None, true) => self.added.push(kind_line(version)),
            (None, false) => {}
        }
        self.dropped.extend(found);
    }
}

/// The merge of `current` into `raw`, whose index values are `stored` (ruling 6).
///
/// # Errors
/// 400 `valid-address-data` for a stored text that does not parse or whose BEGIN and END lines do not pair.
pub fn merge(raw: &str, stored: &IndexValues, current: &IndexValues) -> Result<String, DavError> {
    let changed: Vec<&'static str> =
        current.0.keys().copied().filter(|key| plain(stored.0.get(key)) != plain(current.0.get(key))).collect();
    if changed.iter().all(|key| *key == "uid") {
        return Ok(raw.to_string());
    }
    let parsed = parse_card(raw)?;
    let version = parsed.version().unwrap_or_default();
    let lines = content_lines(raw);
    let all = blocks(&lines).ok_or_else(invalid_card)?;
    let root = all.first().filter(|root| root.name == "VCARD" && root.depth == 0).ok_or_else(invalid_card)?;
    let card = Card { lines: &lines, own: own_lines(&lines, root) };
    let new = |key: &str| plain(current.0.get(key));
    let mut plan = Plan::default();
    let has = |key: &str| changed.contains(&key);
    if has("fullName") {
        plan.set_single(&card, "FN", &new("fullName"));
    }
    if has("familyName") || has("givenName") {
        let (family, given) = (new("familyName"), new("givenName"));
        let mut edits = Vec::new();
        if has("familyName") {
            edits.push((0, &family));
        }
        if has("givenName") {
            edits.push((1, &given));
        }
        plan.set_part(&card, "N", &edits, 5);
    }
    if has("email") {
        plan.set_chosen(&card, "EMAIL", chosen(&parsed, &VCardProperty::Email), &new("email"));
    }
    if has("phone") {
        plan.set_chosen(&card, "TEL", chosen(&parsed, &VCardProperty::Tel), &new("phone"));
    }
    if has("org") {
        let org = new("org");
        plan.set_part(&card, "ORG", &[(0, &org)], 1);
    }
    if has("title") {
        plan.set_single(&card, "TITLE", &new("title"));
    }
    if has("note") {
        plan.set_single(&card, "NOTE", &new("note"));
    }
    if has("kind") {
        plan.set_kind(&card, text_of(current, "kind") == "group", version);
    }
    let mut out = String::with_capacity(raw.len() + 256);
    for (at, line) in lines.iter().enumerate() {
        if at == root.end {
            for added in &plan.added {
                out.push_str(&fold(added));
            }
        }
        if plan.dropped.contains(&at) {
            continue;
        }
        match plan.replaced.get(&at) {
            Some(text) => out.push_str(&fold(text)),
            None => out.push_str(&line.raw),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_split_at_each_unescaped_semicolon() {
        assert_eq!(parts("A\\;B;C;;"), ["A\\;B", "C", "", ""]);
        assert_eq!(parts("A\\\\;B"), ["A\\\\", "B"]);
        assert_eq!(parts(""), [""]);
    }
}
