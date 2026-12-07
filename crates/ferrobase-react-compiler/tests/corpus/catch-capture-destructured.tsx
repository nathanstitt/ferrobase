import { useState } from 'react'

// A destructured catch parameter: each of its bindings counts.
export function Report() {
    const [kept, setKept] = useState<() => unknown>()
    const run = () => {
        try {
            JSON.parse('x')
        } catch ({ name, message }) {
            setKept(() => () => message)
        }
    }
    return <p onClick={run}>{String(kept)}</p>
}
