import { useRef } from 'react'
export function Bad() {
    const renders = useRef(0)
    renders.current += 1
    return <p>{renders.current}</p>
}
export function Good({ label }: { label: string }) {
    return <p>{label}</p>
}
