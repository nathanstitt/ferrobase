import { useState } from 'react'
export function Sometimes({ on }: { on: boolean }) {
    if (on) {
        const [n] = useState(1)
        return <p>{n}</p>
    }
    return null
}
