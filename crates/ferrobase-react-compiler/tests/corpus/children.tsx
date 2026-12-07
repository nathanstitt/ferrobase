import type { ReactNode } from 'react'
export function Frame({ children, wide }: { children: ReactNode; wide: boolean }) {
    const style = { width: wide ? 400 : 200 }
    return <div style={style}>{children}</div>
}
