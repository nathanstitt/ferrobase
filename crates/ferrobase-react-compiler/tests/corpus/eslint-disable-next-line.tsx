import { useState } from 'react'

// eslint-disable-next-line react-hooks/rules-of-hooks
export function Toggle({ initial }: { initial: boolean }) {
    const [on, setOn] = useState(initial)
    return <button onClick={() => setOn(!on)}>{on ? 'on' : 'off'}</button>
}
