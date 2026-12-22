# Sync, part 2b: expand and aggregates: design

Date: 2026-12-03
Status: built for aggregates (2b-1); superseded for expand (2b-2): see the keys spec (`docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md`)

> **Superseded for expand by the keys spec (2026-12-04): expand is a prefetch; the client owns membership.** See `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md`, sections 8 to 13. The text below that describes live node frames, `change.path`, `cap`, covered loads, server-side membership or a snapshot for each reconnect of a `sub` with `expand` is history. A server now serves exactly one protocol version (4), so the version gates of sections 4, 11 and 12 no longer exist.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 5 ("Queries"). Builds on part 2a (`docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md`: the wire protocol, windows, reconnect, limits) and on part 1b (`docs/specs/2026-12-01-data-core-1b-rules-design.md`: rules, field read rules, the queried feed of dependent collections).

## 1. Goal

A subscription can ask for the rows that its rows point to (forward relations) and for the rows that point to its rows (back-relations), to a depth of 3. The server sends these related rows with the subscription, under the read rule and the field read rules of their own collections, and keeps them live. The client files each related row into its own TanStack DB collection, as pbtsdb does, and a later join or include on those rows is served from the store with no new server subscription.

A client can also ask for a live aggregate (`count`, `sum`, `avg`, `min`, `max`) of one collection, with a filter and at most 2 group fields. The server computes it in SQL under the read rule and sends a small live collection of groups.

## 2. The parts of 2b, and their order

2b has two plans in this one spec. They share no code path. Build them in this order:

| Plan | File | Contents | Protocol |
|---|---|---|---|
| 2b-1 | `docs/plans/2026-12-03-sync-2b-1-aggregates.md` | Aggregates (section 8) and the example's live count | 2 |
| 2b-2 | `docs/plans/2026-12-03-sync-2b-2-expand.md` | Expand (sections 6 and 7) and the example's author name | 3 |

Why aggregates first: they are smaller, they touch only one collection and one new message pair, and they put the gating of a feature by protocol version into the server (section 4) before the larger expand work uses it.

## 3. Not in part 2b

| Item | Where it goes |
|---|---|
| Aggregates across relations (a sum of the comments of each note) | A later part of sub-project 2. The app counts on the client over expanded rows, or adds a field. |
| `having` | A later part. The app filters the groups on the client (an aggregate has at most 1000 groups). |
| Aggregates over expanded rows | A later part. |
| Expand deeper than 3 | Not planned. A deeper path is `invalid_expand`. |
| Expand across packages, and back-relations from a core collection into a package | Sub-project 4 (relations across packages). |
| Expand inside a rule (`exists` that follows a relation) | Part 1b's `exists` covers rules; nested `exists` waits for a later part of sub-project 1. |
| Many-to-many helpers (expand through a join collection in one segment) | Not planned. A two-segment path does it: `tags_via_note.tag`. |
| An offline queue | Part 2c. |
| A delta on reconnect for a subscription with `expand` | A later part (section 6.6). 2b sends a snapshot. |
| Incremental maintenance of an aggregate | A later part. 2b runs the aggregate query again (section 8.5). |
| A server `where` on the TanStack DB side of an aggregate (a live query that filters an aggregate collection is local) | Not planned. |
| A join over more than 100 keys that no expansion covers (2a refuses an `inArray` of more than 100 values, section 13, risk 6) | A later part of sub-project 2. |

## 4. Protocol versions and compatibility

- 2a's compatibility rule stays: a new message, a new field or a new meaning of a field is a new protocol version. The server serves `MIN_PROTOCOL_VERSION` (1) to `PROTOCOL_VERSION`, and answers each connection in the version of its `hello`.
- Plan 2b-1 raises `PROTOCOL_VERSION` to 2: the messages `agg`, `aggSnapshot` and `aggChange`. Plan 2b-2 raises it to 3: the field `expand` of `sub`, the fields `expanded` of `snapshot` and `path` of `change`, and the message `cap`. Each plan raises the version, so that a client of plan 2b-2 that meets a server of plan 2b-1 gets `unsupported_protocol`, not `invalid_message`.
- `MIN_PROTOCOL_VERSION` stays 1. A client of 2a (version 1) keeps working with a 2b server.
- The session keeps the version of its `hello` (`Session.protocol`), and `ready.protocol` is that version (2a always wrote `PROTOCOL_VERSION`; with one version the two were equal).
- **Gating** (history: a server now serves only version 4, see the note at the top). The server parses every frame with the newest types. After the parse:
  - `agg` on a connection of version 1 is `invalid_message` ("agg needs protocol 2"), with the `agg`'s id.
  - `sub` with `expand` on a connection below version 3 is `invalid_message` ("expand needs protocol 3"), with the `sub`'s id.
  - The server never sends a field or a message of a version above the connection's: a connection below 3 has no `expand`, so it never gets `expanded`, `path` or `cap`.
- `ready.limits` does not change. The new limits are constants of this spec (section 10). A client that passes one gets the error of section 11.
- The client sends exactly one version: 2 after plan 2b-1, 3 after plan 2b-2. So upgrade the server before the clients: a client of version 2 stops (`unsupported_protocol`) against a server that speaks only version 1.

## 5. Wire protocol

Client to server (new and changed only; the rest is 2a section 5):

| Message | Fields | Version |
|---|---|---|
| `sub` | as 2a, and `expand` (optional: 1 to `MAX_EXPAND_PATHS` (16) path strings, section 6.2) | 3 |
| `agg` | `id`, `collection`, `where` (a tree, or null), `groupBy` (optional: 0 to 2 field names), `measures` (1 to `MAX_MEASURES` (8) of `{fn, field?, as}`) | 2 |
| `unsub` | `id`: ends a subscription or an aggregate | 1 |

Server to client (new and changed only):

| Message | Fields | Version |
|---|---|---|
| `snapshot` | as 2a, and `expanded` (only for a `sub` with `expand`: a list of `{path, collection, rows, capped?}` in breadth-first order, section 6.4) | 3 |
| `change` | as 2a, and `path` (only for a row of an expanded node; absent for a row of the subscription itself) | 3 |
| `cap` | `sub`, `seq`, `path`, `parent`, `capped` (a back-relation node's parent became capped or complete, section 6.5) | 3 |
| `aggSnapshot` | `agg`, `seq`, `groups` (a list of `{key, values}`) | 2 |
| `aggChange` | `agg`, `seq`, `upserts` (groups), `deletes` (a list of keys) | 2 |
| `error` | as 2a; for a refused or ended `agg`, `id` is the `agg`'s id | 1 |

Examples:

```json
{"t":"sub","id":"s4","collection":"notes/notes","where":{"private":{"_eq":false}},"expand":["author","comments_via_note","comments_via_note.author"]}
{"t":"snapshot","sub":"s4","rows":[{"id":"n1","title":"a","private":false,"owner":"alice","author":"alice","_version":1}],"seq":57,"expanded":[{"path":"author","collection":"notes/authors","rows":[{"id":"alice","name":"Alice","user":"alice","_version":3}]},{"path":"comments_via_note","collection":"notes/comments","rows":[{"id":"c1","note":"n1","author":"bob","body":"hi","_version":1}],"capped":[]},{"path":"comments_via_note.author","collection":"notes/authors","rows":[{"id":"bob","name":"Bob","user":"bob","_version":1}]}]}
{"t":"change","sub":"s4","seq":58,"path":"author","event":"update","row":{"id":"alice","name":"Alice B.","user":"alice","_version":4}}
{"t":"change","sub":"s4","seq":59,"path":"comments_via_note","event":"delete","id":"c1"}
{"t":"cap","sub":"s4","seq":60,"path":"comments_via_note","parent":"n1","capped":true}
{"t":"commit","seq":60}
{"t":"agg","id":"a1","collection":"notes/notes","where":{"private":{"_eq":false}},"groupBy":["owner"],"measures":[{"fn":"count","as":"notes"},{"fn":"max","field":"title","as":"last"}]}
{"t":"aggSnapshot","agg":"a1","seq":57,"groups":[{"key":["alice"],"values":{"notes":3,"last":"c"}},{"key":["bob"],"values":{"notes":1,"last":"x"}}]}
{"t":"aggChange","agg":"a1","seq":63,"upserts":[{"key":["carol"],"values":{"notes":1,"last":"m"}}],"deletes":[["bob"]]}
{"t":"agg","id":"a2","collection":"notes/notes","where":null,"measures":[{"fn":"count","as":"all"}]}
{"t":"aggSnapshot","agg":"a2","seq":63,"groups":[{"key":[],"values":{"all":5}}]}
{"t":"error","code":"invalid_aggregate","message":"the field \"salary\" has a read rule: it cannot be aggregated","id":"a3"}
```

- `expand`, `groupBy` and `measures` follow 2a's rule for optional keys: an explicit `null` is `invalid_message`; leave the key out. `where` of `agg` is required and may be null, as `where` of `sub` (the TypeScript client always sends it).
- An `agg` and a `sub` share one id space on a connection: an `agg` whose id names a live `sub` (or the reverse) is `invalid_message` ("exists already"). `unsub` ends either.
- An `agg` takes a token of the message bucket, as `sub` does. The client paces it in its send queue as a `sub`.
- An `agg` waits for one of the `SUB_QUERY_PERMITS` and runs its query while the connection keeps reading the socket, exactly as a `sub` (2a section 10): the connection has one pending query slot, which a `sub` or an `agg` takes.

## 6. Expand on the server

### 6.1 What pbtsdb and TanStack DB do (read from the source)

pbtsdb 2.1.5 (`/Users/nas/code/tinycld/node_modules/pbtsdb`, `README.md` "Related data", and `dist/chunk-ZOAENC6U.js`):

- `relations: { author: authors }` names the collection that receives the expanded rows of a key; `alwaysFetchRelations` paths go with every request; `collection.fetchRelations(...paths)` returns a view (`Object.create(collection)` with its own `id` and a `subscribeChanges` that tags the subscription; the adapter finds the paths from `LoadSubsetOptions.subscription`). Rows never carry `expand`: the expanded rows are filed into their own collections and removed from the parent row (`stripFetchedRelations`).
- Nested paths go through the target's own relations (`book.author`); a path `a.b` also files `a`.
- Back-relations are `<collection>_via_<field>`. After a back-relation expand, pbtsdb marks the child subset of that parent as loaded (`markFiledSubset`, `createLoadedSubsets.mark(field, parentId)`), so a later child load `eq(field, parentId)` or `inArray(field, ids)` is served from the store (`servedFromStore`, `fieldSubsetFromStore`). An expand of 1000 rows or more (`BACK_RELATION_EXPAND_CAP`) is never marked. A mark is forgotten when a child row with that value leaves the store.
- An id-only load (`eq(id, x)`, `inArray(id, [...])`) is served from the store when every id is present.
- The membership ledger (`createLedger`): each row has a set of holders; a row leaves the store when its last holder lets go. Rows that a parent filed are held by the holder `{ parent: <collection> }`, with a count for each (parent row, path) (`createHeldTargets.setFiled`). When a parent row leaves the store, its filings are released (`forgetParentRow`).
- A relation target that holds filed rows is kept live (`holdLive`: `startSyncImmediate`, and a `subscribeChanges` with no initial state). In realtime `query` mode the target subscribes to `id` in the filed ids for a forward relation, and to `field = parentId` for a back-relation, so new children arrive.
- In the owner's app (shapes only): one detail view asks for 9 back-relations of one parent at once, and reads each through an include correlated on the parent's `id` (`materialize(q.from(...).where(eq(child.card, card.id)))`); lists use `fetchRelations('<forward field>')` and joins.

TanStack DB 1.0.0-rc.1.6 (`client/node_modules/@tanstack/db/src`):

- A join's lazy side gets its rows through `CollectionSubscription.requestSnapshot` with `where: inArray(<join field>, keys)` (`query/live/subset-demand-controller.ts`, `createSegment`, `startSegment`). A demand that grows asks only for the new keys; a demand that shrinks and grows again asks for the whole key set once and releases the old loads after it applies.
- `requestSnapshot` ALWAYS calls the adapter's `loadSubset` (`collection/subscription.ts`, lines 1339 to 1470, `startSubsetDemand`), also when the rows are in the store; then it reads the store at once (`currentStateAsChanges`) and publishes the rows that it finds. So an adapter that holds the rows answers `true` and sends nothing to the server; core then shows the rows from the store.
- A lazy join load does not hold the query's readiness (`trackLoadSubsetPromise: false`).
- `LoadSubsetOptions` (`types.ts`, lines 338 to 379) has `where`, `orderBy`, `limit`, `cursor`, `offset`, `refetch`, `signal` and `subscription`. It has no expand, no group and no aggregate: an aggregate of a live query runs on the client over the rows that the collection holds (section 8.1).
- `query/builder/index.ts`, line 202: a source of `.from()` is accepted when it is `instanceof CollectionImpl`, which a prototype view is.

Task 1 of plan 2b-2 proves each of these with a test (section 13).

### 6.2 Paths and names

- A path is 1 to `MAX_EXPAND_DEPTH` (3) segments joined with `.`, and has at most `MAX_EXPAND_PATH_BYTES` (256) bytes. A `sub` has 1 to `MAX_EXPAND_PATHS` (16) paths. A longer path is `invalid_expand` before it is parsed, with a constant message that names the limit and not the path ("a path of expand has more than 256 bytes"), so that an error text never echoes a large input. The server expands every prefix of every path once: `["comments_via_note.author"]` expands `comments_via_note` and `comments_via_note.author`. A path given twice, or given as a prefix of another, is not an error. The **nodes** of a `sub` are its distinct prefixes, in breadth-first order (by depth, then in the order of first appearance); the root is the subscription itself.
- A segment, read against the collection of the node before it (the root's collection for the first segment):
  - **Forward**: the name of a field of type `relation`. The node's collection is the field's target.
  - **Back-relation**: `<child>_via_<field>`, where `<child>` is the short name of a collection (`comments`, not `notes/comments`) and `<field>` is a field of type `relation` of `<child>` whose target is the current collection. The node's collection is `<child>`. The split is at the last `_via_` with text on both sides (a collection name can hold `_via_`; a field name that holds `_via_` cannot be the target of a back-relation segment and the schema check does not refuse it: such a segment is `invalid_expand` with a message that names it).
- **Package scope.** A forward segment follows any relation (a relation already targets the same package or core, part 1a). A back-relation's `<child>` is a collection of the same package as the current collection; from a core collection, only a core collection. So `users` has no back-relation into a package: two packages could each have a `notes`. (When pbtsdb code is ported, `boards_comments_via_card` becomes `comments_via_card`.)
- **Field read rules.** The field of a segment (the forward field, or the child's field of a back-relation) must have no field read rule: an expand through a hidden value would tell the value (which row is related). Such a path is `invalid_expand` ("the field \"owner\" has a read rule"). The rows of a node still lose their own hidden fields (section 6.3).
- **An index on the back field.** A back-relation segment reads the child table by the child's relation field, for each chunk of parents, on every snapshot and every follow. The DDL makes no index for a relation field by itself (fact X7), so the field must be the FIRST column of an index that the child collection declares (a unique index and a multi-column index count: SQLite seeks on the leftmost column of an index). A back-relation over a field that is the first column of no index is `invalid_expand` ("declare an index on the field \"note\" of \"comments\""). A forward segment needs no index: it reads the target by its primary key.
- **A segment that names more than one thing.** The split of a back-relation segment is at the last `_via_` with text on both sides. A segment is ambiguous when more than one reading of it names a relation of the current collection: a forward field of that name, or a split at another `_via_` (for example `a_via_b_via_c` as collection `a_via_b` and field `c`, or as collection `a` and field `b_via_c`). An ambiguous segment is `invalid_expand` ("the segment \"a_via_b_via_c\" names more than one relation"); a schema can avoid it by a name that has no `_via_`.
- Every other segment (an unknown field, a field that is not a relation, an unknown child, a child field that does not target the current collection, more than 3 segments, more than 16 paths, an empty path or an empty segment) is `invalid_expand`. The message names the path and the segment.

### 6.3 Rules (E4)

- Each row of a node passes the read rule of its OWN collection for the session's user, and is projected with its own field read rules (`Collection::project`). A row that the user may not read is not in the node, and no frame tells that it exists.
- A dependent node collection (a read rule with `exists`) is read by SQL; the in-memory check is never used for it (part 1b).
- The parent filter of a `sub` does not apply to a node: a node's rows are all the readable related rows of the parent rows that the client holds.
- A node's rows count only for this subscription. Another subscription of the connection that holds the same row holds it under its own holder on the client.

### 6.4 The snapshot

All in ONE read transaction, so every node is at the same sequence number as the root:

1. `seq`, then the root rows: the `sub`'s snapshot as 2a reads it (`query`, or `query_ordered` for a window).
2. For each node in breadth-first order, from the rows of its parent node (the root rows for depth 1):
   - **Forward** node on field `f`: the keys are the distinct non-null values of `f` in the parent rows. The rows are those of the target with `id` in the keys that the user may read: `query_ids` (part 1b) without a filter, the keys bound in chunks of 500.
   - **Back** node on child `C` and field `f`: the parents are the ids of the parent rows. For each parent, the children with `f` = that id that the user may read, in `id` order; when a parent has more than the cap (`MAX_BACK_RELATION_ROWS`, 1000), the node holds its first 1000 children and the parent is **capped**. The SQL, the parents bound in chunks of 500:

```sql
SELECT <columns>, "_version" FROM (
    SELECT r."id", <fields>, r."_version",
           ROW_NUMBER() OVER (PARTITION BY r."<f>" ORDER BY r."id" COLLATE BINARY) AS "__n"
    FROM <source of C> AS r
    WHERE (<read rule of C>) AND r."<f>" IN (?, ?, ...)            -- the parents of this chunk
)
WHERE "__n" <= ?                                                  -- cap + 1
ORDER BY "<f>" COLLATE BINARY, "id" COLLATE BINARY
```

   A row with `__n = cap + 1` is not sent: it marks its parent capped. The read rule's `exists` is the SQL of part 1b. The source is the table: `<f>` has no read rule (section 6.2), and the query has no client filter.
3. The `snapshot` carries the root rows in `rows` and one `expanded` entry for each node, in breadth-first order: `path`, `collection` (the node collection's address), `rows` (projected, in `id` order) and, for a back node only, `capped` (the capped parents, in `id` order; an empty list when none).

- Each node holds at most `MAX_SNAPSHOT_ROWS` (10 000) rows; more is `too_many_rows` for the `sub`. The root rows and all node rows count together against `MAX_CONNECTION_ROWS`.
- The cap is `Limits::back_relation_rows` (default `MAX_BACK_RELATION_ROWS`), so that tests use a small cap.

### 6.5 Live changes (E5)

The server keeps, for each subscription with `expand`, an **expansion**: the plan, and for the root and for each node a map from row id to a **member** (the fingerprint of the row as sent, the values of the forward link fields that the node's child nodes read, and, in a back node, the parent id that the member belongs to). The root's members are the rows that the client holds for the subscription (for a subscription that is not queried, 2a keeps no row set; the expansion keeps one, at most `MAX_SNAPSHOT_ROWS` ids). From the members:

- the **keys** of a forward node: the multiset of the link values of its parent's members (a count for each key);
- the **parents** of a back node: the ids of its parent's members; and its **capped** parents.

A fresh evaluation of a node, for given parent members, is the result of section 6.4, step 2. The goal: after each commit, the node's members equal a fresh evaluation of the commit's state (or a later state, as part 1b allows).

After a commit c that the subscription does not skip (`c > synced_seq`), the server first computes the subscription's own frames as 2a does. Then:

1. **The root.** Each own frame changes the root members: `insert` and `update` set the member (the frame's row carries the link fields: they have no read rule); `delete` removes it.
2. **Each node, in breadth-first order.** The changes of its parent's members (added, removed, or a changed link value) are known from the step before.
   - **Forward node** (target `T`, field `f`):
     - A key whose count goes to 0: a `delete` frame for its member, when there is one.
     - A key whose count goes from 0 up: `query_ids(T, added keys)`; an `insert` frame for each row.
     - A row of `T` that c changed and whose id is a key (not one of the added keys): when `T` is not dependent, the in-memory check of `T`'s read rule on the new row (`event_for` with no filter) gives `insert`, `update` or `delete` against the members; an `update` only when the fingerprint differs (part 1b). When `T` is dependent, `query_ids(T, those ids)` and the difference.
     - When `T` is dependent and c changed a dependency of `T`: `query_ids(T, all keys)` and the full difference.
   - **Back node** (child `C`, field `f`):
     - A removed parent: a `delete` frame for each member of that parent; it leaves the capped set.
     - An added parent: the children query of section 6.4 for the added parents; an `insert` for each row, and a `cap` frame with `capped: true` for each added parent that is capped.
     - A row of `C` that c changed, whose old or new `f` is a parent: when one of those parents holds the cap's number of members or is capped, the children query again for those parents and the difference, with a `cap` frame when a parent's state changes (`capped: true`, or `capped: false` when it becomes complete). Else, when `C` is not dependent, the in-memory check: the new row is a member when it is readable and its `f` is a parent; `insert`, `update` (fingerprint differs) or `delete` against the members. When `C` is dependent, `query_ids(C, those ids)` and the same rule.
     - When `C` is dependent and c changed a dependency of `C`: the children query for all parents and the full difference.
   - The member changes of this node are the parent changes of its child nodes.
3. **A full read of the root.** When the subscription's `synced_seq` moves past c (a full query of a dependent root, part 1b), every node is read in full in the same step (forward: `query_ids` of all keys; back: the children query of all parents), because the skipped commits are not handled one by one for the nodes.

- All queries of this step take a permit of `FEED_QUERY_PERMITS` each, as the queries of part 1b do. A query reads the state at c or later; the next commits are still handled one by one, and an `update` of a row that a query read already is no frame (same fingerprint). So when the connection has handled every commit and is idle, each node equals a fresh evaluation (the argument of part 1b, section 6).
- A node that passes `MAX_SNAPSHOT_ROWS` members ends the subscription with `too_many_rows`, as a dependent subscription does. A storage failure closes the connection, as in part 1b.
- **Order of the frames.** For one commit the server sends: first, for each subscription with `expand`, the frames of its nodes from the deepest node to the shallowest (reverse breadth-first order; in one node, its `cap` frames after its `change` frames); then the own frames of each subscription with `expand`; then the own frames of each subscription without `expand`; then the `commit` frame. So a new parent row reaches the client after the rows that it points to, also when a plain subscription of the same collection sends the same row, and a join on it finds them (section 7.4). (The first build ordered the frames for each subscription only; see section 18.)
- A `change` of a node row has `path`; its `event` is `insert`, `update` or `delete` for the node's holder on the client, not for the subscription's own rows.

### 6.6 Reconnect

- A `sub` with `expand` always gets a `snapshot` (with `expanded`): the server ignores its `since`, and the client sends none (2a's condition list gains: "6. The `sub` has no `expand`"). Why: a node's rows depend on other rows (the parent rows and their links), as a dependent collection's rows do; 2a gives those a snapshot.
- An ordered `sub` with `expand` still sends its stored `until` after a reconnect, so that the window is the same range.
- The client applies the snapshot as a diff to the root's holder and to each node's holder (2a's `applySnapshot`), so the screen does not flash.

### 6.7 Options weighed (D1)

| Option | For | Against | Decision |
|---|---|---|---|
| (a) The server computes the expansion: related rows in the same `snapshot`, kept live per (path, parent) | One round trip for any depth; the per-parent cap of E3 is exact; one server subscription for the whole tree; rules and changes on the server, where they are already | New state per subscription and a new step after each commit; a snapshot on reconnect | **Chosen**, built from 1b's parts: `query_ids`, the in-memory check, fingerprints, the feed permits |
| (b) The client opens subscriptions `in(id, [...])` and `in(field, [...])` after the parents arrive | No server change; reconnect by delta for free | One more round trip for each depth; churn of subscriptions when a window or a link changes; at most 100 values in an `in` and 100 subscriptions on a connection (the owner's detail view alone needs 9); the cap of E3 cannot be said (a subscription caps at 10 000 rows in all, not 1000 for each parent); it repeats what TanStack DB's lazy join loading already does | Rejected |
| (c) A server "derived subscription" `id in (relation values of S)` | No id lists on the wire | To know the derived set the server needs the same per-parent link state as (a), plus a second subscription id on the client for each node; no gain over (a) | Rejected |
| A full query of each node after each relevant commit (no in-memory step) | Simplest server code | A notes list of 1000 rows with `author` would query again on every insert of a note; the cost of part 1b's dependent feed for the most common expand | Rejected; 2b uses it only where 1b does (dependent node collections, a dependency change, a parent at the cap) |

What a later part can improve: a delta on reconnect for the root plus a snapshot of the nodes; incremental maintenance of dependent nodes; sharing one node's rows between subscriptions of one connection.

### 6.8 Limits of expand

| Limit | Value | When it is passed |
|---|---|---|
| Depth of a path | `MAX_EXPAND_DEPTH` 3 | `invalid_expand` |
| Paths of a `sub` | `MAX_EXPAND_PATHS` 16 | `invalid_expand` |
| Bytes of a path | `MAX_EXPAND_PATH_BYTES` 256 | `invalid_expand`, before the path is parsed; the message does not hold the path |
| A back-relation over a field with no index | the field is the first column of no index of the child collection | `invalid_expand` |
| Children of one parent in a back node | `MAX_BACK_RELATION_ROWS` 1000 | The parent is capped (not an error) |
| Rows of one node | `MAX_SNAPSHOT_ROWS` 10 000 | `too_many_rows` (refused at the snapshot; the subscription ends when the live node passes it) |
| Bytes of an expanded snapshot | `MAX_EXPANDED_BYTES` 16 MiB: the root rows and the rows of every node, as JSON | `too_many_rows` (refused at the snapshot) |
| Rows of a connection | `MAX_CONNECTION_ROWS` 100 000, counted over the root and the node rows of each snapshot | `too_many_rows` |
| Subscriptions | `MAX_SUBSCRIPTIONS` 100; a `sub` with `expand` is one subscription | `too_many_subscriptions` |

## 7. Expand on the client

### 7.1 A registry of collections for each connection

- One collection can write into another only through the other's own `sync` callbacks (`begin`, `write`, `commit`), and only while that sync runs. So the adapter keeps a **registry** for each `Connection` (a `WeakMap<Connection, Registry>` in `client/src/registry.ts`), keyed by collection address (`notes/authors`, `users`).
- `createFerrobaseCollection(options)` makes the TanStack DB collection (`createCollection(ferrobaseCollection(options))`), registers it under its address, and adds `fetchRelations` (section 7.5). A second registration of one address on one connection replaces the first (a module hot reload in development makes the collection again): the old collection's holds end and it takes no more rows, every subscription with a node into that address asks for a fresh snapshot, which files into the new collection, and `console.warn` says so, once for each address (the client has no development flag).
- `ferrobaseCollection(options)` (2a) stays: it gives options only. Such a collection cannot be an expand target and has no `fetchRelations`.
- A `loadSubset` whose expand names a node collection that is not registered rejects with the client code `unregistered_collection`, whose message names the address and the path. It sends no `sub`.

### 7.2 Filing and holders (E6)

- Each registered collection has one holder table (2a's `SubsetRows`) for its own subsets AND for the nodes that file rows into it. A node's holder name is `x:<parent address>:<owner>:<path>`, where `<owner>` is the owner name of the parent subset (unique for the life of the adapter).
- When a node's first rows arrive, the adapter **holds** the target: it calls `collection.startSyncImmediate()` when the target's sync has not started, and opens `collection.subscribeChanges(() => {}, { includeInitialState: false })`, so that core does not clean the target up while it holds filed rows. When the last node holder of the target is released, the hold ends.
- **Snapshot.** For a `snapshot` with `expanded`, the adapter applies the snapshot for each collection that the subscription files into (the root's collection and each node's target; a collection that the root and a node share, or two nodes share, is one collection). First one store transaction of upserts for each collection: the rows of every holder of the subscription in it; the collections that rows point to first (deepest node first), the root's collection last. Then one store transaction of releases for each collection: each holder lets go of its rows that the snapshot does not hold; the root's collection first. So a row that moves from one holder to another (a deep node to a shallow node, a self-link node to the root) never leaves its store, a parent row never reaches a store before the rows that it points to, and a parent row never points to a row that left. The load's promise waits for every store receipt of these writes.
- **Changes.** A `change` with `path` and event `insert` or `update` is `applyInsert` or `applyUpdate` for that node's holder in the target, at once. A `delete` of a node, and a `delete` of the root of a subscription with `expand`, waits for the `commit` frame of its commit: then the releases of the commit are applied, one store transaction for each collection, the root's collection first. A row that got a holder in the meantime stays (an upsert of the same row by the same holder drops its release). A `cap` frame changes the node's capped set at once (section 7.3). When the socket closes before the `commit` frame, the kept releases are not applied; the next answer is a snapshot, which drops them and replaces every holder's rows. What the app sees: a row that the server deleted stays until the `commit` frame of the same commit. A subscription without `expand` applies its deletes at once, as in 2a.
- **End.** When the parent subset ends (2a's `end`), the adapter releases each of its node holders in the targets (`release(holder)`): a row leaves a target when no holder of that target holds it.
- Each handler writes synchronously, as 2a requires, also for a write into another collection.

### 7.3 What the client knows of each node

For each live subset with `expand`, the adapter keeps a mirror of the server's expansion, from the frames alone:

- the root's link values and each node's link values: for each member, the values of the forward link fields that the node's child nodes read (the rows carry them);
- for a forward node: its **keys** (the link values of its parent's members, with a count);
- for a back node: its **parents** (the ids of its parent's members) and its **capped** parents (from `capped` and from `cap` frames).

### 7.4 Loads that the store already answers ("covered")

A load of a target collection is **covered** when the store holds every row that the load can select, by the server's own evaluation:

- The load has no `limit`, no `offset` and no `cursor` (an `orderBy` alone is allowed: the full set in any order is the full set), and its `where` is, or has as a conjunct of a top `and`, either `inArray(<field>, values)` or `eq(<field>, value)` (`coverOf(options)`).
- **Forward cover:** `<field>` is `id`, and every value is a key or a member of a live forward node that targets this collection. The node's rows are exactly the readable target rows of its keys, kept live, so a value with no row is a row that the user cannot read or that does not exist. A member is a row that the node holds and keeps current while it is a member (within a commit, a member can come before the parent row that names it).
- **Back cover:** `<field>` is the field of a live back node that targets this collection, and every value is a parent of that node that is not capped. The node holds every readable child of such a parent.
- A node is live when its subset is established (its first snapshot applied) and has no failure. While its subset asks for a fresh snapshot (a refresh), the node is not live, but it is **waiting**: the loads that it covers keep their loans, and are checked when the fresh snapshot applies. A collection that a second registration replaced (a hot reload) covers no load: its nodes file into the new collection.

A covered load sends no `sub`. It takes one reference on the covering subset (as 2a's tie load takes one on its window), so that the subset does not end while the load needs it, and `loadSubset` returns `true`. The other conjuncts of a covered `where` select a part of the rows in the store; core applies them itself.

A covered load is checked before `translateLoad`, so a covered `inArray` of more than 100 values does not fail.

**Loss of cover.** After each frame of a subset with `expand`, the adapter checks the covered loads that it covers. When a value of such a load is no longer a key (forward) or a complete parent (back), because a parent row left or changed its link or a parent became capped, the load is **promoted**: the adapter opens the server subscription that the load would have had without cover (`translateLoad`, as 2a), moves the load's reference to it, and gives back its reference on the covering subset. Until the new snapshot applies, a row can be absent from the store for a moment (the known limit of 2a, section 20). A promotion that fails (the server refuses the `sub`, or more than 100 values) keeps the old reference and puts the error in the health; when a live node covers the load again, it borrows again and the error clears.

**Demotion.** A plain subscription that a load opened because no node covered it then (for example a join's load after an optimistic write that points to a row that no expansion holds yet) becomes a covered loan as soon as a live node covers all its values: at a cover check (after each frame of a subset with `expand`) and at the subscription's first answer. The loan takes its reference first; then the load's own reference goes, and the subscription ends (`unsub`) when it was the last. The node's holder holds the rows already, so they never leave the store. A window, a subset with `expand`, and a subscription before its first answer are not demoted.

### 7.5 Windows, deltas and `resumed: false`

- A window (an ordered `sub`) can have `expand`: its nodes follow the rows of the window. A tie load (2a section 6) is covered by a window only when the window's expand list equals the load's expand list.
- A subset with `expand` never sends `since`. After a reconnect (resumed or not) it sends `sub` with `expand` (and `until` for a window), gets a snapshot, and applies it as a diff (section 6.6).
- The demand key of a subset includes its expand list: `JSON.stringify({ ...translateLoad(options), expand })`. Two loads with the same query and different expands are two subscriptions.

### 7.6 The client API and types

#### Collections

The examples of this section and of section 5 use the example's `notes` and `authors` (section 9), and a `comments` collection (`note: relation('notes', { onDelete: 'cascade' })`, `author: relation('authors')`, `body: text()`) that only the tests have.

```ts
import { createFerrobaseCollection, connect } from '@ferrobase/client'
import schema from '../packages/notes/schema'

export const connection = connect({ url, userId })
export const authors = createFerrobaseCollection({ connection, package: 'notes', collection: schema.authors })
export const comments = createFerrobaseCollection({ connection, package: 'notes', collection: schema.comments })
export const notes = createFerrobaseCollection({
    connection,
    package: 'notes',
    collection: schema.notes,
    alwaysFetchRelations: ['author'],          // every load of notes expands `author`
})
```

- `alwaysFetchRelations?: readonly ExpandPath<C>[]`: paths that every load of the collection sends.
- `collection.fetchRelations(...paths: ExpandPath<C>[]): FerrobaseCollection<C>`: a **view** that shares the collection's store, its subsets and its writes; only the loads of a live query that reads from the view send these paths (with the `alwaysFetchRelations` paths). A view is `Object.create(collection)` with its own `id` (`<address>?expand=<paths>`) and a `subscribeChanges` that tags the subscription; `loadSubset` finds the paths through `options.subscription` (pbtsdb's method): a `WeakMap` from the subscription that `subscribeChanges` returned to the view's tag. Fact X3: the first load of an unordered query runs INSIDE `subscribeChanges`, before it returns, so the `WeakMap` has no entry for its subscription yet. The adapter therefore also keeps the tag of the view whose `subscribeChanges` is running now, and a load whose subscription is not in the `WeakMap` uses it. Views are cached by their sorted path list. `fetchRelations` on a view adds paths.
- A path that the types allow but the server refuses (for example a target with a field read rule on the link field, which the types cannot see in every case) rejects the load with `invalid_expand`.

#### Types

- `relation(target, options)` captures the target as a literal type: `relation<const T extends string, O ...>(target: T, options?: O): FieldSpec<string, ...> & RelationSpec<T>`. The compiled output does not change.
- A `CollectionHandle<F, H, N, S>` of `defineSchema` carries, as phantom types (no runtime value), its name `N` and the definitions `S` of its schema, so that the back-relations of a collection can be read from every collection of the same schema that has a relation to it.
- `ExpandPath<C>` is the union of the valid paths of handle `C` to depth 3, built WITHOUT a recursive alias (fact X6: a recursive alias with a depth counter fails with TS2589 on the 10-collection example). `Graph<S>` is built once for each schema: for each collection name `N` of `S`, `Segments<S, N>`, the valid segments of `N` and the collection that each one leads to. Then `Depth1<G>` is the segments of each collection, `Depth2<G>` is a segment followed by `.` and a `Depth1` path of the next collection (it uses `Depth1`), and `Depth3<G>` the same over `Depth2`. `ExpandPath<C> = Depth3<Graph<S>>[N]`, for the name `N` and the schema `S` that the handle carries. The segments are:
  - forward: each field `K` of `C` that is a relation with target `T` and has no read rule (it is not in the handle's read-rule keys); the next collection is `T` of the same schema, or the core `users` when `T` is `'users'` and the schema has no `users`;
  - back: `` `${M}_via_${K}` `` for each collection `M` of the same schema and each relation field `K` of `M` whose target is `C`'s name and that has no read rule; the next collection is `M`. A field that is not a relation has target `never`, and `never extends N` is true, so a back segment tests `[Target] extends [never]` first and skips it (without the guard every field of every collection is a back segment, and `schema-50.ts` takes 79 s);
  - depth 3 is the limit of the type because it is written out as `Depth1`, `Depth2` and `Depth3`; it is also `MAX_EXPAND_DEPTH`. The types cannot see that a back field has no index (the server refuses that path with `invalid_expand`).
- A core handle (`coreSchema.users`) has no expand paths (core has no relations).
- The row types do not change: expanded rows are rows of their own collections (`FerrobaseRow<typeof schema.authors>`).
- `client/tests/fixtures/schema-50.ts` (no relations) and `client/tests/fixtures/schema-50-links.ts` (100 links) measure the cost of `ExpandPath` for `tsc` (section 13, fact X6).

#### Reading expanded rows

A forward relation, through a join:

```ts
import { eq, useLiveQuery } from '@tanstack/react-db'
import { authors, notes } from '../lib/db'

const { data } = useLiveQuery((q) =>
    q
        .from({ note: notes })                                            // notes always fetch `author`
        .join({ author: authors }, ({ note, author }) => eq(note.author, author.id), 'left')
        .orderBy(({ note }) => note.title)
        .select(({ note, author }) => ({ id: note.id, title: note.title, authorName: author?.name ?? null }))
)
// The join loads authors with `inArray(id, [...])`; the expansion covers it: no `sub` for notes/authors.
```

Read expanded rows with a `left` join or an include, never an `inner` join. An `inner` join picks the side that loads lazily by the size of the two stores when the query compiles (fact X1): when its target becomes the active side, core asks the target for every row (a load `{}`). No node covers that load, and the adapter has no special case for it: it goes to the server as a plain subscription that loads the whole target (and `too_many_rows` when the target is large).

A back-relation, through an include:

```ts
import { eq, toArray, useLiveQuery } from '@tanstack/react-db'
import { comments, notes } from '../lib/db'

const { data } = useLiveQuery((q) =>
    q
        .from({ note: notes.fetchRelations('comments_via_note', 'comments_via_note.author') })
        .where(({ note }) => eq(note.id, noteId))
        .select(({ note }) => ({
            id: note.id,
            title: note.title,
            // Correlate on the parent's id: the load `inArray(note, [noteId])` is covered by the back node.
            comments: toArray(q.from({ comment: comments }).where(({ comment }) => eq(comment.note, note.id))),
        }))
)
```

## 8. Aggregates

### 8.1 What TanStack DB does

A live query with `groupBy` and aggregates (`count`, `sum`, `avg`, `min`, `max` in `query/builder/functions.ts`) runs on the client over the rows that the source collection holds (`query/compiler/group-by.ts`). `LoadSubsetOptions` carries no group and no aggregate (section 6.1). So a client-side count of an on-demand collection counts only the loaded rows. A Ferrobase aggregate is a separate collection whose rows the server computes.

### 8.2 The request

- `collection`: one collection address. `where`: a client filter, checked as a `sub`'s (`Collection::check_filter`): a field that has a read rule reads as null for a row where it is hidden (part 1b).
- `groupBy`: 0 to `MAX_GROUP_FIELDS` (2) distinct fields. A group field is `id` or a field of kind text, enum, bool, int, date or relation. Not real (no exact equality worth a group), not json.
- `measures`: 1 to `MAX_MEASURES` (8) of `{fn, field?, as}`:

| `fn` | `field` | Kinds | Result |
|---|---|---|---|
| `count` | absent | — | The number of rows (int) |
| `count` | present | any kind | The number of rows where the field is not null (int) |
| `sum` | required | int, real | int for an int field, real for a real field; null when no value is not null |
| `avg` | required | int, real | real; null when no value is not null |
| `min`, `max` | required | id, text, enum, relation, int, real, date, bool | the kind of the field; null when no value is not null |

- `as`: matches `^[a-z][A-Za-z0-9_]*$`, at most 64 bytes, unique among the measures, not a group field's name and not `key`.
- **A2.** A field that has a read rule cannot be a measure's field or a group field: `invalid_aggregate` ("the field \"salary\" has a read rule: it cannot be aggregated"). This holds also when the rule is true for this user: the refusal does not depend on the user, so it tells nothing.
- A group field named `key` is `invalid_aggregate` ("the field \"key\" cannot group rows: a row of an aggregate has a key of its own"): the client's row has a `key` property of its own (section 8.8), which a group field of that name would overwrite. (A schema cannot have a field `key` today: it is a SQLite keyword; the refusal does not depend on that rule.)
- Every other problem (an unknown field, a kind that the table refuses, a measure without the `field` that its `fn` needs, a `"field": null`, no measures, too many, a bad or repeated `as`, a repeated group field) is `invalid_aggregate`, and the message names the field or the name.

### 8.3 SQL

```sql
SELECT <g1>, <g2>, COUNT(*), COUNT(r."f"), SUM(r."f"), CAST(SUM(r."f") AS REAL) / COUNT(r."f"), AVG(r."f"),
       MIN(r."f" COLLATE BINARY), MAX(r."f")
FROM <source> AS r
WHERE (<read rule>) AND (<filter>)
GROUP BY <g1> COLLATE BINARY, <g2> ...                                     -- text kinds collate BINARY
ORDER BY <g1> COLLATE BINARY ASC NULLS FIRST, <g2> ... ASC NULLS FIRST        -- text kinds collate BINARY
LIMIT ?                                                                       -- MAX_GROUPS + 1
```

- The select list holds only the measures that the request names, in its order. `<gN>` is `r."<field>"`; `<source>` is the table or the masked derived table of `Collection::filter_sql` (a filter on a hidden field), as for a `sub`. The read rule's `exists` is the SQL of part 1b. All values are bound.
- `avg` of an int field is `CAST(SUM(r."f") AS REAL) / COUNT(r."f")` (null when the count is 0), so its value is the exact integer sum divided once. `avg` of a real field is `AVG(r."f")`.
- With no `groupBy` the statement has no `GROUP BY` and gives exactly one group, with the key `[]`: on no rows, `count` is 0 and every other measure is null. With `groupBy`, a group with no row does not exist: when its last row leaves, the group is deleted.
- More than `MAX_GROUPS` (1000) groups is `too_many_groups`. An answer (a snapshot or the result of a re-run) whose groups take more than `MAX_AGGREGATE_BYTES` (1 MiB) as JSON is `too_many_groups` too, with the message "the answer of the aggregate is too large". The size is counted while the rows are read, group by group as it serializes, and the read stops at the cap, so no unbounded string is built.
- **Which refusal wins when several apply.** The server reads the groups in order and checks: (1) SQLite's "integer overflow" (a running int `SUM` leaves i64), at the group where it happens: `aggregate_overflow`, naming the first `sum` or `avg` of an int field; (2) the byte cap, after each group as it is read: `too_many_groups` ("the answer of the aggregate is too large"); then, after the read of at most `MAX_GROUPS + 1` groups, (3) more than `MAX_GROUPS` groups: `too_many_groups`; and last (4) the `MAX_INT` check of an int `sum`: `aggregate_overflow`, naming the first such measure in group order, then measure order. The in-memory model of the tests follows the same order (`crates/ferrobase-data/tests/support/aggregate_model.rs`; test `when_two_refusals_apply_the_server_and_the_model_give_the_same_one`).
- The rows, the groups and `seq` come from one read transaction.

### 8.4 Numbers

The goal: the server's value equals what a client computes over the same readable rows, and the in-memory model of the tests (section 12) computes it the same way.

- `count`: exact.
- `sum` of an int field: the exact integer sum. SQLite's `SUM` of integers is exact and raises "integer overflow" past 64 bits. A sum whose absolute value is above `MAX_INT` (2^53 − 1, the largest exact JavaScript integer, part 1a) or that overflows is `aggregate_overflow`, which names the measure: a refusal of the `agg`, or the end of a live aggregate (with `error`). The server never sends an integer that JavaScript cannot hold.
- `sum` and `avg` of a real field: SQLite's result (its `SUM` of reals uses Kahan-Babuska-Neumaier summation, and the order of the rows is not defined). A client that adds the same numbers in another order can differ in the last bits. The tests compare these two with a relative tolerance of 1e-9; every other measure is compared exactly.
- `avg` of an int field: `(exact sum as f64) / count`. The model computes the sum in i128 and divides once: equal.
- SQLite raises "integer overflow" when a running total of an int `SUM` leaves i64, also when the final sum fits: the result depends on the scan order. The error does not tell which measure overflowed: `aggregate_overflow` names the first `sum` or `avg` of an int field of the request, which can be another measure than the one whose total left i64.
- An int `avg` whose `SUM` leaves i64 is refused with `aggregate_overflow`, as a `sum` is. An int `avg` with an exact sum between 2^53 and i64::MAX is sent: the sum is rounded once to an f64 (at most 1 ulp) and then divided.
- `min` and `max` of a real: a zero is sent as `0.0`, never `-0.0`. SQLite keeps the first of two equal values, so the sign would depend on the scan order (a REAL column stores no `-0.0` today, fact A-c).
- `min` and `max`: text kinds by bytes (`COLLATE BINARY`), the order of every text comparison of 2a; numbers as numbers; a bool as 0 and 1 (`min` is false when any value is false), sent as a bool. Nulls are ignored.
- A null group value is one group (SQL `GROUP BY` puts all nulls together); its key holds `null`.
- A text group value (a text, enum or relation field) groups by bytes (`GROUP BY … COLLATE BINARY`), as the order and every text comparison of a filter: "Foo" and "foo" are two groups, also on a column whose collation is `NOCASE` (owner ruling, plan mail-2).
- A value goes on the wire as the scalar of its kind (`Scalar`): int as a JSON integer, real as a JSON number, text as a string, bool as a bool.

### 8.5 Live aggregates (A4)

- The connection keeps, for each live aggregate: the request, the keys of the groups that the client holds, each with a 128-bit fingerprint of its values (the first 16 bytes of SHA-256 over their JSON), not the values, `synced_seq` (the `seq` of the last query) and a flag **dirty**.
- After a commit c with `c > synced_seq` that changes the aggregate's collection, or a dependency of it (`Schema::dependents_of`, for a read rule with `exists`), the aggregate becomes dirty. The connection does not query in the commit's step.
- **Bound and rule.** A dirty aggregate runs again when `AGGREGATE_INTERVAL` (250 ms) has passed since its last query, never earlier. Commits that come meanwhile only keep it dirty. So one aggregate runs at most 4 queries a second, however many commits come, and a burst of commits costs one query at its end. Each query takes a permit of `AGGREGATE_QUERY_PERMITS` (4), and of no other kind: not those of `sub` and `agg` (`SUB_QUERY_PERMITS`), so re-runs do not delay the answers of `sub`; and not those of the feed queries (`FEED_QUERY_PERMITS`), because a connection waits for the feed query of a dependent subscription in its commit's step, and must not wait there behind the scans of the aggregates of other connections (**changed during the build, plan 2b-1, Task 6**: the re-runs first shared the feed permits).
- The connection's task loop waits on a timer for the earliest due dirty aggregate. When it fires and no re-run of the connection is in flight, the re-run of the aggregate that is due first starts as a **future of the loop of its own** (not the pending query of `sub` and `agg`): at most one re-run is in flight for each connection. While it waits for its permit and runs its query, the connection is NOT busy: it handles commits and client frames as they come (a `change`, a `writeResult` and a `sub` answer are not delayed by it). A real pending `sub` or `agg` keeps its own rules (2a section 10).
- **The order of the biased select:** the hub's drop of the connection; the answer of the pending `sub` or `agg`; the answer of the re-run in flight; the re-run timer; the socket; the commits; the server's keepalive ping; the idle time. The re-run's answer and the timer come before the socket and the commits, so a stream of commits or frames that is always ready cannot keep a due aggregate from its run or its answer from the client. Neither starves the socket or the commits: the answer is ready once for each re-run, and the timer starts a re-run only when none is in flight, which then takes a query's time. The server's own keepalive ping goes out only at a turn where nothing before it is ready; under a constant stream of commits no server ping goes out, and the client's own `ping` is answered at once all the time.
- The answer of a re-run is one `aggChange` when its groups changed: `upserts` (new groups, and groups whose values changed), `deletes` (keys of groups that are gone), and `seq`, the number that the query read. An aggregate whose groups did not change sends nothing. The answer is a send of its own between two turns of the loop, so it never comes between a commit's `change` frames and its `commit` frame. `synced_seq` becomes the query's number. The connection keeps, for each aggregate, the highest commit that it handled and that can change the aggregate; dirty clears only when that commit is at or below the query's number. So a commit handled while the re-run was in flight, after its read, leaves the aggregate dirty, and a commit handled later above the query's number makes it dirty again.
- An `unsub` of an aggregate whose re-run is in flight is handled at once: the re-run is dropped (its wait for a permit ends), and nothing comes for the id after the `unsub`. Each live aggregate has a number of its own on its connection, so a new `agg` that takes the same id never gets the answer of the old re-run. The end of the connection drops the re-run and frees its permit. A failed re-run ends the aggregate, as before.
- **Changed during the build (plan 2b-1, Task 4, then the final review).** The first build ran the due aggregates inline in the task loop, as part 1b's feed queries run: while a re-run waited for its permit and ran, the connection read no frame, answered no `ping` and took no commit. Task 4 then made a re-run the connection's pending query (the slot of `sub` and `agg`): the connection answered pings but queued its commits and client frames. The final review showed that this still lets the heavy aggregates of one user delay another user's `change` frames, `writeResult`s and `sub` answers for as long as the cheap re-run waits behind the heavy scans for one of the 4 permits, until the local queue fills and the connection closes with `fell_behind`. So a re-run is now a future of its own that never makes the connection busy.
- `aggChange` frames are not tied to `commit` frames: a client does not wait for them to settle a write.
- A live aggregate that passes `MAX_GROUPS` or overflows ends with an `error` (its id, `too_many_groups` or `aggregate_overflow`); a storage failure closes the connection, as in part 1b.
- The interval is `Limits::aggregate_interval`; the binary has the hidden test flag `--aggregate-interval-ms <MS>` (0 or more; 0 runs a dirty aggregate at the first free turn of the loop).
- Tests wait for an `aggChange` whose `seq` is at or above the number of the last write, or for `Hub::aggregates_settled` and a `pong`, never for a time. The one exception: a test may wait a fixed time to show that a frame does NOT come (for example, no `change` while the feed permits are held); such a wait can only miss a defect, never fail a correct server.

### 8.6 Limits of aggregates

| Limit | Value | When it is passed |
|---|---|---|
| Group fields | `MAX_GROUP_FIELDS` 2 | `invalid_aggregate` |
| Measures | `MAX_MEASURES` 8 | `invalid_aggregate` |
| Groups | `MAX_GROUPS` 1000 | `too_many_groups` |
| Bytes of an answer (the groups as JSON) | `MAX_AGGREGATE_BYTES` 1 MiB | `too_many_groups` ("the answer of the aggregate is too large") |
| Aggregates on one connection | `MAX_AGGREGATES` 16; each also counts against `MAX_SUBSCRIPTIONS` (100) | `too_many_aggregates` (or `too_many_subscriptions`) |
| Queries of one aggregate | one per `AGGREGATE_INTERVAL` (250 ms) | (a bound, not an error) |

Each query of an aggregate reads every row of the collection that the user may read and that the filter keeps: `MAX_GROUPS` bounds the groups that come back, not the rows that are read. There is no row limit.

### 8.7 Reconnect

An aggregate has no rows with `_seq`. After every reconnect the client sends `agg` again (no `since`), and the server answers with `aggSnapshot`. The client applies it as a diff (upsert the groups, delete the keys that are gone), so the screen does not flash. The cost is one query, at most 1000 groups.

### 8.8 The client

```ts
import { createCollection, useLiveQuery } from '@tanstack/react-db'
import { ferrobaseAggregate } from '@ferrobase/client'
import { eq } from '@ferrobase/client/schema'

const publicCount = createCollection(
    ferrobaseAggregate({
        connection,
        package: 'notes',
        collection: schema.notes,
        where: (note) => eq(note.private, false),
        measures: [{ fn: 'count', as: 'notes' }],
    })
)
const { data } = useLiveQuery((q) => q.from({ c: publicCount }))
// data[0] is { key: '[]', notes: 5 }

const byOwner = createCollection(
    ferrobaseAggregate({ connection, package: 'notes', collection: schema.notes, groupBy: ['owner'], measures: [{ fn: 'count', as: 'notes' }, { fn: 'max', field: 'title', as: 'last' }] })
)
// a row: { key: '["alice"]', owner: 'alice', notes: 3, last: 'c' }   (typed: owner: string, notes: number, last: string | null)
```

- `ferrobaseAggregate(options)` gives the options of a TanStack DB collection with `syncMode: 'eager'`: its sync sends `agg` at start, calls `markReady()` after the first `aggSnapshot`, and sends `unsub` at cleanup.
- A group field or a measure named `key` is refused: the types leave `key` out of `GroupField` and refuse a measure whose `as` is `key`, and `ferrobaseAggregate` throws a `FerrobaseError` (`invalid_aggregate`) for either before it sends anything, for a caller that defeats the types.
- `where` is written with the Ferrobase filter builder of `@ferrobase/client/schema` (`eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `and`, `or`, `not`, `inList`, `isNull`), over a typed row of the collection, and compiled by `compileFilter(handle, where)`. `user` and `exists` are refused at once with `unsupported_expression` (a client filter reads only the rows' fields, part 1b).
- A row is `{ key, <group fields>, <measures> }`. `key` is `JSON.stringify(<key array>)` and is the collection's key. `AggregateRow<C, G, M>` infers the types: a group field has its row type (`InferRow<C>[K]`, which already includes `null` for a nullable field); `count` is `number`; `sum` and `avg` are `number | null`; `min` and `max` are the field's type or `null`.
- The collection has no `onInsert`, `onUpdate` or `onDelete`: TanStack DB refuses every write to it (fact A-b, section 13).
- A frame that the store does not take after the first ready (a store write throws): the store keeps its rows, but the server's next `aggChange` would build on groups that the store never took. So the collection ends the aggregate (`unsub`) and sends `agg` again; the fresh snapshot is applied as a diff from the store's rows. The connection reports the error once (`handler_failed`). When the fresh snapshot fails too, the aggregate stops: the error goes to `health.failureReason`, and the app recovers with `cleanup()` and `preload()`. A first snapshot that does not fit the request fails the collection (`fail`) and also ends the aggregate on the server, so that it holds no place there and is not sent again after a reconnect.
- An `error` for the `agg` after the first snapshot goes to the collection's `health.failureReason` (2a fact A); the groups stay. The aggregate is not asked for again by itself. The app recovers with `await collection.cleanup()` and then `collection.preload()` (TanStack DB 1.0.0-rc.1.6): the sync starts again with a new `agg`, its snapshot gives the current groups, and `health.failureReason` is clear (test: `client/tests/aggregate.test.ts`, "after a live error, cleanup() and then preload()"). A refusal of the first `agg` puts the collection in status `error` through `fail(error)` (the collection is eager: its readiness waits for the first snapshot).

## 9. The example app

- **Aggregates (plan 2b-1, built).** The page shows "Public notes: N" (`testID="public-count"`), an aggregate `count` of `notes/notes` where `private` is false, from `publicCountCollection` in `example/lib/db.ts`. The text shows only after the first answer of the server. Browser test `e2e/aggregates.spec.ts`: Alice's page loads; the test computes the number of public notes in her list and waits until the count equals it (the baseline); Alice adds a public note and the count is the baseline + 1; Bob (another browser context) adds one and it is + 2; Bob adds a private note, then deletes his public note, and the count is the baseline + 1 (a count that included the private note would show a value above it, never this one); Alice deletes her note and the count is the baseline. A second test cuts Alice's connection through the proxy, lets Bob add a public and a private note, and lets Alice in again: the count is the baseline + 1, the new socket got an `aggSnapshot`, and the page did not reload. Each wait is for the text to equal a number that the test computes, with the polling of `expect`; no test waits for a time. Each test deletes the notes that it made, because the spec of the first snapshots (`facts.spec.ts`) counts them and a note in the list changes that count.
- **Expand (plan 2b-2, built).** The core `users` row is readable only by its own user and holds no name, so an expand of `notes.owner` gives other users nothing (E4). The example gets a collection `authors` in the `notes` package: `name: text({ required: true })`, `user: relation('users', { required: true, unique: true, onDelete: 'cascade' })`; read: everyone (`and()`); create, update and delete: `eq(author.user, user.id)`. `notes` gets `author: relation('authors', { onDelete: 'setNull' })`, a field that can hold null, so the existing notes get null and the migration needs no decision flag. The migration `0003_authors.sql` is written by `ferrobase migrate generate` and pinned in `crates/ferrobase/tests/migration_pins.rs`. Every collection of the example is made with `createFerrobaseCollection`. The page has a "Your name" field (`author-name`, `author-save`), shown when the query of the user's own author row (`eq(id, userId)`) has loaded: it inserts the user's author row (its id is the user id) or updates its name. A new note sets `author` to the user id when the user has an author row, else null. The owner's button "Sign" or "Unsign" (`note-toggle-sign-<id>`) sets a note's `author` to the user id or to null. The list reads `notesCollection.fetchRelations('author')` with a `left` join on `authors`, and each row shows "by <name>" (`note-author-<id>`). (This section first said `alwaysFetchRelations: ['author']`; the build uses a view, so that the "First five" window and the other loads of the notes stay plain subscriptions.)
- Browser test (expand, `e2e/expand.spec.ts`): names hold a token of the run, and the test deletes its notes. Carol's page reads through the proxy and writes nothing. Alice saves her name and adds a note: Alice's and Carol's pages show "by <Alice's name>"; Bob's page, opened then, shows it from its first snapshot (whose `expanded` holds the author row). Bob saves his name and adds two notes: every page shows his name on both. Bob saves a new name: every page shows it on both notes, with no reload. Alice unsigns her note (every page shows no name) and signs it again (every page shows her name). Carol's socket has one `sub` with `expand: ["author"]` and no `sub` of `notes/authors` other than the query of her own author row. A real cut of Carol's socket; Bob renames himself and adds a note while she is away; after the reconnect Carol's page shows the new name on his three notes, the list's `sub` went out again with `expand` and no `since` and got a snapshot with the new name, still no `sub` of `notes/authors` for the join, and the page did not reload. No page error, no console error, no message with `[TanStack DB]`. A page that writes is not the page of the frame assertion: an optimistic write that points a note to an author row that its list's expansion does not hold yet makes the join load that row through a subscription of its own (section 16).
- Each browser test reads its baseline from the page only after the server's rows reached the page, and asserts no console error.

## 10. Constants

| Name | Value | Where |
|---|---|---|
| `PROTOCOL_VERSION` | 2 after plan 2b-1, 3 after plan 2b-2 (`MIN_PROTOCOL_VERSION` stays 1) | `ferrobase-sync` `protocol.rs`; `client/src/protocol.ts` |
| `AGGREGATE_PROTOCOL`, `EXPAND_PROTOCOL` | 2, 3: the first version of each feature | `ferrobase-sync` `protocol.rs` |
| `MAX_EXPAND_DEPTH` | 3 | `ferrobase-data` `expand.rs` |
| `MAX_EXPAND_PATHS` | 16 | `ferrobase-data` `expand.rs` |
| `MAX_EXPAND_PATH_BYTES` | 256 | `ferrobase-data` `expand.rs` |
| `MAX_EXPANDED_BYTES` | 16 777 216 (16 MiB): the bytes of the rows of one expanded snapshot as JSON | `ferrobase-data` `expand.rs` |
| `MAX_BACK_RELATION_ROWS` | 1000 (`Limits::back_relation_rows`) | `ferrobase-data` `expand.rs`; `ferrobase-sync` `Limits` |
| `MAX_SNAPSHOT_ROWS` (2a) | 10 000: also the rows of one node, and of the root of a `sub` with `expand` (live) | `ferrobase-data` `database.rs` |
| `MAX_CONNECTION_ROWS` (2a) | 100 000: the root rows and the node rows of every subscription of a connection | `ferrobase-sync` `server.rs` |
| `MAX_SUBSCRIPTIONS` (2a) | 100: a `sub` with `expand` is one subscription | `ferrobase-sync` `server.rs` |
| `ID_CHUNK` | 500: the keys or parents bound in one query of a node | `ferrobase-data` `database.rs` |
| The values of one `inArray` (2a) | 100: an uncovered join or include over more keys fails with `unsupported_expression`; a covered load has no such limit | `client/src/collection.ts` |
| `MAX_GROUP_FIELDS` | 2 | `ferrobase-data` `aggregate.rs` |
| `MAX_MEASURES` | 8 | `ferrobase-data` `aggregate.rs` |
| `MAX_GROUPS` | 1000 | `ferrobase-data` `aggregate.rs` |
| `MAX_AGGREGATE_BYTES` | 1 048 576: the bytes of the groups of one answer as JSON | `ferrobase-data` `aggregate.rs` |
| `MAX_MEASURE_NAME_BYTES` | 64 | `ferrobase-data` `aggregate.rs` |
| `MAX_AGGREGATES` | 16 for each connection | `ferrobase-sync` `server.rs` |
| `AGGREGATE_QUERY_PERMITS` | 4: the re-runs of live aggregates that query at once, over all connections (`Limits::aggregate_queries`) | `ferrobase-sync` `server.rs` |
| `AGGREGATE_INTERVAL` | 250 ms (`Limits::aggregate_interval`; hidden flag `--aggregate-interval-ms`) | `ferrobase-sync` `limits.rs` |

## 11. Error codes

New server codes:

| Code | Sent as | Meaning |
|---|---|---|
| `invalid_expand` | `error` with the sub's id | A path that section 6.2 refuses |
| `invalid_aggregate` | `error` with the agg's id | A request that section 8.2 refuses |
| `too_many_groups` | `error` with the agg's id | More than 1000 groups, or an answer over 1 MiB, at the snapshot or later (the aggregate ends) |
| `aggregate_overflow` | `error` with the agg's id | An int `sum` outside ±(2^53 − 1), at the snapshot or later (the aggregate ends) |
| `too_many_aggregates` | `error` with the agg's id | The connection holds 16 aggregates |

An `invalid_aggregate` message names the field or the name. Its causes, all of them: no measure; more than 8 measures; more than 2 group fields; an unknown field; a field with a read rule (also for a user who may read it); a group field of the kind `real` or `json`; a measure whose function does not take the field's kind (`sum` or `avg` of text, bool, enum, relation, date or json; `min` or `max` of json); a function other than `count` with no field; a bad measure name (not `^[a-z][A-Za-z0-9_]*$`, over 64 bytes, or `key`); a name used twice (two measures, or a measure and a group field); a repeated group field; a group field named `key`; a bad filter (the refusals of a `sub`'s filter). The client adds two causes before it sends anything: a group field or a measure named `key`.

An `invalid_expand` message names the path and the segment, except for a path over 256 bytes. Its causes, all of them: no path; more than 16 paths; a path over 256 bytes; an empty path or an empty segment; more than 3 segments; an unknown field or an unknown child collection; a field that is not a relation; a child field that does not target the current collection; a back-relation whose child is in another package, or a back-relation from a core collection into a package; a segment that names more than one relation (`AmbiguousSegment`); a link field with a field read rule (also for a user for whom the rule is true); a back-relation over a field that is the first column of no index of the child collection. The client gives `invalid_expand` itself, and sends no `sub`, for a segment that the registered definitions cannot follow.

`invalid_message` gains (the version gates are history, see the note at the top): `agg` below protocol 2; `expand` below protocol 3; an explicit `"expand": null`, `"groupBy": null` or `"measures": null`; an `agg` id that names a live `sub` or `agg`. `too_many_rows` gains: a node of more than 10 000 rows; an expanded snapshot whose rows are more than 16 MiB as JSON. New client code: `unregistered_collection` (an expand names a collection that is not registered with `createFerrobaseCollection` on this connection).

## 12. Proof

Each bullet becomes a test.

**Aggregates (plan 2b-1):**

- **Validation (Rust, `ferrobase-data`):** each cause of `invalid_aggregate` of section 8.2, one test each; A2 refuses a field with a read rule also for a user for whom the rule is true.
- **Aggregate differential (Rust, proptest, 2000 cases):** random rows of a collection with every kind, nulls, a field read rule and a read rule; random users; random filters (also on the hidden field); random `groupBy` (0 to 2 fields) and measures. `Database::query_aggregate` equals a model in the test that reads `Database::query` for the user (the rows that the user may read, with the filter masked as part 1b says) and computes the groups in memory by section 8.4 (exact for all but real `sum` and `avg`, which use the tolerance). Int values near `MAX_INT` make `aggregate_overflow` in both. Keep the regression file.
- **Fixed cases:** an empty collection with no `groupBy` gives one group `[]` with count 0 and nulls; with `groupBy`, no group; null group values make one group; `min` and `max` of text by bytes (`"B" < "a"`, `"é"` after `"z"`); `min` of a bool; `avg` of ints is the sum divided once; 1001 groups is `too_many_groups`; a dependent collection (`exists`) aggregates only the rows its rule allows.
- **Protocol (Rust, `crates/ferrobase-sync/tests/aggregates.rs`):** the JSON of section 5 parses and serializes exactly; `agg` on a version-1 connection is `invalid_message`; a version-1 `hello` still gets `ready` with `protocol: 1`; `ready.protocol` is the `hello`'s version; an id shared with a `sub` is refused; the 17th aggregate is `too_many_aggregates`; `unsub` ends an aggregate and frees its place; insert, update and delete of rows give the right `aggChange` (upserts, deletes, a group that empties is deleted, no frame for a change that does not change a group); a change of a dependency of an `exists` rule changes the aggregate; the bound holds: with an interval of 1 hour, 1000 commits after the snapshot run no live query (`Hub::aggregate_queries()` stays 0 after the `commit` frame of the last one, then a `ping` and its `pong`), and with an interval of 0 the change comes (the test asserts counts, never a time); a sum that passes `MAX_INT` live ends the aggregate with `aggregate_overflow`.
- **Aggregate property test (Rust, 300 cases, `aggregates_property.rs`):** random aggregates of several users, random batches of writes (also of an `exists` dependency), random disconnects and reconnects, with `aggregate_interval` 0. The wait is on events only: the `commit` frame of the last write; then `Hub::aggregates_settled()` (a test seam: it resolves when no aggregate of any connection is dirty or running); then a `ping`, whose `pong` comes after every frame that the server sent before it. Then each client's groups equal `Database::query_aggregate` for its user and the in-memory model.
- **Client (vitest, real server):** `ferrobaseAggregate` shows the groups and their types; a write on another connection updates the count; a reconnect gives an `aggSnapshot` and the rows do not flash (no moment with no rows, recorded through the collection's change events); an insert into the aggregate collection throws; `compileFilter` refuses `user` and `exists`; `health.failureReason` shows an `aggregate_overflow` that ends a live aggregate.
- **Browser:** section 9, aggregates.

**Expand (plan 2b-2):**

- **Paths (Rust, `ferrobase-data`):** `Schema::expand_plan` gives the nodes in breadth-first order with prefixes added and repeats removed; each cause of `invalid_expand` of section 6.2, one test each; a collection name with `_via_` splits at the last `_via_`; a segment that names more than one relation is refused; a back-relation over a field with no index is refused (and one over the first column of a multi-column or a unique index is allowed); a back-relation from core into a package is refused.
- **Snapshot differential (Rust, proptest, 1000 cases):** random rows of parents, targets and children, with field read rules on non-link fields, a dependent target, and a cap of 3; random users and paths of depth 1 to 3. `Database::query_expanded` equals a model in the test that walks the rows of `Database::query` for the user level by level (section 6.4: readable rows, projected, first `cap` children by id for each parent, capped parents marked).
- **Live expand (Rust, protocol, `crates/ferrobase-sync/tests/expand.rs`):** with the frames asserted exactly: a parent's relation field moves from one target to another (a node `insert` and `delete`, the parent's `update` last); two parents share a target and one leaves (no `delete` until the second leaves); a target row changes (a node `update`); a target becomes hidden by a field rule change of the user's view (an `update` without the field) and by its read rule (`delete`); a child is added to and removed from a parent; a child moves between parents; a parent reaches the cap (`cap` with `capped: true`) and goes below it (`capped: false` and the missing child's `insert`); a dependent target changes visibility through its dependency; depth 3 (`comments_via_note.author`); frames of one commit come deepest first and the root last; a node that passes `MAX_SNAPSHOT_ROWS` ends the subscription with `too_many_rows`; `expand` below protocol 3 is `invalid_message`; a `sub` with `expand` and `since` gets a `snapshot` (both history, see the note at the top).
- **Expand property test (Rust, the core proof, 500 cases, `crates/ferrobase-sync/tests/expand_property.rs`):** a test schema with parents (with a forward relation to a target that has a field read rule), children (a back-relation with `cascade`), a dependent target (`exists`), and a cap of 3. Model clients apply `snapshot` (with `expanded`), `change` (with and without `path`), `cap` and `commit` frames to one map for each holder (root and each node). Strategy: subscriptions with random filters, windows and paths of depth 1 to 3; batches of random writes by random users (parent link changes, child inserts and deletes, cascades, visibility changes through rules and through the `exists` dependency, hidden fields); disconnects at random points and reconnects. After the stream is idle (the `commit` of the last write), each holder of each model client equals a fresh evaluation: `Database::query_expanded` for that user, with the root's rows (or window). Each failure is a defect of the server: fix it, keep the regression file.
- **Client unit (vitest):** `coverOf` finds `inArray(f, values)` and `eq(f, v)` alone and as a conjunct, and nothing with a limit, an offset or a cursor; a covered forward load and a covered back load send no `sub` and return `true`; a load with one value that is not a key, or a capped parent, sends a `sub`; loss of cover promotes the load to a `sub`; holders: a row held by two nodes leaves the target only after both release it; `unregistered_collection`; the demand key includes the expand list.
- **Client (vitest, real server):** the two queries of section 7.6, "Reading expanded rows" against the real server: the authors and the comments show; the socket log has one `sub` (for `notes/notes`) and none for `notes/authors` or `notes/comments`; a parent's link change, a target's change and a child insert on another connection show in the live query; a reconnect gives a snapshot with `expanded` and no flash of the root or of a target; a promotion after the parent leaves keeps a second query's join correct.
- **Types (vitest type tests):** `ExpandPath` of the example and of the test fixtures: forward, back, nested, a field with a read rule left out, an unknown path a type error; `tsc` time on `schema-50.ts` recorded.
- **Browser:** section 9, expand.

## 13. Risks, and what each plan's Task 1 must find out first

1. **TanStack DB is a release candidate** (pin `1.0.0-rc.1.6`, as 2a). The facts below are tests, so an upgrade shows what changed.
2. **Facts of plan 2b-1, Task 1** (each "Proved", "Refuted" or "Changed", with the file and line):
   - A-a. `LoadSubsetOptions` has no group or aggregate, and a live query with `groupBy` and `count` over an on-demand Ferrobase collection loads rows with a plain `where` (recorded JSON).
   - A-b. A collection with no `onInsert`, `onUpdate` and `onDelete` throws on `insert`, `update` and `delete`; the error class and message are recorded.
   - A-c. With the bundled SQLite (`libsqlite3-sys` 0.35; its version is recorded): the message of an int `SUM` overflow; `SUM` of reals against a sum in id order on a fixed set (whether they differ); `MIN` and `MAX` of text with `COLLATE BINARY`; `MIN` of a bool column (an int); `GROUP BY` of nulls; an aggregate with no `GROUP BY` on no rows (one row).
   - A-d. An eager collection whose sync calls `markReady()` after a first frame, and `fail(error)` before it: the status and `health` of each case.

   **Task 1 results** (plan 2b-1; installed `@tanstack/db` 1.0.0-rc.1.6, paths in `client/node_modules/@tanstack/db/src`; SQLite 3.50.2 from `libsqlite3-sys` 0.35.0 through `rusqlite` 0.37; tests `client/tests/aggregate-facts.test.ts` and `crates/ferrobase-data/tests/sqlite_facts.rs`, the tests named `aggregates_a_c_*`):

   | Fact | Result | Evidence | Consequence |
   |---|---|---|---|
   | A-a | Proved | `types.ts` 338-379 (`LoadSubsetOptions` has `where`, `orderBy`, `limit`, `cursor`, `offset`, `refetch`, `signal`, `subscription`, and no group or aggregate); `query/live/collection-subscriber.ts` 306-326 (`subscribeChanges` gets `whereExpression`, `orderBy` and `limit` only); `aggregate-facts.test.ts`, "fact A-a": `where(eq(private, false)).groupBy(owner)` with `count(id)` makes one load `{ where: eq(private, false), cursor: false, signal, subscription }`; with no `where` the load is `{}`; the counts are the loaded rows only (bob 7, carol 6 of 13 public rows; with a table that returns 7 of 20 rows, 3+2+2 = 7). | A TanStack DB aggregate over an on-demand Ferrobase collection counts what was loaded, so an aggregate must come from the server's own `agg` query (section 8.1 stands); Task 5 does not try to turn a client `groupBy` into one. |
   | A-b | Proved | `collection/mutations.ts` 300, 395, 558 throw `MissingInsertHandlerError`, `MissingUpdateHandlerError`, `MissingDeleteHandlerError` (`errors.ts` 389-417, subclasses of `MissingHandlerError`); messages (development build): "Collection.insert called directly (not within an explicit transaction) but no 'onInsert' handler is configured." (and `update`/`onUpdate`, `delete`/`onDelete`). In a production build the message is a coded one (`codedMessage(24)` to 26). | Task 5's client test asserts the class names (`MissingInsertHandlerError` and the others), not the message text. |
   | A-c | Proved for int `SUM`, `MIN`/`MAX`, nulls and empty sets; Refuted for `SUM` of reals as a plain sum (it differs) | `sqlite_facts.rs`, `aggregates_a_c_*`. | See below. |
   | A-d | Proved, with a detail that the spec did not name | `collection/sync.ts` 416-422 (`markReady`, `fail`), `collection/lifecycle.ts` 299 (`fail`) and 518 (`reportError` before ready); `aggregate-facts.test.ts`, "fact A-d". | See below. |

   - **A-c, `SUM` of ints.** Two rows of `9007199254740991 * 1024` (9223372036854774784, an i64) give `SUM` = error `integer overflow` (`SQLITE_ERROR`, message exactly "integer overflow"); one row sums to itself. The `avg` form of section 8.3 (`CAST(SUM(f) AS REAL) / COUNT(f)`) raises the same error; `TOTAL` does not raise (it sums as real). Consequence for Task 2: map the message "integer overflow" of a `SUM` to `aggregate_overflow`; a sum that fits an i64 but passes `MAX_INT` raises nothing, so the server must test the sum itself (section 8.4).
   - **A-c, `SUM` of reals: REFUTED as a plain sum.** SQLite's `SUM` is not the plain f64 sum in id order. Ten times 0.1: SQLite 1.0, plain 0.9999999999999999 (`AVG` 0.1). `[1e16, 1.0, -1e16]`: SQLite 1.0, plain 0.0. So the spec's tolerance stays (the order is not defined, and the compensated sum differs even in a fixed order). Consequence for Task 2: the in-memory model of the aggregate differential must not use a plain `fold`; it compares `sum` and `avg` of reals with a tolerance of 1e-9 relative to the sum of the magnitudes of the terms (not to the result), so an input where terms cancel nearly exactly (such as `1e16, 1, -1e16`) does not fail. Consequence for Task 6: the property test of live aggregates compares each client's groups exactly with a fresh `Database::query_aggregate`, and compares them with the in-memory model by Task 2's rule for reals.
   - **A-c, `MIN` and `MAX` of text.** Of `'B'`, `'a'`, `'é'`, `'z'`: `MIN(s COLLATE BINARY)` is `B`, `MAX` is `é` (bytes: `B` 0x42, `a` 0x61, `z` 0x7a, `é` 0xc3 0xa9); `MAX(s)` with no collation on a plain column is the same. On a column declared `COLLATE NOCASE`, `MIN(s)` gives `a` and `MIN(s COLLATE BINARY)` gives `B`: the clause is needed in section 8.3 and stays. Consequence for Task 2: keep `COLLATE BINARY` on `MIN` and `MAX` of every text kind.
   - **A-c, `MIN` of a bool, nulls, no rows.** `MIN` of a bool column (0 and 1) is the integer 0 (`typeof` integer), `MAX` is 1, and `MIN` over only 1s is 1: Task 2 converts a bool measure to `false`/`true`. `GROUP BY` of a column with two nulls gives one null group (with `ORDER BY g COLLATE BINARY ASC NULLS FIRST` it comes first). `SELECT COUNT(*), SUM(x) ... WHERE 0` gives one row: `0` and null (also `AVG`, `MIN`, `MAX` null, and the int `avg` form is null); the same with a `GROUP BY` gives no row. Consequence for Task 2: no special case for an empty ungrouped aggregate; the group key `[]` always has a row, as section 8.3 says.
   - **A-d.** An eager collection (`syncMode: 'eager'`, `startSync: false`) whose sync writes a first frame after 100 ms of the fake clock and then calls `markReady()`: `status` is `loading`, `isReady()` false and `preload()` pending until the timer (also at 99 ms); then `status` `ready`, `isReady()` true, `preload()` resolved, `health.failureReason` and `health.error` null. With `fail(error)` instead: `status` becomes `error`, `preload()` rejects with that error, `isReady()` stays false, `health.error` holds it (`message` "refused") and `failureReason` is null; the rows written before it stay (size 1). `reportError(error)` before the first ready THROWS ("reportError() reports on sync after the first ready, but Collection ... is loading. Before the first ready, retry without reporting, or call fail() ..."), and the collection stays `loading`; after the first ready it sets `health.failureReason` (message of the error) and keeps `status` `ready`. Consequence for Task 5: the sync of `ferrobaseAggregate` calls `markReady()` after the first `aggSnapshot`, calls `fail(error)` for a refusal of the first `agg`, and calls `reportError(error)` only after the first snapshot (a call before it throws inside the socket handler).
3. **Facts of plan 2b-2, Task 1:**
   - X1. What `loadSubset` receives on the joined side for: a forward join (`notes` to `authors` on `note.author = author.id`); a back join (`notes` to `comments` on `comment.note = note.id`); an include `toArray(...)` correlated on `eq(comment.note, note.id)`, with and without an `orderBy` in the include; an include `materialize(... .findOne())`. Recorded JSON.
   - X2. That core calls `loadSubset` also when every row is in the store, and that an answer `true` shows the rows from the store with no other load (`collection/subscription.ts` 1339-1470).
   - X3. That a view `Object.create(collection)` with its own `id` and `subscribeChanges` works in `.from()`, and that the view's loads carry the subscription that its `subscribeChanges` returned (`options.subscription`); and what a load from inside `subscribeChanges` (before it returns) carries.
   - X4. That a collection that no live query uses can be written from another collection's sync handler: `startSyncImmediate()` starts its sync synchronously (or when not, what it does), its `begin`/`write`/`commit` make rows that a later live query sees, and a `subscribeChanges` hold keeps it from cleanup after `gcTime` (fake timers).
   - X5. The order of events when a frame writes the target first and the parent second (two store transactions): whether the join's demand for the new parent's key comes after the target's rows are in the store (so that the load is covered).
   - X6. The `tsc` time of the example and of `client/tests/fixtures/schema-50.ts` with `ExpandPath` (before and after); a limit of TypeScript's instantiation depth would change section 7.6, "Types".
   - X7. That the bundled SQLite runs the children query of section 6.4 (`ROW_NUMBER() OVER (PARTITION BY ...)`) on a STRICT table, and that `EXPLAIN QUERY PLAN` uses the index on the child field when it exists.
   - X8. What core sends for a join over 150 distinct keys (one `inArray` of 150 values, or several), and so whether 2a's limit of 100 values meets an uncovered join (risk 6).
   **Task 1 results** (plan 2b-2; installed `@tanstack/db` 1.0.0-rc.1.6, paths in `client/node_modules/@tanstack/db/src`; TypeScript 7.0.2; SQLite 3.50.2 from `libsqlite3-sys` 0.35.0; tests `client/tests/expand-facts.test.ts` and `crates/ferrobase-data/tests/sqlite_facts.rs`, the tests named `expand_x7_*`). The collections of the tests use the adapter's settings (lexical text order, `autoIndex: 'eager'` with `BasicIndex`).

   | Fact | Result | Evidence | Consequence |
   |---|---|---|---|
   | X1 | Proved, with two details | `query/live/subset-demand-controller.ts` 305-317 (`createSegment`: `inArray(new PropRef(plan.path), keys)`), 120-131 (a growing demand asks only for the added keys), 324-364 (`startSegment`: `requestSnapshot` with `trackLoadSubsetPromise: false`); `query/compiler/joins.ts` 149 (a null join value gives no demand), 758-788 (`getActiveAndLazySources`). `expand-facts.test.ts`, "fact X1": every lazy load is `{ where: in(<field>, [values]), cursor: false, signal, subscription }`, with no `orderBy`, `limit` or `offset`. Forward join `left`: authors get `in(id, ["a1","a2"])` (the null link of `n4` is not a key); a new note with a new author gives one more load `in(id, ["a3"])`. Back join `left`: comments get `in(note, ["n1","n2","n3","n4"])`. `toArray` include on `eq(comment.note, note.id)`: the same load, also with an `orderBy` in the include (the order is not sent). `materialize(... .findOne())` on `eq(author.id, note.author)`: `in(id, ["a1","a2"])`. Detail: an `inner` join picks its lazy side by the size of the two stores when the query compiles (joins.ts 784, `left.size < right.size`); with both stores empty, the JOINED side is active: authors get a load `{}` of every row and notes get `in(author, [...])`. | Task 9: `coverOf` finds a top-level `in(id, values)` (forward cover) and `in(<field>, parents)` (back cover); `eq` alone was not seen for a join or an include, but stays in `coverOf`. An `inner` join can send `{}` to the target, which no node covers: it opens a `sub` for the whole target. Task 10 and Task 11 tell the app to read related rows with a `left` join or an include, not an `inner` join. |
   | X2 | Proved | `collection/subscription.ts` 1339-1470 (`requestSnapshot` calls `startSubsetDemand`, 1394-1398, then reads the store, 1419-1437, and publishes it); `collection/sync.ts` 998-1026 (`loadSubset`: the adapter's function is always called for `on-demand`); `types.ts` 382 and 400 (`LoadSubsetFn` returns `true \| Promise<void>`). `expand-facts.test.ts`, "fact X2": the authors are in the store (written by its own sync); the join calls authors' `loadSubset` once with `in(id, ["a1","a2"])`; the answer `true` shows Ann and Bo, with no other load. | Task 9: a covered load returns `true` and sends nothing; core shows the rows from the store. |
   | X3 | Proved, with a detail | `query/builder/index.ts` 202 (`instanceof CollectionImpl`); `collection/changes.ts` 352-363 (`subscribeChanges` calls `requestSnapshot` before it returns when `includeInitialState`). `expand-facts.test.ts`, "fact X3": a view `Object.create(notes)` with its own `id` (`x3-notes?expand=author`) and a `subscribeChanges` that calls the collection's own works in `.from()`, in an ordered window, beside the base collection in a second query, and on the lazy side of a join; the query subscribes once through the view; the view and the base share one store; each load's `options.subscription` is the subscription that the view's `subscribeChanges` returned, and a load of the base collection's own query carries another one. Detail: the first load of an unordered query runs INSIDE `subscribeChanges`, before it returns: it carries the subscription object, but a table that the view fills after the return does not hold it yet. Loads of a window and of a lazy join side come after the return. | `fetchRelations` as a prototype view works; the plan goes on to Task 8. Task 8 finds a load's paths as pbtsdb does (`createViewRegistry`): a `WeakMap` from subscription to the view's tag, filled after the return, and the tag of the view whose `subscribeChanges` runs now for a load whose subscription is not yet in the map. |
   | X4 | Proved | `collection/index.ts` 659 (`startSyncImmediate` calls `_sync.startSync()`, `collection/sync.ts` 202); `collection/changes.ts` 459-505 (`addSubscriber`, `removeSubscriber`: the GC timer starts at 0 subscribers); `collection/lifecycle.ts` 572-616 (`startGCTimer`, `canGarbageCollect`), 39 (`UNSUBSCRIBED_GC_FLOOR_MS` 50). `expand-facts.test.ts`, "fact X4" (fake timers, `gcTime: 10`): in the notes' answer (a microtask after `loadSubset` returns, as a socket frame), `authors.startSyncImmediate()` runs the authors' `sync` at once (status `idle` to `ready`, one call); its `begin`/`write`/`commit` put 3 rows in the store before the notes arrive; a later live query on authors (whose load answers `true`) shows them. With a hold `subscribeChanges(() => {}, { includeInitialState: false })`, the collection stays `ready` with its rows after 10 s; when the hold ends, and with no hold, it is `cleaned-up` with no rows after `gcTime`. | Task 8: the registry writes a target through the target's own sync callbacks, after `startSyncImmediate()`, and holds the target with that subscription while a node holds rows in it (section 7.2 stands). |
   | X5 | Proved | The commit of a parent row runs the live query's graph at once: the join's new key reaches `SubsetDemandController.setDemand` (`query/live/collection-subscriber.ts` 238-243) and `loadSubset` before the parent's `commit()` returns. `expand-facts.test.ts`, "fact X5": target first (author `a9`, then note `n9` that points to it, two transactions in one handler): authors' `loadSubset(in(id, ["a9"]))` runs inside the notes commit, with `a9` in the store; the query inserts `n9` with the name at once. Parent first: the load runs with `a9` absent, the query inserts `n9` with no author, and the authors commit then replaces it with the named row (an insert and a delete). | Task 8: apply the nodes before the root, deepest first, each in its own store transaction (section 7.2 stands); then a join load of a new parent's key finds its rows in the store and is covered. A frame order with the parent first would show a row with no related row for a moment. |
   | X6 | Changed | A draft in a scratch directory: `relation<const T>` returns `FieldSpec & RelationSpec<T>`; `CollectionHandle<F, H, N, S>` carries its name `N` and the schema's definitions `S`; `ExpandPath<C>` is built from the segments of every collection (forward: a relation field with no read rule, to its target; back: `${M}_via_${K}` for each relation field `K` of `M` that targets the collection and has no read rule). The form of section 7.6, a recursive alias with a depth counter (`PathsOf<S, N, [...D, unknown]>`), fails at its declaration with TS2589 "Type instantiation is excessively deep and possibly infinite" (5.0 million instantiations) also on the 10-collection example. The form that works has no recursive alias: `Graph<S> = { [N in keyof S]: Segments<S, N> }` (once for each schema), then `Depth1<G>`, `Depth2<G>` (uses `Depth1`) and `Depth3<G>` (uses `Depth2`); `ExpandPath<C> = Depth3<Graph<S>>[N]`. Measures (`tsc -p <config> --extendedDiagnostics`, check time, instantiations): 10-collection example (depth 3, self relation, a link with a read rule, a link to core `users`) with no `ExpandPath`: 0.006 s, 4 149; with `ExpandPath` of all 10 collections and type assertions: 0.007 s, 18 079. `schema-50.ts` with no `ExpandPath`: 0.007 s, 6 450; with `ExpandPath` of all 50 collections: 0.026 s, 193 429. 50 collections with 2 relations each (100 links, 83 paths for `c0`): 0.006 s, 5 548 with none; 0.043 s, 297 233 with all 50. One more trap: a field that is not a relation has target `never`, and `never extends N` is true, so a back segment must test `[Target] extends [never]` first; without it every field of every collection is a back segment and `schema-50.ts` takes 79 s. | Task 7 writes `ExpandPath` in the non-recursive form (a graph of the schema, then one alias for each depth), guards `never` targets, and records its `tsc` numbers. Depth 3 is the limit of the type because it is written out; the server's `MAX_EXPAND_DEPTH` is also 3. Task 7 result: the back links of a schema are collected ONCE for each schema (`BackLinks<S>`, `[target, segment, child]`) and each collection takes the links whose target is its name; the draft searched every field of every collection again for each collection. Measures (same method, TypeScript 7.0.2): example `notes` 0.007 s, 4 750 with none; 0.007 s, 6 394 with `ExpandPath`. `schema-50.ts` 0.007 s, 7 235; 0.008 s, 22 608 with all 50. 50 collections with 100 links (`client/tests/fixtures/schema-50-links.ts`) 0.009 s, 7 847; 0.023 s, 64 259 with all 50. No TS2589. The client's `tsc --noEmit` went from 0.12 s, 441 251 to 0.16 s, 541 498 with the expand type tests (the 50-collection test adds about 0.02 s, 96 000); the example's from 0.24 s, 42 638 to 0.24 s, 43 440. |
   | X7 | Proved | `sqlite_facts.rs`, `expand_x7_children_query_caps_each_parent_and_marks_a_capped_parent`: the children query of section 6.4 (with a read rule and an `IN` of 3 parents, STRICT tables) with cap 2 gives `c1` (`__n` 1), `c2` (2), the marker `c3` (`__n` 3) of the parent with 3 readable children, and `c4` of the parent with 1; the parent with none gives no row; a child that the rule hides does not count; with cap 3 a parent with exactly 3 children has no marker. `expand_x7_children_query_plan_uses_the_index_on_the_child_field`: `EXPLAIN QUERY PLAN` is `CO-ROUTINE (subquery-1)`, `CO-ROUTINE (subquery-3)`, `SEARCH r USING INDEX idx_comments_note (note=?)`, `USE TEMP B-TREE FOR LAST TERM OF ORDER BY`, `SCAN (subquery-3)`, `SCAN (subquery-1)`, `USE TEMP B-TREE FOR ORDER BY`; with no index on the child field it is `SCAN r`. | Task 3 uses the SQL of section 6.4 as written. The query uses an index only when the schema declares one on the child field: the DDL (`ferrobase-migrate/src/ddl.rs`) makes no index for a relation field by itself, so Task 3's tests and the example (Task 10) declare an index on each field that a back-relation reads. |
   | X8 | Proved | `subset-demand-controller.ts` 305-317 (one segment holds every requested key; no split). `expand-facts.test.ts`, "fact X8": a join over 150 notes with 150 distinct authors sends ONE load `in(id, [150 values])`. | Risk 6 stands: an uncovered join over more than 100 keys fails with `unsupported_expression` (2a's `translateIn`). Task 9 checks cover before `translateLoad`, so a covered load of 150 keys works. |
4. **Cost of expand on the server.** The expansion keeps up to 10 000 ids for each node. A connection of 100 subscriptions, each with 16 paths, could keep many. `MAX_CONNECTION_ROWS` bounds the snapshot rows; Task 5 of plan 2b-2 measures the memory of one subscription with 3 nodes of 10 000 rows and records it.
5. **Reconnect of expand subscriptions** is a snapshot. A large list with `alwaysFetchRelations` is sent in full after each reconnect (open decision 2).
6. **The 100-value limit of `inArray`** (2a's `translateIn`). A join over more than 100 keys that no expansion covers fails with `unsupported_expression`, as in 2a today. Fact X8 says how often core sends such a load. A later part splits such a load into several subscriptions.
7. **Real sums** can differ from a client's sum in the last bits (section 8.4, open decision 3).

## 14. Decisions made in this spec

| Decision | Reason |
|---|---|
| The server computes the expansion (option a), with in-memory steps and id queries after each commit | One round trip, the exact per-parent cap, rules on the server; the full re-query of 1b only where 1b needs it |
| Each prefix of a path is a node; nodes are sent in breadth-first order and applied deepest first | pbtsdb files `a` for `a.b`; a parent reaches the client after what it points to |
| A back-relation segment names a collection of the same package (core only from core) | A core collection cannot name a package's collection without the package; cross-package waits for sub-project 4 |
| An expand through a field with a read rule is refused | The relation would tell the hidden value |
| The cap of a back-relation is exact (first 1000 children by id) and live: a parent at the cap is read again | The client can then trust "complete" for every parent that is not capped |
| A `sub` with `expand` takes a snapshot on reconnect | Its nodes depend on other rows, as a dependent collection's rows do |
| `createFerrobaseCollection` registers a collection with its connection | A collection writes into another only through the other's sync; the adapter must find it by address |
| A covered load returns `true` and holds a reference on the covering subset; it is promoted to a `sub` when it loses cover | The pbtsdb model of "served from the store", kept correct when the parent rows change |
| Aggregates are server queries run again at most every 250 ms when dirty | A bound on the cost per aggregate under any commit rate; the result is exact at each run |
| An int `sum` outside the safe range is an error | JavaScript cannot hold the exact value |
| Aggregates count against `MAX_SUBSCRIPTIONS` and have their own limit of 16 | Each one can cost a query after any commit |
| An aggregate's `where` uses the Ferrobase filter builder | A TanStack DB expression exists only inside a query; the filter builder is typed by the schema |
| Each plan raises the protocol version (2, then 3) | 2a's rule: a client of the second plan meets a server of the first with `unsupported_protocol` |
| The example gets an `authors` collection | The core `users` row is readable only by its user and has no name (section 9) |

## 15. Open decisions for the owner

1. **Protocol versions.** Two versions (2 for aggregates, 3 for expand), or one version 2 when both plans merge before any client ships. Recommendation: two versions; the cost is one constant, and no release order is assumed.
2. **Reconnect of a `sub` with `expand`.** A snapshot (this spec), or a delta for the root and a snapshot of the nodes (one more statement on the server, and the root's link values read in the delta's transaction). Recommendation: the snapshot in 2b; measure on the owner's app, then decide.
3. **Real `sum` and `avg`.** Allow them with SQLite's float result (this spec), or refuse a real field for `sum` and `avg`. Recommendation: allow; document the last-bit difference.
4. **The example's schema.** Add the `authors` collection and the `notes.author` field (this spec), or test expand only in Rust and vitest fixtures. Recommendation: add them; the browser test of a live author name is the owner's acceptance case.
5. **`createFerrobaseCollection`.** A new function that makes and registers the collection (this spec), or a `connection.register(collection)` call that the app makes after `createCollection`. Recommendation: the new function; it cannot be forgotten.

## 16. Known limits

- A row of a target collection can be absent for a moment when a covered load loses its cover because the covering node let the row go (a parent left, a link changed): the promoted load's subscription loads it again, and until its snapshot a `left` join shows null and an include shows no child (section 7.4, "the promotion gap"), as 2a's known limit.
- A `sub` with `expand` sends a full snapshot after each reconnect.
- An aggregate lags its commits by at most `AGGREGATE_INTERVAL` plus the time of its query; its frames are not paired with `commit` frames.
- Real sums can differ in the last bits from a client's sum.
- Each query of an aggregate (the snapshot and each run after a commit) reads all rows that the user may read in the collection, with no row limit; a large collection makes each run slow.
- An aggregate reads every row that the user may read in the collection, for each run (the snapshot and each re-run), with no row limit. Many live aggregates over a large collection use much reader time; the permits (`AGGREGATE_QUERY_PERMITS`) bound only how many run at once.
- SQLite raises "integer overflow" when a running total leaves i64, and the running total depends on the scan order. The error names the first `sum` or `avg` of an int field of the request, which can be another measure than the one that overflowed (section 8.4).
- A commit that the user cannot see (it changes only rows that the user may not read) still makes the user's aggregate of that collection run again. No frame goes out when its groups do not change, but the run takes time and a permit, so a user who measures the timing of the server can learn that some commit touched the collection, never its content.
- The client types cannot tell a `real` field from an `int` field, or a `date` field from an `int` field. A `real` group field and a `sum` or `avg` of a `date` field pass the types and the server refuses them with `invalid_aggregate`.
- The count can lag a list: the list shows a commit at once, the aggregate after the next run (at most 250 ms and the time of the query later). The two are not compared in one render.
- The server keeps, for each live aggregate, the keys of its groups and a 16-byte fingerprint of each group's values. The keys are bounded by the 1 MiB of the answer that carried them, so a connection keeps at most 16 MiB of keys (16 aggregates). An `aggChange` carries the values of the changed groups from the re-run's result, which the same cap bounds.
- A back-relation from a core collection into a package collection, and any expand across packages, is not possible.
- A back-relation expand needs an index on the child's relation field, and the schema must declare it: the server refuses the path with `invalid_expand` otherwise. An automatic index for relation fields is a later decision.
- An `inner` join whose target becomes the active side loads the whole target through a plain subscription (fact X1); read expanded rows with a `left` join or an include.
- A join over more than 100 keys that no expansion covers fails (2a), with `unsupported_expression`; the message tells the developer to add the relation to `fetchRelations` or `alwaysFetchRelations`.
- A covered load keeps its covering subscription alive: when the query that made the expansion ends while a join still borrows its rows, the server subscription stays (and follows the server) until the last covered load ends. This holds also for a load that became a loan by demotion: when the list with `fetchRelations` unmounts while another query still borrows from it (for example the page's own-author query), the list's server subscription and its rows stay until that query unmounts.
- An optimistic write runs before the server's expansion: a local insert or update that points a row to a related row that no expansion of the page holds yet (the first note of an author on that page) makes the join or include load it through a subscription of its own (found by the example's browser test). When the server's commit brings the row through the expansion, that subscription is demoted to a loan and ends (`unsub`, section 7.4). What stays of the cost: one subscription for the time between the optimistic write and the server's commit (two frames on the wire), and none when no expansion ever holds the row.
- Two subscriptions with `expand` of one collection on one connection: the root frames of the first go out before those of the second. A join of the second whose row the first's node holds as a member is covered (section 7.4); a join of a back-relation whose parent comes first through the other subscription is not, and opens a subscription of its own, which is demoted when the node covers it.
- **The follow of an expansion runs its queries inside the commit step of the connection** (part 1b's design; accepted for this part). While they run, the connection reads no frame and takes no commit; its commits wait in its channel. The common cases cost no query: a change of a held target row, a new child, or an update after a capped parent's last member is decided in memory, and a delete there costs one count query (`LIMIT 1` through the index). The worst case is up to 97 sequential queries for each subscription for each commit (48 nodes), each with a permit of the 4 feed permits shared by all connections. A connection that falls 1024 commits behind is closed with `fell_behind` (1013), and its client takes full snapshots after the reconnect. Moving the follow out of the commit step is a later decision for the owner.
- **Memory.** The server keeps, for each member of an expansion, its id, a fingerprint, its link values and its parent. An estimate from the data structures, not measured: about 300 to 400 bytes for each member, so about 35 MB for one connection at `MAX_CONNECTION_ROWS` (100 000 rows of a connection, root and nodes together). Ids have no length bound of their own (only the frame size of the write that made them), so long ids make it more.
- In a collection with field read rules, the fingerprint of a row leaves out `_version` (part 1b). A write that changes no field that the user may read sends no frame, so the client's `_version` of that row can stay old. A node row follows the same rule.
- The root of an expanded snapshot is read whole before its bytes are counted, as a plain snapshot is read.
- A plain snapshot (a `sub` with no `expand`) has its row cap (10 000) and no byte cap; only an expanded snapshot has `MAX_EXPANDED_BYTES`.
- The client types cannot see the index rule (a back-relation over a field with no index passes the types and the server refuses it) or an ambiguous `_via_` name (the server refuses it with `invalid_expand`).

## 17. Changes made during the build (2b-1)

The build of plan 2b-1 (aggregates) changed these points of the design. Each one is already in the section that it concerns.

- **Re-runs are futures of their own, not inline and not pending queries.** The design had the connection run a dirty aggregate inline in its task loop, as part 1b runs feed queries. A run scans every readable row. While it waited for its permit and ran, the connection read no frame, answered no `ping` and took no commit. Task 4 made a re-run a third kind of pending query: the connection answered pings but queued its commits and client frames. The final review of 2b-1 changed that ruling: the heavy aggregates of one user could hold the 4 aggregate permits, and a cheap re-run of another user waiting behind them kept that user's `change` frames, `writeResult`s and `sub` answers queued until its queue overflowed (`fell_behind`). A re-run is now a future of the loop of its own, at most one for each connection, that never makes the connection busy; its answer is a send of its own between two turns of the loop; an `unsub` drops it at once; a number for each live aggregate keeps a late answer from a later aggregate of the same id; dirty clears only when no relevant commit handled meanwhile is above the query's number (section 8.5).
- **Re-runs have their own permits.** `AGGREGATE_QUERY_PERMITS` (4) is a semaphore of its own. A re-run first used the permits of the feed queries (`FEED_QUERY_PERMITS`). A connection waits for the feed query of a dependent subscription in the step of a commit, and the scans of the aggregates of other connections could hold it there. The first answer of an `agg` uses the permits of `sub` (`SUB_QUERY_PERMITS`), as a `sub` does. Each kind has its own semaphore.
- **`key` is refused as a group field.** A row of an aggregate has a `key` property of its own (the collection's key), and a group field of that name would overwrite it, so the store and the client's held map would disagree. The server refuses it with `invalid_aggregate`, the client types leave it out of `GroupField`, and `ferrobaseAggregate` throws for it, and for a measure named `key`, before it sends anything. A field named `key` can still be filtered and measured. A schema file cannot declare such a field for the server (a SQLite keyword), but the client's `defineSchema` accepts it.
- **Recovery after a live error.** An error for a live aggregate goes to `health.failureReason`, the groups stay, and the aggregate is not asked for again by itself. The app recovers with `await collection.cleanup()` and then `collection.preload()` (a new `agg` and a new snapshot; `health.failureReason` clears). This is tested and documented (section 8.8).
- **A store failure asks for a fresh snapshot.** When the local store does not take a frame after the first ready, the client ends the aggregate (`unsub`) and sends `agg` again, so the server's next `aggChange` cannot build on groups that the store never took. The error is reported once (`handler_failed`). A second failure in a row stops the aggregate with the error in `health.failureReason`. A first snapshot that does not fit the request fails the collection and also ends the aggregate on the server.
- **After `close()`.** `aggregate` and `subscribe` on a closed connection fail at once with `offline`, and send nothing.
- **Facts that changed (section 13, facts of Task 1).** SQLite's `SUM` of reals is not a plain sum (it compensates), so a test cannot compare a real `sum` or `avg` exactly: the tests compare these two with a relative tolerance of 1e-9 and every other measure exactly. TanStack DB does not push a `groupBy` or an aggregate down to the collection (fact A-a), so a client-side count of an on-demand collection counts only the loaded rows. A collection with no `onInsert`, `onUpdate` and `onDelete` throws the classes `MissingInsertHandlerError`, `MissingUpdateHandlerError` and `MissingDeleteHandlerError`. `MIN` and `MAX` of text need `COLLATE BINARY`. `MIN` of a bool is the integer 0 or 1, sent as a bool. SQLite's int `SUM` raises "integer overflow", and the server checks the sum against `MAX_INT` as well. `reportError` throws before the first ready, so a refusal of the first `agg` calls `fail`.
- **Keepalive.** The server's own ping goes out only at a turn of the loop where no commit, frame or answer is ready (its branch comes after the commits in the biased select). Under a constant stream of commits no server ping goes out. The client's `ping` is answered at once all the time (section 8.5).
- **"Never wait for a time" has one exception.** A test may wait a fixed time to show that a frame does NOT come. Such a wait can only miss a defect, never fail a correct server.
- **The cost of a run.** The design said a query reads at most 1001 rows. That is false: `GROUP BY` scans every readable row, and `MAX_GROUPS` bounds the groups that come back. Section 8.6 and "Known limits" say so.
- **Overflow and int `avg`.** An int `avg` whose `SUM` leaves i64 is refused with `aggregate_overflow`, as a `sum` is. An int `avg` with an exact sum between 2^53 and i64::MAX is sent (rounded once). The overflow error names the first `sum` or `avg` of an int field (section 8.4).
- **Aggregate memory is bounded by bytes.** The final review found that the server kept every group's values (a `max` of a long text for each row could hold megabytes for each group) and that an `aggSnapshot` had no size bound. The server now keeps a 128-bit fingerprint of each group's values, and an answer over `MAX_AGGREGATE_BYTES` (1 MiB) is refused, or ends a live aggregate, with `too_many_groups` (sections 8.3, 8.6, 10).
- **Zero signs.** `min` and `max` of a real send `0.0`, never `-0.0`.
- **Tests.** The property tests of the project assert their coverage counters on a fixed seed and the property itself on a random seed. A count of zero on a random seed would fail a run by chance; on a fixed seed it is a defect of the strategy. The browser test of the example deletes its notes at the end, because another spec counts the first snapshots of a page (section 9).

## 18. Changes made during the build (2b-2)

The build of plan 2b-2 (expand) changed these points of the design. Each one is also in the section that it concerns.

- **The types of a path are not recursive (fact X6).** The recursive form of section 7.6 (a path type with a depth counter) fails with TS2589 on the 10-collection example. `ExpandPath<C>` is built from a graph of the schema (`Graph<S>`, once for each schema), then one alias for each depth (`Depth1`, `Depth2`, `Depth3`). A back segment tests `[Target] extends [never]` first, because a field that is not a relation has the target `never`. The back links of a schema are collected once (`BackLinks<S>`). Depth 3 is the limit of the type because it is written out.
- **A back-relation needs an index on its field (fact X7).** The DDL makes no index for a relation field, and a back node reads the child table by that field on every snapshot and every follow. So a back-relation over a field that is the first column of no index of the child collection is refused with `invalid_expand` ("declare an index on the field ..."). A unique index and an index of more columns count. An automatic index for relation fields is a later decision for the owner.
- **An `inner` join has no special case (fact X1).** When the target of an `inner` join is its active side, core loads every row of the target, which no node covers. The adapter sends it as a plain subscription (capped at `MAX_SNAPSHOT_ROWS`). The documents tell apps to read expanded rows with a `left` join or an include.
- **Faults of the server are errors, not silent fallbacks.** A forward field that is not a link field of its parent level, a key that a parent member names and that the node does not count, and a plan whose node comes before its parent are `QueryError::Internal` (code `storage`): the connection closes. The first build skipped or defaulted in these cases.
- **The hold of a target starts with the load.** The client takes the hold of each node's target when the load makes its expansion, not when the node's first rows arrive (section 7.2), and ends it at the release. The effect is the same.
- **Frame order across subscriptions (found by the browser test of Task 10).** The first build ordered the frames of a commit for each subscription only: node frames, then the subscription's own frames. On the example's page a plain window of the notes (the "First five" list, and its repair loads) sat beside the list with `expand`. A new note came first through the window's frames, the list's `left` join asked for its author at once, and the node did not hold the author yet: the client opened a `sub` of `notes/authors` for each new author. The server now sends, for one commit, the node frames of every subscription with `expand`, then the own frames of those subscriptions, then the frames of the subscriptions without `expand` (section 6.5). Test: `crates/ferrobase-sync/tests/expand.rs`, `a_subscription_with_expand_sends_the_frames_of_a_commit_before_the_plain_subscriptions_of_the_connection`. Two subscriptions with `expand` of one collection, and optimistic writes, keep a cost (section 16).
- **`_version` of a row with field read rules.** The expand property test (500 cases, Task 6) found no defect of the server. It found one fault of its own model: in a collection with field read rules the fingerprint of a row leaves out `_version` (part 1b), so a write that changes no readable field sends no frame, and the client's `_version` stays old. This is part 1b's design; section 16 lists it.
- **Covers after the final review (client).** A collection that a hot reload replaced covers no load, and its covered loads are promoted to subscriptions into its own store. A refresh of the covering subscription makes its nodes wait (not live, loans kept) instead of promoting every loan for good. A promotion that failed borrows again when a live node covers the load again, and its error leaves the health. A forward load is also covered by the members of a live node. A plain subscription that a node now covers is demoted to a loan (section 7.4); this ends the extra subscription of a join after an optimistic write.
- **The example (section 9).** The list reads `fetchRelations('author')`, not `alwaysFetchRelations`, so that the other loads of the notes stay plain subscriptions. A "Sign"/"Unsign" button changes a note's author, so that the browser test can change a link. The test asserts the frames on the page of a user who only reads (see the optimistic-write limit in section 16).
- **A byte cap for an expanded snapshot.** The design had no byte bound for the answer of a `sub` with `expand`. The server builds the answer in memory and sends it as one frame, so the rows of the root and of every node, as JSON, are now at most `MAX_EXPANDED_BYTES` (16 MiB); a larger answer is refused with `too_many_rows`. Task 3 first chose 64 MiB; the build lowered it to 16 MiB, because 64 MiB for each answer is too much for each connection. A large expansion must use a `limit` or fewer paths. A plain snapshot has its row cap (10 000) and no byte cap.
- **A byte limit for a path.** A path of more than `MAX_EXPAND_PATH_BYTES` (256) bytes is `invalid_expand` before it is parsed, with a constant message: the messages of the other refusals name the path, and must not echo a large input.
- **A plan only from the schema; a bounded children query.** Only `Schema::expand_plan` makes an `ExpandPlan` (its nodes are private; a `compile_fail` doc test proves that code outside the crate cannot build one), so a plan always passed the checks of section 6.2; the data layer still checks each plan against its root, and each back field (also of `query_children`) for an index. `query_children`, the children query of the live feed, has the bounds of a node of a snapshot for each call: more than `MAX_SNAPSHOT_ROWS` kept rows is `too_many_rows`, and so is more than `MAX_EXPANDED_BYTES` of kept rows as JSON. (Part B removed `query_children`: the spec of key subscriptions, section 13.)
- **The live expansion (section 6.5), as built.** A back node reads a parent again with the children query when the parent is capped and a changed child touched it (its member parent, or the parent that the commit's old or new row names), except when the child stays a readable member of the same capped parent: that is an update in memory, as the first children by id stay the same. A parent that is not capped is read again when the changes of the commit would take it past the cap (the design said "holds the cap's number of members"; the result is the same, with fewer queries). A child whose old row does not convert and that is no member reads every capped parent again. A new readable child of a capped parent whose id sorts after the parent's last member changes nothing (it is not among the first children by id, and the parent stays capped): it reads no parent again. After the final review, the same holds for an update of a child that is no member, after the last member, in a collection that is not dependent, when its old row is known, its parent is the same before and after, and its readability did not change; a delete of a child there that the user could not read changes nothing either (it never counted: no query); and a delete of a readable child there runs one count query (`Database::has_child_after`: `SELECT 1 ... WHERE (<read rule>) AND r."<f>" = ? AND r."id" COLLATE BINARY > ? LIMIT 1`, an index search on the link field) that clears the mark when no readable child after the last member is left. `FeedCounts::expand_count_queries` counts these. Before, each such change read the parent again (up to 1001 rows) inline in the commit step, for each subscription. A capped parent that leaves the parent level loses its mark with no `cap` frame (as section 6.5 says); a client drops the mark when the parent row leaves its holder. The rows of an expansion count against `MAX_CONNECTION_ROWS` as they change: a subscription whose growth takes the connection past it ends with `too_many_rows`, and the root of a subscription with `expand` holds at most `MAX_SNAPSHOT_ROWS` rows. `FeedCounts::expand_queries` counts the queries of live expansions.
- **Filing on the client, as built (Task 8).** Each upsert frame is one store transaction in its collection, as in 2a: the server sends the frames of a commit deepest node first and the root last, so a new parent row reaches its store after the rows that it points to. A held row never leaves a store and comes back within one server answer (a review ruling after Task 8): the deletes of a live commit (of the nodes, and of the root of a subscription with `expand`) wait for the commit's `commit` frame, and are then applied for each collection in one transaction, the root's collection first, so a parent row never points to a related row that has left; a snapshot is applied as upserts for each collection (targets first) and then releases for each collection (root first), section 7.2. The connection calls a new handler `onCommit(seq)` at each `commit` frame after the subscription's answer on the socket; a throw there clears the subscription's number, as a row handler's does. A row that several holders hold (an own subset and nodes of any subscription) is one row in the store: the first holder inserts it, every later frame updates it, the last frame wins, and it leaves with its last holder. A frame that a store refuses (any collection) leaves the holder tables as the stores are; the subscription then asks for a fresh snapshot (an `unsub` and a new `sub`), applied as a diff; a second refusal before that snapshot applies ends it, with `handler_failed` in the root collection's `health.failureReason`, and its rows stay until the demand ends. An error that ends a subscription with `expand` after its first snapshot keeps its node rows until the demand ends, as 2a keeps the root rows. An explicit `cleanup()` of a target collection drops the rows that nodes filed into it; each subscription with such a node asks for a fresh snapshot, which files them again. A node is `live` only after the newest snapshot of its subscription applied and while it has no failure and asks for no fresh snapshot. Client codes: `unregistered_collection` (a path through a collection that is not registered) and `invalid_expand` also from the client (a segment that the registered definitions cannot follow). A `change` with a `path` or a `cap` whose path is not a node of the subscription is reported as `invalid_message` and not applied. A snapshot with an `expanded` entry whose path is not a node is not applied either: the connection sends `unsub`; before the first snapshot the load fails with `invalid_message`; after it, the connection asks for a fresh snapshot once (a second such snapshot before a good one ends the subscription with `invalid_message`), so that no load waits for ever. The collection's own subscriptions carry an empty path list, so that a load of one of them that runs inside a view's `subscribeChanges` never takes the view's paths. A view's `id` is enumerable, so that two views of other paths never hash the same in TanStack DB (`registerOpaqueHash` is internal to `@tanstack/db-ivm`; `@tanstack/db` does not export it). The registry, the expansion and the holder table are internal: `index.ts` does not export them. A second `createFerrobaseCollection` of one address on one connection replaces the first (section 7.1; a review ruling after Task 8: the first build threw `duplicate_collection`, which made a module hot reload crash the app).
- **Covered loads, as built (Task 9).** `coverOf(options)` (in `client/src/expand.ts`) takes the first conjunct of a top `and` (or the whole `where`) that is `inArray(field, literals)` or `eq(field, literal)` (either operand order); a load with a `limit`, an `offset` other than 0, or a cursor has none (an `orderBy` alone is allowed; core's lazy loads carry `cursor: false`). `coveringNode(cover, nodes)` takes the first node that covers it: the node is live, the cover has at least one value, and every value is a string that is a key of a forward node (on `id`) or a parent that is not capped of a back node (on its link field). Never covered: a load of a collection that `ferrobaseCollection` made (not registered), a load whose own expand list is not empty (a view or `alwaysFetchRelations` of the target: its rows need their own expansion), an empty value list, a value that is not a string, a load whose node is not live (before its first snapshot, while it asks for a fresh snapshot, after an error). The registry lends: `Registry.track(node, onTargetCleanup, lend)`, `Registry.borrow(node, borrower)` (one reference on the node's subset; its result gives the reference back, once) and `Registry.checkCovers(nodes)`; the covered loads of a collection are a `CoveredLoads` (`client/src/cover.ts`). The mirror changes BEFORE the store write of a root upsert, of a node upsert, and of a snapshot (with the nodes marked live), because a join or an include asks for a new key inside that write (fact X5); so a new parent whose related rows came in the same commit is covered (measured: 50 notes with a `left` join of `author` and an include of `comments_via_note`: 1 `sub` with expand, 3 without; a new note with a new author: 0 more with expand, 2 more without). After each frame (also a `commit`, an `error`, a refresh and the end) the subscription checks its loans; a loan that lost its cover moves to another live node that covers it, or is promoted: the adapter starts the load as an uncovered load (`translateLoad`, its own `sub`) and keeps its reference on the old subset until the new subset's answer settles, so rows that the old subset still holds (after an `error`, a refresh) never leave before the new snapshot. A row that the covering node itself let go (a parent left, a link changed: the node deletes the row at the `commit` frame) is absent from the store until the promoted snapshot applies: a `left` join shows null and an include shows no child for that moment. A promotion that fails (the server refuses the `sub`, or `translateLoad` refuses more than 100 values) puts the error in the target collection's `health.failureReason`; the load keeps its old reference (stale rows, as 2a keeps a failed subscription's rows) until it is unloaded, which clears the error. The covering subset does not end while a loan holds it (its `sub` stays after its own demand ended, as a window stays for its tie loads). A cleanup of the target gives every reference back with no promotion. A covered load that core unloads gives its reference back once; a second unload does nothing. A refetch load is covered like any other load (the node's rows are live), with its own reference. An uncovered `inArray` of more than 100 values still fails with `unsupported_expression`; the message tells the developer to add the relation to `fetchRelations` or `alwaysFetchRelations` of the parent collection, so that an expansion covers the load.
