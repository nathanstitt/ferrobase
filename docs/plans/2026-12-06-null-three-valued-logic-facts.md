# Null: three-valued logic: the facts of Task 1

This file gives the answers to section 10 of `docs/specs/2026-12-04-null-three-valued-logic-design.md`. Task 1 of `docs/plans/2026-12-06-null-three-valued-logic.md` found them on the branch `null-logic`, before any change of behavior. Tasks 2, 6 and 9 read this file.

Two tests keep the facts true:

- `client/tests/null-facts.test.ts` pins the facts about TanStack DB 1.0.0-rc.1.6 (items 5 and the decisions D1 and D8).
- `client/tests/ordered.test.ts` (`paging over a sort field with nulls ...`) and `crates/ferrobase-data/tests/order.rs` (`windows_over_a_sort_field_with_nulls_are_prefixes_of_the_order`) are the paging guards of item 6.

## 1. Places that put a condition into SQL

Confirmed. Each place and how it reads the result:

| Place | File | How it uses the condition |
|---|---|---|
| `Collection::query_sql` | `crates/ferrobase-data/src/schema.rs` | The filter goes into the `WHERE` (through `Database::condition`). Each read rule of a masked field goes into `(CASE WHEN <rule> THEN <column> ELSE NULL END) AS "__m_<field>"`. |
| `Expr::operand_sql` | `crates/ferrobase-data/src/expr.rs` | The same `CASE WHEN <rule> THEN <column> ELSE NULL END` for a `Masked` operand. |
| `Database::condition` | `crates/ferrobase-data/src/database.rs` | `(<read rule>) AND (<filter>)`. No read rule gives `(0)`. |
| `select_statement` | `database.rs` | `WHERE <condition>`. |
| `end_value_statement` | `database.rs` | `WHERE <condition>`. |
| The id-chunk statement (`query_ids`) | `database.rs` | `(<condition>) AND r."id" IN (...)` in a `WHERE`. |
| The `ROW_NUMBER` statement of an expansion | `database.rs` | `WHERE (<condition>) AND r."<field>" IN (...)`, inside the derived table. |
| The key read | `database.rs` | `(<condition>) AND (r."<field>" IN (SELECT value FROM json_each(?)))` in a `WHERE`. |
| `CheckedAggregate::statement` | `crates/ferrobase-data/src/aggregate.rs` | `SELECT ... FROM <source> WHERE <condition>`. |
| `delta_statement` | `database.rs` | `(<condition>) AS "__visible"` in the select list. `changed_rows` reads it with `visible.unwrap_or(0) == 0`. Thus `NULL` is "not visible" today. |
| `rule_passes` | `database.rs` | `SELECT <condition>`. `Some(1)` is allowed, `Some(0)` is denied, and each other value (`NULL` too) is a `storage` error today (decision D9 changes this). A `Pure` rule uses `Expr::eval`. |
| `tree_sql` | `crates/ferrobase-data/src/rule_sql.rs` | `AND`, `OR` and `NOT` over the parts of a rule tree. |
| `exists_sql` | `rule_sql.rs` | The pairs, joined by `AND`, in the `WHERE` of the `EXISTS` subquery. |

The in-memory evaluator `Expr::eval` has these users: `rule_passes` (a `Pure` rule), `check_field_writes`, `Collection::statically_hidden`, `Collection::visible_fields` and `Collection::project` (the read rule of each field, `schema.rs`; all in `ferrobase-data`), and `event_for` / `event_with` (`crates/ferrobase-sync/src/matching.rs`) for the read rule and the filter of a live subscription.

## 2. Places that negate a condition outside the engine

Confirmed.

- In SQL: none. `NOT` is only in `Expr::condition_sql` (`Ne`, `Not`, `expr.rs`) and in `tree_sql` (`Not`, `rule_sql.rs`).
- In Rust:
  - `check_field_writes` (`database.rs`): `!rule.eval(judged, user)`.
  - `Collection::statically_hidden` (`schema.rs`): `!rule.eval(&Row::new(), user)`.
  - `changed_rows` (`database.rs`): `visible.unwrap_or(0) == 0` (see item 1).
  - `Expr::eval_condition` (`expr.rs`) negates for `Expr::Not`. This is inside the engine.
- Each place outside the engine negates the `bool` of `eval`. `eval` gives `true` only for "true", so each negation is "not true".
- `event_with` (`crates/ferrobase-sync/src/matching.rs`) compares "visible before" with "visible after". Both are `bool` from `eval`.

## 3. Callers of `equal_sql`, `compare` and `equal`

Confirmed.

| Function | Caller | What it needs |
|---|---|---|
| `equal_sql` (`expr.rs`) | `Expr::condition_sql` (`expr.rs`, `Eq`, `Ne`, `In`) | The engine. Tasks 4 and 5 change it. |
| `equal_sql` | `pair_sql` (`rule_sql.rs`), a pair of `_on` | "Null equals null" (decision D2). Task 5 gives the pair its own `pair_equal_sql`. |
| `compare` (`expr.rs`) | `compare_term` and `compare_rows` (`crates/ferrobase-data/src/order.rs`) | A sort. `compare_term` handles null before it calls `compare`, and `compare_rows` calls it only for `id`, which is never null. It needs nothing from `equal`. |
| `compare` | `Expr::eval_condition` (`expr.rs`) | The engine. |
| `equal` (private) | `Expr::eval_condition` (`expr.rs`) only | The engine. |

## 4. Rules of the repository

Confirmed. A new search found the rules in these files:

- `crates/ferrobase/core/schema.compiled.json` (the compiled core schema; `crates/ferrobase/core/schema.ts` exports `coreSchema`)
- `example/packages/notes/schema.ts`
- `client/tests/fixtures/rules/schema.ts`, `kinds/schema.ts`, `expand/schema.ts`, `keyprop/schema.ts`
- `crates/ferrobase-sync/src/test_support.rs` (`PROJECTS_SCHEMA`, the `notes` `SCHEMA`, `CORE_SCHEMA`)
- `crates/ferrobase-build/tests/fixture/packages/notes/schema.ts`, `fixture-env/packages/notes/schema.ts`, `fixture-routes/packages/notes/schema.ts` (the last two are the same file)

No rule uses `ne`, `not` or a field against a field. One rule uses `inList` (`tickets.read`), with no `not`. Each pair of `_exists` compares a required field with a field of the row that is required, or with a user value, which is never null.

"Before" is the result today for a row where the field is null. "After" is the result with three-valued logic, at the top of the rule ("true" or "not true"). The field `—` means that no field of the rule can be null.

| Rule | File | Field that can be null | Before | After |
|---|---|---|---|---|
| `users.read`: `eq(id, user.id)` | core | — | no change | no change |
| `authors.read`: `and()` | `example/packages/notes` | — | true | true |
| `authors.create`, `update`, `delete`: `eq(author.user, user.id)` | `example/packages/notes` | — (`user` is required) | no change | no change |
| `notes.read`: `or(eq(note.private, false), eq(note.owner, user.id))` | `example/packages/notes` | — | no change | no change |
| `notes.create`, `update`: `eq(note.owner, user.id)` | `example/packages/notes` | — | no change | no change |
| `notes.delete`: `or(eq(note.owner, user.id), eq(user.role, 'admin'))` | `example/packages/notes` | — | no change | no change |
| `projects`: `and()` read; `isAdmin` write | `client/tests/fixtures/rules` | — | no change | no change |
| `members.read`: `or(eq(m.user, user.id), isAdmin())`; `isAdmin` write | `client/tests/fixtures/rules` | — | no change | no change |
| `tasks.read`: `or(isAdmin(), exists(members, project = task.project, user = user.id))` | `client/tests/fixtures/rules` | — (`project` is required; a pair keeps "null equals null", D2) | no change | no change |
| `reports`: `and()` read; `eq(report.owner, user.id)` create, update; `or(eq(report.owner, user.id), isAdmin())` delete | `client/tests/fixtures/rules` | — | no change | no change |
| `staff`: `and()` row rules; `owner.write: isAdmin`; `salary.read: or(eq(row.owner, user.id), isAdmin())`; `salary.write: isAdmin` | `client/tests/fixtures/rules` | — (`owner` is required) | no change | no change |
| `tickets.read`: `or(eq(ticket.owner, user.id), inList(ticket.state, ['open', 'closed']))` | `client/tests/fixtures/rules` | `state` (an enum with a default, not required) | `state` null: `inList` false; the rule is true only for the owner | `inList` unknown; `or(false, unknown)` is unknown, "not true"; `or(true, unknown)` is true. The same rows. |
| `tickets.create`, `update`, `delete`: `eq(ticket.owner, user.id)` | `client/tests/fixtures/rules` | — | no change | no change |
| `things`: `eq(thing.owner, user.id)` for each operation | `client/tests/fixtures/kinds` | — | no change | no change |
| `cards`: `and()` row rules; `note.read: eq(card.owner, user.id)` | `client/tests/fixtures/kinds` | — | no change | no change |
| `words`: `and()` for each operation | `client/tests/fixtures/kinds` | — | true | true |
| `authors`, `notes`, `comments`: `and()` for each operation | `client/tests/fixtures/expand` | — | true | true |
| `people`, `boards`, `cards`: `or(eq(row.private, false), eq(row.owner, user.id))` read; `eq(row.owner, user.id)` write | `client/tests/fixtures/keyprop` | — | no change | no change |
| `projects`: `{}` read; `_user.role = admin` create, delete | `test_support.rs` (`PROJECTS_SCHEMA`) | — | no change | no change |
| `members.read`: `user = _user.id`; `_user.role = admin` create, delete | `test_support.rs` (`PROJECTS_SCHEMA`) | — | no change | no change |
| `notes`: `_exists members (project = _field project, user = _user.id)` for each operation | `test_support.rs` (`PROJECTS_SCHEMA`) | — (`project` is required) | no change | no change |
| `threads.read`: `_exists threads (thread = _field thread, user = _user.id)` | `test_support.rs` (`PROJECTS_SCHEMA`) | — (`thread` is required) | no change | no change |
| `authors.read`: `_or [private = false, user = _user.id]`; `secret.read: user = _user.id` | `test_support.rs` (notes `SCHEMA`) | — | no change | no change |
| `notes.read`, `comments.read`: `_or [private = false, owner = _user.id]` | `test_support.rs` (notes `SCHEMA`) | — | no change | no change |
| `members.read`: `user = _user.id` | `test_support.rs` (notes `SCHEMA`) | — | no change | no change |
| `labels.read`, `tasks.read`: `_exists members (project = _field project, user = _user.id)` | `test_support.rs` (notes `SCHEMA`) | — (`project` is required) | no change | no change |
| `users.read`: `id = _user.id` | `test_support.rs` (`CORE_SCHEMA`) | — | no change | no change |
| `notes.read`: `or(eq(note.private, false), eq(note.owner, user.id))`; `notes.create`: `eq(note.owner, user.id)` | `crates/ferrobase-build/tests/fixture` | — (`private` has a default, `owner` is required) | no change | no change |
| `notes.read`: `or(eq(note.private, false), eq(note.owner, user.id), eq(note.title, 'MARKER_RULE_LITERAL'))`; `create`, `update`, `delete`: `eq(note.owner, user.id)` | `crates/ferrobase-build/tests/fixture-env`, `fixture-routes` | — (each field is required) | no change | no change |

Result: no rule of the repository changes its result.

## 5. Values of two kinds in TanStack DB

Confirmed with `client/tests/null-facts.test.ts`. The rows are `a` (`t: 'x'`, `u: 'x'`, `n: 1`, `b: true`), `b` (`t: 'y'`, `u: 'z'`, `n: 5`, `b: false`) and `c` (each field `null`).

The tests use `null` for "no value", as the server's rows do: a row from the server holds each field that the user can read, with `null` for no value. A field is absent (`undefined`) in the client's row when the user cannot read it (a field with a read rule), and for a short time when an optimistic update sets it to `undefined`. An optimistic insert gets null for each field that it leaves out (`filledRow` in `client/src/collection.ts`). Each fact of the table below holds on a local collection with no index and on one with `autoIndex: 'eager'` and `defaultIndexType: BasicIndex` (the options of `ferrobaseCollection`).

The nine facts of the plan's table pass as the plan states (D1 and D8 hold), and four more facts too:

| Fact | Rows that TanStack DB keeps |
|---|---|
| `not(eq(t, 'x'))` | `b` |
| `eq(t, null)` | none |
| `not(eq(t, null))` | none |
| `inArray(t, ['x', null])` | `a` |
| D1: `not(inArray(t, ['x', null]))` | `b` |
| D8: `not(inArray(t, []))` | `a`, `b` |
| `not(isNull(t))` | `a`, `b` |
| `or(eq(t, 'x'), isNull(t))` | `a`, `c` |
| `not(and(eq(t, 'x'), eq(n, 1)))` | `b` |
| `eq(t, u)` (both null in `c`) | `a` |
| `not(eq(t, u))` | `b` |
| `not(or(eq(t, 'w'), eq(n, 1)))` | `b` |
| `not(gt(n, 1))` | `a` |

`null` and `undefined` (rows `d` with no field `m`, `e` with `m: null`, `f` with `m: 'v'`; both index modes). `isNull` and `isUndefined` tell the two apart: `isNull(undefined)` is false and `isUndefined(null)` is false. A comparison treats both alike (unknown):

| Condition | Rows that TanStack DB keeps |
|---|---|
| `isNull(m)` | `e` |
| `isUndefined(m)` | `d` |
| `not(isNull(m))` | `d`, `f` |
| `eq(m, 'v')` | `f` |
| `not(eq(m, 'v'))` | none |

The client translates `isNull` and `isUndefined` both to "is null" for the server. On the server a field is never left out, and a field that the user cannot read is null. So a field that the client's row does not hold differs. The main case is a hidden field: for `isNull(f)` the server sends a row where `f` is hidden, and the live query does not show it. For `not(isNull(f))`, the server does not send that row, but TanStack DB keeps it. `or(isNull(f), isUndefined(f))` gives the same rows on both sides (`isNull on a field that the user cannot read ...` in `client/tests/rules.test.ts`; README, "Known limits").

Values of two kinds (decision D11):

"The server keeps" is the result of the server with three-valued logic (after Task 5). Today the two-valued server also keeps `c` for `not(eq(t, 5))` and `not(gt(t, 5))`.

| Condition | TanStack DB keeps | The server keeps | Same? |
|---|---|---|---|
| `eq(t, 5)` | none | none | yes |
| `not(eq(t, 5))` | `a`, `b` | `a`, `b` | yes |
| `gt(t, 5)` | none | none | yes |
| `lt(t, 5)` | none | none | yes |
| `not(gt(t, 5))` | `a`, `b` | `a`, `b` | yes |
| `eq(b, 1)` | none | `a` | no |

One difference is a known limit: the server compares a boolean with the numbers 0 and 1 (`true` equals `1`); TanStack DB compares with `===`, so `eq(b, 1)` keeps no row. Task 9 writes it in the README. This part does not change it.

Correction (Task 7, `client/tests/null-fold.test.ts`): the table above records D11 too narrowly. TanStack DB differs from the server for three pairs of kinds, not one. TanStack DB orders two kinds with JavaScript's `<` and `>`, which convert (`gt('1', 0)`, `gte('', 0)` and `gt(true, '')` are true), and its `gte` and `lte` are true for two values that JavaScript cannot order (`gte(0, 'a')`). The server gives false for each of these. The pairs are a boolean and a number (`eq(b, 1)`), a boolean and a text, and a number and a text. The README lists all three as known limits. The wider limit is open for the owner.

## 6. Range conditions

Confirmed (decision D15). Two builders make the range of a window's end value:

- `window_range` (`crates/ferrobase-data/src/order.rs`): for `nulls: first`, the null part is `Expr::Eq(field, Value(Null))`; an end value of null with `nulls: last` gives `And([])`.
- `windowRange` (`client/src/collection.ts`): the same shape, with `{ eq: [field, { value: null }] }`.

Both compare with a null literal. With two-valued logic, that is "the field is null", so paging is correct today. With three-valued logic, it is unknown, so each changes to the is-null test (Task 4 and Task 2). TanStack DB's own cursor (`@tanstack/db/src/utils/cursor.ts`) already uses `isNull`.

The guards pass today:

- `order.rs`, `windows_over_a_sort_field_with_nulls_are_prefixes_of_the_order`: 9 rows (3 null, then `a`, `a`, `b`, `c`, `c`, `d`), for `asc` and `desc` with `nulls` first and last. Each window of `Limit(2)`, `Until(end)`, `Limit(4)`, `6`, `8` is a prefix of `Extent::All` with the whole tie at its end; `Limit(10)` holds the 9 rows; with `nulls: first`, `Limit(2)` ends at null and holds exactly the 3 null rows.
- `ordered.test.ts`, `paging over a sort field with nulls ...`: on the real server, for each of the four orders, a live query of `limit(2)` raised by 2 with `setWindow` shows no id two times at each page, and at the end the 9 ids in the order of TanStack DB for a local copy of the same rows.

No defect was found.

## 7. `_user` with `_is_null`

Confirmed (decision D12). `read_user` (`crates/ferrobase-data/src/wire.rs`) reads `{"_user": {key: {...}}}` with `read_operators`, which accepts `_is_null`. The shared vectors `user role is null` (`{"_user":{"role":{"_is_null":true}}}`) and `user is null` (`{"_user":{"id":{"_is_null":true}}}`) in `crates/ferrobase-data/tests/fixtures/wire_vectors.json` pin it. A user value is never null, so `_is_null: true` on it is always false.
