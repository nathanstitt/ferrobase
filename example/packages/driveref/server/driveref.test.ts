// The reference package of spec 2d section 16 (plan 2d-3 Task 21), through `ferrobase test-server`: the export after an
// edit, the stable URL and the upload with `If-Match`. The partial path of the upload and the publish rule have doubles,
// because the test server cannot fail a slice or hold an export on order.
import { execFileSync } from 'node:child_process'
import { cpSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { connect, type Connection } from '@ferrobase/client'
import { startServer, type SignedIn, type TestServer } from '@ferrobase/client/testing'
import { openDocument } from '@ferrobase/client/yjs'
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import * as Y from 'yjs'
import { type ExportStore, publishExport } from './publish.ts'
import { applyUpload, type Documents, type Upload } from './upload.ts'

const example = resolve(import.meta.dirname, '../../..')
const binary = process.env.FERROBASE_BIN ?? resolve(example, '../target/release/ferrobase')

// Routes of this test only: an item of the caller, files from the converter, and facts of the server.
const SEED = `import { convert, files, routes, yjs } from 'ferrobase:server'

routes.post('/test-item', async (_request, ctx) => {
    const item = await ctx.db.create('driveref/items', { name: 'Report', owner: ctx.user.id })
    return Response.json({ id: item.id, doc: item.doc })
})

routes.post(
    '/test-docx',
    async (request) => {
        const { bytes } = await convert.file(new Uint8Array(await request.arrayBuffer()), { from: 'md', to: 'docx' })
        return new Response(bytes)
    },
    { public: true, stream: true }
)

routes.post(
    '/test-text',
    async (request) => Response.json(await convert.text(new Uint8Array(await request.arrayBuffer()), { format: 'docx' })),
    { public: true, stream: true }
)

routes.get('/test-versions/:id', async (_request, ctx) => {
    const versions = await yjs.versions({ collection: 'driveref/items', id: ctx.params.id ?? '', field: 'doc' })
    return Response.json({ labels: versions.map((version) => version.label) })
})

routes.get('/test-source/:id', async (_request, ctx) => {
    const item = await ctx.db.get('driveref/items', ctx.params.id ?? '')
    if (item === null || item.source === null) return new Response(null, { status: 404 })
    return new Response((await files.get(item.source)).body)
})
`

// The delay of the trigger is 30 seconds: one second more on the clock of the server ends it.
const PAST_THE_DELAY_MS = 31_000

let root = ''
let app = ''
let web = ''

beforeAll(() => {
    root = mkdtempSync(join(tmpdir(), 'ferrobase-driveref-'))
    app = join(root, 'app')
    web = join(root, 'web')
    cpSync(example, app, { recursive: true, filter: (path) => !/\/(node_modules|dist)$/.test(path) && !path.endsWith('/vite.config.ts') })
    symlinkSync(join(example, 'node_modules'), join(app, 'node_modules'))
    writeFileSync(join(app, 'packages/driveref/server/test-seed.ts'), SEED)
    const entry = join(app, 'packages/driveref/server/index.ts')
    writeFileSync(entry, `${readFileSync(entry, 'utf8')}\nimport './test-seed'\n`)
    execFileSync(binary, ['build', '--app', app, '--out', web], { stdio: ['ignore', 'ignore', 'inherit'] })
})

afterAll(() => {
    rmSync(root, { recursive: true, force: true })
})

const started: TestServer[] = []
const connections: Connection[] = []

afterEach(async () => {
    for (const connection of connections.splice(0)) connection.close()
    for (const server of started.splice(0)) await server.stop()
})

interface Item {
    server: TestServer
    user: SignedIn
    id: string
    doc: string
    /** The path of `/api/driveref/items/<id>`. */
    path: string
}

async function json(response: Response): Promise<Record<string, unknown>> {
    const body: unknown = await response.json()
    if (typeof body !== 'object' || body === null) throw new Error(`not an object: ${JSON.stringify(body)}`)
    return Object.fromEntries(Object.entries(body))
}

async function newItem(): Promise<Item> {
    const server = await startServer({ app, prebuilt: web, binary })
    started.push(server)
    return itemOn(server, await server.signIn())
}

async function itemOn(server: TestServer, user: SignedIn): Promise<Item> {
    const answer = await user.fetch('/api/driveref/test-item', { method: 'POST' })
    expect(answer.status).toBe(200)
    const { id, doc } = await json(answer)
    if (typeof id !== 'string' || typeof doc !== 'string') throw new Error('the test route gave no item')
    return { server, user, id, doc, path: `/api/driveref/items/${id}` }
}

/** A connection of the user of `item`; it closes after the test. */
function connected(item: Item): Connection {
    const url = `${item.server.url.replace('http:', 'ws:')}/ws`
    const connection = connect({ url, auth: async () => item.user.token })
    connections.push(connection)
    return connection
}

/** A connected provider of the document of `item`, with its own connection and the client id `clientID`. */
async function provider(item: Item, clientID: number): Promise<Y.Doc> {
    const connection = connected(item)
    const doc = new Y.Doc()
    doc.clientID = clientID
    await openDocument(connection, item.doc, doc).synced
    return doc
}

const paragraphsOf = (doc: Y.Doc): string[] =>
    doc
        .getXmlFragment('prosemirror')
        .toArray()
        .map((node) => (node instanceof Y.XmlElement ? node.toArray().map(String).join('') : ''))

/** Resolves at the update of `doc` that gives it the paragraphs `expected`. */
function shows(doc: Y.Doc, expected: string[]): Promise<void> {
    const matches = () => JSON.stringify(paragraphsOf(doc)) === JSON.stringify(expected)
    return new Promise((done) => {
        const check = () => {
            if (!matches()) return
            doc.off('update', check)
            done()
        }
        doc.on('update', check)
        check()
    })
}

/** Appends a paragraph in `writer`, and resolves when `watcher` has it: the server has committed it then. */
async function type(writer: Y.Doc, watcher: Y.Doc, text: string): Promise<void> {
    const expected = [...paragraphsOf(writer), text]
    const paragraph = new Y.XmlElement('paragraph')
    paragraph.insert(0, [new Y.XmlText(text)])
    writer.getXmlFragment('prosemirror').push([paragraph])
    await shows(watcher, expected)
}

/** The export of the item: the clock ends the delay of the trigger, and the job ends. */
async function exported(item: Item): Promise<Response> {
    await item.server.clock.advance(PAST_THE_DELAY_MS)
    await item.server.jobs.idle()
    return item.user.fetch(`${item.path}/file`)
}

async function tagNow(item: Item): Promise<string> {
    // The first read of an item with no export of its state asks for one.
    await item.user.fetch(`${item.path}/file`)
    const answer = await exported(item)
    expect(answer.status).toBe(200)
    await answer.arrayBuffer()
    const tag = answer.headers.get('ETag')
    if (tag === null) throw new Error('the export has no ETag')
    return tag
}

async function docx(item: Item, markdown: string): Promise<Uint8Array<ArrayBuffer>> {
    const answer = await item.server.fetch('/api/driveref/test-docx', { method: 'POST', body: markdown })
    expect(answer.status).toBe(200)
    return new Uint8Array(await answer.arrayBuffer())
}

async function textOf(item: Item, bytes: ArrayBuffer): Promise<string> {
    const answer = await item.server.fetch('/api/driveref/test-text', { method: 'POST', body: bytes })
    expect(answer.status).toBe(200)
    const { text } = await json(answer)
    if (typeof text !== 'string') throw new Error('convert.text gave no text')
    return text
}

async function put(item: Item, bytes: Uint8Array<ArrayBuffer>, tag?: string): Promise<Response> {
    const headers: Record<string, string> = tag === undefined ? {} : { 'If-Match': tag }
    return item.user.fetch(`${item.path}/file`, { method: 'PUT', body: bytes, headers })
}

async function seqOf(item: Item): Promise<number> {
    const answer = await item.user.fetch(`${item.path}/seq`)
    expect(answer.status).toBe(200)
    const { seq } = await json(answer)
    if (typeof seq !== 'number') throw new Error('the seq route gave no number')
    return seq
}

describe('the files of a document', () => {
    it('F1 an edit is exported after the delay, and F2 the tag gives 304', async () => {
        const item = await newItem()
        const writer = await provider(item, 1)
        const watcher = await provider(item, 2)
        await type(writer, watcher, 'Typed in the editor')

        const file = await exported(item)
        expect(file.status).toBe(200)
        expect(await textOf(item, await file.arrayBuffer())).toContain('Typed in the editor')
        const tag = file.headers.get('ETag') ?? ''
        expect(tag).toMatch(new RegExp(`^"${item.doc}\\.\\d+\\.[0-9a-f]{16}"$`))

        const same = await item.user.fetch(`${item.path}/file`, { headers: { 'If-None-Match': tag } })
        expect(same.status).toBe(304)
        expect((await item.user.fetch(`${item.path}/file`, { headers: { 'If-None-Match': '"other"' } })).status).toBe(200)

        for (const header of [`W/${tag}`, `"other", ${tag}`, `"other",W/${tag}`, '*']) {
            const answer = await item.user.fetch(`${item.path}/file`, { headers: { 'If-None-Match': header } })
            expect([header, answer.status]).toEqual([header, 304])
        }
    })

    it('F3 an upload with the current tag changes the document', async () => {
        const item = await newItem()
        const writer = await provider(item, 1)
        const watcher = await provider(item, 2)
        await type(writer, watcher, 'Kept line')
        await type(writer, watcher, 'Old line')
        const tag = await tagNow(item)

        const answer = await put(item, await docx(item, 'Kept line\n\nNew line\n'), tag)
        expect(answer.status).toBe(204)
        expect(answer.headers.get('ETag')).not.toBe(tag)
        await shows(watcher, ['Kept line', 'New line'])
        // The next export is of the uploaded state, written into the uploaded file.
        const file = await exported(item)
        expect(file.status).toBe(200)
        expect(await textOf(item, await file.arrayBuffer())).toContain('New line')
    })

    it('F4 an upload with an old tag is 412 with the current tag', async () => {
        const item = await newItem()
        const writer = await provider(item, 1)
        const watcher = await provider(item, 2)
        await type(writer, watcher, 'First')
        const old = await tagNow(item)
        await type(writer, watcher, 'Second')
        const seq = await seqOf(item)

        const answer = await put(item, await docx(item, 'Uploaded\n'), old)
        expect(answer.status).toBe(412)
        expect(await seqOf(item)).toBe(seq)
        expect(await tagNow(item)).toBe(answer.headers.get('ETag'))
    })

    it('F5 an upload with no If-Match is 428', async () => {
        const item = await newItem()
        const bytes = await docx(item, 'Uploaded\n')
        expect((await put(item, bytes)).status).toBe(428)
        expect((await put(item, bytes, '*')).status).toBe(428)
        expect(await seqOf(item)).toBe(0)
        expect((await put(item, bytes, '"not a tag of this file"')).status).toBe(412)
    })

    it('F6 an upload over 1 MiB goes in more than one append', async () => {
        const item = await newItem()
        const watcher = await provider(item, 1)
        const lines = Array.from({ length: 400 }, (_, line) => `Line ${line} ${'word '.repeat(600)}end`)
        const bytes = await docx(item, `${lines.join('\n\n')}\n`)
        const old = await tagNow(item)
        const writer = await provider(item, 2)
        await type(writer, watcher, 'An edit after the first tag')
        const tag = await tagNow(item)
        const before = await seqOf(item)

        const stale = await put(item, bytes, old)
        expect(stale.status).toBe(412)
        expect(await seqOf(item)).toBe(before)

        const answer = await put(item, bytes, tag)
        expect(answer.status).toBe(204)
        expect((await seqOf(item)) - before).toBeGreaterThan(1)
        await shows(watcher, lines)
        expect(Y.encodeStateAsUpdate(watcher).length).toBeGreaterThan(1024 * 1024)
        const source = await item.user.fetch(`/api/driveref/test-source/${item.id}`)
        expect(source.status).toBe(200)
        expect(Buffer.from(await source.arrayBuffer()).equals(Buffer.from(bytes))).toBe(true)
        const { labels } = await json(await item.user.fetch(`/api/driveref/test-versions/${item.id}`))
        expect(labels).toContain('Before upload')
    })

    it('F8 a read with no export asks for one, and a file with a table is 409', async () => {
        const item = await newItem()
        const early = await item.user.fetch(`${item.path}/file`)
        expect(early.status).toBe(503)
        expect(early.headers.get('Retry-After')).toBe('5')
        await item.server.jobs.idle()
        const file = await item.user.fetch(`${item.path}/file`)
        expect(file.status).toBe(200)

        const table = await docx(item, '| a | b |\n|---|---|\n| 1 | 2 |\n')
        const answer = await put(item, table, file.headers.get('ETag') ?? '')
        expect(answer.status).toBe(409)
        expect(await seqOf(item)).toBe(0)
    })

    it('F12 an upload of bytes that are not docx is 422', async () => {
        const item = await newItem()
        const tag = await tagNow(item)
        const answer = await put(item, new TextEncoder().encode('not a zip file'), tag)
        expect(answer.status).toBe(422)
        expect(await json(answer)).toEqual({ error: { code: 'invalid_file' } })
        expect(await seqOf(item)).toBe(0)
    })

    // Many items: the job of an item must wait while the next items are read, and the runner claims the first jobs at once.
    it('F10 new items that are read together each get an export', async () => {
        const first = await newItem()
        const items = [first]
        while (items.length < 16) items.push(await itemOn(first.server, first.user))
        const read = (item: Item) => item.user.fetch(`${item.path}/file`)
        const statuses = async () => (await Promise.all(items.map(read))).map((answer) => answer.status)
        expect(await statuses()).toEqual(items.map(() => 503))
        await first.server.jobs.idle()
        expect(await statuses()).toEqual(items.map(() => 200))
    })

    it('F11 a user cannot write a field of the export', async () => {
        const item = await newItem()
        const connection = connected(item)
        const update = (set: Record<string, string | number>) => connection.write([{ op: 'update', collection: 'driveref/items', id: item.id, set }])
        await update({ name: 'Renamed' })
        const serverOnly: Record<string, string | number>[] = [
            { file: item.doc },
            { source: item.doc },
            { export_seq: 9 },
            { export_inputs: 'mine' },
        ]
        for (const set of serverOnly) {
            await expect(update(set), Object.keys(set).join()).rejects.toMatchObject({ code: 'rule_denied' })
        }
    })
})

/** An error of `yjs.apply` as server code gets it. */
const failure = (code: string, cause?: string) => Object.assign(new Error(code), { code, cause })

/** A `yjs` whose `apply` calls throw the failures in turn (`null` commits), with the calls that it got. */
function documentsDouble(failures: (Error | null)[]) {
    const calls: { update: Uint8Array; options: unknown }[] = []
    const documents: Documents = {
        async apply(_target, update, options) {
            calls.push({ update, options })
            const next = failures[calls.length - 1]
            if (next) throw next
            return 9
        },
        async state() {
            return { state: new Uint8Array(), seq: 7 }
        },
    }
    return { documents, calls }
}

async function upload(failures: (Error | null)[]) {
    const { documents, calls } = documentsDouble(failures)
    const sources: string[] = []
    const logged: unknown[] = []
    const given: Upload = {
        warn(message, extra) {
            logged.push([message, extra])
        },
        target: { collection: 'driveref/items', id: 'item', field: 'doc' },
        update: new Uint8Array([1, 2, 3]),
        expectSeq: 4,
        source: 'old',
        async setSource() {
            sources.push('new')
            return 'new'
        },
        async tagOf(seq, source) {
            return `"${seq}.${source}"`
        },
    }
    const answer = await applyUpload(documents, given)
    return { answer, calls, sources, logged }
}

describe('F7 a partial import', () => {
    const first = { update: new Uint8Array([1, 2, 3]), options: { expectSeq: 4, version: 'Before upload' } }
    const again = { update: new Uint8Array([1, 2, 3]), options: undefined }

    it('(a) a transient cause is applied again, with no expectSeq', async () => {
        const { answer, calls, sources } = await upload([failure('partial_apply', 'storage'), null])
        expect(calls).toEqual([first, again])
        expect(answer.status).toBe(204)
        expect(answer.headers.get('ETag')).toBe('"9.new"')
        expect(sources).toEqual(['new'])
    })

    it('(a) a second failure is 503 with the current tag', async () => {
        const { answer, calls, sources, logged } = await upload([failure('partial_apply', 'storage'), failure('server_busy')])
        expect(logged).toEqual([['the second apply of an upload failed', { cause: 'storage', code: 'server_busy' }]])
        expect(calls).toEqual([first, again])
        expect(answer.status).toBe(503)
        expect(answer.headers.get('Retry-After')).toBe('5')
        expect(answer.headers.get('ETag')).toBe('"7.old"')
        expect(sources).toEqual([])
    })

    it.each([
        ['not_allowed', 403],
        ['unknown_document', 404],
        ['document_too_large', 413],
        ['invalid_update', 422],
        ['some_new_code', 500],
    ])('(b, d) the permanent cause %s is not applied again: %i', async (cause, status) => {
        const { answer, calls, sources } = await upload([failure('partial_apply', cause), null])
        expect(calls).toHaveLength(1)
        expect(answer.status).toBe(status)
        expect(sources).toEqual([])
    })

    it('(c) a transient cause two times is 503 after two calls', async () => {
        const { answer, calls, sources } = await upload([failure('partial_apply', 'hook_timeout'), failure('partial_apply', 'hook_timeout')])
        expect(calls).toHaveLength(2)
        expect(answer.status).toBe(503)
        expect(sources).toEqual([])
    })

    it.each([
        ['stale_revision', 412, '"7.old"'],
        ['server_busy', 503, '"7.old"'],
        ['not_allowed', 403, null],
        ['document_too_large', 413, null],
        ['some_new_code', 500, null],
    ])('a failure of the first slice with %s is %i', async (code, status, tag) => {
        const { answer, calls, sources, logged } = await upload([failure(code)])
        expect(calls).toHaveLength(1)
        expect(answer.status).toBe(status)
        expect(answer.headers.get('ETag')).toBe(tag)
        expect(answer.headers.get('Retry-After')).toBe(status === 503 ? '5' : null)
        expect(logged).toEqual(status === 412 ? [] : [['the first apply of an upload failed', { code }]])
        expect(sources).toEqual([])
    })

    it('an error with no code goes to the server', async () => {
        await expect(upload([new TypeError('a defect')])).rejects.toThrow('a defect')
    })
})

/** An export store whose row holds the export of the sequence `held`. */
function storeDouble(held: number | null | undefined, source: string | null) {
    const done: string[] = []
    const store: ExportStore = {
        transaction: (run) =>
            run({
                async exportSeq() {
                    return held
                },
                async source() {
                    return source
                },
                async write() {
                    done.push('write')
                },
            }),
        async drop() {
            done.push('drop')
        },
    }
    return { store, done }
}

it.each([
    ['no export', null, 'a', 'write'],
    ['an older export', 3, 'a', 'write'],
    ['the same sequence', 4, 'a', 'write'],
    ['a newer export', 5, 'a', 'drop'],
    ['no row', undefined, 'a', 'drop'],
    ['another source', 4, 'b', 'drop'],
])('F9 an export of sequence 4 and source a, with %s (the row holds %s, source %s): %s', async(_name, held, source, action) => {
    const { store, done } = storeDouble(held, source)
    await publishExport(store, 4, 'a')
    expect(done).toEqual([action])
})
