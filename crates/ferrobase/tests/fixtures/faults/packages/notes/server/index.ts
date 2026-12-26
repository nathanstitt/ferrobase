// The server code of the fault tests (docs/specs/2026-12-06-js-runtime-3-design.md, section 16.4). A hook acts on the
// title of a note, a job on its payload; `crates/ferrobase/tests/faults.rs` and `jobs_property.rs` name each title.
// `__test` is the object of the test build of the engine; the server code of a release build has no such global.
// This file is built, not type-checked: the fixture has no `package.json`.
import { hooks, jobs, reject } from 'ferrobase:server'

declare const __test: {
    wait(name: string): Promise<void>
    mark(name: string): void
    flag(name: string): boolean
    panic(): void
}

// The number that the swap test (F8) rewrites: the second bundle has another one.
const VERSION = 1

// The row of the property test that says how many runs of any job still throw. The test writes it.
const FAIL_ID = '01ARZ3NDEKTSV4RRFFQ69G5FAV'

// Holds objects until the memory limit of the runtime ends the call. The loop has a bound, so that a runtime with no
// memory limit (the mutation of F2) ends the call with a throw and does not use the memory of the machine.
function fillMemory(): never {
    const fill: object[] = []
    for (let i = 0; i < 2_000_000; i++) fill.push({ i })
    throw new Error('the memory limit did not end the call')
}

// The faults of a hook. A title that is not here changes nothing.
hooks.before('notes/notes', 'create', async ({ record }) => {
    const title: string = record.title
    if (title === 'loop') {
        __test.mark('loop')
        for (;;) {
            // never ends
        }
    }
    if (title === 'fill') {
        __test.mark('fill')
        fillMemory()
    }
    if (title.startsWith('hold:')) await __test.wait(title.slice('hold:'.length))
    if (title.startsWith('f8')) {
        if (title === 'f8-hold') await __test.wait('f8')
        record.title = `${title}-v${VERSION}`
    }
})

// F4, F7 and the property test: a hook that enqueues a job, in the transaction of the write.
hooks.before('notes/notes', 'create', async ({ record }) => {
    const title: string = record.title
    if (title.startsWith('f4')) await jobs.enqueue('job-ran', {})
    if (title === 'f7') await jobs.enqueue('keyed', {}, { key: 'k' })
    if (title === 'f7-later') await jobs.enqueue('keyed', {}, { key: 'k', delay: 60_000 })
    if (title.startsWith('enqueue:')) {
        // `enqueue:<key, or - for none>:<delay in s>[:rejected]`. The note keeps the id that the enqueue returned.
        const [, key, delay] = title.split(':')
        const options = key === '-' ? { delay: Number(delay) * 1000 } : { key: `k${key}`, delay: Number(delay) * 1000 }
        record.job = await jobs.enqueue('counted', { note: record.id }, options)
    }
})

// A hook after the enqueue: the rejected write of F3, F4 and the property test.
hooks.before('notes/notes', 'create', ({ record }) => {
    const title: string = record.title
    if (title === 'reject' || title === 'f4-reject' || (title.startsWith('enqueue:') && title.endsWith(':rejected'))) {
        __test.mark('reject-hook')
        throw reject('bad_title', 'the note is refused', { field: 'title' })
    }
})

// What an `after` hook does: F4 (a gate, then a row), F8 (the version of the bundle that runs it) and F10 (a gate).
hooks.after('notes/notes', 'create', async ({ record, db }) => {
    const title: string = record.title
    if (title === 'f4') {
        await __test.wait('f4-after')
        await db.create('notes/results', { name: 'ran' })
    }
    if (title.startsWith('f8')) await db.create('notes/results', { name: `after-v${VERSION}`, tag: title })
    if (title === 'f10') {
        await __test.wait('f10-after')
        await db.create('notes/results', { name: 'after-f10', attempt: 1 })
    }
})

// F4: one row for each run.
jobs.define('job-ran', async ({ db }) => {
    await db.create('notes/results', { name: 'job-ran' })
})

// F6: a job that throws at each run. Each run writes with its own key, so that each run makes a new row.
jobs.define('always-fails', async ({ job, db }) => {
    await db.create('notes/results', { name: 'always-fails', attempt: job.attempt }, { key: `always-fails-attempt-${job.attempt}` })
    throw new Error('the job fails')
})

// F7: a job that waits at a gate, and then records its run.
jobs.define('keyed', async ({ job, db }) => {
    await __test.wait('f7')
    await db.create('notes/results', { name: 'keyed', attempt: job.attempt, tag: job.id })
})

// The property test. Each run marks its job and attempt first, so that a run that a replay would hide is still seen. While
// the flag `hold` is set, a run waits at its gate (a stop cuts it). A run throws while the counter row says so, and a run
// that goes on records its end.
jobs.define('counted', async ({ job, db }) => {
    __test.mark(`run:${job.id}:${job.attempt}`)
    if (__test.flag('hold')) await __test.wait('hold')
    const left = await db.get('notes/results', FAIL_ID)
    if (left !== null && left.attempt > 0) {
        await db.update('notes/results', FAIL_ID, { attempt: left.attempt - 1 }, { key: `${job.id}-fail-${job.attempt}` })
        throw new Error('the job fails')
    }
    await db.create('notes/results', { name: 'done', tag: job.id }, { key: `${job.id}-done` })
})

// The jobs of F5, F9, F10, F10b and F12. `name` is the row of the run, and the label of the job in the test. At the first
// attempt only, the job waits at the gate `gate`, and then does `then`: `loop` (no end), `fill` (all memory), `panic` (a
// panic in a primitive) or `tx` (a transaction that creates the note `note` and waits at its gate inside it; with
// `before`, it waits at the gate `before` first, with no transaction open). A run that goes on writes the row `name`
// with its attempt.
jobs.define('work', async ({ payload, job, db }) => {
    const spec: { name: string; gate?: string; then?: string; note?: string; before?: string } = payload
    const first = job.attempt === 1
    if (spec.then === 'tx') {
        if (first && spec.before) await __test.wait(spec.before)
        await db.transaction(async (tx) => {
            await tx.create('notes/notes', { id: spec.note, title: spec.name })
            if (first && spec.gate) await __test.wait(spec.gate)
        })
    } else {
        if (first && spec.gate) await __test.wait(spec.gate)
        if (first && spec.then === 'loop') {
            __test.mark(`loop:${spec.name}`)
            for (;;) {
                // never ends
            }
        }
        if (first && spec.then === 'fill') {
            fillMemory()
        }
        if (first && spec.then === 'panic') __test.panic()
    }
    await db.create('notes/results', { name: spec.name, attempt: job.attempt })
})
