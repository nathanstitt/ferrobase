// `@ferrobase/client/filter`: the builder functions of a filter, the field references of server code, and the writer of
// the public filter JSON (spec section 6.10). The implementation is filter-core.ts, which imports nothing; this file
// exports only its public names, so the internal helpers of the schema module are not part of the package.
//
// The brand of a filter is not a security check: it finds an object that a builder function did not make. The server
// checks each filter against the schema.

export {
    and,
    eq,
    fieldRefs,
    filterAddress,
    gt,
    gte,
    inList,
    isFilter,
    isNull,
    lt,
    lte,
    ne,
    not,
    or,
    toFilterJson,
} from './filter-core.ts'
export type { FieldKind, FieldRef, Filter, Operand, OrderedOperand, OtherRef, RuleExpr, UserRef } from './filter-core.ts'
