/**
 * The version rule (spec section 11.4): of the row that the store holds and an incoming row with the same id,
 * the row with the higher `_version` wins; equal versions take the incoming row. With no stored row, the
 * incoming row wins. This is the one place of the rule: every frame type that writes a row uses it.
 */
export function applyVersionRule<R extends { _version: number }>(stored: R | undefined, incoming: R): R {
    if (stored !== undefined && stored._version > incoming._version) {
        return stored
    }
    return incoming
}
