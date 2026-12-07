# Null: three-valued logic for filters and rules

Date: 2026-12-04
Status: built on the branch `null-logic` (protocol 5, `formatVersion` 4). The owner chose three-valued logic on 2026-12-04.
Replaces: the "known limit" of `2026-12-04-sync-2b-keys-and-filter-spelling-design.md`, sections 5.5 and 20.

## 1. Goal

The server gives the same answer as TanStack DB for each `where`, also when a value is null. A subscription then gets exactly the rows that the live query shows.

## 2. The problem today

The server uses two values. TanStack DB (1.0.0-rc.1.6) and SQL use three: true, false and unknown.

| Form, on a row where `f` is null | Server today | TanStack DB |
|---|---|---|
| `not(eq(f, "x"))` | match | no match |
| `inArray(f, ["x", null])` | match | no match |
| `not(inArray(f, ["x", "y"]))` | match | no match |
| `eq(f, null)` | match | no match |
| `eq(f, g)`, `g` also null | match | no match |
| `not(gt(f, 1))` | match | no match |
| `not(and(...))`, `not(or(...))` with an unknown part | match | no match |

The server sends more rows, never fewer. The effects:

- a query with a `limit` can show fewer rows than its limit;
- a live aggregate counts by the server's rule, not by the query's rule;
- the rows that the query does not show count toward `too_many_rows`.

## 3. The rule

### 3.1 Values

A condition is **true**, **false** or **unknown**.

| Condition | Result |
|---|---|
| A comparison (`_eq`, `_neq`, `_gt`, `_gte`, `_lt`, `_lte`) where one operand is null | unknown |
| `_eq` of two values that are not null | as today (values of two kinds are not equal) |
| `_neq` of two values that are not null | the opposite of `_eq` |
| An ordering of two values that are not null | as today (false for two kinds) |
| `_in` on a field that is null | unknown |
| `_in` on a field that is not null | true when the field equals a literal of the list, else false. An empty list is false. |
| `_nin` | `_not` of `_in` |
| `_is_null: true` | true when the operand is null, else false. Never unknown. |
| `_is_null: false` | `_not` of `_is_null: true` |
| `_and` | false when a part is false; else unknown when a part is unknown; else true. `[]` is true. |
| `_or` | true when a part is true; else unknown when a part is unknown; else false. `[]` is false. |
| `_not` | true becomes false, false becomes true, unknown stays unknown |
| `_exists` | true or false, never unknown. The result is that of today. A pair of `_on` is null-safe: a null matches a null, and a null does not match a value. |

### 3.2 Where a result is used

A result is used only as "true" or "not true". Unknown is "not true" in each of these places:

- a filter: the row matches;
- a row rule and a field rule: the user is allowed;
- a field with a read rule (`Masked`): the value is shown;
- an aggregate's filter: the row is counted.

### 3.3 The change never allows more

The claim is about access: row rules, field rules, and each value that is shown.

For each rule, each row and each user: when the new result of the rule is true, the result of today is also true. Proof: the new result is definite only when it does not depend on an unknown part, the two engines agree on each comparison that is not unknown, and `_exists` gives the result of today. Thus an access rule can deny more; it cannot allow more. A field is shown only when its read rule is true, so no value is shown that is hidden today.

A pair of `_on` does not mean the same as `_eq`: it keeps the null-safe comparison of today. Reason: `_exists` is never unknown, so `_not` of it is true when no row matches. If a pair with a null stopped matching, `_not` of `_exists` would allow more. Example: the create rule `not(exists(bookings, ..))` with the pairs `room` and `hour`, and a stored row `{room: A, hour: null}`. A second row `{room: A, hour: null}` is denied today, and it must stay denied.

The claim is not about a filter on a field with a read rule. Such a filter can match more of the rows that the user can already read. Example: the read rule of `secret` is `ne(row.owner, user.id)`, and `owner` is null. Today the rule is true and the field is shown. With three values the rule is unknown, the field is hidden, and the filter `secret: {_is_null: true}` starts to match the row. The row rule already lets the user read that row, and the value stays hidden.

A test proves the claim on random rules (also with `_exists`, and with `_not` over `_exists`), rows and users (section 9).

### 3.4 Null is never a literal

`_is_null` is the only test for null. `null` is refused as a literal in each place:

| Place | Today | New |
|---|---|---|
| `{"_eq": null}` and each other comparison | refused | refused (no change) |
| a list of `_in` or `_nin` | allowed | refused: `a list cannot hold null: use "_is_null"` |
| a pair of `_on` in `_exists` | allowed | refused: `a pair of "_on" cannot hold a null literal: compare with a field of the row or a user value`. A pair has no test for null. It matches a null only when the value of the row's field is null. |
| a tree built in Rust: `Value(Null)` as an operand or in an `In` | `Eq` and `Ne` allowed | refused by `check`; `eval` and `to_sql` give "not true" for it |

Reason: with three values, a null literal can never match. To accept it would hide an error.

## 4. Effects on access rules

Rules use the same engine. These rules change for a row where the field is null:

| Rule | Today | New | Write this to keep today's result |
|---|---|---|---|
| `ne(row.owner, user.id)` | allow | deny | `or(isNull(row.owner), ne(row.owner, user.id))` |
| `not(eq(row.locked, true))` | allow | deny | `or(isNull(row.locked), eq(row.locked, false))` |
| `not(inList(row.state, ["done"]))` | allow | deny | `or(isNull(row.state), not(inList(row.state, ["done"])))` |
| `eq(row.a, row.b)`, both null | allow | deny | `or(eq(row.a, row.b), and(isNull(row.a), isNull(row.b)))` |
| `eq(row.owner, user.id)` | deny | deny | no change |

A field with `required: true` is never null, so a rule on such a field does not change. A field that the user cannot read is null in a filter; thus `_neq` and `_nin` on it stop matching, and `_is_null: true` still matches, as today.

The README gets this table.

## 5. The tree and the engine (`ferrobase-data`)

- `Expr` gets `IsNull(Box<Expr>)`. The operand is a `Field`, a `User` or a `Masked`.
- Reading: `_is_null: true` is `IsNull(Field(f))`; `_is_null: false` is `Not(IsNull(Field(f)))`. `Eq(x, Value(Null))` and `Ne(x, Value(Null))` are no longer the tree of `_is_null`.
- Writing (the canonical form): `IsNull` is `_is_null: true`; `Not(IsNull)` is `_is_null: false`.
- `check` refuses `Value(Null)` in each position (3.4). The error `NullOrdering` becomes one error for each operator.
- `eval`: the inner function gives one of three values. The public `eval` gives `bool`: true only for true. Its signature does not change.
- `to_sql`: a condition is `1`, `0` or `NULL`. The kind of a null operand is `NULL` (today it is the text `'null'`), so a comparison with a null operand is `NULL` without a special case. `AND`, `OR` and `NOT` are SQLite's own. `IsNull` is `(operand IS NULL)`.
- `_exists`: `EXISTS (...)` is `1` or `0`. A pair keeps the null-safe comparison of today (`IS`), so a null matches a null (3.3). A pair does not use the equality of `_eq`.
- Each place outside the engine that puts a condition into SQL uses it as "true" only: a `WHERE`, a `CASE WHEN`, the filter of an aggregate. A place that needs "not true" writes `(condition) IS NOT 1`, never `NOT (condition)`.
- `RuleTree` and `rule_sql.rs`: a condition part is `1`, `0` or `NULL`; an `_exists` part is `1` or `0`. No other type changes.

## 6. The wire form

Only two changes, both refusals (3.4): `null` in a list, and `null` in a pair of `_on`. No key is added. No key changes its spelling.

The meaning changes, so the versions change:

- the protocol version becomes the next number at the time of the build (5 when this lands after Part B, which is 4);
- `formatVersion` of the compiled schema becomes the next number (4).

There is no reader for the old meaning. An old client gets `unsupported_protocol`.

## 7. The client

### 7.1 Filters (`where` of a live query, the filter of an aggregate)

TanStack DB accepts null in a `where`: a variable can be null when the query runs. The client does not refuse it. It folds it.

- A part is **unknown as a constant** when it is a comparison with a null literal (`eq(f, null)`, `gt(f, null)`, `eq(null, null)`), or a comparison of two literals where one is null.
- The wire has no constant for unknown. The writer replaces such a part by a constant that gives the same rows:
  - under an even number of `not` (also zero): false, `{"_or": []}`;
  - under an odd number of `not`: true, `{}`.
- Reason: the filter is used only as "true or not true" (3.2). At an even depth, unknown and false both make the result "not true". At an odd depth, unknown and true both do.
- A value that is `undefined` at run time is a null literal (decided by the owner on 2026-12-06; before, the client refused it with `unsupported_expression`). TanStack DB reads `undefined` as unknown, as null. In a comparison it folds by the rule above; in an `inArray` list it is dropped. An `inArray` whose whole list is `undefined` or null is `_in: []`: TanStack DB reads a list that is not an array as false on a value and unknown on a null field, which is the empty list (D8).
- `inArray(f, [..., null])`: the writer drops each null from the list, at each depth. TanStack DB rc.1.6 removes the nulls of a constant list before it evaluates, so `not(inArray(f, ["x", null]))` keeps a row where `f` is `"y"`.
- A comparison of two literals that are not null folds by the server's rules, as today (`fold.ts`).
- `isNull(f)` and `isUndefined(f)` are `_is_null: true`. `not(isNull(f))` is `_is_null: false`. No change.
- `not(eq(f, null))` is no longer `_is_null: false`. It folds by the rule above and gives no rows, as in TanStack DB.

### 7.2 Rules (`schema.ts`)

A rule is written one time, by the developer. A null literal in a rule is an error. The refusal is made when the schema is compiled (`defineSchema`), not when a builder function is called: the same builder functions make the filter of an aggregate, where a null folds (7.1).

- `eq`, `ne`, `lt`, `lte`, `gt`, `gte` with `null`: `use isNull(x), or not(isNull(x))`;
- `inList` with `null` in the list: the same hint. The type of the list becomes `V[]` (today `(V | null)[]`);
- `exists` with a pair whose value is `null`: `a pair cannot hold a null literal: compare with a field of the row or a user value`.

### 7.3 `holds`

`holds` (`collection.ts`) evaluates a filter on a row for the client's own decisions. It becomes three-valued with the rule of section 3, and gives true only for true.

### 7.4 Ordered subscriptions

The client builds range conditions for a window (`windowRange`, the `from` of a subset). The sort field can be null. Task 1 of the plan must show, with a test on a sort field that holds nulls, that paging gives each row one time and misses none. If a range condition compares with a null, the plan fixes the builder of the range (with `_is_null`), not the engine.

## 8. What does not change

- The order of a sort, and where nulls sort.
- Equality and ordering of values that are not null (the rule for two kinds, integers above 2^53, text by UTF-8 bytes).
- Unique indexes, relations, `onDelete`, write keys.
- The spelling of the wire form.
- Aggregates other than their filter.

## 9. Proof

1. **Agreement with TanStack DB.** The "known limit" test of `client/tests/collection.test.ts` becomes an agreement test: for each form of section 2, and for `isNull`, `not(isNull)`, a field against a field and a nested `not`, the rows of the subscription's snapshot equal the rows that TanStack DB keeps. It runs against the real server.
2. **Three evaluators agree.** A property test on random trees and random rows (with nulls): `eval`, the SQL of `to_sql` run in SQLite, and the client's `holds` give the same "true or not true". The Rust pair is one test; the client reads shared vectors that the Rust test writes.
3. **Never allows more (3.3).** A property test keeps a copy of today's two-valued `eval` as a test helper. For each random rule without a null literal (also with `_exists`, and with `_not` over `_exists`), each row and each user: new true implies old true. Fixed tests: the bookings rule of 3.3 denies the second row; a read rule `not(exists(bans, ..))` with a null pair value denies before and after. A separate test pins the stated behavior of a filter on a field with a read rule: the filter can match more, the value is hidden, and no row outside the read rule appears.
4. **Polarity fold (7.1).** For random trees with null literals, the folded filter and TanStack DB's own evaluation keep the same rows.
5. **Each row of the table in section 4**, as a rule on the real server: the write or the read is denied, and the rewritten rule allows it.
6. **Refusals of 3.4**, in the wire reader, in `check` and in the rule builder, each with its message.
7. **Ordered paging over a sort field with nulls** (7.4).
8. **Live aggregate:** `count` with `not(eq(f, "x"))` over rows with null equals the length of the live query's result.
9. **Fields with a read rule:** `_neq` on a hidden field gives no row; `_is_null: true` gives the row.

## 10. What Task 1 of the plan must find out first

1. Each place that puts a condition's SQL into a statement, and how it reads the result (`WHERE`, `CASE WHEN`, a sum, a `NOT`). Known: `schema.rs` (filter, `Masked`), `rule_sql.rs`, `database.rs` (the read query), `aggregate.rs`, `ferrobase-sync/matching.rs`, the dependent-row and capture code.
2. Each place that negates a condition outside the engine ("the row left the set"). Each must use "not true".
3. Each caller of `equal_sql` and of `compare` or `equal` outside `expr.rs` (`rule_sql.rs`, `order.rs`), and if it needs the old "null equals null" (a sort tie does; a rule does not).
4. Each rule in the repository (the core schema, `example/`, the fixtures) that uses `ne`, `not`, `inList` or a field against a field on a field that can be null, with its result before and after.
5. What TanStack DB rc.1.6 gives for a comparison of values of two kinds (`eq(textField, 5)`, `gt(textField, 5)`) and their `not`. If it differs from the server, record it as a known limit; do not change it in this part.
6. How the range conditions of 7.4 are built today.
7. If `_user: {"id": {"_is_null": ...}}` is accepted today. A value of the user is never null; keep today's answer.

## 11. Decisions made in this spec

Each is the owner's to overturn.

1. Null is refused as a literal in lists and in `_exists` pairs (3.4), not given SQL's meaning. SQL's meaning is "can never match", which hides an error.
2. A filter folds a null literal; a rule refuses it (7.1, 7.2). The same split as for two literals in Part A.
3. Values of two kinds keep today's rule (not equal, and no order). Only null changes.
4. No constant for unknown on the wire; the client folds by the number of `not` above (7.1).
5. This part is built after Part B, on its own branch. The files that the two parts change overlap little (`expr.rs`, `wire.rs`, `fold.ts`, `holds` here; the session, the subscriptions and the collection there).
6. The ruling of Part A, "an ordering of a field with a null literal in a filter folds to false", is replaced by 7.1.
7. A pair of `_on` stays null-safe, so that `_exists` gives the result of today and the claim of 3.3 holds. The owner decided this after the review of the plan, with 3.3, 7.1 (`inArray`) and 7.2 (the time of the refusal).

## 12. Not in this spec

- A change to the sort order of nulls.
- `_like`, `_regex` and the other reserved names.
- An `IS DISTINCT FROM` operator (a null-safe `_neq`). The rewrite of section 4 gives the same result.

## 13. Details fixed during the build

The plan `docs/plans/2026-12-06-null-three-valued-logic.md` fixed these details. Each is the owner's to overturn.

- **D7. A tree built in code with a null literal.** A tree that holds `Value(Null)` and did not go through `check` gets the plain three-valued result: the comparison is unknown. The tree as a whole does not fail closed. Reason: section 3.1 makes a comparison with null unknown, so `eval` and `to_sql` agree with no special case. `check` refuses such a tree first on each path that takes input.
- **D8. `_in` with an empty list on a null field is unknown.** On a field that is not null it is false. Reason: the table of 3.1 puts "the field is null" first, and TanStack DB gives the same result.
- **D9. `rule_passes` reads `NULL` as "denied".** Before, `NULL` from the SQL of a write rule with `_exists` was a `storage` error. Reason: section 3.2 makes unknown "not true", so the write gets `rule_denied`.
- **D13. An operand with no scalar value makes each condition unknown, also `IsNull`.** Such an operand is a `json` value, which `check` refuses. Reason: unknown fails closed under each number of `_not`. Before, the condition was false, and `_not` turned it to true.

Values of two kinds (section 11.3, decision D11 of the plan). The build found that TanStack DB differs from the server for three pairs of kinds, not one: a boolean and a number, a boolean and a text, a number and a text. The owner decided on 2026-12-06: the server keeps its rule, and the client refuses each comparison of two kinds in the `where` of a live query with the code `kind_mismatch` (a field and a literal, two fields, two literals, a field and an item of its `inArray` list). The kinds are text (`text`, `enumOf`, `relation`, `id`), number (`int`, `real`, `date`) and boolean (`bool`); a `json` field and a field that the schema does not have are refused with `unsupported_expression`. `client/tests/null-fold.test.ts` proves that the client refuses each random tree with two kinds, and that TanStack DB keeps the rows of the server for each other tree. The README ("Kinds") has the rule.
