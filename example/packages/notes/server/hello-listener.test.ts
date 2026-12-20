// The listener `notes.hello` of `hello-listener.ts` (the example of spec section 7) through `ferrobase test-server`
// (`@ferrobase/client/testing`, spec 8.13): `test-server` binds it on 127.0.0.1 with a free port, and a client of
// `node:net` reads the greeting, signs in with a token of `server.signIn`, and ends with `QUIT`.
import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, rmSync, symlinkSync } from 'node:fs'
import { connect, type Socket } from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { startServer, type TestServer } from '@ferrobase/client/testing'
import { afterAll, beforeAll, expect, it } from 'vitest'

const example = resolve(import.meta.dirname, '../../..')
const binary = process.env.FERROBASE_BIN ?? resolve(example, '../target/release/ferrobase')

let root = ''
let server: TestServer | undefined

// A copy of the example and its web build, so that the test writes nothing into the example.
beforeAll(async () => {
    process.env.FERROBASE_BIN = binary
    root = mkdtempSync(join(tmpdir(), 'ferrobase-hello-'))
    const app = join(root, 'app')
    const web = join(root, 'web')
    cpSync(example, app, { recursive: true, filter: (path) => !/\/(node_modules|dist)$/.test(path) && !path.endsWith('/vite.config.ts') })
    symlinkSync(join(example, 'node_modules'), join(app, 'node_modules'))
    execFileSync(binary, ['build', '--app', app, '--out', web], { stdio: ['ignore', 'ignore', 'inherit'] })
    server = await startServer({ app, prebuilt: web })
})

afterAll(async () => {
    await server?.stop()
    rmSync(root, { recursive: true, force: true })
})

/** The lines that the peer reads from `socket`, without their CRLF; `null` at the end of the stream. */
function linesOf(socket: Socket): () => Promise<string | null> {
    const lines = createInterface({ input: socket, crlfDelay: Number.POSITIVE_INFINITY })[Symbol.asyncIterator]()
    return async () => {
        const { value, done } = await lines.next()
        return done ? null : value
    }
}

it('the hello listener greets, signs in with a token of signIn, and ends at QUIT', async () => {
    if (server === undefined) throw new Error('the server did not start')
    const address = server.listeners['notes.hello']
    if (address === undefined) throw new Error(`test-server did not bind notes.hello: ${JSON.stringify(server.listeners)}`)
    const member = await server.signIn()
    const socket = connect(address)
    const next = linesOf(socket)
    expect(await next()).toBe('HELLO')
    socket.write('NOPE\r\n')
    expect(await next()).toBe('ERR')
    socket.write(`AUTH ${member.token}\r\n`)
    expect(await next()).toBe(`OK ${member.id}`)
    socket.write('QUIT\r\n')
    expect(await next()).toBe('BYE')
    expect(await next()).toBeNull()
})
