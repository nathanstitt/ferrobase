/* eslint-disable react-hooks/exhaustive-deps */
import { useEffect, useState } from 'react'

export function Counter({ step }: { step: number }) {
    const [count, setCount] = useState(0)
    useEffect(() => {
        setCount((c) => c + step)
    }, [])
    return <p>{count}</p>
}

export function Label({ text }: { text: string }) {
    return <span>{text}</span>
}
