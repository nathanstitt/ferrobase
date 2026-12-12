// The ruling after Task 20: no server and no CLI of a test uses the real home. tests/global-setup.ts sets `HOME` and
// `XDG_RUNTIME_DIR` of the run to a directory of its own, and each test file, and each process that it starts,
// inherits them.

import { execFileSync } from 'node:child_process'
import { statSync } from 'node:fs'
import { expect, it } from 'vitest'

it('a process of a test has the home of the run, not the real home', () => {
    const home = process.env.HOME ?? ''
    expect(home).toMatch(/^\/tmp\/fbhome/)
    expect(process.env.XDG_RUNTIME_DIR).toBe(`${home}/run`)
    expect(statSync(`${home}/run`).mode & 0o777).toBe(0o700)
    // A child process inherits it, as a server and a CLI of a test do.
    expect(execFileSync('/bin/sh', ['-c', 'printf %s "$HOME"'], { encoding: 'utf8' })).toBe(home)
})
