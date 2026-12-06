import { useState } from 'react'

export function useConfirm(send: () => void) {
    const [, setKept] = useState<() => unknown>()
    const confirm = () => {
        try {
            send()
        } catch (error) {
            setKept(() => () => error)
        }
    }
    return confirm
}
