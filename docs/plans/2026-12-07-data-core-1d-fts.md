# Data core 1d: full-text search behind an engine interface: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A collection declares the `text` fields that a user can search. A client subscribes to the rows that match a search text, and the subscription is live. A search never gives a row, a field or a number that the user cannot read. The index is SQLite FTS5 in the database of the rows, behind one engine interface.

**Architecture:** A collection with `search` gets the table layout with the document key `_doc`, one external-content FTS5 table `_<table>:fts` and three triggers; the migration generator writes and fills them. The data crate gets the module `search` (the types, the reading of the user's text, the trait `SearchEngine`) and `search/fts5.rs` (the one engine, the only file with FTS5 words). The query code is in the new child module `database/search_read.rs`: the match is one more condition beside the read rule and the filter, with an `IN` form for all rows and an `EXISTS` form for given ids. The sync server follows a search subscription by query (`Tracking::Queried`), as a dependent collection. The client gets `ferrobaseSearch`, a read-only TanStack DB collection with `utils.search(text)`.

**Tech stack:** Rust 1.100.1 (edition 2024), rusqlite 0.37 (`libsqlite3-sys` 0.35, bundled SQLite 3.50.2 with FTS5), axum 0.8, tokio, proptest; TypeScript, `@tanstack/db` 1.0.0-rc.1.6 and `@tanstack/react-db` 1.0.0-rc.1.6 (exact), vitest, Playwright; Node 25; pnpm 12.

**Spec:** `docs/specs/2026-12-07-data-core-1d-fts-design.md` (binding). It builds on `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md`, `docs/specs/2026-12-01-data-core-1b-rules-design.md` and `docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`. "Section N" in this plan is a section of the 1d spec.

**Facts file:** `docs/plans/2026-12-07-data-core-1d-fts-facts.md`. Task 1 makes it. Each spike task writes its answer there.

**State of the spikes (2026-12-07):** N2 is false (Task 2). The budget is set: rulings D and E below, spec section 8.7. So Task 14 may start after the spikes (Tasks 1 to 5); it no longer waits for the owner's answer on N2.

## Owner decisions that this plan assumes

The owner has not answered the `Owner` rows of section 17. The plan uses the recommendation of the spec for each. If the owner decides otherwise, these tasks change:

| # | The plan assumes | If the owner decides otherwise | Tasks that change |
|---|---|---|---|
| 1 | `search: { fields, analyzer, prefixIndex }` on the collection; one index; the analyzers `words`, `english`, `trigram` | A mark on each field, or several named indexes | 4 (`SearchIndex`), 7 (object names), 9, 12, 13, 17 and 19 (a named index needs a name on the wire), 20 |
| 2 | A member `search` of `sub`; no match in the filter tree | An operator `_match` in the filter tree | 14 to 20 are written again: a match becomes a node that the in-memory evaluator must refuse |
| 3 | Terms, quoted phrases, `-term`, an optional prefix; every text is valid; no `OR` | The FTS5 query language, or more operators | 6 (the reading), 7 (the MATCH text), 15 (the model), 20 (`hasTerm`), the fixture `search-texts.json` |
| 4 | No relevance rank and no count of matches | A rank from the row alone, in one small crate with unsafe code | New tasks (the crate, an order term, a wire member); 14, 17, 20 and 23 get additions; no task is removed |
| 5 | A field with a read rule is refused in an index | One index query for each set of visible fields | 12 and 13 (the refusal goes), 14 to 16 (the SQL and the proof), 18 |
| 6 | The time of a search can tell how common a word is; it is in the README. The budget of ruling D tells it as one bit (`too_many_rows` for a word in more than about 200 000 rows) | Pad or bound the time | 14 (a bound in the statement; the budget of ruling D is a bound in operations, not in time), 23; Task 2 gave the numbers |
| 7 | `ferrobaseSearch`: a read-only collection of rows with `utils.search(text)` | A collection of hit ids that the app joins | 19, 20, 22 |

These rulings of the plan and of its controller are not `Owner` rows of section 17. The owner can veto each, except D: the owner decided D (2026-12-07: "1d ships the simple form for now"), and spec decisions 31 and 32 are `Owner` rows.

| # | Ruling of the plan | Why | Tasks that change on a veto |
|---|---|---|---|
| A | Replaced by D. (It was: fact N2 is "false" when a case needs more than 1000 ms. Task 2 used it: N2 is false, 1462 to 1506 ms for a word in 50 % of 1 000 000 rows.) | A number in milliseconds depends on the machine; the budget is in operations | — |
| B | Part 1d has no call of `SearchEngine::index`. The trait has the method; `Fts5Engine::index` does nothing | A call needs an engine handle in `Options` and the `Change` values before the commit (`to_changes` makes them after it, `database.rs:1556`). Both are edits of `write_batch` and `writer_loop`, which the branch `js-runtime-3a` changes. No test of section 16 can see a call of a method that does nothing | 7; a new task adds `Options::search_engine`, the call in `write_batch` and a test with a recording engine |
| C | Fact N5 has no spike | The spec says that nothing depends on it | A new spike task |
| D | Owner decision (2026-12-07). Part 1d ships the form of spec 8.4 only, with a budget of 5 000 000 progress-handler operations for each answer of a search and `too_many_rows` with `"limit": "search"` above it (spec 8.7, decisions 31 and 32). The choice of an index walk (a bounded probe, a walk with `INDEXED BY` under its own budget, then the 8.4 form) is a later improvement | A count that does not depend on machine speed; the 8.4 form is correct for every case. The walk needs a choice on the server and a bare window range, which changes the window code that part 2a shares | No veto: an owner decision. A later part that builds the walk adds new tasks after 15 |
| E | The default `limit` of `ferrobaseSearch` is 50 (was 100) | 50 rows fill a screen; a later walk costs more for a larger limit | 20 (`DEFAULT_SEARCH_LIMIT`, the test of the defaults) |

## Global Constraints

- **Where:** work only in the worktree `/Users/nas/code/ferrobase-1d`, branch `fts-1d`. Every command uses absolute paths: the working directory of the shell is another project. Never write in `/Users/nas/code/ferrobase` or in another `/Users/nas/code/ferrobase-*` worktree.
- **Heavy commands run on the Linux machine.** One time: `/Users/nas/code/vendor/bin/buri-setup /Users/nas/code/ferrobase-1d` (again after a change of a `pnpm-lock.yaml`). In this plan `BR` is exactly `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-1d --`. Cargo builds, Cargo suites, measurements, the release binary, vitest against the real server and Playwright run through `BR` (Rust 1.100.1, Node 25, pnpm 12).
- **On the Mac,** a Cargo command is only a small run of one test, with `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only` and no `RUSTFLAGS`. A vitest file that uses the fake socket only can run on the Mac: `cd /Users/nas/code/ferrobase-1d/client && pnpm exec vitest run tests/<file>`.
- **Each task ends with all of these green:** `BR cargo fmt --all --check`; `BR env CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `BR cargo test --workspace --no-fail-fast`. A task that touches `client/`, `example/`, `e2e/`, the binary or the wire also runs: `BR sh -c 'cargo build --release -p ferrobase && cd client && pnpm exec vitest run && pnpm exec tsc --noEmit && cd ../example && pnpm exec tsc --noEmit'`; `BR sh -c 'cd e2e && pnpm exec playwright test'`; `BR ./target/release/ferrobase migrate check --app example`.
- **Test first.** Write the test, run it, see it fail for the reason that the step names, then write the code. Put the failing output in the task report.
- **Root-cause fixes only.** A failing check is never fixed by a re-run, a skip, a longer time-out, a serial run, a retry, a sleep or `#[allow]`. If the cause is outside the task, stop and report.
- **Tests:** no assertion on an upper bound of elapsed time; no poll with a deadline; no sleep. A test waits on an event: a frame, the `commit` of its last write, a `pong` after a `ping`, a promise, a change event of a collection. A check that passes because a step did not run is a failed check: each property test counts the arms that it must reach and asserts each count above zero. A measurement is an `#[ignore]` test that prints; it asserts no time.
- **SQL:** never build SQL text from a user value; bind every value. The MATCH text is one bound value. An identifier in SQL text comes only from a validated schema name (`CollectionName::table()`, a field name of the schema) or from a constant of the code.
- **Rust:** library crates return `thiserror` enums (`#[non_exhaustive]`, sources kept); `anyhow` only in the binary crate. Every public item has a doc comment. No `unsafe`. No `unwrap()` and no `expect()` on a production path.
- **TypeScript:** no `any` to pass a type check; 4-space indent, single quotes, no semicolons. pnpm or npm only, never Bun. No Docker.
- **No backward compatibility:** nothing is live. The binary reads `formatVersion` 5 only and serves protocol 6 only. No reader of an older form stays.
- **Privacy:** an error message, a log line, a span field and a `Debug` output hold no search text and no row value. They hold ids, names, counts and codes.
- **FTS5 words** (` MATCH `, `fts5(`, `tokenize=`, `snippet(`) are only in `crates/ferrobase-data/src/search/fts5.rs`. Task 7 has the test.
- **Exact values:** `MAX_SEARCH_FIELDS` 8; `MAX_SEARCH_TEXT_BYTES` 256; `MAX_SEARCH_TERMS` 16; `MIN_PREFIX_CHARS` 2; `MAX_SNIPPETS` 2; `MAX_SNIPPET_TOKENS` 64; `MAX_SEARCH_SUBSCRIPTIONS` 8 for each connection; `PROTOCOL_VERSION` 6 and `MIN_PROTOCOL_VERSION` 6; `FORMAT_VERSION` 5; `MAX_LIMIT` 1000 (exists); the default limit of the client 50 (`DEFAULT_SEARCH_LIMIT`); `MAX_SEARCH_OPS` 5 000 000 and `SEARCH_OPS_INTERVAL` 1000 (progress-handler operations); the limit name `search` of `too_many_rows`; the system column `_doc`; the index name `_<table>:fts`; the trigger names `_<table>:fts_ai`, `_<table>:fts_ad`, `_<table>:fts_au`; the snippet marks U+0001 and U+0002 and the ellipsis `…`.
- **Documents and comments:** ASD-STE100 Simplified Technical English. A commit message and tracked text hold no mention of an AI tool and no attribution line.
- **Commits:** one or more for each task, a conventional prefix, explicit paths (`git -C /Users/nas/code/ferrobase-1d add <paths>`). An agent does not push.
- **Edits of `crates/ferrobase-data/src/database.rs` stay small and local** (the list is below). A task that needs another edit of that file stops and reports.

## Review Focus

Each line is an input class or a failure mode that hurts a user. The task in brackets owns the test.

1. **Text that a user types:** a double quote with no end, a `"` inside a word, `AND`, `OR`, `NOT`, `NEAR`, `*`, `^`, `:`, parentheses, a `-` alone, a text of punctuation only, a text of excluded terms only, 256 bytes of 4-byte characters, 257 bytes, 16 and 17 pieces, a NUL. None is an SQL error or an FTS5 syntax error; none reaches the SQL text. [6: the fixture and the reading property; 7: the property "the statement runs with no error"]
2. **A search that reveals what the user may not read:** a row that matches and that the read rule hides; a field with a read rule in an index; a snippet; a `too_many_rows` that counts hidden rows; a `delete` frame for an id that the server did not send; a search text in an error, a log line or a `Debug` output. [13: the refusal; 6 and 14: `Debug`; 16: the property and the fixed tests; 17: the frames]
3. **A change of the `search` declaration on a table with rows:** the rebuild keeps each `_doc`; the index is right after `up` and after `down`; a migration that fails after the fill rolls back to the old index; the generator says that the migration reads every row. [9: the fixed cases and the failed migration; 10: the property and the line]
4. **An index that differs from its rows:** after a transaction that did not commit before a crash, after a rollback to a savepoint, after `INSERT OR REPLACE`, after an update of `id` by raw SQL, after a cascade and a `setNull`, after a failed batch. `data reindex --check` finds a wrong index and `data reindex` repairs it. [3: `REPLACE`; 11: the property and the crash image; 21: the command]
5. **Text that is not English, with each analyzer:** `Ünïcödé` against `unicode`; `ß` against `ss` (no match, a known limit); `foxes` against `fox` with `english` and with `words`; `東京` in `東京都に住んでいます` with `words` (no match) and `東京都` with `trigram` (match); a term of 1 or 2 characters with `trigram`, alone and beside a longer term; Arabic and Hebrew text; an emoji. [1: the facts; 15: the fixed tests for each analyzer]
6. **A live search that goes stale:** a row that enters or leaves by a change of an index field, of a filter field, of a rule field, by a move across the end of the window, by a change of a dependency; a reconnect; `utils.search` called two times before the first answer; the 9th search of a connection. [17, 18, 20]

## The functions of `database.rs` that part 1d touches

The branch `js-runtime-3a` (not merged) changes `crates/ferrobase-data/src/database.rs`. Part 1d edits only these places. Every other line of new query code is in `crates/ferrobase-data/src/database/search_read.rs`.

| Place in `database.rs` (line at `d8c70a8`) | Edit | Task |
|---|---|---|
| `open_writer_connection` (1418) | One statement after the set-up batch (after line 1458): `conn.execute_batch(crate::search::WRITER_PRAGMAS).map_err(\|source\| OpenError::Setup { path: path.clone(), source })?;` | 3 |
| `restore_writer` (1493) | One line before the read of `foreign_keys`: `crate::search::restore_write_pragmas(conn)?;` | 3 |
| the enum `QueryError` (310) and `QueryError::code` (372) | One variant `InvalidSearch(SearchError)` and one arm `=> "invalid_search"` | 14 |
| the top of the file | One line `mod search_read;` | 14 |
| the enum `ResumeRefusal` (267) and `ResumeRefusal::reason` (281) | One variant `Search` and one arm `=> "search"` | 17 |

Part 1d does **not** edit `Options`, `Database::open`, `writer_loop`, `write_batch`, `apply`, `Database::condition`, `checked_condition`, `ordered_read`, `read_window`, `select_statement`, `ids_statement`, `each_row`, `rows_by_ids`, `end_value`, `delta` or `Condition`.

`search_read.rs` consumes these private items of `database.rs`, with the signatures of `d8c70a8`. If the merge with `js-runtime-3a` changes one (there `Database::condition` calls `condition_in` with an `Authority`, and `Condition` has the field `masked`), the compile errors are in `search_read.rs` only: `Database::definition`, `Database::ordered_read`, `Database::condition`, `Database::checked_condition`, `Database::with_reader`, `Condition` (built with `..condition.clone()`, so a new field needs no edit), `OrderedRead`, `end_value`, `projected`, `project_row`, `read_seq`, `storage`, `chain_text`, `MAX_SNAPSHOT_ROWS`, `ID_CHUNK`.

## What the merge with `js-runtime-3a` must do

That branch has `crates/ferrobase-data/src/raw_sql.rs`: raw SQL of server code under an allow-list authorizer. Its function `writable` refuses a write to a table whose name starts with `_`. The facts F23 and F24 of Task 1 give the data for these rules; the merge adds the tests.

- **Must allow:** `INSERT`, `UPDATE`, `DELETE` and `REPLACE` from raw SQL on a collection table that has a search index. The three triggers then write to `_<table>:fts`. The authorizer sees an `Insert` on `_<table>:fts` whose inner-most trigger (`AuthContext::accessor`) is one of `SearchEngine::names(table).triggers`; this one case is allowed. F23 shows that the authorizer also sees, with no accessor, the statements that FTS5 runs itself: `Insert` and `Delete` on `_<table>:fts_data`, `_idx`, `_docsize`; `Read` on `_config`, `_docsize`, `_idx`; for a search with `snippet()`, a `Read` of the content table; and `Select`, `Pragma data_version` and `Function` (`match`, `snippet`, `char`). It sees them each time FTS5 prepares them again: the first use on a connection, the first use after any DDL on the connection, and the first use after the authorizer is installed again (`sqlite3_set_authorizer` expires every prepared statement). So these actions are allowed at any time for a table that has an index (the full list is in the facts file, F23); an authorizer that refuses them makes a write fail with `SQLITE_AUTH`. The writer connection gets `SQLITE_DBCONFIG_DEFENSIVE`, which keeps the shadow tables read-only for ordinary SQL.
- **Must refuse** (`forbidden_sql`): a statement of raw SQL that names `_<table>:fts` or a shadow table as the target of a write; `CREATE TRIGGER`, `DROP TRIGGER`, `CREATE VIRTUAL TABLE`, `DROP TABLE`; `PRAGMA recursive_triggers`; the functions `fts5` and `optimize`. A read of `_<table>:fts` (also with `bm25`) stays permitted: server code has no read rule.
- **`REPLACE` with `recursive_triggers = ON`:** `INSERT OR REPLACE` that removes a row runs the delete trigger, so the old words leave the index (F4). The row gets a new `_doc`. The pre-update hook reports the delete of the old row and the insert of the new row (F24); the capture merges them into one change of the id. The comment of `raw_limits` that says "recursive triggers are off" changes: the triggers of part 1d write only to the virtual table, which has no trigger, so the trigger depth is 1.
- **A write with no net change** makes no commit there: the update trigger has a `WHEN` and writes nothing for equal values (F5), and a rollback takes the index back with the rows (F3).
- **`synchronous = NORMAL` and the WAL ceiling** change nothing for the index: the index pages and the row pages are in one commit.
- **The pre-update hook** of that branch must keep the test `table.starts_with('_')` before any count: the shadow tables send about 7 calls for each indexed row (F2).
- **The engine seam test** (Task 7) gets `raw_sql.rs` in its list of permitted files: it holds function names such as `fts5` and `snippet` in its allow-list.

## PR groups

The branch can go to a PR after each group, and merge when CI is green. Each group leaves `main` working.

| PR | Tasks | State of `main` after the merge |
|---|---|---|
| 1 | 1 to 5 | The facts, the spikes and their answers. The writer has `recursive_triggers = ON`. The `_doc` layout exists in the generator; no compiled schema can ask for it |
| 2 | 6 to 11 | The search module, the engine, the search objects in migrations. No compiled schema can declare `search` |
| 3 | 12, 13 | A `schema.ts` can declare `search`; `formatVersion` 5; migrations make and fill the index; nothing queries it |
| 4 | 14 to 18 | Protocol 6; a `sub` with `search` is served and live. The client sends protocol 6 and has the frame types |
| 5 | 19 to 23 | `ferrobaseSearch`, `data reindex`, the example, the documents |

## File map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-data/tests/fts_facts.rs`; the facts file | — |
| 2 | `crates/ferrobase-data/tests/fts_measure.rs` | the facts file |
| 3 | `crates/ferrobase-data/src/search.rs`, `crates/ferrobase-data/tests/search_write.rs` | `crates/ferrobase-data/src/database.rs`, `lib.rs`; `crates/ferrobase-migrate/src/run.rs`; `crates/ferrobase/src/migrate.rs`, `data_command.rs`; the facts file |
| 4 | — | `crates/ferrobase-data/src/search.rs`, `schema.rs`, `lib.rs`; each `Collection { .. }` literal; `crates/ferrobase-migrate/src/ddl.rs`, `generate.rs`, `lib.rs`; `crates/ferrobase-migrate/tests/generate.rs`, `generate_property.rs`, `property/schemas.rs`, `property/hand.rs`; the facts file |
| 5 | `client/tests/search-facts.test.ts` | the facts file |
| 6 | `crates/ferrobase-data/tests/search_text.rs`, `crates/ferrobase-data/tests/fixtures/search-texts.json` | `crates/ferrobase-data/src/search.rs`, `lib.rs` |
| 7 | `crates/ferrobase-data/src/search/fts5.rs`, `crates/ferrobase-data/tests/search_engine.rs`, `crates/ferrobase/tests/engine_seam.rs` | `crates/ferrobase-data/src/search.rs`, `lib.rs` |
| 8 | `crates/ferrobase-migrate/tests/search_shape.rs` | `crates/ferrobase-migrate/src/shape.rs`, `read.rs`, `compare.rs`, `ddl.rs`, `run.rs` (`table_of`), `lib.rs`; `crates/ferrobase-migrate/tests/run.rs`; each `Table { .. }` literal |
| 9 | `crates/ferrobase-migrate/tests/generate_search.rs`, `crates/ferrobase-migrate/tests/fixtures/search/*.sql` | `crates/ferrobase-migrate/src/generate.rs`, `ddl.rs`; `crates/ferrobase-migrate/tests/run.rs` |
| 10 | — | `crates/ferrobase-migrate/tests/generate_property.rs`, `property/*.rs`; `crates/ferrobase-migrate/src/generate.rs` (`Migration::fills`); `crates/ferrobase/src/migrate.rs`; `crates/ferrobase/tests/migrate.rs` |
| 11 | `crates/ferrobase-data/tests/search_index.rs`, `crates/ferrobase-data/tests/support/search_fixture.rs` | `crates/ferrobase-data/tests/support/mod.rs` |
| 12 | `client/tests/search-schema.test.ts`, `client/tests/search-schema-types.test.ts` | `client/src/schema.ts`; `client/tests/schema.test.ts` |
| 13 | — | `crates/ferrobase-data/src/schema.rs`, `search.rs`; `crates/ferrobase-data/tests/schema.rs`; `crates/ferrobase/core/schema.compiled.json`; each fixture with `"formatVersion": 4` |
| 14 | `crates/ferrobase-data/src/database/search_read.rs`, `crates/ferrobase-data/tests/search_query.rs` | `crates/ferrobase-data/src/database.rs`, `search.rs`, `lib.rs` |
| 15 | `crates/ferrobase-data/tests/search_differential.rs`, `crates/ferrobase-data/tests/support/search_model.rs` | `crates/ferrobase-data/src/database/search_read.rs`; `crates/ferrobase-data/tests/search_query.rs` |
| 16 | `crates/ferrobase-data/tests/search_rules.rs` | — |
| 17 | `crates/ferrobase-sync/tests/search.rs` | `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `limits.rs`, `test_support.rs`; `crates/ferrobase-data/src/database.rs`; `crates/ferrobase-sync/tests/envelope.rs`, `limits.rs`; `client/src/protocol.ts`; `client/tests/protocol.test.ts`, `fake-socket.ts` |
| 18 | `crates/ferrobase-sync/tests/search_property.rs` | `crates/ferrobase-sync/src/test_support.rs` |
| 19 | `client/tests/search-connection.test.ts` | `client/src/connection.ts` |
| 20 | `client/src/search.ts`, `client/tests/search.test.ts`, `client/tests/search-types.test.ts`, `client/tests/search-server.test.ts`, `example/packages/notes/migrations/0004_search.sql` | `client/src/index.ts`; `example/packages/notes/schema.ts`; `crates/ferrobase/tests/migration_pins.rs` if it pins the example's migration files |
| 21 | `crates/ferrobase/tests/data_reindex.rs` | `crates/ferrobase-data/src/search.rs`, `lib.rs`; `crates/ferrobase/src/data_command.rs`, `main.rs` |
| 22 | `e2e/search.spec.ts` | `example/lib/db.ts`, `example/app/index.tsx` |
| 23 | — | `README.md`; `docs/specs/2026-11-30-ferrobase-design.md`; the 1d spec; `crates/ferrobase/tests/readme.rs` if it lists sections |

## Pre-flight scan

One row for each pair of tasks that share a file or an interface, and one row for each task (its tests against its code). "Ruling" is how the plan text removes a conflict that the scan found.

### Pairs

| Tasks | Shared file or interface | Produces against consumes | Conflict and ruling |
|---|---|---|---|
| 3, 4, 6, 7, 13, 14, 21 | `crates/ferrobase-data/src/search.rs` | 3: `WRITER_PRAGMAS`, `restore_write_pragmas`. 4: `Analyzer`, `SearchIndex`. 6: the constants, `Term`, `SearchQuery`, `SearchError`, `read_text`. 7: `SearchSql`, `Scope`, `IndexObjects`, `IndexNames`, `SearchEngine`, `engine`. 13: `SearchIndex::check`. 14: `SearchSpec`, `SnippetSpec`, `CheckedSearch`. 21: `indexed_tables`, `reindex`, `check_index` | Each task adds; none renames. No conflict |
| 3, 14, 17 | `database.rs` | The table above | Conflict found: the first draft put the pragma into the text of the set-up batch, which `js-runtime-3a` edits. Ruling: a separate statement after the batch |
| 4, 13 | `Collection.search` | 4 adds the field (`None` from `from_compiled`). 13 reads it from the compiled form and checks it | Conflict found: Task 4's property test builds a `SearchIndex` that Task 13's check could refuse. Ruling: the strategy of Task 4 takes only `text` fields with no read rule, 1 to 8, each one time: the rules of Task 13 |
| 4, 9 | `generate.rs`: `Planner::table`, `emit` | 4: the copy rules of `_doc`. 9: `SearchChange` in `TableOp` | 9 keeps Task 4's rules and its tests. No conflict |
| 4, 8, 9 | `ddl.rs`: `column_definitions`, `create_statements` | 4: the `_doc` layout. 8: `create_statements` adds the search objects. 9: `Source::search_create` | Conflict found: if Task 8 put the objects into `wanted_shape`, the generator of that commit would not write them, and Task 4's property test would fail between 8 and 9. Ruling: Task 8 adds the reading, the comparison and the function `search_statements` only; `wanted_shape`, `create_statements` and the generator get the objects together in Task 9, with the tests of the start-up check |
| 7, 8, 9, 21 | `SearchEngine::objects`, `SearchEngine::names` | 7 defines `IndexObjects { create, fill, drop }` and `IndexNames { index, triggers, fill, check, drop }`. 8 reads `names(table).index` and `.triggers`. 9 uses `objects(..).create` and `names(..).fill`. 21 uses `names(..).fill` and `.check` | Conflict found: the trait of section 12 gives the fill only with a `SearchIndex`; the down of a migration and the shape reader have only a table name. Ruling: the method `names`; the spec is corrected |
| 6, 7, 14 | `SearchQuery`, `Term` | 6 makes them from a text. 7 writes the MATCH text from them. 14 puts `fields` into the query | Conflict found: Task 6's first draft dropped a piece with no letter or digit; section 8.2 gives that to the engine (F15). Ruling: `read_text` keeps each piece; only "no positive term" stops the statement (`SearchQuery::has_term`) |
| 6, 20 | the fixture `search-texts.json` | 6 writes it. 20 reads it for `hasTerm` | The client uses only `text` and `hasTerm`. No conflict |
| 7, 14, 15 | `SearchEngine::condition`, `snippet` | 7 gives `SearchSql { text, params }` over the alias `r`. 14 and 15 append it to `Condition::sql` and bind its values after `Condition::params` | Conflict found: a snippet is in the select list, so its values come before the values of the source. Ruling: `search_select` binds the snippet values first; Task 14 has a test with a masked source and a snippet |
| 8, 9 | `Table.search`, `Difference::Search*` | 8 defines them. 9 plans from them | Conflict found: `Planner::in_place` returns `None` for a difference that it does not know, which makes a rebuild for a change of the analyzer. Ruling: Task 9 skips the three `Search*` differences in `in_place` |
| 9, 10 | `check_shape`, `wanted_shape` | 9 puts the search objects into the wanted shape. 10's property test asserts no difference after `up` and `down` | No conflict |
| 9, 10 | `Migration` | 9: `up`, `down`. 10 adds `fills: Vec<String>` | Each `Migration { .. }` literal gets the field in Task 10 |
| 9, 20, 22 | the migration of the example | 9 writes the statements. 20 generates the file with the binary. 22 uses the schema | Conflict found: the real-server tests of Task 20 run on a copy of the example app (`client/tests/global-setup.ts`), which got `search` only in Task 22. Ruling: Task 20 declares `search` on the example's `notes` and generates `0004_search.sql`; Task 22 makes the page and the browser test |
| 11, 14, 15, 16 | `tests/support/search_fixture.rs` | 11 defines `search_db(schema) -> (TempDir, Database)` and `integrity(&Database, table) -> bool`. The others use them | No conflict |
| 12, 13 | the compiled form `search` | 12 writes `{"fields": [...], "analyzer": "...", "prefixIndex": bool}` after `rules`. 13 reads the same keys with `deny_unknown_fields` | Conflict found: Task 12 left `prefixIndex` out for `trigram`. Ruling: the three keys are always there; `prefixIndex` is `false` for `trigram` |
| 12, 20 | `SearchFieldsOf<C>` | 12 defines it. 20 uses it for `fields` and `snippets` | No conflict |
| 13, 17, 22 | `FORMAT_VERSION` 5 | 13 changes the server, the core file and the fixtures. 12 changes the builder | 12 and 13 are in one PR; Task 12 runs only the builder tests |
| 14, 15, 17 | `Database::search`, `search_window`, `search_window_ids`, `CheckedSearch` | 14 defines `search` and `checked_search`. 15 defines the two others. 17 calls the three | No conflict |
| 14, 15, 16, 17, 18 | the budget: the parameter `budget: u64` of the three functions, `with_budget`, `MAX_SEARCH_OPS`, `SEARCH_OPS_INTERVAL` | 14 defines `with_budget`, the constants and the parameter of `search`. 15 adds the parameter to its two functions. 16 and 18 pass `MAX_SEARCH_OPS`. 17 passes `Limits::search_ops` | Ruling D. The data layer has no setting of its own (part 1d does not edit `Options`): the caller passes the budget, and the sync server owns the setting |
| 14, 17 | `QueryError::InvalidSearch`, `QueryError::SearchBudget` | 14 defines them with the codes `invalid_search` and `too_many_rows`. 17 sends them; `query_limit` gives `Limit::Search` for `SearchBudget` | Conflict found: `search` with `keys`, `expand` or `until` is known only to the server. Ruling: `SearchError::Shape(&'static str)` carries those messages, so one code path makes the frame |
| 17, 18 | `test_support.rs` | 17: `Client::sub_search`. 18: `SearchHeld`, the model client | Each adds helpers. No conflict |
| 17, 19, 20 | the wire: `sub.search`, `_snippets`, `ignored`, the limit name `search`, `PROTOCOL_VERSION` 6 | 17: the server, and in `client/src/protocol.ts` the version, the types, the code `invalid_search` and the limit `search`. 19: `SubscriptionQuery.search`. 20: the adapter, which does not split or send again a `sub` refused with the limit `search` | Conflict found: the connection sends `until` in place of `limit` on a later `sub`, and a `sub` with `search` cannot have `until`. Ruling: Task 19 keeps `limit` and sends no `since` and no `until` for a search |
| 5, 20 | the answer of N4 | 5 writes it. 20 builds `utils.search` on it | If N4 is false, Task 20 stops until the owner answers |
| 21, 22, 23 | the README and the example | 21: the command. 22: the example. 23 writes the text | No conflict |

### Each task

| Task | Its tests against its code | Conflict and ruling |
|---|---|---|
| 1 | Each fact is an assertion on the bundled SQLite | Conflict found: F7's probe result (`VACUUM` kept the rowids) is not a promise. Ruling: the test prints it and asserts only the documented part |
| 2 | An `#[ignore]` test that prints; no assertion on a time. The follow-up added a second `#[ignore]` test (the forms that can stop early) | — |
| 3 | The pragma test fails before the edit (reads 0) | Conflict found: a test of "nothing else changes" cannot be written. Ruling: the proof is the whole workspace suite, plus the fixed tests of `REPLACE` |
| 4 | The fixed tests fail first with "needs a decision" for `_doc` | — |
| 5 | The test asserts the states that TanStack DB shows | — |
| 6 | The fixture rows and the property | Conflict found: "any text is valid" against "more than 16 pieces is `invalid_search`". Ruling: the property accepts `Ok` or `TooManyTerms` only |
| 7 | Text of the objects equals section 6.2; the statement runs for any query | Conflict found: the needles `fts5`, `tokenize` and `MATCH` of section 16 are in existing files (`lex::tokenize`, `SQLITE_KEYWORDS`). Ruling: the needles ` MATCH `, `fts5(`, `tokenize=`, `snippet(`; the spec is corrected |
| 8 | The shape of a database with the canonical objects equals the shape of a database with the same objects in other spacing and keyword case | — |
| 9 | Each row of section 7.2 against an expected file | Conflict found: section 7.2 drops the virtual table before the triggers for a dropped collection, and says "the triggers are dropped before the virtual table, always". Ruling: one order everywhere: three `DROP TRIGGER`, `DROP TABLE "_<t>:fts"`, then the table; the spec is corrected |
| 10 | The property counts each search edit above zero | — |
| 11 | `integrity-check` after each batch; the counts of each kind of write above zero | — |
| 12 | Compiled output and type tests | — |
| 13 | Each refusal names the collection and the field | Conflict found: "search on a core collection from a package" has no input: a compiled schema of a package cannot name a core collection. Ruling: Task 8's runner test covers it (a package migration that adds search objects to a core table fails); the spec is corrected |
| 14 | Fixed tests of the snapshot and of snippets; the budget tests assert on the count of operations | Conflict found: "a search reads at most the budget" cannot be timed (no assertion on time). Ruling: `SearchBudget` carries the count, and the unit tests of `with_budget` read the count of each statement |
| 15 | The model decides each row; both forms equal it | Conflict found: the model splits at spaces, and FTS5 with `words` splits at each character that is not a letter or a digit. Ruling: the alphabet of the model's words is `a` to `f` only |
| 16 | The rows of a search equal the rows of `Database::query` kept by the model | — |
| 17 | Protocol tests wait on frames | — |
| 18 | The model client against the snapshot statement | — |
| 19 | The fake socket log | — |
| 20 | Every state of the collection is recorded | — |
| 21 | Exit codes and the repaired index | — |
| 22 | The browser test waits on the page's text | — |
| 23 | The README test of the workspace | — |

---

## Part A: facts and spikes (PR 1)

The order of the spikes: N2 first (the largest effect on the design, and it needs no product code), then N1 (a design change if false, and one command), then N3 (plan-only if false; the reading of `generate.rs` already predicts the answer), then N4 (client only; the spec gives the other form).

### Task 1: The facts of FTS5, as tests

**Files:**
- Create: `crates/ferrobase-data/tests/fts_facts.rs`; `docs/plans/2026-12-07-data-core-1d-fts-facts.md`

**Interfaces:**
- Consumes: `rusqlite` with the bundled SQLite; the helpers of `crates/ferrobase-data/tests/sqlite_facts.rs` as a model (`strings`, `int`, `record`).
- Produces: one test for each fact F1 to F21 of section 4.1, and three new facts that the spec does not have: F23, F24, F25. The facts file, with one line for each fact: its number, "Proved", "Refuted" or "Changed", and the test name.

All tests use this fixture, made by a helper `fts_db(tokenize: &str, prefix: Option<&str>) -> Connection` (an in-memory database, `PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = ON`):

```sql
CREATE TABLE "p" ("id" TEXT PRIMARY KEY NOT NULL) STRICT;
CREATE TABLE "t" ("id" TEXT NOT NULL UNIQUE, "title" TEXT, "body" TEXT, "p" TEXT REFERENCES "p"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1, "_seq" INTEGER NOT NULL DEFAULT 0, "_doc" INTEGER PRIMARY KEY) STRICT;
CREATE VIRTUAL TABLE "_t:fts" USING fts5("title", "body", content='t', content_rowid='_doc', tokenize='<tokenize>'[, prefix='<prefix>']);
-- the three triggers of spec section 6.2, with "t" for "notes_notes"
```

and `fn intact(conn: &Connection) -> bool`, which runs `INSERT INTO "_t:fts"("_t:fts", rank) VALUES ('integrity-check', 1)` and gives `false` for the error code `SQLITE_CORRUPT_VTAB`.

- [ ] **Step 1: Write the tests of F1 to F10.** Names and assertions:
  - `f1_fts5_is_compiled_in_and_the_three_tokenizers_make_a_table`: `pragma_compile_options` has `ENABLE_FTS5`; `fts_db` passes for `unicode61 remove_diacritics 2`, `porter unicode61 remove_diacritics 2`, `trigram remove_diacritics 1`.
  - `f2_the_preupdate_hook_reports_the_shadow_tables_and_not_the_virtual_table`: with a recording hook, one `INSERT` into `t` gives no call for `_t:fts`, one call for `t`, and calls for names that start with `_t:fts_`; the test prints the count.
  - `f3_the_triggers_keep_the_index_equal`: `intact` after an insert, an update of `title`, a delete, a delete of the `p` row (cascade), a `ROLLBACK`, a `ROLLBACK TO` a savepoint.
  - `f4_replace_needs_recursive_triggers`: with the pragma off, `INSERT OR REPLACE` of an existing `id` gives `!intact`; with it on, `intact`.
  - `f5_an_update_with_equal_values_writes_nothing_to_the_index`: the recording hook sees no `_t:fts_` name for `UPDATE t SET title = title, body = body, _seq = 9`.
  - `f7_a_rebuild_without_the_rowid_gives_new_rowids`: a table with no `_doc`, rows deleted in the middle, a copy with `INSERT ... SELECT` of the named columns gives other rowids than a copy that names `rowid`. The `VACUUM` result is printed, not asserted.
  - `f8_the_doc_layout_behaves_as_the_id_primary_key`: a foreign key to `t("id")` is enforced; `EXPLAIN QUERY PLAN SELECT * FROM t WHERE id = ?` holds `sqlite_autoindex_t_1`; a second insert of an `id` fails with the message `UNIQUE constraint failed: t.id` and the extended code `SQLITE_CONSTRAINT_UNIQUE`; `_doc` is 1, 2, 3 for three inserts.
  - `f9_drop_of_the_content_table_drops_the_triggers_and_keeps_the_index`: after `DROP TABLE t`, `sqlite_schema` has no trigger and has `_t:fts`; a rebuild that copies `_doc` leaves `intact`; after `DROP TABLE "_t:fts"` alone, an insert into `t` fails with a message that holds `no such table`.
  - `f10_the_objects_are_made_filled_and_dropped_in_one_transaction`: `BEGIN`; create, `'rebuild'`, drop, with a `CREATE TABLE` between; `COMMIT` passes.
  - F6 has no test (it is documentation); the facts file says so.
- [ ] **Step 2: Write the tests of F12 to F21.**
  - `f12_exists_is_cheap_for_ids_and_in_is_cheap_for_all_rows`: 20 000 rows, 19 980 with the word `common`, 20 with `rare`. With `sqlite3_stmt_status(SQLITE_STMTSTATUS_VM_STEP)` (`Statement::get_status(StatementStatus::VmStep)`): for 3 ids and `common`, the `EXISTS` form runs fewer than 1 % of the steps of the `IN` form; for all rows and `rare`, the `IN` form runs fewer than 1 % of the steps of the `EXISTS` form.
  - `f13_both_forms_are_0_or_1_and_work_over_a_derived_table`: `SELECT typeof(<form>)` is `integer` for a row that matches, a row that does not, and a row whose fields are NULL; both forms run over `(SELECT m.*, (CASE WHEN 1 THEN m."title" ELSE NULL END) AS "__m_title" FROM "t" AS m) AS r`.
  - `f14_a_quoted_string_is_one_phrase`: `"AND"`, `"NEAR"`, `"say ""hi"""` and `"fo"*` run; a text with U+0000 fails with a message that holds `unterminated string`; the empty text fails.
  - `f15_a_string_with_no_token`: `("fox" "!!!")` gives the rows of `fox`; `("!!!")` gives no row and no error; `(("fox") NOT ("!!!"))` gives the rows of `fox`; `("fox" AND "!!!")` gives no row.
  - `f16_a_column_filter_restricts_the_whole_expression`: `{"title"} : (("a" "b"*) NOT ("c" OR "d"))` against rows that hold the words in `title` or in `body`.
  - `f17_snippet_in_a_scalar_subquery`: the output for a hit holds `\u{1}` and `\u{2}`; for a row whose column has no match it has no mark; for a NULL column it is NULL.
  - `f19_unicode61_folds_case_and_diacritics`: `unicode` finds `Ünïcödé`; `ss` does not find `Straße`; `東京` does not find `東京都に住んでいます`; `fox` finds `foxes` with `porter` and not with `unicode61`.
  - `f20_trigram_finds_a_substring_of_three_characters`: `東京都` finds `東京都に住んでいます`; `ox j` finds `fox jumps`; `Ünï` finds `unicode`-folded text.
  - `f21_a_read_only_connection_reads_the_index_and_a_colon_is_valid_in_the_name`: a file database in WAL mode; a second connection with `PRAGMA query_only = ON` runs the `IN` form.
  - F11 and F18 have no test here: the costs of F11 are printed by the measurement of Task 2; F18 is source reading (the facts file cites `sqlite3.c`).
- [ ] **Step 3: Write the three new facts.**
  - `f23_what_the_authorizer_sees_for_a_write_to_a_table_with_an_index`: `Connection::authorizer` with a callback that records `(action, accessor)` and permits all. For one `INSERT`, one `UPDATE` of `title`, one `DELETE` and one `INSERT OR REPLACE` on `t`, the test asserts that the record holds an `Insert` on `_t:fts` with the accessor `_t:fts_ai` (and `_ad`, `_au`), and prints every recorded pair whose table starts with `_t:fts_` (the shadow tables). The facts file gets the printed list: it says if the authorizer sees the statements of FTS5 itself.
  - `f24_replace_reports_a_delete_and_an_insert_to_the_preupdate_hook`: with `recursive_triggers = ON`, `INSERT OR REPLACE` of an existing `id` gives the hook one delete and one insert for `t`, the new row has another `_doc`, and `intact`.
  - `f25_a_trigram_term_of_fewer_than_three_characters`: with `trigram`, the row `the fox jumps`: record and assert the result of `("ox")`, of `("fox" "ox")`, of `(("fox") NOT ("ox"))`. The assertion is the value that the first run prints; the facts file states it in one sentence. Task 15 and the README use that sentence.
- [ ] **Step 4: Run.** `BR cargo test -p ferrobase-data --test fts_facts -- --nocapture`. Expected: `test result: ok. 21 passed; 0 failed`. A fact of section 4.1 that fails: STOP and report to the owner; the design rests on it.
- [ ] **Step 5: Write the facts file.** A header, the SQLite version (`SELECT sqlite_version()`), then one table: `# | Fact | Status | Test | Value`. The rows N1 to N4 have the status "open".
- [ ] **Step 6: Checks and commit.** The three commands of the Global Constraints. `git -C /Users/nas/code/ferrobase-1d add crates/ferrobase-data/tests/fts_facts.rs docs/plans/2026-12-07-data-core-1d-fts-facts.md` and commit: `test(data): the facts of FTS5 that full-text search rests on`.

---

### Task 2: Spike N2, the time of a snapshot on 1 000 000 rows

**Files:**
- Create: `crates/ferrobase-data/tests/fts_measure.rs`
- Modify: the facts file

**Interfaces:**
- Consumes: the fixture SQL of Task 1; the two statements of section 8.4.
- Produces: the answer of N2 in the facts file: 6 lines of numbers, 6 query plans, and "N2: true" or "N2: false".

- [ ] **Step 1: Write the measurement.** One test, `#[ignore = "a measurement: run it by name in a release build"]`, `n2_a_snapshot_of_a_search_on_one_million_rows`. It makes a file database (WAL) in a `tempfile::TempDir` with the table `t` of Task 1 plus `"owner" TEXT NOT NULL`, `"rank" INTEGER NOT NULL`, `"plain" INTEGER NOT NULL`, the index `CREATE INDEX "ix_t:rank" ON "t" ("rank")`, and the index objects with `unicode61 remove_diacritics 2` and `prefix='2 3'`. It inserts 1 000 000 rows in transactions of 10 000: `id` is a 26-character text that sorts by the row number; `body` is 100 words from 20 000 pseudo-random words (a fixed seed, `rand` is not needed: a linear congruential generator in the test); each 10th row also has the word `tenth`, each 2nd row the word `half`; `rank` and `plain` are pseudo-random; `owner` is `u1` for each 3rd row. The rows are inserted before the index objects exist; then the test makes the objects and runs the fill. It prints the costs of F11 on this machine: the time of the inserts, of the fill and of the integrity check, and `PRAGMA page_count` before and after the fill.
- [ ] **Step 2: The six cases.** For the word `tenth` and for `half`, and for each order of `"rank" ASC NULLS LAST, r."id" COLLATE BINARY ASC` (an indexed field), `"plain" ASC NULLS LAST, r."id" COLLATE BINARY ASC` (no index) and `r."id" COLLATE BINARY DESC`, with the rule `(r."owner" = ?)` bound to `u1` and the limit 50, run the two statements of a snapshot:

```sql
SELECT r."<first>" FROM "t" AS r WHERE ((r."owner" = ?1) AND (1))
  AND r."_doc" IN (SELECT rowid FROM "_t:fts" WHERE "_t:fts" MATCH ?2) ORDER BY <first term> LIMIT 1 OFFSET 49;
SELECT r."id", r."title", r."body", r."_version" FROM "t" AS r WHERE ((r."owner" = ?1) AND (r."<first>" <= ?3))
  AND r."_doc" IN (SELECT rowid FROM "_t:fts" WHERE "_t:fts" MATCH ?2) ORDER BY <order> LIMIT 10001;
```

  For each case the test runs the pair 5 times and prints the median of `Instant::elapsed` for the pair, the number of rows, the virtual-machine steps of each statement, and `EXPLAIN QUERY PLAN` of each. It also prints the time of the id query (the `EXISTS` form with `r."id" IN (?, ?, ?)`). It asserts only that each statement gives at least one row (a statement that reads nothing is not a measurement).
- [ ] **Step 3: Run.** `BR cargo test --release -p ferrobase-data --test fts_measure -- --ignored --nocapture`. Expected: `test result: ok. 1 passed`, with 6 blocks of numbers.
- [x] **Step 4: Write the answer.** Copy the 6 blocks into the facts file under "N2". (Done: "N2: false". The criterion of 1000 ms that this step used is replaced by ruling D, a budget in operations.)
- [x] **Step 5: STOP if N2 is false.** (Done. A follow-up measurement compared other forms; the budget is set by ruling D and spec 8.7, and Tasks 14, 15, 17, 18, 20 and 23 carry it. Task 14 may start.)
- [ ] **Step 6: Checks and commit.** `test(data): the time of a search snapshot on one million rows, as a measurement`.

---

### Task 3: Spike N1, `recursive_triggers = ON` on each connection that writes

**Files:**
- Create: `crates/ferrobase-data/src/search.rs`, `crates/ferrobase-data/tests/search_write.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`open_writer_connection`, `restore_writer`), `crates/ferrobase-data/src/lib.rs`; `crates/ferrobase-migrate/src/run.rs` (`in_migration_transaction`); `crates/ferrobase/src/migrate.rs` (`down`, line 495), `crates/ferrobase/src/data_command.rs` (`new_id`, line 29); the facts file

**Interfaces:**
- Consumes: `open_writer_connection`, `restore_writer`, `Database::with_writer`.
- Produces:

```rust
// ferrobase-data::search (lib.rs: `pub mod search;`)
/// The pragmas of each connection that writes rows: an `INSERT OR REPLACE` that removes a row then runs the delete trigger.
pub const WRITER_PRAGMAS: &str = "PRAGMA recursive_triggers = ON;";
/// Sets the pragmas again after a `with_writer` closure. `Err` says what could not be set.
pub(crate) fn restore_write_pragmas(conn: &rusqlite::Connection) -> Result<(), String>;
```

`restore_write_pragmas` reads `PRAGMA recursive_triggers`; when it is not 1 it logs a warning, runs `WRITER_PRAGMAS` and reads again; a value that is still not 1 is `Err("recursive triggers do not turn on (PRAGMA recursive_triggers reads <n>)")`.

- [ ] **Step 1: Write the failing tests (`search_write.rs`).**
  - `the_writer_connection_has_recursive_triggers_on`: `Database::open` on a temporary directory, then `db.with_writer(|conn| conn.query_row("PRAGMA recursive_triggers", [], |r| r.get::<_, i64>(0)))` is `Ok(Ok(1))`. Expected failure before the change: `left: 0, right: 1`.
  - `a_closure_that_turns_recursive_triggers_off_gets_them_back`: a first closure runs `PRAGMA recursive_triggers = OFF`; a second closure reads 1.
  - `a_replace_in_a_closure_keeps_an_index_equal`: a closure makes the fixture of Task 1 (copy the SQL into the test), inserts a row, runs `INSERT OR REPLACE` of the same `id`, and runs the integrity check: it passes.
- [ ] **Step 2: Run them and see them fail.** `BR cargo test -p ferrobase-data --test search_write`. Expected: 3 failed; the first with `left: 0`.
- [ ] **Step 3: Write the code.** `search.rs` with the two items. In `database.rs`: the two edits of the table "The functions of `database.rs` that part 1d touches". In `run.rs`, `in_migration_transaction`: before `BEGIN IMMEDIATE`, `conn.execute_batch(ferrobase_data::search::WRITER_PRAGMAS).map_err(step("turn recursive triggers on"))?;`. In `migrate.rs` `down` and `data_command.rs` `new_id`: after the open, `conn.execute_batch(ferrobase_data::search::WRITER_PRAGMAS).with_context(|| format!("cannot set the pragmas of {}", file.display()))?;`.
- [ ] **Step 4: Add the runner test** in `crates/ferrobase-migrate/tests/run.rs`: `a_migration_runs_with_recursive_triggers_on`: a migration file whose `up` is `CREATE TABLE "app_probe" ("x" INTEGER) STRICT; INSERT INTO "app_probe" SELECT recursive_triggers FROM pragma_recursive_triggers;`; after `up`, the table holds 1.
- [ ] **Step 5: The spike itself: run every test of the workspace.** `BR cargo test --workspace --no-fail-fast`, then `BR sh -c 'cargo build --release -p ferrobase && cd client && pnpm exec vitest run'`, then `BR sh -c 'cd e2e && pnpm exec playwright test'`. Expected: all pass, with the same test counts as the same three commands on the commit before this task (run them there first and keep the counts in the task report).
- [ ] **Step 6: Write the answer** in the facts file under "N1": the three commands, the counts before and after, "N1: true" or "N1: false".
- [ ] **Step 7: STOP if N1 is false** (a test that passed before fails now, and its cause is the pragma). Report the test and the cause to the owner. The spec's path: the writer keeps the pragma off, and the guard of sub-project 3 refuses `REPLACE` on a collection with search. Do not weaken the failing test.
- [ ] **Step 8: Checks and commit.** `feat(data): recursive triggers on each connection that writes`.

---

### Task 4: Spike N3, the `_doc` layout in the canonical DDL and in the generator

**Files:**
- Modify: `crates/ferrobase-data/src/search.rs`, `schema.rs`, `lib.rs`; each `Collection { .. }` literal (`crates/ferrobase-data/src/aggregate.rs`, `crates/ferrobase-data/tests/database.rs`, `expr_differential.rs`, `projection.rs`, `crates/ferrobase-migrate/tests/property/schemas.rs`, `tests/support/mod.rs`, `crates/ferrobase-sync/src/matching.rs`, `protocol.rs`); `crates/ferrobase-migrate/src/ddl.rs`, `generate.rs`, `lib.rs`; `crates/ferrobase-migrate/tests/generate.rs`, `generate_property.rs`, `property/schemas.rs`, `property/hand.rs`, `property/model.rs`; the facts file

**Interfaces:**
- Consumes: `Planner::table`, `Source::addable`, `column_definitions`, `shape_table_statement` (as they are at `d8c70a8`).
- Produces:

```rust
// ferrobase-data::search
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Analyzer { Words, English, Trigram }
impl Analyzer {
    pub fn name(self) -> &'static str;              // "words", "english", "trigram"
    pub fn parse(name: &str) -> Option<Analyzer>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchIndex { pub fields: Vec<String>, pub analyzer: Analyzer, pub prefix_index: bool }
// ferrobase-data::schema
pub struct Collection { pub fields: ..., pub indexes: ..., pub rules: ..., pub search: Option<SearchIndex> }   // `from_compiled` sets None until Task 13
// ferrobase-migrate::ddl (lib.rs re-exports DOC_COLUMN)
pub const DOC_COLUMN: &str = "_doc";
```

`column_definitions(schema, table)` gives, for a collection whose `search` is `Some`: `"id" TEXT NOT NULL UNIQUE`, the fields, `"_version" INTEGER NOT NULL DEFAULT 1`, `"_seq" INTEGER NOT NULL DEFAULT 0`, `"_doc" INTEGER PRIMARY KEY`. For any other collection it gives today's lines. This task makes no virtual table and no trigger.

The copy rules of a rebuild, in `Planner::table` (`generate.rs:905`):
1. `_doc` is never a "gone" column: the loop over `current.columns` skips `DOC_COLUMN` for the decision and for `loses`, and still sets `rebuild = true`.
2. `_doc` is never a "fresh" column: `fresh` leaves it out, so no rename to `_doc` is offered.
3. When the old and the new table have `_doc`, the copy has `("_doc", "\"_doc\"")`: the value is kept. When only the new table has it, the copy leaves it out and SQLite assigns it. When only the old table has it, the copy leaves it out.
4. `Source::addable` is `false` for `_doc` (the arm `"id" => false` becomes `"id" | DOC_COLUMN => false`).

- [ ] **Step 1: Add the model.** `Analyzer`, `SearchIndex`, `Collection.search`, `search: None` in each literal. `BR cargo test --workspace --no-fail-fast` passes with no change of a result.
- [ ] **Step 2: Write the failing fixed tests** in `crates/ferrobase-migrate/tests/generate.rs` (a helper `with_search(schema, "notes", &["title"])` sets `search` on the Rust `Collection`):
  - `a_collection_with_search_gets_the_doc_layout`: `create_statements` gives the `CREATE TABLE` text of section 6.1, compared whole.
  - `search_added_rebuilds_into_the_doc_layout_with_no_decision`: current = the plain table with 3 rows; `generate` with `Decisions::default()` gives `Ok(Some(_))`; the `INSERT` of the rebuild does not name `_doc`; after `run_statements` the rows keep `id`, the fields, `_version` and `_seq`, and the rows have `_doc` 1, 2, 3 in the order of the rowids of the old table. `loses_on_up` and `loses_on_down` are empty.
  - `search_removed_rebuilds_into_the_plain_layout_with_no_decision`: the reverse. Expected failure before the change: `Err(NeedsDecision)` whose path is `notes._doc`.
  - `a_rebuild_for_another_reason_keeps_each_doc`: both sides have `search`; a field changes from `text` to `int` with `--allow-cast` and `--allow-lossy`; rows with `_doc` 1, 5, 9 (rows deleted between) keep 1, 5, 9; the `INSERT` names `"_doc"`.
  - `a_gone_int_field_is_not_offered_a_rename_to_doc`: an `int` field is removed and `search` is added: the alternatives of the `Needed` hold no path that ends in `_doc`.
  - `the_down_of_search_added_gives_the_plain_layout_back`: run `up`, then `down`: `read_shape` equals the first shape and the rows are equal.
- [ ] **Step 3: Run them and see them fail.** `BR cargo test -p ferrobase-migrate --test generate doc`. Expected: the first fails on the text; `search_removed...` fails with `NeedsDecision` for `notes._doc`.
- [ ] **Step 4: Write the code** in `ddl.rs` and `generate.rs` (the four rules above). Update the module documentation of both files: the layout, and "`id`, `_version`, `_seq` and `_doc` copy as they are".
- [ ] **Step 5: Extend the property test.** In `property/schemas.rs`: a collection gets `search` with probability 1/3 when it has a `text` field with no read rule (`fields`: 1 to 8 such fields, each one time; a random analyzer and `prefix_index`); one new edit, "search added or removed" (`EDITS` grows by 1; Task 10 adds the edit that changes `fields`, `analyzer` or `prefix_index`). In `property/hand.rs`: the hand-written table of a collection with search has `_doc` (`"id" TEXT NOT NULL, ..., "_doc" INTEGER PRIMARY KEY, UNIQUE ("id")`). In `generate_property.rs`, `one_case`: read `_doc` with the rows; after `up` and after `down`, a row whose table has `_doc` before and after keeps its `_doc`; a table that gains `_doc` has distinct values that are not null. Add the counters `cases with search added`, `cases with search removed`, `cases with a rebuild that keeps _doc`; the two fixed-seed tests (`the_strategy_reaches_every_arm_...`) assert each above zero.
- [ ] **Step 6: Run.** `BR cargo test -p ferrobase-migrate --test generate_property`. Expected: `test result: ok. 4 passed`. A failure is a defect of the copy rules: fix it at its cause and keep the regression file.
- [ ] **Step 7: Write the answer** in the facts file under "N3": "N3 as the spec states it is false: at `d8c70a8` a table that loses `_doc` asked for `--allow-drop <collection>._doc`. With the four copy rules of this task the property holds." Give the counts of the three new counters.
- [ ] **Step 8: STOP if the property does not hold with the four rules.** Report the failing case to the owner. The spec's path is a change of the copy rules only; a need to change the layout of section 6.1 is the owner's decision.
- [ ] **Step 9: Checks and commit.** `feat(migrate): the table layout with a document key for a collection with search`.

---

### Task 5: Spike N4, a TanStack DB collection with `utils` and a replacement of its rows in one transaction

**Files:**
- Create: `client/tests/search-facts.test.ts`
- Modify: the facts file

**Interfaces:**
- Consumes: `@tanstack/db` 1.0.0-rc.1.6 (`createCollection`, `CollectionConfig`, `UtilsRecord`); the pattern of `client/tests/aggregate-facts.test.ts`.
- Produces: the answer of N4, with the file and line of `client/node_modules/@tanstack/db/src` for each part.

- [ ] **Step 1: Write the test.** A model server in the test: a function `answer(text): Row[]` and a sync function that the test controls. Four facts, one test each:
  - `the_options_can_carry_utils_with_their_type`: options `{ getKey, sync, utils: { search: (text: string) => Promise<void> } }` given to `createCollection`; `expectTypeOf(collection.utils.search).toEqualTypeOf<(text: string) => Promise<void>>()`; the call reaches the function of the options.
  - `a_sync_can_replace_all_rows_in_one_transaction_after_ready`: after `markReady()`, the sync runs `begin()`, a `delete` for each held key, an `insert` for each new row, `commit()`. A `subscribeChanges` listener records every batch: it gets exactly one batch, and `collection.size` is never 0 between (the test reads `size` in the listener).
  - `utils_can_reach_the_running_sync`: `utils.search` resolves a promise when the replacement of its text is committed; a second call before the first answer wins (the first promise resolves with the rows of the second text, and the rows of the first text never show).
  - `cleanup_and_preload_start_the_sync_again`: after `await collection.cleanup()`, `preload()` runs the sync function again and `utils.search` reaches the new run.
- [ ] **Step 2: Run.** `cd /Users/nas/code/ferrobase-1d/client && pnpm exec vitest run tests/search-facts.test.ts`. Expected: `4 passed`. A test that cannot pass because TanStack DB does not do the thing is the answer "false" for that part; keep the test with the assertion of what TanStack DB does, and record it.
- [ ] **Step 3: Write the answer** in the facts file under "N4": each of the four parts with "true" or "false" and the source line. "N4: true" needs the first three.
- [ ] **Step 4: STOP if N4 is false.** Report to the owner. The spec's other form: `ferrobaseSearch` makes one collection for each text (the pattern of `ferrobaseAggregate`), and the app sets `gcTime`. Then add to this test file: how soon after the last subscriber leaves TanStack DB calls the `cleanup` of the sync, for `gcTime` 0 and 5000 (with vitest's fake timers), and record it. Task 20 waits for the owner's answer.
- [ ] **Step 5: Checks and commit.** `cd /Users/nas/code/ferrobase-1d/client && pnpm exec tsc --noEmit`; commit: `test(client): facts of TanStack DB for a search collection`.

---

## Part B: the index (PR 2)

### Task 6: The search types and the reading of the user's text

**Files:**
- Create: `crates/ferrobase-data/tests/search_text.rs`, `crates/ferrobase-data/tests/fixtures/search-texts.json`
- Modify: `crates/ferrobase-data/src/search.rs`, `lib.rs`

**Interfaces:**
- Consumes: `SearchIndex` (Task 4).
- Produces:

```rust
// ferrobase-data::search; lib.rs re-exports each public item
pub const MAX_SEARCH_FIELDS: usize = 8;
pub const MAX_SEARCH_TEXT_BYTES: usize = 256;
pub const MAX_SEARCH_TERMS: usize = 16;
pub const MIN_PREFIX_CHARS: usize = 2;
pub const MAX_SNIPPETS: usize = 2;
pub const MAX_SNIPPET_TOKENS: u8 = 64;

#[derive(Clone, PartialEq, Eq)] pub struct Term { pub text: String, pub prefix: bool }
#[derive(Clone, PartialEq, Eq)] pub struct SearchQuery { pub terms: Vec<Term>, pub excluded: Vec<Term>, pub fields: Option<Vec<String>> }
impl SearchQuery {
    /// False when the query has no term (only excluded terms, or nothing): it matches no row, and no statement runs for it.
    pub fn has_term(&self) -> bool;
}
/// Reads the text that a user typed (spec section 8.2). `fields` of the result is `None`.
pub fn read_text(text: &str, prefix: bool) -> Result<SearchQuery, SearchError>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)] #[non_exhaustive]
pub enum SearchError {
    #[error("the collection \"{collection}\" has no search index")] NoIndex { collection: String },
    #[error("the search text is longer than {limit} bytes")] TextTooLong { limit: usize },
    #[error("the search text holds a NUL character")] Nul,
    #[error("the search text has more than {limit} terms")] TooManyTerms { limit: usize },
    #[error("\"{field}\" is not a field of the search index")] UnknownField { field: String },
    #[error("the field \"{field}\" is given more than once")] DuplicateField { field: String },
    #[error("fields cannot be empty; leave the key out to search every field of the index")] NoFields,
    #[error("a search has at most {limit} snippets")] TooManySnippets { limit: usize },
    #[error("the snippet of \"{field}\" asks for {tokens} tokens; the range is 1 to {max}")] SnippetTokens { field: String, tokens: u32, max: u8 },
    #[error("{0}")] Shape(&'static str),
    #[error("the search engine failed: {0}")] Engine(String),
}
```

`Term` and `SearchQuery` have a hand-written `Debug` that prints no text of the user: `Term { chars: 5, prefix: false }`, `SearchQuery { terms: 2, excluded: 1, fields: None }`. No message of `SearchError` holds the search text.

The reading, exactly:
1. More than 256 bytes: `TextTooLong`. A U+0000: `Nul`. Both before any other step.
2. Go through the characters. White space is `char::is_whitespace`. A piece starts at a character that is not white space.
3. A `"` ends a bare piece that is open, and starts a quoted piece. The quoted piece ends at the next `"` or at the end of the text; it can hold white space. A quoted piece with no character is no piece.
4. A bare piece ends at white space, at a `"` or at the end of the text.
5. A `-` at the start of a piece, with a `"` or another character that is not white space after it, makes the piece an excluded term; the `-` is not part of its text. A `-` alone is the term `-`. `--x` is the excluded term `-x`.
6. With `prefix` true, the last piece is a prefix term when it is not excluded, the last character of the text is not white space and not `"`, and the piece has 2 or more characters (`chars().count()`).
7. More than 16 pieces (terms and excluded terms together): `TooManyTerms`.
8. No piece is dropped because of its characters: `!!!` is a term. The engine decides what a term with no token does (F15).

- [ ] **Step 1: Write the fixture** `search-texts.json`: an array of `{ "text", "prefix", "terms": [{ "text", "prefix" }], "excluded": ["..."], "hasTerm": bool }`. The rows (text, `prefix`, then the result):
  - `quick fo`, true: terms `quick`, `fo` (prefix).
  - `"brown fox" -trot -"no way"`, false: term `brown fox`; excluded `trot`, `no way`.
  - `say "hi`, false: terms `say`, `hi`.
  - `fox AND (NEAR *`, false: terms `fox`, `AND`, `(NEAR`, `*`.
  - `-fox`, false: excluded `fox`; `hasTerm` false. The empty text and a text of three spaces: nothing; `hasTerm` false.
  - `-`, false: term `-`. `--x`: excluded `-x`. `-"a b"`: excluded `a b`. `""`: nothing. `a -""`: term `a`.
  - `ab"cd ef"gh`: terms `ab`, `cd ef`, `gh`.
  - `foo-bar`: term `foo-bar`. `c++ - fox`: terms `c++`, `-`, `fox`. `!!!`: term `!!!`; `hasTerm` true.
  - `quick f`, true: terms `quick`, `f` (no prefix: 1 character). `quick fo ` (a space at the end), true: no prefix. `"quick fo"`, true: no prefix. `"quick fo`, true: term `quick fo` (prefix). `quick -fo`, true: no prefix term.
  - `a\tb\nc　d`: four terms.
  - `東京 é`, true: terms `東京`, `é` (no prefix: 1 character).
  - 16 terms `a` to `p`: ok. 17 terms: the row has `"error": "too_many_terms"`.
  - 64 times `𝒳` (256 bytes): one term. 65 times: `"error": "text_too_long"`. `a\u0000b`: `"error": "nul"`.
- [ ] **Step 2: Write the tests (`search_text.rs`).**
  - `each_fixture_row_reads_as_the_fixture_says`: for each row, `read_text` gives the terms, the excluded terms and `has_term`, or the error.
  - `any_text_reads_or_has_too_many_terms` (proptest, 2000 cases): a text of at most 256 bytes with no NUL, built from pieces of random Unicode, `"`, `-`, white space, and the words `AND`, `OR`, `NOT`, `NEAR`, `*`, `^`, `:`, `(`, `)`, `{`, `}`: the result is `Ok` or `Err(TooManyTerms)`; in an `Ok`, no term text holds `"`, no term is empty, and at most the last term has `prefix`.
  - `debug_and_errors_hold_no_search_text`: for the text `zebra-secret`, `format!("{:?}")` of the query and of each term, and `to_string()` of each `SearchError` that the test can make from it, do not hold `zebra`.
- [ ] **Step 3: Run and see them fail.** `BR cargo test -p ferrobase-data --test search_text`. Expected: a compile error, `unresolved import ferrobase_data::search::read_text`.
- [ ] **Step 4: Write the code.** Run again. Expected: `test result: ok. 3 passed`.
- [ ] **Step 5: Checks and commit.** `feat(data): the search types and the reading of the text that a user types`.

---

### Task 7: The engine interface and `Fts5Engine`

**Files:**
- Create: `crates/ferrobase-data/src/search/fts5.rs`, `crates/ferrobase-data/tests/search_engine.rs`, `crates/ferrobase/tests/engine_seam.rs`
- Modify: `crates/ferrobase-data/src/search.rs` (`mod fts5;`), `lib.rs`

**Interfaces:**
- Consumes: `SearchIndex`, `SearchQuery`, `Term`, `SearchError` (Tasks 4 and 6); `ROW_ALIAS` (`"r"`); `Scalar`; `Change`; the facts F12 to F17.
- Produces:

```rust
// ferrobase-data::search
/// SQL text and the values that it binds, in the order of its `?` marks. (The spec names it `Sql`; `expr::Sql` is private to the crate.)
#[derive(Debug, Clone, PartialEq)] pub struct SearchSql { pub text: String, pub params: Vec<Scalar> }
#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Scope { /** All rows: the index gives the rows. */ All, /** Given ids: each row asks the index. */ Ids }
/// The statements of the index of a table, each with its `;`.
#[derive(Debug, Clone, PartialEq, Eq)] pub struct IndexObjects { pub create: Vec<String>, pub fill: String, pub drop: Vec<String> }
/// What depends on the table name only.
#[derive(Debug, Clone, PartialEq, Eq)] pub struct IndexNames { pub index: String, pub triggers: [String; 3], pub fill: String, pub check: String, pub drop: Vec<String> }
pub trait SearchEngine: Send + Sync {
    fn objects(&self, table: &str, index: &SearchIndex) -> IndexObjects;
    fn names(&self, table: &str) -> IndexNames;
    fn index(&self, conn: &rusqlite::Connection, changes: &[Change]) -> Result<(), SearchError>;
    fn condition(&self, table: &str, index: &SearchIndex, query: &SearchQuery, scope: Scope) -> SearchSql;
    fn snippet(&self, table: &str, index: &SearchIndex, query: &SearchQuery, field: &str, tokens: u8) -> SearchSql;
}
/// The engine of this server.
pub fn engine() -> &'static dyn SearchEngine;
```

`Fts5Engine` (in `fts5.rs`, `pub(crate)`), for the table `notes_notes` and `SearchIndex { fields: ["title", "body"], analyzer: Words, prefix_index: true }`:

- `names`: `index` is `_notes_notes:fts`; `triggers` is `[_notes_notes:fts_ai, _notes_notes:fts_ad, _notes_notes:fts_au]`; `fill` is `INSERT INTO "_notes_notes:fts"("_notes_notes:fts") VALUES ('rebuild');`; `check` is `INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rank) VALUES ('integrity-check', 1);`; `drop` is `DROP TRIGGER "_notes_notes:fts_ai";`, `DROP TRIGGER "_notes_notes:fts_ad";`, `DROP TRIGGER "_notes_notes:fts_au";`, `DROP TABLE "_notes_notes:fts";`.
- `objects(..).create`: four statements, exactly the text of section 6.2 (4-space indent, the line breaks shown there): the virtual table, then the triggers `_ai`, `_ad`, `_au`. The `tokenize` and `prefix` values are those of section 6.3; with no prefix index the option line ends after the `tokenize` value. `fill` and `drop` equal those of `names`.
- `index`: returns `Ok(())`. No code calls it in part 1d (ruling B).
- `condition`, `Scope::All`: text `r."_doc" IN (SELECT rowid FROM "_notes_notes:fts" WHERE "_notes_notes:fts" MATCH ?)`. `Scope::Ids`: `EXISTS (SELECT 1 FROM "_notes_notes:fts" WHERE "_notes_notes:fts" MATCH ? AND rowid = r."_doc")`. Each binds one value: `Scalar::Text(<the MATCH text>)`.
- `snippet` for `body` (column 1) and 16 tokens: `(SELECT snippet("_notes_notes:fts", 1, char(1), char(2), '…', ?) FROM "_notes_notes:fts" WHERE "_notes_notes:fts" MATCH ? AND rowid = r."_doc")`, with the values `Scalar::Int(16)`, then the MATCH text. The column number is the place of the field in `index.fields`.
- The MATCH text follows the grammar of section 8.3: each term is `"` + the text with each `"` doubled + `"`, then `*` for a prefix term; the terms are joined by one space; the excluded terms by ` OR `; with excluded terms the body is `(<must>) NOT (<not>)`; the whole body is in `(` `)`; with `fields`, `{"f1" "f2"} : ` is in front. An excluded term never has `*`. With `Analyzer::Trigram` no term has `*`. The caller gives a query with `has_term()`.

- [ ] **Step 1: Write the tests (`search_engine.rs`).**
  - `the_objects_are_the_text_of_the_spec`: `create`, `fill`, `drop`, `check` and the names, compared whole with constants of the test, for `Words` with and without the prefix index, `English` and `Trigram`.
  - `objects_and_names_agree`: `objects(t, i).fill == names(t).fill` and the same for `drop`.
  - `the_match_text_of_each_row_of_the_spec_table`: the five rows of section 8.3 that run a statement, through `condition(..).params[0]`; and `Term { text: "say \"hi\"" }` gives `("say ""hi""")`; a `Trigram` index gives `("quick" "fo")` for a prefix term.
  - `the_objects_run_and_the_index_follows_a_row`: an in-memory database with a `_doc` table; run `create`; insert, update and delete a row; run `check` after each: no error.
  - `any_query_runs_with_no_error` (proptest, 1000 cases, for each analyzer): a text as in Task 6's property, read by `read_text`; when `has_term()`, the statement `SELECT count(*) FROM "t" AS r WHERE <condition>` runs for `Scope::All` and `Scope::Ids`, and the `snippet` statement runs. The test counts the cases that ran a statement and asserts the count above 500.
  - `both_forms_give_the_same_rows`: 50 fixed rows and 20 fixed queries: the ids of the `All` form equal the ids for which the `Ids` form is 1.
  - `the_engine_index_does_nothing`: `engine().index(&conn, &[])` is `Ok(())` and `PRAGMA data_version` and `total_changes()` do not change.
- [ ] **Step 2: Write the seam test (`crates/ferrobase/tests/engine_seam.rs`).** `the_words_of_fts5_are_in_the_engine_file_only`: walk `crates/*/src/**/*.rs` from `env!("CARGO_MANIFEST_DIR")/..`; for each file other than `crates/ferrobase-data/src/search/fts5.rs`, assert that it holds none of ` MATCH `, `fts5(`, `tokenize=`, `snippet(`, with the file and line in the message. Assert also that the walk read more than 50 files and that the engine file holds each of the four needles.
- [ ] **Step 3: Run and see them fail.** `BR cargo test -p ferrobase-data --test search_engine` (expected: `unresolved import ferrobase_data::search::engine`); `BR cargo test -p ferrobase --test engine_seam` (expected: fails, the engine file does not exist).
- [ ] **Step 4: Write the code.** Run both again. Expected: `7 passed` and `1 passed`.
- [ ] **Step 5: Checks and commit.** `feat(data): the search engine interface and the FTS5 engine`.

---

### Task 8: The search objects in the shape and in the comparison

**Files:**
- Create: `crates/ferrobase-migrate/tests/search_shape.rs`
- Modify: `crates/ferrobase-migrate/src/shape.rs`, `read.rs`, `compare.rs`, `ddl.rs`, `run.rs` (`table_of`), `lib.rs`; `crates/ferrobase-migrate/tests/run.rs`; each `Table { .. }` literal (`ddl.rs`, `generate.rs`, `read.rs`, `tests/shape.rs`)

**Interfaces:**
- Consumes: `engine().names(table)`, `engine().objects(table, index)` (Task 7); `lex::normalize`; `stored_sql` (`read.rs`).
- Produces:

```rust
// ferrobase-migrate::shape (lib.rs re-exports SearchObject)
/// The virtual table or a trigger of the search index of a table. Equality and order use the kind, the name and `normal`.
#[derive(Debug, Clone)]
pub struct SearchObject { pub kind: ObjectKind, pub name: String, /** The stored SQL, as written, with no `;`. */ pub sql: String, /** `lex::normalize(sql)`. */ pub normal: String }
pub struct Table { /* as before */ pub search: Vec<SearchObject> }     // sorted; part of the equality of `Table`
// ferrobase-migrate::compare
Difference::SearchMissing { table: String, object: SearchObject }      // "the table notes_notes has no trigger _notes_notes:fts_ai of its search index"
Difference::SearchExtra { table: String, object: SearchObject }        // "the table notes_notes has the virtual table _notes_notes:fts of a search index, which the schema does not declare"
Difference::SearchChanged { table: String, name: String, current: String, wanted: String }   // both normal texts in the sentence
// ferrobase-migrate::ddl (pub, re-exported)
/// The statements of the search index of a table of the schema: empty for a collection with no `search`.
pub fn search_statements(schema: &Schema, table: &str) -> Result<Vec<String>, DdlError>;
```

`read_shape`: a virtual table whose name is `engine().names(t).index` for a table `t` that the shape read becomes a `SearchObject` of `t` (it is not skipped by `ignored`, and it is not a `SchemaObject`). A trigger on `t` whose name is one of `engine().names(t).triggers` becomes a `SearchObject` of `t`. Every other view, trigger and virtual table is a `SchemaObject`, as today; a virtual table `_x:fts` whose table `x` does not exist is a `SchemaObject`. A shadow table is still not read. In the order of `compare`, the three differences come after the indexes of their table and before the other objects. `wanted_shape`, `create_statements` and the generator do not change in this task.

- [ ] **Step 1: Write the tests (`search_shape.rs`).** A helper `database_with(statements)` makes an in-memory database with a `_doc` table `notes_notes` and runs the statements.
  - `the_search_objects_of_a_table_are_read_with_their_stored_sql`: with `search_statements`, `read_shape(..).tables["notes_notes"].search` has 4 objects: one `VirtualTable` and three `Trigger`, and `shape.objects` is empty.
  - `the_same_objects_in_other_spacing_and_keyword_case_are_equal`: the four statements written by hand on one line each, with lower-case keywords: the two `Table` values are equal and `compare` is empty.
  - `another_tokenizer_is_a_changed_object`: `porter unicode61 remove_diacritics 2` against the wanted `unicode61 remove_diacritics 2`: one `SearchChanged` whose sentence holds both option texts.
  - `a_missing_trigger_is_a_missing_object` and `an_index_that_the_schema_does_not_declare_is_extra`.
  - `a_trigger_with_another_name_is_still_an_object_not_declared`: `CREATE TRIGGER "audit" AFTER INSERT ON "notes_notes" ...` is in `shape.objects`.
  - `an_index_whose_table_is_gone_is_an_object`: after `DROP TABLE "notes_notes"`, `shape.objects` holds the virtual table `_notes_notes:fts`.
  - `the_normal_form_reads_a_trigger_with_its_body`: `lex::normalize` of each canonical statement is `Ok`. If `lex::tokenize` refuses a character of the canonical text, that is a defect of `lex`: fix it there, with a test in `tests/lex.rs`.
- [ ] **Step 2: Write the runner test** in `tests/run.rs`: `a_package_migration_that_adds_search_objects_to_a_core_table_fails`: the core file makes `users`; the `up` of a package file is one statement, `CREATE VIRTUAL TABLE "_users:fts" USING fts5("role", content='users', content_rowid='rowid');` (no trigger: a trigger on a core table fails today already); `up` fails with `RunError::CoreTableChanged` that names `users`. Expected failure before the change: `up` passes, because the reader skips a virtual table whose name starts with `_`.
- [ ] **Step 3: Run and see them fail.** `BR cargo test -p ferrobase-migrate --test search_shape --test run search`. Expected: a compile error, `no field search on type Table`.
- [ ] **Step 4: Write the code.** Add `search: Vec::new()` to each `Table { .. }` literal. Run again. Expected: `8 passed` and `1 passed`; `BR cargo test -p ferrobase-migrate` passes whole.
- [ ] **Step 5: Checks and commit.** `feat(migrate): the search objects of a table in the shape and in the comparison`.

---

### Task 9: The generator writes the search objects

**Files:**
- Create: `crates/ferrobase-migrate/tests/generate_search.rs`, `crates/ferrobase-migrate/tests/fixtures/search/<case>.up.sql` and `<case>.down.sql`
- Modify: `crates/ferrobase-migrate/src/generate.rs`, `ddl.rs` (`create_statements`, `wanted_shape`); `crates/ferrobase-migrate/tests/run.rs`

**Interfaces:**
- Consumes: `Table.search`, the `Search*` differences, `search_statements` (Task 8); `engine().names(table).fill` (Task 7); the copy rules of Task 4.
- Produces:

```rust
// generate.rs (private)
/// The statements that remove the old search objects of a table and that make the new ones, each with its `;`.
#[derive(Default)] struct SearchChange { drop: Vec<String>, create: Vec<String> }
enum TableOp {
    InPlace { table: String, drop_indexes: Vec<String>, add_columns: Vec<String>, create_indexes: Vec<IndexShape>, search: SearchChange },
    Rebuild { old: String, new: String, copies: Vec<(String, String)>, search: SearchChange },
}
impl Source<'_> {
    /// The statements that make the search objects of `table`: the virtual table, the fill when `fill`, the triggers.
    /// From the schema: `engine().objects(..).create`. From a shape: the stored SQL of `Table.search`, each with `;`.
    fn search_create(&self, table: &str, fill: bool) -> Result<Vec<String>, DdlError>;
}
```

`create_statements(schema, table)` gives the table, its indexes, then `search_statements(schema, table)`; so `wanted_shape` has the search objects.

The rules of the planner:
1. `drop` is made from the search objects of the CURRENT shape of the old table, with `sql::ident`: `DROP TRIGGER <name>;` for each trigger in name order, then `DROP TABLE <name>;` for the virtual table. One order in every case.
2. A rebuild of a table whose current shape has search objects always has the `drop`. A rebuild into a table whose wanted shape has search objects always has the `create`, with the fill.
3. With no rebuild: when `current.search != wanted.search`, the op has the `drop` of the current objects and the `create` of the wanted ones with the fill; when they are equal, both lists are empty.
4. `Planner::in_place` skips `SearchMissing`, `SearchExtra` and `SearchChanged`: they never make a rebuild.
5. `emit`: for each op, the `drop` statements come first, then the statements of the op as today, then the `create` statements. A created table gets `search_create(table, false)` after its indexes. A dropped table gets the `drop` of its objects before its `DROP TABLE`.
6. The fill statement is `engine().names(<new table>).fill`.

The expected `up` of the case `added` (package `notes`, collection `notes` with `title: text, required` and `body: text`; `search: { fields: [title, body], analyzer: Words, prefix_index: true }` is new):

```sql
CREATE TABLE "_new_notes_notes" (
    "id" TEXT NOT NULL UNIQUE,
    "body" TEXT,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "_doc" INTEGER PRIMARY KEY
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "body", "title", "_version", "_seq")
SELECT "id", "body", "title", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title", "body",
    content='notes_notes', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
INSERT INTO "_notes_notes:fts"("_notes_notes:fts") VALUES ('rebuild');
CREATE TRIGGER "_notes_notes:fts_ai" AFTER INSERT ON "notes_notes" BEGIN
    INSERT INTO "_notes_notes:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
END;
CREATE TRIGGER "_notes_notes:fts_ad" AFTER DELETE ON "notes_notes" BEGIN
    INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
END;
CREATE TRIGGER "_notes_notes:fts_au" AFTER UPDATE OF "title", "body", "_doc" ON "notes_notes"
WHEN old."title" IS NOT new."title" OR old."body" IS NOT new."body" OR old."_doc" IS NOT new."_doc" BEGIN
    INSERT INTO "_notes_notes:fts"("_notes_notes:fts", rowid, "title", "body") VALUES ('delete', old."_doc", old."title", old."body");
    INSERT INTO "_notes_notes:fts"(rowid, "title", "body") VALUES (new."_doc", new."title", new."body");
END;
```

Its `down`: `DROP TRIGGER "_notes_notes:fts_ad";`, `DROP TRIGGER "_notes_notes:fts_ai";`, `DROP TRIGGER "_notes_notes:fts_au";`, `DROP TABLE "_notes_notes:fts";`, then the rebuild into the plain layout (written from the old shape).

- [ ] **Step 1: Write the fixed tests (`generate_search.rs`), one for each row of section 7.2.** Each makes the current database from the schema A with rows, calls `generate`, compares `up.join("\n")` and the `down` statements with the two fixture files, runs `up` with `run_statements`, and asserts: `compare(read_shape, wanted_shape(B))` is empty; the rows keep their values; `engine().names(table).check` runs with no error; a second `generate` is `Ok(None)`. Then it runs `down` and asserts the same against A.
  - `added`: the text above.
  - `new_collection`: `CREATE TABLE` with `_doc`, the `_seq` index, the virtual table, the three triggers; no fill.
  - `removed`: three `DROP TRIGGER`, `DROP TABLE "_notes_notes:fts"`, the rebuild into the plain layout.
  - `fields_changed` (`[title, body]` to `[title]`), `analyzer_changed` (`Words` to `Trigram`), `prefix_index_changed`: the four drops, the new virtual table, the fill, the three triggers; no `CREATE TABLE`.
  - `rebuilt_for_another_reason` (`body` becomes required, `--backfill notes.body=''`): the four drops, the rebuild (its `INSERT` names `"_doc"`), the virtual table, the fill, the triggers.
  - `renamed_collection` (`--rename notes=memos`): the four drops with the old names, the rebuild into `notes_memos`, the objects with the new names.
  - `dropped_collection` (`--allow-drop notes`): the four drops, then `DROP TABLE "notes_notes";`.
  - `field_added_in_place` and `index_changed`: no statement names `:fts`.
  - `added_with_a_field_added_in_place_and_another_analyzer`: one in-place op: the four drops, `ADD COLUMN`, the new objects.
  - `a_hand_written_index_with_the_same_text_needs_no_migration`: the objects written by hand in other spacing: `Ok(None)`.
  - `a_trigger_that_the_schema_does_not_declare_is_still_refused`: `Err(ObjectsNotDeclared)`.
- [ ] **Step 2: Write the failed-migration test** `a_migration_that_fails_after_the_fill_leaves_the_old_index`: a table with 100 rows and a `Words` index; a migration file whose `up` is the generated `analyzer_changed` statements plus `INSERT INTO "no_such_table" VALUES (1);`; `ferrobase_migrate::up` is `Err`; then the shape equals the shape before, `check` runs with no error, and a search for a word of a row with the `Words` condition finds the row.
- [ ] **Step 3: Write the start-up check tests** in `tests/run.rs`: `the_start_up_check_refuses_a_missing_search_trigger` (drop `_ai`, then `check_shape` is `Err(Mismatch)` with one `SearchMissing` whose package is the collection's), `the_start_up_check_refuses_another_tokenizer` (one `SearchChanged`), `the_start_up_check_passes_for_the_canonical_objects`.
- [ ] **Step 4: Run and see them fail.** `BR cargo test -p ferrobase-migrate --test generate_search --test run search`. Expected: `added` fails because the generated text has no virtual table; the check tests fail with `Ok(())`.
- [ ] **Step 5: Write the code.** Update the module documentation of `generate.rs` ("Planning", "The rebuild") and of `ddl.rs`. Run again. Expected: `15 passed` in `generate_search`; `BR cargo test -p ferrobase-migrate` passes whole (Task 4's property test now also makes and drops the objects).
- [ ] **Step 6: Checks and commit.** `feat(migrate): the generator makes, fills and drops the search index of a collection`.

---

### Task 10: The generator property test with search, and the fill line

**Files:**
- Modify: `crates/ferrobase-migrate/tests/generate_property.rs`, `property/schemas.rs`, `property/hand.rs`, `property/db.rs`; `crates/ferrobase-migrate/src/generate.rs` (`Migration::fills`), `file.rs` if it builds a `Migration`; `crates/ferrobase/src/migrate.rs` (`written_json`, `warnings`)

**Interfaces:**
- Consumes: Tasks 4 and 9.
- Produces:

```rust
pub struct Migration { /* as before */ /** The tables whose search index `up` fills: the migration reads every row of each. */ pub fills: Vec<String> }
// crates/ferrobase/src/migrate.rs: `warnings` adds, for each table of `fills`, the line
// "note: the up step of <path> fills the search index of <table>: it reads every row of the table"
// `written_json` adds the key "fills": [<table>, ...]
```

- [ ] **Step 1: Extend the strategy.** `property/schemas.rs`: the edit "search changed" (another list of `fields`, another analyzer, or another `prefix_index`); `EDITS` grows by 1. `property/hand.rs`: a hand-written database of a collection with search writes the four objects on one line each with lower-case keywords.
- [ ] **Step 2: Extend the property** (`one_case`): after `up` and after `down`, for each table whose schema has `search`: `engine().names(table).check` runs with no error; for one random row, the `Scope::All` condition for a word of the row's first index field gives the row's id. New counters: `cases with search changed`, `cases with an index checked after up`, `cases with an index checked after down`, `cases with search and another change of the table`; the two fixed-seed tests assert each above zero.
- [ ] **Step 3: Write the test of `fills`** in `generate_search.rs`: `fills` is `["notes_notes"]` for `added`, `fields_changed`, `rebuilt_for_another_reason`; `["notes_memos"]` for `renamed_collection`; empty for `new_collection`, `removed`, `dropped_collection`, `field_added_in_place`. In the unit tests of `crates/ferrobase/src/migrate.rs`: `warnings` of a `Migration` with `fills: ["notes_notes"]` holds the line above, and `written_json` has `"fills": ["notes_notes"]`.
- [ ] **Step 4: Run and see them fail.** `BR cargo test -p ferrobase-migrate --test generate_property --test generate_search` and `BR cargo test -p ferrobase migrate::tests`. Expected: a compile error, `no field fills`; after the field exists, the fixed-seed tests fail on the new counters until the strategy reaches them.
- [ ] **Step 5: Write the code.** Run again. Expected: all pass. Run the property in release too and put its time in the report (not asserted): `BR cargo test --release -p ferrobase-migrate --test generate_property`.
- [ ] **Step 6: Checks and commit.** `test(migrate): the generator property test with search; the generator names each fill`.

---

### Task 11: The index follows the rows

**Files:**
- Create: `crates/ferrobase-data/tests/search_index.rs`, `crates/ferrobase-data/tests/support/search_fixture.rs`
- Modify: `crates/ferrobase-data/tests/support/mod.rs` (`ddl`, `pub mod search_fixture`); `crates/ferrobase-migrate/tests/data_support_ddl.rs`

**Interfaces:**
- Consumes: `engine()` (Task 7); `Database::open`, `write`, `with_writer`; `Options::on_commit`; the pragma of Task 3.
- Produces (test support only):

```rust
// tests/support/search_fixture.rs
/// A database in a temporary directory with the tables of `schema` (the `_doc` layout and the search objects for a collection with `search`).
pub fn search_db(schema: Schema, options: Options) -> (tempfile::TempDir, Database);
/// True when the integrity check of the index of `table` passes.
pub fn integrity(database: &Database, table: &str) -> bool;
/// The schema of the tests: `app/notes` (title, body: text; state: text; owner, project: relation) with `search` on title and body,
/// `app/projects`, and `core/users`; `notes.project` is `cascade`, `notes.owner` is `setNull`.
pub fn notes_schema(analyzer: Analyzer) -> Schema;
```

`support::ddl(schema)` writes the `_doc` layout and the statements of `engine().objects(..).create` for a collection with `search`.

- [ ] **Step 1: Extend `data_support_ddl.rs`:** a second test `the_ddl_helper_makes_the_canonical_shape_of_a_collection_with_search` (the schema of the first test with `search` set on `items` for `title` and `note`). Expected failure before the change: differences that name `_doc` and the search objects.
- [ ] **Step 2: Write the property test** `the_index_equals_the_rows_after_every_batch` (proptest, 300 cases, each a list of 1 to 20 steps on `notes_schema(Words)`). A step is one of: a batch through `Database::write` with 1 to 5 ops (insert a note; update `title` or `body`; update only `state`; delete a note; delete a project, which cascades; delete a user, which sets `owner` null); a batch that fails at its last op (an insert of an id that exists); a `with_writer` closure with raw SQL: `INSERT OR REPLACE` of an existing id, `UPDATE "app_notes" SET "id" = ?`, a transaction that the closure rolls back, a `SAVEPOINT` with `ROLLBACK TO`. After each step: `integrity` is true. At the end of a case, for 3 random rows: the `Scope::All` condition for a word of the row's `title` gives the row's id, and a deleted row's word gives no id. Counters for each kind of step and for "an update that changed no index field"; one fixed-seed test asserts each above zero.
- [ ] **Step 3: Write the fixed tests.**
  - `an_update_of_another_field_writes_nothing_to_the_index`: a `with_writer` closure reads `SELECT id, block FROM "_app_notes:fts_data" ORDER BY id` into a `Vec<(i64, Vec<u8>)>` before and after an update of `state` through `Database::write`: the two lists are equal. After an update of `title` they differ (so the read can see a write).
  - `a_commit_holds_only_the_row_changes`: `on_commit` records the commits; an insert of one note gives one commit with one change, of `app/notes` (no change of a shadow table).
  - `the_horizon_does_not_count_the_shadow_tables`: a `with_writer` closure that only runs `engine().names("app_notes").fill` leaves `Database::horizon()` as it was; a closure that inserts a note by raw SQL raises it.
  - `a_transaction_that_did_not_commit_before_a_crash_leaves_the_index_equal`: a second `rusqlite::Connection` on the data file runs `BEGIN IMMEDIATE`, inserts 50 notes, and stays open; the test copies `data.sqlite` and `data.sqlite-wal` into a second directory (the image of a crash), opens the copy with `Database::open`, and asserts `integrity` true and none of the 50 ids present. Then the first connection commits, a second copy is made, and it holds the 50 rows with `integrity` true.
  - `a_duplicate_id_is_a_conflict_in_the_doc_layout`: a second insert of an id through `Database::write` is `WriteError::Conflict`.
- [ ] **Step 4: Run and see them fail.** `BR cargo test -p ferrobase-data --test search_index` and `BR cargo test -p ferrobase-migrate --test data_support_ddl`. Expected: a compile error, `unresolved import support::search_fixture`; then the DDL test fails as Step 1 says.
- [ ] **Step 5: Write the support code.** Run again. Expected: all pass. A failure of the property is a defect of the triggers or of the pragma: fix it at its cause (Task 7 or Task 3) and keep the regression file.
- [ ] **Step 6: Checks and commit.** `test(data): the search index equals its rows after every kind of write`.

---

## Part C: the declaration (PR 3)

### Task 12: `search` in the schema builder

**Files:**
- Create: `client/tests/search-schema.test.ts`, `client/tests/search-schema-types.test.ts`
- Modify: `client/src/schema.ts`

**Interfaces:**
- Consumes: `collection`, `CollectionOptions`, `CollectionDefinition`, `CollectionHandle`, `Handles`, `text` (as they are).
- Produces:

```ts
// client/src/schema.ts
export const MAX_SEARCH_FIELDS = 8
export type Analyzer = 'words' | 'english' | 'trigram'
export interface CompiledSearch { fields: string[]; analyzer: Analyzer; prefixIndex: boolean }
export interface CompiledCollection { fields: ...; indexes: ...; rules: ...; search?: CompiledSearch }   // the key `search` is after `rules`, and absent with no search
declare const textType: unique symbol
declare const searchType: unique symbol
/** `text()` now returns this: a `FieldSpec<string, R, D, 'ordered'>` that the types know as a text field. */
export type TextSpec<R extends boolean, D extends boolean> = FieldSpec<string, R, D, 'ordered'> & { readonly [textType]: true }
/** The names of the `text` fields of `F`. */
export type TextFieldName<F extends FieldMap> = { [K in keyof F & string]: F[K] extends { readonly [textType]: true } ? K : never }[keyof F & string]
export interface SearchOptions<X extends string> { fields: readonly [X, ...X[]]; analyzer?: Analyzer; prefixIndex?: boolean }
export interface CollectionOptions<F extends FieldMap, R = {}, X extends TextFieldName<F> = never> { /* as before */ search?: SearchOptions<X> }
export interface CollectionDefinition<F, H, U, X extends string = never> { /* as before */ readonly [searchType]: X }
export interface CollectionHandle<F, H, N, S, X extends string = never> { /* as before */ readonly [searchType]: X }
/** The search fields of a collection definition or handle; `never` with no search. */
export type SearchFieldsOf<C> = C extends { readonly [searchType]: infer X extends string } ? X : never
export function collection<F extends FieldMap, R = {}, const X extends TextFieldName<F> = never>(options: CollectionOptions<F, R, X>): NoInfer<CollectionDefinition<F, ReadRuleKeys<R>, UnknownRuleKeys<F, R>, X>>
```

`Handles<S>` gives each handle the `X` of its definition. The compiled `search` always has the three keys; `analyzer` is `words` when left out; `prefixIndex` is `true` when left out, and always `false` for `trigram`. `formatVersion` stays 4 in this task (Task 13 changes both sides), so every check stays green: no schema of the repository declares `search` yet.

The builder refuses, in `compile`, after the field rules are compiled, each with `collection "<name>": search: ...` and the field name:
- a key of `search` other than `fields`, `analyzer`, `prefixIndex`;
- `fields` that is not an array, that is empty, or that has more than 8 names;
- a name that is not a declared field; a field whose compiled `type` is not `text`; a name two times;
- a field whose compiled form has `read` ("which has a read rule; a search index cannot hold one");
- an `analyzer` that is not one of the three names; a `prefixIndex` that is not a boolean.

- [ ] **Step 1: Write the run-time tests (`search-schema.test.ts`).** `the_compiled_output_of_search` (the three analyzers; the defaults; `trigram` with `prefixIndex: true` compiles to `false`; the key order of the collection is `fields`, `indexes`, `rules`, `search`; a collection with no `search` has no key); one test for each refusal above, which asserts the collection name and the field name in the message; `the_same_schema_gives_the_same_bytes_two_times`.
- [ ] **Step 2: Write the type tests (`search-schema-types.test.ts`)**, with `expectTypeOf` and `// @ts-expect-error`: a name that is not a field is an error; an `int` field, an `enumOf` field and a `relation` field are errors; `SearchFieldsOf<typeof schema.notes>` is `'title' | 'body'`; `SearchFieldsOf` of a collection with no search is `never`; `InferRow` of a collection does not change with `search`.
- [ ] **Step 3: Run and see them fail.** `cd /Users/nas/code/ferrobase-1d/client && pnpm exec vitest run tests/search-schema.test.ts && pnpm exec tsc --noEmit`. Expected: the compiled output has no `search`; `tsc` reports that `search` is not a key of `CollectionOptions`.
- [ ] **Step 4: Write the code.** Run again, then `pnpm exec vitest run tests/schema.test.ts tests/schema-types.test.ts tests/aggregate-types.test.ts tests/expand-types.test.ts` (the new type parameter must change no existing type). Expected: all pass.
- [ ] **Step 5: Checks and commit.** All checks of the Global Constraints. `feat(client): the search option of a collection in the schema builder`.

---

### Task 13: `search` in the compiled schema on the server; format 5

**Files:**
- Modify: `crates/ferrobase-data/src/schema.rs`, `search.rs`; `crates/ferrobase-data/tests/schema.rs`; `client/src/schema.ts` (`formatVersion: 5`); `crates/ferrobase/core/schema.compiled.json`; each file that holds `"formatVersion": 4` or `formatVersion: 4` (list them with `grep -rln 'formatVersion' /Users/nas/code/ferrobase-1d/crates /Users/nas/code/ferrobase-1d/client/src /Users/nas/code/ferrobase-1d/client/tests /Users/nas/code/ferrobase-1d/example /Users/nas/code/ferrobase-1d/e2e --exclude-dir=node_modules`); `crates/ferrobase/tests/migrate.rs`

**Interfaces:**
- Consumes: the compiled form of Task 12; `SearchIndex`, `Analyzer` (Task 4); `MAX_SEARCH_FIELDS` (Task 6); `Migration::fills` and its line (Task 10).
- Produces:

```rust
// schema.rs
pub const FORMAT_VERSION: u64 = 5;
#[derive(Deserialize)] #[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CompiledSearch { fields: Vec<String>, analyzer: String, prefix_index: bool }
struct CompiledCollection { fields: ..., indexes: ..., rules: ..., #[serde(default, deserialize_with = "present_search")] search: Option<CompiledSearch> }   // "search": null is refused
// search.rs
impl SearchIndex {
    /// The checks of spec section 5.2 against the fields of the collection: the field with the problem (when one has it), and the message.
    pub(crate) fn check(&self, fields: &BTreeMap<String, Field>) -> Result<(), (Option<String>, String)>;
}
```

`check_collection` calls `SearchIndex::check`, so `from_compiled`, `validate` and `merge` all refuse. The messages, as `SchemaError::Invalid` with the collection and the field: `a search index needs at least one field`; `a search index has at most 8 fields`; `a search index names a field that does not exist`; `a search index cannot hold id`; `a search index holds only text fields; this field is of type <type>`; `a search index names the field more than once`; `the search index holds the field "<f>", which has a read rule; a search index cannot hold one`. From `from_compiled`: `unknown analyzer "<name>"; use words, english or trigram`. With `Analyzer::Trigram`, `prefix_index` is read as given and the engine ignores it.

- [ ] **Step 1: Write the schema tests** in `crates/ferrobase-data/tests/schema.rs`: `from_compiled_reads_search` (the three analyzers; `Collection.search` equals the expected `SearchIndex`; a collection with no key has `None`); `format_4_is_refused_and_the_message_names_5`; one test for each refusal, which asserts `collection` and `field` of the error; `search_null_and_an_unknown_key_of_search_are_refused` (`SchemaError::Parse`); `validate_refuses_a_search_index_that_code_set` (a Rust-built `Collection` with a read rule on an index field).
- [ ] **Step 2: Run and see them fail.** `BR cargo test -p ferrobase-data --test schema search`. Expected: `from_compiled_reads_search` fails with `unknown field search`.
- [ ] **Step 3: Write the code;** change `formatVersion` to 5 in `client/src/schema.ts` (the literal and the type), in the core compiled file and in each fixture. `BR cargo test --workspace --no-fail-fast` passes; `crates/ferrobase/tests/core.rs` proves that the core file equals the builder's output.
- [ ] **Step 4: Write the command test** in `crates/ferrobase/tests/migrate.rs`, in the pattern of the tests there: `generate_writes_the_search_index_and_names_its_fill`: an app whose `schema.ts` gains `search: { fields: ['title'] }` on a collection that has a migration; `migrate generate` exits 0, the file holds `CREATE VIRTUAL TABLE "_notes_notes:fts"`, stdout holds `fills the search index of notes_notes: it reads every row of the table`, and with `--json` the document has `"fills": ["notes_notes"]`; `migrate check` then exits 0. And `serve_refuses_a_schema_whose_search_names_a_field_with_a_read_rule`: `migrate check` exits 1 and stderr holds the file `schema.ts`, the collection and the field.
- [ ] **Step 5: Run.** `BR sh -c 'cargo build --release -p ferrobase && cargo test -p ferrobase --test migrate search'`. Expected: `2 passed`.
- [ ] **Step 6: Checks and commit.** All checks, with the client and e2e commands. `feat(data): search in the compiled schema; format version 5`.

---

## Part D: the query (PR 4)

### Task 14: The checked search request and the snapshot of a search

**Files:**
- Create: `crates/ferrobase-data/src/database/search_read.rs`, `crates/ferrobase-data/tests/search_query.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`mod search_read;`, `QueryError::InvalidSearch` and `QueryError::SearchBudget`, their arms in `code`), `search.rs`, `lib.rs`

**Interfaces:**
- Consumes: `read_text`, `SearchError` (Task 6); `engine().condition`, `engine().snippet`, `Scope` (Task 7); `Collection.search` (Task 13); the private items of `database.rs` in the list near the top of this plan; `OrderedSnapshot`, `WindowEnd`, `Extent`, `effective_filter`; `search_fixture` (Task 11); the budget of spec section 8.7 (Task 2, the facts file).
- Produces:

```rust
// ferrobase-data::search
/// One snippet of a `sub`: the wire form.
#[derive(Clone, PartialEq, Deserialize)] #[serde(deny_unknown_fields)]
pub struct SnippetSpec { pub field: String, pub tokens: u32 }
/// The `search` member of a `sub`: the wire form (spec section 8.1). Its `Debug` prints no text.
#[derive(Clone, PartialEq, Deserialize)] #[serde(deny_unknown_fields)]
pub struct SearchSpec {
    pub text: String,
    #[serde(default)] pub prefix: bool,
    #[serde(default, deserialize_with = "present")] pub fields: Option<Vec<String>>,       // an explicit null is refused
    #[serde(default, deserialize_with = "present")] pub snippets: Option<Vec<SnippetSpec>>,
}
/// A search that passed `Collection::checked_search`. Only that function makes one. Its `Debug` prints counts only.
#[derive(Clone, PartialEq)] pub struct CheckedSearch { /* private: query: SearchQuery, snippets: Vec<(String, u8)>, ignored: Vec<String> */ }
impl CheckedSearch {
    pub fn has_term(&self) -> bool; pub fn terms(&self) -> usize; pub fn snippets(&self) -> usize;
    /// The terms and excluded terms that the analyzer ignores (spec 8.2, decision 30): with `Analyzer::Trigram`, each of 1 or
    /// 2 characters (`chars().count()`), in the order of the text; empty for the other analyzers.
    pub fn ignored(&self) -> &[String];
}
impl Collection {
    /// Section 8.1 and 8.2, in this order: `NoIndex`; `TextTooLong`, `Nul`, `TooManyTerms` (`read_text`); `NoFields`, `UnknownField`,
    /// `DuplicateField` for `fields`; `TooManySnippets`, `UnknownField`, `DuplicateField`, `SnippetTokens` for `snippets`.
    pub fn checked_search(&self, name: &CollectionName, spec: &SearchSpec) -> Result<CheckedSearch, SearchError>;
}
/// The budget of one answer of a search (spec section 8.7), in operations of SQLite's progress handler.
pub const MAX_SEARCH_OPS: u64 = 5_000_000;
/// The progress handler runs after each this many operations. An answer reads at most its budget plus this for each
/// statement that runs in it (spec 8.7: SQLite keeps the step count of a statement across runs).
pub const SEARCH_OPS_INTERVAL: u64 = 1_000;
// ferrobase-data::database
QueryError::InvalidSearch(SearchError)       // #[error("invalid search: {0}")]; code "invalid_search"
/// A search passed its budget (spec 8.7). `ops` is the count when the handler stopped it.
QueryError::SearchBudget { budget: u64, ops: u64 }   // #[error("the search reads too many rows; narrow the search")]; code "too_many_rows"
impl Database {   // in database/search_read.rs
    /// The window of a search (spec sections 8.4, 8.5 and 8.7): the rows that `user` may read, that match `filter` and that match `search`,
    /// in the order of `order` then `id`, from the start through the first-term value of the `limit`-th row, ties included. The two
    /// statements together read at most `budget` operations (plus one interval for each statement), else `QueryError::SearchBudget`.
    pub fn search(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, search: &CheckedSearch,
                  order: &[OrderTerm], limit: usize, budget: u64) -> Result<OrderedSnapshot, QueryError>;
}
```

What `Database::search` does:
1. `self.ordered_read(user, collection, filter, order, &Extent::Limit(limit))`: the checks of `query_ordered` (an unknown collection, the filter, the order, `limit` 1 to 1000 as `QueryError::InvalidOrder`).
2. A collection whose `search` is `None`: `QueryError::InvalidSearch(SearchError::NoIndex { .. })`.
3. `!search.has_term()`: one read transaction reads `seq`; the answer is `OrderedSnapshot { rows: vec![], seq, end: WindowEnd::Open }`. No statement names the index.
4. Else, in one read transaction and under one budget (`with_budget`): `seq`; the end value with `end_value` over the base condition AND the `Scope::All` condition; the condition of `effective_filter(filter, order, &end)` AND the `Scope::All` condition; the rows with `search_select`, at most `MAX_SNAPSHOT_ROWS + 1`; more is `QueryError::TooManyRows`. A statement that the handler stops (`SQLITE_INTERRUPT`) gives `QueryError::SearchBudget { budget, ops }`; the read transaction ends as for any error.
5. Each row is projected (`projected`). With snippets, each row then gets the key `_snippets`: `Value::Json` of an object with one key for each asked field whose snippet is not NULL; the value is the list of `split_snippet`.

Private items of `search_read.rs`:

```rust
/// `condition` AND `extra`: the text is `({condition.sql}) AND {extra.text}`, and the values of `extra` come after `condition.params`.
fn with_condition<'a>(condition: &Condition<'a>, extra: SearchSql) -> Condition<'a>;
/// SELECT r."<field>", ..., r."_version"[, <snippet> AS "__s_<field>" ...] FROM {source} WHERE {sql} ORDER BY {order_by}[ LIMIT ?]
/// The values: those of the snippets (they are in the select list, before the source), then `condition.params`, then the limit.
fn search_select(condition: &Condition<'_>, snippets: &[(String, SearchSql)], limit: Option<usize>) -> Result<(String, Vec<Scalar>), QueryError>;
/// The parts of the output of the engine's snippet: plain text at the places 0, 2, 4 and hits at 1, 3, 5. It splits at U+0001 and U+0002.
fn split_snippet(text: &str) -> Vec<String>;
/// Runs `read` with SQLite's progress handler on `conn`: one counter for all statements of `read`, an interval of
/// `SEARCH_OPS_INTERVAL`; the handler stops a statement when the counter passes `budget`. A guard removes the handler
/// when it drops, also on an error or a panic. Gives the result and the operations counted.
fn with_budget<T>(conn: &Connection, budget: u64, read: impl FnOnce(&Connection) -> Result<T, QueryError>) -> (Result<T, QueryError>, u64);
```

The handler counts in steps of `SEARCH_OPS_INTERVAL` (each call adds one interval; the call that takes the count past `budget` stops the statement). The count of a read is not exact (spec 8.7): SQLite keeps the step count of each prepared statement across runs, also of the statements that FTS5 prepares and keeps, so a call can come before one interval of the current read, or no call for a short read. Measured: an id query of 153 steps run 30 times got 0, 1 or 2 calls in each run, also with a new statement or a reset step count each time. So `with_budget` resets no count (a reset of the server's own statements does not make the count exact), and the tests follow one rule: the count at a stop is exact (`budget / SEARCH_OPS_INTERVAL + 1` calls, so `ops == budget + SEARCH_OPS_INTERVAL` for a budget that is a multiple of the interval), and a short read is never asserted to an exact count: its test asserts that it passes under a budget that a longer read of the same search passes. `QueryError::SearchBudget` holds no search text: its message is the fixed text above.

- [ ] **Step 1: Write the fixed tests (`search_query.rs`)**, on `notes_schema(Words)` of Task 11 with a read rule `private = false OR owner = user.id` and a field read rule on `state` (not an index field):
  - `a_search_gives_the_matching_rows_in_the_order_with_the_end_of_the_window`: 5 notes with `fox`, order `id` descending, limit 2: 2 rows, `end` is `Until(<id of the second>)`.
  - `a_row_that_matches_and_that_the_user_cannot_read_is_absent`: Bob's private note with `fox` is in Bob's answer and not in Alice's.
  - `the_answer_holds_only_fields_version_and_snippets`: the key set of each row is a subset of the fields, `_version` and `_snippets`; no row has `_doc`, `_seq` or a key that starts with `__`; a row whose `state` is hidden has no `state`.
  - `too_many_rows_counts_only_the_rows_that_the_user_can_read`: 10 001 notes of Bob (private) and 5 public notes, all with the word `tie` and the same `body`, order `body` ascending, limit 1: Alice gets 5 rows; Bob gets `TooManyRows`. The rows are inserted by one `with_writer` closure.
  - `a_text_with_no_term_gives_no_row`: `-fox`, the empty text and three spaces give no row and `WindowEnd::Open`, for a collection that has rows without `fox`.
  - `a_text_of_punctuation_gives_no_row_and_no_error`: `!!!`, `"`, `-`, `( ) : * ^`.
  - `a_filter_on_a_masked_field_and_a_snippet_bind_their_values_in_order`: the filter `state = 'draft'` (the source is the derived table of `filter_sql`) with a snippet of `body`: the rows are those of the model, and the snippet is of the right row.
  - `a_snippet_is_a_list_of_plain_and_hit_parts`: `body` is `Then the quick brown fox went home`, the text `quick fox`, 16 tokens: `_snippets.body` is `["Then the ", "quick", " brown ", "fox", " went home"]`. With 2 tokens the list holds `…` in a plain part.
  - `a_snippet_of_a_field_that_fields_leaves_out_has_no_hit`, `a_null_field_has_no_snippet_key`, `a_search_with_no_snippets_has_no_snippets_key`, `a_field_value_with_the_mark_characters_gives_text_parts_only` (a `body` with U+0001: every part is a string, and no part holds a mark).
  - `split_snippet` unit tests in the module: `""` gives `[""]`; text with no mark gives one part; a hit at the start gives `["", "hit", ...]`.
  - One test for each `SearchError` of `checked_search`, which asserts `QueryError::InvalidSearch(..).code() == "invalid_search"` where the server sends it; `limit_1001_is_invalid_order`; `a_collection_with_no_search_is_refused`.
  - `debug_of_a_request_holds_no_text`: `format!("{:?}")` of `SearchSpec` and `CheckedSearch` for the text `zebra-secret` does not hold `zebra`.
  - `a_short_trigram_term_is_ignored_and_named`: on `notes_schema(Trigram)` with the note `the fox jumps`: `fox zz` gives the note and `ignored() == ["zz"]`; `fox -ox` gives the note and `ignored() == ["ox"]`; `zz` alone gives no row, no error and `ignored() == ["zz"]`; `fox zzz` gives no row and `ignored()` is empty. On `notes_schema(Words)`, `fox zz` has `ignored()` empty.
  - `the_snapshot_and_seq_are_one_read_transaction`: a writer thread commits notes with `fox` in a loop while the test checks that the rows of each `search` (limit 1000) equal the rows of `query` at the same `seq` that hold `fox` (the method of part 1b); the loop ends on a channel message, not on a time.
  - The other tests of this file call `search` with `MAX_SEARCH_OPS`.
- [ ] **Step 1b: Write the budget tests (spec 8.7).** No test asserts a time; each asserts on the count of operations. The data: 4000 public notes with the word `many` and 20 with the word `few`, inserted by one `with_writer` closure.
  - In `search_query.rs`, `a_search_under_the_budget_passes`: `few`, order `id` descending, limit 50, budget 100 000: 20 rows.
  - `a_search_over_the_budget_is_too_many_rows`: `many`, budget 20 000: `Err(QueryError::SearchBudget { budget: 20_000, ops })` with `20_000 < ops <= 20_000 + SEARCH_OPS_INTERVAL`; `code()` is `too_many_rows`; `to_string()` is `the search reads too many rows; narrow the search` and holds no search text. The same search with `MAX_SEARCH_OPS` passes (50 rows).
  - `a_rule_that_refuses_most_rows_does_not_let_a_search_read_past_the_budget`: 4000 private notes of Bob with `many` and one public note with `many`; Alice searches `many` with budget 20 000: `SearchBudget` with `ops <= 20_000 + SEARCH_OPS_INTERVAL`, although Alice can read one row. (The `IN` form reads every row of the word before the rule tests it.)
  - `a_failed_search_leaves_the_reader_usable`: after `SearchBudget`, a `query` and a `search` under `MAX_SEARCH_OPS` on the same `Database` pass (the guard removed the handler, and the read transaction ended).
  - Unit tests in `search_read.rs` (they see `with_budget` and the statements):
    - `the_budget_counts_the_statement_pair`: with `with_budget(conn, u64::MAX, ..)`, run the end-value statement of `many` alone (its count `e`) and the rows statement alone (its count `r`); assert `e` and `r` are each 20 intervals or more (the margin `min(e, r) / 2` is then 10 intervals or more, more than the carried counts of the few statements of a read, spec 8.7). Then with the budget `b = max(e, r) + (min(e, r) / 2)`: each statement alone passes under `b`, and the pair under `b` (as `search` runs it) gives `SearchBudget`.
    - `the_id_query_is_not_affected`: the `Scope::Ids` statement for 3 ids of `many` notes, under the budget 20 000 (the budget at which the search of `many` stops, `a_search_over_the_budget_is_too_many_rows`): `Ok` with 3 rows. No assertion on its count: the read is 109 operations in the measurement, and the handler can be called 0, 1 or 2 times for it (spec 8.7).
    - `the_handler_is_removed_after_a_read`: after `with_budget` with the budget 1 on a statement that passes it, a long statement on the same connection (a `WITH RECURSIVE` count to 1 000 000) runs to its end.
- [ ] **Step 2: Run and see them fail.** `BR cargo test -p ferrobase-data --test search_query`. Expected: a compile error, `no method named search found for struct Database`.
- [ ] **Step 3: Write the code.** The budget is part of it (spec 8.7). Run again. Expected: all pass, also `BR cargo test -p ferrobase-data --lib search_read`.
- [ ] **Step 4: Checks and commit.** `feat(data): the snapshot of a search under the read rule and a budget, with snippets`.

---

### Task 15: The search of a window and of ids; the match against a model

**Files:**
- Create: `crates/ferrobase-data/tests/search_differential.rs`, `crates/ferrobase-data/tests/support/search_model.rs`
- Modify: `crates/ferrobase-data/src/database/search_read.rs`; `crates/ferrobase-data/tests/search_query.rs`, `tests/support/mod.rs`

**Interfaces:**
- Consumes: Task 14; `Window`, `Database::checked_condition`; fact F25 (Task 1).
- Produces:

```rust
impl Database {   // in database/search_read.rs
    /// The rows of a live search window, in id order: the full query of the change feed. At most `MAX_SNAPSHOT_ROWS`, else `TooManyRows`.
    /// Under `budget` (spec 8.7), as `search`.
    pub fn search_window(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, search: &CheckedSearch,
                         window: &Window, budget: u64) -> Result<Snapshot, QueryError>;
    /// The rows among `ids` that `search_window` with the same arguments gives: the id query of the change feed. No row limit.
    /// All chunks of ids together run under `budget`.
    pub fn search_window_ids(&self, user: &User, collection: &CollectionName, filter: Option<&Expr>, search: &CheckedSearch,
                             window: &Window, ids: &[RowId], budget: u64) -> Result<Snapshot, QueryError>;
}
// tests/support/search_model.rs
/// True when the row matches the query, by the rules of spec section 8.2, for text whose words are letters `a` to `f` with single spaces.
pub fn matches(fields: &BTreeMap<String, Option<String>>, index: &SearchIndex, query: &SearchQuery) -> bool;
```

Both run their statements inside `with_budget` (Task 14) and give `QueryError::SearchBudget` when they pass it. `search_window` uses `self.checked_condition(user, collection, filter, Some(window))` AND the `Scope::All` condition. `search_window_ids` uses the same condition AND the `Scope::Ids` condition AND `r."id" IN (?, ...)`, in chunks of `ID_CHUNK`, all in one read transaction, with the ids sorted and distinct. Both give the snippets as `search` does. With `!search.has_term()` both give no row and the current `seq`.

The model: for `Words` and `English`, the tokens of a field are its text cut at spaces; a term of several words matches a field when its words are side by side in that order in the field; a prefix term matches when its last word is a prefix of the token at that place. For `Trigram`, a term matches a field when the field's text holds the term's text. A row matches when each term matches one of the searched fields and no excluded term matches a searched field. A NULL field matches nothing.

- [ ] **Step 1: Write the differential test** `both_forms_equal_the_model` (proptest, 500 cases for `Words`, 500 for `Trigram`): 0 to 40 rows whose `title` and `body` are 0 to 6 words of the letters `a` to `f` (1 to 4 letters for `Words`; 3 to 5 for `Trigram`), or null; a query made from the same words: 1 to 3 terms (one of them a phrase of 2 words with probability 1/4), 0 to 2 excluded terms, a prefix flag, `fields` (none, `[title]`, `[body]`, both). For `Trigram` each term has 3 or more characters. Assert: the ids of `search` (order `id` ascending, limit 1000, a user who reads all rows) equal the ids that the model keeps; for a random subset of the ids, the ids of `search_window_ids` (the window of that answer) equal the model's ids in the subset; the ids of `search_window` equal the first list. Counters: cases with a phrase, with an excluded term, with a prefix term, with `fields`, with a null field, with no match, with a match; one fixed-seed test asserts each above zero.
- [ ] **Step 2: Write the fixed tests of each analyzer** in `search_query.rs` (Review Focus 5), through `Database::search`:
  - `words`: `unicode` finds a row with `Ünïcödé`; `STRASSE` does not find `Straße`; `fox` does not find `foxes`; `東京` does not find `東京都に住んでいます`; `مرحبا` finds a row with `مرحبا بالعالم`; `שלום` finds `שלום עולם`; a text of one emoji gives no row and no error.
  - `english`: `fox` finds `foxes`; `running` finds `run`.
  - `trigram`: `東京都` finds `東京都に住んでいます`; `ox ju` finds `fox jumps`; with `prefix: true` the MATCH text has no `*` and the result equals `prefix: false`; a term of 2 characters alone, beside a longer term, and as an excluded term: each assertion is the sentence of fact F25.
- [ ] **Step 3: Write the window tests** in `search_query.rs` (the differential test and these use `MAX_SEARCH_OPS`, except where stated): `a_live_window_over_the_budget_is_too_many_rows`: on the data of Task 14's budget tests, `search_window` for `many` with budget 20 000 gives `SearchBudget` with `ops <= 20_000 + SEARCH_OPS_INTERVAL`, and `search_window_ids` for 3 of those ids with the same budget 20 000 gives the 3 rows (not with the budget `SEARCH_OPS_INTERVAL`: a count carried from earlier runs can stop a short read, spec 8.7); `the_id_query_keeps_the_window`: a row that matches and whose first-term value is after the end of the window is absent from `search_window_ids`; a row inside is present; `an_id_that_does_not_exist_or_that_the_user_cannot_read_gives_no_row`; `the_id_query_gives_the_snippets`.
- [ ] **Step 4: Run and see them fail.** `BR cargo test -p ferrobase-data --test search_differential --test search_query`. Expected: a compile error, `no method named search_window_ids`.
- [ ] **Step 5: Write the code.** Run again. Expected: all pass. A difference between a form and the model is a defect of the code or of the reading of the text, never of the test's tolerance: there is none.
- [ ] **Step 6: Checks and commit.** `feat(data): the search of a live window and of changed ids, proved against a model`.

---

### Task 16: The rules proof

**Files:**
- Create: `crates/ferrobase-data/tests/search_rules.rs`

**Interfaces:**
- Consumes: `Database::search`, `search_window_ids` (Tasks 14 and 15); `Database::query`; `matches` (Task 15); `search_fixture` (Task 11).
- Produces: the bullet "Rules" of section 16: the security proof. No production code.

- [ ] **Step 1: Write the property test** `a_search_gives_exactly_the_readable_rows_that_match` (proptest, 500 cases). A case has: a schema `app/notes` (title, body: text, in the index; state, secret: text; private: bool; owner, project: relation) and `app/members` (project, user); a random read rule from a small set (`private = false`, `owner = user.id`, `user.role = 'admin'`, `exists(members where project = notes.project and user = user.id)`, and `or` / `and` / `not` of two of them); random field read rules on `state` and `secret` (none, `owner = user.id`, `user.role = 'admin'`); 3 users with roles; 0 to 30 notes and 0 to 10 members rows with words of `a` to `f`; a search (as in Task 15) with snippets with probability 1/2; a filter with probability 1/2 (`state = <word>`, `secret = <word>`, `private = true`). Each call has the budget `MAX_SEARCH_OPS`; a `SearchBudget` error fails the case (30 rows cannot reach it). For each user, assert:
  1. The rows of `search` (order `id` ascending, limit 1000), with the key `_snippets` removed, equal the rows of `Database::query(user, collection, filter)` that the model keeps: the same ids and the same projected rows.
  2. For a random subset of all ids of the table, the rows of `search_window_ids` equal the same rows restricted to the subset.
  3. No row has a key other than a field of the collection, `_version` and `_snippets`; `_snippets` has only keys of index fields.
  4. A filter that `Database::query` refuses (`HiddenField`) is refused by `search` with the same error.
  Counters: cases where a row matches and the rule hides it; cases where a field is hidden in a row of the answer; cases with `exists`; cases with a filter on a field with a read rule; cases with snippets. One fixed-seed test asserts each above zero.
- [ ] **Step 2: Run.** `BR cargo test -p ferrobase-data --test search_rules`. Expected: `2 passed`. This task has no failing-first step: it proves code that exists. To show that the test can fail, the report holds the output of one run with the read rule removed from the statement in a local, uncommitted edit (the property must fail on assertion 1); then the edit is reverted (`git -C /Users/nas/code/ferrobase-1d diff --stat` is empty before the commit).
- [ ] **Step 3: Checks and commit.** `test(data): a search gives no row and no field outside the read rules`.

---

### Task 17: Protocol 6 and a search subscription on the server

**Files:**
- Create: `crates/ferrobase-sync/tests/search.rs`
- Modify: `crates/ferrobase-sync/src/protocol.rs`, `server.rs`, `limits.rs`, `test_support.rs`; `crates/ferrobase-data/src/database.rs` (`ResumeRefusal::Search`); `crates/ferrobase-sync/tests/envelope.rs`, `limits.rs` (the version range, the new limit); `client/src/protocol.ts`; `client/tests/protocol.test.ts`, `fake-socket.ts`

**Interfaces:**
- Consumes: `SearchSpec`, `CheckedSearch`, `Collection::checked_search`, `Database::search`, `search_window`, `search_window_ids`, `QueryError::InvalidSearch` (Tasks 14 and 15); `Tracking::Queried`, `follow`, `diff`, `fingerprint`, `PendingSub`, `answer_sub`, `finish_sub` (as they are).
- Produces:

```rust
// ferrobase-sync::protocol
pub const PROTOCOL_VERSION: u32 = 6;
pub const MIN_PROTOCOL_VERSION: u32 = 6;
ClientMessage::Sub { /* as before */ #[serde(default, deserialize_with = "present")] search: Option<SearchSpec> }
// ferrobase-sync::limits
pub const MAX_SEARCH_SUBSCRIPTIONS: usize = 8;
pub struct Limits { /* as before */ pub search_subscriptions: usize, pub search_ops: u64 }   // Defaults: MAX_SEARCH_SUBSCRIPTIONS, MAX_SEARCH_OPS
// ferrobase-sync::protocol: the limit that a `too_many_rows` of a search budget names (spec 8.7); serialized "search"
Limit::Search
// ferrobase-sync::server (private)
struct SubRequest { /* as before */ search: Option<SearchSpec> }
struct Subscription { /* as before */ search: Option<CheckedSearch> }      // Some: tracking is always `Queried`, `window` is always Some
struct SubQuery { /* as before */ search: Option<CheckedSearch> }
struct Query<'a> { /* as before */ search: Option<&'a CheckedSearch> }
// ferrobase-data::database
ResumeRefusal::Search          // reason "search"
```

```ts
// client/src/protocol.ts
export const PROTOCOL_VERSION = 6
export interface SnippetSpec { field: string; tokens: number }
export interface SearchSpec { text: string; prefix?: boolean; fields?: string[]; snippets?: SnippetSpec[] }
// ClientMessage 'sub' gains `search?: SearchSpec`; ServerErrorCode gains 'invalid_search'; the 'snapshot' message gains `ignored?: string[]`;
// the `limit` of an 'error' gains 'search'
```

The rules of `Connection::subscribe` for a `sub` with `search`, after the collection is found and before the filter is read, in this order:
1. `keys`: `invalid_search`, "a sub with search has no keys". `expand`: "a sub with search has no expand". `until`: "a sub with search has no until". No `orderBy` or no `limit`: "a sub with search needs orderBy and limit". (`SearchError::Shape`, through `QueryError::InvalidSearch`, so one path makes the frame.)
2. The live subscriptions of the session with `search` are `limits.search_subscriptions` already: `too_many_subscriptions`, "a connection holds at most 8 subscriptions with search; send unsub for one first".
3. `definition.checked_search(&collection, &spec)`: an error is `invalid_search` with the id.
4. `since` is ignored: `resume_from` is `None`, and the span field `no_delta` is `ResumeRefusal::Search.reason()` when the `sub` had `since`.

`answer_sub` with a search calls `database.search(user, collection, filter, &search, &terms, limit, limits.search_ops)` and gives `Answer::Snapshot` with `window: Some(Window { order: terms, end })`. The `snapshot` frame of a search gets the member `ignored` (a list of strings, `#[serde(skip_serializing_if = "Vec::is_empty")]`) from `CheckedSearch::ignored` (spec 8.2, decision 30); a `snapshot` of a `sub` with no search never has it. `finish_sub` uses `Tracking::Queried` when the collection is dependent or the `sub` has a search (`sent` from the rows with `fingerprint`, which covers `_snippets` because it is a key of the row); the limit `queried_rows` applies. In `follow`, a `Query` with a search calls `search_window` for `Requery::Full` and `search_window_ids` for `Requery::Ids`, each with `limits.search_ops`. `requery_for` does not change. `QueryError::SearchBudget` becomes the frame `error` with `too_many_rows`, the message of the error, the sub's id and `"limit": "search"` (`query_limit` gives `Limit::Search` for it, at a `sub` and in `follow`); in `follow` it ends the subscription, as `too_many_rows` does today. The span of a `sub` gets `search = true`, `terms` and `snippets` (numbers), never the text.

- [ ] **Step 1: Write the protocol tests (`tests/search.rs`),** on a schema with `notes` (`title`, `body`: text, with search on both; `archived`, `private`: bool; `rank`: int; `owner`, `project`: relation; the read rule `private = false OR owner = user.id`), `plain` (no search) and a dependent collection `tasks` (search on `title`; the read rule has `exists` on `members`). A helper `Client::sub_search(id, address, where, search, order_by, limit)` in `test_support.rs`. Each test waits on frames.
  - `the_json_of_the_spec_parses_and_the_snapshot_has_snippets`: the `sub` of section 8.1 gets a `snapshot` whose rows have `_snippets.body` as a list, and `until`.
  - `a_hello_with_protocol_5_is_refused_with_min_6_and_max_6`; `ready_names_protocol_6`.
  - One test for each cause of `invalid_search` of section 15: a collection with no index; `keys`; `expand`; `until`; no `orderBy`; no `limit`; a text of 257 bytes; a NUL; 17 pieces; a name of `fields` that is not in the index; a name two times; `fields: []`; 3 snippets; a snippet of a field that is not in the index; `tokens` 0 and 65. Each asserts the code, the id, and that the message does not hold the search text.
  - `an_unknown_key_of_search_and_a_null_are_invalid_message`: `{"text":"a","rank":true}`, `"search": null`, `"fields": null`.
  - `limit_1001_is_invalid_order`; `a_bad_filter_beside_a_search_is_invalid_expression`.
  - `the_ninth_search_is_too_many_subscriptions_and_unsub_frees_a_place`; `a_search_counts_in_max_subscriptions`.
  - `a_row_enters_when_its_text_starts_to_match_and_leaves_when_it_stops`: Bob renames a public note to hold `fox`: Alice's search gets `insert`; he renames it back: `delete` with the id. Each is awaited as a `change` frame at the write's `seq`.
  - `a_change_of_a_filter_field_and_of_a_rule_field_moves_the_row`: `archived` (the filter) and `private` (the rule).
  - `a_change_of_the_text_gives_an_update_with_the_new_snippet`; `a_change_of_a_field_that_the_user_cannot_see_gives_no_frame` (the test waits for the `commit` of the write, then `ping` and `pong`, and asserts no `change` came).
  - `a_row_that_moves_across_the_end_of_the_window_leaves_and_enters`.
  - `a_delete_and_a_cascade_remove_the_row`; `a_delete_frame_names_only_an_id_that_the_server_sent` (a delete of a private note of Bob gives Alice no frame).
  - `a_search_on_a_dependent_collection_follows_a_change_of_its_dependency`: a `members` row is added: the tasks of that project that match enter.
  - `a_snapshot_names_the_ignored_short_trigram_terms`: on a collection with a `trigram` index, `fox -ox zz` gets a `snapshot` with `"ignored":["ox","zz"]`; `fox` gets a `snapshot` with no key `ignored`; a `words` index with `fox zz` has no key `ignored`.
  - `a_text_with_no_term_gets_an_empty_snapshot_and_stays_empty`: `-fox`: the snapshot has no row; a later insert of a matching note gives the `commit` and no `change`.
  - `a_sub_with_search_and_since_on_a_resumed_connection_gets_a_snapshot`.
  - `too_many_rows_ends_a_live_search`: `Limits::queried_rows` 3 through `HubConfig`: the 4th row that enters gives `error` with `too_many_rows` and the id.
  - `a_search_over_its_budget_is_too_many_rows_with_limit_search`: `Limits::search_ops` 20 000 through `HubConfig`, 4000 public notes with `many` and 20 with `few`: the `sub` for `many` gets `error` with `too_many_rows`, the id, `"limit":"search"` and the message `the search reads too many rows; narrow the search` (no search text); the `sub` for `few` gets a `snapshot`.
  - `a_live_search_that_passes_its_budget_ends_with_the_error`: on the dependent collection `tasks`, `Limits::search_ops` 20 000. Alice's search for `many` starts with 20 such tasks (a `snapshot`). Then 40 write batches of 100 tasks with `many` each, in a project of which Alice is not a member: each batch's id query stays under the budget (20 to 83 operations for each id, measured on the bundled SQLite: 2 024 for 100 ids with the rule tested before the match, 8 330 with the match first, counted at the interval 1000 as 2 000 and 5 000; so the premise holds for batches of up to about 240 ids, and the carried counts of spec 8.7 add a few intervals only), and each `commit` comes with no `change`. Then a `members` row makes Alice a member: the full query reads the 4020 rows of the word and passes the budget (measured: 164 821 operations): the next frame for the sub is `error` with `too_many_rows` and `"limit":"search"`, and a later write gives no `change` for it (the test waits for that write's `commit`, then `ping` and `pong`).
- [ ] **Step 2: Write the client protocol tests** in `client/tests/protocol.test.ts`: `PROTOCOL_VERSION` is 6; a `snapshot` whose row has `_snippets` parses and keeps it; a `snapshot` with `ignored` parses and keeps it; an `error` with `invalid_search` parses; an `error` with `too_many_rows` and `"limit":"search"` parses and keeps the limit.
- [ ] **Step 3: Run and see them fail.** `BR cargo test -p ferrobase-sync --test search`. Expected: the first test fails with `invalid_message` (the unknown key `search`).
- [ ] **Step 4: Write the code.** Update `envelope.rs` and `limits.rs` for the version range and the new fields of `Limits`. Run again. Expected: all pass.
- [ ] **Step 5: Checks and commit.** All checks, with the client and e2e commands (every client test and browser test now runs on protocol 6). `feat(sync): protocol 6 with a live search subscription`.

---

### Task 18: The feed property test of search subscriptions

**Files:**
- Create: `crates/ferrobase-sync/tests/search_property.rs`
- Modify: `crates/ferrobase-sync/src/test_support.rs`

**Interfaces:**
- Consumes: everything of Task 17; `Held`, `Client::apply_until_commit`, `TestServer::write_as`, `window_rows_of` (as they are).
- Produces (test support): `TestServer::search_window_rows_of(&self, user: &User, address: &str, filter: &Value, search: &Value, order: &Value, end: Option<&Value>) -> Result<BTreeMap<String, Value>, QueryError>`, which calls `Database::search_window` with the window that the client holds (`Held::window_end`) and the budget `MAX_SEARCH_OPS`. The bullet "Feed" of section 16. The server of the property test keeps the default `Limits::search_ops` (`MAX_SEARCH_OPS`): with at most a few hundred rows no search reaches it, and an `error` frame with `"limit":"search"` fails the case.

- [ ] **Step 1: Write the property test** `after_every_commit_a_search_holds_the_rows_of_a_new_query` (proptest, 200 cases). A case: the schema of Task 17; 3 users; 1 to 4 subscriptions with `search` by random users (a random text of words `a` to `f`, a prefix flag, `fields`, snippets with probability 1/3, a filter with probability 1/2, an order on `id` or on `rank` with a limit of 1 to 5, on `notes` or on the dependent `tasks`); then 1 to 15 batches by random users: an insert, an update of an index field, of the filter field, of the rule field, of `rank`; a delete; a delete of a project (a cascade); an insert or a delete of a `members` row; and, between batches, with probability 1/8, a disconnect and a reconnect with `resume` and `since`. After each batch the model client applies frames until the `commit` of the batch's `seq` (`apply_until_commit`); then, for each subscription, its rows equal `search_window_rows_of` for its user, also the `_snippets` of each row. The test counts the `insert`, `update` and `delete` frames, the snapshots after a reconnect, the moves across the end of a window and the full queries (a dependency change), and one fixed-seed test asserts each count above zero.
- [ ] **Step 2: Run.** `BR cargo test -p ferrobase-sync --test search_property`, and `BR cargo test --release -p ferrobase-sync --test search_property` with its time in the report (not asserted). Expected: `2 passed`. A failure is a defect of the code under test: fix it at its cause and keep the regression file. No wait in the test is a time.
- [ ] **Step 3: Checks and commit.** `test(sync): a property test of live search subscriptions over random histories`.

---

## Part E: the client and the app (PR 5)

### Task 19: `search` in the client connection

**Files:**
- Create: `client/tests/search-connection.test.ts`
- Modify: `client/src/connection.ts`

**Interfaces:**
- Consumes: `SearchSpec`, `PROTOCOL_VERSION` 6 (Task 17); `Connection.subscribe`, `SubscriptionHandlers`, the paced send queue and the re-send after `ready` (as they are).
- Produces:

```ts
// client/src/connection.ts
export interface SubscriptionQuery { where: Expr | null; orderBy?: OrderTerm[]; limit?: number; expand?: string[]; search?: SearchSpec }
```

A subscription whose query has `search`:
- `connection.subscribe` throws `FerrobaseError('invalid_search', ...)` at once when the query has no `orderBy`, no `limit`, or has `expand`.
- Every `sub` frame of it, the first and each one after a `ready`, is `{ t: 'sub', id, collection, where, search, orderBy, limit }`. It never has `since` and never has `until`: the connection keeps the `limit` (for any other ordered subscription it sends the `until` of the first snapshot in place of the `limit`).
- The answer is always a `snapshot`: `onSnapshot` gets the rows in full, also after a reconnect. `onDelta` is never called.
- A `rate_limited` error with the id sends the `sub` again after `RATE_RETRY_MS`, as for any `sub`.

- [ ] **Step 1: Write the tests (fake socket).** `the_first_sub_of_a_search_has_search_order_and_limit`; `after_a_resumed_ready_the_sub_of_a_search_has_no_since_and_no_until_and_keeps_its_limit` (the first snapshot had `until`); `in_the_same_test_a_plain_ordered_subscription_sends_until` (so the difference is proved in one socket log); `a_snapshot_after_a_reconnect_goes_to_on_snapshot`; `a_search_with_no_order_or_no_limit_or_with_expand_throws_invalid_search`; `an_invalid_search_error_goes_to_on_error_and_the_sub_is_not_sent_again`.
- [ ] **Step 2: Run and see them fail.** `cd /Users/nas/code/ferrobase-1d/client && pnpm exec vitest run tests/search-connection.test.ts`. Expected: the first test fails: the frame has no `search`.
- [ ] **Step 3: Write the code.** Run again, then `pnpm exec vitest run tests/connection.test.ts tests/reconnect.test.ts tests/ordered.test.ts` (no change of a result). Expected: all pass.
- [ ] **Step 4: Checks and commit.** `feat(client): a subscription with a search in the connection`.

---

### Task 20: `ferrobaseSearch`

**Files:**
- Create: `client/src/search.ts`, `client/tests/search.test.ts`, `client/tests/search-types.test.ts`, `client/tests/search-server.test.ts`, `example/packages/notes/migrations/0004_search.sql` (generated)
- Modify: `client/src/index.ts`; `example/packages/notes/schema.ts`; `crates/ferrobase/tests/migration_pins.rs` if it pins the example's migration files

**Interfaces:**
- Consumes: `SubscriptionQuery.search` (Task 19); `SearchFieldsOf` (Task 12); `compileFilter`, `RowRefs`, `RuleExpr`; `FerrobaseRow` (`collection.ts`); the answer of N4 (Task 5); the fixture `crates/ferrobase-data/tests/fixtures/search-texts.json` (Task 6); the facts of `aggregate.ts` (one transaction for a replacement, `markReady`, `fail`, `reportError`).
- Produces:

```ts
// client/src/search.ts; index.ts exports each item
export const MAX_SEARCH_TEXT_BYTES = 256
export const MAX_SNIPPETS = 2
export const MAX_SNIPPET_TOKENS = 64
export const DEFAULT_SEARCH_LIMIT = 50
/** True when the text has a term (spec section 8.2): a piece that is not an excluded term. The server reads the text the same way. */
export function hasTerm(text: string): boolean
export interface SearchUtils extends UtilsRecord {
    search: (text: string) => Promise<void>
    /** The terms that the server ignored in the text of the rows in the store (the snapshot's `ignored`, spec 8.2); empty when none. */
    ignored: () => readonly string[]
}
export type SearchRow<C extends CollectionHandle, S extends string = never> = FerrobaseRow<C> & { readonly _snippets?: { readonly [K in S]?: readonly string[] } }
/** `id` and each field that is not a json field. The server checks the rest of the order (`invalid_order`). */
export type SearchOrderField<C extends CollectionHandle> = 'id' | { [K in Extract<keyof FieldsOf<C>, string>]: KindOf<FieldsOf<C>[K]> extends 'json' ? never : K }[Extract<keyof FieldsOf<C>, string>]
export interface SearchOrderTerm<C extends CollectionHandle> { field: SearchOrderField<C>; direction: 'asc' | 'desc'; nulls?: 'first' | 'last' }
export interface FerrobaseSearchOptions<C extends CollectionHandle, S extends SearchFieldsOf<C> = never> {
    connection: Connection
    package?: string
    /** A handle whose collection declares `search`; any other handle is a type error. */
    collection: C & ([SearchFieldsOf<C>] extends [never] ? { readonly 'the collection declares no search': never } : unknown)
    text: string
    prefix?: boolean
    fields?: readonly [SearchFieldsOf<C>, ...SearchFieldsOf<C>[]]
    where?: (row: RowRefs<C>) => RuleExpr
    orderBy?: readonly SearchOrderTerm<C>[]        // default [{ field: 'id', direction: 'desc' }]
    limit?: number                                  // default DEFAULT_SEARCH_LIMIT
    snippets?: readonly { readonly field: S; readonly tokens: number }[]
}
export function ferrobaseSearch<C extends CollectionHandle, const S extends SearchFieldsOf<C> = never>(
    options: FerrobaseSearchOptions<C, S>
): CollectionConfig<SearchRow<C, S>, string> & { utils: SearchUtils }
```

A term with no `nulls` is sent with `nulls: 'last'`.

Behaviour (the form of `utils` follows the answer of N4):
- The collection is `syncMode: 'eager'`, read-only (no `onInsert`, `onUpdate`, `onDelete`), `getKey: (row) => row.id`, `rowUpdateMode: 'full'`.
- Before anything is sent, `ferrobaseSearch` and `utils.search` throw `FerrobaseError('invalid_search', ...)` for: a text of more than 256 bytes of UTF-8 (`TextEncoder`); a NUL; an empty `fields`; a name of `fields` or `snippets` that is not in `collection.compiled.search.fields`, or two times; more than 2 snippets; `tokens` outside 1 to 64 or not an integer; `limit` outside 1 to 1000. The message never holds the text.
- A text with `!hasTerm(text)` sends no `sub`: the collection is empty. As the first text, `markReady()` is called at once.
- `utils.search(text)`: with a term, the adapter calls `connection.subscribe` for the new text; when its `onSnapshot` comes, it replaces the rows in ONE transaction (delete the keys that the new rows lack, insert the new ones, update the changed ones), then ends the old subscription (`unsub`). Without a term, it ends the old subscription and removes the rows in one transaction. The promise resolves when the rows of the newest text are in the store; a call that a later call replaced resolves at that same time. A refusal of the new `sub` rejects the promise; the rows and the old subscription stay.
- `change` frames of the current subscription are applied as they come. Frames of a subscription that is no longer current are dropped.
- After a reconnect, the connection sends the `sub` again, and the snapshot replaces the rows in one transaction.
- Errors follow `ferrobaseAggregate`: a refusal of the first `sub` is `fail(error)` (status `error`); an error after the first ready is `reportError(error)`, and the rows stay.
- `too_many_rows` with `"limit": "search"` (spec 8.7) is a `FerrobaseError` with that code and the server's message ("narrow the search"), on the same paths: the status `error` for the first `sub`, a rejected `utils.search` promise (the rows of the old text stay), `health.failureReason` for a live search that the server ends. The adapter does not send the `sub` again and does not split it: only another text can cure it.
- `cleanup` ends the subscription.

- [ ] **Step 1: Write the unit tests (`search.test.ts`, fake socket).**
  - `has_term_agrees_with_the_fixture`: for each row of `search-texts.json` that has `hasTerm`, `hasTerm(text)` equals it.
  - `the_first_sub_carries_the_options_and_the_defaults`: the frame has `search: { text, prefix, fields, snippets }`, `orderBy: [{ field: 'id', direction: 'desc', nulls: 'last' }]`, `limit: 50`, and `where` from `compileFilter`.
  - `the_rows_of_the_snapshot_are_the_rows_and_changes_apply`.
  - `utils_search_replaces_the_rows_in_one_transaction_and_then_unsubscribes_the_old_text`: a `subscribeChanges` listener records each batch and `collection.size` in it: between the two texts there is exactly one batch, the size is never 0, and the socket log has the new `sub` before the `unsub` of the old id.
  - `a_second_call_before_the_first_answer_wins`: the rows of the first new text never show; both promises resolve after the snapshot of the second text; the first new subscription is unsubscribed.
  - `utils_ignored_gives_the_ignored_terms_of_the_shown_rows`: a fake `snapshot` with `"ignored":["zz"]` makes `utils.ignored()` give `['zz']` when its rows are in the store; the next snapshot with no `ignored` makes it `[]`.
  - `a_text_with_no_term_sends_no_sub`: as the first text (the socket log has no `sub`, the status is `ready`, the size is 0) and through `utils.search` (the log gets an `unsub` and no `sub`).
  - `a_refused_new_text_rejects_and_keeps_the_rows`; `a_refused_first_sub_is_the_status_error`; `an_error_after_ready_goes_to_health_and_the_rows_stay`.
  - `a_search_over_the_budget_rejects_with_too_many_rows_and_is_not_sent_again`: a fake `error` with `too_many_rows` and `"limit":"search"` for the `sub` of `utils.search('many')` rejects the promise with a `FerrobaseError` whose code is `too_many_rows` and whose message is the server's; the rows of the old text stay; the socket log has no second `sub` for that text.
  - `the_checks_throw_invalid_search_before_a_frame_is_sent`: one case for each check; the message does not hold the text.
  - `a_write_throws`: `insert`, `update` and `delete` on the collection throw (fact A-b of the aggregates plan).
  - `a_reconnect_snapshot_replaces_the_rows_by_a_diff`.
- [ ] **Step 2: Write the type tests (`search-types.test.ts`).** `ferrobaseSearch` with a handle of a collection with no search is an error; `fields: ['owner']` (not a search field) is an error; `snippets: [{ field: 'title', tokens: 8 }]` gives a row whose `_snippets` is `{ readonly title?: readonly string[] } | undefined`; with no snippets, `_snippets` has no key; `orderBy` with a json field is an error; `utils.search` is `(text: string) => Promise<void>`; the row has the fields of `FerrobaseRow<C>` (a field with a read rule is optional).
- [ ] **Step 3: Declare `search` in the example and write the real-server tests (`search-server.test.ts`).** The real-server tests run on a copy of the example app (`client/tests/global-setup.ts`). Add `search: { fields: ['title'] }` to `notes` in `/Users/nas/code/ferrobase-1d/example/packages/notes/schema.ts`. Generate the migration on the Linux machine: `BR sh -c 'cargo build --release -p ferrobase && ./target/release/ferrobase migrate generate --app example --package notes --name search && cat example/packages/notes/migrations/0004_search.sql'` (the stdout names the fill of `notes_notes`). The run copies the worktree to the Linux machine and copies nothing back: write the printed text to `/Users/nas/code/ferrobase-1d/example/packages/notes/migrations/0004_search.sql` with the Write tool. Then `BR sh -c 'cargo build --release -p ferrobase && ./target/release/ferrobase migrate check --app example'` exits 0. The tests, with `startServer` of `client/tests/server.ts`, are the bullet "Client" of section 16. `a_search_collection_shows_the_hits`; `a_row_enters_and_leaves_when_another_connection_edits_its_title` (each state is awaited with `untilChanged`); `utils_search_shows_no_empty_state_between_two_texts` (every state of the collection is recorded); `a_reconnect_keeps_the_rows_and_then_equals_a_new_snapshot` (the test closes the socket from the server side, as `reconnect.test.ts` does); `a_snippet_is_a_list_of_parts`; `a_text_with_no_term_sends_no_sub` (the socket log of the test's gate shows none); `a_private_note_of_another_user_with_the_word_is_not_in_the_collection`.
- [ ] **Step 4: Run and see them fail.** `cd /Users/nas/code/ferrobase-1d/client && pnpm exec vitest run tests/search.test.ts`. Expected: `Cannot find module '../src/search.ts'`.
- [ ] **Step 5: Write the code.** Run: `cd /Users/nas/code/ferrobase-1d/client && pnpm exec vitest run tests/search.test.ts tests/search-types.test.ts && pnpm exec tsc --noEmit`; then `BR sh -c 'cargo build --release -p ferrobase && cd client && pnpm exec vitest run'`. Expected: all pass.
- [ ] **Step 6: Checks and commit.** `feat(client): a live search as a read-only collection`.

---

### Task 21: `ferrobase data reindex`

**Files:**
- Create: `crates/ferrobase/tests/data_reindex.rs`
- Modify: `crates/ferrobase-data/src/search.rs`, `lib.rs`; `crates/ferrobase/src/data_command.rs`, `main.rs`

**Interfaces:**
- Consumes: `engine().names(table)` (`index`, `fill`, `check`); `WRITER_PRAGMAS`; `lock_data_dir`, `database_file`, `Outcome` (as `new_id` uses them).
- Produces:

```rust
// ferrobase-data::search
/// The tables of the database that have a search index (the virtual table of `engine().names(table).index` exists), in name order.
pub fn indexed_tables(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<String>>;
/// Makes the index of each table again from its rows, in one `IMMEDIATE` transaction.
pub fn rebuild_indexes(conn: &mut rusqlite::Connection, tables: &[String]) -> rusqlite::Result<()>;
/// False when the index of `table` differs from its rows (SQLite's `SQLITE_CORRUPT_VTAB` from the check statement).
pub fn index_is_intact(conn: &rusqlite::Connection, table: &str) -> rusqlite::Result<bool>;
// crates/ferrobase::data_command
pub fn reindex(data: &Path, collection: Option<&str>, check: bool, json: bool) -> anyhow::Result<Outcome>;
// main.rs: DataCommand::Reindex { #[arg(long)] data: PathBuf, #[arg(long)] collection: Option<String>, #[arg(long)] check: bool, #[arg(long)] json: bool }
```

`indexed_tables` reads the names with a bound value: `SELECT name FROM sqlite_schema WHERE type = 'table' AND name = ?1` for the index name of each table of `SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'table'` whose name does not start with `_` or `sqlite_`.

The command takes the data-directory lock and opens the file read-write, with `WRITER_PRAGMAS`. `--collection <address>` is parsed with `CollectionName::parse`; its table must be in `indexed_tables`, else exit 1 with `the collection <address> has no search index`. Without `--check`: `rebuild_indexes`; stdout has one line `reindexed <table>` for each; exit 0. With `--check`: nothing is written; stdout has `ok <table>` or `differs <table>`; exit 1 when one differs. `--json`: one document `{"status": "reindexed" | "ok" | "differs", "indexes": [{"table": "...", "status": "..."}]}`. A database with no index: exit 0 and no line (`"indexes": []`).

- [ ] **Step 1: Write the tests (`data_reindex.rs`),** in the pattern of `crates/ferrobase/tests/data_new_id.rs`: a helper `data_dir_with_search()` opens `ferrobase_data::Database` on a temporary directory with a schema from `Schema::from_compiled` (package `notes`: `notes` with `title: text` and `search` on `title`; `authors` with `name: text` and no search), runs `ferrobase_migrate::create_statements` for each table in one `with_writer` closure, writes 20 notes with `Database::write`, and drops the database.
  - `check_passes_on_a_good_index`: exit 0, `ok notes_notes`.
  - `check_exits_1_after_a_trigger_is_dropped_and_a_row_changes`: the test runs `DROP TRIGGER "_notes_notes:fts_au"` and updates a title; `--check` exits 1 with `differs notes_notes`, and the database file is byte-equal before and after the check (it writes nothing).
  - `reindex_repairs_the_index`: after it, `--check` exits 0 and the `IN` form finds the new title.
  - `one_collection_only`: `--collection notes/notes` names one table; `--collection notes/authors` (no index) exits 1; an address that does not parse exits 1.
  - `json_output`; `the_command_is_refused_while_a_server_holds_the_directory` (the lock, as `data_new_id.rs` proves it); `a_directory_with_no_database_is_an_error`.
  - In `crates/ferrobase-data/tests/search_index.rs`: `index_is_intact_is_false_for_a_wrong_index_and_true_after_rebuild_indexes`.
- [ ] **Step 2: Run and see them fail.** `BR sh -c 'cargo build --release -p ferrobase && cargo test -p ferrobase --test data_reindex'`. Expected: each fails with exit code 2 from clap: `unrecognized subcommand 'reindex'`.
- [ ] **Step 3: Write the code.** Run again. Expected: all pass.
- [ ] **Step 4: Checks and commit.** `feat(cli): data reindex checks and repairs the search indexes`.

---

### Task 22: The example's search box and the browser test

**Files:**
- Create: `e2e/search.spec.ts`
- Modify: `example/lib/db.ts`, `example/app/index.tsx`

**Interfaces:**
- Consumes: `ferrobaseSearch`, and the example's `notes` with `search: { fields: ['title'] }` and its migration (Task 20).
- Produces: `notesSearchCollection` in `example/lib/db.ts`; a text input `testID="search-box"` and a list `testID="search-results"` on the page, each hit with `testID="search-hit"`.

- [ ] **Step 1: Write the browser test (`e2e/search.spec.ts`).** `a_search_shows_the_readable_matches_and_follows_a_rename`: the seed has a public note of Alice and a private note of Bob that hold one word that no other note has (the test makes both through the pages, with `test-id.ts`, and waits until each page's list shows its note). Alice types the word into `search-box`: `search-results` shows her note and not Bob's private note (`expect(...).toHaveText`, and `toHaveCount(1)` on `search-hit`). Bob renames a public note of his so that it holds the word: Alice's list has 2 hits. He renames it back: 1 hit. Alice clears the box: no hit. No console error. The test waits on the page's text, never on a time.
- [ ] **Step 2: Run and see it fail.** `BR sh -c 'cargo build --release -p ferrobase && cd e2e && pnpm exec playwright test search.spec.ts'`. Expected: the locator `search-box` is not found.
- [ ] **Step 3: Check the schema.** The example's `notes` has `search: { fields: ['title'] }` and the migration `0004_search.sql` from Task 20. `BR sh -c 'cargo build --release -p ferrobase && ./target/release/ferrobase migrate check --app example'` exits 0.
- [ ] **Step 4: Write the page.** In `example/lib/db.ts`: `export const notesSearchCollection = createCollection(ferrobaseSearch({ connection, package: 'notes', collection: schema.notes, text: '', prefix: true, limit: 20 }))`. In `example/app/index.tsx`: a controlled input whose change handler calls `notesSearchCollection.utils.search(text)` and reports a rejected promise through the page's existing error display; a list from `useLiveQuery` over `notesSearchCollection`. The handler is a named function above the JSX; the JSX has no ternary and no `.map()` call beyond what the file's style already has for the notes list.
- [ ] **Step 5: Run.** `BR sh -c 'cargo build --release -p ferrobase && cd example && pnpm exec tsc --noEmit && cd ../e2e && pnpm exec playwright test'`. Expected: all specs pass, `search.spec.ts` included. Run the e2e command three times in a row and put the three results in the report; a failure in one of them is a defect to find, not a reason to run again.
- [ ] **Step 6: Checks and commit.** `feat(example): a live search box for the notes`.

---

### Task 23: Documents

**Files:**
- Modify: `README.md`; `docs/specs/2026-11-30-ferrobase-design.md` (sections 4, 5 and 12); `docs/specs/2026-12-07-data-core-1d-fts-design.md`; `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md` (the table of `limit` names has the row `search` since the group review of Tasks 1 to 5: check that it agrees with the built server); `crates/ferrobase-data/tests/fts_measure.rs` (one more measurement); `crates/ferrobase/tests/readme.rs` if it lists the sections or the commands of the README

**Interfaces:**
- Consumes: the built result, the facts file and the task reports.
- Produces: documents that agree with the code.

- [ ] **Step 1: Measure the size of an index on text that is not random.** In `fts_measure.rs`, a second `#[ignore]` test `the_size_of_an_index_on_text_with_common_words`: 200 000 rows of 100 words drawn from 20 000 words with a Zipf distribution (the word of rank k has the weight 1/k), a file database; print `PRAGMA page_count * page_size` before the index objects exist and after the fill, for `words` with and without the prefix index and for `trigram`. `BR cargo test --release -p ferrobase-data --test fts_measure the_size -- --ignored --nocapture`. The spec asks for a measurement of the example; the example has too few notes to measure, so this text stands for it, and the README says what was measured.
- [ ] **Step 2: README.** A section "Search" after "Aggregates": the `search` option with the example of section 5.1, the three analyzers and what each finds (with the sentence of fact F25 for `trigram`), what the schema check refuses; the text that a user types (section 8.2, with the table of 8.3 without the MATCH column); `ferrobaseSearch` with the example of section 11.1, `utils.search`, snippets as a list of plain and hit parts; what a search never gives (section 9.3) and that the time of a search can tell how common a word is (section 9.5); the limits and `invalid_search`; the budget of a search (spec 8.7: 5 000 000 operations, what it limits and what it does not, `too_many_rows` with `"limit": "search"`, a word in more than about 200 000 rows) and the default limit 50; the cost of a first `search` on a table with rows (the fill, with the numbers of F11 and of Step 1). A section "Check and repair a search index: `ferrobase data reindex`" after "Restore a data directory". "Sync protocol": version 6, `search` on `sub`, `_snippets`. "Change the schema": the generator writes the index and names each fill. "Limits and flags" and "Sync errors": the new constants and the code. The known limits of section 19.
- [ ] **Step 3: The main design.** Section 4, "FTS": "built (part 1d)", with the engine interface as built and no rank. Section 5: one sentence for `search` on `sub`. Section 12: the 1d row says "built". Change nothing else.
- [ ] **Step 4: The 1d spec.** `Status: built`. A section "Changes made during the build" with: the answers of N1 to N4 and of F23 to F25; each ruling of the build that changed the design; what the merge with `js-runtime-3a` must do (the section of this plan, with the recorded facts).
- [ ] **Step 5: Run the README checks.** `BR cargo test -p ferrobase --test readme` and `cd /Users/nas/code/ferrobase-1d/client && pnpm exec vitest run tests/readme-rules.test.ts`. Expected: pass.
- [ ] **Step 6: Checks and commit.** All checks. `docs: full-text search of part 1d`.

---

## What part 1d does not build

Section 2 of the spec, and from section 7.5: uninstall (sub-project 4) drops `_<table>:fts` before its table with `SearchEngine::names(table).drop`; a backup (part 1e) copies the shadow tables as any table. Part 1d has no code for either; Task 23 writes both sentences into the spec's "Changes made during the build".
