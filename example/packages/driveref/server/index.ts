// The files of a document (spec 2d section 16): the export after an edit, its stable URL and the upload with
// `If-Match`. Below `/api/driveref`.
import { type AdminDb, files, jobs, log, type Rec, routes, yjs } from 'ferrobase:server'
import { fileOf, paragraphsOfFile } from './docx.ts'
import { paragraphsOf, updateTo } from './layout.ts'
import { publishExport } from './publish.ts'
import { applyUpload, memberOf, RETRY_AFTER_SECONDS } from './upload.ts'

const DOCX = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document'

/** A new number here makes each export stale: the input of the fingerprint that is the code. */
const CONVERTER_VERSION = 1

type Item = Rec<'driveref/items'>

const documentOf = (id: string) => ({ collection: 'driveref/items', id, field: 'doc' })

/** The first 16 hex digits of the SHA-256 of the inputs of an export. */
async function fingerprint(seq: number, source: string | null): Promise<string> {
    const inputs = new TextEncoder().encode(JSON.stringify([seq, source, CONVERTER_VERSION]))
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', inputs))
    return Array.from(digest.subarray(0, 8), (byte) => byte.toString(16).padStart(2, '0')).join('')
}

const tagOf = async (item: Item, seq: number, source: string | null): Promise<string> => `"${item.doc}.${seq}.${await fingerprint(seq, source)}"`

async function bytesOf(fileId: string): Promise<Uint8Array> {
    const { body } = await files.get(fileId)
    return new Uint8Array(await new Response(body).arrayBuffer())
}

async function exportItem(db: AdminDb, id: string): Promise<void> {
    const item = await db.get('driveref/items', id)
    if (item === null) return
    const { state, seq } = await yjs.state(documentOf(id))
    const source = item.source === null ? undefined : await bytesOf(item.source)
    // A copy: a body takes bytes of an `ArrayBuffer` only.
    const bytes = new Uint8Array(await fileOf(paragraphsOf(state), source))
    const made = await files.put(bytes, { name: `${item.name}.docx`, type: DOCX })
    const inputs = await fingerprint(seq, item.source)
    await publishExport(
        {
            transaction: (run) =>
                db.transaction((tx) =>
                    run({
                        exportSeq: async () => (await tx.get('driveref/items', id))?.export_seq,
                        source: async () => (await tx.get('driveref/items', id))?.source ?? null,
                        write: async () => {
                            await tx.update('driveref/items', id, { file: made.id, export_seq: seq, export_inputs: inputs })
                        },
                    })
                ),
            drop: async () => {
                await files.delete(made.id)
            },
        },
        seq,
        item.source
    )
}

jobs.define<{ id: string }>('driveref-export', async ({ payload, db }) => {
    await exportItem(db, payload.id)
})

yjs.onAppend(
    'driveref/items.doc',
    async ({ target }, { db }) => {
        await exportItem(db, target.id)
    },
    { delayMs: 30_000 }
)

/** `paragraphsOfFile`, or `undefined` for bytes that are no docx file. Another failure (`server_busy`) is thrown. */
async function readUpload(bytes: Uint8Array): Promise<string[] | null | undefined> {
    try {
        return await paragraphsOfFile(bytes)
    } catch (error) {
        if (memberOf(error, 'code') !== 'convert_failed') throw error
        return undefined
    }
}

const notFound = () =>Response.json({ error: { code: 'not_found' } }, { status: 404 })

/** True when `header` (`If-None-Match`) names `tag`: a list, with a weak form of each tag, or `*`. */
function namesTag(header: string | null, tag: string): boolean {
    const names = (header ?? '').split(',').map((name) => name.trim().replace(/^W\//, ''))
    return names.includes(tag) || names.includes('*')
}

routes.get('/items/:id/file', async (request, ctx) => {
    const item = await ctx.db.get('driveref/items', ctx.params.id ?? '')
    if (item === null) return notFound()
    const { seq } = await yjs.state(documentOf(item.id))
    const inputs = await fingerprint(seq, item.source)
    if (item.file === null || item.export_inputs !== inputs) {
        // One job for each revision of an item: two readers of it share the job. The fingerprint has no id of the item.
        await jobs.enqueue('driveref-export', { id: item.id }, { key: `${item.id}.${inputs}` })
        return new Response(null, { status: 503, headers: { 'Retry-After': String(RETRY_AFTER_SECONDS) } })
    }
    const tag = await tagOf(item, seq, item.source)
    if (namesTag(request.headers.get('If-None-Match'), tag)) return new Response(null, { status: 304, headers: { ETag: tag } })
    const { body } = await files.get(item.file)
    return new Response(body, { headers: { ETag: tag, 'Content-Type': DOCX } })
})

/** The sequence of the tag of this item; `null` for another text. */
function sequenceOf(tag: string, item: Item): number | null {
    const [, doc, seq] = /^"([0-9A-Z]{26})\.(\d{1,15})\.[0-9a-f]{16}"$/.exec(tag) ?? []
    return doc === item.doc ? Number(seq) : null
}

routes.put(
    '/items/:id/file',
    async (request, ctx) => {
        const item = await ctx.db.get('driveref/items', ctx.params.id ?? '')
        if (item === null) return notFound()
        const tag = request.headers.get('If-Match')
        if (tag === null || tag === '*') return Response.json({ error: { code: 'precondition_required' } }, { status: 428 })
        const expectSeq = sequenceOf(tag, item)
        if (expectSeq === null) return Response.json({ error: { code: 'stale_revision' } }, { status: 412 })
        const bytes = new Uint8Array(await request.arrayBuffer())
        const target = documentOf(item.id)
        const { state } = await yjs.state(target)
        const paragraphs = await readUpload(bytes)
        if (paragraphs === undefined) return Response.json({ error: { code: 'invalid_file' } }, { status: 422 })
        // A file that the document cannot hold as edits (spec 2d section 16.4).
        if (paragraphs === null) return Response.json({ error: { code: 'unsupported_content' } }, { status: 409 })
        const update = updateTo(state, paragraphs)
        // Outside `db.transaction`: a large update goes in slices, and the source is a write of its own.
        return applyUpload(yjs, {
            target,
            update,
            expectSeq,
            source: item.source,
            setSource: async () => {
                const stored = await files.put(bytes, { name: `${item.name}.docx`, type: DOCX })
                // The read rule of the row does not give the write of `source`: no user passes its field rule.
                await ctx.admin.db.update('driveref/items', item.id, { source: stored.id })
                return stored.id
            },
            tagOf: (seq, source) => tagOf(item, seq, source),
            warn: (message, extra) => log.warn('driveref.upload', message, extra),
        })
    },
    { stream: true }
)

// For the tests: the sequence of the document.
routes.get('/items/:id/seq', async (_request, ctx) => {
    const item = await ctx.db.get('driveref/items', ctx.params.id ?? '')
    if (item === null) return notFound()
    const { seq } = await yjs.state(documentOf(item.id))
    return Response.json({ seq })
})
