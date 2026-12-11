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
| N1 | `recursive_triggers = ON` changes nothing else | True | Task 3: the whole workspace suite; `search_write.rs` | Same results before and after, plus the 4 new tests. See "N1" below |
| N2 | The time of a snapshot of a search | False | `n2_a_snapshot_of_a_search_on_one_million_rows` (`fts_measure.rs`) | A word in 50 % of the rows: 1462 to 1506 ms (median) for each order; a word in 10 %: 459 to 483 ms. See "N2" below |
| N3 | The generator holds the `_doc` layout | False as stated; true with the four copy rules | Task 4: `generate.rs` (the `doc` tests), `generate_property.rs` | `search removed` asked for `--allow-drop notes._doc`. See "N3" below |
| N4 | A TanStack DB collection with `utils` | True | Task 5: `client/tests/search-facts.test.ts` | The four parts hold. See "N4" below |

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

## N1: `recursive_triggers = ON` on each connection that writes

**N1: true.** With the pragma on, every test of the workspace that passed before passes, and no test changed its result.

The change (commit `b07136f`): `ferrobase_data::search::WRITER_PRAGMAS` (`PRAGMA recursive_triggers = ON;`) runs on the writer connection after its set-up batch (`open_writer_connection`), again after each `with_writer` closure that turned it off (`restore_write_pragmas`, called by `restore_writer`), before `BEGIN IMMEDIATE` of each migration transaction (`in_migration_transaction`), and after the open of `data new-id`. (The group review of Tasks 1 to 5 removed the line after the open of `migrate down`: that command writes only through `in_migration_transaction`, so the line had no effect. The tests `the_connection_of_down_has_recursive_triggers_on` and `the_connection_of_new_id_has_recursive_triggers_on` read the pragma from a trigger on `_migrations` and on `_meta`.) The product has no trigger before part 1d, so the pragma has no effect on any write of the product today.

The commands, on the Linux build machine `brokkr` (Rust 1.100.1, Node 26.14.0, pnpm 12), first on `b950a7b` (before) and then on `b07136f` (after), each state in one run:

1. `cargo test --workspace --no-fail-fast`
2. `sh -c 'cargo build --release -p ferrobase && cd client && pnpm exec vitest run'`
3. `sh -c 'cd e2e && pnpm exec playwright test'`

| Command | Before (`b950a7b`) | After (`b07136f`) |
|---|---|---|
| Cargo: test binaries | 127 | 128 (new: `search_write`) |
| Cargo: tests | 2058 passed, 0 failed, 8 ignored | 2062 passed, 0 failed, 8 ignored (new: the 3 tests of `search_write.rs` and `a_migration_runs_with_recursive_triggers_on`) |
| Client (vitest) | 46 files, 944 passed | 46 files, 944 passed |
| Browser (Playwright) | 60 passed | 60 passed |

The new tests: the writer reads `recursive_triggers` 1; a closure that turns it off gets it back for the next closure; an `INSERT OR REPLACE` in a closure on a table with the index of the facts fixture keeps `integrity-check` passing (before the change it failed, as F4 says); a migration's data step runs with the pragma on.

A first run of the "before" state on the old build machine (Xeon X5650, under load) had one failure in another crate: `ferrobase --test serve`, `the_connection_limits_of_the_flags_are_in_force_and_ready_tells_the_frame_limit`, got HTTP 503 for the connection of `bob`. The test sends `hello` on a third socket of `alice`, reads the refusal and its close frame, and then opens the socket of `bob`; the server frees the place of the refused socket only when its connection task ends (`serve` holds `SocketSlot` until it returns), which can be after the client has read the close frame. So the test races the server on a slow machine. It has no trigger and no write, and it is not an effect of the pragma (it failed before the change). It passed in both runs on `brokkr`. It is reported to the owner; part 1d does not change it.

## N3: the generator and the `_doc` layout

**N3 as the spec states it is false.** At `b07136f` (the generator code is as at `d8c70a8`), with only the canonical DDL of section 6.1 in place (`column_definitions` writes the `_doc` layout for a collection with search), the generator:

- asked for a decision when a collection loses search: `notes._doc: the schema no longer has this field; pass --allow-drop notes._doc` (test `search_removed_rebuilds_into_the_plain_layout_with_no_decision`);
- listed `notes_notes._doc` in `loses_on_down` of a migration that adds search (test `search_added_rebuilds_into_the_doc_layout_with_no_decision`);
- offered `_doc` as a rename target of a gone `int` field: `--rename notes.n:notes._doc or --allow-drop notes.n` (test `a_gone_int_field_is_not_offered_a_rename_to_doc`).

The copy itself was already right: a column that both tables have is copied (`"_doc"`), and a column that only one table has is left out of the copy, so SQLite assigns `_doc` to the rows of a table that gains it.

**With the four copy rules of Task 4 the property holds.** The rules, in `Planner::table` and `Source::addable` (`crates/ferrobase-migrate/src/generate.rs`):

1. `_doc` is never a gone column: no decision and no entry in `loses_on_up` or `loses_on_down`; the table is still rebuilt.
2. `_doc` is never a new column that a gone column may be renamed to.
3. The copy keeps `_doc` when both tables have it, and leaves it out when only one has it (no code change was needed).
4. `Source::addable` is `false` for `_doc` (it was already false through `schema_field`; the arm makes it explicit).

The fixed tests (`crates/ferrobase-migrate/tests/generate.rs`): the canonical text of section 6.1; search added (no decision, no loss, `_doc` assigned in the rowid order of the old table: rows inserted as n3, n1, n2 get 1, 2, 3 in that order); search removed (no decision, no loss); a rebuild for a type change keeps `_doc` 1, 5 and 9 (rows deleted between); no rename to `_doc` is offered; the down of "search added" gives the first shape and rows back.

The property test (`generate_property.rs`): a collection gets a search index with the chance 1 in 3 when it has a `text` field (1 to 8 such fields, a random analyzer and `prefix_index`); the edit "search added or removed" is new (`EDITS` is 19); an edit that removes, renames or retypes an indexed field keeps the index valid. The rows of a table with search have keys with gaps (1, 4, 7, ...), so a rebuild that let SQLite assign the keys again would not keep them; with that defect put into the copy on purpose, the property failed (`app_a_b._doc ...: expected Exact(Integer(4)), found Integer(2)`). After `up` and after `down`, each row of a table that has `_doc` before and after keeps its `_doc`, and each table with `_doc` has a distinct integer key in each row. The hand-written DDL of a table with search is `id text not null, ..., _doc integer primary key, unique (id)`.

Note (the group review of Tasks 1 to 5 corrected two statements of the Task 4 report): the gaps in the keys are not necessary to find that copy defect: the review put the defect in with consecutive `_doc` values, and the property also failed. And rule 1 is not covered by the fixed tests only: the property test also fails when a gone `_doc` asks for a decision.

The counters of the two fixed-seed tests (`the_strategy_reaches_every_arm_...`), each asserted above zero:

| Counter | Canonical A (500 cases) | Hand-written A (200 cases) |
|---|---|---|
| cases with search added | 13 | 4 |
| cases with search removed | 11 | 4 |
| cases with a rebuild that keeps _doc | 31 | 14 |

## N4: a TanStack DB collection with `utils` that replaces its rows

**N4: true.** The test `client/tests/search-facts.test.ts` runs `@tanstack/db` 1.0.0-rc.1.6 against a model server in the test: `utils.search(text)` sends a request, the test answers the requests in the order it chooses, and the answer for the last text asked replaces the rows. The lines are of `client/node_modules/@tanstack/db/src`.

| Part | Answer | Test | Source |
|---|---|---|---|
| The options carry `utils` with their type | True. `collection.utils.search` has the type `(text: string) => Promise<void>`, and `collection.utils` is the object of the options (the same object) | `the_options_can_carry_utils_with_their_type` | `collection/index.ts:309-321` (the overload with `utils: TUtils` required), `collection/index.ts:465-480` (`this.utils = collectionUtils`, "Preserve the adapter's object identity") |
| A sync replaces all rows in one transaction after ready | True. After `markReady()`, `begin()`, a `delete` for each held key, an `insert` for each new row and `commit()` give a listener exactly one batch; `size` in the listener is 2, never 0. A key deleted and inserted again with an equal value is not in the batch; with `red` (r1, r2) replaced by `fox` (r1, r3) the batch is `delete r2`, `insert r3` | `a_sync_can_replace_all_rows_in_one_transaction_after_ready` | `types.ts:446-471` (`begin`, `write`, `commit`), `collection/state.ts:1106` (`commitPendingTransactions`), `collection/state.ts:1229` ("All queued transactions publish as one batch") |
| `utils` reaches the running sync | True. `utils` and the sync function share the adapter's closure. Two calls before the first answer: the answer of the first text is dropped, the first promise resolves with the rows of the second text, and no row of the first text ever shows | `utils_can_reach_the_running_sync` | the adapter's own code (the test); TanStack DB keeps the `utils` object (`collection/index.ts:480`) |
| `cleanup()` and `preload()` start the sync again | True. `cleanup()` runs the cleanup that the sync returned, the status is `cleaned-up` and the rows are gone; `preload()` runs the sync function again, and `utils.search` reaches the new run | `cleanup_and_preload_start_the_sync_again` | `collection/index.ts:1344` (`cleanup`), `collection/sync.ts:202-210` (`startSync` from `cleaned-up`), `collection/sync.ts:480` (the sync's cleanup is kept), `collection/index.ts:692` (`preload`) |

Notes for Task 20:

- A listener with `includeInitialState: true` on an empty collection gets one empty batch first.
- In one run, a listener with no initial state that was added after the rows came got `insert r3` and no `delete r2`; with a second listener added before it, it got both. The test does not assert this, as the cause was not found. `ferrobaseSearch` must not depend on what a listener with no initial state gets for rows it was never sent.
- `begin({ snapshot: true })` (`types.ts:453-459`) is another way to replace every row in one commit; the test uses the deletes and inserts of the plan.

## N2: the time of a snapshot of a search

**N2: false.** With the limit of the plan's first ruling A (1000 ms), the three cases of a word in 50 % of the rows fail. The cases of a word in 10 % of the rows pass. Ruling A is now replaced by a budget in operations (see "The ruling" below).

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
- The forms that can stop early are measured below ("N2 follow-up").

## N2 follow-up: query forms that can stop early

**N2 stays false** for the form of spec section 8.4. This section measures other forms on the bundled SQLite 3.50.2 and recommends a step budget. Nothing in the product changed.

### Method

- The test `n2_query_forms_that_can_stop_early` in `fts_measure.rs` (`#[ignore]`, release build, run by name on the Linux machine). It builds the same data as above, with two additions: the word `rare` in each 10 000th row (100 rows, 0.01 %), and a column `team` that is `t1` in each 100th row (1 %). These rows are all `tenth` and `half` rows, so the 1 % rule keeps 10 % of the rows of those words. The fill took 224 s this time.
- The rules: "owner" (`r."owner" = 'u1'`, 33 % of rows) and "team + filter" (`r."team" = 't1' AND r."plain" < 500000`: a rule that passes 1 % of rows, with a filter in the same statement).
- The windows: limit 50 from the start of the order, and limit 50 from the middle (a cursor: `r."rank" > 500000`, `r."id" < '…500000'`, `r."plain" > 500000`, `r."_doc" < 500000`). The window range in the rows statement is a bare comparison (`r."rank" <= :end`), which the index can use; see "the range form" below. With fewer than 50 readable matches the window is open, and the rows statement has no range.
- The cost measure: the operations that SQLite's progress handler counts (`ops`, in steps of 1000), for both statements together. Unlike `SQLITE_STMTSTATUS_VM_STEP` of the top statement, it includes FTS5's own statements, and it is the counter that a budget in the product would use. A pair that reaches 50 000 000 operations is stopped ("capped"). The work that FTS5 does in C (reading a doclist) is not counted: see "Concerns".
- Each case ran 5 times (median, low, high), except a capped case, which ran one time. The load (1 minute) was 7 to 16 for the "owner" cases and 7 to 185 for the "team + filter" cases (other builds started); the times of the second half are less reliable than the operations, which do not change with load.

The forms:

| Form | SQL |
|---|---|
| `IN` | `r."_doc" IN (SELECT rowid FROM "_t:fts" WHERE "_t:fts" MATCH :match)`, the form of 8.4 |
| `+IN` | `+r."_doc" IN (...)`: the list does not drive the loop |
| `EXISTS` | `EXISTS (SELECT 1 FROM "_t:fts" WHERE "_t:fts" MATCH :match AND rowid = r."_doc")` |
| join `INDEXED BY` | `FROM "t" AS r INDEXED BY "<the order's index>" CROSS JOIN "_t:fts" AS f WHERE f."_t:fts" MATCH :match AND f.rowid = r."_doc"` |
| FTS-driven | `FROM "_t:fts" AS f CROSS JOIN "t" AS r WHERE f."_t:fts" MATCH :match AND r."_doc" = f.rowid ... ORDER BY f.rowid DESC`: only for the order by `_doc` |

### The plans

| Form | Plan (end-value statement) |
|---|---|
| `IN` | `SEARCH r USING INTEGER PRIMARY KEY (rowid=?) \| LIST SUBQUERY 1 \| SCAN _t:fts VIRTUAL TABLE INDEX 0:M2 \| CREATE BLOOM FILTER \| USE TEMP B-TREE FOR ORDER BY`, for every order |
| `+IN` | rank: `SCAN r USING INDEX ix_t:rank \| LIST SUBQUERY 1 ...`; id from the start: `SCAN r ... USE TEMP B-TREE FOR ORDER BY` (the planner does not take the id index) |
| `EXISTS` | rank: `SCAN r USING INDEX ix_t:rank \| CORRELATED SCALAR SUBQUERY 1 \| SCAN _t:fts VIRTUAL TABLE INDEX 0:=M2`; id from the start and `plain`: `SCAN r ... USE TEMP B-TREE FOR ORDER BY` (every row of the table is probed) |
| join `INDEXED BY` | `SCAN r USING INDEX ix_t:rank \| SCAN f VIRTUAL TABLE INDEX 0:=M2` (id: `sqlite_autoindex_t_1`); with a cursor, `SEARCH r USING INDEX ... (rank>?)` |
| FTS-driven | `SCAN f VIRTUAL TABLE INDEX 192:M2 \| SEARCH r USING INTEGER PRIMARY KEY (rowid=?)`: no sort |

The rows statement has the same plan with the range (`SEARCH r USING INDEX ix_t:rank (rank<?)`), and `USE TEMP B-TREE FOR LAST TERM OF ORDER BY` for the tie on `id`.

### The numbers: operations (thousands) of the pair; median time in ms

Rule "owner" (33 %), window from the start:

| Word | Order | `IN` | `+IN` | `EXISTS` | join `INDEXED BY` | FTS-driven |
|---|---|---|---|---|---|---|
| `rare` 0.01 % | rank | 3 (0.5 ms) | 18 002 (231) | capped (>17 s) | capped (>14 s) | |
| `rare` 0.01 % | id desc | 2 (0.6) | 13 002 (566) | capped | capped | |
| `rare` 0.01 % | plain | 2 (0.6) | | capped | | |
| `rare` 0.01 % | `_doc` desc | 2 (0.5) | 10 001 (732) | | | 2 (0.4) |
| `tenth` 10 % | rank | 2 435 (483) | 1 024 (54) | 184 (62) | 178 (63) | |
| `tenth` 10 % | id desc | 2 566 (500) | 6 347 (458) | capped | 215 (76) | |
| `tenth` 10 % | plain | 2 435 (479) | | capped | | |
| `tenth` 10 % | `_doc` desc | 1 666 (279) | 1 018 (55) | | | 2 (0.5) |
| `half` 50 % | rank | 12 171 (1635) | 5 008 (292) | 40 (15) | 40 (15) | |
| `half` 50 % | id desc | 12 835 (1613) | 11 671 (1642) | capped | 43 (38) | |
| `half` 50 % | plain | 12 170 (1497) | | capped | | |
| `half` 50 % | `_doc` desc | 8 335 (1296) | 5 005 (287) | | | 1 (0.5) |

From the middle (a cursor), rule "owner": the same picture. `half`: `IN` 12 252 (1578), `+IN` 5 009, `EXISTS` 40, join 38 for rank; join 43, `EXISTS` 44 for id (with the cursor the planner takes the id index for `EXISTS` too). `rare`: `IN` 2; `EXISTS` and join capped.

Rule "team + filter" (1 % and a filter), window from the start:

| Word | Order | `IN` | `+IN` | `EXISTS` | join `INDEXED BY` | FTS-driven |
|---|---|---|---|---|---|---|
| `rare` | rank | 3 (0.6) | 18 003 (234) | 12 144 (6642) | 12 084 (6759) | |
| `rare` | id desc | 4 (0.6) | 11 052 (515) | 9 144 (3009) | 10 082 (3549) | |
| `tenth` | rank | 2 276 (526) | 1 222 (74) | 141 (88) | 140 (88) | |
| `tenth` | id desc | 2 295 (748) | 4 191 (805) | 4 181 (1322) | 108 (68) | |
| `tenth` | plain | 2 276 (872) | | 7 143 (1956) | | |
| `half` | rank | 11 078 (2607) | 5 252 (628) | 141 (153) | 140 (152) | |
| `half` | id desc | 11 097 (2524) | 8 204 (797) | 4 181 (773) | 108 (24) | |
| `half` | plain | 11 078 (1603) | | 7 143 (1121) | | |
| `half` | `_doc` desc | 8 062 (1384) | 5 081 (349) | | | 59 (11) |

(`rare` with this rule has 10 readable rows, so the window is open and a walk reads the whole index. The `rare` walks stop at the end of the index here, before the cap, because the 1 % rule is cheap to test; with the "owner" rule they reach the cap.)

The estimates, for each word:

| Word | `fts5vocab` row count (`SELECT doc FROM vocab WHERE term = ?`) | probe `SELECT count(*) FROM (SELECT 1 ... MATCH ? LIMIT 1000)` |
|---|---|---|
| `rare` | 100; 0.09 ms; 13 VM steps; 0 operations | 100; 0.09 ms; 717 VM steps |
| `tenth` | 100 000; 3.8 ms; 13 VM steps; 0 operations | 1000; 0.20 ms; 7016 VM steps; 7000 operations |
| `half` | 500 000; 19.3 ms; 13 VM steps; 1000 operations | 1000; 0.20 ms; 7016 VM steps; 7000 operations |

`fts5vocab` reads the whole doclist of the term in C: its time grows with the count (about 40 ns for each row) and the progress handler does not see it. The bounded probe costs at most about 7 operations for each row up to its limit, and works for any MATCH text (several terms, a prefix, a phrase).

The range form: with the product's window range (the kind guard of `window_range(..).to_sql(..)`) in the rows statement, the index cannot bound the rows statement (`SCAN r USING INDEX ix_t:rank` with no range), and the rows statement walks to the end of the index: `+IN`, rank, rule "owner": 18 002 → 18 002 (`rare`), 1 024 → 24 020 (`tenth`), 5 008 → 28 007 (`half`) operations.

### What the numbers show

- `IN` (the form of 8.4) costs about 24 operations for each row that holds the word (12.2 M for 500 000 rows, 2.4 M for 100 000), whatever the order, the window and the rule. It is the best form for a rare word (a few thousand operations) and the only good form for an order with no index.
- A walk of the order's index with a probe of the index for each row (`EXISTS` or the join) stops after `limit` readable matches. It visits about `limit / (share of the word × share of rule and filter)` rows in each statement. A visited row costs about 7 operations when the rule or the filter rejects it (SQLite tests them before it probes the index) and about 60 when the index is probed ("owner": 600 visits, 40 000 operations; "team + filter": 20 000 visits, 140 000 operations). It is the best form for a common word with an indexed order (40 000 operations for `half` against 12.2 M). When few readable rows match (a rare word, or a strict rule), it visits the whole index: 10 M to over 50 M operations.
- `EXISTS` alone is not safe: the planner walks the index only for `rank` and for `id` with a cursor; for `id` from the start, and for `plain`, it scans the table and sorts, and probes every row (capped). The join with `INDEXED BY` makes the walk certain.
- `+IN` is never the best: it builds the whole list of the word (as `IN`) and then walks the index.
- The FTS-driven form is cheap for every word (at most 70 000 operations), because FTS5 gives the rows in rowid order. It serves only an order by `_doc` (the order of insert), which no field of the schema is. A newest-first search on `id` gives nearly this order with ULID ids, but not exactly.

**No one form is safe for all cases.** `IN` is linear in the rows that hold the word; the walk is linear in the rows that it visits, which is the whole index when few readable rows match. The server must choose, and a wrong choice costs from about 300 times (`IN` for `half` where the walk takes 40 000) to over 10 000 times (a walk for `rare` where `IN` takes 3 000).

### Recommendation

1. **Choose by a bounded probe, then fall back under a budget.** For an order whose first term has an index:
   - Probe: `SELECT count(*) FROM (SELECT 1 FROM "<fts>" WHERE "<fts>" MATCH ? LIMIT 1000)`: at most about 7 000 operations, 0.2 ms here. Fewer than 1000 rows: run `IN` (at most about 24 000 operations).
   - Else run the walk (the join with `INDEXED BY`) under a walk budget of 1 000 000 operations. If the walk passes it, stop the walk and run `IN`.
   - For an order with no index on its first term: `IN`.
   - The rule's share is not known before the statement runs, so the walk budget is what bounds a wrong choice: the worst case costs the walk budget plus the `IN` cost.
   - `fts5vocab` is not recommended as the estimate: it needs one more object for each index, it gives the count of one term only, and its cost (in C, outside the budget) grows with the count.
2. **The step budget: 5 000 000 operations** for the `IN` statement pair (and 1 000 000 for a walk attempt; so at most about 6 000 000 for one snapshot). Then `too_many_rows`, "narrow the search".
   - Why: `IN` costs about 24 operations for each row that holds the word, so 5 000 000 lets a search read a word in about 200 000 rows: 20 % of a table of 1 000 000 rows, or any word in a table of up to 200 000 rows. With an indexed order and a common word the walk answers well inside its budget (40 000 to 215 000 operations above), so a word in 50 % of 1 000 000 rows is permitted. A search fails only when the word is in more than about 200 000 rows and the walk also passes its budget: at limit 50 that needs more than about 8 000 probed rows or more than about 70 000 visited rows in each statement, so a share of matches among the rows that pass the rule and filter below about 0.6 % (or a share of readable matches among all visited rows below about 0.07 %).
   - On this machine 5 000 000 operations of `IN` take about 0.6 to 1 s, and 1 000 000 operations of a walk about 0.35 s (a walk does more C work for each operation). A current server is several times faster.
3. **The default `limit`: 50.** The walk's cost grows with the limit (it visits `limit / share` rows); the `IN` cost does not. Doubling the limit doubles the visits, so at 100 the walk falls back to `IN` at twice the share of readable matches that 50 needs. 50 rows fill a screen. `MAX_LIMIT` (1000) stays; a larger limit falls back to `IN` sooner.
4. **The window range must be a form that the index can use** in the rows statement of a walk (a bare comparison on a column whose storage class the `STRICT` table fixes), or the rows statement walks to the end of the index. This touches the shared window code of part 2a (`window_range`, `expr.rs`), not only search.

### Concerns

- The progress handler counts VM operations only. FTS5 reads doclists in C: a MATCH of a common prefix or of several common terms can do much C work before the first VM operation that the budget sees. The budget bounds the rows read; it does not bound the time exactly.
- The rule's share was a plain column test here. A rule with `exists` makes each visited row cost more, and the budget then stops a walk sooner (which is safe: it falls back to `IN`).
- No `ANALYZE` statistics exist (the product does not run `ANALYZE`); the planner's choices above are those without statistics.
- The data adds `rare` and `team` to the rows of the first measurement. The first measurement ran on the data without them (100 extra words in 105 000 000; no effect on its numbers).

### The answer

No one form is safe for every case. The 8.4 form (`IN`) is correct and bounded by the rows that hold the word; an index walk is much cheaper for a common word with an indexed order, and much more costly when few readable rows match. A server that uses the walk must choose for each search, by a bounded probe and a walk budget.

### The ruling (2026-12-07)

The controller's ruling, which the owner then decided (2026-12-07: "1d ships the simple form for now"; spec decisions 31 and 32 are `Owner` rows): **part 1d ships the `IN` form only**, with a budget of **5 000 000 progress-handler operations** for each answer of a search (the two statements of a snapshot together, and each query of a live search) and `too_many_rows` with `"limit": "search"` above it, and a **default `limit` of 50**. The chooser of the recommendation (the bounded probe, the walk with `INDEXED BY` under its own budget, the fall back to `IN`) is not built in part 1d: it needs a choice between forms on the server and a bare window range, which changes the window code that part 2a shares. It is a later improvement, with the numbers above. The spec has it in section 8.7, section 2 and decisions 31 and 32; the plan has it as rulings D and E.

## Finding for the owner: the window range of part 2a stops an index from bounding a window

This is a possible performance defect of the product as it is built, outside part 1d. Part 1d does not change it.

**What.** The rows statement of an ordered window (`Database::query_ordered`, part 2a) has the condition `window_range(first term, end value)`, written by `Expr::condition_sql` (`expr.rs`) with a kind guard on each side. The guard holds the column on both sides of the comparison, so SQLite cannot use it as a range of the index on the first term. SQLite then walks the index from the start of the order and tests each row. The rows after the end value fail the range, but the walk does not stop there: it goes to the end of the index. `MAX_SNAPSHOT_ROWS` does not stop it, because the rows that fail the range are not counted. So the rows statement of a window costs a walk of the whole index (and a read of each table row), whatever the limit.

**The smallest statement that shows it.** A table of 1 000 000 rows, `"rank" INTEGER NOT NULL` with the index `"ix_t:rank"`, a read rule `r."owner" = 'u1'` (33 %), the window of limit 50 ordered by `rank` ascending (its end value is 150 here). The rows statement with the range as `window_range(..).to_sql(..)` writes it (`?` bound to 150.0 and 150):

```sql
SELECT r."id" FROM "t" AS r WHERE (r."owner" = 'u1') AND (
  ((CASE typeof("rank") WHEN 'integer' THEN 'n' WHEN 'real' THEN 'n' WHEN 'null' THEN NULL ELSE typeof("rank") END)
   = (CASE typeof((CASE WHEN typeof("rank") = 'real' THEN ? ELSE ? END)) WHEN 'integer' THEN 'n' WHEN 'real' THEN 'n' WHEN 'null' THEN NULL
      ELSE typeof((CASE WHEN typeof("rank") = 'real' THEN ? ELSE ? END)) END)
   AND "rank" COLLATE BINARY <= (CASE WHEN typeof("rank") = 'real' THEN ? ELSE ? END) COLLATE BINARY))
ORDER BY r."rank" ASC NULLS LAST, r."id" COLLATE BINARY ASC LIMIT 10001;
```

**The numbers.**

| Range | Plan | VM steps | Full-scan steps | Rows |
|---|---|---|---|---|
| The product's form (above) | `SCAN r USING INDEX ix_t:rank` | 23 001 378 | 999 999 | 51 |
| A bare comparison, `r."rank" <= 150` | `SEARCH r USING INDEX ix_t:rank (rank<?)` | 1 777 | 0 | 51 |

These numbers come from the sqlite3 shell 3.54.0 on the Mac (`.stats on`), on a scratch database with that table (no search index). On the bundled SQLite 3.50.2, the same effect was measured inside a search statement (the follow-up above, "the range form"): with the product's range the rows statement took 18 to 28 million operations; with a bare range, 1 to 5 million (the rest is the search list).

The plain window of part 2a on the bundled SQLite 3.50.2 (measured by the group review of Tasks 1 to 5): 1 000 000 `STRICT` rows, the read rule `owner = 'u1'`, the window of limit 50, the range of `effective_filter` against a bare range:

| Order | The product's range | A bare range |
|---|---|---|
| `rank` ascending, nulls last | 23 001 096 VM steps, `SCAN r USING INDEX ix_t:rank` | 1 281, `SEARCH r USING INDEX ix_t:rank (rank<?)` |
| `rank` descending, nulls last | 22 000 143 | 336 |
| `rank` ascending, nulls first | 23 001 089 | 1 281 |

**What it means.** Each snapshot of an ordered window, and each full query of a live window, on a large table with an index on the first order term reads the whole index. On a table of 1 000 000 rows that is about 23 million VM steps (about 2 to 3 s on the build machine) for a window of 50 rows.

**A direction, not a change.** For a column whose storage class the `STRICT` table fixes (an `INTEGER` or `TEXT` column with no mixed kinds), the kind guard of the range can be left out, and the bare comparison has the same meaning; a `REAL` column or a masked field (a field with a read rule) needs care. The in-memory evaluation (`Expr::eval`) must give the same result. This is a decision for the owner and a task of the window code, with its own differential tests.
