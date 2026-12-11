export function Summary({ a, b }: { a: string; b: string }) {
    const parts: string[] = []
    parts.push(a)
    if (b) parts.push(b)
    const info = { count: 0 }
    info.count = parts.length
    return <p title={parts.join(' ')}>{info.count}</p>
}
