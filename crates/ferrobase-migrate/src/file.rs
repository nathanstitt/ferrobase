//! The migration file (spec section 7): [`render`] writes it, [`parse`] reads it back.
//!
//! ```sql
//! -- ferrobase migration, format 1
//! -- up
//! -- This step loses the data of: notes_old
//! CREATE TABLE ...;
//! -- down
//! -- This step loses the data of: notes_notes.pinned
//! -- This step reads text that is valid JSON as JSON, not as a string: notes_notes.data
//! DROP TABLE ...;
//! ```
//!
//! - The first line is the header with the format number. Each section marker is a whole line,
//!   `-- up` or `-- down`; the `-- down` section is optional. With no down section, `render` writes a
//!   comment that says why.
//! - `render` is deterministic: each statement as given, followed by `\n`; the file ends with `\n`.
//! - `parse` scans the text with SQLite's quoting rules, so a marker inside a string, a quoted
//!   identifier or a block comment, or after code on its line, is not a marker. It splits each section
//!   into statements at the `;` tokens of [`crate::lex`] that are not inside a trigger body: in a
//!   `CREATE TRIGGER`, `BEGIN` and `CASE` open a block that `END` closes. Each statement is its exact
//!   text, from its first token to its `;`; comments between statements are dropped.
//! - `parse` refuses: no header; another format number; a line that is nearly a marker or the header
//!   (`--down`, `  -- down`, `-- Down`: as a comment it would put the down statements into the up
//!   section); no `-- up`; SQL between the header and `-- up`; a `-- down` before `-- up`; a second `-- up` or `-- down`; a string, quoted identifier or
//!   block comment with no end; a statement with no `;`; and a statement that the runner owns:
//!   `BEGIN`, `COMMIT`, `END`, `ROLLBACK`, `SAVEPOINT`, `RELEASE` (the runner runs every migration in
//!   one transaction),
//!   `VACUUM` (it cannot run in a transaction), `ATTACH` and `DETACH` (a migration changes only the
//!   main database), and `PRAGMA` (the runner manages foreign keys).
//! - A whole line at the top level that starts with `-- This step moves the files of: ` or `-- This step frees the files
//!   of: ` is a file step of its section ([`crate::FileStep`]); `render` writes them after the loss lines. `parse`
//!   refuses such a line of the wrong form, one outside the two sections, one between the lines of a statement, and a
//!   line that is nearly a step (indented, another case, other spaces), as it refuses a near marker.
//! - A down that makes documents again (a yjs field that the up dropped) has the comment line
//!   `-- In this step each row gets a new, empty document: ` before its steps: the old documents do not come back.
use crate::{
    file_steps::FileStep,
    generate::{Down, Migration},
    lex::{self, LexError, Token, TokenKind},
};

/// The file format that this version writes and reads.
pub const FORMAT: u32 = 1;

const HEADER: &str = "-- ferrobase migration, format ";
const UP: &str = "-- up";
const DOWN: &str = "-- down";
const LOSES: &str = "-- This step loses the data of: ";
const READS_JSON: &str = "-- This step reads text that is valid JSON as JSON, not as a string: ";
const NEW_DOCUMENTS: &str = "-- In this step each row gets a new, empty document: ";

/// The statements of a migration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMigration {
    /// The statements of the up section, each with its `;`.
    pub up: Vec<String>,
    /// The statements of the down section, or `None` when the file has none.
    pub down: Option<Vec<String>>,
    /// The file steps of the up section, in file order.
    pub up_files: Vec<FileStep>,
    /// The file steps of the down section, in file order.
    pub down_files: Vec<FileStep>,
    /// The entries of the loss lines of the down section, in file order: the byte offset of the line, and `table` or
    /// `table.column`.
    pub down_loses: Vec<(usize, String)>,
}

/// Why a migration file was refused. A line number counts from 1.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FileError {
    /// The first line is not the header.
    #[error("the migration does not start with the line \"{HEADER}{FORMAT}\"")]
    NoHeader,
    /// The header names another format.
    #[error("the migration has format {found}; this version of Ferrobase reads format {FORMAT}")]
    UnknownFormat {
        /// The format as written.
        found: String,
    },
    /// No `-- up` line.
    #[error("the migration has no line \"{UP}\"")]
    NoUp,
    /// SQL between the header and `-- up`.
    #[error("line {line}: the migration has SQL before \"{UP}\"")]
    TextBeforeUp {
        /// The line of the SQL.
        line: usize,
    },
    /// `-- down` before `-- up`.
    #[error("line {line}: \"{DOWN}\" comes before \"{UP}\"")]
    DownBeforeUp {
        /// The line of `-- down`.
        line: usize,
    },
    /// A second marker of a section.
    #[error("line {line}: the migration has a second \"{marker}\"")]
    SecondMarker {
        /// The line of the second marker.
        line: usize,
        /// The marker.
        marker: &'static str,
    },
    /// A line that is nearly a marker or the header: another case, or other spaces.
    #[error("line {line}: \"{found}\" is nearly the line \"{marker}\"; write the marker exactly")]
    NearMarker {
        /// The line.
        line: usize,
        /// The line as written, without the spaces around it.
        found: String,
        /// The exact marker.
        marker: String,
    },
    /// A string, quoted identifier or comment with no end.
    #[error("line {line}: the {what} has no end")]
    Unterminated {
        /// The line where it starts.
        line: usize,
        /// `string`, `quoted identifier` or `comment`.
        what: &'static str,
    },
    /// A statement with no `;` at its end.
    #[error("line {line}: the statement has no ; at its end")]
    NoSemicolon {
        /// The line where the statement starts.
        line: usize,
    },
    /// A statement that a migration cannot contain.
    #[error("line {line}: a migration cannot contain {keyword}; {reason}")]
    Forbidden {
        /// The line of the statement.
        line: usize,
        /// The statement's first word, in upper case.
        keyword: String,
        /// Why.
        reason: &'static str,
    },
    /// A file step line of the wrong form, or outside the up and down sections.
    #[error(
        "line {line}: the file step \"{found}\" must be \"-- This step moves the files of: <collection>.<field> to <collection>.<field>\" or \"-- This step frees the files of: <collection>.<field>\", inside a section"
    )]
    BadFileStep {
        /// The line.
        line: usize,
        /// The line as written.
        found: String,
    },
    /// A line that is nearly a file step: indented, another case or other spaces.
    #[error(
        "line {line}: \"{found}\" is nearly a file step; write \"-- This step moves the files of: \" or \"-- This step frees the files of: \" exactly, at the start of the line"
    )]
    NearFileStep {
        /// The line.
        line: usize,
        /// The line as written, without the spaces around it.
        found: String,
    },
    /// A file step between the lines of a statement: it runs after the whole section, so its place there means nothing.
    #[error("line {line}: a file step is inside a statement; put it between statements (it runs after the SQL of the section)")]
    FileStepInStatement {
        /// The line of the step.
        line: usize,
    },
    /// A section that does not tokenize.
    #[error("line {line}: the SQL cannot be read")]
    Lex {
        /// The line of the section's start.
        line: usize,
        /// The tokenizer's error.
        #[source]
        source: LexError,
    },
}

/// Text for a comment line: each control character (a newline would end the comment and start a
/// statement line) becomes a space. A table name read from a hand-written database can hold one.
fn comment_text(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// The text of a migration file. The same migration always gives the same bytes.
#[must_use]
pub fn render(migration: &Migration) -> String {
    let mut out = format!("{HEADER}{FORMAT}\n{UP}\n");
    let loses = |out: &mut String, loses: &[String]| {
        if !loses.is_empty() {
            out.push_str(&format!("{LOSES}{}\n", comment_text(&loses.join(", "))));
        }
    };
    let steps = |out: &mut String, steps: &[FileStep]| {
        for step in steps {
            out.push_str(&step.line());
            out.push('\n');
        }
    };
    loses(&mut out, &migration.loses_on_up);
    steps(&mut out, &migration.files_on_up);
    for statement in &migration.up {
        out.push_str(statement);
        out.push('\n');
    }
    match &migration.down {
        Down::Statements(statements) => {
            out.push_str(DOWN);
            out.push('\n');
            loses(&mut out, &migration.loses_on_down);
            if !migration.reads_json_on_down.is_empty() {
                out.push_str(&format!("{READS_JSON}{}\n", comment_text(&migration.reads_json_on_down.join(", "))));
            }
            // A down that adds a yjs field again cannot bring back the documents that the up dropped.
            let new_documents: Vec<String> = migration
                .files_on_down
                .iter()
                .filter_map(|step| match step {
                    FileStep::Documents(field) => Some(field.to_string()),
                    _ => None,
                })
                .collect();
            if !new_documents.is_empty() {
                out.push_str(&format!("{NEW_DOCUMENTS}{}\n", comment_text(&new_documents.join(", "))));
            }
            steps(&mut out, &migration.files_on_down);
            for statement in statements {
                out.push_str(statement);
                out.push('\n');
            }
        }
        Down::Omitted(reason) => out.push_str(&format!("-- This migration has no down section: {}\n", comment_text(reason))),
    }
    out
}

/// The line of a byte offset, from 1.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// The marker that a line nearly is: `--`, any spaces, `up` or `down` in any case, any spaces, with
/// spaces before it, and not the exact marker. Such a line, taken as a comment, would put the down
/// statements into the up section.
fn near_marker(line: &str) -> Option<&'static str> {
    let rest = line.trim().strip_prefix("--")?;
    match rest.trim().to_ascii_lowercase().as_str() {
        "up" => Some(UP),
        "down" => Some(DOWN),
        _ => None,
    }
}

/// A section marker: (marker, offset of the line, offset after the line).
type Marker = (&'static str, usize, usize);

/// What [`markers`] finds: the section markers, the file steps as (offset of the line, step), and the entries of the
/// loss lines as (offset of the line, `table` or `table.column`).
type Found = (Vec<Marker>, Vec<(usize, FileStep)>, Vec<(usize, String)>);

/// The section markers of the text after the header: each `-- up` or `-- down` that is a whole line
/// at the top level; and the file steps, each a whole line at the top level.
fn markers(text: &str, from: usize) -> Result<Found, FileError> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut steps = Vec::new();
    let mut loses = Vec::new();
    let mut i = from;
    let mut line_start = true;
    while i < bytes.len() {
        if line_start {
            let end = text[i..].find('\n').map_or(text.len(), |offset| i + offset);
            let line = text[i..end].trim_end();
            if let Some(entries) = line.strip_prefix(LOSES) {
                loses.extend(entries.split(',').map(str::trim).filter(|entry| !entry.is_empty()).map(|entry| (i, entry.to_string())));
            }
            if line == UP || line == DOWN {
                found.push((if line == UP { UP } else { DOWN }, i, (end + 1).min(text.len())));
                i = end + 1;
                continue;
            }
            if let Some(marker) = near_marker(line) {
                return Err(FileError::NearMarker { line: line_of(text, i), found: line.trim().to_string(), marker: marker.to_string() });
            }
            if FileStep::is_step_line(line) {
                let step =
                    FileStep::parse_line(line).ok_or_else(|| FileError::BadFileStep { line: line_of(text, i), found: line.to_string() })?;
                steps.push((i, step));
            } else if FileStep::is_near_step_line(line) {
                return Err(FileError::NearFileStep { line: line_of(text, i), found: line.trim().to_string() });
            }
        }
        line_start = false;
        let unterminated = |what| FileError::Unterminated { line: line_of(text, i), what };
        match bytes[i] {
            b'\n' => {
                line_start = true;
                i += 1;
            }
            b'\'' | b'"' | b'`' | b'[' => {
                let (close, what) = match bytes[i] {
                    b'\'' => (b'\'', "string"),
                    b'[' => (b']', "quoted identifier"),
                    other => (other, "quoted identifier"),
                };
                let mut j = i + 1;
                loop {
                    match bytes.get(j) {
                        None => return Err(unterminated(what)),
                        Some(&b) if b == close && close != b']' && bytes.get(j + 1) == Some(&close) => j += 2,
                        Some(&b) if b == close => break,
                        Some(_) => j += 1,
                    }
                }
                i = j + 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => i = text[i..].find('\n').map_or(text.len(), |offset| i + offset),
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = text[i + 2..].find("*/").map(|offset| i + 2 + offset + 2).ok_or_else(|| unterminated("comment"))?;
            }
            _ => i += 1,
        }
    }
    Ok((found, steps, loses))
}

/// The statements that a migration cannot contain, and why.
const FORBIDDEN: [(&str, &str); 10] = [
    ("BEGIN", "the runner runs every migration in one transaction"),
    ("COMMIT", "the runner runs every migration in one transaction"),
    ("END", "the runner runs every migration in one transaction"),
    ("ROLLBACK", "the runner runs every migration in one transaction"),
    ("SAVEPOINT", "the runner runs every migration in one transaction"),
    ("RELEASE", "the runner runs every migration in one transaction"),
    ("VACUUM", "it cannot run inside a transaction"),
    ("ATTACH", "a migration changes only the main database"),
    ("DETACH", "a migration changes only the main database"),
    ("PRAGMA", "the runner manages foreign keys"),
];

/// True when the statement that starts with these tokens is `CREATE [TEMP|TEMPORARY] TRIGGER`.
fn is_trigger(tokens: &[Token<'_>]) -> bool {
    let words: Vec<&Token<'_>> = tokens.iter().take(3).collect();
    match words.as_slice() {
        [create, temp, trigger, ..] if create.is_word("CREATE") && (temp.is_word("TEMP") || temp.is_word("TEMPORARY")) => {
            trigger.is_word("TRIGGER")
        }
        [create, trigger, ..] => create.is_word("CREATE") && trigger.is_word("TRIGGER"),
        _ => false,
    }
}

/// The statements of one section `text[from..to]`, each as the span `(start, end)` of `text`, its `;` included.
fn statements(text: &str, from: usize, to: usize) -> Result<Vec<(usize, usize)>, FileError> {
    let section = &text[from..to];
    let tokens = lex::tokenize(section).map_err(|source| FileError::Lex { line: line_of(text, from), source })?;
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        let first = *start.get_or_insert(index);
        let trigger = is_trigger(&tokens[first..]);
        if index == first {
            if token.kind == TokenKind::Semicolon {
                start = None;
                continue;
            }
            if let Some((keyword, reason)) = FORBIDDEN.iter().find(|(keyword, _)| token.is_word(keyword)) {
                return Err(FileError::Forbidden { line: line_of(text, from + token.start), keyword: (*keyword).to_string(), reason });
            }
        }
        if trigger && (token.is_word("BEGIN") || token.is_word("CASE")) {
            depth += 1;
        } else if trigger && token.is_word("END") {
            depth = depth.saturating_sub(1);
        } else if token.kind == TokenKind::Semicolon && depth == 0 {
            out.push((from + tokens[first].start, from + token.start + 1));
            start = None;
        }
    }
    if let Some(first) = start {
        return Err(FileError::NoSemicolon { line: line_of(text, from + tokens[first].start) });
    }
    Ok(out)
}

/// Reads a migration file.
///
/// # Errors
///
/// Each refusal of the module documentation.
pub fn parse(text: &str) -> Result<ParsedMigration, FileError> {
    let header_end = text.find('\n').unwrap_or(text.len());
    let header = text[..header_end].trim_end();
    match header.strip_prefix(HEADER) {
        Some(number) if number == FORMAT.to_string() => {}
        Some(number) => return Err(FileError::UnknownFormat { found: number.to_string() }),
        None => {
            let found = header.trim();
            let near =
                found.strip_prefix("--").is_some_and(|rest| rest.trim_start().to_ascii_lowercase().starts_with("ferrobase migration"));
            if near {
                return Err(FileError::NearMarker { line: 1, found: found.to_string(), marker: format!("{HEADER}{FORMAT}") });
            }
            return Err(FileError::NoHeader);
        }
    }
    let body = (header_end + 1).min(text.len());
    let (found, steps, loses) = markers(text, body)?;
    let mut up: Option<(usize, usize)> = None;
    let mut down: Option<(usize, usize)> = None;
    for (marker, line, after) in &found {
        let line_number = line_of(text, *line);
        match (*marker, up, down) {
            (UP, None, None) => up = Some((*line, *after)),
            (UP, _, _) => return Err(FileError::SecondMarker { line: line_number, marker: UP }),
            (_, None, _) => return Err(FileError::DownBeforeUp { line: line_number }),
            (_, Some(_), Some(_)) => return Err(FileError::SecondMarker { line: line_number, marker: DOWN }),
            (_, Some(_), None) => down = Some((*line, *after)),
        }
    }
    let Some((up_line, up_after)) = up else { return Err(FileError::NoUp) };
    let before = lex::tokenize(&text[body..up_line]).map_err(|source| FileError::Lex { line: line_of(text, body), source })?;
    if let Some(token) = before.first() {
        return Err(FileError::TextBeforeUp { line: line_of(text, body + token.start) });
    }
    let up_end = down.map_or(text.len(), |(line, _)| line);
    let up_spans = statements(text, up_after, up_end)?;
    let down_spans = down.map(|(_, after)| statements(text, after, text.len())).transpose()?;
    let (mut up_files, mut down_files) = (Vec::new(), Vec::new());
    for (at, step) in steps {
        let inside = |spans: &[(usize, usize)]| spans.iter().any(|(start, end)| *start < at && at < *end);
        if inside(&up_spans) || down_spans.as_deref().is_some_and(inside) {
            return Err(FileError::FileStepInStatement { line: line_of(text, at) });
        }
        match down {
            _ if at < up_after => {
                return Err(FileError::BadFileStep { line: line_of(text, at), found: step.line() });
            }
            Some((_, down_after)) if at >= down_after => down_files.push(step),
            _ => up_files.push(step),
        }
    }
    let texts = |spans: Vec<(usize, usize)>| spans.into_iter().map(|(start, end)| text[start..end].to_string()).collect::<Vec<_>>();
    let down_loses = down.map_or_else(Vec::new, |(_, down_after)| loses.into_iter().filter(|(at, _)| *at >= down_after).collect());
    Ok(ParsedMigration { up: texts(up_spans), down: down_spans.map(texts), up_files, down_files, down_loses })
}

/// The exact text of the `-- down` section of a file (after the marker line, to the end), or `None` when the file has no
/// such section. The ledger keeps this text, so that a migration can be reversed when its file is gone.
///
/// # Errors
///
/// The refusals of [`parse`]: a text that is no migration file has no section to give.
pub fn down_section(text: &str) -> Result<Option<String>, FileError> {
    parse(text)?;
    let body = (text.find('\n').unwrap_or(text.len()) + 1).min(text.len());
    let (found, ..) = markers(text, body)?;
    Ok(found.iter().find(|(marker, ..)| *marker == DOWN).map(|(_, _, after)| text[*after..].to_string()))
}

/// Reads a stored down section with the rules of [`parse`]: the statements and the file steps of the section.
///
/// # Errors
///
/// The refusals of [`parse`]; a line number counts the lines of `section` from 1.
pub fn parse_down(section: &str) -> Result<(Vec<String>, Vec<FileStep>), FileError> {
    let (parsed, _) = parse_section(section)?;
    Ok((parsed.down.unwrap_or_default(), parsed.down_files))
}

/// Reads a stored down section as the down of a file: the result and the length of the text that is added in front of
/// the section (the header, `-- up` and `-- down`). A line number of an error counts the lines of `section`.
fn parse_section(section: &str) -> Result<(ParsedMigration, usize), FileError> {
    const ADDED_LINES: usize = 3;
    let prefix = format!("{HEADER}{FORMAT}\n{UP}\n{DOWN}\n");
    let parsed = parse(&format!("{prefix}{section}")).map_err(|error| error.before_lines(ADDED_LINES))?;
    Ok((parsed, prefix.len()))
}

/// The entries of the loss lines of a stored down section, each with the byte offset of its line in `section`.
///
/// # Errors
///
/// The refusals of [`parse_down`].
pub(crate) fn down_loss_entries(section: &str) -> Result<Vec<(usize, String)>, FileError> {
    let (parsed, added) = parse_section(section)?;
    Ok(parsed.down_loses.into_iter().map(|(at, entry)| (at.saturating_sub(added), entry)).collect())
}

impl FileError {
    /// The error with each line number moved up by `count` lines, for a text that was read with `count` lines added.
    fn before_lines(mut self, count: usize) -> FileError {
        match &mut self {
            FileError::TextBeforeUp { line }
            | FileError::DownBeforeUp { line }
            | FileError::SecondMarker { line, .. }
            | FileError::NearMarker { line, .. }
            | FileError::Unterminated { line, .. }
            | FileError::NoSemicolon { line }
            | FileError::Forbidden { line, .. }
            | FileError::BadFileStep { line, .. }
            | FileError::NearFileStep { line, .. }
            | FileError::FileStepInStatement { line }
            | FileError::Lex { line, .. } => *line = line.saturating_sub(count),
            _ => {}
        }
        self
    }
}
