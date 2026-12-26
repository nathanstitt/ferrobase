//! The scan of the text pieces of a read (`ctx.db.read`, design sections 5 and 2a).
//!
//! Server code writes the text parts of a read statement; Rust puts a fragment between them for each `read.table`,
//! `read.field`, `read.alias` and bound value. The scan reads each text piece on its bytes (it is not a SQL parser) and
//! is conservative, so that a statement names a table only through a fragment, and each fragment holds the read rule
//! of the calling user. The read layer of the authorizer and `sqlite3_stmt_readonly` are the next locks; the scan is
//! the first.
//!
//! The tokens that the scan knows: `'…'` (with `''`), `"…"` (with `""`), `[…]`, `` `…` `` (with ` `` `), `X'…'` (an
//! even count of hex digits), `-- …` (to the newline) and `/* … */`. Every other byte is plain text.
//!
//! [`scan_pieces`] makes two passes, in this order:
//!
//! 1. **The write pass, over all pieces** ([`ScanWhy::Write`], code `forbidden_sql`, reason `read_only`). It refuses a
//!    word, in any ASCII case, outside strings, quoted names and comments, that is one of: `INSERT`, `UPDATE`,
//!    `DELETE`, `REPLACE` (but not when the next non-space byte is `(`: that is the function `replace(…)`), `PRAGMA`,
//!    `ATTACH`, `DETACH`, `VACUUM`, `CREATE`, `DROP`, `ALTER`, `ANALYZE`, `REINDEX`, `BEGIN`, `COMMIT`, `ROLLBACK`,
//!    `SAVEPOINT`, `RELEASE`. `END` is not in the list (`CASE … END`). A column whose bare name is one of these words is
//!    refused too: server code writes it with `read.field`. The pass runs first because a write names its table, and
//!    the name pass would give that table word a plain `invalid_request`.
//! 2. **The pass of each piece** (code `invalid_request`). A NUL byte is refused ([`ScanWhy::NulByte`]): SQLite
//!    stops reading the statement at a NUL, so the scan must not read more than SQLite. A piece must end in plain
//!    text, never inside a string, a quoted name, a blob or a comment ([`ScanWhy::Unterminated`]). The tokens start
//!    by the byte classes of SQLite's own tokenizer, and a byte that starts no token of SQLite is refused
//!    ([`ScanWhy::IllegalByte`]). A parameter mark
//!    outside a string (`?`, `:x`, `@x`, `$x`, `#x`) is refused ([`ScanWhy::ParameterMark`]): Rust binds every value. A
//!    word (a run of `[A-Za-z0-9_$]` and bytes ≥ 0x80), a quoted name or a whole string content that equals, in ASCII
//!    case, a name of [`TableNames`] (a table, a view, or a virtual table module other than `json_each` and
//!    `json_tree`) is refused ([`ScanWhy::TableName`]). A word or a quoted name (not a string) that starts with
//!    `sqlite_`, `pragma_` or `_`, and a string that starts with `pragma_` or `sqlite_`, is refused
//!    ([`ScanWhy::InternalName`]); so a `LIKE '_1%'` pattern passes. A CTE, an alias or a column with such a name is
//!    refused too: that is the price of a check that needs no parser. Comment content is skipped. This pass is the guard
//!    of a `READ` with no column (see `user_read`): no text can name `dbstat`, a `pragma_` table, an fts or an rtree
//!    table, or a schema table of SQLite (`sqlite_master`, `sqlite_schema` and their `temp` forms).
//!
//! Each refusal names the word, the index of the piece and the byte position in the piece.
//!
//! A scan with no refusal also says whether the text can raise an error for the values of a row
//! ([`ScanFacts::can_raise`]). It is an allow-list: a function is raising unless it is total.
use std::collections::BTreeSet;
use std::fmt;

use crate::raw_sql::{ALLOWED_SQL_FUNCTIONS, TOTAL_SQL_FUNCTIONS};

/// The words of a write or of a change of the connection (the write pass). Each is compared in ASCII case.
pub const WRITE_WORDS: [&str; 18] = [
    "insert",
    "update",
    "delete",
    "replace",
    "pragma",
    "attach",
    "detach",
    "vacuum",
    "create",
    "drop",
    "alter",
    "analyze",
    "reindex",
    "begin",
    "commit",
    "rollback",
    "savepoint",
    "release",
];

/// The names that a read cannot write in its text, in lower-case ASCII: the tables and views of the database
/// (`sqlite_schema` and `sqlite_temp_schema`), and the virtual table modules of the connection (`PRAGMA module_list`)
/// except `json_each` and `json_tree`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableNames {
    schema: BTreeSet<String>,
    modules: BTreeSet<String>,
}

impl TableNames {
    /// The tables and views `names`, each in lower-case ASCII, with no module.
    pub fn new<I: IntoIterator<Item = S>, S: AsRef<str>>(names: I) -> Self {
        Self { schema: names.into_iter().map(|name| name.as_ref().to_ascii_lowercase()).collect(), modules: BTreeSet::new() }
    }

    /// These names with the virtual table modules `modules`, each in lower-case ASCII; `json_each` and `json_tree` are
    /// left out: a read may name them.
    #[must_use]
    pub fn with_modules<I: IntoIterator<Item = S>, S: AsRef<str>>(mut self, modules: I) -> Self {
        for module in modules {
            let lower = module.as_ref().to_ascii_lowercase();
            if lower != "json_each" && lower != "json_tree" {
                self.modules.insert(lower);
            }
        }
        self
    }

    /// True when `name` equals, in ASCII case, a table, a view or a module of the set.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        self.schema.contains(&lower) || self.modules.contains(&lower)
    }

    /// True when `name` equals, in ASCII case, a table or a view of the schema (not a module).
    #[must_use]
    pub fn in_schema(&self, name: &str) -> bool {
        self.schema.contains(&name.to_ascii_lowercase())
    }
}

/// Why the scan refused a piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanWhy {
    /// The piece ends inside a string, a quoted name, a blob or a comment, or a blob holds a bad hex text.
    Unterminated,
    /// A parameter mark outside a string.
    ParameterMark,
    /// A word, a quoted name or a string content equal to a table or view name.
    TableName,
    /// A word or a quoted name that starts with `sqlite_`, `pragma_` or `_`, or a string that starts with `pragma_` or `sqlite_`.
    InternalName,
    /// A NUL byte: SQLite stops reading the statement there, so the scan must not read past it.
    NulByte,
    /// A byte that starts no token of SQLite.
    IllegalByte,
    /// A write word (the write pass).
    Write,
}

impl ScanWhy {
    /// The error code of the refusal: `forbidden_sql` for a write, else `invalid_request`.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Write => "forbidden_sql",
            Self::Unterminated | Self::ParameterMark | Self::TableName | Self::InternalName | Self::NulByte | Self::IllegalByte => {
                "invalid_request"
            }
        }
    }

    /// The reason of the refusal: `read_only` for a write, else none.
    #[must_use]
    pub const fn reason(self) -> Option<&'static str> {
        match self {
            Self::Write => Some("read_only"),
            Self::Unterminated | Self::ParameterMark | Self::TableName | Self::InternalName | Self::NulByte | Self::IllegalByte => None,
        }
    }
}

/// A refusal of the scan: the word, the index of the piece and the byte position of the word in the piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRefusal {
    /// The index of the text piece in the piece list.
    pub piece: usize,
    /// The byte position of the word in its piece.
    pub at: usize,
    /// The word as written (for [`ScanWhy::Unterminated`], the opening of the token, or the whole bad blob).
    pub word: String,
    /// Why the scan refused it.
    pub why: ScanWhy,
}

impl fmt::Display for ScanRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let because = match self.why {
            ScanWhy::Unterminated => {
                "is not closed in its piece, or is a bad blob: a text piece must end outside a string, a quoted name and a comment"
            }
            ScanWhy::ParameterMark => "is a parameter mark: put each value in a ${} of read.sql",
            ScanWhy::TableName => "is the name of a table or view: read a table only through read.table",
            ScanWhy::InternalName => "starts with sqlite_, pragma_ or _, the names of internal tables",
            ScanWhy::NulByte => "is a NUL byte: SQLite stops reading the statement there",
            ScanWhy::IllegalByte => "is a character that starts no token of SQLite",
            ScanWhy::Write => "is a write word: a read runs read statements only (write a column of that name with read.field)",
        };
        write!(f, "the word \"{}\" of piece {} at byte {} {because}", self.word, self.piece, self.at)
    }
}

impl std::error::Error for ScanRefusal {}

/// What [`scan_pieces`] found in the text of a statement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanFacts {
    /// True when the text holds a construct that can give an error for the values of a row: then each fragment of the
    /// statement needs a barrier.
    pub can_raise: bool,
}

/// The operators that are words and can raise (`LIKE` and `GLOB` on a long pattern, `REGEXP` and `MATCH` always).
const RAISING_WORDS: [&str; 4] = ["like", "glob", "regexp", "match"];

/// The table-valued functions: `x IN json_each` calls one with no parenthesis.
const TABLE_FUNCTIONS: [&str; 4] = ["json_each", "json_tree", "jsonb_each", "jsonb_tree"];

/// The words of SQL that a `(` can follow and that name no function.
const WORDS_BEFORE_PARENTHESIS: [&str; 29] = [
    "all",
    "and",
    "as",
    "between",
    "by",
    "case",
    "cast",
    "distinct",
    "else",
    "except",
    "exists",
    "filter",
    "from",
    "having",
    "in",
    "intersect",
    "is",
    "join",
    "limit",
    "materialized",
    "not",
    "offset",
    "on",
    "or",
    "over",
    "then",
    "union",
    "when",
    "where",
];

fn one_of(word: &str, list: &[&str]) -> bool {
    list.iter().any(|listed| word.eq_ignore_ascii_case(listed))
}

/// True when the statement of `pieces` can give an error for the values of a row. It can when the text holds:
///
/// - a call of a function that is not on [`TOTAL_SQL_FUNCTIONS`] (a word or a quoted name before `(`);
/// - `LIKE`, `GLOB`, `REGEXP`, `MATCH`, `||`, `->` or `->>`;
/// - the name of a table-valued function, also as a string (`x IN 'json_each'`);
/// - a `SELECT` or a `VALUES` inside parentheses: an error of a subquery (its `LIMIT`, a window frame, a record that is
///   too long) comes only when the subquery runs.
///
/// Each other error of SQLite comes from the prepare or does not depend on a row. The pieces are read as one text, with
/// white space between each two, so a name and its `(` can be in two pieces.
fn can_raise(pieces: &[&str]) -> bool {
    let mut depth = 0_usize;
    // The word or the quoted name just before, over white space and comments: a `(` after it calls it.
    let mut callee: Option<String> = None;
    for text in pieces {
        for (at, token) in Tokens::new(text).map_while(Result::ok) {
            let rest = text.get(at..).unwrap_or_default();
            match token {
                Token::Plain if is_trivia(rest) => continue,
                Token::Word(word) => {
                    let subquery = depth > 0 && one_of(word, &["select", "values"]);
                    if subquery || one_of(word, &RAISING_WORDS) || one_of(word, &TABLE_FUNCTIONS) {
                        return true;
                    }
                    callee = (!one_of(word, &WORDS_BEFORE_PARENTHESIS)).then(|| word.to_ascii_lowercase());
                    continue;
                }
                Token::Name(name) => {
                    if one_of(&name, &TABLE_FUNCTIONS) {
                        return true;
                    }
                    callee = Some(name.to_ascii_lowercase());
                    continue;
                }
                Token::Text(content) if one_of(&content, &TABLE_FUNCTIONS) => return true,
                Token::Plain if rest.starts_with("||") || rest.starts_with("->") => return true,
                Token::Plain if rest.starts_with('(') => {
                    if callee.take().is_some_and(|name| !TOTAL_SQL_FUNCTIONS.contains(&name.as_str())) {
                        return true;
                    }
                    depth = depth.saturating_add(1);
                }
                Token::Plain if rest.starts_with(')') => depth = depth.saturating_sub(1),
                Token::Text(_) | Token::Mark(_) | Token::Plain => {}
            }
            callee = None;
        }
    }
    false
}

/// True when a quoted name is the name of a function that a statement may call and that can raise.
pub(crate) fn names_raising_function(name: &str) -> bool {
    one_of(name, &TABLE_FUNCTIONS) || (one_of(name, ALLOWED_SQL_FUNCTIONS) && !one_of(name, TOTAL_SQL_FUNCTIONS))
}

/// True when the [`Token::Plain`] at the start of `rest` is white space or a comment, which SQLite skips.
fn is_trivia(rest: &str) -> bool {
    rest.bytes().next().is_some_and(is_space_byte) || rest.starts_with('\u{feff}') || rest.starts_with("--") || rest.starts_with("/*")
}

/// Scans the text pieces of one statement: the write pass over all pieces, then the pass of each piece.
///
/// # Errors
///
/// The first refusal of the write pass, else the first refusal of the pass of the pieces.
pub fn scan_pieces(pieces: &[&str], names: &TableNames) -> Result<ScanFacts, ScanRefusal> {
    for (piece, text) in pieces.iter().enumerate() {
        write_pass(piece, text)?;
    }
    for (piece, text) in pieces.iter().enumerate() {
        scan_piece(piece, text, names)?;
    }
    Ok(ScanFacts { can_raise: can_raise(pieces) })
}

/// The pass of one piece (not the write pass): the end of the piece, the parameter marks and the names.
///
/// # Errors
///
/// The first token of the piece that the scan refuses.
pub(crate) fn scan_piece(piece: usize, text: &str, names: &TableNames) -> Result<(), ScanRefusal> {
    if let Some(at) = text.find('\0') {
        return Err(ScanRefusal { piece, at, word: "\\0".to_owned(), why: ScanWhy::NulByte });
    }
    for token in Tokens::new(text) {
        let (at, token) = token.map_err(|open| ScanRefusal { piece, at: open.at, word: open.word, why: open.why })?;
        let refuse = |word: &str, why| ScanRefusal { piece, at, word: word.to_owned(), why };
        match token {
            Token::Mark(mark) => return Err(refuse(mark, ScanWhy::ParameterMark)),
            Token::Word(name) => name_check(name, names).map_or(Ok(()), |why| Err(refuse(name, why)))?,
            Token::Name(name) => name_check(&name, names).map_or(Ok(()), |why| Err(refuse(&name, why)))?,
            Token::Text(content) if names.contains(&content) => return Err(refuse(&content, ScanWhy::TableName)),
            // SQLite reads a string in a FROM clause as a name: a whole string cannot name a `pragma_` table or a schema
            // table of SQLite (`'sqlite_master'`) either. `_` alone stays allowed in a string (`LIKE '_1%'`).
            Token::Text(content) if internal_string(&content) => {
                return Err(refuse(&content, ScanWhy::InternalName));
            }
            Token::Text(_) | Token::Plain => {}
        }
    }
    Ok(())
}

/// The write pass of one piece. A piece that does not end in plain text stops the pass: the pass of the pieces
/// refuses it.
fn write_pass(piece: usize, text: &str) -> Result<(), ScanRefusal> {
    for token in Tokens::new(text) {
        let Ok((at, Token::Word(word))) = token else {
            if token.is_err() {
                return Ok(());
            }
            continue;
        };
        if is_write_word(word, text.get(at + word.len()..).unwrap_or("")) {
            return Err(ScanRefusal { piece, at, word: word.to_owned(), why: ScanWhy::Write });
        }
    }
    Ok(())
}

/// True when `word` is a write word; `after` is the text that follows it.
fn is_write_word(word: &str, after: &str) -> bool {
    let listed = WRITE_WORDS.iter().any(|write| word.eq_ignore_ascii_case(write));
    listed && !(word.eq_ignore_ascii_case("replace") && after.trim_start_matches(|c: char| c.is_ascii_whitespace()).starts_with('('))
}

/// True for a whole string that starts with `pragma_` or `sqlite_` (ASCII case): SQLite can read it as a name.
fn internal_string(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    lower.starts_with("pragma_") || lower.starts_with("sqlite_")
}

/// Why `name` (a word or a quoted name) is refused, if it is.
pub(crate) fn name_check(name: &str, names: &TableNames) -> Option<ScanWhy> {
    let lower = name.to_ascii_lowercase();
    if names.contains(&lower) {
        Some(ScanWhy::TableName)
    } else if lower.starts_with("sqlite_") || lower.starts_with("pragma_") || lower.starts_with('_') {
        Some(ScanWhy::InternalName)
    } else {
        None
    }
}

/// A token of a piece.
enum Token<'a> {
    /// A run of word bytes.
    Word(&'a str),
    /// The content of a quoted name (`"…"`, `[…]`, `` `…` ``), with the doubled quotes made single.
    Name(String),
    /// The content of a string `'…'`, with the doubled quotes made single.
    Text(String),
    /// A parameter mark and the word bytes that follow it.
    Mark(&'a str),
    /// A comment, a blob, white space or punctuation.
    Plain,
}

/// A token that does not close in its piece (or a bad blob), or a byte that starts no token: its start and its opening.
struct Open {
    at: usize,
    word: String,
    why: ScanWhy,
}

/// The tokens of a piece, each with its byte position. After an [`Open`] the iterator ends.
struct Tokens<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Tokens<'a> {
    const fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }

    /// The next token from `self.at`, and the position after it.
    fn token(&self) -> Result<(Token<'a>, usize), Open> {
        let text = self.text;
        let bytes = text.as_bytes();
        let at = self.at;
        let open = |word: &str| Open { at, word: word.to_owned(), why: ScanWhy::Unterminated };
        let byte = bytes.get(at).copied().unwrap_or(b' ');
        let next = bytes.get(at + 1).copied();
        // At the start of a token, SQLite reads a byte order mark as white space, not as the start of a word.
        if text.get(at..).is_some_and(|rest| rest.starts_with('\u{feff}')) {
            return Ok((Token::Plain, at + '\u{feff}'.len_utf8()));
        }
        let name = |close: u8, doubled: bool, opening: &str| {
            closed(text, at, 1, close, doubled).map(|(content, end)| (Token::Name(content), end)).ok_or_else(|| open(opening))
        };
        match Class::of(byte) {
            Class::Space => Ok((Token::Plain, at + 1 + run(bytes, at + 1, is_space_byte))),
            Class::Quote => match byte {
                b'\'' => closed(text, at, 1, b'\'', true).map(|(content, end)| (Token::Text(content), end)).ok_or_else(|| open("'")),
                b'"' => name(b'"', true, "\""),
                _ => name(b'`', true, "`"),
            },
            Class::Quote2 => name(b']', false, "["),
            Class::Minus if next == Some(b'-') => {
                find_from(text, at + 2, "\n").map(|end| (Token::Plain, end + 1)).ok_or_else(|| open("--"))
            }
            Class::Slash if next == Some(b'*') => {
                find_from(text, at + 2, "*/").map(|end| (Token::Plain, end + 2)).ok_or_else(|| open("/*"))
            }
            Class::VarNum | Class::VarAlpha | Class::Dollar => {
                let end = at + 1 + run(bytes, at + 1, is_id_byte);
                Ok((Token::Mark(text.get(at..end).unwrap_or("?")), end))
            }
            // A number is a word too: SQLite reads a number with word bytes behind it as no token.
            Class::X | Class::Kywd0 | Class::Kywd | Class::Id | Class::Digit | Class::Bom => {
                let end = at + 1 + run(bytes, at + 1, is_id_byte);
                let word = text.get(at..end).unwrap_or("");
                if word.eq_ignore_ascii_case("x") && bytes.get(end) == Some(&b'\'') {
                    return blob(text, at, end);
                }
                Ok((Token::Word(word), end))
            }
            // Punctuation. `->` and `||` are one token.
            Class::Minus if next == Some(b'>') => Ok((Token::Plain, at + 2)),
            Class::Pipe if next == Some(b'|') => Ok((Token::Plain, at + 2)),
            Class::Minus
            | Class::Slash
            | Class::Pipe
            | Class::Lt
            | Class::Gt
            | Class::Eq
            | Class::Bang
            | Class::Lp
            | Class::Rp
            | Class::Semi
            | Class::Plus
            | Class::Star
            | Class::Percent
            | Class::Comma
            | Class::And
            | Class::Tilda
            | Class::Dot => Ok((Token::Plain, at + 1)),
            // Fail closed: a byte that the scan cannot read as SQLite does.
            Class::Illegal | Class::Nul => Err(Open { at, word: byte.escape_ascii().to_string(), why: ScanWhy::IllegalByte }),
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Result<(usize, Token<'a>), Open>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.at >= self.text.len() {
            return None;
        }
        let at = self.at;
        match self.token() {
            Ok((token, end)) => {
                // Each token moves on by one byte at least, so the scan ends.
                self.at = end.max(at + 1);
                Some(Ok((at, token)))
            }
            Err(open) => {
                self.at = self.text.len();
                Some(Err(open))
            }
        }
    }
}

/// The blob `X'…'` that starts at `at` (its quote is at `quote`): an even count of hex digits.
fn blob(text: &str, at: usize, quote: usize) -> Result<(Token<'_>, usize), Open> {
    let Some(close) = find_from(text, quote + 1, "'") else {
        return Err(Open { at, word: text.get(at..=quote).unwrap_or("X'").to_owned(), why: ScanWhy::Unterminated });
    };
    let digits = text.get(quote + 1..close).unwrap_or("");
    if digits.len() % 2 == 0 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok((Token::Plain, close + 1))
    } else {
        Err(Open { at, word: text.get(at..=close).unwrap_or("X'").to_owned(), why: ScanWhy::Unterminated })
    }
}

/// The content and the end of the quoted token that starts at `at` with an opening of `open_len` bytes and ends at the
/// byte `close` (twice for one `close` when `doubled`), or `None` when it does not close in `text`.
fn closed(text: &str, at: usize, open_len: usize, close: u8, doubled: bool) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut content = String::new();
    let mut from = at + open_len;
    let mut end = from;
    while let Some(&byte) = bytes.get(end) {
        if byte == close {
            // `close` is ASCII, so each of its positions is a char boundary.
            content.push_str(text.get(from..end)?);
            if doubled && bytes.get(end + 1) == Some(&close) {
                content.push(char::from(close));
                end += 2;
                from = end;
                continue;
            }
            return Some((content, end + 1));
        }
        end += 1;
    }
    None
}

/// The position of `needle` in `text` at or after `from`.
fn find_from(text: &str, from: usize, needle: &str) -> Option<usize> {
    text.get(from..)?.find(needle).map(|found| from + found)
}

/// The count of bytes from `at` on that `goes_on` holds for.
fn run(bytes: &[u8], at: usize, goes_on: fn(u8) -> bool) -> usize {
    bytes.get(at..).map_or(0, |rest| rest.iter().take_while(|&&byte| goes_on(byte)).count())
}

/// SQLite's `IdChar`: a byte that continues a word.
fn is_id_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}

/// SQLite's `sqlite3Isspace`: a byte that continues white space. It holds 0x0B, which starts no white space
/// ([`Class::Illegal`]).
fn is_space_byte(byte: u8) -> bool {
    matches!(byte, b'\t'..=b'\r' | b' ')
}

/// The class of a byte at the start of a token: the `CC_` classes of SQLite's tokenizer (`sqlite3GetToken`).
#[derive(Debug, Clone, Copy)]
// The names are those of SQLite's `CC_*` without the case and the `_`: a test compares them with the source.
enum Class {
    X,
    Kywd0,
    Kywd,
    Digit,
    Dollar,
    VarAlpha,
    VarNum,
    Space,
    Quote,
    Quote2,
    Pipe,
    Minus,
    Lt,
    Gt,
    Eq,
    Bang,
    Slash,
    Lp,
    Rp,
    Semi,
    Plus,
    Star,
    Percent,
    Comma,
    And,
    Tilda,
    Dot,
    Id,
    Illegal,
    Nul,
    Bom,
}

impl Class {
    /// The classes in the order of their numbers in SQLite.
    const BY_NUMBER: [Class; 31] = [
        Self::X,
        Self::Kywd0,
        Self::Kywd,
        Self::Digit,
        Self::Dollar,
        Self::VarAlpha,
        Self::VarNum,
        Self::Space,
        Self::Quote,
        Self::Quote2,
        Self::Pipe,
        Self::Minus,
        Self::Lt,
        Self::Gt,
        Self::Eq,
        Self::Bang,
        Self::Slash,
        Self::Lp,
        Self::Rp,
        Self::Semi,
        Self::Plus,
        Self::Star,
        Self::Percent,
        Self::Comma,
        Self::And,
        Self::Tilda,
        Self::Dot,
        Self::Id,
        Self::Illegal,
        Self::Nul,
        Self::Bom,
    ];

    /// A number with no class here is [`Class::Illegal`]: the scan refuses what it does not know.
    fn of(byte: u8) -> Self {
        let number = SQLITE_CLASS.get(usize::from(byte));
        number.and_then(|number| Self::BY_NUMBER.get(usize::from(*number))).copied().unwrap_or(Self::Illegal)
    }
}

/// `aiClass` of the bundled SQLite (a test compares it with the source).
#[rustfmt::skip]
const SQLITE_CLASS: [u8; 256] = [
/*         x0  x1  x2  x3  x4  x5  x6  x7  x8  x9  xa  xb  xc  xd  xe  xf */
/* 0x */   29, 28, 28, 28, 28, 28, 28, 28, 28,  7,  7, 28,  7,  7, 28, 28,
/* 1x */   28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
/* 2x */    7, 15,  8,  5,  4, 22, 24,  8, 17, 18, 21, 20, 23, 11, 26, 16,
/* 3x */    3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  5, 19, 12, 14, 13,  6,
/* 4x */    5,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,
/* 5x */    1,  1,  1,  1,  1,  1,  1,  1,  0,  2,  2,  9, 28, 28, 28,  2,
/* 6x */    8,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,
/* 7x */    1,  1,  1,  1,  1,  1,  1,  1,  0,  2,  2, 28, 10, 28, 25, 28,
/* 8x */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* 9x */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Ax */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Bx */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Cx */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Dx */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Ex */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 30,
/* Fx */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The source of the SQLite that the build compiles in.
    fn bundled_source() -> String {
        let system = if cfg!(target_os = "macos") { "apple-darwin" } else { "unknown-linux-gnu" };
        let target = format!("{}-{system}", std::env::consts::ARCH);
        let made = std::process::Command::new(env!("CARGO"))
            .args(["metadata", "--format-version", "1", "--offline", "--filter-platform", &target])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let metadata: serde_json::Value = serde_json::from_slice(&made.stdout).unwrap();
        let packages = metadata["packages"].as_array().unwrap();
        let nodes = metadata["resolve"]["nodes"].as_array().unwrap();
        // The package named `name` among the dependencies that the resolve gives `of`: a lock file can hold two versions.
        let dependency = |of: &serde_json::Value, name: &str| {
            let node = nodes.iter().find(|node| node["id"] == of["id"]).unwrap();
            node["deps"]
                .as_array()
                .unwrap()
                .iter()
                .find_map(|dep| packages.iter().find(|package| package["id"] == dep["pkg"] && package["name"] == name))
                .unwrap()
        };
        let this = packages.iter().find(|package| package["name"] == env!("CARGO_PKG_NAME")).unwrap();
        let package = dependency(dependency(this, "rusqlite"), "libsqlite3-sys");
        let manifest = std::path::Path::new(package["manifest_path"].as_str().unwrap());
        std::fs::read_to_string(manifest.with_file_name("sqlite3").join("sqlite3.c")).unwrap()
    }

    /// The numbers of the C array text between `opening` and `closing`, without its comments.
    fn numbers(source: &str, opening: &str, closing: &str) -> Vec<u8> {
        let (_, mut rest) = source.split_once(opening).unwrap();
        rest = rest.split_once(closing).unwrap().0;
        let mut code = String::new();
        while let Some((before, comment)) = rest.split_once("/*") {
            code.push_str(before);
            rest = comment.split_once("*/").unwrap().1;
        }
        code.push_str(rest);
        code.split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(|item| item.strip_prefix("0x").map_or_else(|| item.parse(), |hex| u8::from_str_radix(hex, 16)).unwrap())
            .collect()
    }

    #[test]
    fn the_byte_classes_are_those_of_the_bundled_sqlite() {
        let source = bundled_source();
        let (_, classes) = source.split_once("static const unsigned char aiClass[] = {").unwrap();
        assert_eq!(numbers(classes, "#ifdef SQLITE_ASCII", "#endif"), SQLITE_CLASS.to_vec(), "aiClass");
        // The meaning of each number: `#define CC_NAME number`.
        let mut defined: Vec<(usize, String)> = source
            .lines()
            .filter_map(|line| line.strip_prefix("#define CC_"))
            .map(|line| {
                let mut words = line.split_whitespace();
                let name = words.next().unwrap().replace('_', "");
                (words.next().unwrap().parse().unwrap(), name)
            })
            .collect();
        defined.sort();
        let ours: Vec<(usize, String)> = Class::BY_NUMBER.iter().map(|class| format!("{class:?}").to_uppercase()).enumerate().collect();
        assert_eq!(defined, ours, "CC_*");
        // `IdChar` is `sqlite3CtypeMap & 0x46`, `sqlite3Isspace` is `& 0x01`.
        let ctype = numbers(&source, "sqlite3CtypeMap[256] = {", "};");
        assert_eq!(ctype.len(), 256);
        for (byte, bits) in (0..=u8::MAX).zip(ctype) {
            assert_eq!(is_id_byte(byte), bits & 0x46 != 0, "IdChar of {byte:#04x}");
            assert_eq!(is_space_byte(byte), bits & 0x01 != 0, "isspace of {byte:#04x}");
        }
    }

    /// The tokens of `text` that are not white space or a comment, each as its word or the text from its start.
    fn tokens(text: &str) -> Result<Vec<String>, ScanWhy> {
        let mut found = Vec::new();
        for token in Tokens::new(text) {
            let (at, token) = token.map_err(|open| open.why)?;
            let rest = &text[at..];
            match token {
                Token::Plain if is_trivia(rest) => {}
                Token::Word(word) => found.push(word.to_owned()),
                _ => found.push(rest.to_owned()),
            }
        }
        Ok(found)
    }

    /// Each ASCII character but NUL (which `scan_piece` refuses before the tokens), the byte order mark and a character
    /// of 2, 3 and 4 bytes: the scan reads it as SQLite does, as white space, as a part of a word, or as no token.
    #[test]
    fn each_character_tokenizes_as_in_sqlite() {
        let conn = crate::connection::open_in_memory().unwrap();
        let column = |sql: String| conn.prepare(&sql).ok().map(|statement| statement.column_names().join(","));
        for c in (1..=0x7f_u8).map(char::from).chain(['\u{feff}', 'é', '€', '𝄞']) {
            let words = |names: &[&str]| Ok(names.iter().map(ToString::to_string).collect::<Vec<_>>());
            let spaced = column(format!("SELECT 1 AS{c}z")).as_deref() == Some("z");
            assert_eq!(tokens(&format!("AS{c}z")) == words(&["AS", "z"]), spaced, "{c:?} as white space");
            let continued = column(format!("SELECT 1 AS {c}z")).as_deref() == Some("z");
            assert_eq!(tokens(&format!("AS {c}z")) == words(&["AS", "z"]), continued, "{c:?} after a space");
            let joined = format!("a{c}b");
            let joins = column(format!("SELECT 1 AS {joined}")) == Some(joined.clone());
            assert_eq!(tokens(&joined) == words(&[&joined]), joins, "{c:?} in a word");
            let unrecognized =
                conn.prepare(&format!("SELECT 1 {c}")).err().is_some_and(|error| error.to_string().contains("unrecognized token"));
            let illegal = tokens(&format!(" {c}")) == Err(ScanWhy::IllegalByte);
            // These start a token that is bad only with what follows them.
            let bad_alone = "'\"`[!$@:#".contains(c);
            assert_eq!(illegal, unrecognized && !bad_alone, "{c:?} as no token");
        }
    }
}
