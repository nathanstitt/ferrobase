# Data core, part 1d: full-text search behind an engine interface: design

Date: 2026-12-07
Status: built (branch `fts-1d`, 2026-12-10). Section 21 lists the changes made during the build.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 4 ("FTS") and section 12. Builds on part 1a (`docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md`: the schema file, the generator, the runner), part 1b (`docs/specs/2026-12-01-data-core-1b-rules-design.md`: rules, field rules, the feed of dependent collections) and part 2a (`docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`: windows, reconnect, limits).

## 1. Goal

A collection declares the text fields that a user can search. A client subscribes to the rows that match a search text. The subscription is live: a row enters when its text starts to match, and leaves when it stops. A search never gives a row, a field or a number that the user cannot read. The index is SQLite FTS5, in the same database and the same transaction as the rows. The code reaches FTS5 through one interface, so that another engine can replace it.

## 2. Not in part 1d

- **A relevance rank.** `bm25` reads counts over all rows of the table, also the rows that the user cannot read (section 9.4). A rank that reads only the row needs an FTS5 auxiliary function in C or unsafe Rust, and the workspace forbids unsafe code (`Cargo.toml:69-70`). A search is ordered by fields.
- **A count of matches.** `agg` gets no `search` member. The app counts the rows that it holds.
- **A search over more than one collection.** One `sub` reads one collection. The registry "search sources" of the main design (section 6) is sub-project 3.
- **`expand` on a search subscription.** A join in a live query loads the related rows through key subscriptions, as for any collection.
- **The reserved operators `_like`, `_ilike`, `_regex`** (keys spec, section 5.6). They are row predicates, not search. The `trigram` analyzer gives substring search.
- **A search member in a rule or in a key subscription.**
- **Text of a `json` field, of a Yjs document (part 2d) or of a file (part 1e).** An index field is a `text` field.
- **Word search for Chinese, Japanese and Korean text.** `trigram` finds substrings of 3 or more characters (section 6.3). A word tokenizer for these scripts needs a custom tokenizer, which is unsafe code.
- **Synonyms, stop words, spelling correction, a language for each row.**
- **An index build while the server serves.** An index is filled inside the migration transaction (section 7.3).
- **A second engine.** Part 1d builds the interface and the FTS5 engine. Tantivy is sub-project 6.
- **The index walk (a later improvement of the cost of a search).** Part 1d has one statement form (8.4) and the budget of 8.7. For an order whose first term has an index, a walk of that index that probes the search index for each row stops after `limit` readable matches. In the measurement (the facts file, "N2 follow-up") it read a word in 50 % of 1 000 000 rows with 40 000 operations, against 12 200 000 for the 8.4 form: about 300 times less. But when few readable rows match (a rare word, a strict rule), the walk reads the whole order index: more than 50 000 000 operations, against 3 000 for the 8.4 form, so a wrong choice costs more than 10 000 times. No one form is safe for every case: the server must choose for each search. What a later part needs first:
  - A window range that an index can use (a bare comparison) in the shared window code of part 2a. The range of `window_range(..).to_sql(..)` has a kind guard that stops the index from bounding the rows statement (the facts file, "Finding for the owner").
  - The walk as a join with `INDEXED BY` on the order's index. `EXISTS` without `INDEXED BY` is not safe: for `id` descending from the start and for a field with no index, SQLite scans the table, sorts, and probes the index for every row.
  - A choice by a bounded probe (`SELECT count(*) FROM (SELECT 1 FROM <index> WHERE <index> MATCH ? LIMIT 1000)`, about 7 000 operations), then the walk under its own budget, then the 8.4 form. The share of rows that the rule passes is not known before the statement runs, so the walk budget is what bounds a wrong choice.
  - Not `fts5vocab` as the estimate: it counts one term only, and its work (in C, growing with the count) is not seen by the budget.

## 3. What exists

- The bundled SQLite is 3.50.2 with FTS5 (`libsqlite3-sys-0.35.0/build.rs:132`; `Cargo.toml:18`: `rusqlite` 0.37 with `bundled` and `preupdate_hook`).
- A collection table is `"id" TEXT PRIMARY KEY NOT NULL`, the fields, `_version`, `_seq`, `STRICT` (`crates/ferrobase-migrate/src/ddl.rs:192-210`). It is a rowid table with no named integer key.
- The generator refuses a package that has a view, a trigger or a virtual table (`generate.rs:309-310`). The shape reader records them as `SchemaObject` and does not read a table whose name starts with `_` (`read.rs:108-134`, `shape.rs:29-32`). The migration file parser keeps a trigger body in one statement (`file.rs:20-21`).
- The change capture is the preupdate hook of the writer. It ignores a table whose name starts with `_` (`capture.rs:97-100`), and it drops a column that the schema does not declare (`capture.rs:199-201`).
- The writer's update sets every field of the row, changed or not (`database.rs:1024-1030`).
- A filter is an `Expr`. The server evaluates it in SQL for a snapshot and in memory for a change (`Tracking::InMemory`, `ferrobase-sync/src/server.rs:793-799`). A dependent collection is followed by query (`Tracking::Queried`, `server.rs:800-805`): after a commit that changes the collection, one query of the changed ids with the rule, the filter and the window (`requery_for`, `server.rs:2518-2531`; `follow`, `server.rs:2776-2783`). The server keeps the ids that it sent, each with a fingerprint.
- A `sub` has exactly one of `where` and `keys`, and optional `orderBy`, `limit`, `until`, `expand`, `since` (`protocol.rs:48-82`). The protocol version is 5 (`protocol.rs:11`) and `formatVersion` is 4 (`schema.rs:20`).
- The client has a read-only TanStack DB collection that one server subscription feeds: `ferrobaseAggregate` (`client/src/aggregate.ts:148`). A live query evaluates its `where` again in the browser, and the adapter translates only the operators that the server and TanStack DB agree on (`client/src/collection.ts:255-298`).

## 4. Facts

Each fact below is proved by code, by the documentation of SQLite, or by a probe. The probe ran on 2026-12-07 on the Linux build machine, through `rusqlite` with the bundled SQLite 3.50.2, in a release build. The probe file is not in the repository. Task 1 of the plan writes each probe as a test in `crates/ferrobase-data/tests/fts_facts.rs`, beside `sqlite_facts.rs`, so that a SQLite upgrade that changes a fact fails there.

### 4.1 Proved

| # | Fact | Proof |
|---|---|---|
| F1 | FTS5 is compiled in. `unicode61 remove_diacritics 2`, `porter unicode61 remove_diacritics 2` and `trigram remove_diacritics 1` make a table. | `build.rs:132`; probe: `pragma_compile_options` has `ENABLE_FTS5`, each `CREATE VIRTUAL TABLE` passes |
| F2 | The preupdate hook does not report a write to a virtual table. It reports the writes to the shadow tables of FTS5 (`<name>_data`, `<name>_idx`, `<name>_docsize`): about 7 calls for each indexed row. A shadow table has the name of its virtual table as a prefix. | `sqlite3.c:10922-10924`; probe |
| F3 | An external-content table (`content=`, `content_rowid=`) with three triggers stays equal to its table through an insert, an update, a delete, a cascaded delete of a foreign key, a rollback and a rollback to a savepoint. `integrity-check` passes after each. | fts5.html 4.4.3; probe |
| F4 | `INSERT OR REPLACE` that replaces a row leaves the old row's words in the index when `recursive_triggers` is off (`integrity-check` fails). With `PRAGMA recursive_triggers = ON` the delete trigger runs and the index is right. | probe |
| F5 | An update trigger with `WHEN old."f" IS NOT new."f" ...` writes nothing to the index when the statement sets the index fields to equal values. | probe |
| F6 | A 'delete' command with values that are not the indexed values gives "unpredictable" results. A trigger gives `old.<column>`, which is the indexed value. | fts5.html 6.3 |
| F7 | The implicit rowid of a table is not a stable key: "The VACUUM command may change the ROWIDs of entries in any tables that do not have an explicit INTEGER PRIMARY KEY". A table rebuild of a migration gives new rowids, unless the copy names the rowid. In the probe, `VACUUM` of 3.50.2 kept the rowids; the documentation does not promise it. | lang_vacuum.html, section 3; probe |
| F8 | A table with `"id" TEXT NOT NULL UNIQUE` and `"_doc" INTEGER PRIMARY KEY` behaves as today's table for the rest of the product: a foreign key to `"id"` is enforced, a lookup by `id` uses the automatic unique index (the same plan text), and a duplicate id fails with the same message (`UNIQUE constraint failed: t.id`). `_doc` is assigned by SQLite on insert. | probe |
| F9 | `DROP TABLE` of the content table drops its triggers and keeps the FTS5 table. When the rebuild copies `_doc`, the old index is still right (`integrity-check` passes). `DROP TABLE` of the FTS5 table keeps the triggers, and the next write then fails with "no such table". | probe |
| F10 | `CREATE VIRTUAL TABLE`, the 'rebuild' command and `DROP TABLE` of an FTS5 table run inside one transaction with other DDL. | probe |
| F11 | Cost, measured once (200 000 rows, 106 words each from 20 000 random words; a table of 170 MB). 'rebuild' with `prefix='2 3'`: 30.0 s, the index adds 210 MB. Without prefix indexes: 19.7 s, 133 MB. `trigram`: 52.6 s, 538 MB. `integrity-check`: 6.7 s. An insert of 20 000 such rows in one transaction with the index: 11.2 s (without the index, 200 000 rows took 9.0 s). 2 000 transactions of one short row with the index: 1.4 s. Random words are the worst case for the size. | probe |
| F12 | One row can be tested: `EXISTS (SELECT 1 FROM "<fts>" WHERE "<fts>" MATCH ?1 AND rowid = r."_doc")`. FTS5 uses the rowid. On 20 000 rows where 19 980 match, the test of 3 ids ran 89 virtual-machine steps. The form `r."_doc" IN (SELECT rowid FROM "<fts>" WHERE "<fts>" MATCH ?1)` ran 519 544 steps for the same 3 ids. For all rows and a word in 20 rows, the `IN` form ran 220 steps and the `EXISTS` form 316 053. | probe |
| F13 | Both forms are 0 or 1, never NULL. Both work beside a rule and over the derived table of `Collection::filter_sql`, which selects `m.*` and so has `_doc`. | probe; `schema.rs:426` |
| F14 | In a MATCH text, a string in double quotes with each `"` doubled is one phrase, whatever it holds: `"AND"`, `"NEAR"`, `"say ""hi"""`. `"fo"*` is a prefix. A NUL character in the text is an error ("unterminated string"). An empty text is an error. | fts5.html 3.1; probe |
| F15 | A quoted string with no token (`"!!!"`) is ignored between strings joined by a space or by `OR`, and after `NOT`. A text whose strings all have no token matches no row. With the word `AND` between the strings, it matches no row at all, so the server joins by a space. | probe |
| F16 | `{"title" "body"} : (("a" "b"*) NOT ("c" OR "d"))` restricts the whole expression to the named columns. | probe |
| F17 | `snippet()` works in a scalar subquery for one row (the form of F12) and takes control characters as marks. For a row whose column has no match it gives the start of the text with no mark; for a NULL column it gives NULL. | probe |
| F18 | `bm25()` reads the number of rows of the table, the average size of all rows, and for each phrase the number of rows that hold it. | `sqlite3.c:238632-238657`; fts5.html 5.1.1 |
| F19 | `unicode61` folds case and, with `remove_diacritics 2`, removes diacritics (`unicode` finds `Ünïcödé`). It does not map `ß` to `ss`. A run of Chinese or Japanese characters is one token: `東京` does not find `東京都に住んでいます`. | probe |
| F20 | `trigram` finds a substring of 3 or more characters in any script. "Substrings consisting of fewer than 3 unicode characters do not match any rows". | fts5.html 4.3.4; probe |
| F21 | A read-only connection in WAL mode reads the index that the writer made. A name with a colon (`_notes_notes:fts`) is a valid name of an FTS5 table and of its shadow tables. | probe |
| F22 | The shape model holds a primary key on any column (`shape.rs:115-116`, `read.rs:156-180`). | code |

### 4.2 Not proved

Each is a spike task at the start of the plan. The design does not change before the spike gives its result.

| # | Fact | Spike | If it is false |
|---|---|---|---|
| N1 | `PRAGMA recursive_triggers = ON` on the writing connections changes nothing else in the product. | Set the pragma and run every test of the workspace. | The writer keeps the pragma off, and the guard of sub-project 3 for raw SQL refuses `REPLACE` on a collection with search. |
| N2 | The time of a snapshot of a search is acceptable when the text matches a large part of a large table. | Measure, on 1 000 000 rows: a word in 10 % and in 50 % of the rows, with `orderBy` on an indexed field, on a field with no index and on `id`, with `limit` 50. Record the numbers and the query plans. | The snapshot statement gets a step budget (SQLite's progress handler). A search that passes it ends with `too_many_rows` and the message "narrow the search". **Result: false** (Task 2; the facts file). The budget of 8.7 applies. |
| N3 | The generator's table rebuild and its copy expressions hold a table whose system column `_doc` is the primary key: the copy keeps `_doc` when the old table has it and leaves it out when not. | Extend the generator property test with the `_doc` layout before any search code. | The plan changes the copy rules (`generate.rs:642`); the design stays. |
| N4 | A TanStack DB 1.0.0-rc.1.6 collection can carry `utils`, with types, from the options that an adapter returns, and the adapter can replace the collection's rows in one transaction when the search text changes. | A client test with a model server. | `ferrobaseSearch` makes one collection for each text (the pattern of `ferrobaseAggregate`, which is proved). The app sets `gcTime`, and the spike records how soon TanStack DB then sends the `unsub`. |
| N5 | A live query of TanStack DB can hold a function of the app in its `where`, which the adapter sees in `loadSubset` and which the local evaluation takes as true. | Read `@tanstack/db` and test. | Nothing changes: the design does not use it. If it is true, a later part can put a match into the `where` of the base collection (section 11.4). |

## 5. The schema

### 5.1 The declaration

```ts
const notes = collection({
    fields: { title: text({ required: true }), body: text(), owner: relation('users', { required: true }) },
    search: { fields: ['title', 'body'], analyzer: 'words' },
    rules: { ... },
})
```

- `search` is an option of `collection`, beside `indexes` and `fieldRules`. A collection has at most one search index.
- `fields`: 1 to `MAX_SEARCH_FIELDS` (8) names, each a `text` field of the collection, each one time. The order is the column order of the index.
- `analyzer`: one of three names. The default is `words`.

| Analyzer | Meaning | For |
|---|---|---|
| `words` | Words by Unicode letters and digits. Case and diacritics do not count. | Text with spaces between words |
| `english` | As `words`, with the Porter stemmer: `foxes` finds `fox`. | English text |
| `trigram` | Each run of 3 characters. A term finds every text that holds it as a substring. Case and diacritics do not count. | Substring search; Chinese, Japanese and Korean text |

- `prefixIndex`: a boolean, default true. With it, a prefix term of 2 or 3 characters reads an index of its own. It has no effect with `trigram`.
- The names are those of Ferrobase, not of FTS5. No FTS5 option text is in a `schema.ts`, so another engine can serve the same schema.

### 5.2 What the schema check refuses

The builder (`defineSchema`) and the server (`Schema::from_compiled`) refuse each of these, with the collection and the field in the message:

- a name in `fields` that is not a field, or a field of another type than `text`;
- a field two times; no field; more than 8 fields;
- **a field that has a read rule** (section 9.2);
- an unknown analyzer; a key that `search` does not have.

A package cannot declare `search` on a core collection: its `schema.ts` declares only its own collections, so the schema check has no such case. Core declares the search of a core collection. The runner's guard for core tables refuses a package migration that adds search objects to a core table (section 7.1).

### 5.3 Types and the compiled schema

- The type of `fields` is the names of the `text` fields of `F`, so a wrong name is a type error where it is written.
- A `CollectionDefinition` and its `CollectionHandle` carry the names of the search fields in their type. `ferrobaseSearch` (section 11) takes only a handle whose search fields are not `never`.
- The compiled collection gains `search`: `{"fields": ["title", "body"], "analyzer": "words", "prefixIndex": true}`. The key is absent when the collection has no search. `formatVersion` becomes 5. The binary reads only 5.
- `Collection` in `ferrobase-data` gains `search: Option<SearchIndex>`.

## 6. The SQLite objects

### 6.1 The table gets a document key

A collection with `search` has another table layout:

```sql
CREATE TABLE "notes_notes" (
    "id" TEXT NOT NULL UNIQUE,
    <one line for each field, in name order>,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0,
    "_doc" INTEGER PRIMARY KEY
) STRICT;
```

- `_doc` is the rowid of the table under a name. SQLite assigns it on insert. It is a system column as `_seq` is: not a field, never sent, and no rule or filter can name it.
- The index refers to a row by `_doc`. FTS5 needs an integer key, and the implicit rowid is not stable (F7).
- The rest of the product reads the table as before (F8): `id` is unique and not null, and a relation references `"id"`.
- A collection without `search` keeps today's layout.

### 6.2 The index and its triggers

```sql
CREATE VIRTUAL TABLE "_notes_notes:fts" USING fts5(
    "title", "body",
    content='notes_notes', content_rowid='_doc',
    tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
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

- **External content.** The index holds no copy of the text. `snippet()` reads the text from the table.
- **Names.** The virtual table is `_<table>:fts`; the triggers add `_ai`, `_ad`, `_au`. A table name cannot hold a colon, so no collection and no shadow table of another index can have one of these names. Each name starts with `_`: the capture ignores the shadow tables (F2), and the horizon count of `with_writer` does not count them.
- **Triggers keep the index equal to the rows.** They run for every write that SQLite makes: the writer's statements, a cascaded delete and a `setNull` of a foreign key, a `with_writer` closure, the data step of a migration, and raw SQL of sub-project 3. The index changes in the transaction of the row, and a rollback takes both back (F3).
- **The update trigger has a `WHEN`.** The writer sets every field in each update. Without the `WHEN`, each write of a row would index its text again (F5).
- **`PRAGMA recursive_triggers = ON`** on each connection that writes: the writer (`open_writer_connection`, `database.rs:1418`) and the connection of each command that writes (the runner, `migrate down`, the `data` commands). Without it, a `REPLACE` that removes a row runs no delete trigger (F4). The product has no other trigger.

### 6.3 The analyzers in FTS5

| Analyzer | `tokenize` | `prefix` |
|---|---|---|
| `words` | `unicode61 remove_diacritics 2` | `2 3` when `prefixIndex` is true, else none |
| `english` | `porter unicode61 remove_diacritics 2` | as `words` |
| `trigram` | `trigram remove_diacritics 1` | none |

The other options keep the defaults of FTS5 (`detail=full`, `columnsize=1`): a phrase and a snippet need them.

## 7. Migrations

### 7.1 The shape

- `Shape` gains the search objects of each table: the stored SQL (from `sqlite_schema`) of the virtual table `_<table>:fts` and of its three triggers. The comparison uses the normalized token text of `crate::lex`, as for a `CHECK`. So a hand-written index with the same text is equal.
- `wanted_shape` runs the canonical DDL of section 6 in its in-memory database, as it does for tables.
- A view, a trigger or a virtual table with another name is still refused (`ObjectsNotDeclared`).
- A search object belongs to the package of its table. The runner's guard for core tables already compares the triggers on a core table.

### 7.2 What the generator writes

| Change of `schema.ts` | `up` |
|---|---|
| `search` is new on a collection | The rebuild of the table into the layout with `_doc`. Then the virtual table, the fill (`INSERT INTO "_<t>:fts"("_<t>:fts") VALUES ('rebuild');`), the three triggers. |
| A new collection with `search` | `CREATE TABLE` with `_doc`, its indexes, the virtual table, the three triggers. No fill. |
| `search` is removed | `DROP TRIGGER` three times, `DROP TABLE "_<t>:fts"`, then the rebuild of the table into the layout without `_doc`. |
| `fields`, `analyzer` or `prefixIndex` changes | `DROP TRIGGER` three times, `DROP TABLE "_<t>:fts"`, the new virtual table, the fill, the three triggers. The table is not rebuilt. |
| The table is rebuilt for another reason (a type, a constraint, a renamed field, a renamed collection) | `DROP TRIGGER` three times and `DROP TABLE "_<old>:fts"` before the rebuild. The copy carries `_doc`. After the rename: the virtual table, the fill, the three triggers. |
| The collection is dropped (`--allow-drop`) | `DROP TRIGGER` three times, `DROP TABLE "_<t>:fts"`, then `DROP TABLE "<t>"`. |
| A field is added in place, or an index changes | Nothing for the search objects. |

- The triggers are dropped before the virtual table, always (F9).
- A rebuild of a table with `search` always makes the index again. One path is tested; a rebuild is rare and already reads every row.
- `down` is the reverse: it makes the old objects and fills the old index. No change of `search` needs a decision flag: no data is lost, and the index is derived.
- The output is deterministic, as all generator output.

### 7.3 The runner, and the cost of a fill

- The fill runs inside the one migration transaction of the start (F10). When the transaction commits, the index is complete. No state "index not ready" exists.
- No client is connected while migrations run. The cost of a fill is start time: about 0.15 ms for each row of 100 words with `words` and prefix indexes, and about 0.26 ms with `trigram` (F11). A table of 1 000 000 such rows needs minutes. During a zero-downtime restart, writes wait for this time (main design, section 10).
- `migrate generate` prints one line for each fill that it writes: the step (up or down), the table, and that the step reads every row. The down step of a migration that removes an index, or changes its fields, its analyzer or its prefix index, also fills an index. With `--json`, `fills` names the tables that the up step fills and `downFills` the tables that the down step fills (empty when the migration has no down section).
- The start-up check (`check_shape`) compares the search objects too. It does not run `integrity-check`: that reads the whole index (F11).

### 7.4 Commands

| Command | What it does |
|---|---|
| `ferrobase data reindex --app <app> --data <dir> [--collection <address>] [--check]` | Takes the data-directory lock and reads the compiled schema of the app. The indexes are those that the schema declares and those that the database has. Without `--check`: for each index, or for one, removes every object of the index (also a damaged or a partial one) and makes the virtual table, its shadow tables and the three triggers again from the schema, then runs 'rebuild'; all in one transaction, each index in its own savepoint. With `--check`: compares the virtual table and the triggers with the schema (by their normal SQL), checks that each shadow table exists, then runs `integrity-check` with rank 1; it changes nothing, also beside a WAL that a crash left (no checkpoint on close, exclusive locking mode, so no wal-index file). Each index gets one line: `ok`, `differs` with the reasons, `reindexed`, or `error` with the message (a table that does not exist, an index that the schema does not declare, a statement that fails); an error of one index does not stop the others. The exit code is 1 when an index differs or has an error. `--json`: one document with the worst status and one entry for each index. |

The command is for an operator who changed the database with another tool.

**Ruling (2026-12-10).** `data reindex` makes the objects of each index again from the compiled schema, not only the content: the virtual table, its shadow tables (`_data`, `_idx`, `_docsize`, `_config` for FTS5 with external content) and the three triggers, then the rebuild. `--check` reports a missing or a changed object, not only content that differs. A dropped trigger therefore counts as `differs`, and the repair makes it again. A missing shadow table is repaired by making the virtual table again and filling it (FTS5 cannot open its table without a valid `_config`, so the repair first removes `_config`, whatever it holds, and makes it again with only the version, then drops the table; an object of another type, such as a view, with the name of a shadow table is removed first). The command needs `--app` for the schema. Cost if wrong: one argument and the object comparison; a check of the content alone does not see a dropped trigger until a row changes.

### 7.5 What uninstall and backup must know

- Uninstall (sub-project 4) drops `_<table>:fts` for each table of the package, before the table.
- A backup with SQLite's online backup copies the shadow tables as any table (part 1e). Nothing more.

## 8. The query

### 8.1 `search` on a `sub`

A search is a member of `sub`, not an operator of the filter tree. A subscription has at most one, and it is always joined to the filter with "and".

```json
{"t":"sub","id":"s7","collection":"notes/notes","where":{"archived":{"_eq":false}},
 "search":{"text":"quick fo","prefix":true,"fields":["title"],"snippets":[{"field":"body","tokens":16}]},
 "orderBy":[{"field":"id","direction":"desc","nulls":"last"}],"limit":50}
{"t":"snapshot","sub":"s7","seq":91,"until":{"value":"01JE..."},"rows":[
 {"id":"01JF...","title":"The quick fox","body":"...","archived":false,"owner":"01J...","_version":3,
  "_snippets":{"body":["Then the ","quick"," brown ","fox"," went …"]}}]}
```

| Key of `search` | Value | Rule |
|---|---|---|
| `text` | a string | Required. At most `MAX_SEARCH_TEXT_BYTES` (256) bytes of UTF-8. No NUL character. |
| `prefix` | a boolean | Optional, default false. The last term is a prefix (8.2). |
| `fields` | a list of names | Optional. 1 or more fields of the index, each one time. Only these fields are searched. Without it, all fields of the index. |
| `snippets` | a list of `{field, tokens}` | Optional. At most `MAX_SNIPPETS` (2). `field` is a field of the index; `tokens` is 1 to 64 (the limit of FTS5). |

A `sub` with `search`:

- has `where` (a condition or null), `orderBy` and `limit`. It cannot have `keys`, `expand` or `until`. Any `since` is ignored: the answer is a snapshot (section 10.3).
- names a collection that declares `search`.
- else gets `error` with `invalid_search` and its id. An unknown key of `search` makes the frame `invalid_message`, as any unknown key.

### 8.2 The text that a user types

The server reads the text. Every text is valid: no text is a syntax error.

1. The text is cut at white space into pieces. A double quote starts a quoted piece that ends at the next double quote, or at the end of the text; it can hold white space.
2. A piece that starts with `-` and has more characters is an **excluded term** (without the `-`). A `-` before a quoted piece excludes the quoted piece.
3. Each other piece is a **term**.
4. With `prefix: true`, the last piece is a **prefix term** when it is not excluded, the text does not end with white space or a double quote, and the last token of the piece has at least `MIN_PREFIX_CHARS` (2) letters or digits. A token is a run of letters and digits. The engine puts the `*` on the last token of the piece, so `!a` and `a.b` are not prefix terms (each would read every word that starts with one character), and `a.bc` and `fo!` are.
5. More than `MAX_SEARCH_TERMS` (16) pieces is `invalid_search`.

A row matches when it holds every term and no excluded term, in the searched fields. A term of more than one word (`"brown fox"`, `foo-bar`) matches the words side by side in that order. A term with no letter or digit (`!!!`) is ignored (F15). A text with no term that has a letter or digit matches no row. This includes the empty text and a text of excluded terms only. Exception: with `words` and `english`, a character outside the Basic Multilingual Plane (an emoji) is a token character, as a letter is: `🦊` finds the rows that hold `🦊` (Task 15, measured on the bundled SQLite).

With the `trigram` analyzer, a term or an excluded term of 1 or 2 characters is ignored (F25): `fox zz` finds the rows of `fox`, and `fox -ox` excludes nothing. A text of such terms only matches no row. The text stays valid (no error). The snapshot of the search names these terms in the member `ignored`, a list of the term texts in the order of the text, so that an app can show a hint ("type 3 or more characters"). The member is absent when no term is ignored, and with the analyzers `words` and `english`. It holds only the user's own text, so it leaks nothing.

There are no operators. `AND`, `OR`, `NEAR`, `*`, `^`, `:` and parentheses are text.

The result of the reading is a `SearchQuery`: the terms (each a text and a prefix flag), the excluded terms, and the fields. It has nothing of FTS5 in it.

### 8.3 What reaches `MATCH`

The FTS5 engine writes one text from the `SearchQuery`, and binds it as one value:

```
text  = [ '{' name { ' ' name } '} : ' ] '(' body ')'
body  = must | '(' must ') NOT (' not ')'
must  = term { ' ' term }
not   = term { ' OR ' term }
term  = '"' <the term, each " doubled> '"' [ '*' ]
name  = '"' <a field name of the index> '"'
```

| The user types | `prefix` | The MATCH text |
|---|---|---|
| `quick fo` | true | `("quick" "fo"*)` |
| `"brown fox" -trot -"no way"` | false | `(("brown fox") NOT ("trot" OR "no way"))` |
| `say "hi` | false | `("say" "hi")` |
| `fox AND (NEAR *` | false | `("fox" "AND" "(NEAR" "*")` |
| `fo`, with `fields: ["title"]` | true | `{"title"} : ("fo"*)` |
| `-fox`, or nothing | any | no statement runs; the answer has no row |

- **Why it is safe.** Each term is inside an FTS5 string, where only `"` has a meaning, and each `"` is doubled (F14). The text has no NUL (8.1). A field name comes from the schema. The MATCH text is a bound value; no part of it is in the SQL text.
- An excluded term never has `*`. With the `trigram` analyzer no term has `*`: each term is a substring already.
- The terms are joined by a space, not by `AND` (F15).

### 8.4 The SQL

A match is one more condition beside the read rule and the filter. It has two forms with one meaning (F12, F13):

```sql
-- All rows (a snapshot, the end value of a window): the index gives the rows.
SELECT r."id", <fields>, r."_version" [, <snippet> AS "__s_<field>"]
FROM <source> AS r
WHERE (<read rule>) AND (<filter> [AND <window_range>])
  AND r."_doc" IN (SELECT rowid FROM "_<t>:fts" WHERE "_<t>:fts" MATCH ?)
ORDER BY <terms>, r."id" COLLATE BINARY ASC LIMIT ?;

-- Some ids (the changed rows of a commit): each row asks the index.
... WHERE (<read rule>) AND (<filter> [AND <window_range>])
  AND EXISTS (SELECT 1 FROM "_<t>:fts" WHERE "_<t>:fts" MATCH ? AND rowid = r."_doc")
  AND r."id" IN (?, ...)
```

- `<source>` is the table or the derived table of `Collection::filter_sql`, as today.
- A snippet is `(SELECT snippet("_<t>:fts", <column number>, char(1), char(2), '…', ?) FROM "_<t>:fts" WHERE "_<t>:fts" MATCH ? AND rowid = r."_doc")`. The column number comes from the schema.
- The names of the table and of the index come from validated schema names. Every value is bound.

### 8.5 Order and limits

- A search needs `orderBy` and `limit` (1 to `MAX_LIMIT`, 1000). The rules of a window apply with no change (part 2a, section 6): the end value is fixed, ties are included, and the window can grow.
- Any order of part 2a is valid. The client's default is `id` descending. An id is a ULID, so this is "newest first" with no index of its own.
- A search without a limit would end with `too_many_rows` for a common word. So the server refuses it before it runs.
- There is no order by rank (section 2).

### 8.6 Snippets

- A row of a search with `snippets` has the key `_snippets`: an object with one key for each asked field whose value is not null.
- The value is a list of strings. The strings at the places 0, 2, 4 are plain text; the strings at 1, 3, 5 are hits. The list starts with plain text (it can be empty). An ellipsis `…` is in the plain text where the snippet is cut.
- The server splits the output of `snippet()` at the two control characters U+0001 and U+0002. A field value that holds these characters can give a wrong split. The parts are text, never markup.
- A snippet of a field that `fields` leaves out has no hit.
- An index field has no read rule (5.2), so each user who reads the row may read the snippet.
- `_snippets` is in the fingerprint of the row, so a change of the snippet is an `update`.

### 8.7 The cost bound of a search

Fact N2 is false (the facts file, section "N2"): the statements of 8.4 read every row that holds a word, and then sort. A word in 50 % of 1 000 000 rows took 1.5 s on the build machine, whatever the order and the limit. So a search has a budget.

- **The unit** is the operations that SQLite's progress handler counts (`sqlite3_progress_handler`): the instructions of SQLite's virtual machine, for the statement and for the statements that FTS5 runs for it. The count does not depend on the speed of the machine.
- **What it limits:** the rows that SQLite's virtual machine reads, sorts and tests. **What it does not limit:** the work that FTS5 does in C (it reads the list of rows of a term before the virtual machine sees one), and time. A count of operations is not a number of milliseconds: on the build machine of the measurement, 5 000 000 operations of the 8.4 form took about 0.6 to 1 s; a current server is several times faster.
- **The value:** `MAX_SEARCH_OPS` = 5 000 000 for each answer of a search: the two statements of a snapshot together (the end value and the rows), and each query of a live search (10.2, 10.4). The sync server's setting is `Limits::search_ops` (default `MAX_SEARCH_OPS`); a test can make it small.
- **How:** the server installs the progress handler on the reader connection for the statements of one answer, with an interval of 1000 operations, and removes it after them. When the count passes the budget, the handler stops the statement (`SQLITE_INTERRUPT`), the read transaction ends, and the answer is the error `too_many_rows` with `"limit": "search"` and the message "the search reads too many rows; narrow the search".
- **The count is exact only to one interval for each statement.** SQLite keeps the step count of a prepared statement across its runs (`SQLITE_STMTSTATUS_VM_STEP`), and calls the handler of a running statement when that count passes a multiple of the interval. FTS5 prepares its own statements and keeps them, and the server cannot reset their counts. So the handler can be called before one interval of the current answer, or not at all for a short answer. Measured on the bundled SQLite: an id query of 153 steps, run 30 times at the interval 1000, got 0, 1 or 2 calls in each run, with a cached statement, with a new statement each time, and with the step count of the server's statement reset before each run. The server does not reset counts, because a reset of its own statements does not make the count exact. The bound: an answer reads at most the budget plus one interval for each statement that runs in it (the server's statements and those of FTS5). The rule for tests: the number of calls at a stop is exact (`budget / interval + 1`), so a test of a stop asserts it; a test of a short read never asserts an exact count: it asserts that the read passes under a budget that a longer read of the same search passes.
- **What a user gets:** the 8.4 form costs about 24 operations for each row that holds the word (the facts file). So a word in up to about 200 000 rows can be searched, in a table of any size; in a collection of 1 000 000 rows, a word in more than about 20 % of the rows gives `too_many_rows`. A longer text with a rarer second term passes, because FTS5 gives only the rows that hold every term.
- **The client:** a first `sub` that gets `too_many_rows` puts the search collection in the status `error`; a refusal of the `sub` of `utils.search(text)` rejects the promise with a `FerrobaseError` of the code `too_many_rows`, and the rows of the old text stay. A live search that passes the budget later ends with the error in `health.failureReason`, and its rows stay. The client does not split or send again a `sub` with `"limit": "search"`: the same text gets the same answer. The error leaves `health.failureReason` (`reportHealthy`) when the snapshot of another text replaces the rows, or when a text with no term empties the collection; a later error of the search replaces it, so `failureReason` holds at most one error of the search. The app shows the message ("narrow the search").
- **Visible to the user:** `too_many_rows` tells that a word is in more than about 200 000 rows of the collection, also rows that the user cannot read. This is the information of 9.5 (the time of a search), given as one bit. Decision 31 accepts it.
- The id query of a commit (the `EXISTS` form, 109 operations for 3 ids in the measurement) runs under the same budget and does not reach it in practice. With a read rule that reads another collection, it costs 20 to 83 operations for each id (measured on the bundled SQLite: 20 to 28 for each id when the rule is tested before the match, 2 024 for 100 ids; 83 for each id when the match is first, 8 330 for 100 ids).
- `too_many_rows` for more than `MAX_SNAPSHOT_ROWS` readable rows (9.3) stays as it is.

## 9. Rules

### 9.1 Row rules

- The read rule, the filter and the match are conditions of one statement (8.4). A row is in an answer only when the read rule is true for it. This holds for a rule with `exists` too: it is SQL, as in every snapshot.
- A change frame comes only from the id query of section 10, which is the same statement. No in-memory path can see a match, because a search is not an `Expr` (section 12).
- The create, update and delete rules do not change. A write never reads the index.

### 9.2 Field read rules

- A field with a read rule cannot be in a search index (5.2). The match then reads only fields that every reader of the row can read.
- Why not "a hidden field is null to the match", as for a filter: the index is one for all users, and a field's rule is decided for each row. A match that left a field out for some rows and not for others would need one index query for each set of visible fields. The refusal is the rule that part 1b made for a unique index and part 2b for an aggregate.
- The filter beside the search keeps the masked operands of part 1b. A row keeps its projection: a hidden field is absent from a row of a search, as from any row.

### 9.3 What an answer holds

- The rows that the user can read and that match. Each row is projected for the user.
- Snippets of index fields.
- No count of matches, no rank, no number that comes from the index.
- `too_many_rows` counts the rows after the rule, as today.
- A `delete` in a change frame names only an id that the server sent to this subscription.
- An error message and a log line hold no search text.

### 9.4 Why there is no `bm25`

`bm25` multiplies each phrase by `log((N - n + 0.5) / (n + 0.5))`, where `N` is the number of rows of the table and `n` the number of rows that hold the phrase (F18). Both count rows that the user cannot read. A user can write two rows of the user's own, search for `a` and for `b`, and read from the order, or from the number, which of the two words more rows of the table hold. With more rows, the user finds whether any other row holds a word. So the number cannot be sent, and the order by it cannot be used.

### 9.5 What stays visible

The time of a search grows with the number of rows that match, also the rows that the user cannot read. A user who measures the time can estimate how common a word is in the collection. Every index scan under a rule has this property. The design accepts it (section 17, decision 6). The budget of 8.7 tells the same thing as one bit: `too_many_rows` for a word in more than about 200 000 rows (decision 31).

## 10. Live queries

### 10.1 The choice

A subscription with `search` is live. The server follows it by query, with the path that exists for a dependent collection (`Tracking::Queried`).

- In memory, a match needs the tokenizer of the index. The tokenizer is inside FTS5, and the way to call it is unsafe code. A second tokenizer in Rust could differ from the first, and then a live row would differ from a snapshot.
- By query, the test of one row is cheap and exact (F12): the statement of the snapshot, with the `EXISTS` form and the changed ids.

### 10.2 What the server does

- At `sub`: the snapshot statement. The server keeps `sent` (each id with the fingerprint of the row as sent), as for a dependent collection.
- After a commit that changes the collection: one id query for the changed ids (`Requery::Ids`), with the rule, the filter, the window and the match. The difference with `sent` gives `insert`, `update` and `delete`.
- After a commit that changes a dependency of the read rule (only for a dependent collection): the full query, as today.
- After any other commit: nothing.
- The queries take the permits of the change feed (`FEED_QUERY_PERMITS`), as today.

The guarantee is that of part 1b, section 6: when a connection has handled every commit and is idle, the rows of the subscription equal a new snapshot. The proof is the same: the index changes in the transaction of the row (6.2), so a query that reads a state reads the index of that state.

### 10.3 Reconnect

A subscription with `search` takes a snapshot after a reconnect, as a dependent collection does. The server needs `sent`, and a delta does not give it. `ResumeRefusal` gains `Search`.

### 10.4 Cost and limits

- Each commit that changes the collection costs one id query for each live search on it. A connection holds at most `MAX_SEARCH_SUBSCRIPTIONS` (8) subscriptions with `search`; more is `too_many_subscriptions`. While `utils.search` changes the text, one search collection holds 2 (the old text's until the snapshot of the new text), so 5 search collections that change their text at the same time can pass 8.
- `sent` holds at most `MAX_SNAPSHOT_ROWS` ids, as today.
- Each query of a live search (the id query and the full query) runs under the budget of 8.7. A full query that passes it ends the subscription with `too_many_rows` and `"limit": "search"`.
- A later part can skip the id query for a change that touches no index field, no filter field and no rule field of a row that is not in `sent`. Part 1d does not: the property test must pass first on the simple path.

## 11. The client

### 11.1 The API

```ts
import { createCollection } from '@tanstack/react-db'
import { ferrobaseSearch } from '@ferrobase/client'

const hits = createCollection(
    ferrobaseSearch({
        connection,
        package: 'notes',
        collection: schema.notes,
        text: '',
        prefix: true,
        fields: ['title'],
        where: (note) => eq(note.archived, false),
        orderBy: [{ field: 'id', direction: 'desc' }],
        limit: 50,
        snippets: [{ field: 'body', tokens: 16 }],
    })
)
await hits.utils.search('quick fo')
```

- `ferrobaseSearch` gives the options of a read-only TanStack DB collection, as `ferrobaseAggregate` does. Its rows are the rows of the search. Its key is `id`.
- `where` is written with the filter builder of `@ferrobase/client/schema` and compiled by `compileFilter`, as for an aggregate.
- `orderBy` and `limit` are optional: the defaults are `id` descending and 50 (`DEFAULT_SEARCH_LIMIT`). 50 rows fill a screen; a later index walk (section 2) costs more for a larger limit.
- `utils.search(text)` changes the text. The adapter sends a new `sub`, and when its snapshot is in, it replaces the rows in one transaction and sends `unsub` for the old one. So the list is never empty between two texts. The promise resolves when the rows of that text are in; a later call wins over an earlier one.
- A text with no term (8.2) sends no `sub`: the collection is empty.
- After a reconnect the adapter sends the `sub` again, and the snapshot replaces the rows in one transaction.
- Errors follow `ferrobaseAggregate`: a refusal of the first `sub` is the status `error`; a later error is in `health.failureReason`, and the rows stay.
- The adapter checks what it can before it sends: the bytes of the text, NUL, the names of `fields` and `snippets`, `tokens`, `limit`. It throws `FerrobaseError` with `invalid_search`.

### 11.2 Types

- `C` must be a handle with search fields, else the call is a type error.
- `fields` and `snippets[].field` are the search fields of `C`.
- The row is `SearchRow<C, S>`: `FerrobaseRow<C>` and `readonly _snippets?: { readonly [K in S]?: readonly string[] }`, where `S` is the fields of `snippets`.
- `orderBy` takes the orderable fields of `C` and `id`.

### 11.3 Writes

The collection is read-only. The app writes through the collection of `ferrobaseCollection`. The change reaches the search collection when the server's `change` frame comes, not before: an optimistic row is not in a search.

### 11.4 Why not a `where` of the base collection

A live query evaluates its `where` again in the browser. TanStack DB has no evaluator for a match, and the browser has no index. So a match cannot be a part of the `where` that `loadSubset` gets (N5 asks if a later part can change this).

## 12. Behind the engine interface

The module `ferrobase_data::search` holds the types that have nothing of SQLite in them, and one trait:

```rust
pub struct SearchIndex { pub fields: Vec<String>, pub analyzer: Analyzer, pub prefix_index: bool }
pub struct SearchQuery { pub terms: Vec<Term>, pub excluded: Vec<Term>, pub fields: Option<Vec<String>> }
pub struct Term { pub text: String, pub prefix: bool }

pub trait SearchEngine: Send + Sync {
    /// The SQL objects of the index of a table, for the generator: create, fill, drop.
    fn objects(&self, table: &str, index: &SearchIndex) -> IndexObjects;
    /// What depends on the table name only: the names of the index and of its triggers, and the
    /// statements that fill, check and drop the index. For the shape reader, for the down of a
    /// migration (it has the old shape and no `SearchIndex`), and for `data reindex`.
    fn names(&self, table: &str) -> IndexNames;
    /// "Index" and "remove", for an engine that does not keep its index with triggers: the changes
    /// of the collections that have an index, in the write transaction, after the last op.
    fn index(&self, conn: &Connection, changes: &[Change]) -> Result<(), SearchError>;
    /// The condition "the row matches", for all rows or for given ids.
    fn condition(&self, table: &str, index: &SearchIndex, query: &SearchQuery, scope: Scope) -> Sql;
    /// The expression of a snippet of one field of the row.
    fn snippet(&self, table: &str, index: &SearchIndex, query: &SearchQuery, field: &str, tokens: u8) -> Sql;
}
```

- `Fts5Engine` is the one implementation. Its `objects` gives the statements of section 6. Its `index` does nothing: the triggers did the work. Its `condition` gives the two forms of 8.4.
- **Part 1d has no call of `index`.** A call needs the engine in the options of the writer and the `Change` values before the commit; the writer makes them after it. No test of section 16 can see a call of a method that does nothing. The engine that needs the call adds the call and its test.
- Everything else uses only the trait and the three types: the schema check, the generator, the reading of the user's text (8.2), `Database::query` and its relatives, the server, the wire and the client. The words of FTS5 are in the file of `Fts5Engine` only. A test reads the source of each crate for ` MATCH `, `fts5(`, `tokenize=` and `snippet(`.
- A search is not a node of `Expr`. `Subscription` and the query functions get it as a separate value. So the in-memory evaluator cannot be called on a match: the same position as `RowRule` against `Expr` in part 1b.
- **What another engine must add.** An engine outside SQLite gives no objects, does its work in `index`, and cannot give a SQL condition. Its `condition` would need a second answer, a list of ids, which the data core binds as `r."id" IN (...)` beside the rule. Part 1d does not build that answer: no code would use it. Such an engine also commits apart from SQLite, so the guarantee of 10.2 would need a new proof.

## 13. Versions, and what part 1d touches

- The protocol version becomes 6: `sub` gains `search`, and a row can have `_snippets`. `MIN_PROTOCOL_VERSION` becomes 6.
- `formatVersion` becomes 5.
- No reader of an older form stays.

| Place | Change |
|---|---|
| `ferrobase-data`: `search.rs` (new) | The types, the trait, the reading of the user's text, `Fts5Engine` |
| `ferrobase-data`: `schema.rs` | `search` of a compiled collection and its checks |
| `ferrobase-data`: `database.rs` | The query functions take a search; `recursive_triggers`; `ResumeRefusal::Search` |
| `ferrobase-migrate`: `ddl.rs`, `shape.rs`, `read.rs`, `compare.rs`, `generate.rs` | The `_doc` layout, the search objects, the rows of 7.2 |
| `ferrobase-sync`: `protocol.rs`, `server.rs`, `limits.rs` | `search` on `sub`; a search subscription is `Tracking::Queried`; the limit of 10.4 |
| `ferrobase`: `data_command.rs`, `main.rs` | `data reindex` |
| `client/`: `schema.ts`, `search.ts` (new), `protocol.ts`, `connection.ts`, `index.ts` | The `search` option and its types; `ferrobaseSearch`; the frames |
| `example/` | `search: { fields: ['title'] }` on `notes`, its migration, a search box on the page |
| The main design, sections 4, 5 and 12; the README | The state of part 1d; `search` |

## 14. Constants

| Name | Value | Where |
|---|---|---|
| `MAX_SEARCH_FIELDS` | 8 | `ferrobase-data`; `client/src/schema.ts` |
| `MAX_SEARCH_TEXT_BYTES` | 256 | `ferrobase-data`; `client/src/search.ts` |
| `MAX_SEARCH_TERMS` | 16 | `ferrobase-data` |
| `MIN_PREFIX_CHARS` | 2 | `ferrobase-data` |
| `MAX_SNIPPETS`, `MAX_SNIPPET_TOKENS` | 2, 64 | `ferrobase-data`; `client/src/search.ts` |
| `MAX_SEARCH_SUBSCRIPTIONS` | 8 for each connection | `ferrobase-sync` `Limits` |
| `MAX_SEARCH_OPS` | 5 000 000 progress-handler operations for each answer of a search (8.7) | `ferrobase-data`; `ferrobase-sync` `Limits::search_ops` |
| `DEFAULT_SEARCH_LIMIT` | 50 | `client/src/search.ts` |
| `PROTOCOL_VERSION`, `MIN_PROTOCOL_VERSION` | 6, 6 | `ferrobase-sync`; `client/src/protocol.ts` |
| `FORMAT_VERSION` | 5 | `ferrobase-data`; `client/src/schema.ts` |

## 15. Error codes

| Code | Sent as | Meaning |
|---|---|---|
| `invalid_search` | `error` with the sub's id; a `FerrobaseError` of the client | The collection has no search index. `search` came with `keys`, `expand` or `until`, or without `orderBy` or `limit`. The text is longer than 256 bytes, has a NUL, or has more than 16 pieces. A name of `fields` or `snippets` is not a field of the index, or is there two times. `fields` is empty. More than 2 snippets. `tokens` is outside 1 to 64. |

`too_many_subscriptions` gains one cause: more than 8 subscriptions with `search` on a connection. `too_many_rows` and `invalid_order` apply as for any `sub`. `too_many_rows` gains one cause: a search that passes its budget (8.7), with the new limit name `"limit": "search"` and the message "the search reads too many rows; narrow the search". A schema error of 5.2 fails `serve`, `build` and `migrate`, with the file and the reason, as every schema error.

## 16. Proof

Each bullet becomes a test. No test asserts an upper bound of a time, polls with a deadline or sleeps: a test waits for a frame, for the `commit` of its last write, or for a promise.

- **Facts (Rust, `fts_facts.rs`):** each row of 4.1 that a probe proved, as an assertion on the bundled SQLite. The costs of F11 are printed, not asserted. F12 is asserted by counts of virtual-machine steps: the `EXISTS` form for 3 ids runs fewer than 1 % of the steps of the `IN` form, and the reverse for all rows and a rare word.
- **Builder (vitest):** the compiled output of `search`; each refusal of 5.2; type tests (`expectTypeOf`): a wrong field name, a non-text field and `ferrobaseSearch` on a collection without search are type errors.
- **Schema (Rust):** each refusal of 5.2 names the collection and the field.
- **Generator, fixed cases:** one test for each row of 7.2, with the file compared to an expected file.
- **Generator, property test:** the test of part 1a, with `search` in the random schemas (added, removed, changed, with other changes of the table). After `up` and after `down`: the shape equals the wanted shape, the rows keep their values, `integrity-check` passes for each index, and a second run reports no changes.
- **Runner:** the start-up check refuses a database whose search objects differ from the schema (a missing trigger, another tokenizer). A package migration that adds a trigger to a core table still fails.
- **The index follows the rows (Rust, proptest):** random batches through the writer (insert, update with and without a change of an index field, delete, a cascade, a `setNull`), raw SQL in a `with_writer` closure (also `INSERT OR REPLACE` and an update of `id`), and a failed batch. After each: `integrity-check` passes.
- **The reading of the text:** the table of 8.3 as fixed cases. A property test: for any text of at most 256 bytes without NUL (random Unicode, quotes, `-`, the operators of FTS5), the statement runs with no error.
- **Match against a model (Rust, proptest):** rows whose text is words of a small alphabet with single spaces; random searches (terms, phrases, excluded terms, a prefix, `fields`). A model in the test splits at spaces and decides each row. The `IN` form over all rows equals the model, and the `EXISTS` form for random ids equals the model. Run for `words` and, with terms of 3 or more characters, for `trigram`.
- **Rules (Rust, proptest; the security proof):** random read rules (also with `exists`), field read rules on fields that are not in the index, users, rows and searches. The rows of the search equal the rows of `Database::query` for that user and filter, kept by the model matcher: same ids, same projected rows. So no row outside the read rule and no hidden field is in a search. Fixed tests: a row that matches and that the user cannot read is absent; the answer has no key other than the fields, `_version` and `_snippets`; `too_many_rows` counts readable rows only.
- **Feed (Rust, protocol-level property test with a model client):** subscriptions with `search` (with a filter, a window, a dependent collection), random batches by random users: a change of an index field, of a filter field, of a rule field, a delete, a cascade, a move across the window's end. When the stream is idle (the `commit` of the last write), the model client's rows equal the snapshot statement for that user. The test counts `insert`, `update` and `delete` frames and asserts that each happens.
- **Reconnect:** a `sub` with `search` and `since` on a resumed connection gets a `snapshot`.
- **Limits:** each cause of `invalid_search`; the 9th search subscription; `limit` 1001.
- **Budget (8.7):** with a small budget, a word under it passes and a word over it gives `too_many_rows` with `"limit": "search"`; the operations counted at the stop are the budget plus one interval (an assertion on the count, not on a time; a short read is never asserted to an exact count, see 8.7); the budget counts the two statements of a snapshot together; a rule that refuses most rows does not let a search read past it; the id query is not affected; a live search whose full query passes it ends with the error.
- **Snippets:** the split into plain and hit parts; a field left out by `fields`; a null field has no key; a change of the text gives an `update` with the new snippet.
- **Engine seam:** a test reads the Rust sources and fails when ` MATCH `, `fts5(`, `tokenize=` or `snippet(` is in a file other than the engine's.
- **Command:** `data reindex --check` passes on a good index and exits 1 after a test drops a trigger and changes a row; `data reindex` then repairs it.
- **Client (vitest, against the real server):** a `ferrobaseSearch` collection shows the hits; another connection edits a title, and the row enters and leaves; `utils.search` replaces the rows with no empty state between (the test records every state of the collection); a reconnect (the test closes the socket from the server side) keeps the rows and then equals a new snapshot; a snippet; a text with no term sends no `sub` (the socket log shows none).
- **Browser (Playwright, `e2e/`):** Alice types in the search box of the example and sees her matching notes and not Bob's private note with the same word; Bob renames a public note, and it enters Alice's list. No console error.

## 17. Decisions

`Owner`: hard to reverse, sensitive for security, a public format, protocol or schema form, or a product choice. `Ruling`: easy to reverse; the owner can veto.

| # | Decision | Options | Choice | Why | Cost if wrong | Mark |
|---|---|---|---|---|---|---|
| 1 | The form of the declaration | (a) `search: { fields, analyzer, prefixIndex }` on the collection, one index; (b) a mark on each field, `text({ search: true })`; (c) a kind of `indexes`; (d) several named indexes | (a) | The fields have an order and share options; `fieldRules` and `indexes` are on the collection too. One index keeps the wire and the limits small. Three analyzer names keep FTS5 out of `schema.ts`. | Each `schema.ts` with search changes; a second index for one collection needs a new form and a name on the wire. | Owner |
| 2 | The form on the wire | (a) a member `search` of `sub`, joined by "and"; (b) an operator `_match` anywhere in the filter tree | (a) | A match cannot be evaluated in memory, so it must not be an `Expr`. One match at the top is the form that an engine outside SQLite can serve. It can ask for snippets. | A search under `_or` or `_not` needs protocol 7. | Owner |
| 3 | The text that a user types | (a) the FTS5 query language; (b) terms, quoted phrases, `-term`, an optional prefix; every text is valid | (b) | (a) makes a syntax error of `"`, `AND` and `-`, lets a user write costly queries, and ties the apps to FTS5. | Users who want `OR` or `NEAR` cannot write them; a later grammar must keep these texts valid. | Owner |
| 4 | Rank and count | (a) `bm25`; (b) a rank from the row alone, by an FTS5 function in unsafe code; (c) no rank and no count in part 1d | (c) | (a) leaks (9.4). (b) breaks the rule of no unsafe code. Most lists order by time. | Apps with many matches for one text have no relevance order until a later part. | Owner |
| 5 | A field with a read rule in an index | (a) refuse; (b) one index query for each set of visible fields | (a) | Safe by construction; the same rule as a unique index and an aggregate. | A protected field cannot be searched; an app puts a searchable copy in a field without a rule. | Owner |
| 6 | The time of a search | (a) accept that it tells how common a word is; (b) pad or bound the time | (a) | Every index scan under a rule has it; padding is costly and not complete. | A user learns the rough frequency of a word in rows that the user cannot read. | Owner |
| 7 | The client API | (a) `ferrobaseSearch`: a read-only collection of rows with `utils.search(text)`; (b) a collection of hit ids that the app joins to the base collection; (c) a match in the `where` of a live query | (a) | One collection gives the list. (b) needs a join in each app and a second round trip. (c) is not possible today (11.4). | An optimistic write is not in a search; a change to (b) changes each app's search code. | Owner |
| 8 | The key between a row and the index | (a) the implicit rowid; (b) `_doc INTEGER PRIMARY KEY` on tables with search; (c) `_doc` on every table; (d) a map table | (b) | (a) is not stable by the documentation (F7). (c) rebuilds every table of every app. (d) is one more table and write. | Adding or removing `search` rebuilds the table one time. A move to (c) is one generated migration. | Ruling |
| 9 | Where the index text is | (a) external content; (b) FTS5's own copy; (c) contentless with delete | (a) | No second copy of the text; snippets work. (c) has no snippet. | (b) doubles the text; the change is a new index of the same name. | Ruling |
| 10 | What keeps the index equal | (a) triggers; (b) statements of the writer from the captured changes | (a) | Triggers run for every write path, with the exact old values, in the transaction. (b) misses `with_writer` and migrations. | A trigger is hidden work in each write; (b) can replace it behind `SearchEngine::index`. | Ruling |
| 11 | `REPLACE` | (a) `recursive_triggers = ON`; (b) refuse `REPLACE` in raw SQL | (a) | The index stays right whatever SQL a package writes. | N1 finds a side effect; then (b). | Ruling |
| 12 | The update trigger | (a) with `WHEN` on a change of an index field; (b) always | (a) | The writer sets every field in each update (F5). | None known. | Ruling |
| 13 | The names of the objects | (a) `_<table>:fts`; (b) `_fts_<table>` | (a) | (b) lets the table `p_a_data` meet the shadow table of `p_a`. The `_` keeps the capture and the shape reader away. | A rename is a generated migration. | Ruling |
| 14 | The prefix index | (a) on by default, with `prefixIndex: false`; (b) off by default; (c) no option | (a) | Search while the user types is the common UI. The index costs 57 % more space and 52 % more fill time in the probe (F11). | Large tables pay for an index that they do not use until the developer turns it off. | Ruling |
| 15 | A table rebuild of a collection with search | (a) always drop, make and fill the index; (b) keep the index when the index fields do not change | (a) | One tested path; a rebuild is rare. | A slower migration; (b) is an optimization inside the generator. | Ruling |
| 16 | When an index is filled | (a) in the migration transaction; (b) in the background, with a state "not ready" | (a) | The index is never partial, and no query can see a state between. | A large table makes the start, and the write pause of a restart, long (F11). (b) is a later part. | Ruling |
| 17 | How the shape compares search objects | (a) the normalized stored SQL; (b) parsed options | (a) | The comparison of `CHECK` text exists; a hand-written equal index passes. | A change of the canonical text is a migration for each app. | Ruling |
| 18 | The two SQL forms | (a) `IN` for all rows and `EXISTS` for ids; (b) one form | (a) | Each form is more than 1000 times cheaper than the other in its case (F12). | Two forms to keep equal; a differential test does it. | Ruling |
| 19 | A live search | (a) by query, as a dependent collection; (b) in memory with a second tokenizer; (c) a one-time query | (a) | Exact, and the path exists with its property test. (b) can disagree with FTS5. (c) gives a stale list. | One id query for each live search and commit; a later part can skip most. | Ruling |
| 20 | Reconnect of a search | (a) a snapshot; (b) a delta | (a) | The server needs `sent`. | More rows on a reconnect; a search list is short. | Ruling |
| 21 | A search needs `orderBy` and `limit` | (a) required; (b) optional | (a) | A common word would end with `too_many_rows`. | An app that wants all matches pages by a larger limit. | Ruling |
| 22 | A term with no letter or digit | (a) ignored; (b) no row matches | (a) | What FTS5 does with terms joined by a space (F15); a user who types `c++ - fox` gets the rows of `c` and `fox`. | None known. | Ruling |
| 23 | The shortest prefix | (a) 2 characters; a shorter last term is a whole word; (b) 1 character | (a) | A prefix of 1 character reads a large part of the index. | The first key press shows only exact words. | Ruling |
| 24 | Snippets | (a) FTS5's `snippet()`, sent as a list of plain and hit parts; (b) text with marks; (c) none | (a) | Reads the row only, so it leaks nothing. A list cannot be taken for markup. | A value with U+0001 or U+0002 splits wrong. | Ruling |
| 25 | The limits | 256 bytes, 16 terms, 8 fields, 2 snippets, 8 live searches for each connection | as listed | Each bounds one statement or one frame. | A constant changes. | Ruling |
| 26 | The engine interface | (a) the trait of section 12, with a SQL condition only; (b) also an id-list answer now | (a) | No code would use (b). | A second engine adds the second answer and its tests. | Ruling |
| 27 | `expand` and `agg` with a search | (a) not in part 1d; (b) both | (a) | Each is a new path through the server with its own tests; neither blocks a search list. | A count of matches waits. | Ruling |
| 28 | The repair command | (a) `data reindex` with `--check`; (b) none | (a) | An operator can prove and repair an index after work with another tool. | One more command. | Ruling |
| 29 | Logs | (a) no search text in a log or an error message; (b) log it | (a) | A search text is private. | Harder debugging. | Ruling |
| 30 | A `trigram` term of 1 or 2 characters | (a) valid, ignored, and named in the snapshot's `ignored`; (b) `invalid_search`; (c) ignored with no sign | (a) | "Every text is valid" (8.2) stays true, and the user is not misled: the app can say why `-ox` excluded nothing (F25). | One member of the snapshot frame. | Ruling |
| 31 | The cost bound of a search | (a) a budget of 5 000 000 progress-handler operations for each answer, then `too_many_rows`; (b) a bound in milliseconds; (c) no bound | (a) | A count that does not depend on machine speed; the simple form (8.4) is correct for every case. (b) gives different answers on different machines and under load. (c) lets one common word hold a reader for seconds (N2). | A very common word in a large collection gives `too_many_rows` until the index walk is built (section 2). `too_many_rows` tells that a word is in more than about 200 000 rows (9.5). | Owner (2026-12-07: "1d ships the simple form for now") |
| 32 | The form of a search statement | (a) the 8.4 form only in part 1d; (b) a choice for each search between the 8.4 form and an index walk | (a) | (b) needs a choice on the server and a bare window range, which changes the window code that part 2a shares. | A common word with an indexed order costs about 300 times more than the walk would (measured); a later part adds (b). A wrong choice in (b) costs more than 10 000 times (measured), so (b) needs its probe and its own budget. | Owner (2026-12-07: "1d ships the simple form for now") |
| 33 | Double-quoted text in SQL | (a) off on every connection of the data core (`SQLITE_DBCONFIG_DQS_DML` and `SQLITE_DBCONFIG_DQS_DDL` = 0); (b) SQLite's default: `"x"` is the text 'x' when no column `x` exists | (a) | With (b), a migration that rebuilds a table and copies a missing column copies the column's name as text and applies with no error: a silent wrong copy is data loss. With (a) it is the error `no such column`. One function opens every connection (`ferrobase_data::connection`: the writer, the readers, the migration commands, the scratch connections of the checks, and the tests); `clippy.toml` (`disallowed-methods`) refuses every other call of rusqlite's open functions, also through an alias, and clippy runs with warnings denied. | An SQL text of an app or a migration that writes a text value in double quotes fails; it must use single quotes. | Ruling |

## 18. Open decisions for the owner

1. **The declaration** (decision 1). Is one index for each collection, declared on the collection, with the analyzers `words`, `english` and `trigram`, the right form? Recommendation: yes.
2. **The wire** (decision 2). Is a `search` member of `sub`, with no match inside the filter tree, enough? Recommendation: yes.
3. **The text** (decision 3). Terms, phrases and `-term` only, with no `OR`? Recommendation: yes; add operators only when an app asks.
4. **Rank and count** (decision 4). Ship part 1d with no relevance rank and no count of matches? Recommendation: yes. The other way is to allow one small crate with unsafe code for an FTS5 function that ranks from the row alone.
5. **Field read rules** (decision 5). Refuse a protected field in an index? Recommendation: yes.
6. **Time** (decision 6). Accept that the time of a search tells how common a word is? Recommendation: yes, and write it in the README.
7. **The client** (decision 7). A read-only collection of rows with `utils.search`, apart from the base collection? Recommendation: yes; the spike N4 decides between `utils.search` and one collection for each text.

## 19. Known limits

- A search has no relevance order and no count of matches.
- A field with a read rule cannot be searched.
- An optimistic write is not in a search collection before the server confirms it.
- `words` and `english` do not split Chinese, Japanese or Korean text into words. `trigram` cannot find a text of 1 or 2 characters: such a term is ignored, also after `-`, and the snapshot names it in `ignored` (8.2). `ß` does not match `ss`.
- A first `search` on a collection with rows rebuilds its table and fills the index at the next start. The start is longer by the time of 7.3.
- An index with `prefixIndex` on random text was larger than its table in the probe (F11). Text with a Zipf distribution of words (section 21.1) gives a smaller index than random text, but with short words it is still larger than its table: 201 MB for a table of 104 MB with the prefix index, 95 MB without it, 297 MB with `trigram`.
- The time of a search depends on all rows that match, also the rows that the user cannot read (9.5).
- A word in more than about 200 000 rows of a collection (more than about 20 % of 1 000 000 rows) gives `too_many_rows`, whatever the order and the limit (8.7). A longer text with a rarer term passes. The index walk of section 2 is the later improvement.
- The budget counts SQLite's operations, not FTS5's own work in C and not time (8.7).
- A window of a search grows with inserts into its range, as every window (part 2a, section 20).
- Each live search costs one id query for each commit that changes its collection.
- An operator who writes to the database with another tool, with the triggers dropped, makes the index wrong. `ferrobase data reindex --check` finds it.

## 20. Corrections made with the plan (2026-12-07)

The plan `docs/plans/2026-12-07-data-core-1d-fts.md` found these defects. Each is corrected above.

| Section | Was | Is | Why |
|---|---|---|---|
| 5.2 | The schema check refuses `search` on a core collection from a package | The runner's guard covers the case | A compiled schema of a package cannot name a core collection (`Schema::from_compiled` makes each name in the package), so no input reaches such a check |
| 7.2 | A dropped collection: `DROP TABLE "_<t>:fts"`, then the table | Three `DROP TRIGGER`, the virtual table, the table | The same section says that the triggers are dropped before the virtual table, always. One order is one code path |
| 12 | The trait gives the fill and the drop only with a `SearchIndex` | The method `names(table)` | The down of a migration is written from the old shape, and the shape reader must know the names of the search objects; both have a table name and no `SearchIndex` |
| 12 | The writer calls `index` in the write transaction | Part 1d has no call | The `Change` values exist only after the commit (`to_changes`), and a call that does nothing has no proof in section 16. The owner can veto (ruling B of the plan) |
| 12, 16 | The seam test looks for `MATCH`, `fts5`, `tokenize`, `snippet(` | ` MATCH `, `fts5(`, `tokenize=`, `snippet(` | The first three words are in existing files: `lex::tokenize` of `ferrobase-migrate` and the keyword list `SQLITE_KEYWORDS` |
| 4.1 | F12: the `IN` form ran 519 543 steps | 519 544 | The test of Task 1 measured 519 544 |
| 8.2, 17, 19 | "A row matches when it holds every term and no excluded term" | With `trigram`, a term of 1 or 2 characters is ignored, and the snapshot names it in `ignored`; decision 30 | F25: FTS5 ignores such a term, also after `NOT`, so the old sentence was false for `trigram` |
| 4.2, 8.7, 2, 10.4, 11.1, 14, 15, 17, 19 | N2 open; "the time is acceptable"; the client's default limit 100 | N2 false; a budget of 5 000 000 progress-handler operations for each answer of a search, then `too_many_rows` with `"limit": "search"` (decision 31); the 8.4 form only, the index walk later (decision 32); default limit 50 | The measurement of Task 2 and its follow-up (the facts file) |

The plan also adds three facts to Task 1 that this spec does not have: F23 (what the authorizer sees for a write to a table with an index), F24 (`REPLACE` and the pre-update hook), F25 (a `trigram` term of fewer than 3 characters beside other terms). For N2 it first used a limit of 1000 ms for the two statements; the measurement replaced it with the budget of 8.7, in operations.

## 21. Changes made during the build

The plan `docs/plans/2026-12-07-data-core-1d-fts.md` built part 1d in 23 tasks. The facts file `docs/plans/2026-12-07-data-core-1d-fts-facts.md` has the tests and the numbers of each fact below.

### 21.1 The answers of the spikes and of the new facts

| Fact | Answer |
|---|---|
| N1 | **True.** `PRAGMA recursive_triggers = ON` (`search::WRITER_PRAGMAS`) runs on the writer connection, after each `with_writer` closure that turned it off, before each migration transaction, and on the connection of `data new-id` and `data reindex`. Every test of the workspace that passed before passed after (2058 before, 2062 after with the new tests). |
| N2 | **False.** A word in 50 % of 1 000 000 rows took 1.5 s (15 million virtual-machine steps) for one snapshot, whatever the order and the limit. The budget of 8.7 replaces the bound in time (decisions 31 and 32). |
| N3 | **False as stated; true with four copy rules.** The copy was right, but the generator asked for a decision for `_doc` and offered it as a rename target. The rules: `_doc` is never a gone column, never a rename target, is copied when both tables have it, and is never addable in place. The property test of the generator covers search added, removed and kept. |
| N4 | **True.** A TanStack DB 1.0.0-rc.1.6 collection keeps the `utils` object of its options, with its type, and a sync can replace all rows in one transaction after ready. `ferrobaseSearch` is one collection with `utils.search`. |
| F23 | The authorizer sees the `Insert` of a trigger on `_<t>:fts` with the trigger as its accessor, and the statements of FTS5 itself (on `_<t>:fts_data`, `_idx`, `_docsize`, `_config`, the content table) with no accessor, each time FTS5 prepares them again: at the first use, after any DDL, and after the authorizer is installed again. An allow-list authorizer must allow them at any time (section 21.3). |
| F24 | `INSERT OR REPLACE` reports a delete and an insert to the pre-update hook. The new row has another `_doc`, and the index stays right. |
| F25 | With `trigram`, a term of fewer than 3 characters matches no row alone, and is ignored beside other terms and after `NOT`. Decision 30 and the `ignored` of the snapshot follow from it. |
| F11, again | Text with a Zipf distribution of words (the word of rank k has the weight 1/k), 200 000 rows of 105 short made-up words, a table of 104 MB: the fill took 21.6 s and added 201 MB with the prefix index, 11.1 s and 95 MB without it, 31.2 s and 297 MB with `trigram` (`fts_measure.rs`, `the_size_of_an_index_on_text_with_common_words`; the build machine was under load). The example has too few notes to measure, so this text stands for it. |

### 21.2 Rulings of the build that changed the design

- **The budget (decisions 31 and 32).** A budget of 5 000 000 progress-handler operations for each answer, then `too_many_rows` with `"limit": "search"`; the 8.4 form only; the client's default limit 50. The owner accepted it on 2026-12-07.
- **The count of the budget has no reset (8.7).** FTS5 keeps its own prepared statements, and their step counts carry over from earlier runs, so the count at a stop is exact and the count of a short read is not. A test never asserts an exact count of a short read.
- **`ignored` (decision 30).** A `trigram` term of 1 or 2 characters stays valid text and is named in `ignored`; the client gives it as `utils.ignored()` and as the 5th argument of the connection's `onSnapshot`.
- **An emoji is a token** in `words` and `english` (8.2), so `hasTerm` of the client takes a text of emoji only as a text with a term.
- **A text whose terms are all ignored** gives no statement and no row (`has_term` is false), as a text with no term.
- **The shape reader reads every `_` virtual table**, as a search object of its table or as a schema object, not only the names that look like an index. The migrate crate does not depend on the engine's naming.
- **The type of the search fields** (5.3): the default of the type parameter is `string`, not `never`; `core.users` says `never`; a handle typed as "any collection", or with the wide type `string`, gives `never`, so `ferrobaseSearch` refuses it. `search: undefined` in a schema is accepted.
- **A lone surrogate is `invalid_search`** in the client (8.1): it has no UTF-8 form, and the server would refuse the whole frame with `invalid_message`.
- **A sync after a cleanup** starts with the text of the shown rows, not with `options.text`.
- **Double-quoted text is off (decision 33).** Each connection that the data core opens has `SQLITE_DBCONFIG_DQS_DML` and `SQLITE_DBCONFIG_DQS_DDL` off. A migration that copied a missing column applied with no error before; now it fails with `no such column`. One module (`ferrobase_data::connection`) opens every connection, and `clippy.toml` (`disallowed-methods`) refuses every other call of rusqlite's open functions, also in tests.
- **`data reindex` makes the objects again from the schema** (7.4, ruling of 2026-12-10). It takes `--app`. The check compares the virtual table, the triggers and the shadow tables with the schema, then the content; it writes nothing, also beside a WAL that a crash left (no checkpoint on close, exclusive locking mode). The repair removes every object of the index (`IndexNames::reset`, which first drops `_config` and makes it again with only the version, as FTS5 cannot drop its table without a valid one; before it, `rebuild_index` removes an object of another type, such as a view, that has the name of a shadow table), makes them again and fills the index, each index in its own savepoint. Each index gets `ok`, `differs` with the reasons, `reindexed` or `error` with the message, and the worst result gives the exit code. `IndexNames` gained `shadow_tables` and `reset`. `index_is_intact` takes `SQLITE_CORRUPT` and `SQLITE_CORRUPT_VTAB` as "differs".
- **The protocol.** `origin/main` was at protocol 5 when Task 17 started, so this branch set 6. Two other branches also set 6 (21.3, "Protocol 6"): the merges keep one version 6 with the three lists of additions.
- **The health of a search recovers** (final review, 2026-12-10). An error that ends the live search stays in `health.failureReason` until the snapshot of another text replaces the rows, or a text with no term empties the collection; then the adapter calls `reportHealthy`. A later error replaces the first one, so the errors do not stack (8.7).
- **`SQLITE_DBCONFIG_DEFENSIVE` on the writer** (ruling of 2026-12-10). Part 1d sets it on the writer connection (`open_writer_connection`), and `restore_writer` sets it again after a `with_writer` closure that turned it off. With it, SQL on the writer cannot write, empty or drop a shadow table of an index; FTS5's own writes through the triggers still run. It is not in `connection::strict`: `data reindex` drops `_<table>:fts_config` and makes it again (`IndexNames::reset`) on a connection of its own, and the setting refuses that. The tests are in `crates/ferrobase-data/tests/search_write.rs`. Before this ruling no branch set it, and the authorizer of `js-runtime-3a` allows FTS5's statements on the shadow tables (21.3), so the setting is the only guard against a raw write to a shadow table.

### 21.3 What the merges with `js-runtime-3a` and `offline-2c` must do

Three branches change the same files: this branch (`fts-1d`), `js-runtime-3a` (part 3a, the JS runtime) and `offline-2c` (part 2c, offline writes). The lists below come from `git merge-tree --write-tree` of `fts-1d` (at the commit of this section) with each branch head of 2026-12-10 (`js-runtime-3a` 60321e9, `offline-2c` 204d1be), and from a search of the merged trees. Each item is a change that the merge must make. Items marked "no conflict" merge with no git conflict and fail only when a test runs.

**Conflicts that git shows.**

- With `js-runtime-3a`: `.gitattributes`, `README.md`, `client/src/protocol.ts`, `client/tests/protocol.test.ts`, `crates/ferrobase-build/src/error.rs`, `crates/ferrobase-build/src/lib.rs`, `crates/ferrobase-build/src/output.rs`, `crates/ferrobase-build/src/web.rs`, `crates/ferrobase-build/tests/fixture-routes-build-id.txt`, `crates/ferrobase-data/src/database.rs`, `crates/ferrobase-data/src/lib.rs`, `crates/ferrobase-sync/src/protocol.rs`, `crates/ferrobase-sync/src/server.rs`, `crates/ferrobase-sync/src/test_support.rs`, `crates/ferrobase-sync/tests/aggregates.rs`, `crates/ferrobase-sync/tests/envelope.rs`, `crates/ferrobase-sync/tests/protocol.rs`, `crates/ferrobase/Cargo.toml`, `crates/ferrobase/src/build_command.rs`, `crates/ferrobase/src/lib.rs`, `crates/ferrobase/src/main.rs`, `crates/ferrobase/tests/build_command.rs`, `crates/ferrobase/tests/common/mod.rs`, `crates/ferrobase/tests/serve.rs`, `docs/specs/2026-11-30-ferrobase-design.md`. Also `crates/ferrobase-js/tests/hook_rows.rs`: 3a deletes it and 1d changed it (format 5); the merge deletes it.
- With `offline-2c`: `README.md`, `client/src/protocol.ts`, `client/tests/fake-socket.ts`, `client/tests/protocol.test.ts`, `client/vitest.config.ts`, `crates/ferrobase-sync/src/protocol.rs`, `crates/ferrobase-sync/tests/aggregates.rs`, `crates/ferrobase-sync/tests/envelope.rs`, `crates/ferrobase-sync/tests/protocol.rs`, `example/app/index.tsx`, and the Babel records `crates/ferrobase-react-compiler/tests/fixture-babel-expected/` (`107.expected.txt`, `differences.json`, `events.json`). Do not merge the Babel records by hand: after `example/app/index.tsx` is merged, make them again with `node tools/regenerate-react-compiler-expected.mjs` (with `--scan` when a branch adds a file to the corpus), then write the counts and the `rust_hash` that `cargo test -p ferrobase-react-compiler --test babel_reference` asks for into `differences.json`.

**Schema format 5 (no conflict).** Part 1d reads only `formatVersion` 5 (`schema.rs`, `FORMAT_VERSION`); a compiled schema of format 4 is refused at start. The test fixtures of the other branches still write 4:

- `js-runtime-3a`, 22 files of code: the test modules of `crates/ferrobase-data/src/database.rs` and `crates/ferrobase-data/src/tx.rs`, and the tests `crates/ferrobase-data/tests/authority.rs`, `before_commit.rs`, `check.rs`, `durability.rs`, `existence.rs`, `hook_session.rs`, `raw_sql.rs`, `server_read.rs`, `transaction.rs`, `wal_ceiling.rs`, `writer_end.rs`; `crates/ferrobase-js/examples/call_load.rs`, `crates/ferrobase-js/tests/after.rs`, `load.rs`, `primitives.rs`, `support/mod.rs`; `crates/ferrobase-sync/tests/existence.rs`, `hooks.rs` (2 places); `crates/ferrobase/tests/proof_support/mod.rs`, `server_runtime.rs`. Also the text of `docs/specs/2026-12-06-js-runtime-3-design.md` (23 files in all).
- `offline-2c`, 1 file: `crates/ferrobase-sync/tests/new_database_id.rs`.

Each changes `"formatVersion": 4` to 5. A schema with no `search` needs no other change. `crates/ferrobase-data/tests/schema.rs` keeps its format 4: that test asserts the refusal.

**The code `closed` of `offline-2c` (no conflict).** In 2c, when the app closes the connection, a `sub` that has no first answer ends with the error code `closed` ("The connection was closed before the server answered"). The 2c adapters end such a load quietly: `collection.ts` ends the load with no rows and no error, and `aggregate.ts` calls `markReady()` with no groups. In 1d, `search.ts` (`refused`) gives that error to `fail()` for the first text, so the collection goes to the status `error` and TanStack DB logs each live query as an error. The merge changes `refused`: for the first text before ready, the code `closed` marks the collection ready with no rows and no error (as `aggregate.ts`), and stops it (`failed`). For a later text, the code `closed` still rejects the promise of `utils.search`: the app closed the connection that the call waits for. The merge adds a test on the fake socket for each case.

**Protocol 6 in three branches (conflict).** Each branch sets `PROTOCOL_VERSION` 6 and `MIN_PROTOCOL_VERSION` 6 from 5, in `crates/ferrobase-sync/src/protocol.rs` and `client/src/protocol.ts`. No release speaks 6, so the merges keep one version 6. Its comment lists the three sets of additions:

- 1d: the `search` member of `sub`, the key `_snippets` of a row, the member `ignored` of `snapshot`, the code `invalid_search`, and the limit name `search` of `too_many_rows`;
- 3a: the optional keys `field` and `reason` of the error of a failed `writeResult`; the write codes `rejected` (with `reason`), `server_error` and `server_busy`; the refusal code of the thin slice's hooks is gone;
- 2c: `ready.time`, the clock of the server in milliseconds.

The comment of `MIN_PROTOCOL_VERSION` has a different reason in each branch (1d: "Version 5 has no search"; 3a: "Version 5 had no `field` or `reason` in the error of a write"; 2c: "A client of version 5 cannot read `ready.time`"). The merged comment gives all three reasons. The README section of the protocol and the protocol tests (`crates/ferrobase-sync/tests/protocol.rs`, `client/tests/protocol.test.ts`) keep the tests of each branch.

**Connections that clippy refuses (no conflict).** `clippy.toml` (decision 33) refuses every call of rusqlite's open functions outside `ferrobase_data::connection`. `js-runtime-3a` has 12 such calls in 8 files: `crates/ferrobase-data/src/raw_sql.rs` (1, in its test module), `crates/ferrobase-data/tests/durability.rs` (1), `hook_session.rs` (1), `sqlite_facts.rs` (5), `transaction.rs` (1); `crates/ferrobase-js/examples/pool_model/main.rs` (1) and `pool_model/writer.rs` (2). The merge changes each to `ferrobase_data::connection::open`, `open_with_flags` or `open_in_memory`. A test that needs SQLite's default settings (a fact of SQLite itself) keeps the call with `#[expect(clippy::disallowed_methods, reason = …)]`, as `strict_quotes.rs` does. A test that relied on double-quoted text then fails with `no such column` and must use single quotes.

**Raw SQL of `js-runtime-3a`.** That branch has `crates/ferrobase-data/src/raw_sql.rs`: raw SQL of server code under an allow-list authorizer, on the writer (`raw_on_writer`) or on a reader. Its function `writable` refuses a write to a table whose name starts with `_`. The facts F23 and F24 give the data for these rules; the merge adds the tests.

- **Must allow:** `INSERT`, `UPDATE`, `DELETE` and `REPLACE` from raw SQL on a collection table that has a search index. The three triggers then write to `_<table>:fts`. The authorizer sees an `Insert` on `_<table>:fts` whose inner-most trigger (`AuthContext::accessor`) is one of `SearchEngine::names(table).triggers`; this one case is allowed. The authorizer also sees, with no accessor, the statements that FTS5 runs itself: `Insert` and `Delete` on `_<table>:fts_data`, `_idx`, `_docsize`; `Read` on `_config`, `_docsize`, `_idx`; for a search with `snippet()`, a `Read` of the content table; and `Select`, `Pragma data_version` and `Function` (`match`, `snippet`, `char`). It sees them each time FTS5 prepares them again, so these actions are allowed at any time for a table that has an index. An authorizer that refuses them makes a write fail with `SQLITE_AUTH`.
- **The shadow tables stay read-only.** The authorizer cannot tell a raw write to `_<table>:fts_data` from FTS5's own write: both have no accessor. The guard is `SQLITE_DBCONFIG_DEFENSIVE`, which part 1d sets on the writer (21.2; tests in `search_write.rs`). After the merge, a test of `raw_sql.rs` asserts that a raw write, delete or drop of a shadow table is refused. The test of 3a that expects `PRAGMA writable_schema = ON` to be refused stays as it is: the authorizer refuses it at prepare, before the setting can.
- **Must refuse** (`forbidden_sql`): a statement of raw SQL that names `_<table>:fts` as the target of a write; `CREATE TRIGGER`, `DROP TRIGGER`, `CREATE VIRTUAL TABLE`, `DROP TABLE`; `PRAGMA recursive_triggers`; the functions `fts5` and `optimize`. A read of `_<table>:fts` (also with `bm25`) stays permitted: server code has no read rule.
- **`REPLACE` with `recursive_triggers = ON`:** `INSERT OR REPLACE` that removes a row runs the delete trigger, so the old words leave the index (F4). The row gets a new `_doc`. The pre-update hook reports the delete of the old row and the insert of the new row (F24); the capture merges them into one change of the id. The comment of `raw_limits` that says "recursive triggers are off" changes: the triggers of part 1d write only to the virtual table, which has no trigger, so the trigger depth is 1.
- **A write with no net change** makes no commit: the update trigger has a `WHEN` and writes nothing for equal values (F5), and a rollback takes the index back with the rows (F3).
- **`synchronous = NORMAL` and the WAL ceiling** change nothing for the index: the index pages and the row pages are in one commit.
- **The pre-update hook** of that branch must keep the test `table.starts_with('_')` before any count: the shadow tables send about 7 calls for each indexed row (F2).
- **The engine seam test** (`crates/ferrobase/tests/engine_seam.rs`) gets `raw_sql.rs` in its list of permitted files: it holds function names such as `fts5` and `snippet` in its allow-list.
- **Connections.** A connection that `raw_sql.rs` opens goes through `ferrobase_data::connection` (decision 33); clippy refuses another open (see above).

### 21.4 What part 1d does not build

- **Uninstall** (sub-project 4) drops `_<table>:fts` before its table, with the statements of `SearchEngine::names(table).drop` (the three triggers, then the virtual table). Part 1d has no code for it.
- **A backup** (part 1e) copies the shadow tables as any table. Part 1d has no code for it.
- The rest of section 2: no rank, no count, no search over more than one collection, no `expand` on a search, no second engine, and no index walk.
