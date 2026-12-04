//! Test ids in SQL text, for the tests whose SQL is also the text of a migration file. A file that
//! needs it includes it with `#[path = "support/ids.rs"] mod ids;`: it is apart from the schema
//! strategy of `support/mod.rs`, which these files do not use.
use ferrobase_data::test_id;

/// `sql` with each `'@name'` in it replaced by the quoted test id of the name: the ids of the rows of
/// these tests are test ids, and their SQL names them by their names.
pub fn ids(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(at) = rest.find("'@") {
        out.push_str(&rest[..=at]);
        let end = rest[at + 2..].find('\'').expect("a closing quote") + at + 2;
        out.push_str(&test_id(&rest[at + 2..end]));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}
