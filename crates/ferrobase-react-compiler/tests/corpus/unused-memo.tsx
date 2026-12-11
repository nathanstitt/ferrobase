import { useMemo } from 'react'
export function Unused({ x }: { x: number }) {
    useMemo(() => x * 2, [x])
    return <p>{x}</p>
}
