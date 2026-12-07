// A catch in a `useMemo` callback. The compiler inlines the callback into the hook, and memoises the object of the
// catch on the sentinel only: a later render with another error returns the first error's message.
import { useMemo } from 'react'

export function useParsed(text) {
    const result = useMemo(() => {
        try {
            return { ok: true, value: JSON.parse(text) }
        } catch (e) {
            return { ok: false, error: e.message }
        }
    }, [text])
    return result
}
