//! One message of a build with a stable code and, when known, the place it is about.
use rolldown_error::{BuildDiagnostic, DiagnosticOptions};
use std::{fmt, path::Path};

/// A warning or an error of a build, in a form that a program can read: a stable `code`, the `message`,
/// and the file (relative to the app, with `/`), line and column when they are known. `line` and `column`
/// both count from 1, and `column` counts characters (Unicode scalar values), not bytes and not UTF-16 units.
///
/// Its `Display` is the text for a person: `file:line:column: message`, with the parts that are known.
/// The JSON form leaves out the fields that are not known.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Diagnostic {
    /// A stable name in `snake_case` for the kind of the message (see the table in the README).
    pub code: String,
    /// What is wrong, with no place in front of it.
    pub message: String,
    /// The file that the message is about, relative to the app.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The line in the file, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// The column in the line, from 1, in characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

impl Diagnostic {
    /// A message with no place.
    #[must_use]
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), file: None, line: None, column: None }
    }

    /// The same message about `file`.
    #[must_use]
    pub fn in_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    /// The same message about a line and a column of its file.
    #[must_use]
    pub fn at(mut self, line: usize, column: usize) -> Self {
        self.line = Some(line);
        self.column = Some(column);
        self
    }

    /// The diagnostic of Rolldown, with its place relative to `app`. The code is `syntax_error`,
    /// `unresolved_import` or `missing_export` for those three kinds, and the lower case of Rolldown's kind
    /// for any other. An unresolved import of a package that the app can lack also tells how to add it
    /// ([`crate::resolve::missing_package_hint`]).
    pub(crate) fn from_rolldown(diagnostic: &BuildDiagnostic, app: &Path) -> Self {
        let options = DiagnosticOptions { cwd: app.to_path_buf() };
        let kind = diagnostic.kind().to_string();
        let code = match kind.as_str() {
            "PARSE_ERROR" => "syntax_error".to_string(),
            other => other.to_ascii_lowercase(),
        };
        let mut message = diagnostic.to_message_with(&options).replace('\n', " ");
        if kind == "UNRESOLVED_IMPORT"
            && let Some(hint) = diagnostic.exporter().as_deref().and_then(crate::resolve::missing_package_hint)
        {
            message.push_str(&format!("; {hint}"));
        }
        let mut found = Self::new(code, message);
        match diagnostic.to_diagnostic_with(&options).get_primary_location() {
            Some((file, line, column, _)) => {
                found.file = Some(file);
                found.line = Some(line);
                found.column = Some(column + 1);
            }
            None => found.file = diagnostic.id().map(|id| options.stabilize_path(id)),
        }
        found
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut message = self.message.as_str();
        match (&self.file, self.line, self.column) {
            // A message with no line that begins with its file already names the place.
            (Some(file), None, _) if message.starts_with(file.as_str()) => {}
            (Some(file), None, _) => write!(f, "{file}: ")?,
            // With a line, the place always comes first; a `file: ` that the message begins with is dropped, so that
            // the file is named once.
            (Some(file), Some(line), column) => {
                message = message.strip_prefix(&format!("{file}: ")).unwrap_or(message);
                match column {
                    Some(column) => write!(f, "{file}:{line}:{column}: ")?,
                    None => write!(f, "{file}:{line}: ")?,
                }
            }
            (None, ..) => {}
        }
        f.write_str(message)
    }
}

/// Whether `c` must not reach a terminal as it is: a control character (C0, DEL, C1), or a format character that
/// changes the order of a line or hides text. These format characters are the bidi controls (U+061C, U+200E,
/// U+200F, U+202A to U+202E, U+2066 to U+2069) and the zero-width characters (U+200B to U+200D, U+2060 to U+2064,
/// U+FEFF). The set is not the whole Unicode category Cf: the standard library has no table of categories, and the
/// other Cf characters (for example the soft hyphen, or the tags of U+E0000) do not move or hide the text around them.
#[must_use]
pub fn hides_text(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// `text` for a line of a terminal or a log: each character of [`hides_text`] is escaped as Rust writes it (`\r`,
/// `\u{1b}`, `\u{202e}`). A line of the build holds names and messages from the app's files, which must not move the
/// cursor, change the terminal, or show another name.
#[must_use]
pub fn printable(text: &str) -> String {
    text.chars().fold(String::with_capacity(text.len()), |mut out, c| {
        if c.is_control() {
            out.extend(c.escape_default());
        } else if hides_text(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
        out
    })
}

/// The line and column (both from 1, in characters) of the first quoted use of `specifier` in `source`:
/// the module specifier of an import, an export, a dynamic import or a `require`.
pub(crate) fn locate_specifier(source: &str, specifier: &str) -> Option<(usize, usize)> {
    let at = ['"', '\'', '`'].iter().filter_map(|quote| source.find(&format!("{quote}{specifier}{quote}"))).min()?;
    let before = &source[..at];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |last| last.chars().count()) + 1;
    Some((line, column))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_of_a_diagnostic_starts_with_the_place_that_is_known() {
        let plain = Diagnostic::new("x", "bad");
        assert_eq!(plain.to_string(), "bad");
        let file = plain.clone().in_file("app/a.tsx");
        assert_eq!(file.to_string(), "app/a.tsx: bad");
        assert_eq!(file.clone().at(3, 9).to_string(), "app/a.tsx:3:9: bad");
        assert_eq!(Diagnostic::new("x", "app/a.tsx: bad").in_file("app/a.tsx").to_string(), "app/a.tsx: bad");
    }

    #[test]
    fn a_known_place_is_never_lost_even_when_the_message_begins_with_the_file() {
        let found = Diagnostic::new("x", "app/a.tsx: bad").in_file("app/a.tsx").at(3, 9);
        assert_eq!(found.to_string(), "app/a.tsx:3:9: bad");
        let named = Diagnostic::new("x", "app/a.tsx has a problem").in_file("app/a.tsx").at(3, 9);
        assert_eq!(named.to_string(), "app/a.tsx:3:9: app/a.tsx has a problem");
        // The JSON message is unchanged.
        assert_eq!(serde_json::to_value(&found).unwrap()["message"], "app/a.tsx: bad");
    }

    #[test]
    fn the_json_form_has_no_field_that_is_not_known() {
        let value = serde_json::to_value(Diagnostic::new("x", "bad").in_file("a.css")).unwrap();
        assert_eq!(value, serde_json::json!({"code": "x", "message": "bad", "file": "a.css"}));
    }

    #[test]
    fn a_specifier_is_found_by_line_and_column_of_its_opening_quote() {
        let source = "import a from './a'\nimport thing from './nope'\nconst x = import(\"./nope\")\n";
        assert_eq!(locate_specifier(source, "./nope"), Some((2, 19)));
        assert_eq!(locate_specifier(source, "./a"), Some((1, 15)));
        assert_eq!(locate_specifier(source, "./other"), None);
        assert_eq!(locate_specifier("é = 1; import x from \"./é\"", "./é"), Some((1, 22)));
    }
}
