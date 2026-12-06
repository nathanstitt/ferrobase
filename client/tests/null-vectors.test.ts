// The third evaluator of the null design's proof 2: `holds` gives, for each shared vector, the value that the
// server's `eval` and SQLite gave. `the_vectors_file_holds_what_eval_and_sqlite_give` in `crates/ferrobase-data/tests/expr_differential.rs` writes the file and keeps it current.
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { holds } from '../src/collection.ts'
import type { Expr, Scalar } from '../src/protocol.ts'
import { toWire } from '../src/wire.ts'

type Vector = { tree: Expr; wire: unknown; row: Record<string, Scalar>; truth: boolean | null }

const file = resolve(import.meta.dirname, '../../crates/ferrobase-data/tests/fixtures/null_vectors.json')
const vectors = JSON.parse(readFileSync(file, 'utf8')) as Vector[]

describe('the shared null vectors', () => {
    // 400 from the generator, and 36 written out: an integer that no double holds against a real field.
    it('has 436 vectors, with each of the three values', () => {
        expect(vectors).toHaveLength(436)
        for (const value of [true, false, null]) {
            expect(vectors.filter((vector) => vector.truth === value).length).toBeGreaterThanOrEqual(40)
        }
    })

    it('holds gives true exactly for a true vector, and holds of its not gives true exactly for a false vector', () => {
        for (const [index, vector] of vectors.entries()) {
            expect(holds(vector.tree, vector.row), `vector ${index}`).toBe(vector.truth === true)
            expect(holds({ not: vector.tree }, vector.row), `not of vector ${index}`).toBe(vector.truth === false)
        }
    })

    it('toWire writes the wire form that the server writes for the same tree', () => {
        for (const [index, vector] of vectors.entries()) {
            expect(toWire(vector.tree), `vector ${index}`).toEqual(vector.wire)
        }
    })
})
