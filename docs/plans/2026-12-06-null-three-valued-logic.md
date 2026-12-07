# Null: Three-Valued Logic for Filters and Rules Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A condition of a filter or a rule is true, false or unknown, as in SQL and in TanStack DB. The server sends for each `where` exactly the rows that the live query shows, also when a value is null.

**Architecture:** The Rust tree gets one node, `Expr::IsNull`. `Expr::eval` computes one of three values inside and gives `true` only for true. `Expr::to_sql` gives SQL that is `1`, `0` or `NULL`. Each user of a result reads it as "true" or "not true". `null` is never a literal: the wire reader, `check` and the rule builder refuse it, and the client folds a null literal of a `where` to a constant before it sends the filter. The client changes first (Tasks 2 and 3), then the tree (Task 4), then the engine (Tasks 5 and 6), so that each task ends with all suites green.

**Tech Stack:** Rust 1.100.1 (edition 2024), rusqlite 0.37 (bundled SQLite), proptest, tokio; TypeScript, `@tanstack/db` 1.0.0-rc.1.6 (exact), vitest, Playwright; pnpm.

**Spec:** `docs/specs/2026-12-04-null-three-valued-logic-design.md` (binding). It replaces sections 5.5 and 20 of `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md`. An executor reads the two documents.

## Global Constraints

- Work in the worktree `/Users/nas/code/ferrobase-null`, branch `null-logic`. Use absolute paths. Do not touch a different `/Users/nas/code/ferrobase*` directory or `/Users/nas/code/tinycld`. Ignore the `CLAUDE.md` of TinyCld.
- Each Cargo command is `CARGO_HOME=$HOME/code/vendor/cargo cargo …`. Do not set `RUSTFLAGS`.
- Use pnpm or npm only. Never use Bun. Start no container.
- Playwright runs with `FERROBASE_E2E_PORT=4300`.
- No test asserts an upper bound on elapsed time. No test polls with a deadline: a test waits on an event (a frame, a `commit` of a known number, a `pong`, the result of a live query).
- A check that passes because a step did not run is a failed check. Each test that reads a file, a fixture or a list asserts that the list is not empty.
- A failing check is fixed at its root cause. Never get a pass by a second run, a raised timeout, a serial run or a skip. Do not ask if a failure is older than the task.
- No backward compatibility and no upgrade path: the product is not live. Replace a format outright. There is no reader for the old meaning.
- A commit message and a pull request name no AI tool. Do not push.
- SQL text is never built from a variable value. Bind each value. An identifier in SQL text comes only from a validated schema name or a constant.
- A message of a refusal names a key (a field, an operator), never a literal of the input.
- The last commands of each task are: `cargo test` for the crates that the task touched; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny CARGO_HOME=$HOME/code/vendor/cargo cargo clippy --workspace --all-targets`. A task that touches `client/` also runs `pnpm exec vitest run` and `pnpm exec tsc --noEmit` in `/Users/nas/code/ferrobase-null/client`. Each must pass.
- The vitest suite needs the release binary: run `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase` before it when a Rust file changed.
- Ids in tests are ULIDs: `test_id("name")` (Rust), `testId('name')` (TypeScript).
- No `unsafe`, no `#[allow]`, no `unwrap` or `expect` on a path that input reaches. Each public item has a doc comment. TypeScript: no `any`, 4-space indent, single quotes, no semicolons.
- Documents, comments and messages use ASD-STE100 Simplified Technical English: short sentences, active voice, one word for one meaning.
- An implementer dispatches no subagent.

## Decisions of this plan

Each decision is the owner's to overturn. "Cost" is the effect if the decision is wrong.

| # | Decision | Reason | Cost if wrong |
|---|---|---|---|
| D1 | The client removes a null literal from the list of `inArray` at each depth. The owner approved this, and spec 7.1 now says the same. | TanStack DB rc.1.6 removes null items from a constant list before it evaluates (`query/compiler/evaluators.ts`, case `in`). So `not(inArray(f, ['x', null]))` keeps a row where `f` is `'y'`. A fold to "true" at an odd depth would send no such row, and proof 4 of spec section 9 would fail. Task 1 pins this fact in a test. | If a later version of TanStack DB changes the fact, the fact test of Task 1 fails and names the line to change (`foldList` in `fold.ts`). |
| D2 | The owner's ruling (spec 3.1, 3.3, section 5): a pair of `_on` keeps the null-safe comparison of today, so `_exists` gives the result of today. The proof of 3.3 has two tests: pure trees (row rules without `_exists`, and field rules, which are always pure) in Task 5; rule trees with `_exists`, and `_not` over `_exists`, in Task 6. A filter on a field with a read rule (`Masked`) is outside the claim: Task 5 pins its stated behavior in a test. | A pair that used the equality of `_eq` would make `not(exists(..))` allow more (the bookings example of spec 3.3). | The pair has its own SQL (`pair_equal_sql`), apart from `equal_sql`. If one changes and the other must follow, the property test of `tests/exists.rs` fails. |
| D3 | The client's trees (`Expr` in `protocol.ts`, `RuleExpr` in `schema.ts`) get the node `{ isNull: operand }`. | Section 7.1 gives `isNull(f)` and `eq(f, null)` two meanings. Today the two are one tree. | None: the tree is internal. |
| D4 | The fold of section 7.1 is in `translateWhere` and `compileFilter`, where the fold of two literals is today. `toWire` refuses a tree that holds a null literal. | `holds` reads the same tree as `toWire`. One tree with one meaning needs no second fold. | None seen. |
| D5 | The three-valued type `Truth` stays private in `expr.rs`. A test reads the three values through the public `eval`: true is `eval(e)`, false is `eval(Not(e))`, unknown is neither. | The spec says "No other type changes". | A tree at exactly `MAX_NODES` cannot be wrapped in `Not`. The generators make small trees. |
| D6 | `ExprError::NullOrdering` becomes `ExprError::NullLiteral { operator }` for the six comparisons, with today's message. A new `ExprError::NullInList` has the message `a list cannot hold null: use "_is_null"`. A null literal in an `_exists` pair is refused by the reader and by `RowRule::check` with `a pair of "_on" cannot hold a null literal: compare with a field of the row or a user value`. | The spec says "one error for each operator"; the operator is the field of one variant. | A caller that matches on `NullOrdering` does not compile. There is none outside the crate's tests. |
| D7 | A tree built in Rust that holds `Value(Null)` and did not go through `check` gets the plain three-valued result: the comparison is unknown. The tree does not fail closed as a whole. | A comparison with null is unknown by the rule of 3.1, and unknown is "not true" at the top. `eval` and `to_sql` agree with no special case. | `Or(Eq(f, null), Eq(g, 1))` in an unchecked tree is true when `g` is 1. `check` refuses the tree first on each path that takes input. |
| D8 | `_in` with an empty list on a null field is unknown. On a field that is not null it is false. | The table of 3.1 puts "the field is null" first, and TanStack DB does the same. | `not(inArray(f, []))` shows no row where `f` is null. That is TanStack DB's result. |
| D9 | `rule_passes` (the SQL path of a write rule with `_exists`) reads `NULL` as "denied". Today `NULL` is a `storage` error. | Section 3.2. | None. |
| D10 | Task order: client fold, client rules, Rust tree, Rust engine, the places outside the engine, the shared proofs, the versions, the documents. The versions change in one task for both sides. | Each task then ends with all suites green. If the server changed first, the client suite would be red for three tasks. | Between Task 5 and Task 8 the meaning is new and the version numbers are old. No build of that state is released. |
| D11 | Values of two kinds keep today's rule (spec 11.3). Task 1 records what TanStack DB gives; the README lists each difference as a known limit. | Spec 10.5. | None. |
| D12 | `{"_user": {"id": {"_is_null": true}}}` stays accepted (spec 10.7). It reads as `IsNull(User("id"))`, which is always false. | It is accepted today (`wire.rs`, `read_operators`). | None. |
| D13 | An operand that has no scalar value (a `json` value, which `check` refuses) makes each condition unknown, also `IsNull`. | It fails closed under each number of `_not`. Today it is false, which `_not` turns to true. | None: a checked tree never reaches it. |
| D14 | The shared vectors of proof 2 are one file, `crates/ferrobase-data/tests/fixtures/null_vectors.json`. A Rust test (in `tests/expr_differential.rs`, which has the generators) makes the vectors from a deterministic proptest runner and fails when the file differs. `FERROBASE_WRITE_VECTORS=1` makes the same test write the file. Each vector holds the tree in the client's form, because the client has no reader of the wire form. | The spec says "the client reads shared vectors that the Rust test writes". | A change of the generator needs one run with the variable set. The test says so in its failure message. |
| D15 | The finding of spec 7.4 is made in this plan: the two builders of a window range (`window_range` in `order.rs`, `windowRange` in `collection.ts`) compare with a null literal. Each changes to the is-null test. The cursor that TanStack DB builds (`utils/cursor.ts`) already uses `isNull`. | Spec 7.4: "the plan fixes the builder of the range". | None. |

## Review Focus

Each line names an input that the spec implies and that no proof of spec section 9 covers. The task in brackets has its test.

1. **A variable that is null at run time.** `eq(row.parent, selectedId)` with `selectedId === null` gives no row and no error; the same query with a value gives its rows. [Task 2, Step 1, test F1]
2. **A row whose field becomes null under a live subscription.** With `not(eq(f, "x"))` live, an update of `f` from `"y"` to `null` sends a `delete`; from `null` to `"y"` sends an `insert`. The same for the delta after a reconnect: the id is in `deletes`. [Task 6, Step 1, tests C1 and C2]
3. **A rule with `_exists` whose other part is unknown for a new row.** The write gets `rule_denied`, not `storage`. [Task 6, Step 1, test R3]
4. **A hidden field under `_not`.** For a user who cannot read `secret`, `not(gt(secret, 5))`, `_neq` and `_nin` on it give no row; today each gives each row. [Task 6, Step 1, test M2]
5. **A field write rule on a field that is null.** `write: ne(row.state, "locked")` denies a change of the field when `state` is null, with `rule_denied` that names the field. [Task 6, Step 1, test R4]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `client/tests/null-facts.test.ts`; `docs/plans/2026-12-06-null-three-valued-logic-facts.md` | `client/tests/ordered.test.ts`, `crates/ferrobase-data/tests/order.rs` |
| 2 | — | `client/src/protocol.ts`, `fold.ts`, `collection.ts`, `wire.ts`, `schema.ts` (the `isNull` node, `compileFilter`); `client/tests/fold.test.ts`, `wire.test.ts`, `collection.test.ts`, `protocol.test.ts`, `aggregate.test.ts`; `crates/ferrobase-data/tests/fixtures/wire_vectors.json` |
| 3 | — | `client/src/schema.ts`, `client/tests/schema.test.ts`, `schema-types.test.ts`, `readme-rules.test.ts` (only if a README block uses a null literal) |
| 4 | — | `crates/ferrobase-data/src/expr.rs`, `wire.rs`, `rule.rs`, `order.rs`, `schema.rs` (`replace_fields`); `tests/wire.rs`, `tests/order.rs`, `tests/schema.rs`, `tests/expr_differential.rs`, each Rust fixture with a null in a list or in `_on` |
| 5 | `crates/ferrobase-data/tests/support/two_valued.rs` | `crates/ferrobase-data/src/expr.rs`; `tests/expr_differential.rs`; `client/tests/collection.test.ts` |
| 6 | `crates/ferrobase-sync/tests/null_rules.rs` | `crates/ferrobase-data/src/rule_sql.rs` (doc comments), `database.rs` (`rule_passes`, the doc of `delta_statement`), `schema.rs` (doc comments); `tests/exists.rs`, `tests/delta.rs`, `tests/masked_query.rs`; `client/tests/aggregate.test.ts`, `client/tests/rules.test.ts` |
| 7 | `crates/ferrobase-data/tests/fixtures/null_vectors.json`, `client/tests/null-vectors.test.ts`, `client/tests/null-fold.test.ts`, `client/tests/null-trees.ts` | `crates/ferrobase-data/tests/expr_differential.rs`, `client/tests/collection.test.ts` |
| 8 | — | `crates/ferrobase-sync/src/protocol.rs`, `crates/ferrobase-data/src/schema.rs`, `client/src/protocol.ts`, `client/src/schema.ts`, `crates/ferrobase/core/schema.compiled.json`, each fixture with `"formatVersion": 3` or protocol `4` |
| 9 | — | `README.md`, the two specs, `crates/ferrobase/tests/readme.rs` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `{ isNull: Expr }` (client tree) | Task 2 | 3, 7 |
| `foldComparison(operator, a, b): boolean \| null` and `constantOf(value: boolean \| null, negated: boolean): Expr` and `foldList(literals: Scalar[]): Scalar[]` (`fold.ts`) | Task 2 | 3, 7 |
| `holds(node: Expr, row): boolean` (true only for true) | Task 2 | 7 |
| `Expr::IsNull(Box<Expr>)` | Task 4 | 5, 6, 7 |
| `ExprError::NullLiteral { operator: String }`, `ExprError::NullInList` | Task 4 | 5 |
| `truth(expr: &Expr, row: &Row, user: &User) -> Option<bool>` and `from_sqlite(db, expr, user) -> Option<bool>` (test helpers in `tests/expr_differential.rs`) | Task 5 | 7 |
| `eval_two_valued(expr: &Expr, row: &Row, user: &User) -> bool` (`tests/support/two_valued.rs`) | Task 5 | 5 |
| `null_vectors.json`: a list of `{ "tree", "wire", "row", "truth" }`; `truth` is `true`, `false` or `null` | Task 7 | 7 |

A task that finds an earlier interface wrong stops and reports.

---

### Task 1: The facts and the guards (no change of behavior)

**Files:**
- Create: `client/tests/null-facts.test.ts`
- Create: `docs/plans/2026-12-06-null-three-valued-logic-facts.md` (the answers; written in Simplified Technical English)
- Modify: `client/tests/ordered.test.ts` (one new test), `crates/ferrobase-data/tests/order.rs` (one new test)

**Interfaces:**
- Consumes: `@tanstack/db` (`createCollection`, `createLiveQueryCollection`, `localOnlyCollectionOptions`, `and`, `eq`, `gt`, `lt`, `inArray`, `isNull`, `not`, `or`); the helpers of `client/tests/collection.test.ts` and `client/tests/ordered.test.ts` (read them; use the same server and the same connection helpers).
- Produces: the facts file. Tasks 2, 6 and 9 read it. If a fact of the table below is false, STOP and report: decision D1 or D8 then changes.

This task answers spec section 10. The plan's author already read the code; the table "Known today" gives the answers to confirm. The tests of this task pass today and must stay green through each later task.

**Known today (confirm each, and write "confirmed" or the correction in the facts file):**

| Item of spec 10 | Answer |
|---|---|
| 1. Places that put a condition into SQL | `Collection::query_sql` (`schema.rs`): the filter in a `WHERE`, and each read rule of a masked field in `CASE WHEN <rule> THEN <column> ELSE NULL END`. `Expr::operand_sql` (`expr.rs`): the same `CASE WHEN` for a `Masked` operand. `Database::condition` (`database.rs`): `(<read rule>) AND (<filter>)` in a `WHERE`. `select_statement`, `end_value_statement`, the id-chunk statement, the `ROW_NUMBER` statement of an expansion, the key read (`AND r."f" IN (SELECT value FROM json_each(?))`) and `CheckedAggregate::statement` (`aggregate.rs`): each puts that text in a `WHERE`. `delta_statement`: `(<condition>) AS "__visible"` in the select list; `changed_rows` reads it with `visible.unwrap_or(0) == 0`, so `NULL` is "not visible" today. `rule_passes`: `SELECT <condition>`; `NULL` is a `storage` error today (D9). `rule_sql.rs`: `tree_sql` (`AND`, `OR`, `NOT` over parts), `exists_sql` (pairs in the `WHERE` of the subquery). |
| 2. Places that negate a condition outside the engine | In SQL: none. `NOT` is only in `Expr::condition_sql` (`Ne`, `Not`) and `tree_sql` (`Not`). In Rust: `check_field_writes` (`!rule.eval(..)`), `Collection::statically_hidden` (`!rule.eval(..)`), `changed_rows` (above). Each negates the `bool` of `eval`, which is "not true". `event_with` (`matching.rs`) compares "visible before" with "visible after", both `bool`. |
| 3. Callers of `equal_sql`, `compare`, `equal` | `equal_sql`: `rule_sql.rs`, `pair_sql` (a pair of `_on`; it needs "null equals null": decision D2, so Task 5 gives it `pair_equal_sql`). `compare`: `order.rs`, `compare_term` and `compare_rows` (a sort; null is handled before the call, so it needs nothing from `equal`). `equal`: only `expr.rs`. |
| 4. Rules of the repository | `crates/ferrobase/core/schema.ts`, `example/packages/notes/schema.ts`, `client/tests/fixtures/*/schema.ts`, `crates/ferrobase-sync/src/test_support.rs`: no rule uses `ne`, `not` or a field against a field. `tickets.read` uses `inList(ticket.state, ['open', 'closed'])` with no `not`: no change. Each `exists` pair compares a required field. List each rule with "before" and "after" in the facts file; search again, do not copy this line. |
| 5. Values of two kinds in TanStack DB | See the test below. |
| 6. Range conditions | D15. |
| 7. `_user` with `_is_null` | Accepted today (D12). |

- [ ] **Step 1: Write the fact tests** in `client/tests/null-facts.test.ts`. They use only TanStack DB (no server).

```ts
// Facts about TanStack DB 1.0.0-rc.1.6 that the null plan depends on (docs/plans/2026-12-06-null-three-valued-logic.md).
// Each test states what TanStack DB does today. When one fails after an upgrade, the plan's decision D1, D8 or D11 changes.
import { and, createCollection, createLiveQueryCollection, eq, gt, inArray, isNull, localOnlyCollectionOptions, lt, not, or } from '@tanstack/db'
import type { IR } from '@tanstack/db'
import { describe, expect, it } from 'vitest'

type Fact = { id: string; t: string | null; n: number | null; b: boolean | null }
type Ref = { t: never; n: never; b: never }
const ROWS: Fact[] = [
    { id: 'a', t: 'x', n: 1, b: true },
    { id: 'b', t: 'y', n: 5, b: false },
    { id: 'c', t: null, n: null, b: null },
]

async function kept(where: (row: Ref) => IR.BasicExpression<boolean>): Promise<string[]> {
    const local = createCollection(localOnlyCollectionOptions({ getKey: (row: Fact) => row.id, initialData: ROWS }))
    const view = createLiveQueryCollection((q) => q.from({ row: local }).where(({ row }) => where(row as never)))
    await view.preload()
    return view.toArray.map((row) => row.id).sort()
}

describe('TanStack DB and null', () => {
    it.each<[string, (row: Ref) => IR.BasicExpression<boolean>, string[]]>([
        ['not(eq(f, v)) keeps no row where f is null', (row) => not(eq(row.t, 'x')), ['b']],
        ['eq(f, null) keeps no row', (row) => eq(row.t, null), []],
        ['not(eq(f, null)) keeps no row', (row) => not(eq(row.t, null)), []],
        ['inArray drops a null of the list', (row) => inArray(row.t, ['x', null]), ['a']],
        ['D1: not(inArray(f, [v, null])) keeps a row whose value is not in the list', (row) => not(inArray(row.t, ['x', null])), ['b']],
        ['D8: inArray(f, []) is unknown on a null field', (row) => not(inArray(row.t, [])), ['a', 'b']],
        ['isNull is never unknown', (row) => not(isNull(row.t)), ['a', 'b']],
        ['or with a true part is true', (row) => or(eq(row.t, 'x'), isNull(row.t)), ['a', 'c']],
        ['not(and(..)) with an unknown part and no false part keeps no such row', (row) => not(and(eq(row.t, 'x'), eq(row.n, 1))), ['b']],
    ])('%s', async (_name, where, expected) => {
        expect(await kept(where)).toEqual(expected)
    })

    // D11. The server gives: eq of two kinds false, each ordering of two kinds false, a boolean equal to 0 or 1.
    // The values on the right are what TanStack DB gives today; a difference from the server is a known limit (README).
    it('records the result for values of two kinds', async () => {
        const results = {
            'eq(t, 5)': await kept((row) => eq(row.t, 5 as never)),
            'not(eq(t, 5))': await kept((row) => not(eq(row.t, 5 as never))),
            'gt(t, 5)': await kept((row) => gt(row.t, 5 as never)),
            'lt(t, 5)': await kept((row) => lt(row.t, 5 as never)),
            'not(gt(t, 5))': await kept((row) => not(gt(row.t, 5 as never))),
            'eq(b, 1)': await kept((row) => eq(row.b, 1 as never)),
        }
        expect(results).toMatchInlineSnapshot()
    })
})
```

- [ ] **Step 2: Run them**

Run: `cd /Users/nas/code/ferrobase-null/client && pnpm exec vitest run tests/null-facts.test.ts`
Expected: PASS for the nine rows of the table. The snapshot test writes its inline snapshot on the first run: read the six results, and write them in the facts file with the server's result beside each (`eq(t, 5)`: no row; `not(eq(t, 5))`: `a`, `b`; `gt`, `lt`: no row; `not(gt(t, 5))`: `a`, `b`; `eq(b, 1)`: `a`). Run a second time: PASS with the written snapshot. If a row of the table FAILS, stop and report (D1, D8).

- [ ] **Step 3: Write the paging guards (spec 7.4, proof 7)**

In `client/tests/ordered.test.ts`, with the helpers of that file (real server): a collection whose sort field holds nulls. Use `kinds/words` (`value` is text and can be null). Insert 9 rows: 3 with `value: null`, 6 with the values `'a'`, `'a'`, `'b'`, `'c'`, `'c'`, `'d'`. For each of the four orders (`asc`/`desc` × `nulls: 'first'`/`'last'`), page with a live query of `orderBy(value, { direction, nulls }).limit(2)` and raise the limit by 2 with `view.utils.setWindow({ offset: 0, limit })` (the file uses it) until the query shows 9 rows; after each `setWindow`, wait on the live query's result with the file's `waitFor` helper. Assert at each page: no id is two times in the result; at the end: the 9 ids, each one time, in the order that TanStack DB gives for a local copy of the same rows with the same `orderBy`.

Name: `paging over a sort field with nulls gives each row one time, in each direction and with nulls first and last`.

In `crates/ferrobase-data/tests/order.rs`, with the helpers of that file: the same 9 rows; for each of the four orders, `query_ordered` with `Extent::Limit(2)`, then `Extent::Until(end)` of the window's end, then `Extent::Limit(4)`, `6`, `8`, `10`. Assert: each window is a prefix of the full order (`Extent::All`), with whole ties; the window of `Limit(10)` has the 9 rows; a window whose end value is null (`nulls first`, limit 2) has exactly the 3 null rows.

Name: `windows_over_a_sort_field_with_nulls_are_prefixes_of_the_order`.

- [ ] **Step 4: Run the guards**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test order windows_over_a_sort_field_with_nulls && cd client && pnpm exec vitest run tests/ordered.test.ts -t "sort field with nulls"`
Expected: PASS (the two-valued server pages correctly today). If one fails, that is a defect of today: find the cause, fix it in this task, and write it in the facts file.

- [ ] **Step 5: Write the facts file** `docs/plans/2026-12-06-null-three-valued-logic-facts.md`: one section for each item of spec section 10, with the confirmed answer, the file and the function. For item 4, a table: rule, file, the field that can be null, result before, result after.

- [ ] **Step 6: Run the checks of the Global Constraints, then commit**

```bash
git add client/tests/null-facts.test.ts client/tests/ordered.test.ts crates/ferrobase-data/tests/order.rs docs/plans/2026-12-06-null-three-valued-logic-facts.md
git commit -m "test: facts and paging guards for three-valued null logic"
```

---

### Task 2: The client's filters: `isNull`, the fold by polarity, three-valued `holds`

**Files:**
- Modify: `client/src/protocol.ts:26-39` (`Expr` gets `| { isNull: Expr }`)
- Modify: `client/src/fold.ts`
- Modify: `client/src/collection.ts` (`notOf` is removed; `translateNode`, `translateIn`, `holds`, `equalOperands`, `compareOperands`, `windowRange`; the header comment, item 5)
- Modify: `client/src/wire.ts` (`writeCondition`, `writeNot`, `writeIn`, `writeComparison`; the header comment)
- Modify: `client/src/schema.ts` (`RuleExpr` gets `| { isNull: RuleExpr }`; the builder `isNull`; `finishRule`, `ruleFields`, `containsExists` walk the new node; `filterCondition`, `filterNodes`, the doc of `compileFilter`)
- Modify: `crates/ferrobase-data/tests/fixtures/wire_vectors.json` (the `tree` of the null vectors only; the `wire` texts do not change in this task)
- Test: `client/tests/fold.test.ts`, `wire.test.ts`, `collection.test.ts`, `protocol.test.ts`, `aggregate.test.ts`

**Interfaces:**
- Consumes: nothing of an earlier task.
- Produces:

```ts
// protocol.ts
export type Expr = /* today's members */ | { isNull: Expr }

// fold.ts
/** The value of `operator(a, b)` for two literals: `null` (unknown) when one is null. */
export function foldComparison(operator: ComparisonOperator, a: Scalar, b: Scalar): boolean | null
/** The constant that stands for `value` under `negated` (an odd number of `not` above): spec section 7.1. */
export function constantOf(value: boolean | null, negated: boolean): Expr
/** The literals of an `in` list without the nulls (decision D1 of the plan). */
export function foldList(literals: readonly Scalar[]): Scalar[]

// collection.ts
export function translateWhere(where: Expression | undefined): Expr | null   // unchanged signature
export function holds(node: Expr, row: Readonly<Record<string, Scalar>>): boolean   // true only for true

// wire.ts (unchanged signatures)
export function toWire(expr: Expr): Condition

// schema.ts
export type RuleExpr = /* today's members */ | { isNull: RuleExpr }
/** The operand is null. It is never unknown. */
export function isNull(x: Operand): RuleExpr   // gives { isNull: operand }, not eq(x, null)
```

**The rules of this task (spec 7.1, 7.3, 7.4):**

| Source | Tree after `translateWhere` / `compileFilter` |
|---|---|
| `isNull(f)`, `isUndefined(f)` | `{ isNull: { field } }` |
| `not(isNull(f))` | `{ not: { isNull: { field } } }` |
| a comparison with a null literal, at an even depth of `not` | `{ or: [] }` |
| a comparison with a null literal, at an odd depth | `{ and: [] }` |
| a comparison of two literals that are not null | `{ and: [] }` or `{ or: [] }` by the server's rules, as today, at each depth |
| `inArray(f, [.., null, ..])` | `{ in: [f, list without the nulls] }` at each depth (D1) |
| `ne(f, null)` of the filter builder (`compileFilter`) | as a comparison with a null literal |

`constantOf(true, _)` is `{ and: [] }`; `constantOf(false, _)` is `{ or: [] }`; `constantOf(null, false)` is `{ or: [] }`; `constantOf(null, true)` is `{ and: [] }`.

`toWire`: `{ isNull: x }` is `_is_null: true`; `{ not: { isNull: x } }` is `_is_null: false`; a comparison with a null literal throws `a comparison with null has no JSON form` (this text replaces `an ordering with null has no JSON form`); an `in` whose list holds null throws `a list with null has no JSON form`. `x` is a field or a user value.

`holds` (three values inside; the export gives `true` only for true): a comparison where one operand is null is unknown; `ne` is the opposite of `eq` when no operand is null; `in` on a null field is unknown, else true when the field equals a literal (a null literal of the list is unknown for that item); `isNull` is true or false; `and`, `or`, `not` by the table of spec 3.1; a node of another kind is unknown.

`windowRange`: `isNull` is `{ isNull: field }` (D15).

- [ ] **Step 1: Write the failing tests**

`client/tests/fold.test.ts`: change the type of the table to `[Operator, Scalar, Scalar, boolean | null][]` and replace the seven rows under `// null` by:

```ts
    // null: each comparison with null is unknown
    ['eq', null, null, null],
    ['ne', null, null, null],
    ['eq', null, 1, null],
    ['ne', 'a', null, null],
    ['lt', null, 1, null],
    ['gte', null, null, null],
    ['gt', 'a', null, null],
```

and add:

```ts
describe('constantOf and foldList', () => {
    it('gives the constant that keeps the same rows under an even and an odd number of not', () => {
        expect(constantOf(true, false)).toEqual({ and: [] })
        expect(constantOf(true, true)).toEqual({ and: [] })
        expect(constantOf(false, false)).toEqual({ or: [] })
        expect(constantOf(false, true)).toEqual({ or: [] })
        expect(constantOf(null, false)).toEqual({ or: [] })
        expect(constantOf(null, true)).toEqual({ and: [] })
    })
    it('removes each null of a list and keeps the order of the other literals', () => {
        expect(foldList(['x', null, 1, null, false])).toEqual(['x', 1, false])
        expect(foldList([null])).toEqual([])
        expect(foldList([])).toEqual([])
    })
})
```

`client/tests/collection.test.ts`, in `describe('holds')`: replace the first two tests by:

```ts
    it('is three-valued: a comparison with a null field is unknown, and not of unknown is not true', () => {
        const notX: Expr = { ne: [field, { value: 'x' }] }
        expect([title('y'), title('x'), title(null), title(undefined)].map((row) => holds(notX, row))).toEqual([true, false, false, false])
        const isX: Expr = { eq: [field, { value: 'x' }] }
        expect([title('y'), title('x'), title(null)].map((row) => holds({ not: isX }, row))).toEqual([true, false, false])
        expect(holds({ not: { gt: [field, { value: 'a' }] } }, title(null))).toBe(false)
        expect(holds({ eq: [field, { field: 'other' }] }, { title: null, other: null })).toBe(false)
        expect(holds({ or: [isX, { isNull: field }] }, title(null))).toBe(true)
        expect(holds({ and: [isX, { or: [] }] }, title(null))).toBe(false)
        expect(holds({ not: { and: [isX, { or: [] }] } }, title(null))).toBe(true)
        expect(holds({ not: { and: [isX, { and: [] }] } }, title(null))).toBe(false)
    })

    it('evaluates isNull as true or false, in, and the folded and and or of none', () => {
        const isNull: Expr = { isNull: field }
        expect([title('a'), title(null), title(undefined)].map((row) => holds(isNull, row))).toEqual([false, true, true])
        expect([title('a'), title(null)].map((row) => holds({ not: isNull }, row))).toEqual([true, false])
        const listed: Expr = { in: [field, [{ value: 'a' }]] }
        expect([title('a'), title(null), title('b')].map((row) => holds(listed, row))).toEqual([true, false, false])
        expect([title('a'), title(null), title('b')].map((row) => holds({ not: listed }, row))).toEqual([false, false, true])
        expect(holds({ not: { in: [field, []] } }, title(null))).toBe(false)
        expect(holds({ not: { in: [field, []] } }, title('a'))).toBe(true)
        expect(holds({ and: [] }, title('a'))).toBe(true)
        expect(holds({ or: [] }, title('a'))).toBe(false)
    })
```

`client/tests/collection.test.ts`, a new `describe('translateWhere and null')` (no server; build the IR with `IR.Func`, `IR.PropRef` and `IR.Value` as the test above it does):

| `where` | `translateWhere` gives |
|---|---|
| `isNull(title)`, `isUndefined(title)` | `{ isNull: { field: 'title' } }` |
| `not(isNull(title))` | `{ not: { isNull: { field: 'title' } } }` |
| `eq(title, null)`, `eq(null, title)`, `gt(title, null)`, `eq(null, null)` | `{ or: [] }` |
| `not(eq(title, null))` | `{ not: { and: [] } }` |
| `not(not(eq(title, null)))` | `{ not: { not: { or: [] } } }` |
| `not(and(eq(title, 'x'), eq(owner, null)))` | `{ not: { and: [{ eq: [title, 'x'] }, { and: [] }] } }` |
| `not(or(eq(title, 'x'), not(eq(owner, null))))` | `{ not: { or: [{ eq: [title, 'x'] }, { not: { or: [] } }] } }` |
| `inArray(title, ['x', null])` | `{ in: [title, ['x']] }` |
| `not(inArray(title, ['x', null]))` | `{ not: { in: [title, ['x']] } }` |
| `inArray(title, [null])` | `{ in: [title, []] }` |
| `eq(1, 1)` under one `not` | `{ not: { and: [] } }` (two literals fold the same at each depth) |

`client/tests/collection.test.ts`, test F1 (Review Focus 1, real server), beside the test of two literals:

```ts
    it('a where with a variable that is null at run time gives no row, and with a value gives its rows', async () => {
        const run = await wordsOnBoth()
        for (const selected of [null, 'x'] as const) {
            const { kept, fromServer, shown } = await run((word) => eq(word.value, selected))
            expect(kept, String(selected)).toEqual(wordIds(selected === null ? [] : ['w1', 'w3']))
            expect(fromServer, String(selected)).toEqual(kept)
            expect(shown, String(selected)).toEqual(kept)
        }
    })
```

`client/tests/collection.test.ts`, the "known limit" test: move the rows `inArray(f, [v, null])`, `eq(f, null)` and `not(eq(f, null))` to the agreement test above it (`fromServer` equals `kept`: `['w1', 'w3']`, `[]`, `[]`). The other six rows stay in the known-limit test until Task 5. Add one row to the known-limit test: `['not(inArray(f, [v, null])): D1', (word) => not(inArray(word.value, ['x', null])), ['w5', 'w6'], ['w2', 'w4', 'w5', 'w6']]` (the client sends `_nin: ['x']`; the two-valued server still sends the null rows).

`client/tests/protocol.test.ts`: change the asserted frames: `isNull` sends `{ author: { _is_null: true } }` (no change); `not(isNull(..))` sends `{ author: { _is_null: false } }` (no change); `not(eq(.., null))` sends `{ _not: {} }` (today `_is_null: false`); `inArray(note.title, ['a', null])` sends `{ title: { _in: ['a'] } }`.

`client/tests/wire.test.ts`: `toWire({ isNull: { field: 'a' } })` is `{ a: { _is_null: true } }`; `toWire({ not: { isNull: { field: 'a' } } })` is `{ a: { _is_null: false } }`; `toWire({ eq: [{ field: 'a' }, { value: null }] })`, the same for `ne` and `lt`, each throws `a comparison with null has no JSON form`; `toWire({ in: [{ field: 'a' }, [{ value: null }]] })` throws `a list with null has no JSON form`; `ruleToWire({ isNull: { user: 'id' } })` is `{ _user: { id: { _is_null: true } } }`. Remove the assertions of `an ordering with null has no JSON form`.

`client/tests/aggregate.test.ts` (or the file that tests `compileFilter`; find it with `grep -rn compileFilter client/tests`): `compileFilter(handle, (row) => ne(row.title, null))` is `{ or: [] }`; `not(ne(row.title, null))` is `{ not: { and: [] } }`; `isNull(row.title)` is `{ isNull: { field: 'title' } }`; `inList(row.title, ['a', null] as never)` is `{ in: [{ field: 'title' }, [{ value: 'a' }]] }`.

`crates/ferrobase-data/tests/fixtures/wire_vectors.json`: `is null`: `tree` becomes `{"isNull":{"field":"author"}}`; `null on the left`: remove the vector; `is not null`: `tree` becomes `{"not":{"isNull":{"field":"author"}}}`; `in with null`: remove the vector. (The Rust test reads only `wire`; it stays green. If a Rust or TypeScript test names a removed vector or counts the vectors, change that assertion and say so.) Add the vector `user is null`: `tree` `{"isNull":{"user":"id"}}`, `wire` `{"_user":{"id":{"_is_null":true}}}`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cd /Users/nas/code/ferrobase-null/client && pnpm exec vitest run tests/fold.test.ts tests/wire.test.ts tests/collection.test.ts tests/protocol.test.ts`
Expected: FAIL. `constantOf` is not exported; `holds(notX, title(null))` is `true`; `translateWhere` gives `{ eq: [.., { value: null }] }`.

- [ ] **Step 3: Write the code**

`fold.ts`: remove `equalAsServer`'s null case and change `foldComparison`:

```ts
/** The server's `_eq` for two values that are not null: of one kind, and equal. */
export function equalAsServer(a: Scalar, b: Scalar): boolean {
    return compareAsServer(a, b) === 0
}

/** The value of `operator(a, b)` for two literals, by the server's rules: null (unknown) when one is null. */
export function foldComparison(operator: ComparisonOperator, a: Scalar, b: Scalar): boolean | null {
    if (a === null || b === null) {
        return null
    }
    const order = compareAsServer(a, b)
    switch (operator) {
        case 'eq':
            return order === 0
        case 'ne':
            return order !== 0
        case 'lt':
            return order !== null && order < 0
        case 'lte':
            return order !== null && order <= 0
        case 'gt':
            return order !== null && order > 0
        case 'gte':
            return order !== null && order >= 0
    }
}

/**
 * The constant that stands for a part with no row in it (spec section 7.1). The wire has no constant for unknown.
 * A filter is used only as "true or not true": under an even number of `not`, unknown and false both give
 * "not true"; under an odd number, unknown and true both do.
 */
export function constantOf(value: boolean | null, negated: boolean): Expr {
    return (value ?? negated) ? { and: [] } : { or: [] }
}

/** The literals of an `in` list without the nulls: TanStack DB removes them, and a null can never equal a value. */
export function foldList(literals: readonly Scalar[]): Scalar[] {
    return literals.filter((literal) => literal !== null)
}
```

(`fold.ts` then imports the type `Expr` from `protocol.ts`; a type import is allowed in this module.)

`collection.ts`: delete `notOf`. `translateNode` gets the polarity:

```ts
const isNullLiteral = (node: Expr): boolean => 'value' in node && node.value === null

function translateNode(node: Expression, negated = false): Expr {
    if (node.type !== 'func') {
        throw unsupported(`a bare ${node.type === 'ref' ? 'field' : 'literal'} as a condition`)
    }
    const [first, second] = node.args
    if (isComparison(node.name)) {
        if (node.args.length !== 2 || !first || !second) {
            throw unsupported(`${node.name} with ${node.args.length} arguments`)
        }
        const a = translateOperand(first, node.name)
        const b = translateOperand(second, node.name)
        // A comparison with a null literal is unknown for each row, and a comparison of two literals needs no row.
        // The JSON form has neither: each becomes the constant that gives the same rows (fold.ts, `constantOf`).
        if (isNullLiteral(a) || isNullLiteral(b)) {
            return constantOf(null, negated)
        }
        if ('value' in a && 'value' in b) {
            return constantOf(foldComparison(node.name, a.value, b.value), negated)
        }
        return { [node.name]: [a, b] } as Expr
    }
    switch (node.name) {
        case 'and':
            return { and: node.args.map((part) => translateNode(part, negated)) }
        case 'or':
            return { or: node.args.map((part) => translateNode(part, negated)) }
        case 'not':
            if (node.args.length !== 1 || !first) {
                throw unsupported(`not with ${node.args.length} arguments`)
            }
            return { not: translateNode(first, !negated) }
        case 'in':
            return translateIn(node.args)
        case 'isNull':
        case 'isUndefined':
            if (node.args.length !== 1 || !first || first.type !== 'ref') {
                throw unsupported(`${node.name} of anything but one field`)
            }
            return { isNull: translateOperand(first, node.name) }
        default:
            throw unsupported(`the operator "${node.name}"`)
    }
}
```

`translateIn`: check each value with `isScalar` as today (so the error for a value that is not a scalar stays), then build the literals from `foldList(values)`. `windowRange`: `const isNull: Expr = { isNull: field }`.

`holds`:

```ts
/** A condition's value: `null` is unknown. */
type Truth = boolean | null

function truthOf(node: Expr, row: Readonly<Record<string, Scalar>>): Truth {
    if ('and' in node) {
        const parts = node.and.map((part) => truthOf(part, row))
        return parts.includes(false) ? false : parts.includes(null) ? null : true
    }
    if ('or' in node) {
        const parts = node.or.map((part) => truthOf(part, row))
        return parts.includes(true) ? true : parts.includes(null) ? null : false
    }
    if ('not' in node) {
        const inner = truthOf(node.not, row)
        return inner === null ? null : !inner
    }
    if ('isNull' in node) {
        const value = operandValue(node.isNull, row)
        return value === undefined ? null : value === null
    }
    if ('in' in node) {
        const value = operandValue(node.in[0], row)
        if (value === undefined || value === null) {
            return null
        }
        return truthOf({ or: node.in[1].map((literal): Expr => ({ eq: [{ value }, literal] })) }, row)
    }
    for (const name of ['eq', 'ne', 'lt', 'lte', 'gt', 'gte'] as const) {
        if (name in node) {
            const [left, right] = (node as Record<typeof name, [Expr, Expr]>)[name]
            const a = operandValue(left, row)
            const b = operandValue(right, row)
            return a === undefined || b === undefined ? null : foldComparison(name, a, b)
        }
    }
    return null
}

/**
 * Evaluates a translated filter for a row of a few fields, with the three values of the server (spec section 3):
 * true only when the filter is true. A comparison with null is unknown, and `not` of unknown is unknown.
 */
export function holds(node: Expr, row: Readonly<Record<string, Scalar>>): boolean {
    return truthOf(node, row) === true
}
```

Remove `equalOperands`, `compareOperands` and `ORDER_TESTS`.

`wire.ts`: add the case `isNull` to `writeCondition` (`entry(sideOf(body), '_is_null', true)`; a literal side throws `NOT_VALID`); `writeNot`: when the inner key is `isNull`, `entry(sideOf(inner), '_is_null', false)`; `writeComparison`: a null literal on a side throws `a comparison with null has no JSON form`; `writeIn`: a null literal in the list throws `a list with null has no JSON form`.

`schema.ts`:
- `RuleExpr` gets `| { isNull: RuleExpr }`. The builder is `export function isNull(x: Operand): RuleExpr { return made({ isNull: operand('isNull', x) }) }`.
- `finishRule` copies the node: `if ('isNull' in expr) { checkField(expr.isNull, 'isNull'); return { isNull: finishRule(walk, expr.isNull) } }`, before the last block that reads a comparison. A literal or a condition as its operand fails with `uses isNull of a value that is not a field or a user value`.
- `ruleFields`, `containsExists` and `filterNodes` walk the node (`filterNodes`: `1 + filterNodes(expr.isNull)`).
- `filterCondition(handle, expr, negated = false)`: `and` and `or` pass `negated` on; `not` passes `!negated`; `isNull` gives `{ isNull: filterOperand(handle, 'isNull', expr.isNull) }` and refuses a literal operand as "a part that is not an expression"; `in` maps the list through `foldList` (after `filterOperand` checked each item); a comparison uses the same two `constantOf` lines as `translateNode`, in the same order. Remove the branch for an ordering with null.

Task 3 adds the refusals of a null literal in a rule. In this task a rule `eq(row.f, null)` still compiles; `ruleToWire` then throws `a comparison with null has no JSON form`, and `wireRule` gives the message its collection and rule. If a fixture schema or a test of the repository has such a rule, change it to `isNull(row.f)` in this task and list it.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cd /Users/nas/code/ferrobase-null/client && pnpm exec vitest run && pnpm exec tsc --noEmit`
Expected: PASS, no type error. `grep -n "notOf\|equalOperands\|NULL_ORDERING" src/*.ts` finds nothing.

- [ ] **Step 5: Run the checks of the Global Constraints, then commit**

```bash
git add client/src client/tests crates/ferrobase-data/tests/fixtures/wire_vectors.json
git commit -m "feat(client): a filter folds a null literal by polarity; holds is three-valued"
```

---

### Task 3: The client's rules: the builder refuses a null literal

**Files:**
- Modify: `client/src/schema.ts` (`inList` type and its doc; `finishRule`; `existsPairs`; the doc of `isNull`)
- Test: `client/tests/schema.test.ts`, `client/tests/schema-types.test.ts`

**Interfaces:**
- Consumes: Task 2's `{ isNull: RuleExpr }` node and `isNull(x)` builder.
- Produces:

```ts
export function inList<V>(field: FieldRef<'ordered' | 'equality', V>, values: readonly NoInfer<V>[]): RuleExpr
```

A compiled schema never holds `null` in an `_in` list or in `_on`. Task 4 makes the server refuse both.

**The refusals (spec 7.2), each when the schema is compiled (`defineSchema`), with the collection and the rule in the message:**

| Rule | Message ends with |
|---|---|
| `eq`, `ne`, `lt`, `lte`, `gt`, `gte` with `null` on a side | `compares null with "<operator>"; use isNull(x), or not(isNull(x))` |
| `inList(f, [.., null])` | `inList: the list holds null; use isNull(x), or not(isNull(x))` |
| `exists(other, (o) => eq(o.kind, null))` | `exists: a pair cannot hold a null literal: compare with a field of the row or a user value` |

The builder functions `eq` and `ne` still accept `null` when they are called: `compileFilter` uses the same functions, and a filter folds a null (Task 2). `finishRule` makes the refusal for a rule. The type of `inList` refuses `null` at compile time; the run-time check is for JavaScript callers.

- [ ] **Step 1: Write the failing tests** in `client/tests/schema.test.ts` (with the file's own helper that compiles a one-collection schema and returns the thrown message; read the tests of `compares two literals` for it):

```ts
    it.each([
        ['eq', (row: { title: never }) => eq(row.title, null)],
        ['ne', (row: { title: never }) => ne(row.title, null)],
        ['eq', (row: { title: never }) => eq(null, row.title)],
        ['ne', (row: { title: never }) => not(ne(row.title, null))],
    ])('a rule with %s and null is refused with the isNull hint', (operator, rule) => {
        expect(() => schemaWith(rule)).toThrow(`compares null with "${operator}"; use isNull(x), or not(isNull(x))`)
    })

    it('a rule with inList and null, and an exists pair with null, are refused, each with its hint', () => {
        expect(() => schemaWith((row: { title: never }) => inList(row.title, ['a', null] as never))).toThrow(
            'inList: the list holds null; use isNull(x), or not(isNull(x))'
        )
        // A pair has no test for null, so its hint does not name isNull.
        expect(() => schemaWithExists((other: { kind: never }) => eq(other.kind, null))).toThrow(
            'exists: a pair cannot hold a null literal: compare with a field of the row or a user value'
        )
    })

    it('isNull and not(isNull) compile to _is_null, also for a user value', () => {
        expect(compiledRead((row: { title: never }) => isNull(row.title))).toEqual({ title: { _is_null: true } })
        expect(compiledRead((row: { title: never }) => not(isNull(row.title)))).toEqual({ title: { _is_null: false } })
        expect(compiledRead(() => isNull(user.id))).toEqual({ _user: { id: { _is_null: true } } })
    })
```

`schemaWith`, `schemaWithExists` and `compiledRead` are the names of this plan: when the file has a helper with the same job under another name, use that helper and keep its name.

`client/tests/schema-types.test.ts`: add `// @ts-expect-error a list of inList cannot hold null` above `inList(row.title, ['a', null])`, in the style of the file.

- [ ] **Step 2: Run** `cd /Users/nas/code/ferrobase-null/client && pnpm exec vitest run tests/schema.test.ts && pnpm exec tsc --noEmit`
Expected: FAIL. `eq(row.title, null)` compiles to `_is_null: true`; the `@ts-expect-error` line is unused.

- [ ] **Step 3: Write the code.** In `finishRule`, `checkField`: replace the branch for an ordering with a null literal by a branch for each operator:

```ts
        } else if ('value' in item && item.value === null) {
            fail(
                operator === 'in'
                    ? 'uses inList: the list holds null; use isNull(x), or not(isNull(x))'
                    : `compares null with "${operator}"; use isNull(x), or not(isNull(x))`
            )
        }
```

and call `checkField(item, 'in')` for each item of an `in` list. In the `exists` branch of `finishRule`, before `checkField(value, 'eq')`: `if ('value' in value && value.value === null) fail('uses exists: a pair cannot hold a null literal: compare with a field of the row or a user value')`. The full messages are `collection "<name>": the <rule> rule uses inList: the list holds null; …` and `… rule uses exists: a pair cannot hold a null literal: …`; the tests match the part of the table with `toThrow(substring)`. Change the type and the doc of `inList` (`An empty list is always false.`). The test that asserts `compares null with "lt"; use eq or ne` changes to the new text.

- [ ] **Step 4: Run** `cd /Users/nas/code/ferrobase-null/client && pnpm exec vitest run && pnpm exec tsc --noEmit && cd ../example && pnpm exec tsc --noEmit`
Expected: PASS. `grep -rn "null" /Users/nas/code/ferrobase-null/client/tests/fixtures/*/schema.ts /Users/nas/code/ferrobase-null/example/packages/*/schema.ts /Users/nas/code/ferrobase-null/crates/ferrobase/core/schema.ts` shows no rule with a null literal (say what each hit is).

- [ ] **Step 5: Run the checks of the Global Constraints, then commit**

```bash
git add client/src/schema.ts client/tests
git commit -m "feat(client): a rule with a null literal is refused when the schema is compiled"
```

---

### Task 4: The Rust tree: `IsNull`, the wire form, the refusals, the window range

**Files:**
- Modify: `crates/ferrobase-data/src/expr.rs` (the enum, `node_count`, `collect_row_fields`, `check_condition`, `check_names`, `operator`, `eval_condition`, `condition_sql`, `ExprError`; the unit tests)
- Modify: `crates/ferrobase-data/src/wire.rs` (`read_operator`, `read_literals`, `read_exists`, `write_condition`, `write_in`, `write_comparison`; the module doc)
- Modify: `crates/ferrobase-data/src/rule.rs` (`RowRule::check`)
- Modify: `crates/ferrobase-data/src/order.rs` (`window_range` and its doc table)
- Modify: `crates/ferrobase-data/src/schema.rs` (`replace_fields`)
- Test: `crates/ferrobase-data/tests/wire.rs`, `tests/order.rs`, `tests/schema.rs`, `tests/expr_differential.rs`; each Rust fixture that holds `null` in a list or in `_on`

**Interfaces:**
- Consumes: Task 3 (no compiled schema of the repository holds a null literal).
- Produces:

```rust
pub enum Expr {
    // today's variants, and:
    /// The operand is null: true or false, never unknown. The operand is a `Field`, a `User` or a `Masked`.
    /// The JSON form is `{"f": {"_is_null": true}}`; `Not(IsNull(..))` is `{"f": {"_is_null": false}}`.
    IsNull(Box<Expr>),
}

pub enum ExprError {
    // `NullOrdering` is removed. New:
    /// A literal `null` as an operand of a comparison.
    #[error("a null literal cannot be compared with \"{operator}\"; use \"_is_null\"")]
    NullLiteral { operator: String },
    /// A literal `null` in the list of an `In`.
    #[error("a list cannot hold null: use \"_is_null\"")]
    NullInList,
    /// An `IsNull` whose operand is a literal or a condition.
    #[error("\"_is_null\" needs a field or a user value")]
    IsNullNeedsAnOperand,
}
```

**In this task the engine stays two-valued.** `IsNull(x)` evaluates as `Eq(x, Value(Null))` does today: in `eval_condition`, `a.operand(row, user).is_some_and(|x| matches!(x, Scalar::Null))`; in `condition_sql`, `({operand} IS NULL)`. So no result changes, except the new refusals. Task 5 changes the engine.

**Rules:**

| Place | Change |
|---|---|
| Reader, `_is_null: true` / `false` | `IsNull(left)` / `Not(IsNull(left))`, for a field and for a user value |
| Reader, `_in` / `_nin` list with `null` | refused: `a list cannot hold null: use "_is_null"` |
| Reader, `_on` pair with `null` | refused: `a pair of "_on" cannot hold a null literal: compare with a field of the row or a user value` |
| Writer, `IsNull(x)` / `Not(IsNull(x))` | `_is_null: true` / `false` |
| Writer, a comparison with `Value(Null)` | error `a comparison with null has no JSON form` (replaces `an ordering with null has no JSON form`; `Eq` and `Ne` with null no longer write `_is_null`) |
| Writer, `In` with `Null` in the list | error `a list with null has no JSON form` |
| Writer, `IsNull` of a `Masked` | error `a masked operand has no JSON form`; of another node: `the tree is not valid` |
| `check_condition` | `IsNull(a)`: `a` must be `Field`, `User` or `Masked` (else `IsNullNeedsAnOperand`), then `a.check_operand()` |
| `check_names` | `Value(Null)` as an operand of each of the six comparisons: `NullLiteral { operator }`. A `Null` in the list of `In`: `NullInList`. `IsNull(a)`: `a.check_names(..)` (a `json` field is refused, as today for `_is_null`) |
| `RowRule::check` | a pair with `Operand::Value(Scalar::Null)`: the same message as the reader. A pair whose row field is null at run time is not refused: it matches a null of the other table, as today (D2) |
| `window_range` | `is_null` is `Expr::IsNull(field())` |
| `replace_fields` | `Expr::IsNull(a) => Expr::IsNull(boxed(a))` |
| `node_count` | `IsNull(a)`: `1 + a.node_count()` |
| `operator()` | `IsNull(..)`: `"_is_null"` |

- [ ] **Step 1: Write the failing tests**

`crates/ferrobase-data/tests/wire.rs`:
- table R, new rows, each asserted as an exact `Expr`: `{"a":{"_is_null":true}}` → `IsNull(Field(a))`; `{"a":{"_is_null":false}}` → `Not(IsNull(Field(a)))`; `{"_not":{"a":{"_is_null":true}}}` → `Not(IsNull(Field(a)))`; `{"_user":{"id":{"_is_null":true}}}` → `IsNull(User(id))`. Change the row `{"a":{"_nin":[null,1]}}` to `{"a":{"_nin":[2,1]}}` → `Not(In(Field(a),[2,1]))`.
- table X, new rows: `{"a":{"_in":[1,null]}}`, `{"a":{"_nin":[null]}}` → `a list cannot hold null: use "_is_null"`.
- `exists_is_read`: the case `_on` with `{"kind": null}` becomes a refusal: `a pair of "_on" cannot hold a null literal: compare with a field of the row or a user value`.

`crates/ferrobase-data/tests/exists.rs`, `null_equals_null_on_either_side_and_on_both`: the three cases with a field of the row stay as they are (a pair is null-safe). The case `("admin", literal(Scalar::Null))` becomes a refusal: `RowRule::check` of that rule gives an error whose text contains `a pair of "_on" cannot hold a null literal` (if the helper `rule()` calls `check` and unwraps, build the `RowRule` in the test without the helper). The generators of the file (`operand`, `pure`) make no null literal after this task: filter `Scalar::Null` out of the literals, and keep null cells in the tables.
- `write_refuses_what_has_no_form`: `Eq(Field(a), Value(Null))`, `Ne(Value(Null), Field(a))`, `Lt(Field(a), Value(Null))` → `a comparison with null has no JSON form`; `In(Field(a), [Null])` → `a list with null has no JSON form`; `IsNull(Value(Int(1)))` → `the tree is not valid`.
- the generator of `a_canonical_tree_survives_write_then_read`: no `Null` literal; add `IsNull(Field)` and `Not(IsNull(Field))` leaves, and write `Not(IsNull(..))` only as that pair (a `Not(Not(IsNull))` reads back as itself: assert it in one fixed case).

`crates/ferrobase-data/src/expr.rs`, unit tests. Replace `check_allows_a_null_literal_with_eq_and_ne_only` by:

```rust
    #[test]
    fn check_refuses_a_null_literal_in_each_position() {
        for (op, operator) in [(Expr::Eq as Op, "_eq"), (Expr::Ne, "_neq")].into_iter().chain(ORDERING) {
            for (a, b) in [(field("n"), Expr::Value(Scalar::Null)), (Expr::Value(Scalar::Null), field("t"))] {
                assert_eq!(compare(op, a, b).check(&typed_fields(), true), Err(ExprError::NullLiteral { operator: operator.into() }));
            }
        }
        assert_eq!(is_in("t", vec![Scalar::Int(1), Scalar::Null]).check(&typed_fields(), true), Err(ExprError::NullInList));
        let nested = Expr::Not(Box::new(Expr::And(vec![compare(Expr::Eq, field("t"), Expr::Value(Scalar::Null))])));
        assert_eq!(nested.check(&typed_fields(), true), Err(ExprError::NullLiteral { operator: "_eq".into() }));
    }

    #[test]
    fn is_null_takes_a_field_or_a_user_value_and_is_refused_on_a_json_field() {
        let is_null = |operand: Expr| Expr::IsNull(Box::new(operand));
        for name in ["t", "n", "r", "d", "b", "e", "p"] {
            assert_eq!(is_null(field(name)).check(&typed_fields(), false), Ok(()), "{name}");
        }
        assert_eq!(is_null(Expr::User("id".into())).check(&typed_fields(), true), Ok(()));
        assert_eq!(is_null(Expr::User("id".into())).check(&typed_fields(), false), Err(ExprError::UserNotAllowed));
        assert_eq!(is_null(field("j")).check(&typed_fields(), true), Err(ExprError::JsonOperand { field: "j".into() }));
        assert_eq!(is_null(Expr::Value(Scalar::Int(1))).check(&typed_fields(), true), Err(ExprError::IsNullNeedsAnOperand));
        assert_eq!(is_null(eq(field("t"), field("t"))).check(&typed_fields(), true), Err(ExprError::IsNullNeedsAnOperand));
        let null_row = row(&[("t", Scalar::Null)]);
        let text_row = row(&[("t", Scalar::Text("x".into()))]);
        assert!(is_null(field("t")).eval(&null_row, &user()) && !is_null(field("t")).eval(&text_row, &user()));
        assert!(is_null(field("t")).eval(&Row::new(), &user()), "a missing field is null");
        assert!(!is_null(Expr::User("id".into())).eval(&Row::new(), &user()));
        assert_eq!(is_null(field("t")).to_sql(&user()), ("(\"t\" IS NULL)".to_string(), vec![]));
        assert_eq!(is_null(field("t")).node_count(), 2);
        assert_eq!(is_null(field("t")).row_fields().into_iter().collect::<Vec<_>>(), ["t"]);
    }
```

Change the other unit tests that build `Eq(x, Value(Null))` as "is null" to `IsNull(x)` (`check_rejects_an_unknown_field_and_a_user_node_in_a_filter`, `in_json_form_round_trips` (the list `["draft",null,1]` becomes `["draft",2,1]`), `check_messages_use_the_names_of_the_json_form` (the expected text does not change; the variant does), `check_allows_in_on_every_kind_but_json…` (the list has no `Null`)). Do not change a test that states the two-valued meaning (`null_is_two_valued`, `eq_and_ne_are_null_safe`, `in_is_true_when…`): Task 5 changes those. Where such a test calls `check` on a tree with a null literal, it must not; it calls only `eval`.

`crates/ferrobase-data/tests/order.rs`: `window_range` for `asc`/`first` with an end value is `Or([IsNull(Field(f)), Lte(Field(f), Value(end))])`, and with a null end is `IsNull(Field(f))` (change the asserted trees; the guard of Task 1 stays as it is).

`crates/ferrobase-data/tests/schema.rs`: a compiled schema whose rule holds `{"state":{"_in":["a",null]}}` is refused, and the message names the collection, the rule and `a list cannot hold null`; a row rule whose `_on` holds `{"kind": null}` is refused, and the message names the collection, the rule and `a pair of "_on" cannot hold a null literal`.

`crates/ferrobase-data/tests/expr_differential.rs`: add `IsNull` to the generator, so that the next task has it:

```rust
/// `IsNull` of a column of `fields`, or with `allow_user` of a user value.
fn is_null(fields: &[&'static str], allow_user: bool) -> BoxedStrategy<Expr> {
    let mut options: Vec<BoxedStrategy<Expr>> = Vec::new();
    if !fields.is_empty() {
        options.push(proptest::sample::select(fields.to_vec()).prop_map(|f| Expr::Field(f.to_string())).boxed());
    }
    if allow_user {
        options.push(Just(Expr::User("id".to_string())).boxed());
    }
    proptest::strategy::Union::new(options).prop_map(|operand| Expr::IsNull(Box::new(operand))).boxed()
}
```

and in `tree_over`, in the branch where `fields` is not empty: `prop_oneof![6 => comparisons, 2 => in_list(fields), 1 => is_null(fields, allow_user)]`. The branch for empty `fields` stays as it is (comparisons only). The properties of the file stay; they pass, because the engine is two-valued and `IsNull` is `IS NULL`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data`
Expected: it does not compile: `Expr::IsNull`, `ExprError::NullLiteral` are not found.

- [ ] **Step 3: Write the code** (the Files list and the table "Rules"). The compiler names each `match` on `Expr` that lacks the new arm, in each crate: give each one the arm that the table states, or for a walk of the tree the arm of `Not`. In `wire.rs`, `read_operator`:

```rust
        "_is_null" => match value {
            Json::Literal(Scalar::Bool(true)) => Ok(Expr::IsNull(left_box())),
            Json::Literal(Scalar::Bool(false)) => Ok(Expr::Not(Box::new(Expr::IsNull(left_box())))),
            _ => Err(r#""_is_null" takes true or false"#.into()),
        },
```

`read_literals` (the doc becomes "literals, no `null`, at most `MAX_LITERALS`"):

```rust
    items
        .iter()
        .map(|item| match item {
            Json::Literal(Scalar::Null) => Err(r#"a list cannot hold null: use "_is_null""#.to_string()),
            Json::Literal(literal) => Ok(literal.clone()),
            _ => Err(message()),
        })
        .collect()
```

`read_exists`: `Expr::Value(Scalar::Null) => return Err(NULL_PAIR.into()),` before the arm for `Expr::Value(literal)`, with `pub(crate) const NULL_PAIR: &str = r#"a pair of "_on" cannot hold a null literal: compare with a field of the row or a user value"#;` in `rule.rs`, which `RowRule::check` also uses.

`write_condition`:

```rust
        Expr::Not(inner) => match &**inner {
            Expr::In(left, literals) => write_in(left, literals, "_nin"),
            Expr::IsNull(operand) => write_is_null(operand, false),
            _ => Ok(serde_json::json!({ "_not": write_condition(inner)? })),
        },
        Expr::IsNull(operand) => write_is_null(operand, true),
```

```rust
/// `{left: {"_is_null": value}}`; the operand is a field or a user value.
fn write_is_null(operand: &Expr, value: bool) -> Result<serde_json::Value, String> {
    match operand {
        Expr::Masked { .. } => Err(MASKED.into()),
        Expr::Field(name) if !short_name_ok(name) => Err(NOT_VALID.into()),
        Expr::User(key) if !USER_KEYS.contains(&key.as_str()) => Err(NOT_VALID.into()),
        Expr::Field(_) | Expr::User(_) => write_entry(operand, "_is_null", serde_json::Value::Bool(value)),
        _ => Err(NOT_VALID.into()),
    }
}
```

`write_comparison`: replace the last `match` by `if matches!(right, Expr::Value(Scalar::Null)) { return Err("a comparison with null has no JSON form".into()); }` and `write_entry(left, operator, write_operand(right)?)`. `write_in`: `if literals.iter().any(|literal| matches!(literal, Scalar::Null)) { return Err("a list with null has no JSON form".into()); }`.

In `check_names`, the null check is one function for the six comparisons:

```rust
            Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
                a.check_names(fields, allow_user)?;
                b.check_names(fields, allow_user)?;
                let operator = self.operator();
                if [a, b].into_iter().any(|operand| matches!(**operand, Expr::Value(Scalar::Null))) {
                    return Err(ExprError::NullLiteral { operator: operator.into() });
                }
                // then, for the four orderings only, today's check of a bool, enum or relation field
```

- [ ] **Step 4: Change each Rust fixture** that `grep -rnE '_n?in"?: ?\[[^]]*null|"_on".*null' /Users/nas/code/ferrobase-null/crates --include='*.rs' --include='*.json'` finds, and each test that builds `Expr::Eq(.., Value(Null))` or `Expr::Ne(.., Value(Null))` as an is-null test and passes it to `check`, `check_filter`, a query or the wire writer. Rules: `{"f":{"_in":[v, null]}}` becomes `{"_or":[{"f":{"_in":[v]}},{"f":{"_is_null":true}}]}` when the test needs the null rows, else the null goes; the number of `#[test]` functions and of assertions of each file does not go down; a test whose point was "null is allowed in a list" keeps its point as "null is refused in a list", with the message. List each changed fixture in the report.

- [ ] **Step 5: Run the checks**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace --no-fail-fast` and the three last commands of the Global Constraints; then `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase && cd client && pnpm exec vitest run`.
Expected: all pass. `grep -rn "NullOrdering" crates` finds nothing.

- [ ] **Step 6: Commit**

```bash
git add crates
git commit -m "feat(data): IsNull node; null is refused as a literal in a list, a pair and a comparison"
```

---

### Task 5: The engine: three-valued `eval` and `to_sql`, and the proofs

**Files:**
- Modify: `crates/ferrobase-data/src/expr.rs` (`Truth`, `eval`, `eval_condition`, `operand`, `Sql::kind`, `equal_sql`, `comparison_sql`, `condition_sql`, the doc comments of the enum; the unit tests; `equal` is removed; the new `pair_equal_sql`)
- Modify: `crates/ferrobase-data/src/rule_sql.rs` (`pair_sql` calls `pair_equal_sql`; no other change)
- Modify: `crates/ferrobase-data/tests/exists.rs` (the model's `same` is null-safe by its own code)
- Create: `crates/ferrobase-data/tests/support/two_valued.rs`
- Modify: `crates/ferrobase-data/tests/expr_differential.rs` (the three-valued properties, and the proof "never allows more"; it stays one file, because the proof needs its generators, and a shared module would have items that one test crate does not use)
- Modify: `client/tests/collection.test.ts` (the known-limit test becomes the agreement test)

**Interfaces:**
- Consumes: Task 4's `Expr::IsNull` and the `is_null` generator.
- Produces: `pub fn eval(&self, row: &Row, user: &User) -> bool` (unchanged signature; true only for true); `pub fn to_sql(&self, user: &User) -> (String, Vec<Scalar>)` (unchanged signature; the SQL is `1`, `0` or `NULL`); `pub(crate) fn equal_sql(left: &Sql, right: &Sql) -> Sql` (unchanged signature; `NULL` when a side is null); `pub(crate) fn pair_equal_sql(left: &Sql, right: &Sql) -> Sql` (the null-safe equality of an `_on` pair: `1` or `0`, never `NULL`; the result of today's `equal_sql`). Test helpers: `truth` and `eval_two_valued` (table "Names that the tasks share").

**The engine (spec 3.1 and section 5):**

```rust
/// The value of a condition: the three values of SQL. Only `True` lets a row match or a user pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Truth {
    True,
    False,
    Unknown,
}

impl Truth {
    fn of(value: bool) -> Truth {
        if value { Truth::True } else { Truth::False }
    }

    fn not(self) -> Truth {
        match self {
            Truth::True => Truth::False,
            Truth::False => Truth::True,
            Truth::Unknown => Truth::Unknown,
        }
    }

    /// False when a part is false; else unknown when a part is unknown; else true. True for no part.
    fn all(parts: impl Iterator<Item = Truth>) -> Truth {
        let mut result = Truth::True;
        for part in parts {
            match part {
                Truth::False => return Truth::False,
                Truth::Unknown => result = Truth::Unknown,
                Truth::True => {}
            }
        }
        result
    }

    /// True when a part is true; else unknown when a part is unknown; else false. False for no part.
    fn any(parts: impl Iterator<Item = Truth>) -> Truth {
        Truth::all(parts.map(Truth::not)).not()
    }
}
```

```rust
    /// True only when the condition is true: unknown is "not true". A tree that `check` rejects for its
    /// shape or size is not true: it fails closed.
    #[must_use]
    pub fn eval(&self, row: &Row, user: &User) -> bool {
        self.check_shape().is_ok() && self.eval_condition(row, user) == Truth::True
    }

    fn eval_condition(&self, row: &Row, user: &User) -> Truth {
        // The two values of a comparison; `None` when one is null, or is a json value (which `check` refuses).
        let operands = |a: &Expr, b: &Expr| match (a.operand(row, user), b.operand(row, user)) {
            (Some(x), Some(y)) if !matches!(x, Scalar::Null) && !matches!(y, Scalar::Null) => Some((x, y)),
            _ => None,
        };
        let compared = |a: &Expr, b: &Expr, accept: fn(Option<Ordering>) -> bool| {
            operands(a, b).map_or(Truth::Unknown, |(x, y)| Truth::of(accept(compare(&x, &y))))
        };
        match self {
            Expr::Eq(a, b) => compared(a, b, |o| o == Some(Ordering::Equal)),
            Expr::Ne(a, b) => compared(a, b, |o| o != Some(Ordering::Equal)),
            Expr::Lt(a, b) => compared(a, b, |o| o == Some(Ordering::Less)),
            Expr::Lte(a, b) => compared(a, b, |o| matches!(o, Some(Ordering::Less | Ordering::Equal))),
            Expr::Gt(a, b) => compared(a, b, |o| o == Some(Ordering::Greater)),
            Expr::Gte(a, b) => compared(a, b, |o| matches!(o, Some(Ordering::Greater | Ordering::Equal))),
            Expr::In(a, literals) => match a.operand(row, user) {
                None | Some(Scalar::Null) => Truth::Unknown,
                Some(x) => Truth::any(literals.iter().map(|literal| match literal {
                    Scalar::Null => Truth::Unknown,
                    literal => Truth::of(compare(&x, literal) == Some(Ordering::Equal)),
                })),
            },
            Expr::IsNull(a) => a.operand(row, user).map_or(Truth::Unknown, |x| Truth::of(matches!(x, Scalar::Null))),
            Expr::And(items) => Truth::all(items.iter().map(|item| item.eval_condition(row, user))),
            Expr::Or(items) => Truth::any(items.iter().map(|item| item.eval_condition(row, user))),
            Expr::Not(inner) => inner.eval_condition(row, user).not(),
            Expr::Field(_) | Expr::User(_) | Expr::Value(_) | Expr::Masked { .. } => Truth::False,
        }
    }
```

In `operand`, the `Masked` arm reads the field only when `rule.eval_condition(row, user) == Truth::True`.

SQL:

| Part | Text |
|---|---|
| `Sql::kind` | `(CASE typeof({x}) WHEN 'integer' THEN 'n' WHEN 'real' THEN 'n' WHEN 'null' THEN NULL ELSE typeof({x}) END)` |
| `Eq` (`equal_sql`) | `({kind a} = {kind b} AND {a} COLLATE BINARY = {b} COLLATE BINARY)` |
| `Ne` | `(NOT <Eq>)` (no change of text) |
| An ordering | `({kind a} = {kind b} AND {a} COLLATE BINARY <op> {b} COLLATE BINARY)` |
| `In`, not empty | the `OR` of the `Eq` of each literal (no change of text) |
| `In`, empty | `(CASE WHEN {a} IS NULL THEN NULL ELSE 0 END)` |
| `IsNull` | `({a} IS NULL)` |
| `And`, `Or`, `Not` | SQLite's own, as today; `(1)` and `(0)` for the empty lists |
| `Masked` operand | `(CASE WHEN {rule} THEN {column} ELSE NULL END)` (no change: `CASE WHEN NULL` takes `ELSE`) |

`comparison_sql` then has one form of `join` (`[&left_kind, &right_kind, &left, &right]`); remove the branch on `'null'`. Each template is a constant text with `{}` marks; each value is bound.

Why it is right: for two operands that are not null the kinds are text values, so the result is that of today. For a null operand its kind is `NULL`, the kind test is `NULL`, and `NULL AND x` is `NULL` or `0`; `x` is `NULL` too (a comparison with `NULL`), so the result is `NULL`.

- [ ] **Step 1: Write the failing tests**

`crates/ferrobase-data/tests/expr_differential.rs`. Replace `from_sqlite`, `from_query_sql` and `both`, and add `truth`:

```rust
/// The three values of `expr` on a row, read through the public `eval`: `Some(true)`, `Some(false)`, and `None` for unknown.
fn truth(expr: &Expr, row: &Row, user: &User) -> Option<bool> {
    let negated = Expr::Not(Box::new(expr.clone()));
    match (expr.eval(row, user), negated.eval(row, user)) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
        (true, true) => panic!("a condition and its negation are both true: {expr:?}"),
    }
}

/// A value that SQLite gave for a condition: 1, 0 or NULL. Panics for another value.
fn sql_truth(answer: Option<i64>, text: &str) -> Option<bool> {
    match answer {
        None => None,
        Some(0) => Some(false),
        Some(1) => Some(true),
        Some(other) => panic!("the SQL gave {other}: {text}"),
    }
}

/// What SQLite gives for `expr` on the one row of `db`.
fn from_sqlite(db: &rusqlite::Connection, expr: &Expr, user: &User) -> Option<bool> {
    let (sql, params) = expr.to_sql(user);
    let answer: Option<i64> =
        db.query_row(&format!("SELECT {sql} FROM x"), rusqlite::params_from_iter(params.iter()), |row| row.get(0)).unwrap();
    sql_truth(answer, &sql)
}

/// The value that `eval` and SQLite give for `expr` on the table's stored row.
fn both(expr: &Expr, table: &Table) -> (Option<bool>, Option<bool>) {
    let (db, row) = stored(table);
    let user = user_of(table);
    (truth(expr, &row, &user), from_sqlite(&db, expr, &user))
}
```

`from_query_sql` returns `sql_truth(answer, &text)` the same way. The properties:

```rust
proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// Spec section 9, proof 2 (the Rust pair): for each tree and each row, with nulls, `eval` and the SQL of
    /// `to_sql` give the same one of three values.
    #[test]
    fn eval_agrees_with_sqlite_on_each_of_three_values(expr in expr(), table in table()) {
        let (from_eval, from_sqlite) = both(&expr, &table);
        prop_assert_eq!(from_sqlite, from_eval, "expr: {:?}", expr);
    }

    /// Where a result is used (spec 3.2): "true" in Rust is exactly `IS 1` in SQL, and a `WHERE` keeps the same rows.
    #[test]
    fn a_where_keeps_the_row_exactly_when_eval_is_true(expr in expr(), table in table()) {
        let (db, row) = stored(&table);
        let user = user_of(&table);
        let (sql, params) = expr.to_sql(&user);
        let kept: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM x WHERE {sql}"), rusqlite::params_from_iter(params.iter()), |r| r.get(0))
            .unwrap();
        prop_assert_eq!(kept == 1, expr.eval(&row, &user), "expr: {:?}", expr);
    }

    /// The table of spec 3.1, row by row, on a random column and a random literal that is not null.
    #[test]
    fn the_rules_of_section_3_1_hold_in_both_evaluators(column in 0usize..8, literal in scalar(), op in 0u8..6, table in table()) {
        prop_assume!(!matches!(literal, Scalar::Null));
        let is_null = matches!(table.cells[column], Scalar::Null);
        let field = || Expr::Field(FIELDS[column].to_string());
        let value = || Expr::Value(literal.clone());
        let unknown = (None, None);

        // A comparison where one operand is null is unknown, on each side and with each operator.
        prop_assert_eq!(both(&comparison(op, field(), Expr::Value(Scalar::Null)), &table), unknown);
        prop_assert_eq!(both(&comparison(op, Expr::Value(Scalar::Null), value()), &table), unknown);
        let compared = both(&comparison(op, field(), value()), &table);
        prop_assert_eq!(compared.0.is_none(), is_null);
        prop_assert_eq!(compared.0, compared.1);
        // `_neq` is the opposite of `_eq`, or both are unknown.
        let (eq, _) = both(&comparison(0, field(), value()), &table);
        let (ne, _) = both(&comparison(1, field(), value()), &table);
        prop_assert_eq!(ne, eq.map(|eq| !eq));
        // A field against itself: unknown when null, else equal.
        prop_assert_eq!(both(&comparison(0, field(), field()), &table).0, if is_null { None } else { Some(true) });
        // `_is_null` is never unknown.
        let test = Expr::IsNull(Box::new(field()));
        prop_assert_eq!(both(&test, &table), (Some(is_null), Some(is_null)));
        prop_assert_eq!(both(&Expr::Not(Box::new(test)), &table), (Some(!is_null), Some(!is_null)));
        // `_in`: unknown on a null field, also with an empty list; else true or false.
        for literals in [vec![], vec![literal.clone()]] {
            let (in_list, in_sql) = both(&Expr::In(Box::new(field()), literals), &table);
            prop_assert_eq!(in_list.is_none(), is_null);
            prop_assert_eq!(in_list, in_sql);
        }
        prop_assert_eq!(both(&Expr::In(Box::new(field()), vec![]), &table).0, if is_null { None } else { Some(false) });
    }

    /// `_and`, `_or` and `_not` follow the table of spec 3.1 over the values of their parts.
    #[test]
    fn and_or_and_not_combine_three_values(parts in proptest::collection::vec(expr(), 0..4), table in table()) {
        let (db, row) = stored(&table);
        let user = user_of(&table);
        let values: Vec<Option<bool>> = parts.iter().map(|part| truth(part, &row, &user)).collect();
        let and = if values.contains(&Some(false)) { Some(false) } else if values.contains(&None) { None } else { Some(true) };
        let or = if values.contains(&Some(true)) { Some(true) } else if values.contains(&None) { None } else { Some(false) };
        for (tree, expected) in [(Expr::And(parts.clone()), and), (Expr::Or(parts.clone()), or)] {
            prop_assert_eq!(truth(&tree, &row, &user), expected);
            prop_assert_eq!(from_sqlite(&db, &tree, &user), expected);
            let negated = Expr::Not(Box::new(tree));
            prop_assert_eq!(truth(&negated, &row, &user), expected.map(|value| !value));
            prop_assert_eq!(from_sqlite(&db, &negated, &user), expected.map(|value| !value));
        }
    }
}
```

Remove `null_is_two_valued_in_both_evaluators`. Keep `in_is_the_or_of_eq_with_each_literal` with three values (`both(&Expr::Not(..))` is `(eval.map(|v| !v), sql.map(|v| !v))`). In the two masked properties, compare `Option<bool>` values (`truth(&masked, ..)` in place of `masked.eval(..)`); their statements do not change. Add to the masked property the rule of spec 3.2 for `Masked`:

```rust
        // A field is shown only when its read rule is true: an unknown rule hides it.
        for (column, rule) in FIELDS.iter().zip(&rules) {
            let shown = collection.visible_fields(&row, &user).contains(column);
            prop_assert_eq!(shown, rule.as_ref().is_none_or(|rule| truth(rule, &row, &user) == Some(true)));
        }
```

`crates/ferrobase-data/tests/support/two_valued.rs`: the copy of today's evaluator. Make it from `git show d5812a9:crates/ferrobase-data/src/expr.rs`: the items `Kind`, `kind`, `compare_int_real`, `compare_numbers`, `compare`, `user_value`, `equal`, and the bodies of `operand` and `eval_condition`, as free functions over the public `Expr`, `Row`, `Scalar`, `User`. Permitted changes, and no other: the `#[expect]` attribute keeps its reason; `operand` has no `Masked` arm (`Expr::Masked { .. } => panic!("the proof makes no masked operand")`); one new arm, `Expr::IsNull(a) => operand(a, row, user).is_some_and(|x| kind(&x) == Kind::Null)` (what `Eq(a, Value(Null))` gave); the entry point is

```rust
//! The two-valued evaluator of the server before three-valued logic (commit d5812a9), kept as the reference of
//! the proof "the change never allows more" (spec section 3.3). Do not change it to follow the engine.

/// What `Expr::eval` gave before the change, for a tree that passes `check_shape`.
pub fn eval_two_valued(expr: &Expr, row: &Row, user: &User) -> bool {
    eval_condition(expr, row, user)
}
```

The proof of spec 3.3 goes at the end of `crates/ferrobase-data/tests/expr_differential.rs`, with `#[path = "support/two_valued.rs"] mod two_valued;` at the top of the file (the form that `tests/aggregate_differential.rs` uses for its model):

```rust
// ---- The change never allows more (null design, section 3.3) ----
//
// For each tree with no null literal, each row and each user: when the new result is true, the two-valued
// result of before is true. So a filter only loses rows, and an access rule can deny more and cannot allow more.
// This is the proof for a pure tree: a row rule without `_exists`, and each field rule. `tests/exists.rs` has
// the proof for a rule with `_exists`. A filter on a field with a read rule is outside the claim (spec 3.3).

/// True when the tree holds a null literal, which `check` refuses.
fn has_null_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(value) => matches!(value, Scalar::Null),
        Expr::Field(_) | Expr::User(_) | Expr::Masked { .. } | Expr::IsNull(_) => false,
        Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
            has_null_literal(a) || has_null_literal(b)
        }
        Expr::In(_, literals) => literals.iter().any(|literal| matches!(literal, Scalar::Null)),
        Expr::And(items) | Expr::Or(items) => items.iter().any(has_null_literal),
        Expr::Not(inner) => has_null_literal(inner),
    }
}

/// A rule tree (with user values) that holds no null literal.
fn checked_tree() -> impl Strategy<Value = Expr> {
    tree(true).prop_filter("no null literal", |expr| !has_null_literal(expr))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn a_tree_that_is_true_now_was_true_before(expr in checked_tree(), table in table()) {
        let (_db, row) = stored(&table);
        let user = user_of(&table);
        if expr.eval(&row, &user) {
            prop_assert!(two_valued::eval_two_valued(&expr, &row, &user), "allowed only after the change: {:?}", expr);
        }
    }

    /// The step of the proof in spec 3.3: the two engines agree on each tree whose new value is not unknown.
    #[test]
    fn the_two_engines_agree_where_the_new_value_is_not_unknown(expr in checked_tree(), table in table()) {
        let (_db, row) = stored(&table);
        let user = user_of(&table);
        if let Some(now) = truth(&expr, &row, &user) {
            prop_assert_eq!(two_valued::eval_two_valued(&expr, &row, &user), now, "{:?}", expr);
        }
    }
}

/// The generator must make trees that are true, false and unknown, and trees that were true and are unknown
/// now: a proof over trees that are never true, or that never lose a row, would pass and prove nothing.
#[test]
fn the_generator_of_the_proof_reaches_each_case() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut now_true, mut now_false, mut unknown, mut lost, mut seen) = (0, 0, 0, 0, 0);
    while seen < 2000 {
        let expr = tree(true).new_tree(&mut runner).unwrap().current();
        if has_null_literal(&expr) {
            continue;
        }
        seen += 1;
        let table = table().new_tree(&mut runner).unwrap().current();
        let (_db, row) = stored(&table);
        let user = user_of(&table);
        match truth(&expr, &row, &user) {
            Some(true) => now_true += 1,
            Some(false) => now_false += 1,
            None => {
                unknown += 1;
                lost += usize::from(two_valued::eval_two_valued(&expr, &row, &user));
            }
        }
    }
    assert!(now_true >= 100 && now_false >= 100 && unknown >= 50 && lost >= 10, "{now_true} {now_false} {unknown} {lost}");
}
```

If proptest stops `checked_tree` for too many rejected trees, add a generator that makes no null literal (a copy of `operand` and `in_list` without `Scalar::Null`) and use it in `checked_tree`; do not lower the number of cases. If `the_generator_of_the_proof_reaches_each_case` does not reach a count, write the four counts in the report and change the generator's weights, not the assertion; a count of zero is a defect of the generator.

Then one fixed test in the same file, for the behavior that spec 3.3 states for a filter on a field with a read rule: `a_filter_on_a_masked_field_can_match_more_and_shows_no_value`. A collection with `owner` (text, can be null) and `secret`, whose read rule is `Ne(Field("owner"), User("id"))`; the row `{owner: null, secret: "s"}`; the filter `IsNull(Field("secret"))`. Assert:
- `two_valued::eval_two_valued(&rule, &row, &user)` is `true` and `rule.eval(&row, &user)` is `false`: the field was shown before and is hidden now;
- `collection.visible_fields(&row, &user)` does not contain `secret`, and `collection.project(&row, &user)` has no key `secret`: the value is hidden;
- `collection.masked_filter(&filter).eval(&row, &user)` is `true`: the filter matches now;
- the same filter through `collection.query_sql` (the helper `from_query_sql`) gives `Some(true)`: SQL agrees.

The comment says: this is not an access gain; the row rule decides which rows the user reads, and Task 6 (test M3) shows on a real server that no row outside the read rule appears.

`pair_equal_sql` and its tests. In `expr.rs`, beside `equal_sql`:

```rust
/// The equality of a pair of `_on` in an `_exists`: 1 or 0, never NULL. Two nulls are equal, and a null does not
/// equal a value; values that are not null compare as in `equal_sql`. A pair does not mean the same as `_eq`:
/// `_exists` is never unknown, so `_not` of it must not become true because a pair with a null stopped matching.
pub(crate) fn pair_equal_sql(left: &Sql, right: &Sql) -> Sql {
    comparison_sql(left, right, "({} IS {} AND {} IS {})")
}
```

The kind of a null operand is `NULL` after this task, and `NULL IS NULL` is `1`, so the result is today's result of `equal_sql` (`'null' = 'null' AND NULL IS NULL`). In `rule_sql.rs`, `pair_sql`: the last arm becomes `_ => pair_equal_sql(other, &value),` and the `use` line imports `pair_equal_sql` in place of `equal_sql`. `plain` and the `Side::Null` arm keep `IS`.

Failing tests for it, written before the code:
- unit test in `expr.rs`, `pair_equal_sql_is_null_safe_and_never_null`: for the pairs of bound values (null, null), (null, `1`), (`"a"`, null), (`1`, `1.0`), (`"a"`, `"a"`), (`"a"`, `1`), (`true`, `1`), run `SELECT <sql>` in `rusqlite::Connection::open_in_memory()` with the values bound; expect `1, 0, 0, 1, 1, 0, 1`, each read as `i64` (a `NULL` fails the read).
- `tests/exists.rs`: the fixed tests `null_equals_null_on_either_side_and_on_both`, `a_pair_of_one_storage_class_is_plain_is_and_another_pair_is_guarded_or_false` and the property test of the file must pass with no change of an expected row. Change only the model: `same` must not depend on `_eq`, which is unknown for a null now:

```rust
/// The equality of a pair: null-safe. Two nulls are the same; else the crate's `eq` on the two literals.
fn same(a: &Scalar, b: &Scalar, user: &User) -> bool {
    match (a, b) {
        (Scalar::Null, Scalar::Null) => true,
        _ => eq(Expr::Value(a.clone()), Expr::Value(b.clone())).eval(&Row::new(), user),
    }
}
```

  The model's `RuleTree::Condition` arm keeps `expr.eval(..)`; Task 6 makes the model three-valued.

`crates/ferrobase-data/src/expr.rs`, unit tests: replace `eq_and_ne_are_null_safe`, `ordering_with_null_is_false`, `null_is_two_valued` and the null lines of `in_is_true_when_the_field_equals_a_literal_by_the_rule_of_eq` by tests that state the three-valued meaning on fixed rows: each row of the table of spec section 2 (`Not(Eq(f, "x"))`, `Not(In(f, ["x", "y"]))`, `Eq(f, g)` with two nulls, `Not(Gt(f, 1))`, `Not(And([Eq(f, "x"), Eq(g, 1)]))` with `g` 1, `Not(Or([Eq(f, "x"), Eq(g, 2)]))` with `g` 1) is `false` on a row where `f` is null, and its SQL in a one-row table (use `rusqlite::Connection::open_in_memory`, as `tests/expr_differential.rs` does, or assert only `eval` here and let the differential test hold the SQL). `a_comparison_with_a_json_value_is_false` becomes `a_condition_on_a_json_value_is_not_true_under_each_number_of_not`: for `Eq`, `Lt`, `IsNull` of the json field and for `Not` of each, `eval` is `false` (D13). `in_sql_binds_each_literal_and_an_empty_list_is_false`: the empty list is `("(CASE WHEN \"t\" IS NULL THEN NULL ELSE 0 END)", [])`. `eval_and_to_sql_fail_closed_on_a_tree_that_check_rejects` stays as it is.

`client/tests/collection.test.ts`: the known-limit test becomes the agreement test of spec section 9, proof 1. Its table gets one column less (`tanstack` only), and the assertion is `expect(fromServer, name).toEqual(kept)` and `expect(shown, name).toEqual(kept)`:

```ts
    // Spec section 9, proof 1 of the null design: for each form of its section 2, the rows of the subscription's
    // snapshot equal the rows that TanStack DB keeps.
    it('on a null field the server sends exactly the rows that TanStack DB keeps, for each form of the null design', async () => {
        const run = await wordsOnBoth()
        const wheres: [string, WordWhere, string[]][] = [
            ['not(eq(f, v))', (word) => not(eq(word.value, 'x')), ['w5', 'w6']],
            ['inArray(f, [v, null])', (word) => inArray(word.value, ['x', null]), ['w1', 'w3']],
            ['not(inArray(f, [..]))', (word) => not(inArray(word.value, ['x', 'y'])), ['w6']],
            ['not(inArray(f, [v, null])): D1', (word) => not(inArray(word.value, ['x', null])), ['w5', 'w6']],
            ['eq(f, null)', (word) => eq(word.value, null), []],
            ['not(eq(f, null))', (word) => not(eq(word.value, null)), []],
            ['eq(f, g), both null', (word) => eq(word.user, word.value), []],
            ['not(eq(f, g))', (word) => not(eq(word.user, word.value)), ['w1', 'w5', 'w6']],
            ['not(gt(f, v))', (word) => not(gt(word.value, 'x')), ['w1', 'w3', 'w6']],
            ['not(and(..)) with an unknown part', (word) => not(and(eq(word.user, 'ann'), eq(word.value, 'x'))), ['w5', 'w6']],
            ['not(or(..)) with an unknown part', (word) => not(or(eq(word.user, 'bea'), eq(word.value, 'x'))), ['w6']],
            ['not(not(eq(f, v)))', (word) => not(not(eq(word.value, 'x'))), ['w1', 'w3']],
            ['isNull', (word) => isNull(word.value), ['w2', 'w4']],
            ['not(isNull)', (word) => not(isNull(word.value)), ['w1', 'w3', 'w5', 'w6']],
            ['or(not(eq), isNull)', (word) => or(not(eq(word.value, 'x')), isNull(word.value)), ['w2', 'w4', 'w5', 'w6']],
        ]
        expect(wheres.length).toBeGreaterThan(0)
        for (const [name, where, expected] of wheres) {
            const { kept, fromServer, shown } = await run(where)
            expect(kept, name).toEqual(wordIds(expected))
            expect(fromServer, name).toEqual(kept)
            expect(shown, name).toEqual(kept)
        }
    })
```

(`w1` ann/x, `w2` ann/null, `w3` null/x, `w4` null/null, `w5` bea/y, `w6` cat/''. `not(eq(f, g))`: `w1` ann≠x true, `w5` true, `w6` true; the other rows have a null.) Change the comment of the agreement test above it: it no longer says that the forms differ.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test expr_differential`
Expected: FAIL. `the_rules_of_section_3_1_hold_in_both_evaluators` fails: a comparison with a null operand is `(Some(false), Some(false))`, not unknown. `the_generator_of_the_proof_reaches_each_case` fails with `unknown` 0. `eval_agrees_with_sqlite_on_each_of_three_values` can pass, because the two old evaluators agree with each other. Keep the output in the report.

- [ ] **Step 3: Write the engine** (the code and the SQL table above). Change the doc comments of `Expr` (`Eq`: "Unknown when a side is null; values of two kinds are not equal"; `Ne`: "the opposite of `Eq` when no side is null"; `In`: "unknown on a null field; an empty list is false on a field that is not null"; `Not`: "unknown stays unknown"), of `equal_sql`, `condition_sql` ("1, 0 or NULL"), `to_sql`, and the module doc.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data`
Expected: `expr_differential` and the unit tests of `expr.rs` pass. Other tests of the crate can fail now, because their expected rows follow the two-valued meaning (`tests/exists.rs`, `tests/database.rs`, `tests/order_differential.rs`, `tests/aggregate_differential.rs`, `tests/dependent.rs`, `tests/delta.rs`, `tests/masked_query.rs`). For each failure decide by the spec: when the test's model computes the filter with its own two-valued code, change the model to use `Expr::eval`; when the expected rows are a literal list, compute the new list by the table of spec 3.1 and say so in a comment. `tests/exists.rs` must pass with only the change of `same` above: a failure there that comes from a pair is a defect of `pair_equal_sql` or of `pair_sql`, not an expectation to change. If its property test fails because the model's `Not` over a `Condition` is two-valued (`!model(..)` of an unknown condition), make `model` return `Option<bool>` in this task, as Task 6, E1 describes. Do the same for `crates/ferrobase-sync/tests` and `crates/ferrobase/tests`. List each changed expectation in the report, with the reason. The number of tests and assertions of each file does not go down.

- [ ] **Step 5: Run every check**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace --no-fail-fast`; the three last commands of the Global Constraints; `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase && cd client && pnpm exec vitest run && pnpm exec tsc --noEmit`.
Expected: all pass, and the agreement test of `collection.test.ts` among them. `grep -n "fn equal\b" crates/ferrobase-data/src/expr.rs` finds nothing.

- [ ] **Step 6: Commit**

```bash
git add crates client/tests/collection.test.ts
git commit -m "feat(data): a condition is true, false or unknown in eval and in SQL"
```

---

### Task 6: Rules with `_exists`, and each place outside the engine

**Files:**
- Modify: `crates/ferrobase-data/src/rule_sql.rs` (doc comments only: the module doc, the docs of `to_sql` and `to_candidate_sql`)
- Modify: `crates/ferrobase-data/src/database.rs` (`rule_passes`; the doc of `delta_statement` and `changed_rows`)
- Modify: `crates/ferrobase-data/src/schema.rs` (the docs of `masked_filter`, `filter_sql`, `visible_fields`: "when its read rule is true")
- Modify: `crates/ferrobase-data/src/rule.rs` (the doc of `Exists`: "A pair is null-safe: a null matches a null, and a null does not match a value. A pair does not mean the same as `_eq`; a null literal in a pair is refused")
- Create: `crates/ferrobase-sync/tests/null_rules.rs`
- Test: `crates/ferrobase-data/tests/exists.rs`, `tests/delta.rs`, `tests/masked_query.rs`; `client/tests/aggregate.test.ts`, `client/tests/rules.test.ts`

**Interfaces:**
- Consumes: Task 5's engine, `pair_equal_sql`, and `eval_two_valued` of `tests/support/two_valued.rs`.
- Produces: no new name. `RowRule::to_sql` and `to_candidate_sql` keep their signatures; their SQL is `1`, `0` or `NULL` (the doc says so; today it says "0 or 1, never NULL").

**Rules (spec 3.1 `_exists`, 3.2, section 5):**

| Place | Today | New |
|---|---|---|
| `plain` (a pair whose two sides have one storage class) | `(o."f" COLLATE BINARY IS <operand>)` | no change: null-safe (D2) |
| `pair_sql`, `Side::Null` (a bound null: a candidate's field that is null) | `plain` | no change: it matches a null of the other table |
| `pair_sql`, guarded | `equal_sql` (two-valued) | `pair_equal_sql` (done in Task 5): the result of today |
| `exists_sql` | `(EXISTS (SELECT 1 …))` | no change: `EXISTS` is `1` or `0`, and a pair is `1` or `0` |
| `exists_sql`, `exclude` | `o."id" IS NOT ?` | no change: an id is never null, and this is not a condition of the tree |
| `tree_sql` | `AND`, `OR`, `NOT` | no change of text: a `Condition` part can be `NULL`, an `Exists` part cannot |
| `rule_passes` | `Some(1)` true, `Some(0)` false, else a `storage` error | `Some(1)` true; `Some(0)` and `None` false; another value a `storage` error (D9) |
| `changed_rows` | `visible.unwrap_or(0) == 0` is "not visible" | no change of code; the comment says that `NULL` (unknown) is "not visible" |
| `Database::condition` | `(<rule>) AND (<filter>)` in a `WHERE` | no change |
| `CheckedAggregate::statement` | the condition in a `WHERE` | no change |
| `query_sql`, the masked column | `CASE WHEN <rule> THEN … ELSE NULL END` | no change |

A place that needs "not true" writes `(condition) IS NOT 1`, never `NOT (condition)` (spec section 5). After this task no place outside `expr.rs` and `rule_sql.rs` negates a condition in SQL: assert it with the grep of Step 5.

- [ ] **Step 1: Write the failing tests**

`crates/ferrobase-data/tests/exists.rs`:
Add `#[path = "support/two_valued.rs"] mod two_valued;` at the top of the file.

- E1, the model becomes three-valued, and a second model gives the result of before:

```rust
/// The model: an exists scans the other table's rows in Rust. `None` is unknown. `condition` gives the value of
/// a pure condition. An exists is never unknown, and its pairs are null-safe (`same`).
fn model_with(
    tree: &RuleTree,
    row: &Cells,
    tables: &BTreeMap<&str, &[Cells]>,
    user: &User,
    condition: &dyn Fn(&Expr, &Row, &User) -> Option<bool>,
) -> Option<bool> {
    let part = |item: &RuleTree| model_with(item, row, tables, user, condition);
    match tree {
        RuleTree::Condition(expr) => condition(expr, &to_row(row), user),
        RuleTree::Exists(node) => {
            let operand = |operand: &Operand| match operand {
                Operand::Field(name) => row.get(name).cloned().unwrap_or(Scalar::Null),
                Operand::User(UserValue::Id) => text(user.id.as_str()),
                Operand::User(UserValue::Role) => text(&user.role),
                Operand::Value(value) => value.clone(),
            };
            Some(
                tables[node.collection.short()]
                    .iter()
                    .any(|other| node.pairs.iter().all(|(column, op)| same(other.get(column).unwrap_or(&Scalar::Null), &operand(op), user))),
            )
        }
        RuleTree::And(items) => {
            let parts: Vec<_> = items.iter().map(part).collect();
            if parts.contains(&Some(false)) { Some(false) } else if parts.contains(&None) { None } else { Some(true) }
        }
        RuleTree::Or(items) => {
            let parts: Vec<_> = items.iter().map(part).collect();
            if parts.contains(&Some(true)) { Some(true) } else if parts.contains(&None) { None } else { Some(false) }
        }
        RuleTree::Not(inner) => part(inner).map(|value| !value),
    }
}

/// The three values of a pure condition, read through the public `eval`.
fn truth(expr: &Expr, row: &Row, user: &User) -> Option<bool> {
    match (expr.eval(row, user), Expr::Not(Box::new(expr.clone())).eval(row, user)) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
        (true, true) => panic!("a condition and its negation are both true: {expr:?}"),
    }
}

/// The rule's value with three-valued conditions: what the server gives now.
fn model(tree: &RuleTree, row: &Cells, tables: &BTreeMap<&str, &[Cells]>, user: &User) -> Option<bool> {
    model_with(tree, row, tables, user, &truth)
}

/// The rule's value before the change: two-valued conditions, and the same exists.
fn model_before(tree: &RuleTree, row: &Cells, tables: &BTreeMap<&str, &[Cells]>, user: &User) -> bool {
    model_with(tree, row, tables, user, &|expr, row, user| Some(two_valued::eval_two_valued(expr, row, user))) == Some(true)
}
```

  The two property tests of the file keep their statements; `filter(|row| model(..))` becomes `filter(|row| model(..) == Some(true))`, and the candidate test compares with `== Some(true)` the same way.
- E2, the proof of spec 3.3 for a rule with `_exists` (new property in the same `proptest!` block; `rule_tree` already puts `Not` over an exists and over a pure condition, with weights of its own: read it, and if `Not` over an exists is not made, add that case to the generator):

```rust
    /// Spec 3.3 for a row rule with `_exists`, and with `_not` over `_exists`: each note that the rule lets the
    /// user read now, it let the user read before. So does the candidate form, for a new row.
    #[test]
    fn a_rule_with_exists_never_allows_more(
        tree in rule_tree(&["members", "projects"]),
        user in calling_user(),
        members in table("members", "m", 0..=4),
        notes in table("notes", "n", 1..=4),
        projects in table("projects", "p", 0..=2),
        new in cells("notes"),
    ) {
        let (schema, conn) = populated(&members, &notes, &projects);
        let rule = rule(tree.clone());
        let tables = BTreeMap::from([("members", members.as_slice()), ("notes", notes.as_slice()), ("projects", projects.as_slice())]);
        let allowed_before: Vec<String> = notes
            .iter()
            .filter(|row| model_before(&tree, row, &tables, &user))
            .map(|row| match &row["id"] { Scalar::Text(id) => id.clone(), other => panic!("{other:?}") })
            .collect();
        for id in matching(&conn, &schema, &rule, &user) {
            prop_assert!(allowed_before.contains(&id), "allowed only after the change: {} by {:?}", id, tree);
        }
        let mut cells = BTreeMap::from([("id".to_string(), text(&test_id("c")))]);
        cells.extend(NOTE_COLUMNS[1..].iter().map(ToString::to_string).zip(new));
        if candidate(&conn, &schema, &rule, &user, &to_row(&cells)) {
            prop_assert!(model_before(&tree, &cells, &tables, &user), "a new row allowed only after the change: {:?}", tree);
        }
    }
```

  And a fixed test that the generator reaches the cases, `the_exists_proof_reaches_not_over_exists_and_null_pairs`: with `TestRunner::deterministic()`, draw 500 trees and tables as the property does; count the draws where the tree holds `Not` over an `Exists`, the draws where a pair's two values are both null for some note and some other row, and the draws where `model` is `None` while `model_before` is true. Assert each count is at least 10. If a count is lower, change the generator's weights, not the assertion.
- E3, fixed, the bookings example of spec 3.3: `bookings_with_a_null_hour_stay_denied`. Use the tables of the file: the rule `Not(Exists(members, [(project, Field(project)), (level, Field(rank))]))` as "no stored row has the same room and hour", with `project` as the room and `level`/`rank` as the hour. Stored member `{project: p1, level: null}`. The candidate note `{project: p1, rank: null}`: `candidate(..)` is `false` (denied), and `model_before` is `false`. The candidate `{project: p1, rank: 2}`: `true`. The comment names the example and spec 3.3.
- E4, fixed, the ban list: `a_ban_with_a_null_pair_value_denies_before_and_after`. The read rule `Not(Exists(members, [(user, User(Id)), (project, Field(project))]))` as "the user has no ban for the note's project". Stored member `{user: alice, project: null}`; notes `{project: null}` and `{project: p1}`. `matching(..)` for alice is the note of `p1` only; `model_before` is `false` for the null note and `true` for the other; for bob, `matching(..)` is the two notes.
- E5: `null_equals_null_on_either_side_and_on_both`, the plain-pair test and the index test (`a_plain_pair_lets_the_exists_use_an_index_of_the_other_table`) pass with no change. Do not change an expected row or an expected SQL text of a pair in this task.

`crates/ferrobase-sync/tests/null_rules.rs` (real server, `test_support`). The file starts a server for each rule; `schema(rule)` builds the compiled schema text from constant parts and the rule's JSON text:

```rust
//! The table of section 4 of the null design, each row as a rule on a real server: for a row where the field is
//! null the rule denies, and the rewritten rule of the table allows. Also the places that read a condition's
//! result outside the engine: a field read rule, a field write rule, a rule with `_exists` for a new row, a
//! live aggregate, the change feed and the delta.
use ferrobase_data::{Hooks, HooksFactory, NoHooks, QueryError, User, WriteError};
use ferrobase_sync::test_support::{Client, TestServer, start, test_id};
use serde_json::{Value, json};

fn no_hooks() -> HooksFactory {
    Box::new(|| Box::new(NoHooks) as Box<dyn Hooks>)
}

fn alice() -> User {
    User { id: test_id("alice").into(), role: "member".into() }
}

/// One collection, `things`, whose fields can all be null. Each user creates; `rule` is the read rule and the update rule.
fn schema(rule: &str) -> String {
    format!(
        r#"{{"formatVersion":3,"collections":{{"things":{{"fields":{{
            "owner":{{"type":"text","required":false}},"locked":{{"type":"bool","required":false}},
            "state":{{"type":"text","required":false}},"a":{{"type":"text","required":false}},
            "b":{{"type":"text","required":false}},"title":{{"type":"text","required":false}}}},
            "indexes":[],"rules":{{"read":{rule},"create":{{}},"update":{rule},"delete":{{}}}}}}}}}}"#
    )
}

/// A server with the rule, and the row `t1`, where each field is null.
async fn serve(rule: &str) -> TestServer {
    let server = start(&schema(rule), no_hooks()).await;
    server.write_as(&alice(), json!([{"op": "insert", "collection": "notes/things", "row": {"id": test_id("t1")}}])).unwrap();
    server
}

fn retitle() -> Value {
    json!([{"op": "update", "collection": "notes/things", "id": test_id("t1"), "set": {"title": "new"}}])
}

fn readable(server: &TestServer) -> Result<usize, QueryError> {
    server.rows_of(&alice(), "notes/things", &Value::Null).map(|rows| rows.len())
}

/// Each row of the table that changes: its name, the rule, and the rewritten rule, as the JSON that the builder compiles.
const TABLE: [(&str, &str, &str); 4] = [
    (
        "ne(row.owner, user.id)",
        r#"{"owner":{"_neq":{"_user":"id"}}}"#,
        r#"{"_or":[{"owner":{"_is_null":true}},{"owner":{"_neq":{"_user":"id"}}}]}"#,
    ),
    (
        "not(eq(row.locked, true))",
        r#"{"_not":{"locked":{"_eq":true}}}"#,
        r#"{"_or":[{"locked":{"_is_null":true}},{"locked":{"_eq":false}}]}"#,
    ),
    (
        "not(inList(row.state, ['done']))",
        r#"{"state":{"_nin":["done"]}}"#,
        r#"{"_or":[{"state":{"_is_null":true}},{"state":{"_nin":["done"]}}]}"#,
    ),
    (
        "eq(row.a, row.b), both null",
        r#"{"a":{"_eq":{"_field":"b"}}}"#,
        r#"{"_or":[{"a":{"_eq":{"_field":"b"}}},{"_and":[{"a":{"_is_null":true}},{"b":{"_is_null":true}}]}]}"#,
    ),
];

#[tokio::test]
async fn each_rule_of_section_4_denies_a_row_with_a_null_field_and_its_rewritten_form_allows() {
    for (name, rule, rewritten) in TABLE {
        let denied = serve(rule).await;
        assert_eq!(readable(&denied).unwrap(), 0, "{name}: the read rule");
        let error = denied.write_as(&alice(), retitle()).unwrap_err();
        assert!(matches!(error, WriteError::RuleDenied { op: "update", .. }), "{name}: {error:?}");
        let allowed = serve(rewritten).await;
        assert_eq!(readable(&allowed).unwrap(), 1, "{name}: the rewritten read rule");
        allowed.write_as(&alice(), retitle()).unwrap();
    }
}

/// The last row of the table: `eq(row.owner, user.id)` denies a row with a null owner, as before the change.
#[tokio::test]
async fn eq_with_the_user_denies_a_null_owner_as_before() {
    let server = serve(r#"{"owner":{"_eq":{"_user":"id"}}}"#).await;
    assert_eq!(readable(&server).unwrap(), 0);
    assert!(matches!(server.write_as(&alice(), retitle()).unwrap_err(), WriteError::RuleDenied { op: "update", .. }));
}
```

If `WriteError::RuleDenied` has other field names, read them in `crates/ferrobase-data/src/database.rs` (`fn allow`) and match those. On the two-valued engine of before, the first assertion of each row fails, because the rule allows the null row. The table has no rule with a user id as text, so no id goes into a rule.

More tests in the same file. Each uses a schema constant of its own, written as `field_read.rs` writes `SCHEMA`:

| Test | Server and data | Assert |
|---|---|---|
| R3 (Review Focus 3) `a_rule_with_exists_and_an_unknown_part_denies_a_new_row_with_rule_denied` | `members(project, user)`; `tasks(project, state)` with `create: {"_and":[{"_exists":{"_collection":"members","_on":{"project":{"_field":"project"},"user":{"_user":"id"}}}},{"state":{"_neq":"done"}}]}`; alice is a member of `p1` | an insert of a task `{project: "p1"}` (state null) over the wire gets `ok: false`, `error.code` `"rule_denied"` (not `"storage"`); with `state: "open"` it gets `ok: true` |
| R4 (Review Focus 5) `a_field_write_rule_on_a_null_field_denies_a_change_of_the_field` | `docs(state, title)` with `title.write: {"state":{"_neq":"locked"}}`; a doc with `state` null | an update of `title` gets `rule_denied`, and the message names the field `title`; after an update of `state` to `"open"` the same update of `title` passes |
| M1 (spec 9.9) `a_filter_on_a_hidden_field_matches_only_with_is_null` | `staff` of `field_read.rs` (`salary` readable by the owner) with two rows | for bob, a `sub` of `{"salary":{"_neq":10}}` gets no row of alice; `{"salary":{"_is_null":true}}` gets alice's row, with no key `salary`; for alice, `{"salary":{"_neq":5}}` gets her row |
| M2 (Review Focus 4) `a_hidden_field_under_not_gives_no_row` | the same | for bob: `{"_not":{"salary":{"_gt":5}}}`, `{"salary":{"_nin":[1]}}` and `{"_not":{"salary":{"_eq":10}}}` each get no row of alice |
| M3 (spec 3.3, the filter on a masked field) `is_null_on_a_field_hidden_by_an_unknown_rule_matches_only_rows_of_the_read_rule` | `papers(owner, team, secret)`; row read rule `{"team":{"_eq":"a"}}`; `secret.read: {"owner":{"_neq":{"_user":"id"}}}`; rows `r1 {team: a, owner: null, secret: s1}`, `r2 {team: b, owner: null, secret: s2}`, `r3 {team: a, owner: bob, secret: s3}` | for alice, a `sub` with `{"secret":{"_is_null":true}}` gets `r1` only (before the change: no row); the row of `r1` has no key `secret`; `r2` is not sent (the read rule); a `sub` with no filter gets `r1` without `secret` and `r3` with `secret` |
| B1 (spec 3.3, bookings) `a_second_booking_with_a_null_hour_is_denied` | `bookings(room, hour)` with `create: {"_not":{"_exists":{"_collection":"bookings","_on":{"room":{"_field":"room"},"hour":{"_field":"hour"}}}}}`; a stored booking `{room: "A"}` (hour null) | an insert of `{room: "A"}` over the wire gets `rule_denied`; an insert of `{room: "A", hour: 9}` gets `ok: true`, and a second `{room: "A", hour: 9}` gets `rule_denied` |
| A1 (spec 9.8) `a_live_aggregate_counts_by_the_three_valued_filter` | `items(f)` with 5 rows: `f` is `"x"`, `"y"`, `"y"`, null, null | an `agg` with `where: {"_not":{"f":{"_eq":"x"}}}` and `count` gives 2; a `sub` with the same `where` gets 2 rows; after an update of one null row to `"z"`, the aggregate's next frame gives 3 (wait on the `aggChange` frame, as `tests/aggregates.rs` does) |
| C1 (Review Focus 2) `a_row_whose_field_becomes_null_leaves_a_live_subscription_and_comes_back` | `items(f)`; a `sub` with `{"f":{"_neq":"x"}}`; a row with `f` `"y"` | an update to `f: null` sends `change` with `event: "delete"` and the row's id, then `commit`; an update to `f: "y"` sends `event: "insert"` |
| C2 (Review Focus 2) `a_delta_after_a_reconnect_puts_a_row_whose_filter_became_unknown_in_deletes` | the same; the client disconnects, the row gets `f: null`, the client sends `hello` with `resume` and the `sub` with `since` | the `delta` frame has the id in `deletes` and not in `rows` (use the helpers of `tests/reconnect.rs`) |
| C3 `the_same_for_a_dependent_collection` | C1 on a collection whose read rule has `_exists` (the path through `diff` and `query_ids`) | the same frames as C1 |

`crates/ferrobase-data/tests/delta.rs`: one test, `a_changed_row_whose_condition_is_unknown_is_not_visible`: a row that changed after `since`, with the filter `Not(Eq(Field(f), "x"))` and `f` null: `query_delta` (the function that the file tests) gives its id in the ids of the rows that do not match, and reads no field of it.

`client/tests/aggregate.test.ts` (real server, spec 9.8 from the client): on `kinds/words` with the rows of `wordsOnBoth`, `ferrobaseAggregate` with `where: (word) => not(eq(word.value, 'x'))` and `count()`; the live query `not(eq(word.value, 'x'))` over the same collection. Assert: the aggregate's count equals `view.toArray.length` (2). Use the aggregate helper of the file.

`client/tests/rules.test.ts` (real server): no new case if the file only repeats the Rust table. Add one case that goes through the builder: in `client/tests/fixtures/rules/schema.ts` add a collection `locks` with `fields: { locked: bool(), title: text() }` and `rules: { read: () => and(), create: () => and(), update: (row) => not(eq(row.locked, true)), delete: () => and() }`, and a collection `locks2` with the update rule `(row) => or(isNull(row.locked), eq(row.locked, false))`. The test: an update of a row with `locked` null is rejected with `rule_denied` in `locks`, and settles in `locks2`. The migration of the fixture package is made by the suite's global setup, as for the other fixture collections; check `tests/global-setup.ts` and follow what it does for `tickets`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test exists --test delta && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-sync --test null_rules`
Expected: R3 fails with the code `storage` (`a rule condition gave None, not 0 or 1`); the property tests of `exists.rs` do not compile until the model changes. The other tests (the table of section 4, E2 to E5, M1 to M3, B1, A1, C1, C2, `delta.rs`) pass already after Task 5: say so in the report. They pin places that need no change of code, and the pair semantics that must not change.

- [ ] **Step 3: Write the code** (the table "Rules"). `rule_sql.rs` gets no change of code. Its module doc says: "A pair is null-safe: a null matches a null (`IS`). A pair does not mean the same as `Expr::Eq`, which is unknown for a null. A condition part of the tree is 1, 0 or NULL; an exists part is 1 or 0." In `database.rs`, `rule_passes`:

```rust
            match value {
                Some(1) => Ok(true),
                // 0 is false and NULL is unknown: both are "not true", so the rule denies.
                Some(0) | None => Ok(false),
                Some(other) => Err(WriteError::Storage(format!("a rule condition gave {other}, not 0, 1 or NULL"))),
            }
```

- [ ] **Step 4: Run the tests and see them pass**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace --no-fail-fast`
Expected: PASS. No expectation about a pair changes in this task. A test that fails because a pair with a null stopped matching shows a defect of the code: fix the code.

- [ ] **Step 5: Run every check**

Run: the three last commands of the Global Constraints; `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase && cd client && pnpm exec vitest run && pnpm exec tsc --noEmit`; then
`grep -rnE '"\(?NOT |NOT \{|NOT \(\{' /Users/nas/code/ferrobase-null/crates/ferrobase-data/src /Users/nas/code/ferrobase-null/crates/ferrobase-sync/src --include='*.rs'`
Expected: all pass. The grep finds a `NOT` of a condition only in `expr.rs` (`Ne`, `Not`) and `rule_sql.rs` (`tree_sql`); say what each other hit is (`IS NOT ?` of `exclude`, DDL text).

- [ ] **Step 6: Commit**

```bash
git add crates client/tests
git commit -m "feat(data): an unknown rule denies on each path; an exists pair stays null-safe"
```

---

### Task 7: The shared proofs: three evaluators agree, and the fold equals TanStack DB

**Files:**
- Modify: `crates/ferrobase-data/tests/expr_differential.rs` (the vectors test, at the end of the file)
- Create: `crates/ferrobase-data/tests/fixtures/null_vectors.json` (written by the test)
- Create: `client/tests/null-vectors.test.ts`
- Create: `client/tests/null-fold.test.ts`
- Modify: `client/tests/collection.test.ts` (one test: random trees against the real server)

**Interfaces:**
- Consumes: the generators `tree`, `table`, `stored`, `user_of` and the helpers `truth`, `from_sqlite` of `tests/expr_differential.rs` (Tasks 4 and 5); `holds`, `toWire`, `translateWhere` (Task 2); the engine (Task 5).
- Produces: `null_vectors.json`, a JSON list. Each item:

```json
{ "tree": { "not": { "eq": [{ "field": "t" }, { "value": "a" }] } }, "wire": { "_not": { "t": { "_eq": "a" } } }, "row": { "t": null, "n": 3, "r": 0.5, "b": true, "d": 0, "e": "a", "p": "…", "q": "…" }, "truth": null }
```

`tree` is the client's tree form. `wire` is `write_condition` of the same tree. `row` is the stored row as JSON. `truth` is `true`, `false` or `null` (unknown).

- [ ] **Step 1: Write the Rust test** at the end of `crates/ferrobase-data/tests/expr_differential.rs` (spec section 9, proof 2). Add `write_condition` to the file's `use ferrobase_data::{..}` line and `use serde_json::json;` (when the file does not have them):

```rust
// ---- The shared vectors of the three evaluators (null design, section 9, proof 2) ----
//
// `Expr::eval`, the SQL of `Expr::to_sql` in SQLite, and the client's `holds`. The test makes 400 vectors from
// a deterministic generator, checks that `eval` and SQLite agree on each, and compares them with the file that
// the client reads (`client/tests/null-vectors.test.ts`). To write the file after a change of the generator:
// `FERROBASE_WRITE_VECTORS=1 cargo test -p ferrobase-data --test expr_differential the_vectors_file`.

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/null_vectors.json");
const VECTORS: usize = 400;

/// The largest integer that a JavaScript number holds exactly.
const MAX_SAFE: i64 = 9_007_199_254_740_991;

/// True for a literal that the client's number holds exactly, so that the client evaluates the same value.
fn client_safe(value: &Scalar) -> bool {
    match value {
        Scalar::Int(int) => (-MAX_SAFE..=MAX_SAFE).contains(int),
        Scalar::Real(real) => real.is_finite(),
        Scalar::Null | Scalar::Bool(_) | Scalar::Text(_) => true,
    }
}

/// The tree in the client's form (`client/src/protocol.ts`, `Expr`); `None` for a tree that the client cannot hold.
fn client_tree(expr: &Expr) -> Option<serde_json::Value> {
    let pair = |name: &str, a: &Expr, b: &Expr| Some(json!({ name: [client_tree(a)?, client_tree(b)?] }));
    let list = |items: &[Expr]| items.iter().map(client_tree).collect::<Option<Vec<_>>>();
    match expr {
        Expr::Field(name) => Some(json!({ "field": name })),
        Expr::Value(value) if client_safe(value) => Some(json!({ "value": value })),
        Expr::Value(_) | Expr::User(_) | Expr::Masked { .. } => None,
        Expr::Eq(a, b) => pair("eq", a, b),
        Expr::Ne(a, b) => pair("ne", a, b),
        Expr::Lt(a, b) => pair("lt", a, b),
        Expr::Lte(a, b) => pair("lte", a, b),
        Expr::Gt(a, b) => pair("gt", a, b),
        Expr::Gte(a, b) => pair("gte", a, b),
        Expr::In(a, literals) if literals.iter().all(client_safe) => {
            Some(json!({ "in": [client_tree(a)?, literals.iter().map(|literal| json!({ "value": literal })).collect::<Vec<_>>()] }))
        }
        Expr::In(..) => None,
        Expr::IsNull(a) => Some(json!({ "isNull": client_tree(a)? })),
        Expr::And(items) => Some(json!({ "and": list(items)? })),
        Expr::Or(items) => Some(json!({ "or": list(items)? })),
        Expr::Not(inner) => Some(json!({ "not": client_tree(inner)? })),
    }
}

#[test]
fn the_vectors_file_holds_what_eval_and_sqlite_give() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let mut vectors = Vec::new();
    let mut counts = [0usize; 3];
    while vectors.len() < VECTORS {
        // A filter: no user value. A tree with a null literal or with two literals has no wire form; it is left out.
        let expr = tree(false).new_tree(&mut runner).unwrap().current();
        let table = table().new_tree(&mut runner).unwrap().current();
        let (Some(client), Ok(wire)) = (client_tree(&expr), write_condition(&expr)) else { continue };
        let (db, row) = stored(&table);
        let user = user_of(&table);
        let row_json = serde_json::to_value(&row).unwrap();
        // The client's row holds numbers: leave out a row with an integer that a JavaScript number cannot hold.
        if row.values().any(|value| Scalar::try_from(value).is_ok_and(|scalar| !client_safe(&scalar))) {
            continue;
        }
        let value = truth(&expr, &row, &user);
        assert_eq!(from_sqlite(&db, &expr, &user), value, "{expr:?}");
        counts[match value {
            Some(true) => 0,
            Some(false) => 1,
            None => 2,
        }] += 1;
        vectors.push(json!({ "tree": client, "wire": wire, "row": row_json, "truth": value }));
    }
    assert!(counts.iter().all(|count| *count >= 40), "true, false, unknown: {counts:?}");
    let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
    if std::env::var_os("FERROBASE_WRITE_VECTORS").is_some() {
        std::fs::write(FILE, &text).unwrap();
    }
    let on_disk = std::fs::read_to_string(FILE).unwrap_or_default();
    assert!(
        on_disk == text,
        "tests/fixtures/null_vectors.json is not what the generator gives; write it with FERROBASE_WRITE_VECTORS=1 and commit it"
    );
}
```

`Scalar` must serialize as plain JSON (it does: `tests/scalar_json.rs`).

- [ ] **Step 2: Run it and see it fail, then write the file**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test expr_differential the_vectors_file`
Expected: FAIL: `null_vectors.json is not what the generator gives` (the file does not exist).
Run: `FERROBASE_WRITE_VECTORS=1 CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-data --test expr_differential the_vectors_file`, then the first command again, two times.
Expected: PASS each time (the generator is deterministic: two runs give the same text). `python3 -c "import json;print(len(json.load(open('crates/ferrobase-data/tests/fixtures/null_vectors.json'))))"` prints `400`.

- [ ] **Step 3: Write the client's reader** `client/tests/null-vectors.test.ts`:

```ts
// The third evaluator of the null design's proof 2: `holds` gives, for each shared vector, the value that the
// server's `eval` and SQLite gave. `the_vectors_file_holds_what_eval_and_sqlite_give` in `crates/ferrobase-data/tests/expr_differential.rs` writes the file and keeps it current.
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { holds } from '../src/collection.ts'
import type { Expr, Scalar } from '../src/protocol.ts'
import { toWire } from '../src/wire.ts'

type Vector = { tree: Expr; wire: unknown; row: Record<string, Scalar>; truth: boolean | null }

const file = resolve(import.meta.dirname, '../../crates/ferrobase-data/tests/fixtures/null_vectors.json')
const vectors = JSON.parse(readFileSync(file, 'utf8')) as Vector[]

describe('the shared null vectors', () => {
    it('has 400 vectors, with each of the three values', () => {
        expect(vectors).toHaveLength(400)
        for (const value of [true, false, null]) {
            expect(vectors.filter((vector) => vector.truth === value).length).toBeGreaterThanOrEqual(40)
        }
    })

    it('holds gives true exactly for a true vector, and holds of its not gives true exactly for a false vector', () => {
        for (const [index, vector] of vectors.entries()) {
            expect(holds(vector.tree, vector.row), `vector ${index}`).toBe(vector.truth === true)
            expect(holds({ not: vector.tree }, vector.row), `not of vector ${index}`).toBe(vector.truth === false)
        }
    })

    it('toWire writes the wire form that the server writes for the same tree', () => {
        for (const [index, vector] of vectors.entries()) {
            expect(toWire(vector.tree), `vector ${index}`).toEqual(vector.wire)
        }
    })
})
```

Run: `cd /Users/nas/code/ferrobase-null/client && pnpm exec vitest run tests/null-vectors.test.ts`
Expected: PASS. A failure is a defect of `holds`, of `fold.ts` or of `toWire`: fix it there (not in the file, not in the test). One known source of a difference: a number against a boolean, and an integer against a real with the same value; `holds` must follow the server (`fold.ts`, `kindOf`).

- [ ] **Step 4: Write the fold property** `client/tests/null-fold.test.ts` (spec section 9, proof 4; no server):

```ts
// Proof 4 of the null design: for random `where` trees with null literals, the rows that `holds` keeps for the
// folded filter (`translateWhere`) are the rows that TanStack DB keeps for the `where` itself.
import { and, createCollection, createLiveQueryCollection, eq, gt, gte, inArray, isNull, localOnlyCollectionOptions, lt, lte, not, or } from '@tanstack/db'
import type { IR } from '@tanstack/db'
import { describe, expect, it } from 'vitest'
import { holds, translateWhere } from '../src/collection.ts'
import type { Scalar } from '../src/protocol.ts'

type Word = { id: string; a: string | null; b: string | null; n: number | null }
type Refs = { a: never; b: never; n: never }
type Where = (row: Refs) => IR.BasicExpression<boolean>

/** A small seeded generator (mulberry32), as in keys-property.test.ts. */
function random(seed: number): () => number {
    let state = seed >>> 0
    return () => {
        state = (state + 0x6d2b79f5) >>> 0
        let t = state
        t = Math.imul(t ^ (t >>> 15), t | 1)
        t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296
    }
}

const TEXTS = ['a', 'b', 'c'] as const
const NUMBERS = [1, 2, 3] as const

// Each row: two text fields and a number field; each can be null. 4 * 4 * 4 rows: every combination.
const ROWS: Word[] = [null, ...TEXTS].flatMap((a) =>
    [null, ...TEXTS].flatMap((b) => [null, ...NUMBERS].map((n) => ({ id: `${a}-${b}-${n}`, a, b, n })))
)

// The fields as IR references of one segment, the form that `translateWhere` reads.
const REFS = { a: new IR.PropRef(['a']), b: new IR.PropRef(['b']), n: new IR.PropRef(['n']) } as unknown as Refs

/** A random `where` and a text that names it. A text field meets only text and null; the number field only numbers and null. */
export function build(pick: () => number, depth: number): { where: Where; text: string } {
    const choose = <T>(items: readonly T[]): T => items[Math.floor(pick() * items.length)] as T
    const kind = depth === 0 ? choose(['compare', 'in', 'isNull'] as const) : choose(['compare', 'in', 'isNull', 'and', 'or', 'not', 'not'] as const)
    if (kind === 'and' || kind === 'or') {
        const parts = Array.from({ length: 1 + Math.floor(pick() * 3) }, () => build(pick, depth - 1))
        const join = kind === 'and' ? and : or
        return {
            where: (row) => (parts.length === 1 ? parts[0]!.where(row) : (join as (...args: IR.BasicExpression<boolean>[]) => IR.BasicExpression<boolean>)(...parts.map((part) => part.where(row)))),
            text: `${kind}(${parts.map((part) => part.text).join(', ')})`,
        }
    }
    if (kind === 'not') {
        const inner = build(pick, depth - 1)
        return { where: (row) => not(inner.where(row)), text: `not(${inner.text})` }
    }
    const field = choose(['a', 'b', 'n'] as const)
    const literals: readonly (Scalar)[] = field === 'n' ? [null, ...NUMBERS] : [null, ...TEXTS]
    if (kind === 'isNull') {
        return { where: (row) => isNull(row[field]), text: `isNull(${field})` }
    }
    if (kind === 'in') {
        const list = Array.from({ length: Math.floor(pick() * 4) }, () => choose(literals))
        return { where: (row) => inArray(row[field], list as never), text: `inArray(${field}, ${JSON.stringify(list)})` }
    }
    const operator = choose([eq, gt, gte, lt, lte] as const)
    // The other side: a literal (null among them), or for the two text fields the other text field.
    if (field !== 'n' && pick() < 0.25) {
        const other = field === 'a' ? 'b' : 'a'
        return { where: (row) => operator(row[field], row[other]), text: `${operator.name}(${field}, ${other})` }
    }
    const literal = choose(literals)
    const left = pick() < 0.2
    return {
        where: (row) => (left ? operator(literal as never, row[field]) : operator(row[field], literal as never)),
        text: left ? `${operator.name}(${JSON.stringify(literal)}, ${field})` : `${operator.name}(${field}, ${JSON.stringify(literal)})`,
    }
}

describe('the fold of a null literal', () => {
    it('keeps the rows that TanStack DB keeps, for 300 random trees with null literals', async () => {
        const local = createCollection(localOnlyCollectionOptions({ getKey: (row: Word) => row.id, initialData: ROWS }))
        let withNull = 0
        let underNot = 0
        for (let seed = 1; seed <= 300; seed++) {
            const { where, text } = build(random(seed), 3)
            const view = createLiveQueryCollection((q) => q.from({ row: local }).where(({ row }) => where(row as never)))
            await view.preload()
            const kept = view.toArray.map((row) => row.id).sort()
            // The IR of the same `where`, as the adapter gets it in `loadSubset`: a builder keeps an IR node that it gets.
            const tree = translateWhere(where(REFS))
            expect(tree, text).not.toBeNull()
            const folded = ROWS.filter((row) => holds(tree!, row as never)).map((row) => row.id).sort()
            expect(folded, `seed ${seed}: ${text}`).toEqual(kept)
            withNull += text.includes('null') ? 1 : 0
            underNot += /not\([^)]*null/.test(text) ? 1 : 0
        }
        expect(withNull).toBeGreaterThan(100)
        expect(underNot).toBeGreaterThan(30)
    })
})
```

`IR` is a value import here (`import { IR, … } from '@tanstack/db'`, as in `collection.test.ts`): remove the `import type { IR }` line. A TanStack DB builder returns an IR node that it gets as an argument unchanged (`toExpression`), so `where(REFS)` is the IR of the `where`.

Run: `cd /Users/nas/code/ferrobase-null/client && pnpm exec vitest run tests/null-fold.test.ts`
Expected: PASS. A failure names the seed and the tree. It is a defect of `translateWhere`, `fold.ts` or `holds`, or a fact of TanStack DB that Task 1 did not record: find which, fix the code, or stop and report when TanStack DB differs from spec section 3.

- [ ] **Step 5: Random trees against the real server** in `client/tests/collection.test.ts`, after the agreement test: move `random` and a `build` for the fields `user` and `value` of `kinds/words` (texts `'x'`, `'y'`, `''`, `'ann'`, `'bea'`; no number field) into `client/tests/null-trees.ts`, shared with `null-fold.test.ts`, and add:

```ts
    it('for 40 random where trees with null literals, the server sends exactly the rows that TanStack DB keeps', async () => {
        const run = await wordsOnBoth()
        let notEmpty = 0
        for (let seed = 1; seed <= 40; seed++) {
            const { where, text } = buildWordWhere(random(seed), 3)
            const { kept, fromServer, shown } = await run(where)
            expect(fromServer, `seed ${seed}: ${text}`).toEqual(kept)
            expect(shown, `seed ${seed}: ${text}`).toEqual(kept)
            notEmpty += kept.length > 0 ? 1 : 0
        }
        expect(notEmpty).toBeGreaterThan(10)
    })
```

A tree that folds to a constant with no field is a valid filter (`{}` or `{"_or": []}`): it stays in the run.

Run: `cd /Users/nas/code/ferrobase-null/client && pnpm exec vitest run tests/collection.test.ts -t "random where trees"`
Expected: PASS.

- [ ] **Step 6: Run the checks of the Global Constraints, then commit**

```bash
git add crates/ferrobase-data/tests client/tests
git commit -m "test: eval, SQLite and holds agree on shared vectors; the null fold equals TanStack DB"
```

---

### Task 8: The versions: protocol 5, schema format 4

**Files:**
- Modify: `crates/ferrobase-sync/src/protocol.rs:10-15` (`PROTOCOL_VERSION` 5, `MIN_PROTOCOL_VERSION` 5; the doc line of the versions gets "Version 4 used two values for null")
- Modify: `crates/ferrobase-data/src/schema.rs:19` (`FORMAT_VERSION` 4)
- Modify: `client/src/protocol.ts:14` (`PROTOCOL_VERSION = 5`), `client/src/schema.ts:63` and `:1079` (`formatVersion: 4`)
- Modify: `crates/ferrobase/core/schema.compiled.json`, `crates/ferrobase-sync/src/test_support.rs` (`CORE_SCHEMA`)
- Modify: each fixture and test with `"formatVersion": 3`, `formatVersion: 3`, or protocol `4` (about 54 and 15 files: `grep -rlE 'formatVersion"?: ?3' crates client e2e example tools` and `grep -rlE 'protocol"?: ?4|PROTOCOL_VERSION' crates client e2e`)
- Test: `crates/ferrobase-sync/tests/protocol.rs`, `crates/ferrobase-data/tests/schema.rs`, `client/tests/protocol.test.ts`, `client/tests/schema.test.ts`

**Interfaces:**
- Consumes: the meaning of Tasks 2 to 6.
- Produces: `ready.protocol` 5; a compiled schema with `formatVersion` 4. No reader for version 4 or format 3 (spec section 6).

- [ ] **Step 1: Write the failing tests.** `protocol.rs`: a `hello` with protocol 4 gets `unsupported_protocol` (change the test that asserts it for 3; keep its other assertions); a `hello` with 5 gets `ready` with `protocol: 5`. `schema.rs`: a compiled schema with `formatVersion` 3 is refused with the version message, which names 4. `protocol.test.ts`: `hello` sends protocol 5. `schema.test.ts`: the compiled schema has `formatVersion` 4.
- [ ] **Step 2: Run** `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase-sync --test protocol -p ferrobase-data --test schema`
Expected: the new assertions FAIL (`unsupported_protocol` is not sent for 4; format 3 is read).
- [ ] **Step 3: Change the four constants and each fixture.** Change a fixture's number only: no other text of a fixture changes in this task. Write `crates/ferrobase/core/schema.compiled.json` again with the project's command (`crates/ferrobase/tests/core.rs` names it: `./target/release/ferrobase schema print --core > crates/ferrobase/core/schema.compiled.json`, after a release build), and make `CORE_SCHEMA` of `test_support.rs` equal to it. Build the example's compiled output again the way `e2e/start-server.sh` and `client/tests/global-setup.ts` do it; commit no generated file that the repository does not already hold.
- [ ] **Step 4: Run every check**

Run, each with its full output in a file under the plan's workspace:
- the three last commands of the Global Constraints with `cargo test --workspace --no-fail-fast`
- `CARGO_HOME=$HOME/code/vendor/cargo cargo build --release -p ferrobase`
- `cd client && pnpm exec vitest run && pnpm exec tsc --noEmit && pnpm run test:react-native`
- `cd ../example && pnpm exec tsc --noEmit`
- `./target/release/ferrobase migrate check --app example` (from the worktree root)
- `cd e2e && pnpm exec tsc --noEmit && FERROBASE_E2E_PORT=4300 pnpm exec playwright test`

Expected: all pass. `grep -rnE 'formatVersion"?: ?3|"protocol": ?4|protocol: 4' crates client e2e example --include='*.rs' --include='*.ts' --include='*.tsx' --include='*.json'` finds only a test that sends an old number to see it refused (say what each hit is).

- [ ] **Step 5: Commit**

```bash
git add crates client e2e example
git commit -m "feat: protocol 5 and schema format 4 for three-valued null logic"
```

---

### Task 9: The documents

**Files:**
- Modify: `README.md` (sections "Rules", "Filters and rules as JSON", "Where Ferrobase differs from Hasura", "Aggregates", "Sync protocol": the version)
- Modify: `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md` (sections 5.5 and 20)
- Modify: `docs/specs/2026-12-04-null-three-valued-logic-design.md` (the status line; a new section 13, "Changes made during the build")
- Modify: `crates/ferrobase/tests/readme.rs`, `client/tests/readme-rules.test.ts` (only if a README example needs it)
- Modify: `client/src/collection.ts` (the header comment, item 5), `crates/ferrobase-data/src/order.rs` (the doc table of `window_range`), if an earlier task left a sentence about two values

**Interfaces:**
- Consumes: the facts file of Task 1 (the known limits of two kinds); the tests of Tasks 5 to 7 (the README names them).
- Produces: no code.

- [ ] **Step 1: Write the failing test.** In `crates/ferrobase/tests/readme.rs` (it reads JSON examples of the README; follow its style): each JSON line of the new table "Rules and null" (the column "Write this to keep the result of before") is read by `ferrobase_data::condition_from_str` without an error, and the README holds no line with `"_in": [` or `"_nin": [` whose list holds `null`. In `client/tests/readme-rules.test.ts`: the four rewritten rules of spec section 4, as a marked `ts` block of the "Rules" section, compile (`or(isNull(row.owner), ne(row.owner, user.id))` and the three others).

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test readme && cd client && pnpm exec vitest run tests/readme-rules.test.ts`
Expected: FAIL: the README has no such table and no such block.

- [ ] **Step 2: Write the README.**

- "Rules": a new part, "Rules and null". It says: a condition is true, false or unknown; a rule allows only when it is true; a comparison with a field that is null is unknown, and `not` of unknown is unknown. Then the table of spec section 4 (rule, result on a null field, what to write), with the builder form and the JSON form of each rewritten rule. Then: a field with `required: true` is never null; a field that the user cannot read is null in a filter. Then `exists`: it is never unknown, and a pair is null-safe (a null matches a null), so a pair does not mean the same as `eq`; the bookings example of spec 3.3 shows why. Then the filter on a field with a read rule (spec 3.3): it can match more of the rows that the user can already read, and the value stays hidden.
- "Filters and rules as JSON": the tables of keys and operators get the meaning of spec 3.1 (`_not`: "true becomes false, false becomes true, unknown stays unknown"; `_in`: "unknown on a field that is null"; `_is_null`: "never unknown; the only test for null"). The `_exists` paragraph: remove "`null` is also permitted"; say "a value is never a `null` literal. When the value of the row's field is null, the pair matches a null of the other collection". The list of refused forms: "A list of `_in` or `_nin` can hold `null`" becomes "`null` in a list of `_in` or `_nin` (`a list cannot hold null: use \"_is_null\"`), and `null` as a value of `_on` (`a pair of \"_on\" cannot hold a null literal: compare with a field of the row or a user value`)". The last paragraph (two literals) gets: "A comparison with a null literal in the `where` of a live query is unknown for each row. The client replaces it by a constant that gives the same rows: false under an even number of `not`, true under an odd number. A `null` in the list of `inArray` is removed. So `eq(row.parent, selectedId)` gives no row while `selectedId` is null."
- "Where Ferrobase differs from Hasura": the first sentence becomes "Ferrobase and Hasura use the three-valued logic of SQL." Remove the five rows about null from the table, and keep the rows `_eq: null`, the field against a field and the user value. Add the row "`null` in an `_in` list: refused | accepted, and can never match".
- Replace the paragraph "**Known limit.**" and its two lists by "**Null.** The server gives the same rows as TanStack DB 1.0.0-rc.1.6 for each `where`, also when a value is null. `client/tests/collection.test.ts`, `client/tests/null-fold.test.ts` and the shared vectors (`the_vectors_file_holds_what_eval_and_sqlite_give` in `crates/ferrobase-data/tests/expr_differential.rs`) prove it." Then "**Known limits.**" with the differences for values of two kinds from the facts file of Task 1 (one line each: the `where`, the server's rows, TanStack DB's rows), and: "Compare a field only with a value of its own kind."
- "Aggregates", `where`: "The filter follows the same three values: a row is counted only when the filter is true for it."
- "Sync protocol": version 5.

- [ ] **Step 3: Change the specs.** In `2026-12-04-sync-2b-keys-and-filter-spelling-design.md`: section 5.5 gets a first line "Replaced by `2026-12-04-null-three-valued-logic-design.md` (protocol 5). The text below is the meaning of protocol 4." and section 20's bullet about three-valued logic gets the same line; do not delete the old text. In the null spec: the status line becomes "built on the branch `null-logic`"; a new section 13, "Details fixed during the build", lists the decisions D7, D8, D9 and D13 of this plan, each with its reason in one or two sentences. The spec already agrees with D1 and D2 (the owner's rulings); do not change sections 3.3, 7.1 and 7.2.

- [ ] **Step 4: Run the checks**

Run: `cd /Users/nas/code/ferrobase-null && CARGO_HOME=$HOME/code/vendor/cargo cargo test -p ferrobase --test readme && cd client && pnpm exec vitest run tests/readme-rules.test.ts`; then the last commands of the Global Constraints; then
`grep -rnE "two values|two-valued|null equals null|Null equals null|known limit: on a null field" README.md client/src crates/*/src --include='*.md' --include='*.rs' --include='*.ts'`
Expected: the tests pass. The grep finds only `tests/support/two_valued.rs` references and sentences that state the meaning of before as history (say what each hit is; fix a comment that still states two values as today's meaning).

- [ ] **Step 5: Commit**

```bash
git add README.md docs crates client
git commit -m "docs: three-valued null logic in the README and the specs"
```

---

## Where each part of the spec is

| Spec | Task |
|---|---|
| 1, 2 (the goal; each form of the table) | 5 (agreement test), 7 (random trees) |
| 3.1 values | 5 (engine, `the_rules_of_section_3_1…`, `and_or_and_not…`, `pair_equal_sql`), 2 (`holds`), 6 (`_exists`: E1 to E5) |
| 3.2 where a result is used | 5 (`a_where_keeps_the_row…`, the masked property), 6 (rule paths, aggregate, feed, delta) |
| 3.3 never allows more | 5 (`a_tree_that_is_true_now_was_true_before`: pure row rules and field rules; `a_filter_on_a_masked_field_can_match_more_and_shows_no_value`), 6 (`a_rule_with_exists_never_allows_more`, E3 bookings, E4 ban list, M3, B1), D2 |
| 3.4 null is never a literal | 4 (reader, `check`, `RowRule::check`), 3 (rule builder), 5 (unchecked tree: D7) |
| 4 effects on rules; the README table | 6 (`null_rules.rs`, `rules.test.ts`), 9 |
| 5 the tree and the engine | 4, 5, 6 |
| 6 the wire form; versions | 4 (refusals), 8 (versions) |
| 7.1 filters | 2, 7 |
| 7.2 rules | 3 |
| 7.3 `holds` | 2, 7 |
| 7.4 ordered subscriptions | 1 (guards), 2 and 4 (the range builders: D15) |
| 8 what does not change | 1 (order guards stay green), 5 (the differential test keeps the rules for values that are not null) |
| 9 proofs 1 to 9 | 1: Task 5 and 7; 2: Task 5 and 7; 3: Task 5; 4: Task 7; 5: Task 6; 6: Tasks 3 and 4; 7: Task 1; 8: Task 6; 9: Task 6 |
| 10 what Task 1 must find out | 1 |
| 11, 12 | D1 to D15; nothing of section 12 is built |

## After the last task

A whole-branch review (the most capable model) with the Review Focus list and decision D2 in front of the reviewer, one fix pass, a scoped second review, then push, CI, and a pull request against `main`. The pull request text names decision D2 (a pair of `_on` is null-safe) first.
