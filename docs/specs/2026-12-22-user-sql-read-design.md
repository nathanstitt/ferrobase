# Read SQL as a user (`ctx.db.read`) — design

Lane `user-sql-read`, TinyCld request G13 (G76 in view). Status: design, 2026-12-22.

## 1. The need

Server code runs read-only SQL as a user. The reports of TinyCld (core reports, then all of `books`) need it on real
data: a General Ledger, a Trial Balance, a Balance Sheet and a Transaction Detail on a book of 500,000 journal lines.
Today server code has two paths, and neither fits: `db.as(user).find`/`aggregate` cannot join or group across
collections, and `db.sql` has full authority (it needs the `sql` grant, and the route `ctx.db` has no `sql`).

Speed bars (owner, binding): a report run in 1 s; each of the four long runs in 2 s; a CSV export of about 50,000 rows
in 5 s; the largest real statement is about 258,000 characters.

## 2. The API (server code)

```ts
const rows = await ctx.db.read(async (read) => {
    const lines = read.table('books/lines')            // a fragment: the rows that the user may read
    const accounts = read.table('books/accounts')
    const amount = read.field('books/lines', 'amount') // an identifier, checked against the schema
    const l = read.alias('l')                          // an identifier, checked
    const q = read.sql`
        SELECT a.code, sum(${l}.${amount}) AS total
        FROM ${lines} AS ${l} JOIN ${accounts} AS a ON a.id = ${l}.account
        WHERE ${l}.date <= ${asOf}
        GROUP BY a.code ORDER BY natural(a.code)`
    return read.all(q, { timeoutMs: 5000, signal })
})
```

- `db.read(fn)` exists on each user view: `ctx.db` of a route (the caller), `db.as(user)`, `ctx.admin.db.as(user)`. It
  opens ONE read snapshot on a reader connection, calls `fn(read)`, and ends the snapshot when the promise of `fn`
  settles (also on a throw). A view with full authority has no `read` (`unavailable_here`; full authority has `db.sql`).
  Inside an open transaction `read` throws `unavailable_here` (a hook or `db.transaction` reads on the writer; out of
  scope here).
- `read.sql` is a tagged template. It gives a fragment: the text parts are SQL text; a `${value}` is a bound value
  (null, boolean, number, string; an array or plain object binds as its JSON text, as in `db.sql`); a `${fragment}`
  (from `read.sql`, `read.table`, `read.field`, `read.alias`, `read.join`) is joined into the text. A fragment is a
  frozen object of the module; it is not a promise.
- `read.table('pkg/name')`: the rows of the collection that the read rule of the user allows; a field that a field rule
  hides from the user is null. Its columns are the fields of the collection (with `id`). Only a collection that the
  package can address (core, itself, a peer) is accepted.
- `read.field('pkg/name', 'field')`: the quoted column name; the field must exist. `read.alias(name)`: a quoted alias;
  `name` matches `[A-Za-z_][A-Za-z0-9_]{0,63}` and is not the name of a table.
- `read.join(fragments, separator)`: the fragments with the separator between them; the separator is a fragment or
  SQL text.
- An unknown collection, field or alias name throws `invalid_request` at once (the JS half knows the schema names) and
  Rust checks each name again.
- `read.all(fragment, { timeoutMs, signal })`: runs the statement, gives the rows (objects keyed by column name, the
  values of `db.sql`).
- `read.stream(fragment, { timeoutMs, signal, batch })`, also `` read.stream`…` ``: an async iterator of row batches of
  ONE statement on one cursor in the same snapshot. A stop of the iterator (`break`, `return()`, a throw in the loop)
  closes the statement. One stream at a time is open in a read.
- `read.explain(fragment)`: the rows of `EXPLAIN QUERY PLAN` (`{ id, parent, detail }`); the statement does not run.
- `read.collections()`: the collections that the statements of this read read so far: each `read.table` collection of
  a statement that ran, and each collection that its rules read (an `exists`). Sorted, no duplicates.
- New SQL functions on every connection (also `db.sql`, sync filters do not use them): `fold(text)`, the full Unicode
  case folding; `natural(text)`, a key that sorts `A-2` before `A-10` (section 8).

### 2a. Changes after the TinyCld check (controller, 2026-12-22) — these replace any other text of this file

- **`natural` (replaces section 8's definition).** A plain text key with no tie-break: `fold(text)`, then each run of
  ASCII digits is written without its leading zeros as a two-digit length and then the digits (a run of more than 99
  digits keeps its first 99); every other character stays. A run of only zeros is the length `00` with no digit (the Go
  `NaturalKey` of TinyCld: zeros trimmed, then `%02d%s`). Exact bytes: `A-0` → `a-00`; `A-000` → `a-00`; `A-007` →
  `a-017`; `A-2` and `a-02` → `a-012`; `A-10` → `a-0210`; `''` → `''`; NULL → NULL. All are in the shared vector file.
- **`fold`**: full Unicode case folding (statuses C and F), no locale. The client package exports `fold` and `natural`
  for JS too (a table made from the same Unicode data as `caseless`). One vector file of cases (JSON) is run by the Rust
  SQL tests and by the JS tests, so the two give the same bytes.
- **Scan errors** are `invalid_request`; the message names the word, the piece index and the byte position. Comment
  content is skipped; string content is compared only as a whole token. The README says: bind literal values.
- **Time.** `timeoutMs` counts the work of a statement only (prepare and `sqlite3_step`), not the time that the consumer
  waits between batches. `db.read(fn, { holdMs })`: the longest time that the read holds its snapshot, default
  120,000 ms (or the maximum when it is lower), at most the operator setting `--read-hold-max-ms` (default 600,000); past it the read ends and the next
  request gets `read_expired`. A WAL-ceiling stop round ends a read at once, running or idle; the next request gets
  `server_busy`.
- **Values.** `json_each(?)` and `json_tree(?)` over one bound JSON text are allowed, so a long list is one value
  (test: 100,000 elements).
- **Writes** are refused with `forbidden_sql`, reason `read_only`.
- **Where.** `db.as(user).read` works in a job (outside a transaction). There is no view with no user: the package
  passes a user.
- **Physical names.** Core tables stay bare (`users`, `user_groups`, `group_members`, `app_passwords`); no prefix.

## 3. How a statement is made

The JS half sends pieces, not text: `[ "text", {p: i}, {t: "pkg/name"}, {f: ["pkg/name", "field"]}, {a: "l"} ]` and
the values. Rust makes the statement:

1. Each text piece is scanned (section 5). It must end outside a string, a quoted name and a comment, and it must hold no
   parameter mark and no name of a table.
2. Each `{t}` becomes the fragment of the collection (section 4), cached for the read. Each `{p}` becomes a numbered
   parameter `?N`. The values of the fragments get their own numbers, one number for each distinct value of the read
   (the user id, the grant list), so a collection used 300 times binds its values one time.
3. The statement is prepared on the reader of the read, under the read layer of the authorizer (section 6).

## 4. The fragment of a collection

```sql
(SELECT r."id" AS "id", r."f1" AS "f1", CASE WHEN <field rule> THEN r."f2" END AS "f2", …
 FROM main."<table>" AS r WHERE <read rule>)
```

The table is schema-qualified, so a CTE of the statement cannot take its place. The rule parts are the SQL of the rule
compiler (`rule_sql.rs`, `Expr::condition_sql`), with three changes, all answered in the snapshot of the read and kept
for the read only (the answer belongs to one reader and one snapshot):

- **(i) A part that reads no row** is answered one time per read: a pure condition with no row field (for example
  `_user.role = 'admin'`) by `Expr` evaluation (three-valued), and an `exists` with no row operand by one `SELECT
  EXISTS(...)`. The answer replaces the part (`1`, `0` or `NULL`), and `AND`/`OR`/`NOT` are simplified. A field rule that
  folds to true gives the plain column; to false or unknown, `NULL`.
- **(ii) The column form of a grant rule.** An `exists` whose pairs hold exactly one row field, against a field of the
  same storage class (text or integer), with every other operand a user value or a literal, becomes one filter on that
  column. The server reads the grant one time per read: `SELECT DISTINCT o."g" FROM …` with the other pairs (and the
  join step). The part becomes `(+r."f" IN (?N, …))`, or `(+r."f" IN (SELECT value FROM json_each(?N)))` above 64
  values, or `(0)` for no value; a null in the set adds `OR r."f" IS NULL` (the pairs are null-safe). The unary `+`
  keeps the term out of the choice of the index: the plan of the table is the plan of the same statement with no rule
  (measured: without `+`, `ANALYZE` statistics turned an index search into a `SCAN`). Every other `exists` keeps the
  correlated form of `rule_sql.rs`.
- **(iii) A barrier for a correlated rule** (final review, I1). SQLite codes a term with a correlated subquery after the
  other terms of its loop. In a flattened fragment, or one with an outer term pushed into it, an outer expression thus
  runs on a row before the rule hides it, and an error of that expression (`abs(-9223372036854775808)`) tells that a
  hidden row with that value exists. A fragment whose folded rule keeps a correlated subquery (an `exists` of the
  correlated form, `_auditTarget`) ends with `LIMIT -1`. SQLite does not flatten a subquery with a `LIMIT` into an outer
  query with a `WHERE`, a join, an aggregate or `DISTINCT`, and pushes no outer term into it. The cost: an outer filter of
  such a fragment does not choose an index of its table. The mark is set after the fold: `_or` of the admin rule and a
  correlated `exists` folds to true for an admin and gets no barrier. Test:
  `read_fragment::a_hidden_row_never_reaches_an_outer_expression` (also with an index on a column that the rule does not
  read, an `exists` in `_or`, under `_not` and through a join step) and `a_fragment_with_a_true_rule_has_no_barrier`.
- **(iv) The known limit of the other fragments** (I1 residual). The column form, the `json_each` form and a pure rule
  have no barrier. An outer query can read the table through an index that does not hold the rule column. Then SQLite
  (3.50.2) codes the outer terms that the index covers before the rule term, and an outer expression can run on a hidden
  row. Its error tells that the row exists. It never gives a value of a hidden row as a row. A barrier on every fragment
  with a rule that is not true was measured: it stops the push-down of the outer terms, `read_plans` gets a new
  `SCAN l` of `lines`, and the report run of the covering-index variant took up to 1,270 ms (bar 1 s). So these
  fragments keep the push-down. Server code has full authority, so this limit does not give it more access than `db`
  gives. Test (documented behavior): `read_fragment::an_outer_error_can_tell_a_hidden_row_of_a_fragment_with_no_barrier`.
- The whole fragment is built from validated schema names only.

## 5. No table except through `read.table`

The text pieces come from server code. The scan of the text (Rust, on the bytes, not a full SQL parser) is
conservative:

- It knows the ends of `'…'` (with `''`), `"…"` (with `""`), `[…]`, `` `…` `` (with ` `` `), `X'…'`, `-- …` and `/* … */`.
  A piece must end in plain text; so a fragment always starts and ends on a token boundary and is never inside a
  string, a name or a comment.
- It refuses a parameter mark outside a string: `?`, `:x`, `@x`, `$x`, `#x`. Every value is bound by Rust.
- It refuses each word (a run of `[A-Za-z0-9_$]` and bytes ≥ 0x80) and each quoted name and string content that equals,
  in ASCII case, the name of a table or view of the database (also `sqlite_*` and each `_*` name). A CTE, an alias or a
  column with such a name is refused too: that is the price of a check that needs no parser.
- The read layer of the authorizer (section 6) also refuses a read of a table that no fragment of the statement holds.

So a statement reads a table only through a fragment, and each fragment holds the rule of the calling user.

## 6. Read only

Two locks, both at the SQLite level:

- The reader connection has `PRAGMA query_only = ON` (all readers have it now).
- The read layer of the authorizer chain (beside the guard of the auth tables): it allows `SELECT`, `READ` of a column of
  a table that a fragment of the statement holds, `RECURSIVE`, and `FUNCTION` of a name on the allow-list
  (`ALLOWED_SQL_FUNCTIONS` with `fold` and `natural`). It refuses every other action: each write, `PRAGMA` (also
  `pragma_*`), `ATTACH`, `DETACH`, `ANALYZE`, `REINDEX`, each `CREATE`/`DROP`/`ALTER` (also `TEMP`), the statements of a
  transaction and a savepoint, `load_extension` and every function not on the list.
- `sqlite3_stmt_readonly` must be true, and the text must be exactly one statement (`VACUUM` has no authorizer call and
  is not read-only).

The private auth tables stay refused by the guard layer. `users` is a collection: its fragment has its read rule and
field rules like any other (accepted by the controller); a test proves that a hidden field of `users` (`email`) is
null for a user who is not a manager.

## 7. The read session

`Database::begin_user_read(user, scope)` gives a `UserRead` handle. A dedicated blocking task owns one reader for the
life of the read (`BEGIN DEFERRED`; the snapshot starts at the first statement, which is the first grant read or the
first statement). Requests (`all`, `explain`, `open`, `next`, `close`, `cancel`, `end`) come over a channel. The task
rolls back and gives the reader back to the pool when the handle is dropped, at `end`, at the end of the call, or at a
stop round.

- **Stop rounds (spec 8.10).** A read holds the WAL while it is open, also between statements (a route that streams its
  answer to a slow client). So the read is in the registry of running reads for its whole life: a stop round interrupts
  its statement, and also ends a read that is between statements; its next request gets `server_busy`.
- **Limits.** A statement runs at most its `timeoutMs` (1 to 30,000 ms; default 30,000; the setting
  `HookLimits::read_statement`); the progress handler stops it (`hook_timeout`, reason `read_statement`). `signal`
  interrupts it (`aborted`). A read is also bound by the limits of its call. A call has at most 4 open reads.
- **Sizes.** Text from server code: at most 512 KiB; the made statement: at most 2 MiB (`SQLITE_LIMIT_SQL_LENGTH`).
  Bound values: at most 32,766 in one statement, the fragment values included (`SQLITE_LIMIT_VARIABLE_NUMBER`).
  `read.all`: no fixed row count (owner: no artificial limits for reports). Its JSON answer is at most the memory limit
  of the call (else `too_many_rows`, with a message that names `read.stream`); `SQLITE_LIMIT_LENGTH` of the read has
  the same bound. The memory limit of a call becomes a setting: the manifest field `routeMemoryMb` (a whole number of
  MiB, at least 1) raises it for each call of the routes and the `rpc.define` functions of the package, up to the operator maximum `--call-memory-max-mb`
  (`serverCode.callMemoryMaxMb`, default 256 MiB, clamped to the range from `--shared-call-memory-mb` to the memory of
  the whole places of a thread, `floor(--shared-thread-memory-mb / --shared-call-memory-mb) * --shared-call-memory-mb`). A value below the memory of a call is raised to it. The default of a call stays 16 MiB, and jobs, `after` hooks, registry functions,
  listeners and function rules of channels keep it. A raised call takes `ceil(routeMemoryMb / call memory)` places of its shared thread. A package
  operation above the maximum is refused (`route_memory_above_maximum`); at the start a stored value above it is cut,
  with one `error` line (`route_memory_cut`). The full rules are in section 6.5a of
  `docs/specs/2026-12-06-js-runtime-3-design.md`. 50,000 rows of 7 columns take 23 MiB of JS heap, so a large
  result streams or raises the limit of its routes and functions. `read.stream`: no row limit; a batch has at most `batch` rows (1 to 1,000,
  default 500) and at most 1 MiB.
- **The crossing.** Rows cross as JSON (the `db.sql` form) in this plan. Native assembly of rows in Rust (G76) is the
  next step only if a measurement shows the JSON path in the way of a bar (section 10).

## 8. `fold` and `natural`

- `fold(text)`: the full case folding of Unicode (`CaseFolding.txt`, status C and F; `ß` → `ss`), the crate `caseless`
  (already in the lock). Null gives null; a non-text value is folded as its text. Deterministic.
- `natural(text)`: a text key. Each run of ASCII digits becomes its value without leading zeros, after one character for
  its length (`'1'`…`'9'`; `':'` and the length again for 10 digits and more), so a shorter number sorts first; other
  characters stay. Then U+0001 and the original text follow, so `A-02` and `A-2` are distinct and ordered (leading
  zeros first) and the key is total. Deterministic. `natural(fold(x))` sorts without case.

## 9. Statistics and plans

- **The rule keeps index use.** Tests run `EXPLAIN QUERY PLAN` on ledger-shaped statements and assert that the plan
  has no `SCAN` of a large table and no `AUTOMATIC` index that the same statement with no rule does not have, with and
  without `ANALYZE` statistics.
- **`ANALYZE`.** The server runs `PRAGMA optimize` (with `analysis_limit = 1000`, so the cost is bounded) on the writer:
  after the migrations at each open, and once a day. Each run writes a log event. Plans with and without statistics are
  both tested, because a new database has none. A test also proves that the main query shapes of sync and of the rule
  compiler (a subscription snapshot and delta, a window, an aggregate, a rule with `exists`) keep their index plans
  when statistics are present (condition of the controller).
- **`EXPLAIN QUERY PLAN` for server code:** `read.explain`, always on (it shows table and index names, no row values).

## 10. Measurement (release, macOS, `crates/ferrobase-js/examples/user_sql_bench.rs`)

Two runs; the machine had a load average of 40 to 230 on 14 cores (other lanes), so the times are high and noisy. The
numbers are run 2 (load 40 to 120); run 1 was up to 3 times slower in each part, with the same order.

Data: `books_lines` 547,500 rows (500,000 in the reader's company), `books_entries`, `books_accounts` (300 per
company), `books_members` (the grant). Rule of each collection: "role is admin, or a member row has the company of the
row and the user"; `memo` of a line has a field rule "role is admin or accountant". Forms: none (no rule, the floor),
naive (the rule compiler of today), folded (i), in-sub (i + an `IN` subquery), in-list (i + (ii), grant read one time),
in-list+ (in-list with the unary `+`, the chosen form).

| ms, prepare / step | trial balance | detail (48,788 rows, 3 joins) | big (262 blocks, ≈ 380,000 lines grouped) |
| --- | --- | --- | --- |
| none | 0.04 / 318 | 0.07 / 112 | 4.4 / 536 (161,119 chars) |
| naive | 0.06 / 475 | 0.10 / 131 | 7.3 / 508 (258,059 chars, 2,620 values) |
| folded | 0.06 / 382 | 0.09 / 99 | 5.6 / 456 (233,955 chars) |
| in-sub | 0.05 / 278 | 0.09 / 81 | 5.9 / 439 |
| in-list | 0.05 / 253 | 0.08 / 80 | 4.9 / 422 |
| in-list+ | 0.05 / 247 | 0.06 / 79 | 4.8 / 424 (181,031 chars, 3,930 values) |
| after `ANALYZE`: none | 0.05 / 472 | 0.07 / 75 | 4.2 / 434 |
| after `ANALYZE`: naive | 0.06 / 575 | 0.10 / 102 | 7.3 / 434 |
| after `ANALYZE`: in-list | 0.05 / 141 (`SCAN r`) | 0.07 / 77 | 5.0 / 400 |
| after `ANALYZE`: in-list+ | 0.05 / 471 | 0.08 / 80 | 4.9 / 408 |

| Other part | Time |
| --- | --- |
| One grant read (once per read) | 0.006 ms |
| JS build of the 262-block statement and `JSON.stringify` (103 KB of pieces) | 1.3 ms |
| Rust parse of the pieces and assembly with fragments (219,283 chars) | 0.4 ms |
| 48,788 rows as JSON objects: Rust 45 ms (6.4 MB) + `JSON.parse` 34 ms | 79 ms |
| as JSON columns: Rust 18 ms (3.8 MB) + JS parse and objects 46 ms | 64 ms |
| as objects made natively in Rust (rquickjs, no JSON) | 15 ms |
| JS heap of the 48,788 rows | 23 MiB (a call has 16 MiB) |
| Streamed read of the 48,788 rows, batches of 1,000 (prepare, step, JSON, JS) | 162 ms; peak JS heap 106 KiB |

Results:

- The SQLite step is the cost. Prepare is at most 7 ms, also for 258,000 characters, so (i) helps the step and the text,
  not the prepare (the 310 → 110 ms of TinyCld was their Go prepare path).
- The naive rule adds about 20 to 50 %; (i) + (ii) remove it: in-list+ runs in the time of no rule, in all workloads.
- No form gave a `SCAN` of a large table or an `AUTOMATIC` index, with and without statistics, except in-list after
  `ANALYZE` (the rule term chose the access path). The unary `+` stops that: in-list+ keeps the plan of no rule.
- The JS side (text build, crossing, row assembly) is below 0.1 s for 50,000 rows, against the 5 s export bar. G76
  (native rows) is about 5 times faster than JSON but not needed for any bar; the row path stays behind one function.
- A trial balance over 500,000 lines takes 0.25 to 0.5 s here without a covering index; it is inside the 1 s bar, and
  the schema of the package (a covering index with `amount`) is the lever, not the rule.
