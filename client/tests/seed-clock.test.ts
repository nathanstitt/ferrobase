// The seed clock (plan seed dates, rulings 3 to 8): the shared case table, in eight time zones, a sweep against a
// reference that uses `Date.UTC`, and the call-time tamper test of ruling 7.
import { readFileSync } from 'node:fs'
import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { at, type DaySpec, dayAt, type SeedAnchor, type SeedInterval } from '../src/seed.ts'

interface AtCase {
    anchor: SeedAnchor
    interval: string
    ms: number
    utc: string
}
interface DayAtCase {
    anchor: SeedAnchor
    spec: DaySpec
    day: string
}
interface ErrorCase {
    anchor: unknown
    interval?: unknown
    spec?: unknown
    error: 'RangeError' | 'TypeError'
    match: string
}
interface Cases {
    at: AtCase[]
    dayAt: DayAtCase[]
    atErrors: ErrorCase[]
    dayAtErrors: ErrorCase[]
}

// JSON has no NaN: the table writes it as `{ "$number": "NaN" }`.
function revive(_key: string, value: unknown): unknown {
    if (typeof value === 'object' && value !== null && '$number' in value) {
        return Number((value as { $number: string }).$number)
    }
    return value
}

const cases: Cases = JSON.parse(readFileSync(new URL('./fixtures/seed-clock-cases.json', import.meta.url), 'utf8'), revive)

// The bad inputs are not of the declared types: these two calls pass them as they are.
const atOf = (interval: unknown, anchor: unknown) => at(interval as SeedInterval, anchor as SeedAnchor)
const dayAtOf = (spec: unknown, anchor: unknown) => dayAt(spec as DaySpec, anchor as SeedAnchor)

function thrown(run: () => unknown): unknown {
    try {
        run()
    } catch (error) {
        return error
    }
    return undefined
}

// The error classes at file load: the tamper test replaces the globals.
const LoadedRangeError = RangeError
const LoadedTypeError = TypeError

function expectError(error: unknown, row: ErrorCase) {
    const type = row.error === 'RangeError' ? LoadedRangeError : LoadedTypeError
    expect(error).toBeInstanceOf(type)
    expect((error as Error).message).toContain(`seed date: `)
    expect((error as Error).message).toContain(row.match)
}

// The reference: `Date.UTC` and the `getUTC*` functions, with no shared code.
function parseDay(day: string) {
    const [y, m, d] = day.split('-').map(Number) as [number, number, number]
    return { y, m, d }
}

function refAt(interval: string, anchor: SeedAnchor): number {
    const match = /^([+-])(?:(\d+)d)?(?:(\d+)h)?(?:(\d+)m)?$/.exec(interval)
    if (match === null) throw new Error(`the sweep has a bad interval ${interval}`)
    const [, sign, d = '0', h = '0', m = '0'] = match
    const { y, m: mo, d: day } = parseDay(anchor.day)
    const span = Number(d) * 86_400_000 + Number(h) * 3_600_000 + Number(m) * 60_000
    const midnight = Date.UTC(y, mo - 1, day) - anchor.utcOffsetMinutes * 60_000
    return sign === '-' ? midnight - span : midnight + span
}

function refText(date: Date): string {
    const y = String(date.getUTCFullYear()).padStart(4, '0')
    const m = String(date.getUTCMonth() + 1).padStart(2, '0')
    const d = String(date.getUTCDate()).padStart(2, '0')
    return `${y}-${m}-${d}`
}

function refLastDay(y: number, m: number): number {
    return new Date(Date.UTC(y, m, 0)).getUTCDate()
}

function refDayAt(spec: DaySpec, anchor: SeedAnchor): string {
    const { y, m, d } = parseDay(anchor.day)
    if (spec.days !== undefined) return refText(new Date(Date.UTC(y, m - 1, d + spec.days)))
    if (spec.months !== undefined) {
        const first = new Date(Date.UTC(y, m - 1 + spec.months, 1))
        const ty = first.getUTCFullYear()
        const tm = first.getUTCMonth() + 1
        const last = refLastDay(ty, tm)
        const want = spec.day ?? d
        return refText(new Date(Date.UTC(ty, tm - 1, want === 'end' ? last : Math.min(want, last))))
    }
    const ty = y + spec.years
    const tm = spec.month ?? m
    const last = refLastDay(ty, tm)
    const want = spec.day ?? d
    return refText(new Date(Date.UTC(ty, tm - 1, want === 'end' ? last : Math.min(want, last))))
}

const SWEEP_INTERVALS = [
    '+0m',
    '-1d',
    '+10m',
    '+1d10m',
    '+2h30m',
    '+90m',
    '-0d',
    '+23h59m',
    '-2h',
    '+7d',
    '-30d',
    '+1d1h1m',
    '-1d12h',
    '+48h',
    '-1440m',
    '+365d',
]
const SWEEP_OFFSETS = [0, 60, -480]
const SWEEP_SPECS: DaySpec[] = [
    { days: 0 },
    { days: 1 },
    { days: -1 },
    { days: 30 },
    { days: -31 },
    { days: 365 },
    { days: -366 },
    { days: 1000 },
    { months: 1 },
    { months: -1 },
    { months: 12 },
    { months: -13 },
    { months: 25 },
    { months: 1, day: 1 },
    { months: -1, day: 31 },
    { months: 1, day: 'end' },
    { months: -2, day: 'end' },
    { months: 0, day: 29 },
    { months: 6, day: 30 },
    { years: 1 },
    { years: -1 },
    { years: -4 },
    { years: 3 },
    { years: -2, month: 8, day: 15 },
    { years: 1, month: 2, day: 'end' },
    { years: 0, month: 2, day: 29 },
    { years: 1, month: 2 },
    { years: -1, day: 31 },
    { years: 2, month: 12, day: 'end' },
    { years: 0, month: 4, day: 31 },
]

// The anchor days of the sweep: every day from 2023-01-01 to 2029-12-31.
function sweepDays(): string[] {
    const days: string[] = []
    for (let ms = Date.UTC(2023, 0, 1); ms <= Date.UTC(2029, 11, 31); ms += 86_400_000) {
        days.push(refText(new Date(ms)))
    }
    return days
}

// The getTimezoneOffset values of 15 January and 15 July 2027 in each zone: they show that `TZ` applies.
const ZONES: [string, number, number][] = [
    ['UTC', 0, 0],
    ['Pacific/Auckland', -780, -720],
    ['America/Los_Angeles', 480, 420],
    ['Asia/Kolkata', -330, -330],
    ['Pacific/Chatham', -825, -765],
    ['America/St_Johns', 210, 150],
    ['Pacific/Kiritimati', -840, -840],
    ['Pacific/Pago_Pago', 660, 660],
]

const startZone = process.env.TZ

afterAll(() => {
    if (startZone === undefined) delete process.env.TZ
    else process.env.TZ = startZone
})

describe.each(ZONES)('the seed clock in %s', (zone, january, july) => {
    beforeAll(() => {
        process.env.TZ = zone
    })

    it('runs in the zone', () => {
        expect(new Date(Date.UTC(2027, 0, 15, 12)).getTimezoneOffset()).toBe(january)
        expect(new Date(Date.UTC(2027, 6, 15, 12)).getTimezoneOffset()).toBe(july)
    })

    it('gives each moment of the table', () => {
        for (const row of cases.at) {
            const ms = at(row.interval as SeedInterval, row.anchor)
            expect({ row, ms }).toEqual({ row, ms: row.ms })
            expect(new Date(ms).toISOString()).toBe(row.utc)
            // `===`, not `toBe`: the rest of a negative whole minute is -0.
            expect(ms % 60_000 === 0).toBe(true)
        }
    })

    it('gives each day of the table', () => {
        for (const row of cases.dayAt) {
            expect({ row, day: dayAt(row.spec, row.anchor) }).toEqual({ row, day: row.day })
        }
    })

    it('refuses each bad interval and anchor of the table', () => {
        for (const row of cases.atErrors) {
            expectError(
                thrown(() => atOf(row.interval, row.anchor)),
                row
            )
        }
    })

    it('refuses each bad spec and anchor of the table', () => {
        for (const row of cases.dayAtErrors) {
            expectError(
                thrown(() => dayAtOf(row.spec, row.anchor)),
                row
            )
        }
    })

    it('agrees with the reference on every day from 2023 to 2029', () => {
        const wrong: string[] = []
        let count = 0
        const days = sweepDays()
        for (const [i, day] of days.entries()) {
            for (const utcOffsetMinutes of SWEEP_OFFSETS) {
                const anchor = { day, utcOffsetMinutes }
                for (const interval of SWEEP_INTERVALS) {
                    const got = at(interval as SeedInterval, anchor)
                    const want = refAt(interval, anchor)
                    count++
                    if (got !== want || got % 60_000 !== 0) wrong.push(`at ${interval} ${day} ${utcOffsetMinutes}: ${got} != ${want}`)
                }
            }
            const anchor = { day, utcOffsetMinutes: SWEEP_OFFSETS[i % SWEEP_OFFSETS.length] ?? 0 }
            for (const spec of SWEEP_SPECS) {
                const got = dayAt(spec, anchor)
                const want = refDayAt(spec, anchor)
                count++
                if (got !== want) wrong.push(`dayAt ${JSON.stringify(spec)} ${day}: ${got} != ${want}`)
            }
        }
        expect(wrong.slice(0, 10)).toEqual([])
        expect(count).toBe(days.length * (SWEEP_OFFSETS.length * SWEEP_INTERVALS.length + SWEEP_SPECS.length))
    })
})

describe('the types of the seed clock', () => {
    it('refuse a mix of forms and an interval with no sign', () => {
        const anchor: SeedAnchor = { day: '2027-01-15', utcOffsetMinutes: 0 }
        // tsc checks these lines (`pnpm typecheck`); at run time each call throws.
        // @ts-expect-error: a spec has one form only.
        expect(() => dayAt({ days: 1, months: 1 }, anchor)).toThrow(RangeError)
        // @ts-expect-error: the days form has no day.
        expect(() => dayAt({ days: 1, day: 2 }, anchor)).toThrow(RangeError)
        // @ts-expect-error: an interval starts with a sign.
        expect(() => at('1d', anchor)).toThrow(RangeError)
    })
})

describe('the optional fields of a spec', () => {
    it('take undefined as no value, as the type allows', () => {
        const anchor: SeedAnchor = { day: '2027-01-31', utcOffsetMinutes: 0 }
        expect(dayAt({ months: 1, day: undefined }, anchor)).toBe('2027-02-28')
        expect(dayAt({ years: 1, month: undefined, day: undefined }, anchor)).toBe('2028-01-31')
    })
})

describe('the seed clock at call time (ruling 7)', () => {
    it('reads no global and no prototype method', () => {
        const outcome = (run: () => unknown) => {
            try {
                return { value: run() }
            } catch (error) {
                return { error: error as Error }
            }
        }
        // While the globals are replaced, the test itself may not use them: `run` calls `map` through a copy that it
        // keeps from before the replace of `Array.prototype`.
        const map = Array.prototype.map
        const mapOf = <T, U>(list: T[], fn: (item: T) => U): U[] => Reflect.apply(map, list, [fn]) as U[]
        const run = () => ({
            at: mapOf(cases.at, (row) => outcome(() => at(row.interval as SeedInterval, row.anchor))),
            dayAt: mapOf(cases.dayAt, (row) => outcome(() => dayAt(row.spec, row.anchor))),
            atErrors: mapOf(cases.atErrors, (row) => outcome(() => atOf(row.interval, row.anchor))),
            dayAtErrors: mapOf(cases.dayAtErrors, (row) => outcome(() => dayAtOf(row.spec, row.anchor))),
        })
        const before = run()

        const poison = () => {
            throw new Error('a global was read at call time')
        }
        const trap = new Proxy({}, { get: poison, has: poison, apply: poison })
        // A function target, so that `new` reaches the trap: the module must throw the error classes it captured at load.
        const classTrap = new Proxy(function () {}, { get: poison, has: poison, apply: poison, construct: poison })
        const g = globalThis as Record<string, unknown>
        const saved = { Math: g.Math, Number: g.Number, Date: g.Date, RangeError: g.RangeError, TypeError: g.TypeError, keys: Object.keys }
        const prototypes = [String.prototype, Number.prototype, RegExp.prototype, Array.prototype]
        // Each method of the prototypes, in a flat list: the loops below run while `Array.prototype` is replaced, so they
        // use an index and no iterator.
        const methods = prototypes.flatMap((proto) =>
            Reflect.ownKeys(proto).flatMap((key) => {
                const descriptor = Reflect.getOwnPropertyDescriptor(proto, key)
                return descriptor !== undefined && typeof descriptor.value === 'function' && key !== 'constructor'
                    ? [{ proto, key, descriptor, poisoned: { ...descriptor, value: poison } }]
                    : []
            })
        )
        let during: ReturnType<typeof run> | undefined
        const define = Reflect.defineProperty
        try {
            g.Math = trap
            g.Number = trap
            g.Date = trap
            g.RangeError = classTrap
            g.TypeError = classTrap
            Object.keys = poison
            for (let i = 0; i < methods.length; i++) {
                const method = methods[i]
                if (method !== undefined) define(method.proto, method.key, method.poisoned)
            }
            during = run()
        } finally {
            for (let i = 0; i < methods.length; i++) {
                const method = methods[i]
                if (method !== undefined) define(method.proto, method.key, method.descriptor)
            }
            g.Math = saved.Math
            g.Number = saved.Number
            g.Date = saved.Date
            g.RangeError = saved.RangeError
            g.TypeError = saved.TypeError
            Object.keys = saved.keys
        }

        expect(during).toEqual(before)
        expect(before.at.map((o) => o.value)).toEqual(cases.at.map((row) => row.ms))
        expect(before.dayAt.map((o) => o.value)).toEqual(cases.dayAt.map((row) => row.day))
        for (const [i, row] of cases.atErrors.entries()) expectError(during?.atErrors[i]?.error, row)
        for (const [i, row] of cases.dayAtErrors.entries()) expectError(during?.dayAtErrors[i]?.error, row)
    })
})
