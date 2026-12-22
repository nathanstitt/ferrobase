//! The statements that an app file (`<app>/migrations/`) may hold: `ALTER TABLE "users" ADD [COLUMN] "<c>" …;` and
//! `ALTER TABLE "users" DROP [COLUMN] "<c>";`, where `<c>` is no built-in column of `users`. An add has no `GENERATED`,
//! `AS`, `REFERENCES` or `COLLATE`. Names may be quoted or bare,
//! in any ASCII case. The runner checks each section before the migration transaction opens; the snapshot check after
//! the statements is the second layer (see `first_violation` in `run.rs`).
use std::collections::BTreeSet;

use crate::{
    lex::{self, Token, TokenKind},
    run::RunError,
};

/// Checks each statement of one section of the app file `file`. `builtin_columns` are the lower-case columns of `users`
/// that the built-in files make.
///
/// # Errors
///
/// [`RunError::AppFileRefused`] for the first statement that is not an add or a drop of an own column of `users`.
pub(crate) fn check_app_section(file: &str, statements: &[String], builtin_columns: &BTreeSet<String>) -> Result<(), RunError> {
    let refused = |reason: String| RunError::AppFileRefused { file: file.to_string(), reason };
    for statement in statements {
        let tokens = lex::tokenize(statement).map_err(|error| refused(format!("its SQL cannot be read: {error}")))?;
        let column = own_column(&tokens).map_err(|reason| refused(format!("{reason}: {}", statement.trim())))?;
        if builtin_columns.contains(&column.to_ascii_lowercase()) {
            return Err(refused(format!("{column} is a built-in column of users")));
        }
    }
    Ok(())
}

/// The column of an `ALTER TABLE users ADD|DROP [COLUMN] <c>` statement; `Err` says why the statement is no such statement.
fn own_column(tokens: &[Token<'_>]) -> Result<String, &'static str> {
    const NOT_ALLOWED: &str = "the statement is no ALTER TABLE \"users\" ADD COLUMN or DROP COLUMN";
    let word = |at: usize, keyword: &str| tokens.get(at).is_some_and(|token| token.is_word(keyword));
    if !(word(0, "ALTER") && word(1, "TABLE")) {
        return Err(NOT_ALLOWED);
    }
    let table = tokens.get(2).filter(|token| matches!(token.kind, TokenKind::Word | TokenKind::Ident)).and_then(Token::name);
    if !table.is_some_and(|table| table.eq_ignore_ascii_case("users")) {
        return Err(NOT_ALLOWED);
    }
    let drop = word(3, "DROP");
    if !(drop || word(3, "ADD")) {
        return Err(NOT_ALLOWED);
    }
    let at = if word(4, "COLUMN") { 5 } else { 4 };
    let column =
        tokens.get(at).filter(|token| matches!(token.kind, TokenKind::Word | TokenKind::Ident)).and_then(Token::name).ok_or(NOT_ALLOWED)?;
    // One statement, and a drop names only its column.
    let rest = &tokens[at + 1..];
    if !rest.last().is_some_and(|token| token.kind == TokenKind::Semicolon) {
        return Err("the statement has no ; at its end");
    }
    let semicolons = rest.iter().filter(|token| token.kind == TokenKind::Semicolon).count();
    if semicolons != 1 || (drop && rest.len() != 1) {
        return Err(NOT_ALLOWED);
    }
    // These would pass the snapshot check only as a shape mismatch at the next start: `pragma_table_info` hides a
    // generated column, and a foreign key or a collation is a shape that the app cannot declare.
    if ["GENERATED", "AS", "REFERENCES", "COLLATE"].iter().any(|keyword| rest.iter().any(|token| token.is_word(keyword))) {
        return Err("an added column may have no GENERATED, AS, REFERENCES or COLLATE");
    }
    Ok(column)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(statement: &str) -> String {
        let builtin: BTreeSet<String> = ["id".to_string(), "name".to_string()].into();
        match check_app_section("0001_x.sql", &[statement.to_string()], &builtin) {
            Err(RunError::AppFileRefused { reason, .. }) => reason,
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn a_statement_with_no_semicolon_is_refused_for_its_semicolon() {
        let message = reason(r#"ALTER TABLE "users" ADD COLUMN "nickname" TEXT"#);
        assert!(message.starts_with("the statement has no ; at its end"), "{message}");
        let message = reason(r#"ALTER TABLE "users" DROP COLUMN "nickname""#);
        assert!(message.starts_with("the statement has no ; at its end"), "{message}");
    }

    #[test]
    fn own_adds_and_drops_pass_and_two_statements_do_not() {
        assert_eq!(
            check_app_section("0001_x.sql", &[r#"alter table Users add "nickname" TEXT;"#.to_string()], &BTreeSet::new()).ok(),
            Some(())
        );
        assert_eq!(
            check_app_section("0001_x.sql", &[r#"alter table users drop column "nickname";"#.to_string()], &BTreeSet::new()).ok(),
            Some(())
        );
        let message = reason(r#"ALTER TABLE "users" DROP COLUMN "nickname"; DROP TABLE "users";"#);
        assert!(message.starts_with("the statement is no ALTER TABLE"), "{message}");
    }

    #[test]
    fn an_add_with_a_generated_column_a_foreign_key_or_a_collation_is_refused() {
        for statement in [
            r#"ALTER TABLE "users" ADD COLUMN "upper" TEXT GENERATED ALWAYS AS (upper("name")) VIRTUAL;"#,
            r#"ALTER TABLE "users" ADD COLUMN "upper" TEXT AS (upper("name"));"#,
            r#"ALTER TABLE "users" ADD COLUMN "team" TEXT REFERENCES "teams"("id");"#,
            r#"alter table users add "nickname" TEXT collate nocase;"#,
        ] {
            let message = reason(statement);
            assert!(message.starts_with("an added column may have no GENERATED, AS, REFERENCES or COLLATE"), "{statement}: {message}");
        }
    }
}
