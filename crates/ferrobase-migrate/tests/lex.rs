//! The tokenizer and the normal form of an SQL expression.
use ferrobase_migrate::lex::{LexError, TokenKind, normalize, tokenize};

fn kinds(sql: &str) -> Vec<(TokenKind, &str)> {
    tokenize(sql).expect("tokenize").into_iter().map(|t| (t.kind, t.text)).collect()
}

fn norm(sql: &str) -> String {
    normalize(sql).expect("normalize")
}

#[test]
fn strings_keep_their_doubled_quotes_and_hide_what_is_inside() {
    use TokenKind::*;
    assert_eq!(kinds("'it''s' 'a -- b' '/* c */' ';'"), vec![(Str, "'it''s'"), (Str, "'a -- b'"), (Str, "'/* c */'"), (Str, "';'")]);
}

#[test]
fn quoted_identifiers_of_each_form() {
    use TokenKind::*;
    assert_eq!(
        kinds(r#""a ""b""" `c``d` [e f] plain"#),
        vec![(Ident, r#""a ""b""""#), (Ident, "`c``d`"), (Ident, "[e f]"), (Word, "plain")]
    );
    let names: Vec<_> = tokenize(r#""a ""b""" `c``d` [e f] plain"#).expect("tokenize").iter().map(|t| t.name().expect("name")).collect();
    assert_eq!(names, ["a \"b\"", "c`d", "e f", "plain"]);
}

#[test]
fn comments_and_whitespace_are_dropped() {
    use TokenKind::*;
    assert_eq!(kinds("a -- to the end\n\t b /* block\n */ c /* open to the end"), vec![(Word, "a"), (Word, "b"), (Word, "c")]);
}

#[test]
fn numbers_blobs_variables_and_operators() {
    use TokenKind::*;
    assert_eq!(
        kinds("12 1.5 .5 1e10 2E-3 0x1F 1_000 x'00ff' X'' ? ?1 :a @b $c"),
        vec![
            (Num, "12"),
            (Num, "1.5"),
            (Num, ".5"),
            (Num, "1e10"),
            (Num, "2E-3"),
            (Num, "0x1F"),
            (Num, "1_000"),
            (Blob, "x'00ff'"),
            (Blob, "X''"),
            (Variable, "?"),
            (Variable, "?1"),
            (Variable, ":a"),
            (Variable, "@b"),
            (Variable, "$c")
        ]
    );
    assert_eq!(
        kinds("a->>b->c||d<=e<>f!=g==h<<i>>j"),
        vec![
            (Word, "a"),
            (Op, "->>"),
            (Word, "b"),
            (Op, "->"),
            (Word, "c"),
            (Op, "||"),
            (Word, "d"),
            (Op, "<="),
            (Word, "e"),
            (Op, "<>"),
            (Word, "f"),
            (Op, "!="),
            (Word, "g"),
            (Op, "=="),
            (Word, "h"),
            (Op, "<<"),
            (Word, "i"),
            (Op, ">>"),
            (Word, "j")
        ]
    );
    assert_eq!(
        kinds("(a.b, c);"),
        vec![(LParen, "("), (Word, "a"), (Dot, "."), (Word, "b"), (Comma, ","), (Word, "c"), (RParen, ")"), (Semicolon, ";")]
    );
}

#[test]
fn unterminated_text_and_unknown_characters_are_errors() {
    assert_eq!(tokenize("'abc"), Err(LexError::Unterminated { what: "string", at: 0 }));
    assert_eq!(tokenize("a \"b"), Err(LexError::Unterminated { what: "quoted identifier", at: 2 }));
    assert_eq!(tokenize("[b"), Err(LexError::Unterminated { what: "quoted identifier", at: 0 }));
    assert_eq!(tokenize("x'00"), Err(LexError::Unterminated { what: "blob", at: 1 }));
    assert_eq!(tokenize("a # b"), Err(LexError::Unexpected { ch: '#', at: 2 }));
    assert_eq!(tokenize("!a"), Err(LexError::Unexpected { ch: '!', at: 0 }));
}

#[test]
fn spacing_case_and_comments_do_not_change_the_normal_form() {
    let canonical = r#""flag" IN (0, 1)"#;
    for written in [
        r#""flag" IN (0, 1)"#,
        "flag in (0,1)",
        "FLAG  IN(0 ,  1)",
        "flag\n in /* the two values */ (0, 1) -- end",
        "`flag` IN (0, 1)",
        "[FLAG] IN (0, 1)",
        "((flag IN (0, 1)))",
        "(\"flag\" IN (0, 1))",
    ] {
        assert_eq!(norm(written), canonical, "{written}");
    }
}

#[test]
fn function_names_are_lower_case_and_touch_their_parenthesis() {
    assert_eq!(norm("JSON_VALID( data )"), r#"json_valid("data")"#);
    assert_eq!(norm("length(a) > 0 AND lower ( b ) = 'x'"), r#"length("a") > 0 AND lower("b") = 'x'"#);
}

#[test]
fn inner_parentheses_are_kept() {
    assert_eq!(norm("(a) AND (b)"), r#"("a") AND ("b")"#);
    assert_eq!(norm("((a OR b) AND c)"), r#"("a" OR "b") AND "c""#);
}

#[test]
fn keywords_are_upper_case_and_values_are_kept() {
    assert_eq!(norm("null"), "NULL");
    assert_eq!(norm("current_timestamp"), "CURRENT_TIMESTAMP");
    assert_eq!(norm("x is not null and y = true"), r#""x" IS NOT NULL AND "y" = TRUE"#);
    assert_eq!(norm("'It''s'"), "'It''s'");
    assert_eq!(norm("x'00FF'"), "x'00FF'");
    assert_eq!(norm("0x1F"), "0x1F");
}

#[test]
fn double_quoted_identifiers_keep_their_case() {
    assert_eq!(norm("Mixed"), r#""mixed""#);
    assert_eq!(norm("[Mixed]"), r#""mixed""#);
    assert_eq!(norm(r#""Mixed""#), r#""Mixed""#);
}

#[test]
fn signs_and_operators() {
    assert_eq!(norm("-5"), "-5");
    assert_eq!(norm("- 5"), "-5");
    assert_eq!(norm("+1.5"), "1.5");
    assert_eq!(norm("(-9223372036854775808)"), "-9223372036854775808");
    assert_eq!(norm("a-5"), r#""a" - 5"#);
    assert_eq!(norm("a IN (-1, +2)"), r#""a" IN (-1, 2)"#);
    assert_eq!(norm("NULL - 1"), "NULL - 1");
    assert_eq!(norm("NOT -a"), r#"NOT -"a""#);
    assert_eq!(norm("- -1"), "- -1");
    assert_eq!(norm("a==b"), r#""a" = "b""#);
    assert_eq!(norm("a<>b"), r#""a" != "b""#);
    assert_eq!(norm("~a"), r#"~"a""#);
    assert_eq!(norm("t.a"), r#""t"."a""#);
}

#[test]
fn a_quoted_keyword_is_an_identifier_and_stays_apart_from_the_keyword() {
    assert_eq!(norm(r#""order" > 0"#), r#""order" > 0"#);
    assert_eq!(norm("ORDER"), "ORDER");
    assert_ne!(norm(r#""order""#), norm("order"));
}

#[test]
fn double_minus_is_a_comment_and_spaced_minus_is_not() {
    assert_eq!(norm("a - -1"), r#""a" - -1"#);
    assert_eq!(norm("a- -1"), r#""a" - -1"#);
    assert_eq!(norm("a--1"), r#""a""#);
}

#[test]
fn a_fallback_keyword_used_as_a_name_keeps_a_binary_operator() {
    // KEY is a keyword that SQLite also takes as a name.
    assert_eq!(norm("key + 1 > 0"), "KEY + 1 > 0");
    assert_eq!(norm("x IN (1) - 1"), r#""x" IN (1) - 1"#);
    assert_eq!(norm("CASE WHEN x THEN -1 ELSE +2 END - 1"), r#"CASE WHEN "x" THEN -1 ELSE 2 END - 1"#);
    assert_eq!(norm("x AND -1"), r#""x" AND -1"#);
}

#[test]
fn every_operator_is_one_token() {
    for op in ["||", "<>", "!=", "==", "<=", ">=", "<<", ">>", "->", "->>", "+", "-", "*", "/", "%", "&", "|", "<", ">", "="] {
        assert_eq!(kinds(&format!("a {op} b")), vec![(TokenKind::Word, "a"), (TokenKind::Op, op), (TokenKind::Word, "b")], "{op}");
    }
}

/// True when SQLite reads `text` as one numeric literal. Allowed text built from a variable: the lexer under test is
/// compared with SQLite on the same text, so the text is the input of both.
fn sqlite_reads_one_number(conn: &rusqlite::Connection, text: &str) -> bool {
    conn.query_row(&format!("SELECT typeof({text})"), [], |r| r.get::<_, String>(0)).is_ok_and(|kind| kind == "integer" || kind == "real")
}

#[test]
fn the_tokenizer_reads_a_number_where_sqlite_does() {
    let conn = ferrobase_data::connection::open_in_memory().expect("open");
    for text in [
        "5", ".5", "5.", "1e5", "1E+5", "1e-5", "0x1F", "0X1f", "1_000", "1_000.5", "1.5_5", "1e1_0", "0x1_F", "1__0", "1_", "0x_1", "1e",
        "1e+", "5..", "0x", "1_e5", "1._5",
    ] {
        let one_number = matches!(tokenize(text).as_deref(), Ok([token]) if token.kind == TokenKind::Num);
        assert_eq!(one_number, sqlite_reads_one_number(&conn, text), "{text}");
    }
}
