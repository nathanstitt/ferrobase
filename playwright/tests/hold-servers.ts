// The child process of the first test of orphans.test.ts, in the place of a Playwright worker: it starts two test servers
// with `startServer` (as the fixtures do), prints `{"pids": [...]}` on stdout, and then holds them until it is killed
// (the open pipes to the servers keep the process alive). `argv`: the app and the binary.
import { startServer } from '@ferrobase/client/testing'

const [app, binary] = process.argv.slice(2)
if (app === undefined || binary === undefined) throw new Error('usage: hold-servers.ts <app> <binary>')
const first = await startServer({ app, binary })
const second = await startServer({ app, binary })
process.stdout.write(`${JSON.stringify({ pids: [first.pid, second.pid] })}\n`)
