// The identity check of `alive` (processes.ts): a recorded pid is the same process only with the same start time, so a
// pid that another process got again is not taken for the recorded one.
// Run: `node --test tests/processes.test.ts` in playwright/.
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { alive, record } from './processes.ts'

test('a running process with its recorded start time is alive', () => {
    assert.equal(alive(record(process.pid)), true)
})

test('the pid of a running process with another start time is not the recorded process', () => {
    assert.equal(alive({ pid: process.pid, start: 'x' }), false)
})
