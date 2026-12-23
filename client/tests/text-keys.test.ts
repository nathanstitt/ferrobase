// `fold` and `natural` of the client give the bytes of the SQL functions of the server: the Rust tests of
// `crates/ferrobase-data/tests/text_keys.rs` read the same vectors.
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { fold, natural } from '../src/text.ts'

type Pair = [string | null, string | null]
type Vectors = { fold: Pair[]; natural: Pair[]; order: [string, string][] }

const file = resolve(import.meta.dirname, 'fixtures/text-keys.json')
const vectors = JSON.parse(readFileSync(file, 'utf8')) as Vectors

const encoder = new TextEncoder()

// SQLite compares text by its UTF-8 bytes; JS `<` compares UTF-16 code units, which puts a character above U+FFFF
// before U+E000..U+FFFF.
function compareBytes(a: string, b: string): number {
    const [left, right] = [encoder.encode(a), encoder.encode(b)]
    const length = Math.min(left.length, right.length)
    for (let index = 0; index < length; index++) {
        const difference = (left[index] ?? 0) - (right[index] ?? 0)
        if (difference !== 0) {
            return difference
        }
    }
    return left.length - right.length
}

describe('the text keys', () => {
    it('keeps a lone surrogate as it is', () => {
        expect(fold('A\uD800b')).toBe('a\uD800b')
        expect(natural('\uDC00-7')).toBe('\uDC00-017')
    })

    it('fold and natural give the bytes of the shared vectors', () => {
        const functions = { fold, natural }
        for (const name of ['fold', 'natural'] as const) {
            expect(vectors[name].length, name).toBeGreaterThan(0)
            for (const [input, output] of vectors[name]) {
                expect(functions[name](input), `${name}(${JSON.stringify(input)})`).toBe(output)
            }
        }
        expect(vectors.order.length).toBeGreaterThan(0)
        for (const [a, b] of vectors.order) {
            const [left, right] = [natural(a), natural(b)]
            expect(left).not.toBeNull()
            expect(right).not.toBeNull()
            expect(compareBytes(left ?? '', right ?? ''), `natural(${a}) < natural(${b})`).toBeLessThan(0)
        }
    })
})
