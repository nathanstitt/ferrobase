// The seed clock (plan seed dates, rulings 3 to 8): `at` gives a moment as a short interval from the midnight of an anchor
// day, and `dayAt` gives a day (`YYYY-MM-DD`) relative to the anchor day. Node, a browser, a seed bundle and the server
// runtime all run this one file: the engine embeds it as the module `ferrobase:seed-clock`.
//
// Rules of this file:
// - It has no import and no module state.
// - It does not use `Date`: all arithmetic is on whole numbers (H. Hinnant's days-from-civil and civil-from-days, as
//   `ferrobase-data/src/seed.rs`), so no time zone can change a result.
// - When a function runs, it reads no global and no prototype method (ruling 7). It uses only operators, `typeof`,
//   string indexing, `.length` and `for...in`. The two error classes are captured here, when the module loads.

const RangeErr = RangeError
const TypeErr = TypeError

const MS_DAY = 86400000
const MS_HOUR = 3600000
const MS_MINUTE = 60000
const MAX_INTERVAL_LENGTH = 32
const MAX_PART_DIGITS = 6
const MAX_OFFSET = 840
const MAX_DAYS = 3660000
const MAX_MONTHS = 120000
const MAX_YEARS = 10000
const GRAMMAR = 'a sign, then <n>d, <n>h, <n>m in this order, each at most once (example "+1d10m")'

/** The integer quotient of `a / b`, rounded toward zero. `a` and `b` are integers. */
function quot(a, b) {
    return (a - (a % b)) / b
}

/** The integer quotient of `a / b`, rounded down. `a` is an integer, `b` a positive integer. */
function floorQuot(a, b) {
    const r = a % b
    const q = (a - r) / b
    return r < 0 ? q - 1 : q
}

function isInteger(v) {
    return v === v && v % 1 === 0
}

function isLeap(y) {
    return (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0
}

function lastDay(y, m) {
    if (m === 2) return isLeap(y) ? 29 : 28
    if (m === 4 || m === 6 || m === 9 || m === 11) return 30
    return 31
}

/** The number of days from 1970-01-01 to the day `y-m-d` (H. Hinnant's days_from_civil). */
function daysFromCivil(y, m, d) {
    const yy = m <= 2 ? y - 1 : y
    const era = quot(yy >= 0 ? yy : yy - 399, 400)
    const yoe = yy - era * 400
    const doy = quot(153 * (m > 2 ? m - 3 : m + 9) + 2, 5) + d - 1
    const doe = yoe * 365 + quot(yoe, 4) - quot(yoe, 100) + doy
    return era * 146097 + doe - 719468
}

/** The day `{ y, m, d }` that is `z` days after 1970-01-01 (H. Hinnant's civil_from_days). */
function civilFromDays(z) {
    const zz = z + 719468
    const era = quot(zz >= 0 ? zz : zz - 146096, 146097)
    const doe = zz - era * 146097
    const yoe = quot(doe - quot(doe, 1460) + quot(doe, 36524) - quot(doe, 146096), 365)
    const doy = doe - (365 * yoe + quot(yoe, 4) - quot(yoe, 100))
    const mp = quot(5 * doy + 2, 153)
    const d = doy - quot(153 * mp + 2, 5) + 1
    const m = mp < 10 ? mp + 3 : mp - 9
    const y = yoe + era * 400 + (m <= 2 ? 1 : 0)
    return { y, m, d }
}

function isDigit(c) {
    return c >= '0' && c <= '9'
}

/** The value of the digits of `s` from `from` up to `to`. Each character is a digit. */
function digitsValue(s, from, to) {
    let v = 0
    for (let i = from; i < to; i++) v = v * 10 + (s[i] - '0')
    return v
}

function pad(n, width) {
    let s = '' + n
    while (s.length < width) s = '0' + s
    return s
}

function dayText(y, m, d) {
    return pad(y, 4) + '-' + pad(m, 2) + '-' + pad(d, 2)
}

/** The anchor as `{ y, m, d, offset }`, or a throw (ruling 3). */
function checkAnchor(anchor) {
    if (typeof anchor !== 'object' || anchor === null) {
        throw new TypeErr('seed date: the anchor must be an object { day, utcOffsetMinutes }')
    }
    const day = anchor.day
    if (typeof day !== 'string') {
        throw new TypeErr('seed date: the anchor day must be text, not ' + typeOf(day))
    }
    const offset = anchor.utcOffsetMinutes
    if (typeof offset !== 'number') {
        throw new TypeErr('seed date: the anchor utcOffsetMinutes must be a number, not ' + typeOf(offset))
    }
    if (!isInteger(offset) || offset < -MAX_OFFSET || offset > MAX_OFFSET) {
        throw new RangeErr(
            'seed date: the anchor utcOffsetMinutes must be an integer from -840 to 840, not ' + offset
        )
    }
    const parsed = parseDay(day)
    if (parsed === null) {
        const shown = day.length <= 10 ? ': "' + day + '"' : ''
        throw new RangeErr(
            'seed date: the anchor day is not a real day from 1970-01-01 to 9999-12-31 in the form YYYY-MM-DD' + shown
        )
    }
    return { y: parsed.y, m: parsed.m, d: parsed.d, offset }
}

/** The day `{ y, m, d }` of the text `YYYY-MM-DD` from 1970-01-01 to 9999-12-31, or `null`. */
function parseDay(s) {
    if (s.length !== 10 || s[4] !== '-' || s[7] !== '-') return null
    for (let i = 0; i < 10; i++) {
        if (i !== 4 && i !== 7 && !isDigit(s[i])) return null
    }
    const y = digitsValue(s, 0, 4)
    const m = digitsValue(s, 5, 7)
    const d = digitsValue(s, 8, 10)
    if (y < 1970 || m < 1 || m > 12 || d < 1 || d > lastDay(y, m)) return null
    return { y, m, d }
}

function typeOf(v) {
    return v === null ? 'null' : typeof v
}

/**
 * The moment (ms since the epoch, a whole minute) that `interval` gives from the midnight of the anchor day. Midnight is
 * UTC midnight of `anchor.day` minus `anchor.utcOffsetMinutes`.
 */
export function at(interval, anchor) {
    if (typeof interval !== 'string') {
        throw new TypeErr('seed date: the interval must be text, not ' + typeOf(interval))
    }
    const n = interval.length
    if (n > MAX_INTERVAL_LENGTH) {
        throw new RangeErr('seed date: an interval has at most 32 characters, this one has ' + n)
    }
    const parts = parseInterval(interval)
    if (parts === null) {
        throw new RangeErr('seed date: "' + interval + '" is not an interval: ' + GRAMMAR)
    }
    const a = checkAnchor(anchor)
    const midnight = daysFromCivil(a.y, a.m, a.d) * MS_DAY - a.offset * MS_MINUTE
    const span = parts.d * MS_DAY + parts.h * MS_HOUR + parts.m * MS_MINUTE
    return parts.negative ? midnight - span : midnight + span
}

/** The parts `{ negative, d, h, m }` of an interval, or `null` when the text does not follow the grammar (ruling 4). */
function parseInterval(s) {
    const n = s.length
    if (n < 2 || (s[0] !== '+' && s[0] !== '-')) return null
    const parts = { negative: s[0] === '-', d: 0, h: 0, m: 0 }
    // The rank of the last unit: 0 none, 1 d, 2 h, 3 m. Each unit must have a higher rank than the one before it.
    let rank = 0
    let i = 1
    while (i < n) {
        const start = i
        while (i < n && isDigit(s[i])) i++
        if (i === start || i - start > MAX_PART_DIGITS || i === n) return null
        const value = digitsValue(s, start, i)
        const unit = s[i]
        if (unit === 'd' && rank < 1) {
            parts.d = value
            rank = 1
        } else if (unit === 'h' && rank < 2) {
            parts.h = value
            rank = 2
        } else if (unit === 'm' && rank < 3) {
            parts.m = value
            rank = 3
        } else {
            return null
        }
        i++
    }
    return parts
}

function checkCount(name, v, limit) {
    if (typeof v !== 'number') {
        throw new TypeErr('seed date: ' + name + ' must be a number, not ' + typeOf(v))
    }
    if (!isInteger(v) || v < -limit || v > limit) {
        throw new RangeErr('seed date: ' + name + ' must be an integer from -' + limit + ' to ' + limit + ', not ' + v)
    }
    return v
}

/** The day of the month that `day` asks for in year `y`, month `m`: a day past the month's last day becomes the last day. */
function dayIn(y, m, day) {
    const last = lastDay(y, m)
    if (day === 'end') return last
    return day > last ? last : day
}

function checkDay(v) {
    if (v === 'end') return v
    if (typeof v !== 'number' && typeof v !== 'string') {
        throw new TypeErr('seed date: day must be a number or "end", not ' + typeOf(v))
    }
    if (typeof v === 'string' || !isInteger(v) || v < 1 || v > 31) {
        const shown = typeof v === 'number' ? ', not ' + v : ''
        throw new RangeErr('seed date: day must be an integer from 1 to 31 or "end"' + shown)
    }
    return v
}

function checkMonth(v) {
    if (typeof v !== 'number') {
        throw new TypeErr('seed date: month must be a number, not ' + typeOf(v))
    }
    if (!isInteger(v) || v < 1 || v > 12) {
        throw new RangeErr('seed date: month must be an integer from 1 to 12, not ' + v)
    }
    return v
}

/** The checked value of an optional field, or `fallback` when the spec does not give it. `undefined` gives no value. */
function optional(given, value, check, fallback) {
    return given && value !== undefined ? check(value) : fallback
}

function checkYear(y) {
    if (y < 1 || y > 9999) {
        throw new RangeErr('seed date: the result year ' + y + ' is not from 1 to 9999')
    }
}

/**
 * The day (`YYYY-MM-DD`) that `spec` gives from the anchor day (ruling 5). `spec` has exactly one of `days`, `months`,
 * `years`; `months` also takes `day`, and `years` takes `month` and `day`.
 */
export function dayAt(spec, anchor) {
    if (typeof spec !== 'object' || spec === null) {
        throw new TypeErr('seed date: dayAt takes an object, not ' + typeOf(spec))
    }
    let form = ''
    let forms = 0
    for (const key in spec) {
        if (key === 'days' || key === 'months' || key === 'years') {
            form = key
            forms++
        }
    }
    if (forms !== 1) {
        throw new RangeErr('seed date: dayAt takes exactly one of days, months, years')
    }
    let hasDay = false
    let hasMonth = false
    for (const key in spec) {
        if (key === form) continue
        if (key === 'day' && form !== 'days') {
            hasDay = true
        } else if (key === 'month' && form === 'years') {
            hasMonth = true
        } else {
            throw new RangeErr('seed date: dayAt with ' + form + ' does not take the field "' + key + '"')
        }
    }
    const a = checkAnchor(anchor)
    if (form === 'days') {
        const days = checkCount('days', spec.days, MAX_DAYS)
        const r = civilFromDays(daysFromCivil(a.y, a.m, a.d) + days)
        checkYear(r.y)
        return dayText(r.y, r.m, r.d)
    }
    if (form === 'months') {
        const months = checkCount('months', spec.months, MAX_MONTHS)
        const day = optional(hasDay, spec.day, checkDay, a.d)
        const total = a.y * 12 + (a.m - 1) + months
        const y = floorQuot(total, 12)
        checkYear(y)
        const m = total - y * 12 + 1
        return dayText(y, m, dayIn(y, m, day))
    }
    const years = checkCount('years', spec.years, MAX_YEARS)
    const m = optional(hasMonth, spec.month, checkMonth, a.m)
    const day = optional(hasDay, spec.day, checkDay, a.d)
    const y = a.y + years
    checkYear(y)
    return dayText(y, m, dayIn(y, m, day))
}
