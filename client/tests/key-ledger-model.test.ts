import { describe, expect, it } from 'vitest'
import { type KeyChange, KeyLedger } from '../src/key-ledger.ts'

// A model-based test of the key ledger (spec section 21, lesson 1): random sequences of operations on the ledger
// and on a naive model; after each step the two must agree. No dependency: a seeded generator (mulberry32).

const VALUES = ['a', 'b', 'c', 'd', 'e']
const SEEDS = Array.from({ length: 250 }, (_, index) => index + 1)
const STEPS = 60

function mulberry32(seed: number): () => number {
    let state = seed >>> 0
    return () => {
        state = (state + 0x6d2b79f5) >>> 0
        let t = state
        t = Math.imul(t ^ (t >>> 15), t | 1)
        t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296
    }
}

/** The naive model: plain maps and sets, changed in the most direct way. */
interface Model {
    counts: Map<string, number>
    // The values that the server has: given as add by a flush, not given as remove since.
    server: Set<string>
    nOf: Map<string, number>
    live: Set<string>
    seqs: Map<string, number>
}

function emptyModel(): Model {
    return { counts: new Map(), server: new Set(), nOf: new Map(), live: new Set(), seqs: new Map() }
}

function copyModel(model: Model): Model {
    return { counts: new Map(model.counts), server: new Set(model.server), nOf: new Map(model.nOf), live: new Set(model.live), seqs: new Map(model.seqs) }
}

const countOf = (model: Model, value: string) => model.counts.get(value) ?? 0
const sortedChange = (change: KeyChange): KeyChange => ({ add: [...change.add].sort(), remove: [...change.remove].sort() })

function modelFlush(model: Model): KeyChange {
    const add = VALUES.filter((value) => countOf(model, value) > 0 && !model.server.has(value))
    const remove = VALUES.filter((value) => countOf(model, value) === 0 && model.server.has(value))
    for (const value of add) {
        model.server.add(value)
        model.nOf.delete(value)
        model.live.delete(value)
    }
    for (const value of remove) {
        model.server.delete(value)
        model.nOf.delete(value)
        model.live.delete(value)
    }
    return { add, remove }
}

/** One run of a seed: each step is checked against the model; the message of a failure names the seed and the step. */
function runSeed(seed: number) {
    const random = mulberry32(seed)
    const pick = <T>(items: readonly T[]): T => {
        const item = items[Math.floor(random() * items.length)]
        if (item === undefined) throw new Error('pick from an empty list')
        return item
    }
    const ledger = new KeyLedger()
    let model = emptyModel()
    // The values that the server has, as the frames that the ledger asked for tell it. A new socket starts empty.
    let wire = new Set<string>()
    // Every frame that `sent` recorded: its number and values, for answers in any order, also old ones.
    const frames: { n: number; values: string[] }[] = []
    let lastN = 0
    const trace: string[] = []

    const where = () => `seed ${seed}, steps: ${trace.join('; ')}`

    function check() {
        for (const value of VALUES) {
            expect(ledger.count(value), `count of ${value}: ${where()}`).toBe(countOf(model, value))
            expect(ledger.isLive(value), `live of ${value}: ${where()}`).toBe(model.live.has(value))
        }
    }

    // A flush, and the `sent` of its added values. With `record` false (inside a journal that throws), the
    // frames do not go out: the wire and the list of frames do not change.
    function flushAndSend(record: boolean) {
        const expected = modelFlush(model)
        const change = ledger.flush()
        expect(sortedChange(change), `flush: ${where()}`).toEqual(expected)
        if (record) {
            for (const value of change.add) wire.add(value)
            for (const value of change.remove) wire.delete(value)
            const needed = VALUES.filter((value) => countOf(model, value) > 0)
            expect([...wire].sort(), `the union of the flushes: ${where()}`).toEqual(needed)
        }
        if (change.add.length > 0) {
            lastN += 1 + Math.floor(random() * 2)
            ledger.sent(change.add, lastN)
            for (const value of change.add) model.nOf.set(value, lastN)
            if (record) frames.push({ n: lastN, values: change.add })
            trace.push(`sent ${change.add.join(',')} n${lastN}`)
        }
    }

    // One operation on the ledger and on the model. Inside a journal that throws, `record` is false: the model is
    // a copy that the test drops after the throw, and the frames do not go out.
    function operate(record: boolean) {
        const roll = random()
        const value = pick(VALUES)
        if (roll < 0.3) {
            trace.push(`need ${value}`)
            ledger.need(value)
            model.counts.set(value, countOf(model, value) + 1)
        } else if (roll < 0.55) {
            trace.push(`release ${value}`)
            if (countOf(model, value) === 0) {
                expect(() => ledger.release(value), `release at 0: ${where()}`).toThrow()
            } else {
                ledger.release(value)
                model.counts.set(value, countOf(model, value) - 1)
            }
        } else if (roll < 0.7) {
            trace.push('flush')
            flushAndSend(record)
        } else if (roll < 0.85) {
            if (frames.length === 0) return
            const frame = pick(frames)
            // An answer names the values of its frame, and in some runs a value of no frame.
            const values = random() < 0.3 ? [...new Set([...frame.values, value])] : frame.values
            trace.push(`answered ${values.join(',')} n${frame.n}`)
            const expected = values.filter((item) => model.server.has(item) && model.nOf.get(item) === frame.n)
            expect(ledger.answered(values, frame.n), `answered: ${where()}`).toEqual(expected)
            for (const item of expected) model.live.add(item)
        } else if (roll < 0.9) {
            const seq = 1 + Math.floor(random() * 100)
            trace.push(`prefetched ${value} ${seq}`)
            ledger.prefetched(value, seq)
            model.seqs.set(value, seq)
        } else if (roll < 0.94) {
            trace.push(`takePrefetched ${value}`)
            expect(ledger.takePrefetched(value), `takePrefetched: ${where()}`).toBe(model.seqs.get(value))
            model.seqs.delete(value)
        } else if (roll < 0.97) {
            trace.push('reset')
            ledger.reset()
            model.server.clear()
            model.nOf.clear()
            model.live.clear()
            if (record) wire = new Set()
        } else {
            trace.push('clear')
            const expected = [...model.server].sort()
            expect(sortedChange(ledger.clear()), `clear: ${where()}`).toEqual({ add: [], remove: expected })
            model = emptyModel()
            if (record) wire = new Set()
        }
    }

    for (let step = 0; step < STEPS; step++) {
        if (random() < 0.1) {
            // A throw inside a journal, after 1 to 5 operations, some of them in a nested journal: nothing changes.
            const before = model
            model = copyModel(before)
            // Only this error may come out of the journal: a failed assertion inside it has another message.
            const failure = new Error('a step of the frame failed')
            const count = 1 + Math.floor(random() * 5)
            trace.push(`journal of ${count} that throws`)
            expect(() =>
                ledger.journal(() => {
                    for (let index = 0; index < count; index++) {
                        if (random() < 0.3) {
                            ledger.journal(() => operate(false))
                        } else {
                            operate(false)
                        }
                    }
                    throw failure
                })
            ).toThrow(failure)
            model = before
            trace.push('journal undone')
        } else {
            operate(true)
        }
        check()
    }
    // At the end every count goes to 0, and the flushes agree with the model.
    for (const value of VALUES) {
        for (let index = countOf(model, value); index > 0; index--) ledger.release(value)
        model.counts.delete(value)
    }
    trace.push('release all')
    flushAndSend(true)
    expect(wire.size, `the server has no value at the end: ${where()}`).toBe(0)
}

describe('KeyLedger against a naive model', () => {
    it(`${SEEDS.length} random sequences of ${STEPS} operations over ${VALUES.length} values`, () => {
        for (const seed of SEEDS) {
            runSeed(seed)
        }
    })
})
