import type { Row } from '../src/index.ts'

/** Waits for a condition, and fails with a message at the deadline. */
export async function waitFor(condition: () => boolean, what: string, deadlineMs = 15_000): Promise<void> {
    const end = Date.now() + deadlineMs
    while (!condition()) {
        if (Date.now() > end) {
            throw new Error(`Timed out after ${deadlineMs} ms waiting for: ${what}`)
        }
        await new Promise((r) => setTimeout(r, 10))
    }
}

/** A fixed ULID for a short name: `0`, the name's bytes as upper-case hex, then `0`s. The same text as the Rust `test_id`. */
export function testId(name: string): string {
    const bytes = new TextEncoder().encode(name)
    if (bytes.length === 0 || bytes.length > 12) throw new Error(`a test id name has 1 to at most 12 bytes: ${name}`)
    const hex = Array.from(bytes, (byte) => byte.toString(16).toUpperCase().padStart(2, '0')).join('')
    return `0${hex}`.padEnd(26, '0')
}

export function note(id: string, owner: string, extra: Partial<Row> = {}): Row {
    return { id, title: `Note ${id}`, private: false, owner, ...extra }
}
