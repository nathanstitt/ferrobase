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
| F8 | The `_doc` layout behaves as the `id` primary key | Proved | `f8_the_doc_layout_behaves_as_the_id_primary_key` | Same plan text (`SEARCH t USING INDEX sqlite_autoindex_t_1 (id=?)`) and same message (`UNIQUE constraint failed: t.id`). Note (the spec claims no code): the extended code is `SQLITE_CONSTRAINT_UNIQUE` (2067) for the `_doc` layout and `SQLITE_CONSTRAINT_PRIMARYKEY` (1555) for today's layout; `database.rs:977` maps both codes the same way |
| F9 | Drop of the content table drops the triggers and keeps the index | Proved | `f9_drop_of_the_content_table_drops_the_triggers_and_keeps_the_index` | A rebuild that copies `_doc` passes `integrity-check`; one that does not copy `_doc` fails it. After `DROP TABLE "_t:fts"`, an insert fails: `no such table: main._t:fts` |
| F10 | The objects are made, filled and dropped in one transaction | Proved | `f10_the_objects_are_made_filled_and_dropped_in_one_transaction` | `COMMIT` passes |
| F11 | Cost of a fill | Measured | `n2_a_snapshot_of_a_search_on_one_million_rows` (`fts_measure.rs`) | 1 000 000 rows of 105 words: fill 288 s, `integrity-check` 35 s, inserts 27 s; 179 512 pages before the fill, 499 118 after (page size 4096). See "N2" below |
| F12 | `EXISTS` is cheap for ids; `IN` is cheap for all rows | Proved | `f12_exists_is_cheap_for_ids_and_in_is_cheap_for_all_rows` | 3 ids, `common`: `EXISTS` 89 steps, `IN` 519 544 steps (the spec said 519 543; the spec is corrected). All rows, `rare`: `IN` 220 steps, `EXISTS` 316 053 steps |
| F13 | Both forms are 0 or 1 and work over a derived table | Proved | `f13_both_forms_are_0_or_1_and_work_over_a_derived_table` | `integer:1`, `integer:0`, `integer:0` for each form and each source |
| F14 | A quoted string is one phrase | Proved | `f14_a_quoted_string_is_one_phrase` | A NUL: `unterminated string`; an empty text: `fts5: syntax error near ""` |
| F15 | A string with no token | Proved | `f15_a_string_with_no_token` | Ignored beside a space, `OR` and `NOT`; alone, no row and no error; with `AND`, no row |
| F16 | A column filter restricts the whole expression | Proved | `f16_a_column_filter_restricts_the_whole_expression` | `{"title"} : (("a" "b"*) NOT ("c" OR "d"))` gives the rows 1 and 4 only |
| F17 | `snippet()` in a scalar subquery | Proved | `f17_snippet_in_a_scalar_subquery` | Hit: `the \u{1}fox\u{2} runs far`; column with no match: `nothing to see`; NULL column: NULL |
| F18 | `bm25()` reads table-wide counts | Source reading | none | `sqlite3.c:238632-238657`; fts5.html 5.1.1 |
| F19 | `unicode61` folds case and diacritics | Proved | `f19_unicode61_folds_case_and_diacritics` | `unicode` finds `Ünïcödé`; `strasse` and `ss` do not find `Straße`; `東京` does not find `東京都に住んでいます`; `fox` finds `foxes` with `porter` only |
| F20 | `trigram` finds a substring of three characters | Proved | `f20_trigram_finds_a_substring_of_three_characters` | `東京都`, `ox j`, `Ünï` find their rows; `東京` finds no row |
| F21 | A read-only connection reads the index; a colon is valid in the name | Proved | `f21_a_read_only_connection_reads_the_index_and_a_colon_is_valid_in_the_name` | The reader is opened as `open_reader` opens it (read-write flags, `query_only = ON`). Shadow tables: `_t:fts_config`, `_t:fts_data`, `_t:fts_docsize`, `_t:fts_idx`. `capture.rs` has the test `the_capture_ignores_the_shadow_tables_of_a_search_index` |
| F22 | The shape model holds a primary key on any column | Code | none | `shape.rs:115-116`, `read.rs:156-180` |
| F23 | What the authorizer sees for a write to a table with an index | Proved | `f23_what_the_authorizer_sees_for_a_write_to_a_table_with_an_index`, `f23_an_authorizer_that_refuses_top_level_access_to_underscore_tables_refuses_the_first_insert` | See below |
| F24 | `REPLACE` reports a delete and an insert to the preupdate hook | Proved | `f24_replace_reports_a_delete_and_an_insert_to_the_preupdate_hook` | `t:delete`, `t:insert`; the new row has another `_doc`; `integrity-check` passes. With `recursive_triggers` off, the hook also sees `t:delete`, `t:insert` (printed) |
| F25 | A `trigram` term of fewer than three characters | Proved | `f25_a_trigram_term_of_fewer_than_three_characters` | See below |
| N1 | `recursive_triggers = ON` changes nothing else | open | Task 3 | |
| N2 | The time of a snapshot of a search | False | `n2_a_snapshot_of_a_search_on_one_million_rows` (`fts_measure.rs`) | A word in 50 % of the rows: 1462 to 1506 ms (median) for each order; a word in 10 %: 459 to 483 ms. See "N2" below |
| N3 | The generator holds the `_doc` layout | open | Task 4 | |
| N4 | A TanStack DB collection with `utils` | open | Task 5 | |

## F23: the authorizer

For each write to `t`, the authorizer sees an `Insert` on `_t:fts` with the accessor of the trigger: `_t:fts_ai` for an insert, `_t:fts_au` for an update, `_t:fts_ad` for a delete, and both `_t:fts_ad` and `_t:fts_ai` for `INSERT OR REPLACE`.

The authorizer also sees the statements of FTS5 itself. FTS5 prepares them on the same connection, and the authorizer sees them as top-level SQL, with no accessor. It sees them each time FTS5 prepares them again:

- at the first use on the connection;
- at the first use after any DDL on the connection (`CREATE TABLE "zz"` before an insert shows the three inserts again);
- at the first use after the authorizer is installed again (`sqlite3_set_authorizer` expires every prepared statement, FTS5's too).

Between these, FTS5 reuses its statements and the authorizer sees none of them. So the time when an authorizer sees them cannot be known in advance. An authorizer must allow them at any time.

The actions that the test `f23_what_the_authorizer_sees_for_a_write_to_a_table_with_an_index` records (top level, on `_t:fts_*`):

| Statement | FTS5's own actions |
|---|---|
| The first insert | `Insert _t:fts_data`, `Insert _t:fts_docsize`, `Insert _t:fts_idx`, `Read _t:fts_config(k)`, `Read _t:fts_config(v)`; also `Select` and `Pragma data_version` |
| The first update | `Delete _t:fts_docsize`, `Read _t:fts_docsize(id)` |
| A second insert or update; a delete; a replace | none |
| An insert after `CREATE TABLE "zz"` | `Insert _t:fts_data`, `Insert _t:fts_docsize`, `Insert _t:fts_idx` |
| An insert after the authorizer is installed again | the same three inserts (and `Pragma data_version`); no read of `_t:fts_config`, which FTS5 read at its first use |
| The first search with `snippet()` | `Read _t:fts_idx(pgno, segid, term)`, `Read _t:fts_docsize(sz, id)`, a top-level `Read t(_doc, title, body)` (the content table, for the snippet), `Select`, `Function match`, `Function snippet`, `Function char` |
| A second search | only the statement's own `Select`, `Function` and `Read _t:fts(_t:fts)` |

An authorizer that refuses top-level access to a table whose name starts with `_` refuses the first insert into `t` with `SQLITE_AUTH` ("authorization denied"); the test `f23_an_authorizer_that_refuses_top_level_access_to_underscore_tables_refuses_the_first_insert` shows it.

**The allow-list that an allow-list authorizer needs, at any time,** for a table `<t>` with a search index, for actions with no accessor:

- `Insert` and `Delete` on `_<t>:fts_data`, `_<t>:fts_idx`, `_<t>:fts_docsize`;
- `Read` on `_<t>:fts_config`, `_<t>:fts_docsize`, `_<t>:fts_idx` (the test saw no `Read` on `_<t>:fts_data`; allowing it too keeps a later SQLite that shows one from failing);
- `Read` of the columns of the content table `<t>` that the index holds, and `_doc`;
- `Select`, `Pragma data_version` (read, no value), and `Function` for `match`, `snippet` and `char` when the statement uses them;
- with an accessor of `_<t>:fts_ai`, `_<t>:fts_au` or `_<t>:fts_ad`: `Insert` on `_<t>:fts` and `Read` of the content table.

## F25: a short trigram term

With `trigram`, a term of fewer than three characters matches no row when it is alone, and it is ignored beside other terms and after `NOT`. For the row `the fox jumps`:

- `("ox")` gives no row, although the row holds `ox`;
- `("fox" "zz")` gives the row (`zz` is not in the row and is ignored), while `("fox" "zzz")` gives no row;
- `("fox" OR "zz")` gives the row;
- `(("fox") NOT ("ox"))` gives the row: the short term excludes nothing. `(("fox") NOT ("fox"))` gives no row.

## N2: the time of a snapshot of a search

**N2: false.** With the limit of ruling A (1000 ms), the three cases of a word in 50 % of the rows fail. The cases of a word in 10 % of the rows pass.

### Method

- The test `n2_a_snapshot_of_a_search_on_one_million_rows` in `crates/ferrobase-data/tests/fts_measure.rs`, `#[ignore]`, release build: `cargo test --release -p ferrobase-data --test fts_measure -- --ignored --nocapture`.
- The machine: the Linux build machine, Xeon X5650 (2010), 24 threads, 125 GB of memory. Other builds ran at the same time. The load (1 minute) was 152 when the command started (the build of the data) and 14 to 8 during the measured cases; 3 to 5 tasks were running at each case. The cores of this machine are several times slower than those of a current server: the times are an upper estimate. The step counts do not depend on the machine.
- The database: one file in WAL mode in a `TempDir`. `/tmp` on that machine is a `tmpfs`, so the file is in memory and no read goes to a disk. The reader is a new connection as `open_reader` makes it (default page cache of 2 MB, no mmap), opened after a `wal_checkpoint(TRUNCATE)`. The measurements are warm: a cold start that reads from a disk is slower.
- The data: 1 000 000 rows. `body` is 100 words drawn with a uniform distribution from 20 000 made-up words (a linear congruential generator with a fixed seed); `title` is 5 such words. Each 10th row also has the word `tenth`, each 2nd row the word `half`. `owner` is `u1` for each 3rd row; `rank` (with the index `ix_t:rank`) and `plain` (no index) are pseudo-random in 0 to 999 999. Real text has a Zipf distribution of words and rows of many lengths. The cost depends on the number of rows that the word is in, so the shape of the other words changes little.
- The index: `unicode61 remove_diacritics 2`, `prefix='2 3'`. The rows were inserted first; then the objects were made and filled with `'rebuild'` in one transaction.
- A snapshot is the two statements of `query_ordered`: the end value (`LIMIT 1 OFFSET ?`, bound to 49, ordered by the first term), then the rows up to the end value (`LIMIT ?`, bound to 10 001). The read rule is `(r."owner" = ?)`, bound to `u1`. The match is the `IN` form of spec section 8.4. The window range has the form that the product makes today (`window_range(..).to_sql(..)`, with the kind guard of `expr.rs`). A second form, a bare comparison (`r."rank" <= ?`), was also measured.
- Each case ran the pair 5 times. The time is from the first `prepare` to the last row read. "Steps" is `SQLITE_STMTSTATUS_VM_STEP` of each statement; no statement made a full scan (`FULLSCAN_STEP` 0), and each sorted one time (`SORT` 1).

### The numbers (the product's range form)

| Word | Order | Median (ms) | Low | High | Rows | Steps: end value | Steps: rows | Steps: pair |
|---|---|---|---|---|---|---|---|---|
| `tenth` (10 %) | `rank` asc (index) | 459.5 | 458.5 | 472.9 | 50 | 1 267 770 | 1 767 504 | 3 035 274 |
| `tenth` (10 %) | `plain` asc (no index) | 483.2 | 465.2 | 529.5 | 50 | 1 267 755 | 1 767 504 | 3 035 259 |
| `tenth` (10 %) | `id` desc | 470.2 | 468.6 | 471.6 | 50 | 1 399 981 | 1 467 509 | 2 867 490 |
| `half` (50 %) | `rank` asc (index) | 1465.8 | 1441.8 | 1479.6 | 50 | 6 334 666 | 8 834 164 | 15 168 830 |
| `half` (50 %) | `plain` asc (no index) | 1462.3 | 1459.6 | 1464.5 | 50 | 6 334 690 | 8 834 164 | 15 168 854 |
| `half` (50 %) | `id` desc | 1506.2 | 1495.5 | 1514.5 | 50 | 6 999 978 | 7 334 172 | 14 334 150 |

With the bare range form, the rows statement takes 1 167 490 steps (10 %) and 5 834 156 steps (50 %) for each order, and the medians are 446 to 460 ms (10 %) and 1389 to 1500 ms (50 %). The kind guard is about one third of the steps of the rows statement and 0 % to 8 % of the time of the pair.

The id query of a commit (the `EXISTS` form, 3 ids): 109 steps, median 0.42 ms (`tenth`) and 0.29 ms (`half`), 3 rows. Plan: `SEARCH r USING INDEX sqlite_autoindex_t_1 (id=?) | CORRELATED SCALAR SUBQUERY 1 | SCAN _t:fts VIRTUAL TABLE INDEX 0:=M2`.

### The plans

All 12 statements of the six cases have the same plan, for each order and each range form:

```
SEARCH r USING INTEGER PRIMARY KEY (rowid=?)
LIST SUBQUERY 1
  SCAN _t:fts VIRTUAL TABLE INDEX 0:M2
  CREATE BLOOM FILTER
USE TEMP B-TREE FOR ORDER BY
```

SQLite reads all rows of the word from the index, reads each of these rows from the table, applies the read rule and the range, and sorts what is left. It does not use `ix_t:rank`, also for the order on `rank`. So the cost grows with the number of rows that hold the word, not with the limit; the order and the index change nearly nothing. For each row that holds the word, the end-value statement takes about 13 steps (14 for `id`) and the rows statement about 18 (15 for `id`; 12 with the bare range form).

### What follows

- The cost is linear in the number of rows of the table that hold the word, including rows that the user cannot read. On this machine, 1000 ms is about 6 600 000 steps (10 % cases) to 10 300 000 steps (50 % cases). A budget in steps is the measure to set, not one in milliseconds.
- The path of spec section 4.2 for "false" applies: a step budget on the snapshot statement (SQLite's progress handler), and `too_many_rows` with the message "narrow the search". The owner sets the budget; Tasks 14 and 17 use it.
- Not measured: when the `IN` term cannot drive the loop (`+r."_doc" IN (...)`), the plan of the end-value statement is `SCAN r USING INDEX ix_t:rank` with the `IN` list as a probe (seen with the sqlite3 shell 3.54.0, not with the bundled 3.50.2 and not timed). That plan still reads all rows of the word from the index into the list, but it reads only the table rows up to the 50th match, and it does not sort.
