import { useState } from 'react'

// JSX in a `.js` file, as React Native apps write it.
export function Counter({ label }) {
    const [count, setCount] = useState(0)
    return (
        <button type="button" onClick={() => setCount(count + 1)}>
            {label}: {count}
        </button>
    )
}

export function lessThan(a, b) {
    return a < b
}
