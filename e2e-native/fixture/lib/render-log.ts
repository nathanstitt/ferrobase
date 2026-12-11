import { log } from './app-log'

const counts = new Map<string, number>()

export function rendered(name: string) {
    counts.set(name, (counts.get(name) ?? 0) + 1)
}

export function count(name: string) {
    return counts.get(name) ?? 0
}

// The native runner (e2e-native/run.sh) reads each result line from the app log.
export function said(line: string) {
    log(`memo ${line}`)
}
