// The types of `seed-clock.js` (plan seed dates, rulings 2 to 5).

/** The anchor of the seed clock. The ready line's `seed` object and `ctx.clock` both fit it. */
export interface SeedAnchor {
    /** The anchor day, `YYYY-MM-DD`, from 1970-01-01 to 9999-12-31. */
    day: string
    /** Midnight of the anchor day is UTC midnight minus this number of minutes: an integer from -840 to 840. */
    utcOffsetMinutes: number
}

/**
 * An interval from the midnight of the anchor day: a sign, then `<n>d`, `<n>h`, `<n>m` in this order, each at most once
 * and with at most 6 digits, such as `-1d`, `+10m`, `+1d10m` or `+2h30m`. At most 32 characters.
 */
export type SeedInterval = `${'+' | '-'}${string}`

/** A day of the month from 1 to 31, or `'end'` for the last day. A day past the month's last day becomes the last day. */
export type SeedDayOfMonth = number | 'end'

/**
 * A day relative to the anchor day. Exactly one of the three forms:
 * - `{ days }`: the anchor day plus `days` (|days| ≤ 3,660,000).
 * - `{ months, day? }`: the month `months` (|months| ≤ 120,000) after the anchor's month; `day` is the anchor's day by
 *   default.
 * - `{ years, month?, day? }`: the year `years` (|years| ≤ 10,000) after the anchor's year; `month` (1 to 12) and `day`
 *   are the anchor's by default. 29 February in a common year becomes 28 February.
 *
 * A result year outside 1 to 9999 is an error.
 */
export type DaySpec =
    | { days: number; months?: never; years?: never; month?: never; day?: never }
    | { months: number; day?: SeedDayOfMonth; days?: never; years?: never; month?: never }
    | { years: number; month?: number; day?: SeedDayOfMonth; days?: never; months?: never }

/**
 * The moment (ms since the epoch, always a whole minute) that `interval` gives from the midnight of the anchor day.
 * Throws `RangeError` for a bad value and `TypeError` for a wrong type.
 */
export function at(interval: SeedInterval, anchor: SeedAnchor): number

/** The day (`YYYY-MM-DD`) that `spec` gives from the anchor day. Throws `RangeError` or `TypeError`. */
export function dayAt(spec: DaySpec, anchor: SeedAnchor): string
