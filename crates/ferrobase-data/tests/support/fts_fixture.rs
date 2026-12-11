//! The index of spec section 6.2 for the table `t`: the FTS5 table `_t:fts` over the columns `title` and
//! `body`, and its three triggers. The facts test (`fts_facts.rs`) and the measurement (`fts_measure.rs`)
//! include this file.

/// The `tokenize` option of the analyzer `words`.
pub const TOKENIZE_WORDS: &str = "unicode61 remove_diacritics 2";

/// The three triggers of spec section 6.2, for the table `t`.
pub const TRIGGERS: &str = r#"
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
"#;

/// The SQL that makes the index of `t` and its triggers. `tokenize` and `prefix` are constants of the tests.
pub fn index_sql(tokenize: &str, prefix: Option<&str>) -> String {
    let prefix = prefix.map(|p| format!(", prefix='{p}'")).unwrap_or_default();
    format!(
        r#"CREATE VIRTUAL TABLE "_t:fts" USING fts5("title", "body", content='t', content_rowid='_doc', tokenize='{tokenize}'{prefix});
        {TRIGGERS}"#
    )
}
