import { useCallback, useMemo } from 'react'
export function Manual({ a, b, onPick }: { a: number; b: number; onPick: (n: number) => void }) {
    const sum = useMemo(() => a + b, [a, b])
    const pick = useCallback(() => onPick(sum), [onPick, sum])
    return <button onClick={pick}>{sum}</button>
}
