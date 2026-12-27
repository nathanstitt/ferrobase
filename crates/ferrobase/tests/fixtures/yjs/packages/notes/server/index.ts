// The route of the tests of the `yjs` module (`tests/yjs_api.rs`): one call of `yjs` that the query names. The body of
// the request is the update of an `apply`. The answer is `{ ok }`, or `{ error }` with the members of the error.
import { routes, yjs } from 'ferrobase:server'
import * as Y from 'yjs'

routes.post('/yjs', async (request, ctx) => {
    const query = new URL(request.url).searchParams
    const body = new Uint8Array(await request.arrayBuffer())
    const text = (name: string) => query.get(name) ?? undefined
    const number = (name: string) => (query.has(name) ? Number(query.get(name)) : undefined)
    const target = { collection: text('collection') ?? 'notes/docs', id: text('id') ?? '', field: 'body' }

    async function run(): Promise<unknown> {
        switch (query.get('op')) {
            case 'state': {
                const found = await yjs.state(target, { seq: number('seq') })
                return { seq: found.seq, state: Array.from(found.state) }
            }
            case 'apply':
                return await yjs.apply(target, body, { expectSeq: number('expectSeq'), version: text('version') })
            // Appends to the text `t` with an update that the `yjs` package of the bundle builds from the state.
            case 'compose': {
                const doc = new Y.Doc()
                doc.clientID = 9
                Y.applyUpdate(doc, (await yjs.state(target)).state)
                const before = Y.encodeStateVector(doc)
                const content = doc.getText('t')
                content.insert(content.length, text('append') ?? '')
                return await yjs.apply(target, Y.encodeStateAsUpdate(doc, before))
            }
            case 'createVersion':
                return await yjs.createVersion(target, { label: text('label') })
            case 'createRestore': {
                const made = await yjs.createVersion(target)
                await yjs.apply(target, body)
                return await yjs.restore(target, made.id)
            }
            case 'versions':
                return await yjs.versions(target)
            case 'deleteVersion':
                return await yjs.deleteVersion(target, text('version') ?? '')
            case 'restore':
                return await yjs.restore(target, text('version') ?? '', { expectSeq: number('expectSeq') })
            default:
                return await yjs.shareToken({
                    document: target,
                    role: query.get('role') === 'edit' ? 'edit' : 'read',
                    share: { collection: text('shareCollection') ?? 'notes/shares', id: text('share') ?? '' },
                    expiresAt: number('expiresAt') ?? 0,
                })
        }
    }

    try {
        const tx = query.get('tx')
        if (tx === null) {
            return Response.json({ ok: (await run()) ?? null })
        }
        const db = tx === 'admin' ? ctx.admin.db : ctx.db
        const ok = await db.transaction(async (rows) => {
            const title = text('title')
            if (title !== undefined) {
                await rows.create('notes/notes', { title })
            }
            const insert = text('insert')
            if (insert !== undefined) {
                await rows.create('notes/docs', { id: insert, owner: ctx.user.id })
            }
            const result = (await run()) ?? null
            if (query.has('fail')) {
                throw new Error('the test fails the transaction')
            }
            return result
        })
        return Response.json({ ok })
    } catch (error) {
        const { code, message, reason, seq, cause, applied, slices } = error as Record<string, unknown>
        return Response.json({ error: { code, message, reason, seq, cause, applied, slices } })
    }
})
