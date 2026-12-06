import { useEffect, useState } from 'react'
export function Title({ id }: { id: string }) {
    const [title, setTitle] = useState('')
    useEffect(() => { setTitle(`item ${id}`) }, [id])
    return <h1>{title}</h1>
}
