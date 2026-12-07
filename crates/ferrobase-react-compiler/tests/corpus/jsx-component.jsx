import { useMemo } from 'react'

export default function Names({ people }) {
    const sorted = useMemo(() => [...people].sort(), [people])
    return (
        <ul>
            {sorted.map((name) => (
                <li key={name}>{name}</li>
            ))}
        </ul>
    )
}
