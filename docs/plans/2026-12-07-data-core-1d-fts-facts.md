# Data core 1d: the facts of FTS5

Each fact of section 4.1 of `docs/specs/2026-12-07-data-core-1d-fts-design.md`, and the facts F23 to F25 of the plan, is a test in `crates/ferrobase-data/tests/fts_facts.rs`. The tests ran on the Linux build machine with `cargo test -p ferrobase-data --test fts_facts -- --nocapture`.

SQLite version: 3.50.2 (`SELECT sqlite_version()`, the bundled SQLite of `libsqlite3-sys` 0.35).

The status is "Proved" when SQLite does what the spec states, "Refuted" when it does not, and "Changed" when the fact holds with a different detail. A row N1 to N5 is a spike of a later task.

| # | Fact | Status | Test | Value |
|---|---|---|---|---|
| F1 | FTS5 is compiled in; the three tokenizers make a table | Proved | `f1_fts5_is_compiled_in_and_the_three_tokenizers_make_a_table` | `ENABLE_FTS5` is in `pragma_compile_options` |
| F2 | The preupdate hook reports the shadow tables, not the virtual table | Proved | `f2_the_preupdate_hook_reports_the_shadow_tables_and_not_the_virtual_table` | 8 calls for one insert with `prefix='2 3'`: 1 for `t`, 7 for `_t:fts_docsize`, `_t:fts_data`, `_t:fts_idx` |
| F3 | The triggers keep the index equal (insert, update, delete, cascade, rollback, rollback to a savepoint) | Proved | `f3_the_triggers_keep_the_index_equal` | `integrity-check` passes after each; without the update trigger it fails |
| F4 | `REPLACE` needs `recursive_triggers = ON` | Proved | `f4_replace_needs_recursive_triggers` | Off: `integrity-check` fails; on: it passes |
| F5 | An update with equal values writes nothing to the index | Proved | `f5_an_update_with_equal_values_writes_nothing_to_the_index` | The hook sees only `t:update` |
| F6 | A 'delete' with values that are not the indexed values is unpredictable | Documentation | none | fts5.html, section 6.3; no test |
| F7 | A rebuild without the rowid gives new rowids | Proved | `f7_a_rebuild_without_the_rowid_gives_new_rowids` | Named columns: `a=1, d=2, e=3`; with `rowid`: `a=1, d=4, e=5`. `VACUUM` kept `a=1, d=4, e=5` (printed, not asserted) |
| F8 | The `_doc` layout behaves as the `id` primary key | Changed | `f8_the_doc_layout_behaves_as_the_id_primary_key` | Same plan text (`SEARCH t USING INDEX sqlite_autoindex_t_1 (id=?)`) and same message (`UNIQUE constraint failed: t.id`). The extended code differs: `SQLITE_CONSTRAINT_UNIQUE` (2067) for the `_doc` layout, `SQLITE_CONSTRAINT_PRIMARYKEY` (1555) for today's layout. `database.rs:977` maps both codes the same way |
| F9 | Drop of the content table drops the triggers and keeps the index | Proved | `f9_drop_of_the_content_table_drops_the_triggers_and_keeps_the_index` | A rebuild that copies `_doc` passes `integrity-check`; one that does not copy `_doc` fails it. After `DROP TABLE "_t:fts"`, an insert fails: `no such table: main._t:fts` |
| F10 | The objects are made, filled and dropped in one transaction | Proved | `f10_the_objects_are_made_filled_and_dropped_in_one_transaction` | `COMMIT` passes |
| F11 | Cost of a fill | Open | none | Task 2 prints the costs |
| F12 | `EXISTS` is cheap for ids; `IN` is cheap for all rows | Proved | `f12_exists_is_cheap_for_ids_and_in_is_cheap_for_all_rows` | 3 ids, `common`: `EXISTS` 89 steps, `IN` 519 544 steps (the spec has 519 543). All rows, `rare`: `IN` 220 steps, `EXISTS` 316 053 steps |
| F13 | Both forms are 0 or 1 and work over a derived table | Proved | `f13_both_forms_are_0_or_1_and_work_over_a_derived_table` | `integer:1`, `integer:0`, `integer:0` for each form and each source |
| F14 | A quoted string is one phrase | Proved | `f14_a_quoted_string_is_one_phrase` | A NUL: `unterminated string`; an empty text: `fts5: syntax error near ""` |
| F15 | A string with no token | Proved | `f15_a_string_with_no_token` | Ignored beside a space, `OR` and `NOT`; alone, no row and no error; with `AND`, no row |
| F16 | A column filter restricts the whole expression | Proved | `f16_a_column_filter_restricts_the_whole_expression` | `{"title"} : (("a" "b"*) NOT ("c" OR "d"))` gives the rows 1 and 4 only |
| F17 | `snippet()` in a scalar subquery | Proved | `f17_snippet_in_a_scalar_subquery` | Hit: `the \u{1}fox\u{2} runs far`; column with no match: `nothing to see`; NULL column: NULL |
| F18 | `bm25()` reads table-wide counts | Source reading | none | `sqlite3.c:238632-238657`; fts5.html 5.1.1 |
| F19 | `unicode61` folds case and diacritics | Proved | `f19_unicode61_folds_case_and_diacritics` | `unicode` finds `Ünïcödé`; `strasse` and `ss` do not find `Straße`; `東京` does not find `東京都に住んでいます`; `fox` finds `foxes` with `porter` only |
| F20 | `trigram` finds a substring of three characters | Proved | `f20_trigram_finds_a_substring_of_three_characters` | `東京都`, `ox j`, `Ünï` find their rows; `東京` finds no row |
| F21 | A read-only connection reads the index; a colon is valid in the name | Proved | `f21_a_read_only_connection_reads_the_index_and_a_colon_is_valid_in_the_name` | Shadow tables: `_t:fts_config`, `_t:fts_data`, `_t:fts_docsize`, `_t:fts_idx` |
| F22 | The shape model holds a primary key on any column | Code | none | `shape.rs:115-116`, `read.rs:156-180` |
| F23 | What the authorizer sees for a write to a table with an index | Proved | `f23_what_the_authorizer_sees_for_a_write_to_a_table_with_an_index` | See below |
| F24 | `REPLACE` reports a delete and an insert to the preupdate hook | Proved | `f24_replace_reports_a_delete_and_an_insert_to_the_preupdate_hook` | `t:delete`, `t:insert`; the new row has another `_doc`; `integrity-check` passes. With `recursive_triggers` off, the hook also sees `t:delete`, `t:insert` (printed) |
| F25 | A `trigram` term of fewer than three characters | Proved | `f25_a_trigram_term_of_fewer_than_three_characters` | See below |
| N1 | `recursive_triggers = ON` changes nothing else | open | Task 3 | |
| N2 | The time of a snapshot of a search | open | Task 2 | |
| N3 | The generator holds the `_doc` layout | open | Task 4 | |
| N4 | A TanStack DB collection with `utils` | open | Task 5 | |

## F23: the authorizer

For each write to `t`, the authorizer sees an `Insert` on `_t:fts` with the accessor of the trigger: `_t:fts_ai` for an insert, `_t:fts_au` for an update, `_t:fts_ad` for a delete, and both `_t:fts_ad` and `_t:fts_ai` for `INSERT OR REPLACE`.

The authorizer also sees the statements of FTS5 itself. FTS5 prepares them on the same connection, and the authorizer sees them as top-level SQL, with no accessor. FTS5 keeps them prepared, so only the first write that needs a statement shows it. The pairs that the run printed:

| Statement | Pairs on shadow tables |
|---|---|
| The first insert | `Insert _t:fts_docsize`, `Insert _t:fts_data`, `Read(k) _t:fts_config`, `Read(v) _t:fts_config`, `Insert _t:fts_idx` |
| The first update | `Delete _t:fts_docsize`, `Read(id) _t:fts_docsize` |
| Delete, insert, replace after these | none |

An authorizer that refuses top-level access to a table whose name starts with `_` would refuse the statements of FTS5 too, and only on the first write of each connection.

## F25: a short trigram term

With `trigram`, a term of fewer than three characters matches no row when it is alone, and it is ignored beside other terms and after `NOT`: for the row `the fox jumps`, `("ox")` gives no row, `("fox" "ox")` gives the row, and `(("fox") NOT ("ox"))` gives the row.
