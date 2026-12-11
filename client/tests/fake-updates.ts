// A fake of One's native `Updates` object and of the other dependencies of the updates module
// (src/updates-core.ts). `native.check` and `native.fetch` answer from a script that the test sets; a call with an
// empty script fails the test at its end. `calls` records `check`, `fetch` and `reload` in order.

import { onTestFinished } from 'vitest'
import type { Manifest, NativeUpdates, UpdatesDeps } from '../src/updates-core.ts'

export type CheckResult = { type: 'none' } | { type: 'available'; manifest: Manifest }
export type FetchResult = { type: 'none' } | { type: 'fetched'; manifest: Manifest }

/** One step of a script: a result, a rejection (an `Error` with `code`), or a promise that the test holds. */
export type Step<T> = T | Error | Promise<T>

export interface FakeStart {
    isEnabled: boolean
    updateId: string | null
    isEmbeddedLaunch: boolean
    runtimeVersion: string | null
    bytecodeVersion: number | undefined
    now: number
    files: Record<string, string>
}

export interface FakeNative extends NativeUpdates {
    script: { check: Step<CheckResult>[]; fetch: Step<FetchResult>[] }
}

/** A rejection of One's native object: an `Error` with a `code`. */
export function nativeError(code: string | undefined, message: string): Error {
    const error = new Error(message)
    if (code !== undefined) Object.assign(error, { code })
    return error
}

export function fakeUpdates(start: Partial<FakeStart> = {}) {
    const calls: string[] = []
    const lines: string[] = []
    const unscripted: string[] = []
    const files = new Map<string, string>(Object.entries(start.files ?? {}))
    const timers = new Set<() => void>()
    const timerMs: number[] = []
    const foregroundListeners = new Set<() => void>()
    // `now`: the monotonic clock; `wall`: the wall clock (Date.now()). A test moves each one by itself.
    const clock = { now: start.now ?? 1_000_000, wall: 1_800_000_000_000 }

    onTestFinished(() => {
        if (unscripted.length > 0) throw new Error(`a call with an empty script: ${unscripted.join(', ')}`)
    })

    const take = <T>(name: string, script: Step<T>[]): Promise<T> => {
        calls.push(name)
        const step = script.shift()
        if (step === undefined) {
            unscripted.push(name)
            return Promise.reject(nativeError('E_TEST_UNSCRIPTED', `the test has no script for ${name}()`))
        }
        if (step instanceof Error) return Promise.reject(step)
        return Promise.resolve(step)
    }

    const native: FakeNative = {
        isEnabled: start.isEnabled ?? true,
        updateId: start.updateId === undefined ? 'running-id' : start.updateId,
        isEmbeddedLaunch: start.isEmbeddedLaunch ?? false,
        runtimeVersion: start.runtimeVersion === undefined ? '5e9a21c0075632d98638' : start.runtimeVersion,
        script: { check: [], fetch: [] },
        check: () => take('check', native.script.check),
        fetch: () => take('fetch', native.script.fetch),
        reload: () => {
            calls.push('reload')
            return Promise.resolve()
        },
    }

    const deps: UpdatesDeps = {
        native,
        readFile: (name) => Promise.resolve(files.get(name)),
        writeFile: (name, text) => {
            files.set(name, text)
            return Promise.resolve()
        },
        bytecodeVersion: 'bytecodeVersion' in start ? start.bytecodeVersion : 99,
        now: () => clock.now,
        wallNow: () => clock.wall,
        log: (line) => {
            lines.push(line)
        },
        timer: (ms, fire) => {
            timerMs.push(ms)
            timers.add(fire)
            return () => {
                timers.delete(fire)
            }
        },
        onForeground: (listener) => {
            foregroundListeners.add(listener)
            return () => {
                foregroundListeners.delete(listener)
            }
        },
    }

    return {
        deps,
        native,
        files,
        lines,
        calls,
        clock,
        /** The `ms` of each timer that the module started, in order. */
        timerMs,
        /** The count of the timers that are not fired and not cancelled. */
        pendingTimers: () => timers.size,
        /** The count of the foreground listeners that are not stopped. */
        foregroundListeners: () => foregroundListeners.size,
        /** Fires each timer that is not cancelled. */
        fireTimer() {
            const pending = [...timers]
            timers.clear()
            for (const fire of pending) fire()
        },
        /** The app comes to the foreground. */
        foreground() {
            for (const listener of [...foregroundListeners]) listener()
        },
    }
}
