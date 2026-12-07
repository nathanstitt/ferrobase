const counts = new Map<string, number>()

export function rendered(name: string) {
    counts.set(name, (counts.get(name) ?? 0) + 1)
}

export function count(name: string) {
    return counts.get(name) ?? 0
}

export function said(_line: string) {}
