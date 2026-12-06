import { useState } from 'react'

export function Suppressed({ initial }: { initial: number }) {
    // $FlowFixMe[react-rule-hook]
    const [value] = useState(initial)
    return <p>{value}</p>
}

export function Plain({ text }: { text: string }) {
    return <i>{text}</i>
}
