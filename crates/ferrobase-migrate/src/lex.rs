//! A tokenizer for SQLite's lexical grammar, and the normal form of an SQL expression.
//!
//! The shape reader compares `CHECK` constraints, column defaults and partial-index `WHERE` clauses by
//! their text. SQLite keeps that text as it was written, so a hand-written migration can say the same
//! thing in another form. [`normalize`] removes the differences that cannot change the meaning:
//!
//! - Comments are dropped. Whitespace is decided by the tokens, never by the input: one space between
//!   two tokens, except none after `(`, `.` and a unary operator, none before `)`, `,` and `.`, and none
//!   between a function name and its `(`.
//! - Keywords (the list of [`ferrobase_data::schema::SQLITE_KEYWORDS`], plus `TRUE` and `FALSE`) are
//!   upper case, so that `NULL` reads as SQL writes it. Function names are lower case.
//! - An identifier is always `"name"`. A bare, back-ticked or bracketed identifier is lower-cased
//!   (SQLite folds the case of identifiers). A double-quoted one keeps its case: with SQLite's
//!   double-quoted-string misfeature it can be a string, whose case matters.
//! - String and blob literals are kept exactly. A numeric literal is kept as written, except that a
//!   unary `+` before it is dropped. A `+` or `-` is unary only at the start, after `(`, `,`, an
//!   operator, or a keyword after which an operand must come (`AND`, `IN`, `THEN`, ...); after an
//!   operand, `)` or any other keyword (`NULL`, `END`, or a keyword used as a name such as `KEY`) it is
//!   binary and kept. A `_` digit separator is part of a number only between two digits, as in SQLite.
//! - `==` becomes `=` and `<>` becomes `!=`: SQLite gives each pair one meaning.
//! - Parentheses that wrap the whole expression are removed, as many times as they occur. Inner
//!   parentheses are kept: removing them would need a parser of precedence.
//!
//! Two texts that normalize to the same string mean the same thing. Two texts that mean the same
//! thing can still normalize to different strings (`x IN (0, 1)` and `x = 0 OR x = 1`); the comparison
//! then reports a difference and prints both texts.

use ferrobase_data::schema::SQLITE_KEYWORDS;

use crate::sql;

/// The kind of a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TokenKind {
    /// A bare word: a keyword, an identifier or a function name.
    Word,
    /// A quoted identifier: `"name"`, `` `name` `` or `[name]`.
    Ident,
    /// A string literal: `'text'`.
    Str,
    /// A numeric literal: `12`, `1.5`, `.5`, `1e10`, `0x1F`.
    Num,
    /// A blob literal: `x'00ff'`.
    Blob,
    /// A parameter: `?`, `?1`, `:name`, `@name` or `$name`.
    Variable,
    /// An operator such as `=`, `<=`, `||` or `->>`.
    Op,
    /// `(`.
    LParen,
    /// `)`.
    RParen,
    /// `,`.
    Comma,
    /// `;`.
    Semicolon,
    /// `.`.
    Dot,
}

/// One token: its kind, its text as written, and its byte offset in the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    /// The kind.
    pub kind: TokenKind,
    /// The text as written, with its quotes.
    pub text: &'a str,
    /// The byte offset of the first character in the input.
    pub start: usize,
}

impl Token<'_> {
    /// True for a bare word that is `keyword`, in any letter case.
    #[must_use]
    pub fn is_word(&self, keyword: &str) -> bool {
        self.kind == TokenKind::Word && self.text.eq_ignore_ascii_case(keyword)
    }

    /// The name that a bare word or a quoted identifier stands for, without quotes; `None` for any other token.
    #[must_use]
    pub fn name(&self) -> Option<String> {
        match self.kind {
            TokenKind::Word => Some(self.text.to_string()),
            TokenKind::Ident => {
                let inner = &self.text[1..self.text.len() - 1];
                Some(match self.text.as_bytes()[0] {
                    b'"' => inner.replace("\"\"", "\""),
                    b'`' => inner.replace("``", "`"),
                    _ => inner.to_string(),
                })
            }
            _ => None,
        }
    }
}

/// Text that is not SQL of SQLite's lexical grammar.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LexError {
    /// A string, a quoted identifier or a blob has no closing quote.
    #[error("the {what} that starts at byte {at} has no end")]
    Unterminated {
        /// What has no end: "string", "quoted identifier" or "blob".
        what: &'static str,
        /// Its byte offset.
        at: usize,
    },
    /// A character that no token can start with.
    #[error("the character {ch:?} at byte {at} is not valid in SQL")]
    Unexpected {
        /// The character.
        ch: char,
        /// Its byte offset.
        at: usize,
    },
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii()
}

fn word_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

/// The tokens of `sql`, without whitespace and comments.
///
/// # Errors
///
/// A string, quoted identifier or blob with no end, or a character that starts no token.
pub fn tokenize(sql: &str) -> Result<Vec<Token<'_>>, LexError> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    // The end of a run of characters that satisfy `pred`, from `from`.
    let run = |from: usize, pred: &dyn Fn(char) -> bool| {
        sql[from..].char_indices().find(|&(_, c)| !pred(c)).map_or(sql.len(), |(offset, _)| from + offset)
    };
    // The end of a quoted run that starts at `from` with `quote`; a doubled quote is an escape when `doubled`.
    let quoted = |from: usize, close: u8, doubled: bool, what: &'static str| {
        let mut j = from + 1;
        loop {
            match bytes.get(j) {
                None => return Err(LexError::Unterminated { what, at: from }),
                Some(&b) if b == close => {
                    if doubled && bytes.get(j + 1) == Some(&close) {
                        j += 2;
                    } else {
                        return Ok(j + 1);
                    }
                }
                Some(_) => j += 1,
            }
        }
    };
    while i < sql.len() {
        let c = sql[i..].chars().next().unwrap_or_default();
        let next = bytes.get(i + 1).copied();
        let (kind, end) = match c {
            ' ' | '\t' | '\n' | '\r' | '\x0c' => {
                i += 1;
                continue;
            }
            '-' if next == Some(b'-') => {
                i = sql[i..].find('\n').map_or(sql.len(), |offset| i + offset + 1);
                continue;
            }
            '/' if next == Some(b'*') => {
                // SQLite accepts a block comment that the input ends.
                i = sql[i + 2..].find("*/").map_or(sql.len(), |offset| i + 2 + offset + 2);
                continue;
            }
            '\'' => (TokenKind::Str, quoted(i, b'\'', true, "string")?),
            '"' => (TokenKind::Ident, quoted(i, b'"', true, "quoted identifier")?),
            '`' => (TokenKind::Ident, quoted(i, b'`', true, "quoted identifier")?),
            '[' => (TokenKind::Ident, quoted(i, b']', false, "quoted identifier")?),
            'x' | 'X' if next == Some(b'\'') => (TokenKind::Blob, quoted(i + 1, b'\'', false, "blob")?),
            '0' if matches!(next, Some(b'x' | b'X')) && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit) => {
                let mut j = i + 2;
                while j < bytes.len() && (bytes[j].is_ascii_hexdigit() || separator(bytes, j, u8::is_ascii_hexdigit)) {
                    j += 1;
                }
                (TokenKind::Num, j)
            }
            '0'..='9' => (TokenKind::Num, number_end(sql, i)),
            '.' if next.is_some_and(|b| b.is_ascii_digit()) => (TokenKind::Num, number_end(sql, i)),
            c if word_start(c) => (TokenKind::Word, run(i, &word_char)),
            '?' => (TokenKind::Variable, run(i + 1, &|c| c.is_ascii_digit())),
            ':' | '@' | '$' if next.is_some_and(|b| word_start(char::from(b)) || b.is_ascii_digit()) => {
                (TokenKind::Variable, run(i + 1, &word_char))
            }
            '(' => (TokenKind::LParen, i + 1),
            ')' => (TokenKind::RParen, i + 1),
            ',' => (TokenKind::Comma, i + 1),
            ';' => (TokenKind::Semicolon, i + 1),
            '.' => (TokenKind::Dot, i + 1),
            _ => (TokenKind::Op, operator_end(sql, i).ok_or(LexError::Unexpected { ch: c, at: i })?),
        };
        tokens.push(Token { kind, text: &sql[i..end], start: i });
        i = end;
    }
    Ok(tokens)
}

/// True when `bytes[j]` is a `_` digit separator: SQLite (3.46 and later) takes one `_` between two digits.
fn separator(bytes: &[u8], j: usize, digit: fn(&u8) -> bool) -> bool {
    bytes[j] == b'_' && j > 0 && digit(&bytes[j - 1]) && bytes.get(j + 1).is_some_and(digit)
}

/// The end of a decimal number at `from`: digits (with `_` between them), an optional fraction and
/// an optional exponent.
fn number_end(sql: &str, from: usize) -> usize {
    let bytes = sql.as_bytes();
    let digits = |mut j: usize| {
        while j < bytes.len() && (bytes[j].is_ascii_digit() || separator(bytes, j, u8::is_ascii_digit)) {
            j += 1;
        }
        j
    };
    let mut j = digits(from);
    if bytes.get(j) == Some(&b'.') {
        j = digits(j + 1);
    }
    if matches!(bytes.get(j), Some(b'e' | b'E')) {
        let mut k = j + 1;
        if matches!(bytes.get(k), Some(b'+' | b'-')) {
            k += 1;
        }
        if bytes.get(k).is_some_and(u8::is_ascii_digit) {
            j = digits(k);
        }
    }
    j
}

fn operator_end(sql: &str, from: usize) -> Option<usize> {
    // Longest first, so that `->>` is not read as `->` and `>`. A lone `!` is not an operator.
    const OPERATORS: [&str; 21] =
        ["->>", "->", "||", "<<", ">>", "<=", ">=", "==", "!=", "<>", "+", "-", "*", "/", "%", "&", "|", "~", "<", ">", "="];
    let rest = &sql[from..];
    OPERATORS.iter().find(|op| rest.starts_with(**op)).map(|op| from + op.len())
}

/// The index of the `)` that closes the `(` at `open`, or `None` when the tokens end first.
#[must_use]
pub fn closing(tokens: &[Token<'_>], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token.kind {
            TokenKind::LParen => depth += 1,
            TokenKind::RParen => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

/// The keywords after which an operand must come: a `-` or `+` after one of them is unary. After any
/// other keyword (`NULL`, `END`, `CURRENT_TIMESTAMP`, a postfix `ISNULL`, or a keyword that SQLite
/// takes as a name, such as `KEY`) it is binary, so that a binary operator is never dropped.
const OPERAND_FOLLOWS: [&str; 30] = [
    "AND",
    "OR",
    "NOT",
    "IN",
    "IS",
    "LIKE",
    "GLOB",
    "MATCH",
    "REGEXP",
    "BETWEEN",
    "ESCAPE",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "SELECT",
    "WHERE",
    "ON",
    "DEFAULT",
    "CHECK",
    "AS",
    "BY",
    "DISTINCT",
    "ALL",
    "EXISTS",
    "RETURNING",
    "SET",
    "VALUES",
    "LIMIT",
    "OFFSET",
];

fn is_keyword(word: &str) -> bool {
    let upper = word.to_ascii_uppercase();
    SQLITE_KEYWORDS.contains(&upper.as_str()) || upper == "TRUE" || upper == "FALSE"
}

/// A token as the normal form prints it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Printed {
    Keyword,
    Function,
    Operand,
    Operator,
    Open,
    Close,
    Comma,
    Dot,
    Other,
}

/// The normal form of an SQL expression (see the module documentation).
///
/// # Errors
///
/// Text that does not tokenize.
pub fn normalize(sql: &str) -> Result<String, LexError> {
    Ok(normalize_tokens(&tokenize(sql)?))
}

/// The normal form of an expression that is already tokenized.
#[must_use]
pub fn normalize_tokens(tokens: &[Token<'_>]) -> String {
    let mut tokens = tokens;
    while tokens.len() >= 2 && tokens[0].kind == TokenKind::LParen && closing(tokens, 0) == Some(tokens.len() - 1) {
        tokens = &tokens[1..tokens.len() - 1];
    }
    let mut out = String::new();
    let mut previous: Option<Printed> = None;
    let mut unary = false;
    let mut previous_keyword = String::new();
    for (index, token) in tokens.iter().enumerate() {
        let next_is_open = tokens.get(index + 1).is_some_and(|t| t.kind == TokenKind::LParen);
        let (printed, text) = match token.kind {
            TokenKind::Word if is_keyword(token.text) => (Printed::Keyword, token.text.to_ascii_uppercase()),
            TokenKind::Word if next_is_open => (Printed::Function, token.text.to_ascii_lowercase()),
            TokenKind::Word => (Printed::Operand, sql::ident(&token.text.to_ascii_lowercase())),
            TokenKind::Ident => {
                let name = token.name().unwrap_or_default();
                let name = if token.text.starts_with('"') { name } else { name.to_ascii_lowercase() };
                (if next_is_open { Printed::Function } else { Printed::Operand }, sql::ident(&name))
            }
            TokenKind::Str | TokenKind::Num | TokenKind::Blob | TokenKind::Variable => (Printed::Operand, token.text.to_string()),
            TokenKind::Op => {
                let operand_before = match previous {
                    Some(Printed::Operand | Printed::Close) => true,
                    Some(Printed::Keyword) => !OPERAND_FOLLOWS.contains(&previous_keyword.as_str()),
                    _ => false,
                };
                let is_unary = token.text == "~" || (matches!(token.text, "-" | "+") && !operand_before);
                if is_unary && token.text == "+" && tokens.get(index + 1).is_some_and(|t| t.kind == TokenKind::Num) {
                    continue;
                }
                let text = match token.text {
                    "==" => "=",
                    "<>" => "!=",
                    other => other,
                };
                // Always a space after an operator before another one, so that `- -1` never prints as a comment.
                if !out.is_empty() && !matches!(previous, Some(Printed::Open | Printed::Dot)) {
                    out.push(' ');
                }
                out.push_str(text);
                previous = Some(Printed::Operator);
                unary = is_unary;
                continue;
            }
            TokenKind::LParen => (Printed::Open, "(".to_string()),
            TokenKind::RParen => (Printed::Close, ")".to_string()),
            TokenKind::Comma => (Printed::Comma, ",".to_string()),
            TokenKind::Dot => (Printed::Dot, ".".to_string()),
            TokenKind::Semicolon => (Printed::Other, ";".to_string()),
        };
        let space = !out.is_empty()
            && !unary
            && !matches!(previous, Some(Printed::Open | Printed::Dot))
            && !matches!(printed, Printed::Close | Printed::Comma | Printed::Dot)
            && !(printed == Printed::Open && previous == Some(Printed::Function));
        if space {
            out.push(' ');
        }
        if printed == Printed::Keyword {
            previous_keyword.clone_from(&text);
        }
        out.push_str(&text);
        previous = Some(printed);
        unary = false;
    }
    out
}

/// The names that the expression's identifiers stand for: quoted identifiers, and bare words that are
/// not keywords and not function names.
#[must_use]
pub fn identifiers(tokens: &[Token<'_>]) -> Vec<String> {
    let mut names = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let next_is_open = tokens.get(index + 1).is_some_and(|t| t.kind == TokenKind::LParen);
        let is_name = match token.kind {
            TokenKind::Ident => true,
            TokenKind::Word => !is_keyword(token.text) && !next_is_open,
            _ => false,
        };
        if is_name && let Some(name) = token.name() {
            names.push(name);
        }
    }
    names
}
