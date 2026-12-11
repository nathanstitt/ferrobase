import { expect, test } from '@playwright/test'
import { latestOnly } from '../example/lib/latest-load.ts'

// The example's list of refused writes loads again after each refusal and each dismiss. Two loads can end out of order:
// only the outcome of the newest load may reach the page, else a dismissed row comes back for a moment (the review of
// Tasks 17 and 18). A unit test in Node: no page and no server. Each step waits on a promise that the test settles.

function deferred<T>() {
    let resolve: (value: T) => void = () => {}
    let reject: (cause: unknown) => void = () => {}
    const promise = new Promise<T>((res, rej) => {
        resolve = res
        reject = rej
    })
    return { promise, resolve, reject }
}

test('an older load that ends after a newer one is dropped', async () => {
    const shown: string[] = []
    const failed: unknown[] = []
    const run = latestOnly<string>((value) => shown.push(value), (cause) => failed.push(cause))
    const older = deferred<string>()
    const newer = deferred<string>()
    const first = run(() => older.promise)
    const second = run(() => newer.promise)
    newer.resolve('newer')
    await second
    older.resolve('older')
    await first
    expect({ shown, failed }).toEqual({ shown: ['newer'], failed: [] })
})

test('the failure of an older load is dropped; the failure of the newest one is given', async () => {
    const shown: string[] = []
    const failed: unknown[] = []
    const run = latestOnly<string>((value) => shown.push(value), (cause) => failed.push(cause))
    const older = deferred<string>()
    const newer = deferred<string>()
    const first = run(() => older.promise)
    const second = run(() => newer.promise)
    older.reject('old cause')
    await first
    newer.reject('new cause')
    await second
    expect({ shown, failed }).toEqual({ shown: [], failed: ['new cause'] })
})

test('a load that throws before it gives a promise counts as a failed load', async () => {
    const failed: unknown[] = []
    const run = latestOnly<string>(() => {}, (cause) => failed.push(cause))
    await run(() => {
        throw new Error('no store')
    })
    expect(failed.map(String)).toEqual(['Error: no store'])
})
