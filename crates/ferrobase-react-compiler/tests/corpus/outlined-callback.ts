import { useSyncExternalStore } from 'react'
export function useOnline(): boolean {
    return useSyncExternalStore(() => () => {}, () => true)
}
