// A component and a constant in one file: no boundary of Fast Refresh (spec 11, rule 4).
export const LIMIT = 'LIMIT_ONE'

export function Mixed() {
    return <p data-testid="mixed">{`MIXED ${LIMIT}`}</p>
}
