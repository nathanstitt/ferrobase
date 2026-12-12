// The stdin of a `ferrobase` command of the tests (tests/child-stdin.ts): a command that reads no input exits before
// the input reaches it, and that is no error of the run; the exit status and the output of the command are the result.

import { describe, expect, it } from 'vitest'
import { BINARY, run } from './auth-server.ts'

/** More input than a pipe holds: the write cannot end before the child reads it, and this child never reads it. */
const BIG_INPUT = 'x'.repeat(8 * 1024 * 1024)

describe('the stdin of a command', () => {
    it('a command that reads no input and exits gives its output, and its unread input is no error', async () => {
        const answer = await run(BINARY, ['--version'], BIG_INPUT)
        expect(answer.code).toBe(0)
        expect(answer.stdout).toContain('ferrobase')
    })

    it('a command that fails before it reads its input shows its failure', async () => {
        const answer = await run(BINARY, ['no-such-command'], BIG_INPUT)
        expect(answer.code).not.toBe(0)
    })

    it('a command with no input gets a closed stdin and gives its output', async () => {
        const answer = await run(BINARY, ['--version'])
        expect(answer).toMatchObject({ code: 0 })
    })
})
