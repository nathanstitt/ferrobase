import { useCallback } from 'react'

export function useWatch(source: { on: (f: () => void) => void }) {
    return useCallback(() => {
        let current: number | undefined
        const reset = () => {
            if (current == null) return
            current = undefined
        }
        source.on(reset)
    }, [source])
}
