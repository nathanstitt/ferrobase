import { useMemo } from 'react'

export function useDepth(ids: string[]) {
    return useMemo(() => {
        function depth(at: number): number {
            return at >= ids.length ? at : depth(at + 1)
        }
        return depth(0)
    }, [ids])
}
