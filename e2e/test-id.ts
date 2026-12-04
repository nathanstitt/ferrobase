/**
 * A fixed ULID for a short name: `0`, the name's bytes as upper-case hex, then `0`s. The same text as `testId` in
 * client/tests/helpers.ts and the Rust `test_id`; a copy, because the browser tests do not import the client's tests.
 */
export function testId(name: string): string {
    const bytes = new TextEncoder().encode(name)
    if (bytes.length === 0 || bytes.length > 12) throw new Error(`a test id name has 1 to at most 12 bytes: ${name}`)
    const hex = Array.from(bytes, (byte) => byte.toString(16).toUpperCase().padStart(2, '0')).join('')
    return `0${hex}`.padEnd(26, '0')
}
