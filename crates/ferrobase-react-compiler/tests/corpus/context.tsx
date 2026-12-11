import { createContext, useContext } from 'react'
const Theme = createContext('light')
export function Themed({ label }: { label: string }) {
    const theme = useContext(Theme)
    return <p className={theme}>{label}</p>
}
