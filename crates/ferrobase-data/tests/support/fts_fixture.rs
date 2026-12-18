//! The index of spec section 6.2 for the table `t`: the FTS5 table `_t:fts` over the columns `title` and
//! `body`, and its three triggers. The facts test (`fts_facts.rs`) and the measurement (`fts_measure.rs`)
//! include this file.

/// The `tokenize` option of the analyzer `words`.
pub const TOKENIZE_WORDS: &str = "unicode61 remove_diacritics 2";

/// The three triggers of spec section 6.2, for the table `t`. A macro, so that `concat!` can join them to the index
/// statements at compile time.
macro_rules! triggers {
    () => {
        r#"
    CREATE TRIGGER "_t:fts_ai" AFTER INSERT ON "t" BEGIN
        INSERT INTO "_t:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
    END;
    CREATE TRIGGER "_t:fts_ad" AFTER DELETE ON "t" BEGIN
        INSERT INTO "_t:fts"("_t:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
    END;
    CREATE TRIGGER "_t:fts_au" AFTER UPDATE OF "title", "body", "_doc" ON "t"
    WHEN old."title" IS NOT new."title" OR old."body" IS NOT new."body" OR old."_doc" IS NOT new."_doc" BEGIN
        INSERT INTO "_t:fts"("_t:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
        INSERT INTO "_t:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
    END;
"#
    };
}

/// Only `fts_facts.rs` runs the triggers alone; the other files that include this one use `index_sql`.
#[allow(dead_code)]
pub const TRIGGERS: &str = triggers!();

macro_rules! index {
    ($tokenize:literal, $prefix:literal) => {
        concat!(
            r#"CREATE VIRTUAL TABLE "_t:fts" USING fts5("title", "body", content='t', content_rowid='_doc', tokenize='"#,
            $tokenize,
            "'",
            $prefix,
            ");\n",
            triggers!()
        )
    };
}

/// The SQL that makes the index of `t` and its triggers: one static statement for each (tokenize, prefix) that the
/// tests use.
pub fn index_sql(tokenize: &str, prefix: Option<&str>) -> &'static str {
    match (tokenize, prefix) {
        ("unicode61 remove_diacritics 2", None) => index!("unicode61 remove_diacritics 2", ""),
        ("unicode61 remove_diacritics 2", Some("2 3")) => index!("unicode61 remove_diacritics 2", ", prefix='2 3'"),
        ("porter unicode61 remove_diacritics 2", None) => index!("porter unicode61 remove_diacritics 2", ""),
        ("trigram remove_diacritics 1", None) => index!("trigram remove_diacritics 1", ""),
        ("nosuch", None) => index!("nosuch", ""),
        other => panic!("no static index statement for {other:?}"),
    }
}
