// The events of a page that tell that a wait for the network can end: `online`, and a return to visible. React Native
// and Node have neither: the app makes the call itself there.

type Listen = (type: 'online' | 'visibilitychange', listener: () => void) => void

/** Calls `listener` at each of those events. The result ends the listening. */
export function onPageBack(listener: () => void): () => void {
    const page = globalThis as {
        addEventListener?: Listen
        removeEventListener?: Listen
        document?: { visibilityState?: string; addEventListener?: Listen; removeEventListener?: Listen }
    }
    const shown = () => {
        if (page.document?.visibilityState === 'visible') listener()
    }
    page.addEventListener?.('online', listener)
    page.document?.addEventListener?.('visibilitychange', shown)
    return () => {
        page.removeEventListener?.('online', listener)
        page.document?.removeEventListener?.('visibilitychange', shown)
    }
}
