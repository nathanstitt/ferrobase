// A route that exports a component and a constant: no boundary of Fast Refresh, and no module above it takes an update.
export const ROUTE_LIMIT = 'ROUTE_ONE'

export default function MixedRoute() {
    return <p data-testid="mixed-route">{ROUTE_LIMIT}</p>
}
