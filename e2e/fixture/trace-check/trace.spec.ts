import { readdir, readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { expect, test } from '@playwright/test'
import { zipTexts } from '../zip'
import { PROBE_OUTPUT } from './probe-output'

// The control token never reaches a trace (Task 6 fix round 1): signInPage makes the session in Node and gives the
// browser context only a single-use claim code. The project `trace-probe` runs first (a dependency) and leaves the trace
// of a failing spec that used signInPage; this test reads each file of that trace.zip. No file has the header
// `x-ferrobase-control`, and none has a control token: `fbc_` and 43 characters of base64url (`random::token("fbc_")`,
// 32 bytes), which matches the token of each server, not only one. The positive control: the trace has the claim request
// of signInPage, so the network of the context is in the trace.
test('the trace of a failing spec that used signInPage holds no control token', async () => {
    const traces = (await readdir(PROBE_OUTPUT, { recursive: true })).filter((name) => name.endsWith('trace.zip'))
    expect(traces, `the traces of ${PROBE_OUTPUT}`).toHaveLength(1)
    const texts = zipTexts(await readFile(join(PROBE_OUTPUT, traces[0] ?? '')))
    const all = [...texts.values()].join('\n')
    // Booleans, not `not.toContain`: a failure must not print the text of the trace, which would then hold the token.
    expect(all.toLowerCase().includes('x-ferrobase-control'), 'the trace has the header x-ferrobase-control').toBe(false)
    expect(/(?<![A-Za-z0-9_-])fbc_[A-Za-z0-9_-]{43}(?![A-Za-z0-9_-])/.test(all), 'the trace has a control token').toBe(false)
    expect(all.includes('/_test/claim'), 'the trace has the claim request').toBe(true)
})
