import { useState } from 'react'

function lock() {
    return { [Symbol.dispose]() {} }
}

export function Locked({ label }: { label: string }) {
    using held = lock()
    const [count] = useState(0)
    return <p>{label}{count}{String(held)}</p>
}

export function Plain({ text }: { text: string }) {
    return <i>{text}</i>
}
