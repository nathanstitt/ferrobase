# Sync, part 2a: protocol version, ordered queries, reconnect, idempotent writes and limits: design

Date: 2026-12-02
Status: built
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 5 ("Sync protocol"). Builds on the thin slice (`docs/specs/2026-11-30-thin-slice-design.md`, section 6: the protocol) and on part 1b (`docs/specs/2026-12-01-data-core-1b-rules-design.md`, section 6: the feed of dependent collections).

## 1. Goal

A client and a server agree on a protocol version. A live query can be ordered and limited, and it stays a correct prefix while rows change. A client that loses its socket gets back only what changed while it was away. A write that the client sends again after a lost answer is applied once. The server bounds what one client can ask of it. The client adapter moves to TanStack DB 1.0.

## 2. The parts of sub-project 2

| Part | Contents | Depends on |
|---|---|---|
| 2a | Protocol version and envelope; ordered and limited queries; reconnect by sequence number; idempotent writes; connection and frame limits; TanStack DB 1.0 (this document) | 1b |
| 2b | Expand (`fetchRelations`, `alwaysFetchRelations`; forward relations and back-relations `x_via_y`; depth 3 at most; 1000 rows at most for each back-relation; each expanded row under its own read and field rules; changes of expanded rows reach the client) and aggregates (a separate aggregate query: count, sum, avg, min, max; one collection; `where`; 2 `groupBy` fields at most; the read rule applies; a field with a read rule cannot be aggregated; the result is a small live collection; it runs again after a commit that changes the collection) | 2a |
| 2c | An offline write queue through `@tanstack/offline-transactions`, with local persistence | 2a |
| 2d | RPC, channels, Yjs | 2a, sub-project 3 |

## 3. Not in part 2a

- Expand and aggregates (2b). The `sub` message gets new optional fields in 2b under protocol version 2 (section 4); 2a refuses unknown fields.
- An offline write queue and local persistence (2c). 2c sends the queue's `idempotencyKey` as the `key` of a `write` (section 9). 2a keeps unanswered writes for a short time only.
- RPC, channels and Yjs (2d).
- Authentication (1c). `hello` still carries a user id that the server trusts with `--insecure-dev-auth`. 1c adds the access token to `hello` under a new protocol version, and closes or refreshes the sessions of a user who is deleted or whose role changes. 2a only puts the role into the session fingerprint (section 8), so that a reconnect after a role change takes full snapshots.
- A binary wire format (section 14).
- Incremental maintenance of dependent subscriptions (section 14).
- A trusted system write path (section 14).
- `offset` on the wire. The adapter folds an `offset` into `limit` (section 6).
- Ordering by an expression. An order term is one field of the collection.
- Text order by a locale. Text orders by bytes (section 6).
- Compression of frames (`permessage-deflate`). A later part measures first.
- The comparison of the client's bundle id with the server's (5c). `hello` carries the field; 2a only logs it.

## 4. Protocol version and envelope

- Every frame is one JSON text frame with a `t` key, as before. A key that a message does not have makes the frame fail to parse (`invalid_message`), as before.
- `hello` carries `protocol`, an integer. 2a defines version 1. A `hello` without `protocol` (a client of the thin slice) counts as version 0.
- The server supports the versions `MIN_PROTOCOL_VERSION` to `PROTOCOL_VERSION` (both 1 in 2a). For any other version it sends `error` with the code `unsupported_protocol` and the field `supported: {min, max}`, and then closes the socket with the close code 4001.
- **Compatibility rule.**
  - A new message, a new field or a new meaning of a field is a new protocol version. A server that adds version N+1 keeps version N for as long as clients of version N can exist. The server answers each connection in the version of its `hello`.
  - A client sends exactly one version. It does not try a lower version. On `unsupported_protocol` it stops: it does not reconnect, it rejects its pending work with that code and reports it once. A web app then shows "reload"; a native app gets the new bundle (5c), or "update the app".
  - The server reads `t` and `protocol` of a frame before the strict parse. A `hello` whose `protocol` is missing (version 0), is not an unsigned integer in the range of a u32, or is outside the supported range gets `unsupported_protocol` and close 4001, also when it has fields that this version does not know; only a `hello` with a supported version goes to the strict parse, where an unknown field is `invalid_message`.
  - So: a newer server with an older client serves it while the older version is in its range, and else refuses it with a stable code. A newer client with an older server is refused with the same code, and the user reloads when the server is upgraded.
- `hello` has room for `bundleId` and `schemaVersion` (strings or null). 2a logs them and does not compare them. 1c adds the access token.
- `ready` carries `protocol` (the version of this connection), `schemaVersion` (the server's), `session` and `resumed` (section 8), and `limits` (section 10), so that a client can see the server's limits: `maxFrameBytes`, `maxLimit`, `maxSnapshotRows`, `maxSubscriptions`, `writeKeyRetentionSeconds`, `ratePerSecond` and `rateBurst`.

## 5. Wire protocol

> **Note.** This section shows `where` in the old tree form and the protocol version 2. Part A of [spec 2b revised](2026-12-04-sync-2b-keys-and-filter-spelling-design.md#5-the-format) changed both: `where` is now in the JSON form of its section 5, and the protocol version is 3. The rest of this section is unchanged.

Client to server:

| Message | Fields |
|---|---|
| `hello` | `protocol` (integer), `userId`, `bundleId` (string or null, optional), `schemaVersion` (string or null, optional), `resume` (string, optional: the `session` of an earlier `ready`) |
| `sub` | `id`, `collection`, `where` (a tree, or null), `orderBy` (optional: 1 to 3 terms `{field, direction, nulls}`), `limit` (optional, 1 to 1000; needs `orderBy`), `until` (optional `{value}`; needs `orderBy`; not with `limit`), `since` (optional: a sequence number) |
| `unsub` | `id` |
| `write` | `id`, `key` (the write key, section 9), `ops` |
| `ping` | none |

Server to client:

| Message | Fields |
|---|---|
| `ready` | `protocol`, `seq`, `schemaVersion`, `session`, `resumed`, `limits` |
| `snapshot` | `sub`, `rows`, `seq`, `until` (only for an ordered `sub` whose window has an end: `{value}`) |
| `delta` | `sub`, `since`, `seq`, `rows`, `deletes` (section 8) |
| `change` | `sub`, `seq`, `event`, `row` or `id` (as before) |
| `commit` | `seq` (as before) |
| `writeResult` | `id`, `ok`, `seq` or `error` (as before) |
| `error` | `code`, `message`, `id` (optional), `supported` (only for `unsupported_protocol`) |
| `pong` | none |

Examples:

```json
{"t":"hello","protocol":1,"userId":"alice","bundleId":null,"schemaVersion":null,"resume":"9f2c41d07a6be3184c55e0a2d7f1b936"}
{"t":"ready","protocol":1,"seq":57,"schemaVersion":"4be1c0d9a2f37e6b18d5c4a09e7f2b61","session":"9f2c41d07a6be3184c55e0a2d7f1b936","resumed":true,"limits":{"maxFrameBytes":1048576,"maxLimit":1000,"maxSnapshotRows":10000,"maxSubscriptions":100,"writeKeyRetentionSeconds":604800,"ratePerSecond":50,"rateBurst":200}}
{"t":"sub","id":"s3","collection":"notes/notes","where":{"eq":[{"field":"private"},{"value":false}]},"orderBy":[{"field":"title","direction":"asc","nulls":"first"}],"limit":5}
{"t":"snapshot","sub":"s3","rows":[{"id":"n1","title":"a","private":false,"owner":"alice","_version":1}],"seq":57,"until":{"value":"e"}}
{"t":"sub","id":"s9","collection":"notes/notes","where":{"eq":[{"field":"private"},{"value":false}]},"orderBy":[{"field":"title","direction":"asc","nulls":"first"}],"until":{"value":"e"},"since":57}
{"t":"delta","sub":"s9","since":57,"seq":63,"rows":[{"id":"n4","title":"c","private":false,"owner":"bob","_version":2}],"deletes":["n2","n8"]}
{"t":"write","id":"w12","key":"6f1d0c3b9a2e47c58d1f0e2b3a4c5d6e","ops":[{"op":"insert","collection":"notes/notes","row":{"id":"n9","title":"x","private":false,"owner":"alice"}}]}
{"t":"error","code":"unsupported_protocol","message":"this server speaks protocol 1 to 1; the client sent 2","supported":{"min":1,"max":1}}
{"t":"ping"}
{"t":"pong"}
```

- `rows` of a `snapshot` come in the window's order (section 6) for an ordered `sub`, else in `id` order. `rows` of a `delta` come in `id` order.
- The server sends no `change` to a subscription for a sequence number at or below the `seq` of its `snapshot` or `delta`, as before.
- `ping` gets `pong`. Neither counts against the message rate (section 10).

## 6. Ordered and limited queries

### What TanStack DB asks for

The contract comes from `@tanstack/db` 1.0.0-rc.1.6 (paths are in the package's `src/`):

- `types.ts`, `LoadSubsetOptions`: a load has `where`, `orderBy`, `limit`, `cursor {whereFrom, whereCurrent, lastKey?}`, `offset`, `refetch`, `signal` and `subscription`. "An ordered request with `orderBy` serves a prefix: every matching row from the start of the order through its boundary, the leading order value of the last row the request returned, ties included." The boundary is a VALUE of the first order term, not a row count.
- `types.ts`, `LoadSubsetFn`: an adapter that refetches on its own "either keeps each served ordered prefix whole, or calls `invalidateLoadedSubsets()` once the refetched rows apply".
- `types.ts`, `CursorExpressions`, and `utils/cursor.ts`: core makes a cursor from the first order term only. `whereFrom` selects the rows after the boundary value, `whereCurrent` the rows equal to it (the complete tie). `lastKey` is never set by a Collection subscription.
- `collection/subscription.ts`, `requestLimitedSnapshot`, lines 1782 to 1806: a request with a cursor and no offset has `limit: undefined`. A live query never makes such a request: its ordered loader always gives an `offset` (`query/live/ordered-source-loader.ts`, line 904), so a cursor load from a live query has a `limit` (fact C, section 16).
- `utils/cursor.ts`, `canExpressCursorOrder`: a cursor on a text value exists only when `stringSort` is `lexical`. `query/compiler/order-by.ts`, about line 302: a `custom` string comparator makes the plan `requiresFullSource` (one unbounded load).
- `query/builder/index.ts`, `orderBy`: the default is `nulls: 'first'` in BOTH directions; `utils/comparison.ts`: `defaultComparator` uses `stringSort: 'locale'`, and a collection can set `defaultStringCollation`.
- `query/live/ARCHITECTURE.md`, "Ordered requests, continuation, and recovery": core loads the next page itself (with a cursor and a `limit`) when its window needs more rows. After a delete in its window it repairs from the start: a load with `limit = offset + limit` and `refetch: true` (fact E). The adapter does not push fill rows.
- `ordered-source-loader.ts`, `loadBoundary` (line 997): after each ordered page, core loads the complete tie of the page's end value itself, as a load with no `orderBy` and the `where` `eq(<first order field>, <end value>)`, joined to the query's `where` with `and` (fact B).
- ARCHITECTURE.md, line 1309: "Finite continuation still requires an order index". Without an index core never sends a cursor; it re-reads longer prefixes from the start (fact D).

### Order terms

- `orderBy` is a list of 1 to `MAX_ORDER_TERMS` (3) terms `{field, direction: "asc" | "desc", nulls: "first" | "last"}`. A field is `id` or a field of the collection.
- Orderable kinds: `id`, text, enum, relation, int, real, bool, date. A `json` field is refused (`invalid_order`).
- Total order in SQL: the terms in order, then `"id" COLLATE BINARY ASC`. Each term is `<column> [COLLATE BINARY] ASC|DESC NULLS FIRST|LAST`; text kinds get `COLLATE BINARY`. The server always writes `NULLS FIRST` or `NULLS LAST` (SQLite's default puts nulls last in a descending order, and TanStack DB's default puts them first).
- **Text** orders by bytes of UTF-8 (SQLite `BINARY`), the same as every text comparison of the rule SQL and the in-memory check. UTF-8 byte order is Unicode code point order. It is not a locale order: `"B" < "a"`, and accents sort after `z`. JavaScript's `<` (TanStack DB's `lexical`) compares UTF-16 code units, which is the same order except between a character from U+E000 to U+FFFF and a character above U+FFFF (most emoji): there the two orders differ (open decision 1).
- **Numbers**: int, date and bool order as numbers (a bool is 0 or 1); real orders as a number. A STRICT column holds one kind and null, so values of two kinds never meet in one column.
- **Nulls** sort as the term says. In memory, null is before every value when `nulls` is `first`, else after every value, in both directions.
- **Hidden fields** (part 1b field read rules): a field that a read rule hides from the user for a row sorts as null for that user, as a filter sees it as null. The SQL orders by the masked value (the column `__m_<field>` of the derived table of `Collection::filter_sql`). A term on a field that is hidden from the user in every row (`statically_hidden`) is refused (`invalid_order`), as such a filter is refused. So the order tells nothing about a hidden value: the row is where a null is.

### The window

A `sub` with `orderBy` is an ordered subscription. Its rows are a **window**: the rows that match `where` and the read rule, from the start of the order through the window's end value, ties included.

- **Membership is decided by the first term only.** The window is every matching row whose first-term value is at or before the end value in the first term's order. The other terms and `id` only order the frame's rows. So two rows with the same first-term value are both in or both out: this is TanStack DB's "ties included".
- **The end value** comes from `limit` or from `until`:
  - `limit: L`: the server reads the first-term value of the L-th row in the total order. When that row exists, it is the end value, and the `snapshot` carries it as `until`. When fewer than L rows match, the window has no end (it is open): it holds every matching row, and the `snapshot` has no `until`.
  - `until: {value}`: the end value is given. The adapter sends it after a reconnect (section 8), so that the window is the same range as before.
  - Neither: the window is open (all matching rows, in order).
- **The end value is fixed for the life of the subscription.** A row that enters the range is an `insert`; a row that leaves it (by a change of the first-term value, of the filter or of the rule) is a `delete`; a changed row inside is an `update`. The server never removes a row because the window has more than L rows, and never adds a row after the end. A window can therefore grow past `limit`.
  - Why: TanStack DB holds each served prefix as the range from the start through the boundary VALUE. A window that removed its last row when a new row entered before it would leave a hole in that range, and a page that starts at the old boundary would not hold the rows between. A fixed range keeps every served prefix whole. When rows leave a window, TanStack DB asks for the next page itself.
- **The live window is a filter.** The server turns the end value into a condition on the first term, `window_range(term, end)`, and adds it to the subscription's filter:

| Direction, nulls | End value v not null | End value null |
|---|---|---|
| asc, first | `or(eq(f, null), lte(f, v))` | `eq(f, null)` |
| asc, last | `lte(f, v)` | true |
| desc, first | `or(eq(f, null), gte(f, v))` | `eq(f, null)` |
| desc, last | `gte(f, v)` | true |

  These are the operators of the expression tree, whose SQL and in-memory forms are proved equal (part 1b), with the masked operand for a hidden field. So an ordered subscription follows commits on the paths that exist: in memory for a collection whose read rule has no `exists`, by query (part 1b, section 6) for a dependent collection. The server keeps no window state other than the filter. The change feed is the same as for any filter.
- **Cost of this choice.** No fill row and no re-query after a commit. The cost: a window grows with inserts into its range (a feed ordered by time, newest first, takes every new row), and a TanStack DB continuation is one more subscription. A later part can shrink a window that is the last page of its query, when the adapter knows which pages a query holds.

### SQL

```sql
-- 1. The end value of a window with limit L: the first-term value of the L-th row.
SELECT <first term column> FROM <source> AS r
WHERE (<read rule>) AND (<filter>)
ORDER BY <term 1>
LIMIT 1 OFFSET ?                                          -- L - 1

-- 2. The rows of the window: the filter with the range of the end value (none for an open window).
SELECT r."id", <fields>, r."_version" FROM <source> AS r
WHERE (<read rule>) AND (<filter> AND <window_range>)
ORDER BY <term 1>, <term 2>, r."id" COLLATE BINARY ASC
LIMIT ?                                                   -- MAX_SNAPSHOT_ROWS + 1
```

- `<source>` is the table, or the derived table of `Collection::filter_sql` when a filter or an order term names a field with a read rule; the order terms then read the masked columns.
- Query 1 orders by the first term only. This is correct because the other terms and `id` only change the order of rows that have the same first-term value, so the first-term value of the L-th row is the same as in the total order; with an index on the field, SQLite then walks the index and stops at row L, where the total order would sort the whole table.
- Both queries and `seq` run in one read transaction, as every snapshot does.
- More than `MAX_SNAPSHOT_ROWS` rows (a large tie at the end, or a large open window) is `too_many_rows`.

### Limits

- `limit` is 1 to `MAX_LIMIT` (1000). `limit` without `orderBy`, `until` without `orderBy`, `limit` and `until` together, a field in two terms of one `orderBy`, and an `until` value whose kind the first term's field cannot hold are `invalid_order`. An explicit `"limit": null` or `"until": null` is `invalid_message`: a null end value is `"until": {"value": null}`.
- A filter whose tree, with the range of a window, passes the node limit of an expression (256 nodes) is `invalid_expression`, because the in-memory check is false above that limit. A `sub` with `limit` is checked against this limit before its query runs, with the largest range, also when its window then turns out to be open: its range is not known before the query.
- Every snapshot (ordered or not, dependent or not) holds at most `MAX_SNAPSHOT_ROWS` (10 000) rows; more is `too_many_rows`. This is new for a collection whose read rule has no `exists`: today such a snapshot has no limit. An app that needs more rows pages with `orderBy` and `limit`. `MAX_SNAPSHOT_ROWS` replaces `MAX_DEPENDENT_ROWS` (same value), which also stays the bound of the `sent` set of a dependent subscription.
- The live subscriptions of one connection hold at most `MAX_CONNECTION_ROWS` (100 000) snapshot rows in total, counted when each snapshot or delta is sent (rows that enter later are not counted: the server keeps no state for them). A `sub` beyond it is `too_many_rows`. A `sub` on a connection that holds `MAX_CONNECTION_ROWS` rows already is `too_many_rows` before its query runs. An `unsub` frees its count.

### The adapter

- The collection options set `defaultStringCollation: { stringSort: 'lexical' }`, so that a live query's text order is the byte-like order that core can page with a cursor. They also set `autoIndex: 'eager'` with `defaultIndexType: BasicIndex`, so that core has an order index and sends cursor pages (fact D). A load whose order has a text term with `stringSort` `locale` or `custom` fails with the client code `unsupported_order` and a message that names the field. A term with no `stringSort` takes the collection's default, `lexical`; core sends such a term for an order with no limit (fact B). A term whose expression is not one field fails with `unsupported_order` too.
- `cursor`: the adapter adds `whereFrom` to `where`, and sends the load's own `limit`. The window then starts after the cursor value. It does not add `whereCurrent`: core loads the tie of the cursor value itself, and tie rows in the page would count against the limit and stop the window short (fact C). The `offset` of a cursor load counts the rows before the cursor that core holds; the cursor already places the page, so the adapter ignores this `offset`. A cursor load with no `limit` comes only from a direct `requestLimitedSnapshot` call with no offset, never from a live query; the adapter sends it with no limit (an open window from the cursor), and `MAX_SNAPSHOT_ROWS` bounds it.
- `offset` with no cursor: the adapter sends `limit = offset + limit` and no offset; the result is a prefix that holds the asked page. A sum above `MAX_LIMIT` fails with `unsupported_order`. With the index on, the recorded loads with no cursor have `offset` 0 or no `offset` (facts B and D), so this rule is a fallback.
- The cursor and the filter use `isNull` and `isUndefined` (`utils/cursor.ts`). The adapter translates both to `eq(field, null)`: a hidden field is absent from the client's row and null to the server.
- One server subscription for each distinct demand: the key is the JSON of the translated `where`, `orderBy` and `limit`. Equal demands share it, with a reference count, as today. A load with `refetch: true` always makes a new server subscription; core releases the old one with `unloadSubset`. (A rule that answered a repair load from the live window with no new `sub` was tried in a model in Task 1, and it broke the window; see section 16, fact E.)
- **Tie loads.** A load with no `orderBy` whose `where` is `eq(f, v)`, or `and(w, eq(f, v))`, is a tie load. A live window covers it when the window is of the same collection, its translated `where` equals `w` (or both have none), its first order term is the field `f`, and `v` is in its range: at or before its end value in the window's order (any `v`, if the window is open), and after its cursor value, if it has one. The window holds every row in its range, ties included (section 6, "The window"), so it already holds the tie. The adapter then sends no `sub`: the tie load takes one reference on that window and resolves when the window's first `snapshot` has applied (at once, if it has). Its `unloadSubset` gives that reference back. A tie load that no live window covers is a normal load with its own server subscription.
- The adapter keeps each window's end: after the first `snapshot` it stores `until` (or "open") and sends that, not `limit`, after a reconnect.

## 7. Change tracking for reconnect

### The `_seq` column

- Each collection table gets a system column `"_seq" INTEGER NOT NULL DEFAULT 0` and an index `"ix_<table>:_seq"` on it. It holds the sequence number of the commit that last changed the row. Like `_version`, it is not a field: it is not in a `Row`, it is never sent, and no rule or filter can name it. A field name matches `^[a-z]`, so no field can be named `_seq`.
- The writer knows the commit's number before the first op: it reads `value + 1` from `_meta('seq')` at the start of the write transaction (the writer is the only writer, and the transaction is `IMMEDIATE`).
  - An insert and an update set `"_seq" = ?` in the same statement.
  - A `setNull` action of a delete: `version_set_null_rows` already runs one `UPDATE` for each nulled row; it sets `_seq` too.
  - A stamping pass after the last op reads the captured changes of the batch (the preupdate capture already has them, cascades included): for each captured row whose new `_seq` is not the commit's number, one `UPDATE ... SET "_seq" = ? WHERE "id" = ?`. Inserts, updates and set-null rows already have it, so the pass runs no statement for them. It covers any later write path whose rows the capture sees (raw SQL in sub-project 3).
  - Then the writer raises `_meta('seq')`, and checks that the new value is the number it used.
- The DDL (`crates/ferrobase-migrate/src/ddl.rs`): `column_definitions` gives `id`, the fields, `_version`, `_seq`; `index_statements` adds the system index after the schema's indexes. So `wanted_shape`, the comparison and the start-up shape check know the column and the index. A rebuild copies `_seq` as it copies `_version`. `Source::addable` is true for `_seq` (it has a default).
- **Existing databases** get the column by a generated migration: `ferrobase migrate generate` compares the old tables with the wanted shape and writes `ALTER TABLE "<t>" ADD COLUMN "_seq" INTEGER NOT NULL DEFAULT 0;` and `CREATE INDEX "ix_<t>:_seq" ON "<t>" ("_seq");` for each table, with a down step that rebuilds the table without them. Until that migration exists, the start-up shape check refuses to start and its message names the command. Core gets `crates/ferrobase/core/migrations/0003_seq.sql`; the example gets `example/packages/notes/migrations/0002_seq.sql`. Old rows get `_seq = 0`: they changed at or before every sequence number that a client can hold, and the horizon (below) and the schema version (section 8) make every older client take full snapshots.

### Bookkeeping tables

`Database::open` makes them, as it makes `_meta` today. They are not collections, they have no schema, and the shape reader does not read tables whose name starts with `_`.

```sql
CREATE TABLE IF NOT EXISTS _tombstones (
    collection TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL,
    PRIMARY KEY (collection, id)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _tombstones_seq ON _tombstones (collection, seq);
CREATE INDEX IF NOT EXISTS _tombstones_at ON _tombstones (at);
CREATE TABLE IF NOT EXISTS _writes (
    user TEXT NOT NULL, key TEXT NOT NULL, hash BLOB NOT NULL,
    seq INTEGER, code TEXT, message TEXT, at INTEGER NOT NULL,
    PRIMARY KEY (user, key)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _writes_at ON _writes (at);
INSERT OR IGNORE INTO _meta (key, value) VALUES ('horizon', (SELECT value FROM _meta WHERE key = 'seq'));
INSERT OR IGNORE INTO _meta (key, value) VALUES ('database_id', ?);   -- a random i64 from the OS
```

- **Tombstones.** The stamping pass also writes one tombstone for each captured delete of a collection row, cascades included, in the same transaction: `INSERT INTO _tombstones VALUES (?, ?, ?, ?) ON CONFLICT (collection, id) DO UPDATE SET seq = excluded.seq, at = excluded.at`. `at` is the time of the commit in milliseconds. A tombstone holds no field of the row. Its `collection` column holds the collection address (`notes/notes`; a core collection has no package part, for example `users`), and the delta query binds that form. An update that changes a row's `id` (raw SQL or a trigger) is the delete of the old id and the insert of the new id: the old id gets a tombstone and the new row gets the commit's number; every stamping `UPDATE` must change exactly one row, else the batch fails with `storage`. The capture ignores tables whose name starts with `_`, so these writes make no change events.
- **Horizon.** `_meta('horizon')` is a sequence number H such that every tombstone with `seq > H` still exists. A reconnect from N is complete only when `N >= H`. On a new database H is 0. On a database that a binary before 2a wrote, H is the sequence number at the first open with 2a: deletes before it have no tombstones.
- **Trim.** Before a write batch, when the last trim is older than `TRIM_INTERVAL` (1 hour), the writer runs, in its own transaction:

```sql
DELETE FROM _tombstones WHERE at < ?1 RETURNING seq;          -- ?1 = now - tombstone retention
UPDATE _meta SET value = max(value, ?2) WHERE key = 'horizon'; -- ?2 = the largest seq deleted
DELETE FROM _writes WHERE at < ?3;                             -- ?3 = now - write key retention
```

  The horizon is the largest DELETED number, not a time, so a clock that goes back can only make a reconnect take a snapshot, never make it incomplete. A server with no writes does not trim; it has no new tombstones either.
- **Retention.** Tombstones: 7 days by default (`--tombstone-retention-days`). Write keys: 7 days by default (`--write-key-retention-days`; section 9). Both at least 1 day.
- **Database id.** `_meta('database_id')` is random at creation. It is in the session fingerprint (section 8), so that a client never takes a delta from another database whose numbers overlap. Part 1e must write a new id when it restores a backup.
- **Writes that bypass the writer's batch.** `Database::with_writer` turns the capture off, so its writes get no `_seq` and no tombstone. Its callers are the migration runner (a migration changes the schema version, section 8) and the dev users of `serve`. `with_writer` raises the horizon itself: while the capture is off, the preupdate hook counts the row changes of tables whose name does not start with `_` (the core collections such as `users` count), and when the count is above 0 the writer sets the horizon to the current sequence number right after the closure, before any other command: every client then takes snapshots. Before the closure the writer sets the marker `_meta('dirty')` in its own transaction; after it, the raise (when the count is above 0) and the clear of the marker are one transaction. `Database::open` raises the horizon to the current sequence number and clears the marker when it finds the marker set, so a crash between the closure's commit and the raise cannot leave the horizon low. `Database::raise_horizon()` stays public for a change that the database cannot see.

## 8. Reconnect by sequence number

### What the client sends

- `ready` carries `session`: the first 16 bytes, as hex, of SHA-256 over `"ferrobase-session-1"`, the database id (8 bytes, big endian), then the schema version, the user id and the user's role, each as its length in bytes (8 bytes, big endian) followed by its UTF-8 bytes. The client keeps it. In its next `hello` it sends it as `resume`.
- `ready.resumed` is true when `resume` equals the new `session`. When it is false (another database, another schema, another role or user), the client sends every `sub` with no `since`, and each gets a snapshot.
- The **schema version** is the first 16 bytes, as hex, of SHA-256 over the compiled schema JSON of core and of each package (by name) and the rows of the migration ledger `_migrations` (package, name, checksum, in order). So a change of a rule (rules are not in the database) and any migration (also one that changes data) give a new session.
- For each live subscription the client keeps ONE number: the last commit sequence number that it applied for it. That is the `seq` of its `snapshot` or `delta`, raised to the `seq` of each later `commit` frame (the `change` frames of a commit come before its `commit` frame). After a reconnect with `resumed: true`, it sends `sub` with `since` set to that number, and, for an ordered subscription, the stored `until` (or no `until` for an open window). It sends no list of ids.

### What the server does

On a `sub` with `since: N`, the server sends a `delta` when all of these hold, and else a `snapshot` (the client then replaces that subscription's rows, as `SubsetRows.applySnapshot` does today):

1. The connection is resumed (`ready.resumed` was true). This covers another database, another schema version, and another user id or role.
2. `N >= horizon`.
3. `N <= ` the current sequence number. A larger N comes from a restored or another database.
4. The collection's read rule has no `exists`. A row of such a collection can become visible or hidden with no change of its own.
5. The delta has at most `MAX_DELTA_ENTRIES` (10 000) entries (changed rows plus tombstones).

A windowed subscription takes a delta like any other: its window is a filter with a fixed end value (section 6), and the client sends that end value back. So the delta keeps the prefix correct. A `sub` with `since` and `limit` (not `until`) takes a snapshot: its end value would come from the rows of now, not from the window that the client held. A `since` that is not an unsigned integer, or an explicit `"since": null`, is `invalid_message`; an invalid filter or `until` gets the error that a snapshot would get.

The delta, in one read transaction with `S`, the current sequence number:

```sql
SELECT value FROM _meta WHERE key = 'seq';                    -- S
SELECT value FROM _meta WHERE key = 'horizon';                -- H: N < H gives a snapshot
-- The rows changed after N, each with whether it matches now.
SELECT r."id", <fields>, r."_version",
       ((<read rule>) AND (<filter> [AND <window_range>])) AS "__visible"
FROM <source> AS r
WHERE r."_seq" > ?1                                           -- N
ORDER BY +r."id" COLLATE BINARY
LIMIT ?2;                                                     -- MAX_DELTA_ENTRIES + 1
-- The rows deleted after N.
SELECT id FROM _tombstones WHERE collection = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3;
```

- A changed row that matches is in `rows`, projected for the user (part 1b): the client upserts it.
- A changed row that does not match now is in `deletes`.
- A tombstone is in `deletes`, unless a changed row has the same id (a row that was deleted and made again: the row decides).
- The client applies a `delete` of an id that the subscription does not hold as nothing.
- After the `delta`, the live feed continues from `S`, as after a snapshot: `synced_seq` is `S`, and commits at or below `S` give the subscription nothing.
- The read uses the `_seq` index and the `(collection, seq)` index of `_tombstones`. The unary `+` in the order keeps SQLite from walking the primary key index to avoid a sort, which would read the whole table: it searches the `_seq` index and sorts only the changed rows. The condition is in the select list, so its bound values come before those of a derived source.
- The entry count is the changed rows plus the tombstones; a tombstone of an id that is also a changed row counts too. The tombstone query reads at most `MAX_DELTA_ENTRIES + 1 - <changed rows>` ids.
- The fields of a changed row that does not match are not read into the frame: only its id.
- After a reconnect, `MAX_CONNECTION_ROWS` counts only the rows of the deltas and snapshots that the server sent on the new connection: the rows that the client already held do not count.

### The accepted cost (decision of the owner)

The server cannot know whether the client held a row, so it sends a delete for every row of the collection that changed after N and does not match now, and for every row deleted after N. A client can learn that a row with that id exists or existed. Ids are random, and no field is sent. Old rows are not stored in tombstones. There is no durable change log and no in-memory replay of commits. A write that changes only a field that the user cannot read raises `_seq`, so the delta sends the row again with no visible change; the user learns that the row was written, which `_version` already tells (part 1b).

### Why this is correct

At sequence number N the client held, for the subscription, exactly the rows of a snapshot at N (the guarantee of part 1b, for a connection that handled every commit up to N). A row that did not change after N has the same values, and the rule and the filter read only the row and the user (no `exists`, the same role, the same schema), so it matches now exactly when it matched at N. Every other row changed after N (its `_seq > N`) or was deleted after N (a tombstone with `seq > N`, which exists because `N >= H`). The delta sends each of these with its state at S. So after the delta the client holds exactly the snapshot at S.

This holds while sequence numbers only grow. An operator who restores a data directory by hand from an older backup makes them go back, and a client could then get a delta that misses changes. Before the next start, the operator runs `ferrobase data new-id --data <dir>` (refused while a server holds the directory): it writes a new random database id, so that every session fingerprint changes and every reconnect gets snapshots.

**Added 2026-12-07 (part 3a).** The numbers can also go back with no restore: the writer does not wait for the disk at each commit, so a power loss can lose the last commits. The server then does the step above by itself: at an open after a stop that was not clean, it writes a new database id before it accepts a connection. `docs/specs/2026-12-06-js-runtime-3-design.md`, section 8.10, has the rule.

## 9. Idempotent writes

- Each `write` carries `key`: 16 to 64 characters of `[A-Za-z0-9_-]`. The client makes 16 random bytes (`crypto.getRandomValues`, which also works outside a secure context) as 32 hex characters. 2c's offline queue sends its own `idempotencyKey` (a UUID), which fits the same rule. A key that does not fit is `invalid_message`.
- The key is scoped to the user: the primary key of `_writes` is `(user, key)`. One user cannot learn anything about the keys of another user.
- The payload hash is SHA-256 over the canonical JSON of the parsed ops (a `Row` is a sorted map, so the bytes do not depend on the client's key order).
- In the writer, inside the write transaction, before the first op: `SELECT hash, seq, code, message FROM _writes WHERE user = ? AND key = ?`.
  - No row: the batch runs. On success, `INSERT INTO _writes (user, key, hash, seq, at)` in the SAME transaction as the batch, so a commit and its key are stored together or not at all.
  - A row with the same hash: the batch does not run again. The answer is the stored one: `ok` with the stored `seq`, or the stored refusal.
  - A row with another hash: `key_reused`. Nothing runs.
- A refusal is stored after the rollback of the batch, in a separate small transaction (a failed batch's transaction cannot hold it). Only a decided refusal is stored: `rule_denied`, `invalid_row`, `hook_rejected`, `not_found`, `conflict`, `unknown_collection`. `storage` and `hook_timeout` are not stored, so a retry runs the batch again. A hook that panics gets the code `hook_rejected`, but it is not a decided refusal: it is not stored either.
- The writer is one thread: two connections that send one key at once are served one after the other, and the second finds the first's row.
- **Retention** is 7 days by default and at least 1 day. It must be longer than any time in which a client sends a write again; else a retry after the trim runs the batch again, which can apply it twice. A write whose key was trimmed is a new write. The live client of 2a resends only for `MAX_WRITE_WAIT_MS` (60 seconds, section 11); 2c's queue must not resend a write older than `ready.limits.writeKeyRetentionSeconds`.
- **The client.** A write that was sent and has no `writeResult` when the socket closes no longer rejects with `unknown_outcome`. It waits for the reconnect and is sent again with the same key, before any new write. A write that was not sent yet also waits. The answer settles it as before: `ok` with `seq`, then it resolves when the stream reaches `seq`. A resent write whose `seq` is at or below the new `ready.seq` (a stored answer) resolves when the resumed subscriptions are in (as a carried write); a resent write that the server applied fresh (`seq` above `ready.seq`) resolves when the stream reaches its `seq`. Every write has one wait limit: `MAX_WRITE_WAIT_MS` from its creation, with a timer that starts at creation, in every state of the connection (open with no answer, connecting, closed and waiting to retry). A write made while the connection waits to retry waits for the reconnect, as one made while it connects. When the limit passes, the write rejects: `unknown_outcome` when it was sent at least once, `offline` when it was never sent (a write that got `ok` resolves). `write()` rejects at once with `offline` only when the app closed the connection (`close()`), and with the error when the connection failed for good (`unknown_user`, `unsupported_protocol`).

## 10. Connection and frame limits

| Limit | Value | When it is passed |
|---|---|---|
| Frame size (client to server) | `MAX_FRAME_BYTES` 1 MiB | The server refuses the frame from its header (its payload is never held in memory), sends the close frame 1009 (message too big), then reads and drops the rest of the frame until the client closes or 2 s pass (a closing handshake: a socket closed with unread bytes is reset, and a reset can lose the close frame) |
| Binary frame | refused | `error` `invalid_message` (as before) |
| Connections, total | `MAX_CONNECTIONS` 10 000 (`--max-connections`) | The upgrade gets HTTP 503 |
| Connections for one user | `MAX_CONNECTIONS_PER_USER` 32 (`--max-connections-per-user`) | `hello` gets `error` `too_many_connections`; then close 1013 |
| (what the two limits count) | A socket counts from its upgrade, and for its user from its `hello`, until the server ends it or sees that the client ended it. Before it sends its close frame (and before it drops a socket that ends with no close frame), the server frees all that the connection holds: its places, its session and registration, its queues and the query permits that it waits for. The frames before the close frame (the `error` of a refused `hello`) go out while the places are held | A client that has read its close frame, or seen the end of its socket, and connects again at once finds its places free. A socket that still sends its close frame or drains a frame over the limit holds only the socket and no longer counts |
| Sockets in their close, at once | `MAX_CLOSING_SOCKETS` 1024 (`--max-closing-sockets`): a socket takes a place from its close frame (send at most 500 ms, drain at most 2 s) until it is dropped | With none free, the server tries the close frame once with no wait and drops the socket at once, with no drain: the client can see a reset and no close code. So the server holds at most `MAX_CONNECTIONS` + `MAX_CLOSING_SOCKETS` WebSockets. Ferrobase does not bound the TCP connections before the upgrade: a proxy or the file limit of the operating system bounds them |
| Message rate | `RATE_PER_SECOND` 50, `RATE_BURST` 200 (a token bucket per connection) | The message is refused with `rate_limited` (`writeResult` for a write, `error` with the id for a `sub`, `error` for others); `unsub` and `ping` are never refused after `hello`. `hello` takes a token, so in a burst the first refusal is the 201st message in total (the 200th after `hello`) |
| Keepalive | the server sends a WebSocket ping every `PING_INTERVAL` 30 s | — |
| Idle | no frame from the client for `IDLE_TIMEOUT` 75 s | Close 4000 (reason `idle`) |
| No `hello` | no valid `hello` within `PRE_HELLO_TIMEOUT` 10 s of the socket's open, whatever else the socket sends | Close 4000 (reason `no_hello`) |
| Unknown user | the `hello` names a user that `users` does not have | `error` `unknown_user`, then close 4002 at once |
| Id length | an `id` of `sub`, `unsub` or `write` longer than `MAX_ID_BYTES` 128 bytes | `error` `invalid_message` with no `id`; no answer of the server echoes such an id |
| Id text | an `id` (or the `sub` of `keys`) with a control character, U+2028 or U+2029 (review 4 of 3a) | `error` `invalid_message` with no `id`, as for a long id; the log records each id quoted and escaped |
| Slow client | `COMMIT_BUFFER` 1024 commits in the hub's channel (kept). While a `sub` waits for its query permit or its query, the connection queues its commits, at most 8 × `COMMIT_BUFFER`, and handles them after the answer, one commit at a time | The hub drops the connection: close 1013 with the reason `fell_behind`; the same when the own queue passes its bound |
| Subscriptions | `MAX_SUBSCRIPTIONS` 100 (as before) | `too_many_subscriptions` |
| `Origin` | `localhost`, `127.0.0.1`, `[::1]` with any port, plus each `--allow-origin <origin>` (exact scheme, host and port) | HTTP 403 (as before) |

- Before `hello`, every message takes a token, also `unsub` and `ping`: a refused frame is never free work for the server.
- The server has no limit for each client address. A deployment puts that limit in the reverse proxy in front of the server.
- A browser answers a ping with a pong by itself, so an open tab never reaches the idle timeout. A browser does not show pings to JavaScript, so the client sends its own `ping` when it got no frame for `PING_AFTER_MS` (25 s), and closes and reconnects when no frame comes in `PONG_TIMEOUT_MS` (10 s) after that. This finds a dead socket on a phone that changed networks.
- A wait that the server makes (a `sub` that waits for one of the `SUB_QUERY_PERMITS`, then its query) is not a silence and not a slow client. The connection's task keeps reading the socket: it answers `ping` with `pong` at once, and keeps every other client frame, in arrival order, in a queue of at most `RATE_BURST` frames (past it, the task stops reading until the queue is handled). It keeps its commits in a queue of at most 8 × `COMMIT_BUFFER`. The server's keepalive pings and the idle time work during the wait. After the answer, the task handles the queued commits one commit at a time (the frames of one commit go out before the next is handled; the new subscription skips the commits at or below its number, and the other subscriptions miss none), then the queued client frames in order. New commits that come meanwhile go to the end of the queue.
- The slow-client bound stays a count of commits: a commit in the channel is a shared `Arc`, so 1024 of them cost one pointer each for each connection. The large cost of one connection is one snapshot or delta frame, which `MAX_SNAPSHOT_ROWS` and `MAX_DELTA_ENTRIES` bound.
- **The client paces its frames.** After `ready`, the client sends `sub` and `write` frames through a send queue with its own token bucket: `RATE_MARGIN` (0.8) of `ready.limits.rateBurst` and of `ratePerSecond`; `hello` counts as one token. The frames wait in order. `unsub` and `ping` do not wait. A `sub` that a subscription ends while it waits is never sent, and needs no `unsub`. A write that waits in the queue counts as not sent: at its wait limit it rejects with `rate_limited` when the socket is open (the app writes faster than the rate), and with `offline` when it is not.
- **`rate_limited` is transient for the client.** The pacing can still meet a refusal, because the network can deliver frames closer together than the client sent them. The backstop: a `writeResult` with `rate_limited` makes the client send the write again after `RATE_RETRY_MS` (1 s), with the same key, while its wait limit runs; an `error` with `rate_limited` and the id of a `sub` makes the client send the `sub` again after `RATE_RETRY_MS`, as the same subscription, with its load still pending. The app gets no error for either. The server checks the rate before the write key, so a refused resend of a committed write is sent again and gets the stored answer.
- **Writes go out in the order of the app.** While a write waits to be sent again after `rate_limited`, the later writes wait behind it in the send queue (`sub` and `unsub` frames do not). When a later write that was already on its way is applied first, the refused write is not sent again: it rejects with `rate_limited`, and it is not stored, so the app's later write is never overwritten by an earlier one.
- The client backs off on reconnect: 250, 500, 1000, 2000, 5000, then 10 000 ms, each with ±20 % random jitter, so that a restarted server is not hit by all clients at once.

## 11. State machines

### A subscription on the server

```
sub received ──validate──► refused (error with id; nothing kept)
     │
     ├─ since given and the 5 conditions of section 8 hold ──► delta query ──┐
     │                         (too many entries) ──► snapshot query ───────┤
     └─ else ───────────────────────────────────────► snapshot query ───────┤
                                    (too many rows: error too_many_rows) ◄──┤
                                                                            ▼
                         live { filter (+ window_range), tracking, synced_seq = S }
                              │  commit c > synced_seq: changes (in memory or by query)
                              │  unsub: removed       too_many_rows / storage (as 1b): ended
```

- The connection handles one thing at a time, in arrival order, as today: a commit that arrives during the query waits, and `synced_seq` drops what the query read.

### A demand in the adapter

```
loadSubset ─► loading (sub sent) ─snapshot─► live ─socket closed─► suspended (rows kept, lastSeq kept)
                 │error: load rejects          │                        │ ready
                 ▼                             │ error: reportError,    ▼
              (removed)                        │ rows stay           resuming (sub with since and until,
                                               ▼                     or with neither when not resumed)
                                          unloadSubset: released        │ delta: apply; snapshot: replace
                                          (rows not held elsewhere go)  └──────────► live
```

### The connection in the client

`connecting ─open─► hello sent ─ready─► open ─close─► waiting (back-off) ─► connecting`; `unsupported_protocol` or `unknown_user` ─► stopped (no reconnect).

## 12. Constants and settings

| Name | Value | Where |
|---|---|---|
| `PROTOCOL_VERSION`, `MIN_PROTOCOL_VERSION` | 1, 1 | `ferrobase-sync` `protocol.rs`; `PROTOCOL_VERSION` in `client/src/protocol.ts` |
| `MAX_ORDER_TERMS` | 3 | `ferrobase-data` |
| `MAX_LIMIT` | 1000 | `ferrobase-data` |
| `MAX_SNAPSHOT_ROWS` | 10 000 (replaces `MAX_DEPENDENT_ROWS`) | `ferrobase-data` |
| `MAX_DELTA_ENTRIES` | 10 000 | `ferrobase-data` |
| `MAX_CONNECTION_ROWS` | 100 000 | `ferrobase-sync` |
| `DEFAULT_TOMBSTONE_RETENTION`, `DEFAULT_WRITE_KEY_RETENTION` | 7 days each; settings `--tombstone-retention-days`, `--write-key-retention-days` (at least 1) | `ferrobase-data` `Options` |
| `TRIM_INTERVAL` | 1 hour | `ferrobase-data` |
| `MAX_FRAME_BYTES` | 1 048 576 | `ferrobase-sync` `Limits` |
| `MAX_CONNECTIONS`, `MAX_CONNECTIONS_PER_USER` | 10 000, 32; settings `--max-connections`, `--max-connections-per-user` | `ferrobase-sync` `Limits` |
| `RATE_PER_SECOND`, `RATE_BURST` | 50, 200 | `ferrobase-sync` `Limits` |
| `PING_INTERVAL`, `IDLE_TIMEOUT` | 30 s, 75 s | `ferrobase-sync` `Limits` |
| `PRE_HELLO_TIMEOUT` | 10 s | `ferrobase-sync` `Limits` |
| `MAX_ID_BYTES` | 128 | `ferrobase-sync` `protocol.rs` |
| `COMMIT_BUFFER`, `MAX_SUBSCRIPTIONS`, `FEED_QUERY_PERMITS` | 1024, 100, 4 (as before) | `ferrobase-sync` |
| `SUB_QUERY_PERMITS` | 8: the queries of `sub` that run at once, over all connections | `ferrobase-sync` `Limits` |
| `QUEUE_FACTOR` | 8: the commit queue of a connection whose `sub` waits holds at most 8 × `COMMIT_BUFFER` commits; its frame queue holds at most `RATE_BURST` frames | `ferrobase-sync` |
| `--allow-origin` | none (localhost only) | binary |
| `MAX_WRITE_WAIT_MS` | 60 000 | `client/src/connection.ts` |
| `PING_AFTER_MS`, `PONG_TIMEOUT_MS` | 25 000, 10 000 | `client/src/connection.ts` |
| `RECONNECT_DELAYS_MS` | 250, 500, 1000, 2000, 5000, 10 000 (±20 % jitter) | `client/src/connection.ts` |
| `RATE_MARGIN`, `RATE_RETRY_MS` | 0.8, 1000 ms | `client/src/connection.ts` |

## 13. Error codes and close codes

New server codes:

| Code | Sent as | Meaning |
|---|---|---|
| `unsupported_protocol` | `error` with `supported`, then close 4001 | The `hello`'s protocol version is outside the server's range |
| `invalid_order` | `error` with the sub's id | An order term names an unknown, `json` or statically hidden field; a field is in two terms; more than 3 terms; `limit` out of range or without `orderBy`; `until` without `orderBy`, with `limit`, or of the wrong kind |
| `key_reused` | `writeResult` | The write key was used before by this user with another payload |
| `rate_limited` | `writeResult`, or `error` | The connection sent more messages than its rate allows |
| `too_many_connections` | `error`, then close 1013 | The user holds `MAX_CONNECTIONS_PER_USER` connections |

`invalid_message` gains these causes: an explicit `"limit": null`, `"until": null` or `"since": null`; a `since` that is not an unsigned integer; a write key that does not fit (section 9); an `id` longer than `MAX_ID_BYTES` (no id in the answer). `handler_failed` (a client code) also rejects a first load when the store refuses the rows of its snapshot.

`too_many_rows` gains two causes: a snapshot of any collection above `MAX_SNAPSHOT_ROWS`, and a connection above `MAX_CONNECTION_ROWS`. New client code: `unsupported_order` (the adapter cannot send the order of a load). `unknown_outcome` remains only for a write that waited past `MAX_WRITE_WAIT_MS` and for a write that the server had not answered when `unknown_user` or `unsupported_protocol` stopped the connection.

Close codes: 1009 frame too large; 1013 try again later (reason `too_many_connections` or `fell_behind`); 4000 idle timeout (reason `idle`) or no `hello` in time (reason `no_hello`); 4001 unsupported protocol; 4002 unknown user. The client reconnects after every close except 4001 and 4002.

## 14. Items carried from earlier parts

| Item | In 2a? | Reason, and where a "no" goes |
|---|---|---|
| A binary wire format (thin-slice spec, section 12) | No | JSON frames are easy to read in tests, logs and for an agent, and the protocol test suites read them. No measurement shows that the encoding costs more than the queries. A later part measures frame sizes and CPU on a large app and then decides between `permessage-deflate` and a binary encoding. |
| Closing or refreshing the sessions of a deleted or role-changed user | Part of it | 1c owns sessions and tokens and closes or refreshes them. 2a puts the role into the session fingerprint, so a reconnect after a role change takes snapshots. A live connection keeps the role of its `hello` until 1c. |
| A trusted system write through the capture | No | Its users are sub-project 3 (hooks that write, raw SQL, jobs), 1c (auth writes `users`) and 1e (jobs). 2a makes it simple for them: the stamping pass gives `_seq` and tombstones to every captured row, whatever the write path, as long as it runs as a write batch of the writer and not through `with_writer`. Sub-project 3 adds the system user and the API. |
| Incremental maintenance of dependent subscriptions | No | The re-query of part 1b is correct by construction and its cost is bounded (`FEED_QUERY_PERMITS`, `MAX_SNAPSHOT_ROWS`). A later part replaces it behind the same property test when a measurement asks for it. 2a gives dependent subscriptions a snapshot on reconnect. |

## 15. Proof

Each bullet becomes a test.

- **Protocol (Rust, `crates/ferrobase-sync/tests/`):** `hello` with protocol 1 gets `ready` with every field; protocol 0 (no field), 2 and a string get `unsupported_protocol` with `supported` and close 4001; `resume` equal to the session gives `resumed: true`; another role (the user's role changes between two connections), another schema (a test schema with one more rule) and another database id each give `resumed: false`; `ping` gets `pong`; every new message parses from and serializes to the JSON of section 5.
- **`_seq` and tombstones (Rust, `ferrobase-data`):** after an insert, an update, a delete with a `cascade` row and a `setNull` row, every changed row's `_seq` is the commit's number and each deleted row (the cascaded one too) has a tombstone with it; a failed batch leaves no `_seq` change and no tombstone; a delete then an insert of one id in one batch leaves the row and a tombstone; `_seq` is never in a snapshot row or a change row; a stamping pass covers a row that a test writes with raw SQL inside a batch.
- **Migrations (Rust, `ferrobase-migrate`):** the canonical DDL has `_seq` and its index; `wanted_shape` has them; the generator writes `ADD COLUMN` and `CREATE INDEX` for a table without them, and a down step that removes them; a rebuild copies `_seq`; the start-up shape check refuses a table without `_seq`; the core migration `0003_seq.sql` and the example's `0002_seq.sql` equal what the generator writes (the bless mechanism of part 1a); a data directory of part 1b starts after the migration, old rows have `_seq` 0, and the horizon is the sequence number at that start.
- **Trim:** with a test clock, tombstones and write keys older than their retention go, the horizon becomes the largest deleted number, a clock that goes back never lowers the horizon, and a reconnect from below the horizon takes a snapshot.
- **Order differential (Rust, proptest, 2000 cases):** random rows of a collection with every orderable kind, nulls and one field with a read rule; random users; random order terms (1 to 3, each direction and nulls); random `limit`. The SQL window (both queries) equals a model in the test that sorts with the documented comparator, takes L rows and adds the tie of the L-th row's first-term value; and it equals the in-memory evaluation of `filter AND window_range(term, end)` over all rows. The hidden field sorts as null.
- **Window feed (Rust, protocol):** with `limit` 3: an insert before the end is an `insert`; an insert after the end gives nothing; an update that moves a row across the end is an `insert` or a `delete`; a delete inside is a `delete` and no fill row comes; an insert of a tie of the end value is an `insert`; a window with fewer rows than `limit` has no `until` and takes every later row; `until` given gives the same window as the `limit` that made it; a dependent collection with `orderBy` and `limit` follows the same rules through its re-query.
- **Limits of queries:** each `invalid_order` cause; `limit` 1001; a snapshot of 10 001 rows of a plain collection; a tie at the end that passes `MAX_SNAPSHOT_ROWS`; a connection above `MAX_CONNECTION_ROWS`; an `unsub` frees its count.
- **Reconnect property test (Rust, the core proof, 500 cases):** collections: plain, with a filter, ordered with a limit, with a field read rule, with `exists`, with a `cascade` and a `setNull` relation. A model client applies `snapshot`, `delta` and `change` frames to a map. Strategy: subscriptions, then batches of random writes by random users, with disconnects at random points (also between a commit and its `commit` frame, and during a `sub`); while the client is away, more random batches, including deletes, cascades, a re-insert of a deleted id, and a trim. After the reconnect and once the stream is idle (the `commit` of the last write, never a time), each model client's rows equal `Database::query` (or the window query with the stored `until`) for that user. The test also counts deltas and snapshots and asserts that both happen. Each failure is a defect: fix the server, keep the regression file.
- **Fallbacks:** each of the five conditions of section 8, one test each, gives a `snapshot`; a delta of 10 001 entries gives a snapshot.
- **Idempotent writes (Rust):** the same key and payload twice gives the same `seq` and one row; the same key with another payload is `key_reused`; a stored refusal is returned again and the batch does not run (a counter hook); a `storage` refusal is not stored; two connections send one key at once and the batch applies once; the key of another user is a separate key; a trimmed key runs again; a key that does not fit is `invalid_message`.
- **Limits (Rust, protocol):** a frame of 1 MiB + 1 byte gets close 1009 and a frame of 1 MiB passes; the 33rd connection of one user gets `too_many_connections` and close 1013; the total limit gives 503 (with a test limit of 2); a burst gives `rate_limited` from the 201st message in total (`hello` takes a token), an `unsub` past the limit still works, and the bucket refills; a client that sends nothing gets close 4000 after the idle timeout (with test durations); a client that answers pings stays; a slow client gets close 1013 `fell_behind`; `--allow-origin https://app.example.com` lets that origin in and refuses `https://app.example.com.evil.com`.
- **Client (vitest, against the real server):** an ordered and limited live query shows the right top K while another connection inserts before the end, inserts after it, moves a row across it and deletes inside it; a delete of 2 rows in a window of 5 makes core repair the window by itself: the window is full again, and the socket shows 3 `sub` frames in total (1 for the window, whose tie load gets no `sub`, and 1 with `limit: 5` for the repair of each delete; the count of the Task 1 model; Task 7 records the real count and explains a difference); a move of the window from 5 to 10 rows sends a `sub` whose `where` holds `whereFrom` and whose `limit` is 5; the number of live server subscriptions of one window, in steady state (1 in the model) and after 10 deletes (1 live, 11 `sub` frames in the model), is measured and reported (`MAX_SUBSCRIPTIONS` stays 100); ties at the end; a hidden field sorts as null; a `locale` order fails with `unsupported_order`; a reconnect (the test closes the socket from the server side) with changes in the gap gives `delta` frames and the right rows, without a flash of an empty list; a write whose `writeResult` is lost (the server closes the socket after the commit and before the answer) resolves once after the reconnect, and the row exists once; a server restart on the same data directory gives deltas; `unsupported_protocol` stops the connection.
- **Browser (Playwright, `e2e/`):** the page connects through a TCP proxy (`e2e/proxy.ts`, a Node test tool) that a test can cut. (1) Alice's socket is cut; Bob adds, edits and deletes notes; the proxy lets Alice reconnect; her list equals Bob's, and the WebSocket log of the page shows `delta` frames and no `snapshot` for the resumed subscriptions. (2) Alice adds a note and the proxy cuts the socket after the server's commit and before the `writeResult` reaches her; after the reconnect she sees exactly one such note and no error. (3) The example's "first five notes" list stays correct across a cut while Bob adds a note that sorts first. Each test runs with no console error.

## 16. Risks, and what Task 1 must find out first

1. **TanStack DB is a release candidate.** The pin is exact: `@tanstack/db` 1.0.0-rc.1.6 (the `latest` dist-tag on 2026-12-01; the `rc` dist-tag still names rc.1) and `@tanstack/react-db` 1.0.0-rc.1.6, which depends on that exact `@tanstack/db`. A later rc can change the contract of section 6. The facts of Task 1 are tests, so an upgrade shows what changed.
2. **The facts that Task 1 records here** (each as "Proved", "Refuted" or "Changed", with the file and line, as part 5a did):
   - A. The 0.15.2 to 1.0 changes that the adapter meets: `markError` is gone (`fail`, `reportError`, `reportHealthy` take its place); `begin({ snapshot })`; `refetch`; handler and receipt rules. The existing client tests and e2e pass after the upgrade.
   - B. What `loadSubset` receives, as JSON, for: the example's `orderBy(title)` with no limit; `orderBy(title).limit(5)`; that query after a delete in its window and after an insert before its end; a query with `where`, `orderBy` and `limit`; a join that loads the other side with `inArray`.
   - C. Whether core accepts a cursor page of `CONTINUATION_LIMIT` rows for a cursor load with no `limit`, and asks again when its window needs more.
   - D. Whether `defaultStringCollation: { stringSort: 'lexical' }` makes a text order pageable by cursor, and whether lazy ordered loading needs `autoIndex: 'eager'` with `defaultIndexType: BasicIndex` (the default `autoIndex` is `off` in rc.1.6, `types.ts` about line 937).
   - E. Whether core loads the next page by itself after a delete in a full window, with no frame from the adapter other than the `delete`.
   - F. That the example builds with `ferrobase build` and runs in the browser with `@tanstack/react-db` 1.0.0-rc.1.6.
   - G. That a TCP proxy in the e2e harness cuts a page's WebSocket and lets it reconnect, and that Playwright's `page.on('websocket')` shows the frames.

   **Task 1 results** (installed `@tanstack/db` 1.0.0-rc.1.6; paths are in `client/node_modules/@tanstack/db/src`; the tests are `client/tests/facts.test.ts` and `e2e/facts.spec.ts`; "short" loads below are written as `ordered(<stringSort>) limit= offset= cursor= refetch` or `unordered tie=<value>`):

   | Fact | Result | Evidence | Consequence |
   |---|---|---|---|
   | A | Changed | `types.ts` 446-520 (`SyncConfig.sync`: `reportError` 486, `fail` 494, `reportHealthy` 503, `begin({ snapshot })` 459, `invalidateLoadedSubsets` 518), `types.ts` 797-870 (`CollectionStatus`, `HealthNode`), `transactions.ts` 407 (`when('settled')`). All client tests, the example's `tsc` and the e2e suite pass. | See below. |
   | B | Proved, with details that the spec did not name | `facts.test.ts`, "fact B" (recorded JSON). | See below. |
   | C | Changed | `ordered-source-loader.ts` 859-906 (`loadPage` always gives `offset`, line 904), `subscription.ts` 1789-1806 (`providerLimit`); `facts.test.ts`, "fact C". | See below. |
   | D | Proved for `lexical`; `autoIndex` is not necessary | `utils/cursor.ts` 84 (`canExpressCursorOrder`), `ordered-source-loader.ts` 997-1012 (`loadBoundary` falls back to `loadFullSource`), 503-558 (`loadPrefix`, growth without an index); `facts.test.ts`, "facts D and E". | See below. |
   | E | Changed | `ordered-source-loader.ts` 477-501 (`loadOrderedPrefixRepair`), `query/live/ARCHITECTURE.md` 1028 and 1136 ("Core reissues the ordered prefix from the start"); `facts.test.ts`, "facts D and E". | See below. |
   | F | Proved | The example's `tsc`, `e2e/notes.spec.ts` on `ferrobase serve` and on `--prebuilt`, and `crates/ferrobase-build/tests/resolve.rs` (one copy of `@tanstack/db` in the bundle) pass with `@tanstack/react-db` 1.0.0-rc.1.6. | Nothing changes. |
   | G | Proved | `e2e/facts.spec.ts`: the page loads through `e2e/proxy.ts`; `cut()` closes the page's WebSocket (its `close` event); after `release()` a new WebSocket sends `hello`, receives `ready`, sends two `sub` and receives two `snapshot` frames; no console error. | Task 11 uses `startProxy` as it is. |

   - **A.** `markError` is gone. A subscription that the server ends after its first snapshot now calls `reportError(error)`; when the demand of that subscription ends, the adapter calls `reportHealthy(error)`. After the first ready, a sync problem is in `collection.health.failureReason` (and in the `sources` of a live query's `health`), not in `status`: the status stays `ready`, the rows stay, and `preload()` does not reject. The adapter calls `markReady()` at once, so it does not use `fail`. 0.15's `transaction.isPersisted.promise` is gone; it is `transaction.when('settled')` (the example's `lib/settle.ts` changed). `begin({ snapshot: true })` exists; the adapter does not use it. Consequence for Tasks 9 and 11: a reconnect snapshot keeps the `SubsetRows` diff; a subscription that a reconnect refuses goes to `reportError`; a test that checks a sync error reads `health.failureReason`, not `status`.
   - **B.** What `loadSubset` receives (20 notes, titles `a` to `t`, `defaultStringCollation: { stringSort: 'lexical' }`, no index):
     - `orderBy(title)`, no limit: one load `{ orderBy: [{ title, asc, nulls: 'first' }] }`. Its `orderBy` has NO `stringSort` (the collection default is not written into an unlimited order), no `limit` and no `offset`.
     - `orderBy(title).limit(5)`: `{ orderBy: [{ title, asc, first, stringSort: 'lexical' }], limit: 5 }` (no `offset` key without an index; `offset: 0` with an index), THEN a second load `{ where: eq(title, 'e') }` with no `orderBy` and no `limit`: core loads the complete tie of the boundary value itself.
     - After a delete in that window: `{ orderBy, limit: 5, refetch: true }` and the tie of the new boundary `{ where: eq(title, 'f'), refetch: true }` (fact E). After an insert before the end: no load.
     - `where(eq(private, false)).orderBy(title, 'desc').limit(5)`: `{ where, orderBy: [{ title, desc, nulls: 'first', lexical }], limit: 5 }`, then the tie `{ where: and(eq(private, false), eq(title, 'm')) }`.
     - A join (`notes` where `private`, joined to `users` on `owner = id`): `notes` gets `{ where: eq(private, true) }`; `users` gets `{ where: in(id, ['alice']) }`. Neither has an order.
     - Every load has `signal` and `subscription`.
     - Consequence for Task 7: the adapter gets plain filtered loads (ties, join sides) beside ordered ones. A tie load that a live window covers gets no server subscription (section 6, "Tie loads"); the window already holds its whole range, ties included. Any other plain load is one server subscription. A term with no `stringSort` takes the collection's default (`lexical`, which the adapter sets); only an explicit `locale` or `custom` is `unsupported_order`.
   - **C.** A live query never sends a cursor load with no `limit`. The ordered loader always gives an `offset` (0, or the rows it holds before the cursor), so the load's `limit` is the rows still needed. A window move from 5 to 10 rows (lexical, with an index) sends `{ orderBy, limit: 5, offset: 5, cursor: { whereFrom: gt(title, 'g'), whereCurrent: eq(title, 'g') } }`, then the tie of the new end. The recorded answers:
     - Rows of `whereFrom`, with the load's `limit`: the window fills.
     - Rows of `whereFrom`, at most `CONTINUATION_LIMIT` (2 in the test): core asks again from the page's end (`limit=3 offset=7`, then `limit=1 offset=9`) until the window is full. A short page is safe.
     - Rows of `or(whereFrom, whereCurrent)` with a limit (the load's or `CONTINUATION_LIMIT`): the tie rows at the cursor value count against the limit. The last page (`limit=1` from `k`) holds only `k`, core takes it as the end of the source, and the window stops at 9 rows of 10 with no further load. This is a stuck window.
     - Rows of `or(whereFrom, whereCurrent)` with no limit: the window fills.
     - Consequence for Task 7 (section 6, "The adapter", now says it): a cursor load selects `whereFrom` only (core loads the tie itself), and sends the load's own `limit`, not `offset + limit`; the adapter ignores the `offset` of a cursor load. `CONTINUATION_LIMIT` is removed: no live-query path needs it.
   - **D.** With the default `locale` order, core cannot express a text cursor: after the first page (`limit: 5`) it sends one load of the whole source (`{}`, no `where`, order or limit), with or without an index, and no load after a delete or a window move. With `lexical` and no index, every load is a bounded prefix from the start (`limit: 5`; a window of 10 is `limit: 10`, and a prefix that a filter thins doubles), never a cursor, and core prints a `console.warn` ("orderBy with limit requires an index on \"title\" ...") once for each limited query. With `lexical` and `autoIndex: 'eager'` with `defaultIndexType: BasicIndex`, a window move sends a cursor page (fact C), and no warning shows. Consequence for Task 7: `defaultStringCollation: { stringSort: 'lexical' }` is necessary. `autoIndex` is not necessary for correct windows; without it, growth re-reads the prefix from the start, and the dev console shows the warning. Ruling: Task 7 sets `autoIndex: 'eager'` with `defaultIndexType: BasicIndex`, so that core sends cursor pages and shows no warning.
   - **E.** After a delete in a full window, core loads by itself with no frame from the adapter other than the `delete`, but NOT the next page by cursor: it runs a bounded repair from the start, `{ orderBy, limit: offset + limit, refetch: true }` (no `offset`, no cursor), then the tie of the new end with `refetch: true`. Each delete starts a repair, and a later one replaces an earlier one (two deletes gave two prefix loads and one tie load). Consequence for Task 7: a `refetch` load makes a new server subscription (a new window with a new end value), and core releases the old one with `unloadSubset`; the client test of section 15 expects a `sub` with `limit: 5` for each delete, not a `sub` with a cursor.
     - A rule that answered such a repair from the live window with no new `sub` (when the `where` and `orderBy` are equal and the limit is at or below the live one) was tried after Task 1 in a model: core with the adapter's demand rules over an in-memory server with fixed-end windows (`.superpowers/sdd/2026-12-02-sync-2a-queries-reconnect/evidence/task-1-demand-rules-model.test.ts.txt`). The live window keeps its old end value, so after a delete it holds fewer rows than the limit. With that rule and the tie rule, 2 deletes filled the window again (1 `sub`, a cursor page), but after 10 deletes the window was wrong (`abr`, not `abmno`), after 40 `sub` frames. With that rule alone, the window was wrong after every second delete (for example `abt`), and 10 deletes took 153 `sub` frames. With a new `sub` for each `refetch` and the tie rule, 10 deletes gave the right window, 11 `sub` frames, and 1 live subscription at the end; 2 deletes gave 3 `sub` frames. So the spec keeps "a `refetch` load is a new server subscription". Consequence for Task 9: when the adapter refetches on its own (a reconnect snapshot), each served prefix stays whole because each window has a fixed end (section 6), so it need not call `invalidateLoadedSubsets()`.
3. **Text order.** Server text order is code point order; TanStack DB's `lexical` is UTF-16 order. For text that mixes characters from U+E000 to U+FFFF with characters above U+FFFF, the client can order two rows otherwise than the server, and a window can then miss a row at its end. Open decision 1.
4. **Windows grow.** A fixed end value keeps prefixes whole but lets a window grow with inserts into its range, and an open window takes every later row. A long-lived feed holds many rows on the client, and its snapshot after a reconnect can pass `MAX_SNAPSHOT_ROWS`.
5. **The new cap on plain snapshots.** An app with an unlimited live query of more than 10 000 rows now fails with `too_many_rows`. Open decision 2.
6. **Writer cost.** Each commit reads `_meta`, each delete writes a tombstone, each write stores its key, and the stamping pass walks the batch's captured changes in memory. Task 3 and Task 4 measure a batch of 1000 inserts and a delete that cascades to 1000 rows, before and after, and record the numbers.
7. **Delta size.** A collection where many users change many rows makes deltas of many deletes for ids that the client never held. `MAX_DELTA_ENTRIES` turns such a delta into a snapshot.

## 17. Decisions made in this spec

| Decision | Reason |
|---|---|
| A window is a fixed range of the first order term's value (`until`), not a count of rows; no row is removed when the window passes its limit, and no fill row is sent | TanStack DB's served prefix is a range up to a boundary value, and core pages and repairs by itself. A count window that drops its last row leaves a hole in a served prefix. |
| Window membership uses the first order term only | TanStack DB loads the complete tie of the first term; the other terms only order rows on the client. |
| A windowed subscription takes a delta on reconnect | Its window is a filter with a fixed end value, which the client sends back, so the proof of section 8 holds. |
| A hidden field sorts as null | The same rule as a filter in part 1b; the order then tells nothing about the hidden value. |
| The adapter sets `stringSort: 'lexical'` and `autoIndex: 'eager'` with `BasicIndex`, and refuses `locale` and `custom` text orders | Only `lexical` can be paged by a cursor, and only with an order index; `locale` and `custom` make core load the whole source. |
| A tie load that a live window covers gets no server subscription | The window holds its whole range, ties included (fact B). |
| The adapter folds an `offset` with no cursor into `limit`, and the cursor's `whereFrom` into `where` | The server then has one form of window, and the result is still a prefix. A cursor load keeps its own `limit` (fact C). |
| One snapshot cap for all collections (`MAX_SNAPSHOT_ROWS`) | A single frame and a single query must be bounded for every subscription. |
| `resume` in `hello` and `session` in `ready` decide whether `since` is used | One comparison covers the database, the schema, the user and the role. |
| The schema version is a hash of the compiled schemas and the migration ledger | A rule change has no migration, and a data migration has no schema change: both must end deltas. |
| `_tombstones` and `_writes` are made by `Database::open` | They are bookkeeping like `_meta`, not collections; packages cannot own them. |
| `_seq` is not sent to clients | The client needs only the frame numbers; the column is the server's index for deltas. |
| A write key is random (128 bits) and scoped to the user | No client state is needed across reloads, 2c's UUID fits, and one user cannot probe another's keys. |
| Only decided refusals are stored for a key | A transient failure must run again on retry. |
| Unanswered and unsent writes wait 60 s for the reconnect | A short network loss then costs the user nothing; a long one gives a clear error, as before. |
| The rate limit refuses a message, not the connection | A busy client keeps its subscriptions; `unsub` and `ping` always pass, so a client can always reduce its load. |
| The client sends its own `ping` | A browser does not show WebSocket pings to JavaScript. |
| `with_writer` row writes raise the horizon | They bypass the capture, so they have no `_seq`. |
| Trimming runs before a write batch, at most once an hour | No timer thread; a server with no writes has nothing new to trim. |
| `--allow-origin` adds to the localhost origins | The safe default stays; a deployment names its own origins. |

## 18. Open decisions for the owner

1. **Text order.** Keep `BINARY` (code point order) for all text comparisons and accept the rare difference from JavaScript's `<` (characters from U+E000 to U+FFFF against characters above U+FFFF), or register a UTF-16 collation in SQLite and use it for every text comparison and order (the rule SQL, filters and windows), with the in-memory check changed to match. Recommendation: keep `BINARY` in 2a and document the difference; the change is local to the collation if a real app meets it.
2. **The 10 000-row cap on plain snapshots.** Recommendation: keep it; an app pages with `orderBy` and `limit`, and one frame stays bounded.
3. **The TanStack DB version.** Pin `1.0.0-rc.1.6` (the newest; the `rc` dist-tag still names `1.0.0-rc.1`). Recommendation: rc.1.6, because the contract of section 6 is read from it.

## 19. Changes made during the build

Each line is a ruling of the build that changed or refined this design. The body above states the result.

- The window is a fixed range of the first order term's value, not a count of rows (Task 1, fact E). A `refetch` load is a new server subscription: a model of TanStack DB with the adapter showed that a rule that answered it from the live window gave wrong windows after many deletes.
- A cursor load is sent as `where AND whereFrom` with the load's own `limit`. The form `or(whereFrom, whereCurrent)` with a limit made the window stop at 9 rows of 10 (fact C).
- The adapter sets `autoIndex: 'eager'` with `BasicIndex`, beside `stringSort: 'lexical'`. Without an index, core re-reads longer prefixes from the start and prints a warning for each limited query (fact D).
- After the first ready, a sync problem is in `collection.health.failureReason`; the status stays `ready` and the rows stay (fact A). A test of a sync problem reads `failureReason`, never `status`.
- The server reads `t` and `protocol` of a first `hello` leniently, before the strict parse. A newer client's `hello` with unknown fields gets `unsupported_protocol`, not `invalid_message`.
- The session fingerprint puts the length of each text field before its bytes, so that no split of the same bytes between two fields gives the same input.
- `Database::with_writer` raises the horizon itself when its closure changed a row of a collection. A marker `_meta('dirty')` covers a crash between the closure's commit and the raise: `Database::open` raises the horizon when it finds the marker.
- An update that changes a row's `id` (raw SQL) is the delete of the old id and the insert of the new one: a tombstone and a new `_seq`. Every stamping `UPDATE` must change exactly one row.
- A hook that panics gets the code `hook_rejected`, but its answer is not stored for the write key: a panic is not a decision about the payload.
- Every write has one wait limit, `MAX_WRITE_WAIT_MS` from its creation, in every state of the connection. A write that already has `ok` resolves at the limit, also when the stream has not reached its number: it is committed.
- The server passes the window's range to the queries apart from the client's filter. The range is not subject to the operator check of a client filter, because the server builds it from validated order terms.
- A `sub` with `since` and `limit` (not `until`) gets a snapshot: its end value would come from the rows of now. The client sends `until` (or nothing, for an open window) after the first snapshot.
- After a reconnect, `MAX_CONNECTION_ROWS` counts only the rows of the deltas and snapshots of the new connection.
- `SUB_QUERY_PERMITS` (8) bounds the queries of `sub` that run at once over all connections, so that the clients of a restarted server do not open a read transaction each at the same time.
- The task loop of a connection owns the wait of a `sub` (its permit and its query). During the wait it keeps reading the socket: it answers `ping` at once, keeps the other client frames in order, keeps its commits (at most 8 × `COMMIT_BUFFER`), and its keepalive pings and idle time work. After the answer it sends the queued commits one commit at a time, then handles the queued frames. Before, the wait blocked the loop: the channel could overflow (close `fell_behind`), and a silent server for more than 35 s made the client drop a healthy socket and join the end of the queue again: a reconnect storm after a restart.
- Writes reach the server in the order of the app. The invariant: the client never has a write on the wire, or sends one, while an earlier write (by creation order) is refused for rate and not yet sent again, and it never sends a refused write again while a later write is on the wire; a write frame enters the send queue at its creation-order place. A refused write that a later write overtook rejects with `rate_limited` and is not stored. A write that waits for the rate while the socket is open rejects at its wait limit with `rate_limited`, not `offline`.
- While the frame queue of a waiting connection is full, the server does not read the socket, and the idle time does not run against the client. The handshake refuses a `Sec-WebSocket-Key` that is not base64 of 16 bytes with 400, and another `Sec-WebSocket-Version` than 13 with 426 and `Sec-WebSocket-Version: 13`. A binary frame during a wait is refused in its arrival order.
- A frame over `MAX_FRAME_BYTES` closes with a closing handshake: the server refuses it from its header, sends 1009, then reads and drops the rest of the frame (a 4 KiB buffer) until the client closes or 2 s pass. The server makes the WebSocket handshake itself, so that it keeps the raw socket under the WebSocket for this read.
- A restore of a data directory by hand from an older backup makes sequence numbers go back. `ferrobase data new-id --data <dir>` writes a new database id, so every session fingerprint changes and every client takes snapshots. Part 1e's restore calls the same code.
- `hello` takes a token of the message bucket. Before `hello`, every message takes a token, also `unsub` and `ping`. In a burst, the first refusal is the 201st message in total.
- `ready.limits` carries `ratePerSecond` and `rateBurst`. The client paces its `sub` and `write` frames by them, with a margin (`RATE_MARGIN`, 0.8), and `rate_limited` is transient for the client: it sends the frame again after `RATE_RETRY_MS`, and the app gets no error.
- A socket with no valid `hello` closes after `PRE_HELLO_TIMEOUT` (10 s) from its open, with 4000 and the reason `no_hello`. After `unknown_user` the server closes the socket at once with 4002, and the client does not reconnect.
- An `id` of `sub`, `unsub` or `write` has at most `MAX_ID_BYTES` (128) bytes. A longer id is `invalid_message`, and no answer echoes it.
- The connection's loop takes a waiting frame of the client before the idle time (a biased `select`), so a healthy client is never closed with 4000 after a long block of the server.
- The hidden test flags `--ping-interval-ms` and `--idle-timeout-ms` must each be at least 100 ms, and the ping interval must be below the idle time.
- The client reports `too_many_connections` once for each episode (until the next `ready`), not at each back-off attempt.
- The client's back-off list `RECONNECT_DELAYS_MS` is frozen. A subscription handler writes to the store before it returns; a store write that throws drops the open transaction and puts the holder state (`SubsetRows`) back, and a first snapshot that the store refuses rejects its load with `handler_failed`.
- A covered tie load with `refetch: true` gets no new subscription: the tie rule runs first.
- Lane g194 (2027-01-01) replaced "a `refetch` load is a new server subscription" and the `unsupported_order` of a sum above `MAX_LIMIT`. An ordered load with a limit is served from a chain of windows of one family (the same `where`, `orderBy` and `expand`). Each window is one `sub` of at most 1000 rows, starting after the end of the window before it. A load, a cursor page or a repair resolves when the chain's windows hold at least the rows it needs after its start (the distinct ids whose stored row is after the start), or when the chain's tail has no end. Else the chain adds one window after its tail, with the limit `min(1000, max(rows still needed, rows the chain holds))` for a cursor page or a repair. The Task 1 model of fact E answered a repair by the limit of a thinned window; the chain answers by its rows, so it never answers with too few. An unordered load with the family's `where` is covered by a chain that reaches the end. The client tests of section 15 now count 2 `sub` frames for the 2 deletes (the window and one window of read-ahead) and 4 for the 10 deletes.

## 20. Known limits

- A row can be absent from the store for a moment after a reconnect. Example: while the client was away, the row moved from the range of one subset to the range of another, disjoint subset. The delta of the first subset removes the row, and the delta of the second subset puts it back.
- A delta's `deletes` can name the id of a row that the user cannot read (section 8, the accepted cost). No field of such a row is sent.
- Text orders by code point (UTF-8 bytes). JavaScript's `<` compares UTF-16 code units, which differs only between a character from U+E000 to U+FFFF and a character above U+FFFF (most emoji). A window whose end falls between two such texts can miss a row at its end (open decision 1, kept by the owner).
- A window grows with inserts into its range, and an open window takes every later row. After a long offline time, the snapshot of such a window can pass `MAX_SNAPSHOT_ROWS`; the subscription then ends with `too_many_rows` and shows in `health.failureReason`.
- An unlimited subscription holds at most 10 000 rows. A larger list needs `orderBy` and `limit`.
- A write made while offline waits at most 60 seconds (`MAX_WRITE_WAIT_MS`). The offline write queue of part 2c removes this limit.
- The server has no limit for each client address. That limit belongs to the reverse proxy in front of the server.
- A client that is not a browser must read its socket while it sends: the server reads a client frame before a passed idle time (a biased `select`), but a client that stops reading during a long send can still be closed with 4000 or `fell_behind`. A browser and the TypeScript client read all the time.
- Test gaps of the reconnect property test (`crates/ferrobase-sync/tests/reconnect_property.rs`). Its generators do not make: writes sent by the model clients over the wire (the test writes through the database), an `unsub` or a new `sub` on a live connection, contention for the permits of `sub`, two connections of one user, and a change of a user's role or id between connections. Other tests cover each of these alone (`write_keys.rs`, `protocol.rs`, `sub_queries.rs`, `envelope.rs`), not together with random histories.
