import { describe, expect, it } from 'vitest'
import { createSettle } from '../../example/lib/settle.ts'

/** A transaction whose outcome the test decides. */
function pending() {
    let resolve: () => void = () => {}
    let reject: (error: Error) => void = () => {}
    const promise = new Promise<void>((res, rej) => {
        resolve = res
        reject = rej
    })
    return { transaction: { when: (_state: 'settled') => promise }, resolve, reject }
}

describe('the example app settles transactions', () => {
    it('keeps a rejection that a slower, older success would clear', async () => {
        const shown: string[] = []
        const settle = createSettle((message) => shown.push(message))
        const first = pending()
        const second = pending()
        const firstDone = settle(first.transaction)
        const secondDone = settle(second.transaction)
        // The newer write is rejected at once; the older one is confirmed after it.
        second.reject(new Error('A note needs a title'))
        await secondDone
        first.resolve()
        await firstDone
        expect(shown.at(-1)).toBe('A note needs a title')
    })

    it('clears the message when the latest transaction succeeds', async () => {
        const shown: string[] = []
        const settle = createSettle((message) => shown.push(message))
        const first = pending()
        const done = settle(first.transaction)
        first.reject(new Error('nope'))
        await done
        const second = pending()
        const secondDone = settle(second.transaction)
        second.resolve()
        await secondDone
        expect(shown.at(-1)).toBe('')
    })

    it('counts the transactions that wait for their store step, until each one settles or fails', async () => {
        let saving = 0
        const settle = createSettle(
            () => {},
            (delta) => {
                saving += delta
            }
        )
        const first = pending()
        const second = pending()
        const firstDone = settle(first.transaction)
        const secondDone = settle(second.transaction)
        const during = saving
        first.resolve()
        await firstDone
        const afterOne = saving
        second.reject(new Error('queue_full'))
        await secondDone
        expect([during, afterOne, saving]).toEqual([2, 1, 0])
    })
})
