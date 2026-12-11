// A catch in a `useCallback` callback: the callback runs later and holds no memo block. The crate does not compile
// the hook all the same (the cost of its one catch rule).
import { useCallback } from 'react'

export function useSend(send, report) {
    return useCallback(() => {
        try {
            send()
        } catch (e) {
            report(e)
        }
    }, [send, report])
}
