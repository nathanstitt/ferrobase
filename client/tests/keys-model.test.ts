// A model test of the key logic of the connection (2b spec sections 9, 11.2 and 12): seeded random sequences of
// need and release (through a KeyLedger, flushed at random points, also several times in one tick), against a
// small model of the server on a fake socket. The model answers each frame in order, refuses some with
// `rate_limited`, `invalid_keys` or `storage`, delivers its answers at random points, and closes the socket at
// random points (the next `ready` is resumed or not). After each sequence settles, the ledger, the model's sets
// and the counts must agree. A failure names its seed: `SEEDS` with that one seed runs it again.
// The limit of a server set is LIMIT values, so that a key set has two or more parts; one value is not a ULID, so
// that the client refuses it itself. The model records a frame that passes the limit or that carries a value that
// is not a ULID: none may come.
import { afterEach, describe, expect, it, vi } from 'vitest'
import { type Connection, connect, type FerrobaseError, RATE_RETRY_MS } from '../src/index.ts'
import { KeyLedger } from '../src/key-ledger.ts'
import { type FakeSocket, fakeSockets, fakeToken, ready } from './fake-socket.ts'
import { testId } from './helpers.ts'

const SEEDS = Array.from({ length: 200 }, (_, index) => index + 1)
const STEPS = 40
const VALUES = [...['m0', 'm1', 'm2', 'm3', 'm4'].map(testId), 'not-a-ulid']
const LIMIT = 3
const ULID = /^[0-7][0-9A-HJKMNP-TV-Z]{25}$/
const SESSION = 'c'.repeat(32)

// A small seeded generator (mulberry32): the same seed gives the same sequence.
function generator(seed: number) {
    let state = seed >>> 0
    const next = () => {
        state = (state + 0x6d2b79f5) >>> 0
        let mixed = state
        mixed = Math.imul(mixed ^ (mixed >>> 15), mixed | 1)
        mixed ^= mixed + Math.imul(mixed ^ (mixed >>> 7), mixed | 61)
        return ((mixed ^ (mixed >>> 14)) >>> 0) / 4_294_967_296
    }
    return {
        chance: (probability: number) => next() < probability,
        below: (count: number) => Math.floor(next() * count),
    }
}

type Random = ReturnType<typeof generator>

// A frame of the client, with the fields that the model reads.
interface ClientFrame {
    t: string
    id?: string
    sub?: string
    keys?: { field: string; values: string[] }
    since?: number
    n?: number
    add?: string[]
    remove?: string[]
}

// The server: the set of each key subscription of the current socket. It reads each frame of the client when it
// is sent and puts its answers, in order, in `inbox`; the test delivers them later.
class ServerModel {
    sets = new Map<string, Set<string>>()
    inbox: object[] = []
    // Frames that the client must never send: a set over the limit, or a value that is not a ULID.
    violations: string[] = []
    seq = 10
    read = 0
    refusing = true

    constructor(private readonly random: Random) {}

    // A new socket: nothing of the old one is held or sent.
    reset() {
        this.sets.clear()
        this.inbox = []
        this.read = 0
    }

    pump(socket: FakeSocket) {
        const frames = socket.frames() as ClientFrame[]
        for (const frame of frames.slice(this.read)) {
            this.readFrame(frame)
        }
        this.read = frames.length
    }

    private refuse(probability: number) {
        return this.refusing && this.random.chance(probability)
    }

    private readFrame(frame: ClientFrame) {
        if (frame.t === 'sub' && frame.id !== undefined && frame.keys !== undefined) {
            if (this.refuse(0.08)) {
                this.inbox.push({ t: 'error', code: 'rate_limited', message: 'over the rate', id: frame.id })
                return
            }
            this.check(frame.keys.values, `sub ${frame.id}`)
            if (frame.keys.values.length > LIMIT) {
                this.violations.push(`sub ${frame.id} has ${frame.keys.values.length} values`)
            }
            this.sets.set(frame.id, new Set(frame.keys.values))
            this.inbox.push(
                frame.since === undefined
                    ? { t: 'snapshot', sub: frame.id, rows: [], seq: this.seq }
                    : { t: 'delta', sub: frame.id, since: frame.since, seq: this.seq, rows: [], deletes: [] }
            )
        } else if (frame.t === 'keys' && frame.sub !== undefined) {
            this.readKeys(frame.sub, frame)
        } else if (frame.t === 'unsub' && frame.id !== undefined) {
            this.sets.delete(frame.id)
        }
    }

    private check(values: readonly string[], what: string) {
        for (const value of values) {
            if (!ULID.test(value)) {
                this.violations.push(`${what} carries a value that is not a ULID`)
            }
        }
    }

    private readKeys(sub: string, frame: ClientFrame) {
        const set = this.sets.get(sub)
        const add = frame.add ?? []
        this.check([...add, ...(frame.remove ?? [])], `keys ${sub}#${frame.n}`)
        if (set === undefined) {
            this.inbox.push({ t: 'error', code: 'invalid_message', message: 'no key subscription', id: sub, n: frame.n })
            return
        }
        if (this.refuse(0.1)) {
            this.inbox.push({ t: 'error', code: 'rate_limited', message: 'over the rate', id: sub, n: frame.n })
            return
        }
        if (add.length > 0 && this.refuse(0.06)) {
            this.inbox.push({ t: 'error', code: 'invalid_keys', message: 'refused', id: sub, n: frame.n })
            return
        }
        // A frame that only removes, refused before its check: the client sends the removes again in halves. (A
        // refused remove of one value ends the key subscription: its own test is in keys.test.ts.)
        if (add.length === 0 && (frame.remove?.length ?? 0) > 1 && this.refuse(0.1)) {
            this.inbox.push({ t: 'error', code: 'invalid_message', message: 'refused', id: sub, n: frame.n })
            return
        }
        const after = new Set(set)
        for (const value of frame.remove ?? []) {
            after.delete(value)
        }
        const joining = add.filter((value) => !after.has(value))
        if (after.size + joining.length > LIMIT) {
            this.violations.push(`keys ${sub}#${frame.n} makes a set of ${after.size + joining.length} values`)
            this.inbox.push({ t: 'error', code: 'invalid_keys', message: 'too many values', id: sub, n: frame.n })
            return
        }
        for (const value of frame.remove ?? []) {
            set.delete(value)
        }
        // `storage` after the check: the remove stays (2b spec section 9.4), no value joins.
        if (add.length > 0 && this.refuse(0.04)) {
            this.inbox.push({ t: 'error', code: 'storage', message: 'storage', id: sub, n: frame.n })
            return
        }
        if (add.length === 0) {
            return
        }
        const fresh = add.filter((value) => !set.has(value))
        for (const value of fresh) {
            set.add(value)
        }
        this.inbox.push({ t: 'keyed', sub, n: frame.n, seq: this.seq, values: fresh, rows: [], full: true })
    }

    // The union of the sets: the values that the server holds.
    held(): string[] {
        const all = new Set<string>()
        for (const set of this.sets.values()) {
            for (const value of set) {
                all.add(value)
            }
        }
        return [...all].sort()
    }
}

describe('a model test of the key logic of the connection', () => {
    const connections: Connection[] = []

    afterEach(() => {
        for (const connection of connections.splice(0)) {
            connection.close()
        }
        vi.useRealTimers()
    })

    async function runSequence(seed: number) {
        vi.useFakeTimers()
        const random = generator(seed)
        const fakes = fakeSockets()
        const reports: FerrobaseError[] = []
        const connection = connect({
            url: 'ws://fake/ws',
            auth: () => fakeToken('alice'),
            webSocketFactory: fakes.factory,
            random: () => 0.5,
            pingAfterMs: 1e12,
            onProtocolError: (error) => reports.push(error),
            keyLimits: { values: LIMIT },
        })
        connections.push(connection)
        const model = new ServerModel(random)
        const current = (): FakeSocket => {
            const socket = fakes.sockets.at(-1)
            if (socket === undefined) throw new Error('no socket')
            return socket
        }
        current().fireOpen()
        current().receive(ready(model.seq, SESSION, false))

        const ledger = new KeyLedger()
        // The values that the server refused for good since the ledger last gave them as add: they cannot be live.
        const refused = new Set<string>()
        const errors: string[] = []
        const sub = connection.subscribeKeys(
            'notes/authors',
            { field: 'id' },
            {
                onRows: (frame) => {
                    ledger.answered(frame.values, frame.n)
                },
                onInsert: () => {},
                onUpdate: () => {},
                onDelete: () => {},
                onSent: (values, n) => ledger.sent(values, n),
                onKeysError: (_error, values) => {
                    for (const value of values) {
                        refused.add(value)
                    }
                },
                onReset: () => {
                    ledger.reset()
                    refused.clear()
                    return ledger.flush().add
                },
                onError: (error) => errors.push(error.code),
            }
        )
        const flush = () => {
            const change = ledger.flush()
            for (const value of change.add) {
                refused.delete(value)
            }
            sub.change(change)
            model.pump(current())
        }
        const changeSome = () => {
            for (let count = 1 + random.below(3); count > 0; count -= 1) {
                const value = VALUES[random.below(VALUES.length)] as string
                if (ledger.count(value) > 0 && random.chance(0.5)) {
                    ledger.release(value)
                } else {
                    ledger.need(value)
                }
                if (random.chance(0.6)) {
                    flush()
                }
            }
            flush()
        }
        const deliver = (count: number) => {
            for (const message of model.inbox.splice(0, count)) {
                current().receive(message)
                model.pump(current())
            }
        }
        const reconnect = () => {
            current().fireClose()
            model.reset()
            vi.advanceTimersByTime(250)
            current().fireOpen()
            current().receive(ready(model.seq, SESSION, random.chance(0.5)))
            model.pump(current())
        }
        const tick = async () => {
            await Promise.resolve()
            model.pump(current())
        }

        for (let step = 0; step < STEPS; step += 1) {
            const action = random.below(100)
            if (action < 40) {
                changeSome()
            } else if (action < 65) {
                deliver(1 + random.below(Math.max(1, model.inbox.length)))
            } else if (action < 80) {
                await tick()
            } else if (action < 92) {
                vi.advanceTimersByTime(random.chance(0.5) ? RATE_RETRY_MS : 25)
                model.pump(current())
            } else {
                reconnect()
            }
        }

        // Settle: no refusal any more; answers, microtasks and timers run until nothing moves.
        model.refusing = false
        for (let round = 0; ; round += 1) {
            const before = current().sent.length
            await tick()
            await tick()
            deliver(model.inbox.length)
            await tick()
            vi.advanceTimersByTime(RATE_RETRY_MS)
            await tick()
            if (current().sent.length === before && model.inbox.length === 0) {
                break
            }
            if (round > 50) {
                throw new Error(`seed ${seed}: the sequence does not settle`)
            }
        }

        const expected = VALUES.filter((value) => ledger.count(value) > 0 && !refused.has(value)).sort()
        const live = VALUES.filter((value) => ledger.isLive(value)).sort()
        expect(
            { live, held: model.held(), errors, reports: reports.map((error) => `${error.code}: ${error.message}`), violations: model.violations },
            `seed ${seed}`
        ).toEqual({
            live: expected,
            held: expected,
            errors: [],
            reports: [],
            violations: [],
        })
        connection.close()
        vi.useRealTimers()
    }

    it(`${SEEDS.length} sequences of ${STEPS} steps over ${VALUES.length} values: after each settles, the live values, the server's set and the counts agree`, async () => {
        for (const seed of SEEDS) {
            await runSequence(seed)
        }
    })
})
