import { useState } from 'react'

// One function that is not compiled (its catch parameter is used in a closure) and one component that is.
export function useWrap(send: () => void) {
    const [, setKept] = useState<() => unknown>()
    const run = () => {
        try {
            send()
        } catch (error) {
            error = 'wrapped:' + String(error)
            setKept(() => () => error)
        }
    }
    return run
}

export function Hello({ name }: { name: string }) {
    const text = `Hello ${name}`
    return <p>{text}</p>
}
