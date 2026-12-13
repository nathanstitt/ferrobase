// Starts a test server for `tests/testing.test.ts` and ends the process with the server running: the exit of the process is
// what stops the server (`argv`: the app and its web build).
import { startServer } from '../../../src/testing.ts'

const [app, prebuilt] = process.argv.slice(2)
if (app === undefined || prebuilt === undefined) throw new Error('usage: leave-running.ts <app> <web>')
process.env.FERROBASE_BIN ??= new URL('../../../../target/release/ferrobase', import.meta.url).pathname
await startServer({ app, prebuilt })
process.exit(0)
