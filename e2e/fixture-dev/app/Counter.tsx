import { useState } from 'react'
import { label } from '../lib/label'

export function Counter() {
    const [count, setCount] = useState(0)
    return (
        <div>
            <button type="button" data-testid="inc" onClick={() => setCount(count + 1)}>
                inc
            </button>
            <span data-testid="count">{`count:${count}`}</span>
            <span data-testid="label">{label()}</span>
        </div>
    )
}
