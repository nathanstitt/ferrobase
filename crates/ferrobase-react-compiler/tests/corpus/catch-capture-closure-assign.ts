import { useState } from 'react'

// Only the closure assigns the catch parameter.
export function useLater(send: () => void) {
    const [, setKept] = useState<() => unknown>()
    const run = () => {
        try {
            send()
        } catch (error) {
            setKept(() => () => {
                error = 'later'
                return error
            })
        }
    }
    return run
}
