// The JSON form of a filter and a rule, in Hasura's spelling: `{"owner": {"_eq": {"_user": "id"}}}`
// (spec section 5). The client keeps its tree (`Expr`, `RuleExpr`) inside and writes this form when it
// sends a filter or compiles a schema. The writer is `writeCondition` of filter-core.ts: the filter module of server
// code writes the same form, so there is one writer. Its rules and error texts are those of the Rust writer
// (`crates/ferrobase-data/src/wire.rs`, `write_condition`).

import { type Condition, type RuleExpr, writeCondition } from './filter-core.ts'
import type { Expr } from './protocol.ts'

export type { Condition } from './filter-core.ts'

/** The canonical form of a filter. Throws an Error for a tree that has no JSON form. */
export function toWire(expr: Expr): Condition {
    return writeCondition(expr, false)
}

/** The canonical form of a rule: `toWire`, `exists` with its `{ other }` pairs as `_exists`, and session values as `_session`. */
export function ruleToWire(rule: RuleExpr): Condition {
    return writeCondition(rule, true)
}
