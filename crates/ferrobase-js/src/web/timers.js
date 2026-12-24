// The timers of the server (plan 3b, Task 3; spec 6.7): `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval`.
//
// This text is part of the module `ferrobase:server`: the engine declares `server_module.js` and the web script (`web.rs`)
// as one module, so that this file uses the captured intrinsics and the helpers of the module (`ask`, `unavailable`,
// `sideRequest`, `openTransactions`, `callKind`).
//
// One timer is one side request `{ op: 'timer', h, at }`: Rust answers `{ "fired": true }` when the clock of the
// database reaches `at` (milliseconds), or `{ "cancelled": true }` after `{ op: 'cancel', h }`. The time comes from
// `native.nowMs()`, not from `Date.now()`, so that a `TestClock` moves the timers. A timer that is pending when its call
// ends is dropped by Rust and runs no JS (ruling 17).

// The longest delay that a timer keeps: a longer one counts as 1 (the rule of the timers of Node.js).
const MAX_TIMER_DELAY = 2147483647
const NumberConstructor = Number
const NumberIsNaN = Number.isNaN
const MathTrunc = Math.trunc
const MapDelete = uncurry(Map.prototype.delete)
const MapClear = uncurry(Map.prototype.clear)
const PromiseConstructor = Promise
const queueMicrotaskIntrinsic = queueMicrotask

const TIMERS_IN_A_TRANSACTION = 'a transaction is open: the call holds the single writer'
const TIMERS_IN_A_HOOK = 'a guard or a hook holds a write runtime'
const TIMERS_IN_A_STEP = 'a data step of a migration has only sql'

// The timers that have not ended in this call, by id. An id is a positive integer, new in the runtime.
const pendingTimers = new MapConstructor()
let timerCount = 0

/** Forgets the timers of the call before it. Their requests are dropped by Rust at the end of that call. */
function resetTimers() {
    MapClear(pendingTimers)
}

/** Throws `unavailable_here` at the load, in a guard or a hook, and in a transaction (spec 6.1 and 8.6, ruling 34). */
function checkTimers(name) {
    if (!native.inCall()) throw unavailable(name, AT_LOAD)
    if (callKind === 'guard' || callKind === 'before' || callKind === 'beforeCommit' || callKind === 'offboard') {
        throw unavailable(name, TIMERS_IN_A_HOOK)
    }
    // A seat rule leaves `callKind` as the call around it left it (`runSeat`), so it is read from its own count.
    if (seatRules > 0) throw unavailable(name, IN_A_SEAT_RULE)
    if (callKind === 'migrationStep') throw unavailable(name, TIMERS_IN_A_STEP)
    if (openTransactions > 0) throw unavailable(name, TIMERS_IN_A_TRANSACTION)
}

const NOT_IN_A_SEED = 'a seed gives the same rows at each run, so it has no network, no timer, no mail and no push'

/** Throws `unavailable_here` in a seed call (plan 4d, ruling 10): its result must not depend on the world. */
function checkNotInSeed(name) {
    if (callKind === 'seed') throw unavailable(name, NOT_IN_A_SEED)
}

/** The delay in milliseconds: `NaN` and a negative value are 0, a value above 2^31 - 1 is 1, and a fraction is cut. */
function timerDelay(ms) {
    const delay = NumberConstructor(ms)
    if (NumberIsNaN(delay) || delay < 0) return 0
    if (delay > MAX_TIMER_DELAY) return 1
    return MathTrunc(delay)
}

/**
 * Throws `error` in a microtask: a job of the engine that threw ends the call with that error (spec 7.3), as an
 * uncaught error of a callback does. A rejection of a promise that nothing handles would not end it.
 */
function throwLater(error) {
    queueMicrotaskIntrinsic(() => {
        throw error
    })
}

/**
 * Treats a promise that a callback returned as its throw: a rejection ends the call with its error, through the same
 * `throwLater` as a sync throw. An async callback is the common form, and its rejection must not be lost.
 */
function throwIfRejected(result) {
    if (result === null || (typeof result !== 'object' && typeof result !== 'function')) return
    try {
        const then = result.then
        if (typeof then === 'function') ReflectApply(then, result, [undefined, throwLater])
    } catch (error) {
        throwLater(error)
    }
}

/** Runs the callback of `timer` in a microtask, and resolves after it. A throw of the callback is uncaught: it ends the call. */
function runCallback(timer) {
    return new PromiseConstructor((resolve) => {
        queueMicrotaskIntrinsic(() => {
            try {
                throwIfRejected(ReflectApply(timer.run, undefined, timer.args))
            } finally {
                resolve()
            }
        })
    })
}

/**
 * Runs one timer: one `timer` request for each period of an interval, and the next one after the callback of the
 * period. A request that fails (the clock is not there, the call is refused) ends the call with its error.
 */
async function runTimer(timer) {
    try {
        do {
            const request = sideRequest('timer', newSideHandle(), { at: native.nowMs() + timer.delay })
            timer.handle = request.h
            timer.waiting = true
            const answer = await ask(request)
            timer.waiting = false
            if (timer.cleared || answer.fired !== true) return
            if (!timer.repeat) MapDelete(pendingTimers, timer.id)
            await runCallback(timer)
        } while (timer.repeat && !timer.cleared)
    } catch (error) {
        throwLater(error)
    }
}

// The most timers that one call keeps in flight (controller ruling): a loop that sets timers with no end would
// otherwise grow without a bound.
const MAX_TIMERS_IN_FLIGHT = 1024
const MapSize = getter(Map.prototype, 'size')

function setTimer(name, run, ms, args, repeat) {
    checkNotInSeed(name)
    checkTimers(name)
    if (typeof run !== 'function') throw typeError(name, 'the callback must be a function')
    if (MapSize(pendingTimers) >= MAX_TIMERS_IN_FLIGHT) {
        throw new FerrobaseError('limit_exceeded', `${name} does not work here: a call keeps at most ${MAX_TIMERS_IN_FLIGHT} timers in flight`)
    }
    timerCount += 1
    // An interval of 0 ms would run with no end in a turn of the clock: its period is 1 ms at least.
    const delay = repeat ? maxOne(timerDelay(ms)) : timerDelay(ms)
    const timer = { id: timerCount, run, args, delay, repeat, handle: 0, waiting: false, cleared: false }
    MapSet(pendingTimers, timer.id, timer)
    runTimer(timer)
    return timer.id
}

function maxOne(delay) {
    return delay < 1 ? 1 : delay
}

/** Ends the request of the timer, so that its promise gets `{ "cancelled": true }`. */
async function cancelTimerRequest(handle) {
    try {
        await ask(sideRequest('cancel', handle))
    } catch (error) {
        // A refused cancel ends the call, as any other failure of a timer does.
        throwLater(error)
    }
}

function clearTimer(name, id) {
    checkNotInSeed(name)
    checkTimers(name)
    const timer = MapGet(pendingTimers, id)
    if (timer === undefined) return
    timer.cleared = true
    MapDelete(pendingTimers, id)
    if (timer.waiting) cancelTimerRequest(timer.handle)
}

const timerGlobals = [
    ['setTimeout', (run, ms, ...args) => setTimer('setTimeout', run, ms, args, false)],
    ['setInterval', (run, ms, ...args) => setTimer('setInterval', run, ms, args, true)],
    ['clearTimeout', (id) => clearTimer('clearTimeout', id)],
    ['clearInterval', (id) => clearTimer('clearInterval', id)],
]

for (let i = 0; i < timerGlobals.length; i++) {
    ReflectDefineProperty(globalThis, timerGlobals[i][0], {
        __proto__: null,
        value: timerGlobals[i][1],
        writable: true,
        configurable: true,
        enumerable: false,
    })
}
