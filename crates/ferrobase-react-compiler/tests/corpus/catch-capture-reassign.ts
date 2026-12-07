import { useState } from 'react'

// The catch body assigns its parameter, and a closure reads it. The port's output would assign an undeclared name.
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
