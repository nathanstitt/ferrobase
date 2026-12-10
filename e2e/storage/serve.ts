import { createHash } from 'node:crypto'
import { createServer } from 'node:http'
import { resolve } from 'node:path'
import type { Duplex } from 'node:stream'
import { build } from 'esbuild'

export interface StoragePage {
    /** `http://127.0.0.1:<port>`; `/` and `/other` are two pages of one origin, each with the bundle; `/ws` is a WebSocket. */
    url: string
    close(): Promise<void>
}

const repo = resolve(import.meta.dirname, '../..')

const page = (title: string) =>
    `<!doctype html><html><head><meta charset="utf-8"><title>${title}</title><script src="/bundle.js"></script></head><body></body></html>`

/** Bundles `entry` (a path from the repository root) with esbuild as an IIFE with the global name `ferrobaseTest`, and serves it. */
export async function startStoragePage(entry: string): Promise<StoragePage> {
    const result = await build({
        entryPoints: [resolve(repo, entry)],
        bundle: true,
        format: 'iife',
        globalName: 'ferrobaseTest',
        write: false,
    })
    const [output] = result.outputFiles
    if (output === undefined || result.outputFiles.length !== 1) {
        throw new Error(`esbuild gave ${result.outputFiles.length} output files for ${entry}, not 1`)
    }
    const bundle = output.text
    const server = createServer((request, response) => {
        if (request.url === '/' || request.url === '/other') {
            response.writeHead(200, { 'content-type': 'text/html; charset=utf-8' })
            response.end(page(request.url === '/' ? 'a' : 'other'))
        } else if (request.url === '/bundle.js') {
            response.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8' })
            response.end(bundle)
        } else {
            response.writeHead(404)
            response.end()
        }
    })
    // `/ws` accepts a WebSocket and keeps it open with no frames: a page with an open WebSocket (the facts of the
    // back/forward cache). The handshake of RFC 6455, section 4.2.2.
    const sockets = new Set<Duplex>()
    server.on('upgrade', (request, socket) => {
        const key = request.headers['sec-websocket-key']
        if (request.url !== '/ws' || typeof key !== 'string') {
            socket.end('HTTP/1.1 404 Not Found\r\n\r\n')
            return
        }
        const accept = createHash('sha1').update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64')
        socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`)
        sockets.add(socket)
        socket.on('close', () => sockets.delete(socket))
        socket.on('error', () => sockets.delete(socket))
    })
    await new Promise<void>((done, fail) => {
        server.once('error', fail)
        server.listen(0, '127.0.0.1', done)
    })
    const address = server.address()
    if (address === null || typeof address === 'string') throw new Error('the storage page server has no TCP port')
    return {
        url: `http://127.0.0.1:${address.port}`,
        close: () =>
            new Promise<void>((done, fail) => {
                for (const socket of sockets) socket.destroy()
                server.closeAllConnections()
                server.close((error) => (error === undefined ? done() : fail(error)))
            }),
    }
}
