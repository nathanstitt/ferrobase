//! The scan of the text pieces of a read (`ferrobase_data::read_scan`, design sections 5 and 2a).
use ferrobase_data::connection;
use ferrobase_data::read_scan::{ScanRefusal, ScanWhy, TableNames, scan_pieces};
use proptest::prelude::*;

/// The table names of the tests (`_meta` is a real table name too).
fn names() -> TableNames {
    TableNames::new(["books_lines", "books_accounts", "users", "_meta"])
}

/// The refusal of `text` as piece `piece` of a list whose earlier pieces are empty; it must be refused.
fn refused(piece: usize, text: &str) -> ScanRefusal {
    let mut pieces = vec![""; piece];
    pieces.push(text);
    match scan_pieces(&pieces, &names()) {
        Ok(_) => panic!("piece {text:?} was accepted"),
        Err(refusal) => refusal,
    }
}

/// Asserts that the piece is accepted.
fn accepted(text: &str) {
    if let Err(refusal) = scan_pieces(&[text], &names()) {
        panic!("piece {text:?} was refused: {refusal}");
    }
}

#[test]
fn a_nul_byte_is_refused_where_sqlite_stops() {
    for (text, at) in [("SELECT 1\0", 8), ("\0 books_lines", 0), ("SELECT 'a\0'", 9), ("SELECT 1 -- \0\n", 12), ("x /* \0 */", 5)] {
        let refusal = refused(1, text);
        assert_eq!((refusal.why, refusal.piece, refusal.at), (ScanWhy::NulByte, 1, at), "{text:?}: {refusal:?}");
        assert_eq!(refusal.why.code(), "invalid_request");
    }
}

#[test]
fn a_byte_that_starts_no_token_of_sqlite_is_refused() {
    for (text, at) in [("SELECT 1 \\", 9), ("^", 0), ("x {", 2), ("}", 0), ("\u{7f}", 0), ("\u{b}", 0), ("1\u{1}", 1), ("[a]]", 3)] {
        let refusal = refused(1, text);
        assert_eq!((refusal.why, refusal.at), (ScanWhy::IllegalByte, at), "{text:?}: {refusal:?}");
        assert_eq!(refusal.why.code(), "invalid_request");
    }
    // In a string, a quoted name and a comment each of them is text.
    accepted("'\\^{}' \"\\^{}\" /* \\^{} */ -- \\^{}\n");
}

#[test]
fn each_comment_and_quote_form_ends_where_sqlite_ends_it() {
    for text in ["x -- y", "x /*", "x /*/", "x /* a *", "x'0'", "x'zz'", "`a``", "'a''", "\"a", "[a"] {
        assert_eq!(refused(0, text).why, ScanWhy::Unterminated, "{text:?}");
    }
    for text in ["x /**/ y", "x /*/*/ y", "-- books_lines\n1", "'a''b'", "X'ab'", "`a``b`", "[a b]", "1 - -1", "8 / 2"] {
        accepted(text);
    }
    for text in ["/**/books_lines", "--\nbooks_lines", "[books_lines]", "`books_lines`", "'a' books_lines", "1-books_lines"] {
        assert_eq!(refused(0, text).why, ScanWhy::TableName, "{text:?}");
    }
}

#[test]
fn a_string_is_refused_only_when_it_equals_a_table_name() {
    // A LIKE pattern starts with `_` but names no table: allowed in a string, refused as a word or a quoted name.
    accepted("WHERE code LIKE '_1%' OR code LIKE 'a_%'");
    // SQLite can read a whole string as a name (`FROM 'sqlite_master'`): a string that starts with `sqlite_` or
    // `pragma_` is refused, in any ASCII case.
    for text in ["WHERE code LIKE 'sqlite_%'", "FROM 'SQLite_Master'", "FROM 'pragma_table_list'"] {
        assert_eq!(refused(0, text).why, ScanWhy::InternalName, "{text}");
    }
    assert_eq!(refused(0, "SELECT \"_1\"").why, ScanWhy::InternalName);
    assert_eq!(refused(0, "SELECT [sqlite_x]").why, ScanWhy::InternalName);
    let refusal = refused(0, "SELECT '_META'");
    assert_eq!((refusal.why, refusal.word.as_str()), (ScanWhy::TableName, "_META"));
}

#[test]
fn a_piece_that_ends_inside_a_string_is_refused() {
    for (text, opening) in [("'a", 0), ("x \"a", 2), ("[a", 0), ("1 + `a", 4), ("X'0", 0), ("SELECT /* a", 7)] {
        let refusal = refused(3, text);
        assert_eq!(refusal.why, ScanWhy::Unterminated, "{text:?}: {refusal:?}");
        assert_eq!(refusal.piece, 3, "{text:?}");
        assert_eq!(refusal.at, opening, "{text:?}");
    }
}

#[test]
fn a_line_comment_with_no_newline_and_a_bad_blob_are_refused() {
    for (text, opening) in [("a -- b", 2), ("X'0g'", 0), ("x'abc'", 0), ("1, X'zz' ", 3)] {
        let refusal = refused(0, text);
        assert_eq!((refusal.why, refusal.at), (ScanWhy::Unterminated, opening), "{text:?}: {refusal:?}");
    }
}

#[test]
fn each_quote_form_ends_and_the_next_word_is_checked() {
    let openings = ["'a'", "\"a\"", "[a]", "`a`", "X'0aFF'", "/* a */"];
    for text in openings.map(|opening| format!("{opening} books_lines")) {
        let text = text.as_str();
        let refusal = refused(0, text);
        assert_eq!(refusal.why, ScanWhy::TableName, "{text:?}: {refusal:?}");
        assert_eq!(refusal.word, "books_lines", "{text:?}");
        assert_eq!(refusal.at, text.len() - "books_lines".len(), "{text:?}");
    }
    for text in ["'a'", "\"a\"", "[a]", "`a`", "X'0aFF'", "x''", "/* a */", "-- a\n"] {
        accepted(text);
    }
}

#[test]
fn doubled_quotes_stay_inside_the_token() {
    accepted("'it''s'");
    accepted("\"a\"\"b\"");
    accepted("`a``b`");
    // A doubled quote is not an end: the word after it is still inside the token.
    accepted("'a''books_lines'");
    accepted("\"a\"\"books_lines\"");
    accepted("`a``books_lines`");
    assert_eq!(refused(0, "\"a\"\"b").why, ScanWhy::Unterminated);
    assert_eq!(refused(0, "'it''s").why, ScanWhy::Unterminated);
    // `]` has no doubled form: `[a]]` is the name `a` and then a `]`, which starts no token of SQLite.
    assert_eq!(refused(0, "[a]]").why, ScanWhy::IllegalByte);
}

#[test]
fn a_line_comment_hides_a_table_word_until_its_newline() {
    accepted("x -- books_lines\n");
    let refusal = refused(0, "x -- a\nbooks_lines");
    assert_eq!((refusal.why, refusal.at), (ScanWhy::TableName, 7));
    accepted("/* books_lines ' \" [ */ x");
}

#[test]
fn each_parameter_mark_is_refused_outside_a_string() {
    for (text, word) in [("a = ?", "?"), ("a = ?1", "?1"), ("a = :x", ":x"), ("a = @x", "@x"), ("a = $x", "$x"), ("a = #x", "#x")] {
        let refusal = refused(2, text);
        assert_eq!(refusal.why, ScanWhy::ParameterMark, "{text:?}: {refusal:?}");
        assert_eq!((refusal.piece, refusal.at, refusal.word.as_str()), (2, 4, word), "{text:?}");
    }
    accepted("a = '?' AND b = ':x @x $x #x'");
    accepted("\"?\" -- ?\n /* :x */");
    // `$` inside a word is a word byte, not a mark.
    accepted("a$b");
}

#[test]
fn a_name_of_a_table_is_refused_in_each_form() {
    for (text, word, why) in [
        ("SELECT * FROM BOOKS_LINES", "BOOKS_LINES", ScanWhy::TableName),
        ("SELECT * FROM \"books_lines\"", "books_lines", ScanWhy::TableName),
        ("SELECT * FROM [Books_Accounts]", "Books_Accounts", ScanWhy::TableName),
        ("SELECT * FROM `users`", "users", ScanWhy::TableName),
        ("SELECT 'books_lines'", "books_lines", ScanWhy::TableName),
        ("SELECT * FROM sqlite_schema", "sqlite_schema", ScanWhy::InternalName),
        ("SELECT * FROM SQLITE_MASTER", "SQLITE_MASTER", ScanWhy::InternalName),
        ("SELECT * FROM _meta", "_meta", ScanWhy::TableName),
        ("SELECT * FROM _other", "_other", ScanWhy::InternalName),
        ("SELECT _x", "_x", ScanWhy::InternalName),
        ("SELECT \"_x\"", "_x", ScanWhy::InternalName),
    ] {
        let refusal = refused(0, text);
        assert_eq!((refusal.why, refusal.word.as_str()), (why, word), "{text:?}: {refusal:?}");
    }
}

#[test]
fn a_word_that_only_holds_a_table_name_is_allowed() {
    accepted("SELECT books_lines2, xbooks_lines, a.books_lines_x, 'books_lines ', 'a books_lines'");
    accepted("SELECT sqlite, x_meta");
}

#[test]
fn a_byte_above_ascii_joins_a_word() {
    // `éusers` is one word, not `é` and `users`; `users` followed by a multi-byte char is one word too.
    accepted("SELECT éusers, usersé, naïve");
    let refusal = refused(0, "SELECT é users");
    assert_eq!((refusal.why, refusal.at), (ScanWhy::TableName, 10));
    // A multi-byte char right before a quote, a mark or the end never breaks the scan.
    assert_eq!(refused(0, "é'").at, 2);
    assert_eq!(refused(0, "é?").why, ScanWhy::ParameterMark);
    accepted("'é' [é] \"é\" é");
}

#[test]
fn write_words_are_write_refusals_before_table_names() {
    for (pieces, piece, at, word) in [
        (vec!["INSERT INTO books_lines VALUES (1)"], 0, 0, "INSERT"),
        (vec!["update books_lines set a = 1"], 0, 0, "update"),
        (vec!["WITH x AS (SELECT 1) DELETE FROM books_lines"], 0, 21, "DELETE"),
        (vec!["REPLACE INTO t VALUES (1)"], 0, 0, "REPLACE"),
        (vec!["SELECT * FROM books_lines", "; Drop TABLE x"], 1, 2, "Drop"),
        (vec!["PRAGMA writable_schema"], 0, 0, "PRAGMA"),
        (vec!["SELECT 1; BEGIN"], 0, 10, "BEGIN"),
        (vec!["SELECT replace"], 0, 7, "replace"),
    ] {
        let refusal = scan_pieces(&pieces, &names()).expect_err(&format!("{pieces:?} was accepted"));
        assert_eq!(refusal.why, ScanWhy::Write, "{pieces:?}: {refusal:?}");
        assert_eq!((refusal.piece, refusal.at, refusal.word.as_str()), (piece, at, word), "{pieces:?}");
        assert_eq!((refusal.why.code(), refusal.why.reason()), ("forbidden_sql", Some("read_only")));
    }
    for text in [
        "SELECT replace(a, 'b', 'c')",
        "SELECT REPLACE  (a, 'b', 'c')",
        "SELECT 'insert'",
        "SELECT \"update\"",
        "SELECT a -- delete\n",
        "SELECT /* drop */ 1",
        "SELECT CASE WHEN a THEN 1 END",
        "SELECT inserted, updates, deleted_at",
    ] {
        if let Err(refusal) = scan_pieces(&[text], &names()) {
            panic!("{text:?} was refused: {refusal}");
        }
    }
}

#[test]
fn the_refusal_names_the_word_the_piece_and_the_byte() {
    let refusal = scan_pieces(&["SELECT 1", "FROM users"], &names()).expect_err("a table word");
    assert_eq!(refusal.why.code(), "invalid_request");
    assert_eq!(refusal.why.reason(), None);
    let message = refusal.to_string();
    assert!(message.starts_with("the word \"users\" of piece 1 at byte 5 "), "{message}");
}

/// SQLite reads a byte order mark at the start of a token as white space, so the name after it is the name of the
/// table: the scan must read it the same way.
#[test]
fn a_byte_order_mark_does_not_hide_a_name() {
    let conn = connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE books_lines (a); INSERT INTO books_lines VALUES (7);").unwrap();
    let found: i64 = conn.query_row("SELECT a FROM \u{feff}books_lines", [], |row| row.get(0)).unwrap();
    assert_eq!(found, 7, "SQLite skips the mark");
    assert_eq!(refused(0, "SELECT * FROM \u{feff}books_lines").why, ScanWhy::TableName);
    assert_eq!(refused(0, "SELECT * FROM \u{feff}\u{feff}sqlite_schema").why, ScanWhy::InternalName);
    assert!(can_raise(&["SELECT 1 IN (\u{feff}SELECT 1)"]), "a mark does not hide a subquery");
}

/// Whether the statement of `pieces` can raise an error on the values of a row.
fn can_raise(pieces: &[&str]) -> bool {
    scan_pieces(pieces, &names()).unwrap_or_else(|refusal| panic!("{pieces:?} was refused: {refusal}")).can_raise
}

/// Each construct that can raise on a value marks the statement: a function that is not total, an operator that grows a
/// text or reads JSON, a table-valued function and a subquery. Text that only looks like one does not.
#[test]
fn the_scan_marks_each_raising_construct() {
    for text in [
        "SELECT abs(x)",
        "SELECT \"ABS\"(x)",
        "SELECT [abs] (x)",
        "SELECT `abs`(x)",
        "SELECT Sum (x)",
        "SELECT abs/* a comment */(x)",
        "SELECT abs -- a comment\n(x)",
        "SELECT upper(x)",
        "SELECT trim(x, y)",
        "SELECT printf('%d', x)",
        "SELECT json_each(x)",
        "x LIKE y",
        "x glob y",
        "x REGEXP y",
        "x MATCH y",
        "a || b",
        "j -> '$'",
        "j ->> '$'",
        "1 IN json_each",
        "1 IN \"json_tree\"",
        "1 IN 'jsonb_each'('x')",
        "a = (SELECT 1 LIMIT 'x')",
        "a IN (VALUES (1))",
        "EXISTS (select 1)",
        "WITH c AS (SELECT 1) SELECT * FROM c",
        "SELECT sum(x) OVER (ORDER BY y)",
    ] {
        assert!(can_raise(&[text]), "{text:?} can raise");
    }
    // Two pieces are joined with a space: a name and its parenthesis, and a parenthesis and its subquery.
    for pieces in [["SELECT abs", "(x)"], ["a IN (", "SELECT 1)"], ["a = ((1", ") + (SELECT 2))"]] {
        assert!(can_raise(&pieces), "{pieces:?} can raise");
    }
    for text in [
        "SELECT count(*), coalesce(a, b), CAST(a AS INTEGER), date(x), iif(a, b, c)",
        "SELECT a + b, a / 0, x - 1, x - -1, x | y, -x",
        "SELECT 'abs(x)', 'a || b', '->'",
        "SELECT 1 -- abs(x) || y\n",
        "SELECT 1 /* abs(x) (SELECT 2) */",
        "SELECT sum, a.abs, likes FROM t WHERE a IN (1, 2) AND (b OR c) AND NOT (d) GROUP BY a ORDER BY (a) LIMIT 5",
        "SELECT count(*) FILTER (WHERE a) OVER (PARTITION BY b) FROM t",
        "SELECT 1 UNION ALL SELECT 2",
    ] {
        assert!(!can_raise(&[text]), "{text:?} cannot raise");
    }
}

/// The bytes that the random pieces are made of: quotes, comment openers, word bytes, marks and space.
const ALPHABET: &[&str] =
    &["'", "\"", "[", "]", "`", "-", "/", "*", "\n", "\r", " ", "a", "X", "x", "0", "f", "_", "é", "?", "$", ":", "@", "#", ".", ","];

/// The SQLite message of the prepare error of `SELECT (1 <piece> zq)`, if any (not the statement text). The closing
/// `)` is needed: in `SELECT 1 WHERE 1 <piece> zq` a comment that runs to the end hides `zq` and the statement still
/// prepares; here it hides the `)` too, and SQLite says "incomplete input".
fn prepare_error(conn: &rusqlite::Connection, piece: &str) -> Option<String> {
    conn.prepare(&format!("SELECT (1 {piece} zq)")).err().map(|error| match error {
        rusqlite::Error::SqlInputError { msg, .. } => msg,
        other => other.to_string(),
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn random_pieces_never_end_inside_a_token(parts in proptest::collection::vec(proptest::sample::select(ALPHABET), 0..24)) {
        let piece = parts.concat();
        let conn = connection::open_in_memory().map_err(|error| TestCaseError::fail(error.to_string()))?;
        if scan_pieces(&[&piece], &TableNames::default()).is_ok() {
            // When the piece ends inside a token, the appended word joins it: an unrecognized token that holds `zq`,
            // or the incomplete input of a comment that runs to the end.
            if let Some(error) = prepare_error(&conn, &piece) {
                prop_assert!(!(error.contains("unrecognized token") && error.contains("zq")), "{piece:?}: {error}");
                prop_assert!(!error.contains("unterminated"), "{piece:?}: {error}");
                prop_assert!(!error.contains("incomplete input"), "{piece:?}: {error}");
            }
        }
    }
}
