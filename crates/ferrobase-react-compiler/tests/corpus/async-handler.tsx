import { useState } from 'react'
export function Loader({ url }: { url: string }) {
    const [text, setText] = useState('')
    const load = async () => {
        const response = await fetch(url)
        setText(await response.text())
    }
    return <button onClick={load}>{text}</button>
}
