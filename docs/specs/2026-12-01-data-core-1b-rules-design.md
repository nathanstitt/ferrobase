# Data core, part 1b: full rules and validation: design

Date: 2026-12-01
Status: built
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 4 ("Access rules", "Validation"). Builds on part 1a: `docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md`.

## 1. Goal

A rule can read another table (`exists`), the role of the user, and a list of values (`inList`). A field can have its own read rule and write rule. The change feed stays correct for all of them: at every moment, what a client holds for a subscription equals what a new snapshot of that subscription returns.

## 2. Not in part 1b

- `@request` in rules. It has no useful content before auth (part 1c).
- `exists` inside `exists`, and conditions in `exists` other than equalities joined by `and`.
- `exists` in a client's subscription filter. A filter stays a tree of comparisons on the collection's own fields.
- `exists` or other tables in a field rule. A field rule reads only the user and the row.
- Text search operators (`like`, `contains`). They wait for FTS (part 1d).
- A change of a user's role while the user is connected. The session keeps the role that it read at `hello`. Part 1c closes or refreshes sessions.
- Relations and `exists` across packages (sub-project 4). An `exists` target is a collection of the same package or a core collection.

## 3. Rule language

### New forms

| Builder | Compiled tree | Meaning |
|---|---|---|
| `inList(note.state, ['draft', 'done'])` | `{"in": [{"field": "state"}, [{"value": "draft"}, {"value": "done"}]]}` | The field equals one of the literals. An empty list is false. A `null` in the list matches a null field. At most 100 literals. |
| `isNull(note.due)` | `{"eq": [{"field": "due"}, {"value": null}]}` | Sugar for `eq(x, null)`. |
| `user.role` | `{"user": "role"}` | The role of the calling user (section 5). |
| `exists(members, (m) => and(eq(m.project, note.project), eq(m.user, user.id)))` | `{"exists": {"collection": "members", "where": [[{"other": "project"}, {"field": "project"}], [{"other": "user"}, {"user": "id"}]]}}` | At least one row of the other collection satisfies every pair. The compiled name is the short name for a collection of the same schema, and `core/<name>` for a core collection. |

`inList` follows the operator rules of `eq`: any field kind except `json`. `inList` is also valid in a client filter; the client translates TanStack DB's `inArray`. TanStack DB evaluates `inArray(x, [null])` locally as false where the server matches a null field: for such a filter the client shows fewer rows than the server sends, never more.

### `exists`

- The first argument is a collection handle of the same schema file, or of core.
- The condition is one `eq` or an `and` of `eq`s. Each `eq` compares a field of the OTHER collection (`{"other": name}`) with a field of the row, a user value, or a literal. At least one pair must name a field of the other collection on one side; each pair has exactly one `other` side.
- The other collection's own read rule is NOT applied: a rule author states exactly which rows count. This is the same position as a SQL policy.
- `exists` can stand anywhere a condition can: under `and`, `or`, `not`.
- A rule can have at most 4 `exists` nodes.
- `exists` is allowed in the four row rules (read, create, update, delete). It is refused in a field rule and in a client filter.
- A collection whose read rule has an `exists` is a **dependent collection**. The collections that its `exists` nodes name are its **dependencies**.

The builder needs the other collection's handle before `defineSchema` returns. A schema file therefore declares collections as constants first:

```ts
const members = collection({ fields: { project: relation('projects', { required: true, onDelete: 'cascade' }), user: relation('users', { required: true, onDelete: 'cascade' }) }, rules: { read: (m) => eq(m.user, user.id) } })
const notes = collection({
    fields: { project: relation('projects', { required: true, onDelete: 'cascade' }), title: text({ required: true }) },
    rules: { read: (note) => exists(members, (m) => and(eq(m.project, note.project), eq(m.user, user.id))) },
})
export default defineSchema({ projects, members, notes })
```

`exists` records the collection definition object; `defineSchema` resolves it to a name and fails when the object is not one of the schema's collections or a core collection. Core exports its collection definitions from `@ferrobase/client/schema` as `core.users`.

### Evaluation

- **Snapshots:** the rule compiles to SQL. An `exists` becomes `EXISTS (SELECT 1 FROM <other table> o WHERE o.<f> = <row column | bound value> AND ...)`, with the two-valued null rules of part 1a (`IS`, kind guards, `COLLATE BINARY`). The result is 0 or 1, never NULL.
- **Writes:** the server checks a row rule on a candidate row (a row to insert, a merged row, a row to delete). When the rule has no `exists`, it uses the in-memory evaluator, as now. When it has one, it evaluates the rule in SQL inside the write transaction, with the candidate row's values as bound parameters. The check therefore sees the earlier ops of the same batch.
- **Self-reference on update:** in the two update checks (stored row and merged row), an `exists` whose collection is the rule's own collection leaves out the row being updated (`AND o."id" IS NOT <its id>`), so "no other slot has this room and hour" asks about the other rows. The create check needs no exclusion (the row is not stored yet), and the delete check and every read (snapshots, the change feed) count every row, the row itself included.
- **Change feed:** section 6.
- The in-memory evaluator has no `exists`. Code that would evaluate a tree with `exists` in memory does not compile: the two kinds of rule have two types (a `RowRule` that may have `exists`, and a pure `Expr`).

## 4. Field rules

```ts
collection({
    fields: { salary: int() },
    fieldRules: {
        salary: { read: (row) => or(eq(row.id, user.id), eq(user.role, 'admin')), write: () => eq(user.role, 'admin') },
    },
    rules: { ... },
})
```

- Field rules are written at the collection level, in `fieldRules`, so that the rule's `row` has the types of the collection's fields. In the compiled schema each rule is on its field.

- A field rule is a condition on the user and the row. No `exists`. It cannot name a `json` field.
- `id` has no field rules.
- A field rule (read or write) cannot name a field that has a read rule, itself included: such a rule would show or hide its field, or allow or deny a write, by a hidden value, and so leak a predicate on it. A field rule names only `id`, fields without a read rule, and the user's id and role; row rules may name any field. (So "only the owner may change `locked`" needs an `owner` field without a read rule.)
- A field write rule that names a plain field answers a predicate on the stored row: the same position as the row update rule. (Replaced 2026-12-07 for a row that the user cannot read: the JS runtime spec, section 6.6, "No existence oracle", makes such an update `not_found` before any rule step, so no field write rule answers for it.) Rule authors should treat the fields that write rules name as visible to anyone who may update the row.

- A field that a field read rule names decides who can read the protected field, so it needs its own write protection: a field write rule, or an update rule that keeps it. (With `salary.read = owner or admin` and an update rule that lets any user change `owner`, any user can set `owner` to the own id and then read `salary`.) Schema validation cannot decide this in general, so it gives no warning.

### Field read rule

- A user who fails the rule for a row does not get that field: the key is absent from the row in a snapshot and in a change frame.
- The row rules see the real value. Rules are server logic. (A field rule cannot name a field with a read rule: see above.)
- A hook sees the real value.
- A unique index cannot hold a field with a read rule (a field `unique: true`, or an index with `unique: true` that names it): a user who cannot read the field could write a guessed value and learn from `conflict` that some row holds it. A plain index can.
- A client filter never sees a hidden value. For a row where the field is hidden, the filter evaluates the field as null, in SQL and in memory. When the field's read rule names no field of the row and is false for the user, a filter that names the field is refused with `invalid_expression`.
- The client row type marks a field with a read rule as optional (`field?: T`).
- A change of a row that changes whether a field is visible to a subscriber gives that subscriber an `update` frame, even when no visible value changed.
- A write that changes only fields that a subscriber cannot read gives that subscriber no frame. The server compares the visible rows without `_version`, on the in-memory path and in the fingerprint of a dependent collection. The subscriber's copy then keeps an older `_version` until a later visible change sends the current one. That later `update` carries a `_version` that skipped numbers: the user can tell that the row was written in between, not what changed. A collection with no field read rule keeps the old behaviour: each write of a visible row is an `update`.
- An `update` frame carries the whole visible row. The client replaces its copy, so a key that is absent in the frame is removed.
- The server builds the filter that it runs: each field with a read rule becomes "the field when its rule is true, else null" (a `masked` operand that has no JSON form; a client filter that holds one is refused). There is no server-side sort, so a hidden value cannot change an order. In SQL the masked value is a column of a derived table over the collection's table, so each field's rule is in a query once however often the filter names the field. A query whose SQL would bind more than 20 000 values is refused with `invalid_expression` ("the filter is too large for this collection"), so no legal filter reaches SQLite's limit.

### Field write rule

- The rule is checked when a write changes the field's value. On update: the value in `set` differs from the stored value. On insert: the field is present in the row and its value differs from the value that the server would fill (the default, or null).
- For an update the rule sees the STORED row; for an insert it sees the new row.
- A failed field write rule is `rule_denied`, and the message names the field.
- A client can send back a row that it read: fields with unchanged values pass.
- A user who cannot read a field cannot learn its value through the write rule: the "differs from the stored value" test for a field that the user cannot read is replaced by "the field is present in `set`".
- When the user cannot read the stored row (its read rule is false for the user, `exists` included), every field in `set` that has a write rule is checked, whatever its value. A user can be allowed to update a row that the user cannot read; the comparison would then tell the stored value of a field with no read rule of its own. The read rule runs only when `set` names a field with a write rule. (Replaced 2026-12-07 by the JS runtime spec, section 6.6, "No existence oracle": an update or a delete of a row that the user cannot read is `not_found` before any rule step, so this case no longer reaches the field write rules.)
- A hook's changes are not subject to field write rules.
- "Differs" is `Value` inequality after normalization: an integer for a real field equals the same real; two `json` values compare by value (key order does not count, and two numbers are equal when they denote the same number: `1.50` and `1.5`, `1` and `1.0`), so a row that a JavaScript client read and sends back is unchanged.
- Order of the checks: the row rule (on update: the stored row, then the merged row), then the field write rules in field-name order, then the type check, then the hook. A user who fails the row rule gets its denial, with no field named.

## 5. Roles

- The core `users` table gets a `role` field: `text({ required: true, default: 'member' })`. A core migration adds it.
- `user.role` is valid in a rule. No other user value is.
- The server reads the user's row at `hello` and keeps `id` and `role` for the session.
- `--dev-user alice:admin` creates the user with a role, or sets the role of an existing user. `--dev-user alice` (a bare id) creates the user with the default role `member` and never changes the role of an existing user. A role matches `[a-z][a-z0-9_]*` and has at most 32 characters.
- A user can read the own `users` row, with `role`. No client can write `users`.

## 6. Change feed for dependent collections

For a collection whose read rule has no `exists`, nothing changes: the server decides each change in memory.

For a subscription to a dependent collection the server cannot decide in memory, and a change to a dependency can change which rows are visible with no change to the rows themselves.

- The server keeps, for each such subscription, the set of row ids that it has sent, each with a fingerprint of the visible row.
- After a commit that changes the subscribed collection or one of its dependencies, the server computes the subscription's new state and sends the difference: an `insert` for a new id, an `update` for a changed fingerprint, a `delete` for an id that is gone. The frames carry the commit's sequence number and come before its `commit` frame.
- A commit that changes only the subscribed collection is handled by a query of the changed ids only (`id IN (...)`), with the rule and the filter. A commit that changes a dependency is handled by a full query of the subscription.
- The query reads the state of the database at that commit or later. A connection handles its commits one at a time, in order, and its queries run one after the other, so each query reads a state at least as new as the one before: a row never goes back to an older state.
- Each subscription keeps `synced_seq`, and a commit at or below it is skipped for that subscription. After a full query `synced_seq` becomes the sequence number that the query read (the later commits are in its rows). After an id query it becomes the commit being handled only: that query read the later state for its ids alone, so each later commit is still handled for its own ids (a row sent already has the same fingerprint and gives no frame), and a later dependency change still makes its full query.
- The cost of a dependency change is one query for each subscription to a dependent collection. The spec accepts this for part 1b. A limit protects the server: a subscription to a dependent collection holds at most 10 000 rows; a larger result is refused with `error` code `too_many_rows`, and the client must narrow its filter. A connection holds at most 100 subscriptions (`too_many_subscriptions`, section 7). The feed queries of all connections run at most 4 at a time (`FEED_QUERY_PERMITS`), apart from writes, `hello` and the snapshot of a `sub`, so a flood of feed queries makes those connections slower and never makes a write wait for a thread.
- A query that fails with a storage error closes the connection. The client reconnects and takes new snapshots, so a short failure heals. A result that is too large (`too_many_rows`) ends that subscription only.
- The guarantee: when a connection has handled every commit and is idle, each subscription's rows equal a new snapshot. Inside a burst of commits, a client can hold rows from different committed states. It never holds a state that did not exist. It never gets an older state of a row after a newer one. (A row that is deleted and then made again with the same id is a new row. Its `_version` continues above the deleted row's version, which the tombstone keeps (spec 2b, section 11.4), so the client never gets a lower `_version` for the id while the tombstone lives. After the trim removes the tombstone, the version starts at 1 again.) A property test (random rules with `exists`, users, subscriptions and batches of writes) and a stress test (a writer thread that commits without pause while the connections query) check this.

## 7. Compiled schema and wire

- `formatVersion` is 2. The binary reads only 2.
- A compiled field gains optional `read` and `write` rule trees. A compiled rule tree gains `in` and `exists`.
- New error code `too_many_rows` (section 6).
- New error code `too_many_subscriptions`: a connection holds at most 100 live subscriptions; a `sub` beyond them gets an `error` with its id and this code, and nothing else changes for the connection. An `unsub` frees a slot.
- A `where` of a `sub` that does not parse as a filter tree gets an `error` with `invalid_expression` and the sub's id (it was `invalid_message`).
- A row in a snapshot or a change frame can lack keys (hidden fields). Nothing else changes on the wire.
- `Shape` and migrations do not change, except the core migration for `users.role`: rules are not in the database.

## 8. Example

The example gets one role rule, so that an end-to-end test covers `user.role`: an admin can delete any note. The delete rule becomes `or(eq(note.owner, user.id), eq(user.role, 'admin'))`. `e2e/start-server.sh` adds `--dev-user carol:admin`.

## 9. Testing

- **Builder (vitest):** compiled output and type tests for `inList`, `isNull`, `user.role`, `exists`, field rules; refusals (an `exists` to a collection that is not in the schema, `exists` in a field rule, a non-equality in `exists`).
- **Schema (Rust):** each refusal names collection, rule and field.
- **`in`:** the SQL-against-memory differential test gains `in`, with nulls and mixed kinds.
- **`exists` in SQL:** fixed cases for each operand form and for null on either side; a differential test against a simple model in Rust that scans the other table.
- **Writes:** each row rule kind with `exists`; a batch whose first op makes the second op's rule pass; a batch whose first op makes it fail.
- **Feed (the property of section 6):** a protocol-level property test with a model client.
- **Field rules:** snapshot and change projection; each visibility transition; the filter-as-null rule in SQL and in memory (differential); write rule cases; the no-leak case for a hidden field.
- **Client against the real server (vitest):** `user.role` in a delete rule (a member's delete rolls back, an admin's reaches a second connection); a member row that another connection adds or deletes moves rows of an `exists` collection in and out of a live TanStack DB collection; a field read rule (the key is absent, and it moves with a change of owner); a field write rule (write-back, denial that names the field, the no-leak case); `inList` in a rule and `inArray` in a filter.
- **End to end:** the browser suite gains "an admin deletes another user's note".

## 10. Changes made during the build

Each line is a ruling of the build that changed or refined this design. The body above states the result.

- Field rules are written at the collection level (`fieldRules: { salary: { read, write } }`), not inside the field builder: a field is built before its collection, so a rule inside it cannot type its `row`.
- The builder owns the one definition of the core collections (`core.users`); the server's core schema re-uses it, so an `exists` to `core.users` and the server's core cannot drift. One collection definition under two names in one schema is refused.
- An `exists` pair whose two operands have the same known kind (two STRICT columns of one type, or a column and a bound value of that type) is a plain null-safe equality, `(o."f" COLLATE BINARY IS <operand>)`, with no kind guard, so that SQLite uses an index on the other table's column. Other pairs keep the guarded form.
- A storage error in the query of a dependent subscription closes the connection, not only that subscription; the client reconnects and takes new snapshots. `too_many_rows` still ends only the subscription.
- In the two update checks, an `exists` on the rule's own collection leaves out the row being updated. The create check, the delete check and every read count the row.
- A field rule (read or write) cannot name a field that has a read rule, itself included: such a rule leaks a predicate on the hidden value.
- A unique index cannot hold a field that has a read rule: `conflict` on a guessed value would tell that some row holds it.
- A masked filter reads each hidden field once, from a derived table, and a query that would bind more than 20 000 values is refused with `invalid_expression`.
- A write that changes only fields that a subscriber cannot read gives that subscriber no frame; the subscriber's `_version` then skips numbers at the next visible change.
- When the user cannot read the stored row, the update is `not_found` (replaced 2026-12-07, JS runtime spec section 6.6; before, each field write rule of a field in `set` was checked whatever the value); and `json` values compare by value for "the value differs", not by number text.

## 11. Decisions made in this spec

| Decision | Reason |
|---|---|
| `exists` does not apply the other collection's read rule | The rule author decides which rows count; applying a second rule gives a nested dependency that 1b forbids. |
| Dependent subscriptions are recomputed by query | It is correct by construction. Incremental maintenance can replace it later behind the same property test. |
| Rules with `exists` have their own type | The in-memory evaluator cannot be called on them by mistake. |
| A hidden field is null to a filter | The filter then leaks nothing, and a subscription still works for the rows that the user can read in full. |
| Field write rules are checked only on a change of value | A client can write back what it read. |
| The session keeps the role from `hello` | Session refresh belongs to auth. |
