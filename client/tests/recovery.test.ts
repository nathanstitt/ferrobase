// The states of the recovery (client/src/recovery.ts) with a host of the test: the order of prune, rederive and the
// sweeps at the end of a recovery, a throw in that end, and the end of the degraded state at the next `ready`.
import { describe, expect, it } from 'vitest'
import type { FilingRun } from '../src/filing.ts'
import { FerrobaseError } from '../src/protocol.ts'
import { Recovery, type RecoveryHost, type RecoveryState } from '../src/recovery.ts'

const ERROR = new FerrobaseError('handler_failed', 'a pass threw')

/** A sync run of the test: each step logs its name; `sweep` runs `onSweep` first. */
function run(name: string, log: string[], onSweep: () => void = () => {}): FilingRun {
    return {
        restart: () => {},
        awaitAnswers: () => {},
        holders: () => [],
        prune: () => log.push(`${name} prune`),
        sweep: () => {
            onSweep()
            log.push(`${name} sweep`)
        },
    }
}

interface TestHost extends RecoveryHost {
    readonly log: string[]
    readonly reported: FerrobaseError[]
    runList: FilingRun[]
    // The owners that `ask` and `awaitAnswers` give to the recovery.
    askOwners: object[]
    readyOwners: object[]
}

function host(): TestHost {
    const made: TestHost = {
        log: [],
        reported: [],
        runList: [],
        askOwners: [],
        readyOwners: [],
        runs: () => made.runList,
        ask: (_error, _owner, wait) => {
            made.log.push('ask')
            for (const owner of made.askOwners) {
                wait(owner, null)
            }
        },
        awaitAnswers: (wait) => {
            made.log.push('await answers')
            for (const owner of made.readyOwners) {
                wait(owner, null)
            }
        },
        rederive: () => made.log.push('rederive'),
        report: (error) => {
            made.reported.push(error)
        },
    }
    return made
}

// Every microtask of this tick has run: the end of a recovery runs in a microtask.
const tick = () => new Promise<void>((resolve) => setImmediate(resolve))

describe('the recovery', () => {
    it('the sweeps of the end of a recovery run inside finishing, after prune and rederive; then the state is idle', async () => {
        const h = host()
        const states: RecoveryState[] = []
        const recovery = new Recovery(h)
        h.runList = [run('a', h.log, () => states.push(recovery.state))]
        recovery.start(ERROR, undefined)
        await tick()
        expect(h.log).toEqual(['ask', 'a prune', 'rederive', 'a sweep'])
        expect(states).toEqual(['finishing'])
        expect(recovery.state).toBe('idle')
    })

    it('the sweeps wait while a recovery asks and in its end before rederive, and are free in its own sweep step', async () => {
        const h = host()
        const recovery = new Recovery(h)
        const seen: [string, boolean][] = []
        const owner = {}
        h.askOwners = [owner]
        h.runList = [
            {
                ...run('a', h.log, () => seen.push(['sweep', recovery.holdsSweeps])),
                prune: () => seen.push(['prune', recovery.holdsSweeps]),
            },
        ]
        recovery.start(ERROR, undefined)
        seen.push(['asking', recovery.holdsSweeps])
        recovery.settle(owner)
        await tick()
        expect(seen).toEqual([
            ['asking', true],
            ['prune', true],
            ['sweep', false],
        ])
    })

    it('a recovery that starts inside the end of another is not overwritten by a later throw of that end: it stays asking, and finishes when its owner answers', async () => {
        const h = host()
        const recovery = new Recovery(h)
        const owner = {}
        // The first sweep starts a new recovery (as a pass would that a store write of the sweep starts); the second
        // sweep throws.
        h.runList = [
            run('a', h.log, () => {
                h.askOwners = [owner]
                recovery.start(ERROR, undefined)
            }),
            run('b', h.log, () => {
                throw new Error('the store refuses the sweep')
            }),
        ]
        recovery.start(ERROR, undefined)
        await tick()
        expect(recovery.state).toBe('asking')
        h.runList = []
        recovery.settle(owner)
        await tick()
        expect(recovery.state).toBe('idle')
    })

    it('a throw of a pass during the end that the pass does not throw out (a host that swallows it) still makes the end fail: degraded', async () => {
        const h = host()
        const recovery = new Recovery(h)
        h.runList = [run('a', h.log, () => recovery.thrown(ERROR))]
        recovery.start(ERROR, undefined)
        await tick()
        expect(recovery.state).toBe('degraded')
        expect(h.reported.map((error) => error.code)).toEqual(['handler_failed'])
    })

    it('degraded ends at the next ready: it waits for the answers of that ready, then runs prune, rederive and the sweeps again', async () => {
        const h = host()
        const recovery = new Recovery(h)
        let fail = true
        h.runList = [
            run('a', h.log, () => {
                if (fail) {
                    throw new Error('the store refuses the sweep')
                }
            }),
        ]
        recovery.start(ERROR, undefined)
        await tick()
        expect(recovery.state).toBe('degraded')
        expect(recovery.holdsSweeps).toBe(true)
        fail = false
        h.log.length = 0
        const owner = {}
        h.readyOwners = [owner]
        recovery.ready()
        expect(recovery.state).toBe('asking')
        await tick()
        expect(h.log).toEqual(['await answers'])
        recovery.settle(owner)
        await tick()
        expect(h.log).toEqual(['await answers', 'a prune', 'rederive', 'a sweep'])
        expect(recovery.state).toBe('idle')
    })

    it('a ready with no owner to wait for finishes a degraded filing at once (in a microtask); a ready of an idle filing does nothing', async () => {
        const h = host()
        const recovery = new Recovery(h)
        recovery.ready()
        await tick()
        expect([recovery.state, h.log]).toEqual(['idle', []])
        let fail = true
        h.runList = [
            run('a', h.log, () => {
                if (fail) {
                    throw new Error('the store refuses the sweep')
                }
            }),
        ]
        recovery.start(ERROR, undefined)
        await tick()
        expect(recovery.state).toBe('degraded')
        fail = false
        h.log.length = 0
        recovery.ready()
        await tick()
        expect(h.log).toEqual(['await answers', 'a prune', 'rederive', 'a sweep'])
        expect(recovery.state).toBe('idle')
    })
})
