// The stdin of a child process of the tests (a `ferrobase` command). This module imports nothing from npm.

import type { ChildProcess } from 'node:child_process'

/**
 * Gives `stdin` to `child` and closes the pipe; with no input, closes the pipe with no write. A command that reads no
 * input (`data new-id`, `auth token`) can exit before a write reaches it, and the write then fails with EPIPE: that
 * error of the pipe says nothing, because the child's exit status and its output (the `execFile` callback) are the
 * result, and a command that failed shows there. Each other error of the pipe goes to `onError`.
 */
export function feedStdin(child: ChildProcess, stdin: string | undefined, onError: (error: Error) => void): void {
    const pipe = child.stdin
    if (pipe === null) return
    pipe.on('error', (error: NodeJS.ErrnoException) => {
        if (error.code !== 'EPIPE') onError(error)
    })
    if (stdin === undefined) {
        pipe.end()
    } else {
        pipe.end(stdin)
    }
}
