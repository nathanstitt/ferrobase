import { describe, expect, it } from 'vitest'
import { createSettle, type Outcome } from '../../example/lib/settle.ts'
import { FerrobaseError } from '../src/protocol.ts'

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
        const shown: Outcome[] = []
        const settle = createSettle((outcome) => shown.push(outcome))
        const first = pending()
        const second = pending()
        const firstDone = settle(first.transaction)
        const secondDone = settle(second.transaction)
        // The newer write is rejected at once; the older one is confirmed after it.
        second.reject(new Error('A note needs a title'))
        await secondDone
        first.resolve()
        await firstDone
        expect(shown.at(-1)?.message).toBe('A note needs a title')
    })

    it('clears the message when the latest transaction succeeds', async () => {
        const shown: Outcome[] = []
        const settle = createSettle((outcome) => shown.push(outcome))
        const first = pending()
        const done = settle(first.transaction)
        first.reject(new Error('nope'))
        await done
        const second = pending()
        const secondDone = settle(second.transaction)
        second.resolve()
        await secondDone
        expect(shown.at(-1)).toEqual({ message: '' })
    })

    it('gives the field of a rejection that names one, and no field otherwise', async () => {
        const shown: Outcome[] = []
        const settle = createSettle((outcome) => shown.push(outcome))
        const named = pending()
        const namedDone = settle(named.transaction)
        named.reject(new FerrobaseError('rejected', 'A note needs a title', undefined, { field: 'title', reason: 'title_required' }))
        await namedDone
        expect(shown.at(-1)).toEqual({ message: 'A note needs a title', field: 'title' })
        const plain = pending()
        const plainDone = settle(plain.transaction)
        plain.reject(new Error('nope'))
        await plainDone
        expect(shown.at(-1)).toEqual({ message: 'nope', field: undefined })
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
