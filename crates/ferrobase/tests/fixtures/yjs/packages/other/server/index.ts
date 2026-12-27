// A package that calls `yjs` on a field of another package, with no peer declaration (ruling 66, `tests/yjs_api.rs`).
import { routes, yjs } from 'ferrobase:server'

routes.post('/yjs', async (request) => {
    const query = new URL(request.url).searchParams
    const body = new Uint8Array(await request.arrayBuffer())
    const target = { collection: 'notes/docs', id: query.get('id') ?? '', field: 'body' }
    try {
        if (query.get('op') === 'share') {
            const share = { collection: query.get('shareCollection') ?? 'notes/shares', id: query.get('share') ?? '' }
            const expiresAt = Number(query.get('expiresAt'))
            return Response.json({ ok: await yjs.shareToken({ document: target, role: 'read', share, expiresAt }) })
        }
        return Response.json({ ok: await yjs.apply(target, body) })
    } catch (error) {
        const { code, message } = error as Record<string, unknown>
        return Response.json({ error: { code, message } })
    }
})
