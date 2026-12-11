import { useState } from 'react'

export function Comp() {
    const [count] = useState(0)
    return <p>{count}</p>
}

;(globalThis.__runs ??= []).push('Comp.jsx')
globalThis.__LAST = 1
