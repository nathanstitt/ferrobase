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

export function note(id: string, owner: string, extra: Partial<Row> = {}): Row {
    return { id, title: `Note ${id}`, private: false, owner, ...extra }
}
