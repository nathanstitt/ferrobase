// A catch in a `useMemo` callback that gives an element: the element of the catch is memoised on the sentinel only.
import { useMemo } from 'react'

export function A({ text }) {
    const view = useMemo(() => {
        try {
            return <p>{JSON.parse(text).a}</p>
        } catch (e) {
            return <p>{e.message}</p>
        }
    }, [text])
    return <div>{view}</div>
}
