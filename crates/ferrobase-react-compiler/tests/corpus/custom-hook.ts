import { useMemo, useState } from 'react'
export function useToggle(initial: boolean) {
    const [on, setOn] = useState(initial)
    const api = useMemo(() => ({ on, flip: () => setOn((v) => !v) }), [on])
    return api
}
