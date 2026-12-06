import { useState } from 'react'

export function useFixed(id: string, live: string) {
    const [fixed, setFixed] = useState<{ id: string; way: string } | null>(null)
    if (fixed?.id === id) return fixed.way
    setFixed({ id, way: live })
    return live
}
