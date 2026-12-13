// `Event`, `EventTarget`, `AbortSignal` and `AbortController` (plan 3b, Task 4). `DOMException` is the one of the engine.
//
// There is no tree: an event has only the phase at the target, so no capture and no bubbling take part, and `capture`
// of a listener only tells two registrations of one callback apart.

const AT_TARGET = 2

/** The state of each event, by event: what `dispatch` changes and the getters read. */
const eventStates = new WeakMapConstructor()

function eventState(event, name) {
    const state = WeakMapGet(eventStates, event)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not an Event`)
    return state
}

function dictionaryFlag(init, key) {
    return init !== undefined && init !== null && !!init[key]
}

class Event {
    constructor(type, init) {
        if (arguments.length === 0) throw missingArguments("Failed to construct 'Event'", 1, 0)
        if (init !== undefined && init !== null && typeof init !== 'object' && typeof init !== 'function') {
            throw typeError("Failed to construct 'Event'", 'the second argument must be an object')
        }
        markPlatform(this)
        WeakMapSet(eventStates, this, {
            type: StringConstructor(type),
            bubbles: dictionaryFlag(init, 'bubbles'),
            cancelable: dictionaryFlag(init, 'cancelable'),
            composed: dictionaryFlag(init, 'composed'),
            target: null,
            currentTarget: null,
            phase: 0,
            canceled: false,
            stopped: false,
            stoppedNow: false,
            dispatching: false,
            time: native.nowMs(),
        })
        ReflectDefineProperty(this, 'isTrusted', { __proto__: null, value: false, writable: false, configurable: false, enumerable: true })
    }

    get type() {
        return eventState(this, 'Event.type').type
    }

    get target() {
        return eventState(this, 'Event.target').target
    }

    get srcElement() {
        return eventState(this, 'Event.srcElement').target
    }

    get currentTarget() {
        return eventState(this, 'Event.currentTarget').currentTarget
    }

    get eventPhase() {
        return eventState(this, 'Event.eventPhase').phase
    }

    get bubbles() {
        return eventState(this, 'Event.bubbles').bubbles
    }

    get cancelable() {
        return eventState(this, 'Event.cancelable').cancelable
    }

    get composed() {
        return eventState(this, 'Event.composed').composed
    }

    get defaultPrevented() {
        return eventState(this, 'Event.defaultPrevented').canceled
    }

    get timeStamp() {
        return eventState(this, 'Event.timeStamp').time
    }

    get cancelBubble() {
        return eventState(this, 'Event.cancelBubble').stopped
    }

    set cancelBubble(value) {
        const state = eventState(this, 'Event.cancelBubble')
        if (value) state.stopped = true
    }

    composedPath() {
        const state = eventState(this, 'Event.composedPath')
        return state.dispatching ? [state.currentTarget] : []
    }

    preventDefault() {
        const state = eventState(this, 'Event.preventDefault')
        if (state.cancelable) state.canceled = true
    }

    stopPropagation() {
        eventState(this, 'Event.stopPropagation').stopped = true
    }

    stopImmediatePropagation() {
        const state = eventState(this, 'Event.stopImmediatePropagation')
        state.stopped = true
        state.stoppedNow = true
    }
}

defineTag(Event.prototype, 'Event')
const EVENT_PHASES = ['NONE', 'CAPTURING_PHASE', 'AT_TARGET', 'BUBBLING_PHASE']
for (let value = 0; value < EVENT_PHASES.length; value++) {
    const descriptor = { __proto__: null, value, writable: false, configurable: false, enumerable: true }
    ReflectDefineProperty(Event, EVENT_PHASES[value], descriptor)
    ReflectDefineProperty(Event.prototype, EVENT_PHASES[value], descriptor)
}

/** The listeners of each event target, by target: a map of the type to a list of records. */
const listenerTables = new WeakMapConstructor()

function listenersOf(target) {
    let table = WeakMapGet(listenerTables, target)
    if (table === undefined) {
        table = new MapConstructor()
        WeakMapSet(listenerTables, target, table)
    }
    return table
}

function captureOf(options) {
    if (options === undefined || options === null) return false
    if (typeof options === 'object' || typeof options === 'function') return !!options.capture
    return !!options
}

/** Removes the element at `index` of `list` with no call of a replaceable method. */
function removeAt(list, index) {
    const length = list.length
    for (let i = index; i < length - 1; i++) defineValue(list, i, list[i + 1])
    ReflectDeleteProperty(list, length - 1)
    list.length = length - 1
}

/** The one place that adds a listener: `callback` is a function or an object with `handleEvent`. */
function addListener(target, type, callback, capture, once, signal) {
    if (callback === null || callback === undefined) return
    if (signal !== undefined && WeakMapGet(signalStates, signal).aborted) return
    const table = listenersOf(target)
    let list = MapGet(table, type)
    if (list === undefined) {
        list = []
        MapSet(table, type, list)
    }
    for (let i = 0; i < list.length; i++) {
        if (list[i].callback === callback && list[i].capture === capture) return
    }
    const record = { callback, capture, once, removed: false }
    append(list, record)
    if (signal !== undefined) {
        addListener(signal, 'abort', () => removeListener(target, type, callback, capture), false, true, undefined)
    }
}

function removeListener(target, type, callback, capture) {
    const list = MapGet(listenersOf(target), type)
    if (list === undefined) return
    for (let i = 0; i < list.length; i++) {
        if (list[i].callback === callback && list[i].capture === capture) {
            list[i].removed = true
            removeAt(list, i)
            return
        }
    }
}

/** Calls one listener. A throw is reported as an uncaught error: it ends the call, as one of a timer callback does. */
function invokeListener(record, target, event) {
    try {
        const callback = record.callback
        if (typeof callback === 'function') {
            throwIfRejected(ReflectApply(callback, target, [event]))
        } else {
            const handle = callback.handleEvent
            if (typeof handle !== 'function') throw typeError('EventTarget', 'the listener object has no handleEvent function')
            throwIfRejected(ReflectApply(handle, callback, [event]))
        }
    } catch (error) {
        throwLater(error)
    }
}

/** Runs the listeners of `event` at `target` and gives false when a listener cancelled it. */
function dispatch(target, event) {
    const state = eventState(event, 'EventTarget.dispatchEvent')
    if (state.dispatching) throw domException('The event is already being dispatched', 'InvalidStateError')
    state.dispatching = true
    state.target = target
    state.currentTarget = target
    state.phase = AT_TARGET
    const list = MapGet(listenersOf(target), state.type)
    if (list !== undefined) {
        // A copy: a listener that adds or removes listeners does not change this run. A removed one is skipped.
        const records = []
        for (let i = 0; i < list.length; i++) append(records, list[i])
        for (let i = 0; i < records.length && !state.stoppedNow; i++) {
            const record = records[i]
            if (record.removed) continue
            if (record.once) removeListener(target, state.type, record.callback, record.capture)
            invokeListener(record, target, event)
        }
    }
    state.phase = 0
    state.currentTarget = null
    state.dispatching = false
    state.stopped = false
    state.stoppedNow = false
    return !state.canceled
}

class EventTarget {
    constructor() {
        markPlatform(this)
    }

    addEventListener(type, callback, options) {
        if (arguments.length < 2) throw missingArguments("Failed to execute 'addEventListener' on 'EventTarget'", 2, arguments.length)
        const once = options !== null && typeof options === 'object' && !!options.once
        const signal = options !== null && typeof options === 'object' ? options.signal : undefined
        if (signal !== undefined && WeakMapGet(signalStates, signal) === undefined) {
            throw typeError("Failed to execute 'addEventListener' on 'EventTarget'", "the 'signal' option must be an AbortSignal")
        }
        addListener(this, StringConstructor(type), callback, captureOf(options), once, signal)
    }

    removeEventListener(type, callback, options) {
        if (arguments.length < 2) throw missingArguments("Failed to execute 'removeEventListener' on 'EventTarget'", 2, arguments.length)
        removeListener(this, StringConstructor(type), callback, captureOf(options))
    }

    dispatchEvent(event) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'dispatchEvent' on 'EventTarget'", 1, 0)
        return dispatch(this, event)
    }
}

defineTag(EventTarget.prototype, 'EventTarget')

/** The state of each abort signal, by signal: `{ aborted, reason, handler, handlerRegistered }`. */
const signalStates = new WeakMapConstructor()
const SIGNAL_TOKEN = ObjectFreeze({ __proto__: null })

function signalState(signal, name) {
    const state = WeakMapGet(signalStates, signal)
    if (state === undefined) throw new TypeErrorConstructor(`${name}: the receiver is not an AbortSignal`)
    return state
}

function newSignal() {
    return new AbortSignal(SIGNAL_TOKEN)
}

function abortError() {
    return domException('This operation was aborted', 'AbortError')
}

/** Aborts `signal` with `reason` (the abort algorithm of the DOM standard): one time, then the event. */
function abortSignal(signal, reason) {
    const state = WeakMapGet(signalStates, signal)
    if (state.aborted) return
    state.aborted = true
    state.reason = reason === undefined ? abortError() : reason
    dispatch(signal, new Event('abort'))
}

class AbortSignal extends EventTarget {
    constructor(token) {
        if (token !== SIGNAL_TOKEN) throw illegalConstructor()
        super()
        WeakMapSet(signalStates, this, { aborted: false, reason: undefined, handler: null, handlerRegistered: false })
    }

    get aborted() {
        return signalState(this, 'AbortSignal.aborted').aborted
    }

    get reason() {
        return signalState(this, 'AbortSignal.reason').reason
    }

    get onabort() {
        return signalState(this, 'AbortSignal.onabort').handler
    }

    set onabort(handler) {
        const state = signalState(this, 'AbortSignal.onabort')
        state.handler = typeof handler === 'function' || (handler !== null && typeof handler === 'object') ? handler : null
        if (state.handlerRegistered) return
        state.handlerRegistered = true
        const signal = this
        addListener(this, 'abort', (event) => {
            const current = state.handler
            if (typeof current === 'function') ReflectApply(current, signal, [event])
        }, false, false, undefined)
    }

    throwIfAborted() {
        const state = signalState(this, 'AbortSignal.throwIfAborted')
        if (state.aborted) throw state.reason
    }

    static abort(reason) {
        const signal = newSignal()
        abortSignal(signal, reason)
        return signal
    }

    static timeout(ms) {
        if (arguments.length < 1) throw missingArguments("Failed to execute 'timeout' on 'AbortSignal'", 1, 0)
        const delay = NumberConstructor(ms)
        if (!NumberIsFinite(delay) || delay < 0) throw typeError('AbortSignal.timeout', 'the time must be a non-negative number')
        const signal = newSignal()
        setTimer('AbortSignal.timeout', () => abortSignal(signal, domException('The operation was aborted due to timeout', 'TimeoutError')), delay, [], false)
        return signal
    }

    static any(signals) {
        if (!ArrayIsArray(signals)) throw typeError('AbortSignal.any', 'the argument must be an array of AbortSignal')
        const result = newSignal()
        for (let i = 0; i < signals.length; i++) {
            const state = signalState(signals[i], 'AbortSignal.any')
            if (state.aborted) {
                abortSignal(result, state.reason)
                return result
            }
        }
        for (let i = 0; i < signals.length; i++) {
            const source = signals[i]
            addListener(source, 'abort', () => abortSignal(result, signalState(source, 'AbortSignal.any').reason), false, true, undefined)
        }
        return result
    }
}

defineTag(AbortSignal.prototype, 'AbortSignal')

const controllerSignals = new WeakMapConstructor()

class AbortController {
    constructor() {
        WeakMapSet(controllerSignals, this, newSignal())
    }

    get signal() {
        return signalOf(this)
    }

    abort(reason) {
        abortSignal(signalOf(this), reason)
    }
}

function signalOf(controller) {
    const signal = WeakMapGet(controllerSignals, controller)
    if (signal === undefined) throw new TypeErrorConstructor('AbortController: the receiver is not an AbortController')
    return signal
}

defineTag(AbortController.prototype, 'AbortController')

defineGlobal('Event', Event)
defineGlobal('EventTarget', EventTarget)
defineGlobal('AbortSignal', AbortSignal)
defineGlobal('AbortController', AbortController)
