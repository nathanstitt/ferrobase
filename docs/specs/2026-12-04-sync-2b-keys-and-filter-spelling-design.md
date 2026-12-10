# Sync 2b, revised: ids, filter spelling, key subscriptions and expand as a prefetch

Date: 2026-12-04. Status: built. Part 0 and Part A are merged. Part B is built on the branch `key-subscriptions` (2026-12-05); section 22 lists the changes made during its build.

Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 5 ("Queries"). Builds on part 2a (`docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`) and on part 2b-1 (aggregates, sections 8 and 17 of `docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md`).

**This spec replaces sections 6, 7, 16 (the expand items) and 18 of the 2b spec.** The expand of pull request 7 (the server owns the membership of related rows) is not merged. Sections 13 and 14 say what of its code stays.

## 1. Goal

0. **Part 0.** Every row id is a ULID, and the server checks it.
1. **Part A.** The filter tree gets Hasura's spelling. It becomes the one public filter format: sync, aggregates, access rules in the compiled schema, and the later HTTP API.
2. **Part B.** Related rows are live through subscriptions that the CLIENT owns, one for each target collection (the model of pbtsdb). The server keeps no membership of related rows. `expand` stays, as a prefetch only.

## 2. Why Part B replaces pull request 7

Pull request 7 kept, for each connection and each expansion, the member rows of each relation in server memory. That one choice caused:

- queries inside the commit step of the connection (up to 97 for one subscription and one commit);
- memory for each connection (an estimate: about 35 MB at `MAX_CONNECTION_ROWS`);
- a full snapshot at every reconnect, because the membership is lost with the connection;
- client code that lends rows of an expansion to joins and takes them back (loans, promotion, demotion).

In the new model the membership is derived on the client from rows that it holds: a forward relation's target is the value of the link field; a back-relation's children are the rows whose link field is the parent's id. A relation is then a plain subscription on the target collection, "the rows whose `<field>` is one of these values". Part 2a's delta applies to it with no special case.

What the new model gives up: an exact cap of children for each parent (section 9.3), and one subscription for the whole tree (there is now one for each target collection and field).

## 3. Parts, order, branches

| Part | Content | Protocol version | Branch |
|---|---|---|---|
| 0 | Ids are ULIDs | 2 (no frame changes) | from `main`, after pull request 6 is merged |
| A | Filter spelling | 3 | from Part 0 |
| B | Key subscriptions, expand prefetch, client | 4 | from `sync-2b-expand`, with Part A merged in (section 22) |

- Part 0 goes first: it changes the ids in every test, and Parts A and B then write their tests once with the final ids.
- Part A goes before Part B: Part B's frames carry filters, and a rename after Part B would touch its tests twice.
- Version 3 was the number of pull request 7. It was never merged, so the number is used again.
- A server serves exactly one version (2b spec, section 4). There is no reader of the old spelling.

## 4. Not in this spec

| Item | Where |
|---|---|
| New operators (`_like`, `_ilike`, `_regex`, JSON containment) | Later; the spelling reserves the names (section 5.6) |
| A filter through a relation (`author: {name: {_eq: ...}}`), order by a related field | A later design |
| The HTTP API and the Rust client | Their own sub-project; they use the format of Part A |
| A GraphQL endpoint | Not planned |
| An exact cap of children for each parent | Dropped |
| A replay queue for a detached connection | Not needed: every subscription reconnects by delta |

---

# Part 0: ids

## 4a. The rule

- The `id` of every row is a **ULID**: 26 characters of Crockford base 32, upper case, the first character `0` to `7` (the value has 128 bits: 48 bits of time in milliseconds, then 80 random bits). The check is `^[0-7][0-9A-HJKMNP-TV-Z]{25}$`.
- A lower-case ULID is refused: one id has one text. The server does not check the time part.
- The storage does not change: `"id" TEXT PRIMARY KEY`, relation fields `TEXT`, ordinary rowid tables. (Measured on SQLite 3.53 with 300 000 parents and 900 000 children: ids in time order insert about 10 times faster than random ids when the database is larger than the cache; `WITHOUT ROWID` makes the delta read 4 times slower; a 16-byte blob saves 21% of the file against ULID text and is not taken, by the owner's decision.)

## 4b. Where the server checks

| Place | Refusal |
|---|---|
| An insert (`check_types`, for the complete row) | `invalid_row`: "the id must be a ULID (26 characters, upper case)" |
| `hello.user_id` (a user id is the id of a `core/users` row) | `invalid_message` |
| The values of a key subscription (Part B, section 9.2) | `invalid_keys` |

- A relation value needs no check of its own: its foreign key needs a row, and that row's id passed the check.
- A literal in a filter or a rule is not checked: a text that is no ULID equals no id.
- The server makes no id in this part. The HTTP API can add that later.
- There is no path for old data: no deployment is live. A development data directory with other ids is deleted by hand; rows that exist are not checked again.

## 4c. The client

- `@ferrobase/client` exports `newId(): string`. Inside one millisecond it raises the random part by one (the ULID spec's monotonic rule), so that the ids of one client sort in the order of creation. It uses `crypto.getRandomValues`.
- The README, the example and every doc use `newId()` where they use `crypto.randomUUID()` today.

## 4d. Tests

- The tests get one helper for each language that gives a fixed ULID for a short name, and one that gives ULIDs in a stated order. A test that depends on the order of ids (a window's tie-break, the first 1000 children) says so through the second helper.
- No test keeps a readable id (`alice`, `n1`) in a row. About 440 literals in Rust and TypeScript change.

## 4e. Known limit

A ULID holds its creation time. Part 2a sends the ids of deleted rows, and of changed rows that no longer match, to a client that cannot read those rows (2a, "The accepted cost"). Such a client can now also read when each of those rows was made.

---

# Part A: filter spelling

## 5. The format

### 5.1 Grammar

A **condition** is a JSON object. Each entry is one condition, and the object is true when ALL its entries are true. `{}` is true.

| Key | Value | Meaning |
|---|---|---|
| `<field>` | an object of operators (5.2) | every operator holds for the field |
| `_and` | a list of conditions | all hold; `[]` is true |
| `_or` | a list of conditions | at least one holds; `[]` is false |
| `_not` | a condition | the condition does not hold |
| `_user` | `{"id": {operators}}` or `{"role": {operators}}`, or both | the operators hold for that value of the calling user. Rules only. |
| `_exists` | section 5.4 | Row rules only. |

A field name matches `^[a-z][a-z0-9_]*$`, so it never starts with `_`. Every key that starts with `_` and is not in this table is refused with a message that names it.

### 5.2 Operators

| Operator | Value | Meaning |
|---|---|---|
| `_eq`, `_neq` | an operand | equal; not equal |
| `_gt`, `_gte`, `_lt`, `_lte` | an operand | ordering |
| `_in`, `_nin` | a list of at most `MAX_LITERALS` (100) literals | in the list; not in the list |
| `_is_null` | `true` or `false` | the field is null; the field is not null |

An **operand** is one of:

- a literal: text, a number or a boolean;
- `{"_field": "<name>"}`: another field of the same row;
- `{"_user": "id"}` or `{"_user": "role"}`: a value of the calling user. Rules only.

`null` is not an operand: `{"_eq": null}` is refused with "use _is_null". A list of `_in` or `_nin` may hold `null`.

### 5.3 Examples

```json
{"private": {"_eq": false}}
{"_or": [{"private": {"_eq": false}}, {"owner": {"_eq": {"_user": "id"}}}]}
{"_or": [{"owner": {"_eq": {"_user": "id"}}}, {"_user": {"role": {"_eq": "admin"}}}]}
{"state": {"_in": ["draft", "open"]}, "due": {"_gte": 20261201, "_lt": 20270101}}
{"_not": {"author": {"_is_null": true}}}
{"starts": {"_lt": {"_field": "ends"}}}
```

### 5.4 `_exists` (row rules)

```json
{"_exists": {"_collection": "members", "_on": {"project": {"_field": "project"}, "user": {"_user": "id"}}}}
```

- `_collection`: the other collection (a short name of the same package, or `core/users`).
- `_on`: 1 to `MAX_PAIRS` (8) entries. The key is a field of the OTHER collection. The value is an operand: a literal, `{"_field": ...}` (a field of the row that the rule is evaluated on) or `{"_user": ...}`. Each pair is an equality by the rule of `_eq`; `null` is allowed here as a literal, as today.
- Limits and meaning as today (`MAX_EXISTS` 4; the other collection's read rule is not applied).

### 5.5 Meaning, and where it differs from Hasura

Replaced by `2026-12-04-null-three-valued-logic-design.md` (protocol 5). The text below is the meaning of protocol 4.

The engine does not change. The meaning of each operator is the one of part 1b. It equals what TanStack DB computes on the client for the same `where`, except where TanStack DB's three-valued result is unknown and the server's is true, which can happen only when a value is null (section 20). Hasura follows SQL's three-valued logic; Ferrobase does not.

| Case | Ferrobase | Hasura |
|---|---|---|
| `_neq` on a field that is null | true | no match |
| `_nin` on a field that is null (null not in the list) | true | no match |
| `_in` with `null` in the list, field is null | true | no match |
| `_eq` of two fields that are both null | true | no match |
| An ordering with null, or of values of two kinds | false | no match, or a cast |
| `_eq: null` | refused | refused |
| A field compared with a field | `{"_eq": {"_field": "b"}}` | `_ceq: "b"` |
| A value of the user | `{"_user": "id"}` | the text `"X-Hasura-User-Id"` |

The README gets this table.

### 5.6 Reserved names

`_like`, `_nlike`, `_ilike`, `_nilike`, `_similar`, `_nsimilar`, `_regex`, `_nregex`, `_iregex`, `_niregex`, `_contains`, `_contained_in`, `_has_key`, `_has_keys_any`, `_has_keys_all`, `_ceq`, `_cne`, `_cgt`, `_clt`, `_cgte`, `_clte`. Today each is refused as "not supported". A later part can add them with Hasura's meaning where the three evaluators (SQLite, the server's in-memory check, TanStack DB) can agree.

## 6. The tree in the code

- `Expr`, `RuleTree`, `check`, `eval` and `to_sql` do not change. Only the JSON form changes: `Serialize` and `Deserialize` of `Expr`, `Exists`, `Operand`, `RuleTree` and `RowRule`.
- Reading, from the JSON form to the tree:

| JSON | Tree |
|---|---|
| an object with n entries | n = 1: the entry; else `And` of the entries, in the order of the keys as sorted text |
| `{"f": {"_eq": x}}` | `Eq(Field(f), x)`; an object with n operators is `And` of n comparisons |
| `_neq`, `_gt`, `_gte`, `_lt`, `_lte` | `Ne`, `Gt`, `Gte`, `Lt`, `Lte` |
| `_in: [...]` | `In(Field(f), [...])` |
| `_nin: [...]` | `Not(In(Field(f), [...]))` |
| `_is_null: true` / `false` | `Eq(Field(f), Value(Null))` / `Ne(Field(f), Value(Null))` |
| `_user: {"id": {"_eq": x}}` | `Eq(User("id"), x)` |

- Writing, from the tree to the JSON form (the **canonical form**: what the builders send and what `ferrobase schema print` shows):
  - a comparison is one object with one field and one operator;
  - `And` is `{"_and": [...]}`; `And([])` is `{}`; `Or` is `{"_or": [...]}`; `Not(In)` is `_nin`; any other `Not` is `_not`;
  - a comparison with a field on one side only puts the field on the left (an ordering turns round: `Lt(Value(3), Field(a))` is `{"a": {"_gt": 3}}`); with a user value and no field, the user value is on the left under `_user`;
  - a comparison of two literals has no JSON form. In a rule, the TypeScript builder refuses it when the schema is compiled ("compare a field or a value of the user"), so no compiled schema holds one. In the `where` of a live query, the client folds it by the server's rules before it sends the filter: true is `{}`, false is `{"_or": []}`.
- Reading the canonical form gives the same tree back. A test proves it on random trees (section 16).
- A duplicate key in one object is refused (the reader takes the entries one by one; it does not go through a map that keeps the last one).
- The limits stay: `MAX_NODES` (256) counts the nodes of the tree after reading, `MAX_LITERALS` (100), and the byte limit of a filter.
- `Masked` has no JSON form, as today.
- Added in the build, beyond the first text of this spec:
  - A compiled schema that names a collection two times, or a field of one collection two times, is refused (`the collection "t" appears twice`, `the field "s" appears twice`).
  - A field with no operator, `{"a": {}}`, is refused (`has no operator`).
  - `_in` and `_nin` under `_user` are refused (`"_in" needs a field`).
  - A message that names a key of the input shows it as JSON text (escaped), cut to 64 characters.

## 7. What Part A touches

| Place | Change |
|---|---|
| `ferrobase-data`: `expr.rs`, `rule.rs` | The JSON form (section 6) |
| Compiled schemas (the core schema inside the binary, `schema print`, every fixture) | The new form. The schema version changes, so every session is new once. |
| `client/src/schema.ts` (the rule builder) | Writes the canonical form. The functions and their types do not change, so no `schema.ts` of an app changes. |
| `client/src/collection.ts` (`compileFilter`), `aggregate.ts`, `protocol.ts` | Write the canonical form; `isNull` and `isUndefined` become `_is_null: true`; `not(eq(f, null))` becomes `_is_null: false` |
| `sub.where`, `agg.where` | The new form; protocol version 3 |
| README, the design spec section 5, the 2b spec's examples | The new form and the table of section 5.5 |

No migration, no change of a table, no change of SQL text.

---

# Part B: key subscriptions and expand as a prefetch

## 8. Wire protocol (version 4)

Client to server:

| Message | Fields |
|---|---|
| `sub` | as 2a, with EXACTLY ONE of `where` (a condition or null; with the optional `orderBy`, `limit`, `until`) and `keys` (`{field, values}`). Optional with both: `expand` (1 to 16 paths) and `since`. |
| `keys` | `sub`, `n` (a number that the client chooses, larger for each `keys` of the subscription), and at least one of `add` (a list of values) and `remove` (a list of values); optional `since` (applies to `add`) |

Server to client:

| Message | Fields |
|---|---|
| `snapshot`, `delta` | as 2a, and `expanded` when the `sub` has `expand` (section 10) |
| `change` | as 2a, and `expanded` on an `insert` or `update` when the server computed one (section 10.3). No `path`. |
| `keyed` | `sub`, `n` (of its `keys`), `seq`, `values` (the added values), `rows`, `full` (boolean), `deletes` (only when `full` is false, so only when the `keys` had `since`), and `expanded` (only when the `sub` has `expand` and the `keyed` has new values) |
| `error` | as 2a, `n` for an error that answers a `keys` frame, and `limit` for an error that a limit caused (the rules below) |

The rules of `n` on an `error`:

1. An error that answers a `keys` frame has `id` (the frame's `sub`) and `n` (the frame's `n`, when it is an unsigned integer).
2. The server puts `n` on every error that answers a `keys` frame. This includes `not_ready` and a `sub` id that is too long.
3. An error that refuses a `sub` or ends a subscription has no `n`.
4. So an error with the subscription's id and no `n` ends the subscription.
5. The client sends that `sub` again only after `rate_limited` and `storage`.

The rules of `limit` on an `error`:

1. `limit` names the limit that refused the frame or ended the subscription. It is a string with one of the values in the table below. An `error` with a different code has no `limit`.
2. Every `too_many_rows` has `limit`: `"answer"`, `"subscription"`, `"connection"` or `"search"` (part 1d). This applies to a `sub` with `keys`, a `sub` with `where`, and a `keys` frame, and also to an error that ends a subscription.
3. An `invalid_keys` that a limit caused has `limit`: `"set"` or `"connection"`. An `invalid_keys` for a bad field or a bad value (not a ULID, an empty `values` in `sub`) has no `limit`.

| `limit` | Code | The limit | What the client can do |
|---|---|---|---|
| `answer` | `too_many_rows` | The rows of one answer (a `snapshot`, a `delta` or a `keyed`) pass `MAX_SNAPSHOT_ROWS` (10 000). | Send fewer values in one frame (section 20). |
| `subscription` | `too_many_rows` | The rows of one subscription pass `MAX_SNAPSHOT_ROWS`. For a refused frame, this is a subscription of a dependent collection or a subscription with `search` (part 1d): the answer fits, but the subscription would hold more rows than the limit (section 9.5). For an error with no `n` (the end of a subscription), the rows of a live subscription grew past the limit. | Fewer values in a frame do not help. Only a smaller set helps (`remove`, or a second subscription). |
| `connection` | `too_many_rows` | The subscriptions of the connection would hold more than `MAX_CONNECTION_ROWS` (100 000) rows. The server checks this before the query (the connection is at the limit) and after the query (the answer does not fit). | Send `unsub`, or `remove` values in a subscription. Fewer values in a frame help only when the connection is below the limit. |
| `search` | `too_many_rows` | A search read more than its budget of progress-handler operations (`Limits::search_ops`, default `MAX_SEARCH_OPS` 5 000 000; the 1d spec, section 8.7), at a `sub` or in a live search. | Only another search text helps: narrow the search. The client does not split or send again the `sub`. |
| `set` | `invalid_keys` | One key set or one frame: more than `MAX_KEY_VALUES` values or `MAX_KEY_SET_BYTES` bytes in the set, or a list of a `keys` frame longer than `MAX_KEY_VALUES` (section 9.4). | Send fewer values, or use a second subscription. |
| `connection` | `invalid_keys` | The key sets of the connection would hold more than `MAX_CONNECTION_KEY_VALUES` values (section 9.5). | Send `unsub`, or `remove` values in a subscription. |

```json
{"t":"error","code":"too_many_rows","message":"the result has more than 10000 rows; a filter or a limit must narrow it","id":"k1","n":3,"limit":"answer"}
{"t":"error","code":"invalid_keys","message":"a key subscription holds at most 10000 values","id":"k1","limit":"set"}
```

The frames `cap` and `change.path` of pull request 7 do not exist.

In the example, each id (`n1`, `a1`, `u1`, ...) stands for a ULID.

```json
{"t":"sub","id":"s4","collection":"notes/notes","where":{"private":{"_eq":false}},"expand":["author","comments_via_note"]}
{"t":"snapshot","sub":"s4","seq":57,"rows":[{"id":"n1","title":"a","private":false,"owner":"u1","author":"a1","_version":1}],"expanded":[{"path":"author","collection":"notes/authors","rows":[{"id":"a1","name":"Alice","user":"u1","_version":3}]},{"path":"comments_via_note","collection":"notes/comments","rows":[{"id":"c1","note":"n1","body":"hi","_version":1}],"capped":[]}]}
{"t":"sub","id":"k1","collection":"notes/authors","keys":{"field":"id","values":["a1"]},"since":57}
{"t":"delta","sub":"k1","since":57,"seq":57,"rows":[],"deletes":[]}
{"t":"sub","id":"k2","collection":"notes/comments","keys":{"field":"note","values":["n1"]},"since":57}
{"t":"delta","sub":"k2","since":57,"seq":57,"rows":[],"deletes":[]}
{"t":"change","sub":"s4","seq":58,"event":"insert","row":{"id":"n2","title":"b","private":false,"owner":"u2","author":"a2","_version":1},"expanded":[{"path":"author","collection":"notes/authors","rows":[{"id":"a2","name":"Bob","user":"u2","_version":1}]},{"path":"comments_via_note","collection":"notes/comments","rows":[],"capped":[]}]}
{"t":"commit","seq":58}
{"t":"keys","sub":"k1","n":1,"add":["a2"],"since":58}
{"t":"keyed","sub":"k1","n":1,"seq":58,"values":["a2"],"rows":[],"deletes":[],"full":false}
{"t":"change","sub":"k1","seq":59,"event":"update","row":{"id":"a2","name":"Bob B.","user":"u2","_version":2}}
{"t":"commit","seq":59}
```

## 9. Key subscriptions on the server

### 9.1 What one is

A key subscription is a subscription whose filter is "`<field>` is one of `<values>`". It has no order and no window. Everything of part 2a holds for it: the read rule and the field rules of the session's user, the snapshot, the live changes, `delete` for a row that leaves (its field value changed to one outside the set, or the user may no longer read it), dependent collections, the delta, and every limit.

It differs from `{"f": {"_in": [...]}}` in three ways:

1. The set can be large: up to `MAX_KEY_VALUES` (10 000) values and `MAX_KEY_SET_BYTES` (1 MiB) of text for one subscription.
2. The client can change the set while the subscription lives (`keys`).
3. The server matches a changed row by one lookup in a hash set, and reads by one bound value: `r."<f>" IN (SELECT value FROM json_each(?))`.

### 9.2 The field and the values

- `field` is `id`, or a field of type `relation` that has no field read rule and is the first column of an index that the collection declares (the rule of pull request 7 for a back-relation; a read by an unindexed field would scan the table at every answer).
- Each value is a ULID (Part 0). A value that is not one, an empty `values` in `sub`, more than `MAX_KEY_VALUES`, more than `MAX_KEY_SET_BYTES`, or a field that is not allowed is `invalid_keys`. The message names the field or the limit, never a value.
- A value given twice counts once.

### 9.3 Answers and limits

- A `sub` with `keys` gets a `snapshot`, or a `delta` when it has `since` and the conditions of section 12 hold.
- An answer (a `snapshot` or a `keyed`) holds at most `MAX_SNAPSHOT_ROWS` (10 000) rows; more is `too_many_rows` with `limit: "answer"`. There is NO cap for each value: a parent with many children gets them all, up to that limit. The client keeps answers small by sending values in chunks (section 11.2), and splits a chunk that the server refuses with `too_many_rows` (section 20).
- The rows of every answer count against `MAX_CONNECTION_ROWS`, as today. Past it is `too_many_rows` with `limit: "connection"`.
- A key subscription of a dependent collection holds at most `MAX_SNAPSHOT_ROWS` (10 000) rows in all its values (section 9.5).
- A key subscription counts as one of the `MAX_SUBSCRIPTIONS` (100) of the connection.

### 9.4 `keys`

- `remove` is applied first: the values leave the set at once. The server sends nothing. From then on a change of a row with such a value gives this subscription nothing.
- `add`: the values that are not in the set (the **new** values). The server reads the rows of the new values in one read transaction and sends `keyed`:
  - without `since`, or when the conditions of section 12 do not hold: `full: true`, and `rows` are all the rows of the new values that the user may read. The client replaces what it held for those values.
  - with `since: N` and the conditions hold: `full: false`, and `rows` and `deletes` are the delta after N for the new values (2a's two statements, with the set of new values as the filter).
- The new values join the set with the `seq` of their `keyed`: a commit at or below it gives nothing for them; every later commit does. The server keeps the ids of the rows of a `keyed` until the connection has handled the commit of its `seq` (S). For a commit at or below S that the connection handles after the `keyed`, a row in that list gets no frame, and every other row is judged as if the new values were outside the set: the `keyed` is the truth at S.
- A `keys` takes the connection's one pending query slot and one of the `SUB_QUERY_PERMITS`, exactly as a `sub` (2a section 10): the connection keeps reading while it waits. It takes one token of the message bucket. The client paces it as a `sub`.
- The order of a commit and a frame of the client: the connection handles the frames of the client in their order, and the commits in their order. Between a commit and a frame, the server promises no order, also when the database made the commit before the frame came (the commit of the client's own `write` too). Such a commit can still be in the connection's channel when the frame is handled. The connection handles the commits that are in its queue before the frames that wait behind the pending query slot, but a commit that is still in its channel can come after them. Each order is correct, for these reasons:
  - The `seq` of an answer (`snapshot`, `delta`, `keyed`) tells which commits it holds. A commit at or below it gives nothing for the subscription or for the new values.
  - A removed value and an ended subscription get no frame from the moment that the server handles the `remove` or the `unsub`. Before that moment, they can still get frames. Frames that are on the way when the server handles the frame also reach the client after it sent the frame. So the client must accept a `change` for a value that it removed, or for a subscription that it ended, and do nothing with it.
- `keys` for an unknown subscription or for one with `where` is `invalid_message`. So is a `keys` whose `n` is not larger than the `n` of the last `keys` of the subscription. An `add` that would pass a limit of 9.2 or of 9.5 is `invalid_keys`; the set does not change.
- Each list of a `keys` frame (`add`, `remove`) has at most `MAX_KEY_VALUES` (10 000) entries; a value given twice counts twice here. A longer list is `invalid_keys`, with the frame's `n`, and nothing changes. The server checks the lengths before it reads the lists, so the work of one frame is bounded by the limits, not by the frame size (1 MiB holds about 36 000 ULIDs). The work of a valid frame is linear in its lists: each value is one hash lookup.
- The server checks the whole frame first. When the check fails (`invalid_message`, `invalid_keys`), nothing changes. When the frame is valid, its `remove` applies at once and frees the rows of the removed values. The row limit of the connection is then checked with the count after the remove. A refusal after that point (`too_many_rows`, `storage`) keeps the remove, and no new value joins.
- An error for a `keys` carries the subscription's id and the frame's `n` (section 8). The subscription stays live with its set. (This differs from a refused `sub`: the other values must not lose their feed.)

### 9.5 State and cost

- State for one key subscription: its set of values (at most 1 MiB), with two numbers for each value: the sequence number after which it is live, and the count of the rows of the answer that added it (a `remove` frees that count from the connection's rows). For a short time it also keeps the ids of the rows of each `keyed`: from the `keyed` until the connection has handled the commit of its `seq`. A subscription of a dependent collection also keeps what its tracking keeps for any subscription: the id and the fingerprint of each row that the client holds, and for a key subscription the key value of each such row.
- A key subscription of a dependent collection holds at most `MAX_SNAPSHOT_ROWS` (10 000) rows, in all its values together: the limit of each subscription of a dependent collection (2a). A key subscription of a collection that is not dependent has no such limit; only its answers and the connection have one. A `sub` or an `add` whose rows would take a dependent key subscription past the limit is `too_many_rows` with `limit: "subscription"`, also when its answer has fewer rows than `MAX_SNAPSHOT_ROWS`. A commit that takes the subscription past the limit ends it with `too_many_rows` and `limit: "subscription"` (no `n`).
- The key values of all key subscriptions of one connection are at most `MAX_CONNECTION_KEY_VALUES` (100 000), also when the values have no rows. A `sub` with `keys` or a `keys` `add` that would pass it is `invalid_keys` with `limit: "connection"` (the limits of one set give `limit: "set"`; the message names the limit). The count is of the sets after the frame's `remove`; a `remove`, an `unsub` and a subscription that ends free their values at once. So the key sets of one connection hold at most about 8 MB (about 80 bytes for each value).
- A commit costs, for each changed row of the collection and each key subscription on it, one hash lookup and, for a pure read rule, the in-memory rule check of part 1b. A dependent collection costs what it costs today.

## 10. Expand as a prefetch

### 10.1 What it is

`expand` on a `sub` asks the server to send, with the rows of an answer, the rows related to THOSE rows. The server computes it at that moment and keeps nothing. No later frame depends on it. The client must reach the same state with no `expanded` at all, one round trip later (section 11): a test proves this.

### 10.2 Paths and rules

Paths, names, package scope and their errors are those of the 2b spec, section 6.2 (`Schema::expand_plan` stays): forward `author`, back `<child>_via_<field>`, depth at most 3, at most 16 paths, at most 256 bytes; a link field with a read rule and a back field with no index are `invalid_expand`. Each related row passes the read rule of its own collection and loses its hidden fields.

### 10.3 Where `expanded` appears

| Frame | Related rows of |
|---|---|
| `snapshot`, `delta` (the rows in `rows`), `keyed` | the rows of the frame, read in the frame's own read transaction (`query_expanded` stays) |
| `change` with `insert` | the inserted row |
| `change` with `update` | the row, only when a forward link field of a path changed its value. Only the nodes under that field. |

For a `change`:

- The read runs under one of the change-feed permits. It NEVER waits: when no permit is free at once, the `change` goes out with no `expanded`.
- At most `MAX_PREFETCH_ROWS` (100) rows of one subscription get an `expanded` in one commit; the others go out without.
- An `update` that changes no link, and every `delete`, cost no query.
- The reads of one commit on one connection follow these rules:
  1. The rows of one subscription that need a prefetch go into reads: one read for each set of changed link fields.
  2. All inserts of the subscription are one read.
  3. The reads run in the order of each read's first frame.
  4. They share one byte budget of `MAX_EXPANDED_BYTES` (the byte bound of the limits).
  5. Each read may use what the reads before it left. A node that does not fit is left out whole (section 10.4).
  6. Once nothing is left, the later reads do not run.
  7. A read with a small budget left still runs, and can return no node.
- The `expanded` of the `change` frames of one commit on one connection follow these rules:
  1. They share a second budget of the same size, counted after the split, on each frame's `expanded` as it goes on the socket.
  2. Every frame of a read that ran and succeeded joins the frame order, also a frame with no node.
  3. A frame of a read that did not run, or that failed, is not in the order.
  4. The frames in the order take the budget in frame order.
  5. The first frame that does not fit, and every later frame in the order, go out with no `expanded`.
  6. So a later frame of an earlier read can carry `expanded` when a frame between them (of a read that did not run or failed) does not.

### 10.4 The content

`expanded` is a list of `{path, collection, rows, capped?}` in breadth-first order, as in pull request 7.

- A **forward** node: the rows with `id` in the link values of the parent rows. It is always complete: a value with no row in the node has no row that the user may read.
- A **back** node: for each parent, its first `MAX_BACK_RELATION_ROWS` (1000) readable children by `id`. `capped` lists the parents that have more. For a capped parent the prefetch is not complete.
- **Left out.** The server leaves out a node, and every node under it, when:
  - the node's collection is dependent (its read rule has `exists`): its key subscription cannot take a delta, so a prefetch would send the rows twice;
  - the node would hold more than `MAX_SNAPSHOT_ROWS` rows, or `expanded` would pass `MAX_EXPANDED_BYTES` (16 MiB).

  A node that is left out has no entry. It is never an error.

## 11. The client

### 11.1 What stays from pull request 7

The registry of collections for each connection and `createFerrobaseCollection`; `alwaysFetchRelations`; the `fetchRelations` views; the typed paths (`ExpandPath<C>`); row holders in `SubsetRows`; the example's `authors` collection and its browser test.

### 11.2 The key set

For each (target collection, field, set of expand paths) the connection has one **key set**: the values that something needs, each with a count. Things that need a value:

- a **filing** (section 11.3);
- a **load**: a `loadSubset` on a collection made with `createFerrobaseCollection`, with no order, limit, offset or cursor, whose `where` is `inArray(field, values)`, or `and(w, inArray(field, values))` with more than 100 values (the `in` last; TanStack DB applies `w` on the client), with `field` allowed by section 9.2. TanStack DB loads the lazy side of a join or an include this way. Such a load has no limit of 100 values. `and(w, inArray(...))` with 100 values or fewer, and every other `where`, goes as a plain `sub`, as today: an exact filter costs less for a small load.

The key set owns one key subscription (a second one when it passes `MAX_KEY_VALUES`).

- A value whose count goes from 0 to 1 is added; a value whose count goes to 0 is removed. Changes of one tick go in one `keys` frame, `add` in chunks of `KEY_ADD_CHUNK` (500).
- A value is **live** when its `snapshot`, `delta` or `keyed` arrived. A load resolves when all its values are live; when they are live already, it resolves at once with no frame.
- A row that arrives for the key subscription is held under the holder (key set, the row's value of the field). When a value is removed, its holder ends, and a row with no other holder leaves the store.
- An `error` for a `keys`: the collection's health shows it, and the other values stay live. One table in the client (`TRANSIENT_KEY_CODES`) holds the transient codes: `storage` and `rate_limited`. For them the load stays pending and the client sends the values again (`storage` at most `STORAGE_RETRY_ATTEMPTS`, 5, times for one frame, each wait twice the one before; then the frame's values are refused until the next `ready`, so that a storage that always fails does not hold the load for ever); a closed socket is no error (the values go again at the next `ready`). Every other code is final for the values and the loads that wait on it, and the load REJECTS: for example `invalid_keys`, `too_many_rows`, `forbidden`, `too_many_subscriptions`, `unknown_collection`, `invalid_expand`, `invalid_message`, `handler_failed`, `frame_too_large` (the client's own refusal of a frame of values that the server would not take, or a key `sub` that the server closed with 1009), `offline` after `close()`, and `unsupported_protocol` or `unknown_user` (the connection stops for good). Both the key subscriptions (what they send again) and the filing (what rejects a load) read that one table. Why: a live query whose load rejects stays in the error state for its sync run, and a rejected lazy load of a join freezes the whole query (section 17, item 10). `reload()` of the live query is the way out. A key set that failed is cleared at the next `ready` and at the next sync run of its target. A refused value is cleared when an answer makes it live, and at a `ready` that sends it again.
- **An old answer.** A value can be added, removed and added again before the first answer arrives. The client keeps, for each value, the `n` of the `keys` that last added it. A `keyed` applies only to the values whose stored `n` equals its `n`; for every other value its rows are dropped.
- **A row that moves inside the set.** When a row's field changes from one value of the set to another, its holder moves to the new value in the same step.
- **Frames of a key subscription.** A value is pending from its add until its answer, and live after it. The rules:
  1. A live `insert` or `update` takes the row that wins the version rule.
  2. That row goes under its current value when the set counts that value, live or pending.
  3. It leaves its other value of the set. A row whose value the set does not count leaves the set.
  4. A row of a `keyed`, snapshot or delta answer follows rules 1 to 3.
  5. Rule 4 holds also when the answer is of an older frame and the value waits for a later one.
  6. A live `delete` removes the row only from a holder under a live value.
  7. A row under a pending value (put there by a prefetch) stays. That value's own answer decides it.
  8. A full answer replaces the rows of its values. A delta carries the delete when it came after its `since`.
  9. The `deletes` of a `keyed` apply only to the rows under that `keyed`'s `values`.
  10. Why rule 9: a delta of new values lists the changed rows of the other values as deletes.
  11. A delete skipped for a pending value is kept with that value when every frame that filed the row there is of an earlier commit.
  12. When a frame of the delete's commit, or a later one, filed the row there, the delete is nothing: that frame shows the row after the delete.
  13. Rules 11 and 12 hold because the server reads a frame's rows and prefetch at or after the frame's commit.
  14. They also hold because the client keeps the highest commit of a filing.
  15. When the value's answer is a delta, the kept deletes apply first, then the delta's rows.
  16. A full answer, a later filing of the row, and the release of the value drop the kept deletes.
  17. Against this server the kept deletes change no result: the delta always carries such a delete too. The rule stays in both clients as a guard.
- The client never sends an empty text or null as a value.

### 11.3 Filings

A subset has expand paths when its collection has `alwaysFetchRelations`, or when the query reads through a `fetchRelations` view. For each row that the subset holds and each path's first segment:

- **forward** `f`: the row needs the value `row[f]` (when not null) in the key set (target, `id`, the rest of the paths under `f`);
- **back** `<child>_via_<f>`: the row needs the value `row.id` in the key set (`<child>`, `f`, the rest of the paths).

A key subscription whose key set has expand paths files its own rows the same way. So a nested path is the same mechanism one level down, and the depth limit of the path bounds it.

- When a row is upserted and a link value changed, the new value is added BEFORE the old one is released.
- When a row leaves the subset, its filings end.
- The client reads the link value from the row. It needs nothing from the server to know the membership.

### 11.4 Applying a frame with `expanded`

In this order, in one step for each collection (the two-phase rule of pull request 7 stays, so that a joined row never shows without its relation):

1. **Count first.** From the frame's own rows (after the version rule below), compute the filings and raise the counts of their values. A value is **prefetched** when its node has an entry and, for a back node, its parent is not in `capped`; the client records this with the frame's `seq`. This step writes no row. It comes first because TanStack DB asks for a join's new key INSIDE the write of the parent row (step 3): the key set must know the value, and that it is prefetched, before that load arrives.
2. The rows of `expanded`, into their target collections, each under the holder of its key set and value.
3. The frame's own rows.
4. The releases: old link values, rows that left, and every holder of step 2 whose value has a count of 0 (a prefetched row that no filing claimed).
5. One net flush of each key set that the frame changed, after the releases: the `keys` frames add each new value (a prefetched value with `since` = the frame's `seq`, so that the answer is a small delta, most often empty; every other value without `since`) and remove each value whose count went to 0. A value that the frame released and needed again is in neither list.

- All five steps of one frame run with no `await` between them, and frames are applied one at a time in the order of arrival. A step that must wait blocks every later frame.
- **A step that throws.** Nothing is undone: wire facts cannot be undone. The connection reports `handler_failed`, and the client recovers as after a `ready` that is not resumed, but no row leaves a store and no count goes down except by a server answer or by demand that ends. Every need and every held row stays. Every live subscription subscribes again with no `since`, and every key set sends each counted value again (with a `remove` first for each value that the server may still hold). When all of those answers are in (or their owners ended), the client computes the filings again from the rows that it holds, corrects the counts to them, and then sweeps: the rows that no holder takes leave. The sweeps wait until every subscription and key set of the connection has answered. When the pass of a subscription throws again before its recovery is complete, that subscription ends with `handler_failed`, and the others recover. The recovery has four states (`client/src/recovery.ts`):
  - **idle**: no recovery runs; the sweeps run after each pass. A throw goes to asking.
  - **asking**: the recovery waits for the answers that it asked for. A throw asks again (the new owners join the wait). When the last answer is in: finishing.
  - **finishing**: the holders of no owner are let go, the filings and the counts are computed again, then the sweeps run. When that succeeds: idle. A throw here does not start a new recovery (it would end the same way): it is reported once, the rows and the counts stay as the answers made them, and the state is degraded.
  - **degraded**: the sweeps wait, because no correct count exists. The next `ready` goes to asking for its answers, and the next finishing corrects the counts.
- **The version rule.** A row whose `_version` is lower than the stored one does not replace it; its holder is still added. Filings are computed from the row that the store holds after this rule, not from the incoming row. The rule is in ONE function that every frame type uses (`applyVersionRule`, `client/src/version.ts`; before Part B, `SubsetRows.upsert` had no such check). A new sync run of a collection writes a row that the store kept as an update, not an insert, so `reload()` no longer fails with TanStack DB's `DuplicateKeySyncError`. The server keeps the rule sound for a re-created id (an id that is deleted and then inserted again): the `_version` of an id never goes down while the server remembers the id. The tombstone keeps the deleted row's `_version`, and an insert of an id that has a tombstone, or that the same commit deleted, starts at that version + 1.

### 11.5 What is removed

`cover.ts` (loans, promotion, demotion), the node state of `expand.ts`, the deferral of releases to the `commit` frame, and the limit of 100 keys for a join. On the server: `Expansion::follow` and its state, the capped flags, the count query, `cap` frames.

## 12. Reconnect

A `since: N` (on a `sub` or a `keys`) gets a delta when the conditions of 2a section 8 hold, with two changes:

1. Condition 1 becomes: the connection is resumed, OR N is at or above the sequence number that the server had at this connection's `ready`. (The client got such an N on this connection: from a frame with `expanded`.)
2. The condition of pull request 7 "the `sub` has no `expand`" is gone. A `delta` of a `sub` with `expand` carries `expanded` for its `rows`.

A `keys` add gets a delta only when its `since` is at or below the last commit that the connection has handled; else it gets a full answer (`full: true`): a commit that the connection has still to handle can move a row into a new value, and a delta from that `since` does not hold the row.

After a reconnect with `resumed: true`:

- each plain subscription sends `sub` with its `since`, as today;
- each key subscription sends `sub` with all its live values and its `since`. The values that were not live yet go in a `keys` after it.

So nothing takes a snapshot only because it has related rows. With `resumed: false` every subscription takes a snapshot, and every key subscription sends all its values with no `since`. (The first design sent the subscriptions with `expand` first and added the prefetched values with `since`, so that related rows are not sent twice. That order is not built: it only saves the bytes of the related rows after a server restart or a schema change. Section 20.)

**The cost.** A key subscription sends its values at each reconnect: about 30 bytes for each value, at most 1 MiB. For a page of 50 rows that is nothing. For a list of 10 000 rows with `alwaysFetchRelations` it is about 300 KB for each relation, against a snapshot of every related row in pull request 7.

## 13. What happens to pull request 7

It is closed, not merged. Part B's branch starts from its last commit (`d8d61fa`), so that the code that stays keeps its history and its tests:

| Stays | Goes |
|---|---|
| `Schema::expand_plan`, its errors, its tests | `Expansion::follow`, members, fingerprints, capped flags |
| `query_expanded` (the prefetch) and the differential test | `Database::has_child_after`, and `query_children` with `QueryError::ExpandTooLarge` (no production path used them) |
| The client items of section 11.1 | `cover.ts`, node frames, `cap` |
| The example and `e2e/expand.spec.ts` (the expected socket log changes) | The frame-order rule for node frames |
| The harness of the expand property test | Its model of server-side membership |

## 14. Constants and errors

| Constant | Value | Where |
|---|---|---|
| `MAX_KEY_VALUES` | 10 000 | server, for one key subscription |
| `MAX_KEY_SET_BYTES` | 1 MiB | server, for one key subscription |
| `MAX_CONNECTION_KEY_VALUES` | 100 000 | server, all key subscriptions of one connection |
| `KEY_ADD_CHUNK` | 500 | client |
| `MAX_PREFETCH_ROWS` | 100 | server, rows with `expanded` for one subscription and one commit |
| `MAX_BACK_RELATION_ROWS` | 1000 | server, the prefetch only |
| `MAX_EXPANDED_BYTES` | 16 MiB | server, one `expanded`; also all `expanded` of the `change` frames of one commit on one connection |

| Error | When |
|---|---|
| `invalid_keys` | sections 9.2, 9.4 (also a list of a `keys` frame longer than `MAX_KEY_VALUES`) and 9.5. A limit gives `limit`: `"set"` (one set or one frame) or `"connection"`; a bad field or value gives none (section 8). |

`ready.limits` also carries `keyValues` (`MAX_KEY_VALUES`), `keySetBytes` (`MAX_KEY_SET_BYTES`) and `connectionKeyValues` (`MAX_CONNECTION_KEY_VALUES`), with the values of the server.
| `invalid_expand` | as today |
| `too_many_rows` | always with `limit` (section 8): `"answer"` (one answer above `MAX_SNAPSHOT_ROWS`), `"subscription"` (a subscription of a dependent collection above `MAX_SNAPSHOT_ROWS`, or a live subscription that grew past it), or `"connection"` (the connection above `MAX_CONNECTION_ROWS`) |

## 15. Rules that bind the plans

From the earlier parts, unchanged:

- A query that waits for a permit never stops its connection from reading. This includes the feed query of a dependent subscription: a commit that waits for a permit of the change feed makes the connection busy, as a pending query does (its later commits and the client's frames wait behind it, and a `ping` gets its `pong`); its queries then run one after the other on that permit.
- Memory for each connection is bounded in bytes.
- Every read goes through the rules of the session's user.
- No test asserts an upper bound on elapsed time, or a count of events that depends on timing.

## 16. Proof

**Part A**

- Random trees: write, read, same tree. Random JSON in the non-canonical forms (several entries, several operators): the tree is the `And` that section 6 names.
- Every refusal of sections 5.1 and 5.2 has a test, with the message.
- The differential test of part 1b (SQL against the in-memory check) runs unchanged: the engine did not change.
- The compiled schema of the example and of core, as printed, in the new form.
- Every protocol and browser test passes with the new spelling.

**Part B**

- Key subscriptions (Rust, protocol): the frames asserted exactly for `sub` with `keys`, `keys` add and remove, add with `since`, a row whose value moves into and out of the set, a row that the user loses, each limit, each error, and an error that leaves the subscription live.
- The query plan of the key read uses the index (asserted, as for `has_child_after`).
- **Property test (the core proof).** It is two tests, because one process cannot drive the TypeScript client from proptest:
  - A Rust reference client against the server (`crates/ferrobase-sync/tests/keys_property.rs`): random subscriptions with `expand`, random commits (also link changes, children added and removed, re-created ids, visibility changes, two dependent targets), mounts and unmounts, disconnects (resumed and not) and server restarts. After each settled step: every root and every key subscription holds exactly the rows of a fresh read, each key set has exactly the values that the truth needs, and each store holds exactly the truth. It runs in 5 modes: the prefetch on; the prefetch off on the server (no `expanded` in any frame: this proves section 10.1); no free change-feed permit (a `change` has no `expanded`); a small row limit and byte bound of the prefetch; a small node bound. The server rules that the client does not check (a `since` that must get a delta) are checked on the frames.
  - The real client against the real server (`client/tests/keys-property.test.ts`): live queries with joins and includes, writes of a second user, disconnects. It runs in 3 modes by a frame gate between the server and the client: all frames as sent; `expanded` taken out of every frame ("prefetch off"); `expanded` taken out of `change` frames ("no change prefetch"). The binary has no test setting for the prefetch, so the client's proof of these modes does not run against a server that truly computes none; the Rust test covers the server. One seed gives one history.
  - Not in the property: windows (`orderBy` and `limit` roots) and `too_many_rows`. Fixed tests cover them.
- Client (vitest, real server): the two queries of the 2b spec's section 7.6; a join over 300 keys (above the old limit); a link change shows the new related row and never a row without its relation; a reconnect sends `since` for every subscription and gets no snapshot (asserted on the frames).
- Browser: `e2e/expand.spec.ts` with the new socket log (the `sub` with `expand`, the key subscription with `since` and its empty `delta`), a rename by another user, a link change, a delete of the related row and its new row with the same id, a reconnect (deltas, no snapshot), and time offline with writes of the page.

## 17. What each plan's Task 1 must find out first

1. (A) Whether any fixture, test or compiled schema compares two literals (section 6).
2. (A) How `serde` can refuse a duplicate key without a second pass.
3. (B) The plan of `IN (SELECT value FROM json_each(?))` with the read rule in the same `WHERE`, on `id` and on an indexed relation field, with 1, 500 and 10 000 values.
4. (B) What the client does today with a row whose `_version` is lower than the stored one.
5. (B) Whether the adapter keeps an unloaded subset for a grace time. If yes, a value whose count goes to 0 uses the same time, so that a remount sends nothing.
6. (B) How TanStack DB rc.1.6 asks for the lazy side of a join and of an include (the exact `where`), so that section 11.2 catches it.
7. (B) How the pending query slot takes a `keys` behind a `sub` with no change of the client's strict write order.
8. (B) Every shape of a lazy load in rc.1.6 besides a bare `inArray`: a join whose lazy side has its own `where` (`and(w, inArray(...))`), an include, `eq` for one key. Each shape that carries more than 100 keys must reach the key set (with the extra condition applied by TanStack DB on the client), or the limit of 100 comes back for it.
9. (B) Every path on which rc.1.6 aborts a load, and whether each calls `unloadSubset`. A path that does not would leak values.
10. (B) Whether a live query in rc.1.6 can leave the error state after a rejected first load. The rule of section 11.2 assumes that it cannot.
11. (B) What `collection.reload()` and a restarted sync session do in rc.1.6 (the study reports a `DuplicateKeySyncError` and rows with no holder), and what the remount of a query does when there is no grace time.
12. (B) Whether an optimistic insert of a related row disappears between the settle of its write and its `keyed` answer when the `change` had no `expanded`.

### Answers (Part B, found 2026-12-04)

Each answer names the test that pins it. The client tests are in `client/tests/keys-facts.test.ts`; "rc.1.6" tests use TanStack DB alone, "today" tests use today's adapter on a fake socket.

3. **The plan.** The bundled SQLite (its version is asserted by `sqlite_version_is_recorded` in `crates/ferrobase-data/tests/sqlite_facts.rs`) uses the index in each case, for 1, 500 and 10 000 values. On `id`: `SEARCH r USING INDEX sqlite_autoindex_<table>_1 (id=?)`, `LIST SUBQUERY 1`, `SCAN json_each VIRTUAL TABLE INDEX 1:`, `CREATE BLOOM FILTER`, and no sort (the ids come in order). On an indexed relation field: `SEARCH r USING INDEX <index> (<field>=?)`, the same three lines, and `USE TEMP B-TREE FOR ORDER BY`. On a dependent collection (`_exists`): the same search of the relation index, and the `_exists` is `CORRELATED SCALAR SUBQUERY` with `SEARCH o0 USING INDEX` of the other table's id. SQLite makes the plan at prepare, so the size of the bound list does not change it. The bundled SQLite has STAT4, but no code runs `ANALYZE`. The test of this point runs on the indexed relation field only: the plan for an empty list and for 10 000 values is the same, and after an `ANALYZE` the plan for 10 000 values is the same again. The test does not run `ANALYZE` for `id` or for the dependent collection. So the form of section 9.1 is correct as it is: no `CROSS JOIN` and no `INDEXED BY`. Tests: `crates/ferrobase-data/tests/key_facts.rs`, `keys_item3_*` (four tests). This agrees with the spec.

4. **A lower `_version`.** Before Part B, the row with the lower `_version` replaced the stored row: for a `change`, for a second snapshot, and in `SubsetRows` (it wrote the incoming row). This agreed with section 11.4. Part B built the version rule (Task 7), and the three tests now assert it: "item 4, the version rule: a change whose _version is lower than the stored one does not replace the stored row", "item 4, the version rule: a second snapshot with a lower _version does not replace the stored row", "item 4, the version rule: SubsetRows writes no row whose _version is lower than the stored one".

5. **Grace time.** The adapter has none. When a live query ends, the `unsub` goes out and the rows leave the store in the same cleanup, with no timer. Test: "item 5, today: unloadSubset has no grace time: at the end of the live query the unsub goes out and the rows leave, with no timer". This agrees with the spec. For what a remount does, see item 11.

6 and 8. **The `where` of a lazy load.** rc.1.6 gives these shapes (the forward and back joins and the plain include are pinned in `expand-facts.test.ts`, fact X1):
   - a join or an include on a lazy collection: `in(<field>, [values])`;
   - one key: `in(<field>, [value])`, never `eq`, for a join, an include, and the growth of a join;
   - 150 keys: one `in` of 150 values, for a join (fact X8) and an include;
   - a join whose lazy side is a subquery with its own `where w`, and an include with a second condition (with `and` or with a second `.where`): `and(w, in(<field>, [values]))`. The extra condition comes FIRST and the `in` LAST;
   - a `where` on the joined alias after a left join does not reach the load: `in(<field>, [values])`;
   - an include with `orderBy` and `limit`: the plain `in(<field>, [values])`, with no order and no limit (TanStack DB applies them for each parent);
   - a joined subquery with `orderBy` and `limit`: a window load with no key (`orderBy`, `limit 1`, `offset 0`), then a tie load `eq(<order field>, value)`; no `in`;
   - an inner join: one side loads with NO `where` (the whole collection) and the other side is lazy. When the main store holds fewer rows than the joined store, the main side loads everything. When the main store holds more rows, the same number of rows (3 and 3), or both stores are empty, the joined side loads everything and the main side gets `in(<link field>, [all keys of the joined side])`. These four cases have a test each.

   Tests: the 12 tests of "items 6 and 8: the where of a lazy load (rc.1.6)". A claim that a load does NOT come ("no `in`") holds for one macrotask turn after the last load: the tests show it by no event. **This differs from section 11.2**, which takes as a key load only a `where` that is "exactly `inArray(field, values)`". The shape `and(w, in(field, values))` is real (item 8 expected it), and its `in` is the last conjunct. If the key set does not catch it, the limit of 100 values comes back for it. An inner join always sends one plain `sub` for a whole collection (section 21, lesson 10).

7. **A `keys` behind a `sub`.** On the server, every text frame other than `ping` that arrives while the pending query slot is busy waits in `queued_frames`, in its order of arrival (a `ping` gets its `pong` at once). A queued frame also waits behind the commits that the connection queued during the wait. A second `sub` takes the slot only after the first answer, and a frame behind it waits for the second answer. So the server never handles a `keys` before the `sub` that the client sent before it, with no change of the client's order. Test: `crates/ferrobase-sync/tests/sub_queries.rs`, `keys_item7_a_frame_behind_a_waiting_sub_is_queued_and_handled_after_that_sub_in_arrival_order`. On the client, `sendPaced` keeps one queue: frames that are not writes leave in the order that they were made, and a write goes in front of the later writes only. But a `sub` that the server refuses with `rate_limited` goes out again, with a NEW id, after the frames that were sent after it. Tests: "sendPaced, today: with no token, a sub and a write wait in one queue and leave in the order that they were made", "sendPaced, today: a sub refused with rate_limited goes out again with a new id after the frames that were sent after it". **The rule that Task 8 must keep:** a `keys` frame for a subscription is never written before the `sub` of that subscription with its current id, and two `keys` frames of one subscription keep their order (`n` goes up). When the `sub` is sent again (after `rate_limited` or a reconnect), the `keys` frames that wait for it go after it, or their values go into it.

9. **The paths that end a load.** In each path the signal of the load aborts. They differ in `unloadSubset`:
   - unmount (the live query ends) while the load waits: abort, then `unloadSubset` at once, with the same options object. An answer that arrives later still writes its rows into the store;
   - unmount after the load settled: abort and `unloadSubset` for each load;
   - a parent row that changes its link value: the load of the new key first, then abort and `unloadSubset` of the load of the old key, at once;
   - a changed query, on the release path of `useLiveQuery` (the test unsubscribes the old query, makes the new one with a `gcTime` of 1 ms, and waits for the event `status:cleaned-up` of the old one), with one value in both queries: the new query's load comes first; then the old query is collected, and its load gets abort and `unloadSubset`. The row of the shared value never leaves the new query;
   - a `truncate` in the sync while a load waits: abort and `unloadSubset`, then the same demand loads again in the same sync run;
   - cleanup of the source collection: refused (`CollectionStateError`) while a live query on it has a subscriber; with no subscriber it runs: abort, the sync's cleanup, and NO `unloadSubset`. The live query goes to `crashed`, and its own cleanup later calls nothing;
   - `reload()` of the source collection (a restarted sync run): abort, the old run's cleanup, and NO `unloadSubset` for the old loads; the new run loads each demand again with a new options object, and only those get `unloadSubset` later.

   Tests: the 8 tests of "item 9: the paths on which rc.1.6 ends a load, and if unloadSubset runs". So a sync cleanup and a sync restart are the two paths with no `unloadSubset`, as lesson 9 of section 21 says. Also, an abort is not a release: the signal aborts also on paths that then call `unloadSubset`.

10. **A rejected first load.** The live query goes to `error` and `preload()` rejects. Later sync rows reach the store but not the query. `reload()` of the live query recovers it: the failed load gets abort and `unloadSubset`, the demand loads again, and the query is `ready` with its rows. A rejected LAZY load of a join also puts the query in `error`: it keeps the rows that it had, it then shows no new parent row, and it asks for no load of a new key (for one macrotask turn: shown by no event). TanStack DB writes each failure to `console.error`; the tests assert the message. Tests: "rc.1.6: a rejected first load leaves the live query in error; later sync rows reach the store but not the query; reload() of the query recovers", "rc.1.6: a rejected lazy load of a join leaves the live query in error with its rows; it then shows no new parent row and asks for no load". This agrees with section 11.2 for one sync run with no call of `reload()`. Two additions: `reload()` of the live query is a way out, and the rule of 11.2 matters for every lazy load, not only for the first load of a query.

11. **A restarted sync run and a remount.** After `reload()` the rows stay. In the new run, an `insert` of a row that the store kept throws `DuplicateKeySyncError`, and the row is not written; an `update` is written. Test: "rc.1.6: after reload() the rows stay; an insert of a kept row in the new run throws DuplicateKeySyncError and is dropped; an update does not". With today's adapter, `reload()` sends `unsub` and a new `sub`; the new snapshot writes its rows as inserts (the holders were cleared), so the apply fails (`handler_failed`, the duplicate key). The store keeps the OLD row (version 1 where the server sent version 2), `reload()` resolves, the status is `ready`, and the old row stays after the query ends. Test: "item 11, today: reload() of an adapter collection: a new sync run sends a new sub; its snapshot fails on the kept row (a duplicate key); the old row stays, also after the query ends". A remount: `useLiveQuery` of `@tanstack/react-db` rc.1.6 makes its live queries with a `gcTime` of 1 ms (`DEFAULT_GC_TIME_MS = 1`; this comes from reading its source, not from a test). The tests make the live queries with `createLiveQueryCollection` and `gcTime: 1`, with no React, and observe the rest: When the new query subscribes before the old one is collected, the subset is shared: no frame, and no row leaves. When the new query comes after the old one was collected, the row leaves the store, `unsub` and a new `sub` go out, and the new query has no rows until its snapshot. Tests: "item 11, today: a remount that subscribes before the old live query is collected keeps the rows and sends no second sub", "item 11, today: a remount after the old live query was collected: the row leaves the store, a new sub goes out, and the new query shows the row only at its snapshot". **For lesson 7 of section 21:** a remount before the old query is collected does not flicker (observed); a mount after it is collected shows an empty result for one round trip (observed). That with react-db the limit between the two is 1 ms after the unmount (a navigation back passes it) follows from its source, not from a test. The decision about a grace time is the controller's.

12. **An optimistic insert and its settle.** Yes, it disappears. In rc.1.6, when the write settles before a sync row for it arrives, the store drops the optimistic row at the settle, and the sync row brings it back later. When the sync row arrives while the write persists, the row never leaves. With today's adapter, a `commit` with no `change` for the row gives the same: insert, delete at the settle, insert at the later `change`. Tests: "rc.1.6: a write that settles before its sync row arrives: the row leaves the store at the settle and comes back with the sync write", "rc.1.6: a sync row that arrives while the write persists: it shows at the settle, and the row never leaves", "item 12, today: an insert whose commit settles with no change of its row: the row leaves the store until a later frame brings it". **This differs from section 20**, which says only that a new related row "shows one round trip after its parent". A related row that the user inserted shows, then goes, then comes back, when its key subscription does not get the row before the `commit` of the write.

**Limits for the tests of Task 10.** `startServer` (`client/tests/server.ts`) takes one option, `aggregateIntervalMs` (the hidden flag `--aggregate-interval-ms`). The binary has no environment variable for limits. Its flags are `--max-connections`, `--max-connections-per-user`, `--tombstone-retention-days`, `--write-key-retention-days`, and the hidden `--ping-interval-ms`, `--idle-timeout-ms` and `--aggregate-interval-ms`. There is no flag for the rate, the frame size, the query permits, the row limits or `back_relation_rows`: a client test cannot change them today. The Rust tests set them through `HubConfig { limits: Limits { .. } }`.

## 18. Decisions made in this spec

| Decision | Why |
|---|---|
| Hasura's spelling, Ferrobase's meaning | The meaning is bound to TanStack DB (section 5.5) |
| An operand object (`{"_field": ...}`, `{"_user": ...}`) and not `_ceq` and a magic text | One rule for every operand, also inside `_exists`; a text literal can never be read as a user value |
| `_eq: null` is refused | One spelling for null (`_is_null`), as in Hasura |
| A key subscription is its own kind of `sub`, not a large `_in` | A set that changes, a hash lookup, and its own limits |
| An error of `keys` does not end the subscription | The other values keep their feed |
| The prefetch is never needed for a correct result | The server can leave it out under load; the proof is one switch |
| No prefetch for a dependent target | It would send the rows twice |
| No cap for each parent | The membership is the client's; a cap needs server state |

## 19. Decisions of the owner (2026-12-04)

| Decision | Answer |
|---|---|
| The id format | ULID, as text. No blob storage. |
| The prefetch in `change` frames (section 10.3) | Yes, bounded and never waiting |
| `since` on a connection that is not resumed (section 12) | Yes, for a number that this connection gave |
| Pull request 7 | Close it when Part B's branch exists |
| The order | Pull request 6, Part 0, Part A, Part B |
| A field against a field, and a value of the user | Operand objects (`{"_field": ...}`, `{"_user": ...}`), not the `_ceq` family |


## 20. Known limits

- A key subscription sends its values at each reconnect (section 12). On a socket that is not resumed, every value goes with no `since`, so the related rows of a prefetch come a second time in the key subscription's snapshot.
- No grace time: a count that reaches 0 sends the `remove` in the same tick. A mount more than 1 ms after an unmount (react-db's `gcTime`) shows an empty result for one round trip, as for every subscription.
- An optimistic related row can leave the store for one round trip when its parent's value is not live yet (section 17, item 12). When the value is live, it does not flicker.
- A re-created id continues its `_version` from the tombstone (section 11.4). The trim removes a tombstone after its retention (7 days); after that, a re-created id starts at `_version` 1 again. A connected client got the delete when it was committed, and a `since` below the horizon gets a snapshot, not a delta. But a client store that kept the old row in memory through a disconnection longer than the retention keeps it against the snapshot's lower `_version`, by the version rule.
- The tombstone table has a new column (the `_version` of the deleted row), and there is no upgrade path: an existing data directory must be made again. The server refuses an old data directory at start, with an error that names the table, the column and the cure.
- The delta of a key subscription (a `since`) has the cost of each filtered delta of 2a: it reads every row of the collection that changed after `since`. A changed row whose field value is not in the set comes back as a delete id, and it counts toward `MAX_DELTA_ENTRIES` (10 000). When the entries pass that limit, the delta is refused and the server sends a full answer (`full: true` for a `keyed`, a `snapshot` for a `sub`).
- The connection does not read its socket while the prefetch read of a commit runs, or while the feed query of a dependent subscription runs (it reads while the query waits for a permit). The prefetch never waits for a permit, and its byte budget bounds it.
- The key sets of one connection hold at most `MAX_CONNECTION_KEY_VALUES` (100 000) values, about 8 MB; with 32 connections for one user, about 250 MB for one user, at zero rows.
- The frames of the client that wait while the connection is busy (`queued_frames`) hold at most `rate_burst` × `max_frame_bytes`: 200 × 1 MiB = 200 MiB for one connection. A `keys` frame of 1 MiB is a normal frame now, so a client can reach this bound. It is older than Part B.
- The trim forgets the `_version` of a re-created id (above): a `_meta` watermark of the highest trimmed version would close this, and is not built.
- An expanded answer can pass its byte limit by 1 byte (the comma after a row is counted after the check).
- The client tests run once with the React Native polyfills, but that run does not cover `WebSocket`, `crypto.getRandomValues` and `TextEncoder`: Node gives them.
- `too_many_rows` is about the rows of ONE answer (`MAX_SNAPSHOT_ROWS`, 10 000), not about one value: a chunk of 500 parents with more than 20 children each passes it. The client splits: a `keys` frame refused with `too_many_rows` goes again in two halves, down to one value; a key `sub` refused with `too_many_rows` goes again with one value, and from then on each `sub` of that key subscription carries one value and the rest go in `keys` frames (also a resumed `sub` with `since`, whose live values then go in `keys` frames with the same `since`). Only ONE value whose readable rows pass the limit alone is refused: its load rejects with `too_many_rows`, and the page shows the error of the related collection. The other values of the set stay live. The split applies only to `limit: "answer"`. Two other limits also give `too_many_rows`, and a split does not cure them: `limit: "subscription"` (a key subscription of a dependent collection holds at most `MAX_SNAPSHOT_ROWS` rows in all its values, section 9.5) and `limit: "connection"` (the row limit of the connection, 100 000). The `limit` field (section 8) tells the client which limit it is. For `subscription` and `connection` (and a `too_many_rows` with no `limit`) the client refuses the values of that frame at once, with no split; a refused `sub` of one part refuses only the values that it carried, and the other parts stay. The values go again once at the next `ready`, in their normal chunks.
- A related row of a dependent collection shows one round trip after its parent.
- Under load, and above 100 inserted rows in one commit, a new related row shows one round trip after its parent.
- A link field with a read rule cannot be expanded, and a back-relation needs an index, as before.
- Replaced by `2026-12-04-null-three-valued-logic-design.md` (protocol 5). The text below is the meaning of protocol 4. TanStack DB 1.0.0-rc.1.6 uses SQL's three-valued logic (a comparison with null is unknown; `not`, `and` and `or` of unknown can stay unknown; a row is kept only when its `where` is true). The server uses two values (section 5.5). The general rule: when a live query's `where` is unknown for a row in TanStack DB and true on the server, the server sends the row and the query does not show it. The server sends more rows, never fewer. Examples, each on a field that is null: `eq(f, null)` (also `eq(row.parent, selectedId)` when the variable is null at run time); `not(eq(f, null))` and `not(eq(f, v))`; `eq(f, g)` with both fields null; `inArray(f, [v, null])` and `not(inArray(f, [..]))`; `not(gt(f, v))` and `not` of each other ordering; `not(and(...))` and `not(or(...))` with an unknown part. The effects:
  - the live query's result is TanStack DB's;
  - the collection can hold rows that the query does not show;
  - a query with a `limit` can show fewer rows than its limit;
  - a live aggregate counts by the server's rule;
  - the extra rows count toward a subscription's limit of 10 000 rows (`too_many_rows`), so the server can refuse a query that shows few rows.

  Safe practice: test for null with `isNull(f)` and `not(isNull(f))`, and use no `eq` with a variable that can be null. `client/tests/collection.test.ts` asserts each example as a known limit, with the server's set and the shown set. Which side changes, if any, is the owner's decision. It is open.

## 21. Lessons from pbtsdb that bind the Part B plan

Source: a study of pbtsdb 2.1.5 (its source, its design notes, its 321 commits, its bug reports and TinyCld's rules for app code). 67 lessons in two lists; the plan's author reads the lists again from pbtsdb when they are needed.

**What the sequence numbers remove.** Of 17 lessons about timing, 6 are about the order of a fetch against a server event. They are gone: one read transaction gives a snapshot and its feed the same `seq`; a row that leaves a filter gets a `delete`; a delta replaces a reload; one socket replaces two channels. The other 11 are about order INSIDE the client (an `await` between two steps, an unmount during a wait, TanStack DB's own steps). No protocol removes those. Part B adds client accounting, so these rules bind it:

| # | Lesson (what failed in pbtsdb) | Rule for the plan |
|---|---|---|
| 1 | Counts of filings went wrong across an `await`; a discarded result kept its filings (about 17 fixes) | The key-set ledger is synchronous. A release is computed from the counts at the moment it runs, never before a wait. A model-based property test drives it. |
| 2 | An async filing step let a later event pass an earlier one (lived 5 weeks) | One apply queue; section 11.4 has no `await` |
| 3 | TanStack DB asks for a join's key inside the parent's write | Section 11.4, step 1 |
| 4 | A rejected or aborted first load left the live query in error for good (reproduced on TanStack DB alone) | Section 11.2; an aborted load resolves with no rows and never rejects |
| 5 | An old answer applied after a newer request | `n` on `keys` and `keyed`; every write checks that its subscription and value are still current |
| 6 | A stale row replaced a newer one (the rule changed 3 times) | The version rule of section 11.4, in one function |
| 7 | Parking an unloaded subset for a grace time: 4 defects (an empty subset parked during its load; adopted during a reload; a parked window left short) | No grace time in Part B unless Task 1 item 11 shows that a remount flickers. If one is added: only live values park, the server subscription stays live while parked, and a window is never answered from a parked one. |
| 8 | A mutation handler that waited for its rows to be visible waited for itself: TanStack DB holds sync writes while a mutation persists (still so in rc.1.6) | Anything a mutation handler can reach waits for acceptance, never for visibility |
| 9 | TanStack DB dropped a sync session without `unloadSubset`; values leaked | On sync cleanup the session's counts go to zero and the client sends `keys` remove or `unsub`. A target collection that is cleaned up resets "live" for its values. |
| 10 | An inner join's driving side is chosen by store size, so a row that a new membership made readable never arrived | A test: a membership added while mounted, in both mount orders. The README keeps TinyCld's rule (read through a left join or an include). |
| 11 | Status changes during a React render | Health notifications go out in a microtask, compared by value |
| 12 | A delete for a row that the client no longer held threw, and the error overlay made other tests fail | An unknown delete is nothing (2a); a test |
| 13 | Defects that only a loaded CI machine showed | A test server that holds back and releases each frame by hand, so that every order above is a deterministic test. No test waits on time. |
| 14 | React Native: no `AbortSignal.any` | The client uses none; the client tests run once with the React Native polyfills |

Not carried over, because the cause is gone: the `'*'` topic and the `ACCEPTED` holder (each query is its own server subscription, and a write settles on its `commit` frame); the lost events of a reconnect; the subscribe-before-fetch order; auth carried on a second channel.

## 22. Changes made during the build (Part B)

Each change is also in the section that it concerns.

- **Merged, not rebased (section 3).** Part B's branch merged `main` (Part 0 and Part A) instead of a rebase: 32 commits would each conflict, and the tree is the same.
- **Errors of `keys` carry `n` (section 8).** The client could not place an error with no `n`: a key subscription can end at a commit with the same frame as a refused `add`. The server now puts `n` on every error that answers a `keys` frame. An error with the subscription's id and no `n` ends the subscription.
- **An old `n` (section 9.4).** A `keys` whose `n` is not larger than the last one is `invalid_message`.
- **A count for each value (section 9.5).** A key subscription keeps, for each value, the row count of the answer that added it, and a `remove` frees that count from the connection's rows. Without it a long session of adds and removes reaches `MAX_CONNECTION_ROWS`. The first text said "no count".
- **The rows of a `keyed` until its commit (section 9.4).** The server keeps the ids of a `keyed`'s rows until it has handled the commit of its `seq`; for a commit at or below it a row in that list gets no frame. Two earlier rules lost a row in some orders.
- **A delta for a `keys` add (section 12).** Only when its `since` is at or below the last commit that the connection has handled.
- **The prefetch of `change` frames (section 10.3).** One byte budget for the reads of one commit and one for the frames, both of `MAX_EXPANDED_BYTES`. A `keyed` with no new value has no `expanded`. A live subscription with `expand` is not ended when its root passes `MAX_SNAPSHOT_ROWS` (as a plain one).
- **A re-created id (section 11.4).** The tombstone keeps the `_version` of the deleted row, and a re-created id continues from it + 1, also in one commit. The client's version rule is not sound without it. No migration: the project is not live.
- **Key loads (section 11.2).** `and(w, inArray(f, values))` goes to the key set only above 100 values. A load rejects for every code that is not transient; only `storage` and `rate_limited` are transient, and they are retried. A failed key set is cleared at the next `ready` and the next sync run; a refused value when an answer makes it live, or a `ready` sends it again.
- **Frames of a key subscription (section 11.2).** The `deletes` of a `keyed` apply only to the rows of its values. Live deletes skipped for a pending value are applied before a delta answer of that value.
- **No undo of a pass (section 11.4).** The first build undid a pass that threw. Three defects came from the undo, and wire facts cannot be undone. A throw now starts the recovery of section 11.4.
- **A new sync run writes a kept row as an update (section 11.4).** This fixes the `DuplicateKeySyncError` of `reload()` (section 17, item 11).
- **No grace time (sections 17 and 20).** A remount after the old live query is collected shows an empty result for one round trip. Four defects of a grace time in pbtsdb (lesson 7) weigh more. The owner can decide later.
- **The order of a not-resumed reconnect (section 12)** is not built: every key value goes with no `since`.
- **An unload inside a store write (section 11.4).** TanStack DB calls `unloadSubset` at once, inside a store write, when an app's change callback ends a subscription. The client ran the release there, and the nested holder change threw: the host got the error as uncaught, the unsub went out, and the subset's rows stayed in the store (during the end of a recovery the end failed: `degraded`). The release (and a ghost sweep) now waits until no store write and no pass of the client is open, also not the settle of a pass, and runs right after the outermost of them ends, in order, in the same tick (`Filing.whenIdle`): no release runs inside the steps of a pass, so a frame cannot file the rows of its ended subset again, and a throw of the release is guarded as the throw of a pass with no owner, not blamed on the frame's subset. A load needs no wait: it writes to no store.
- **The property test is two tests (section 16).** The client's "prefetch off" and "no change prefetch" modes take `expanded` out in a frame gate; the binary has no test setting.

Open items for the owner. This section is final when Task 10 is complete.

- **The warning `vite_config_ignored` of the example.** `ferrobase build --app example` warns that `example/vite.config.ts` is not read. The warning is intended code (`crates/ferrobase-build/src/web.rs`, `vite_config_warning`). No test, document or script uses the three `one` scripts of `example/package.json` (`dev`, `build`, `serve`). The cure is to remove `example/vite.config.ts` and those three scripts. The owner decides.

- A regression test of the Rust test harness (a close with a reset and no FIN on macOS) keeps one sleep of 500 ms to provoke the kernel's delayed ACK. No event can show that state without `unsafe` code. It is an exception to the rule "no test waits on a time".
- **Seed 494.** Open. The failure came once on an uncommitted test version with a server before 1199318. It did not come back in 140 runs of the first committed test on such a server, also under load, nor on the fixed server. The exact history is a named regression and passes on both. The most probable cause is the re-created id defect of the server; this is not proved.
