// A route that stores its body as a picture, and a route that answers the thumbnail of a picture.
import { files, routes } from 'ferrobase:server'

routes.post(
    '/make',
    async (request, ctx) => {
        const stored = await files.put(await request.arrayBuffer(), { name: 'pic.png' })
        await ctx.admin.db.create('demo/pics', { id: stored.id, image: stored.id })
        return Response.json({ id: stored.id })
    },
    { public: true },
)

routes.get(
    '/thumb',
    async (request) => {
        const { file, body } = await files.get(new URL(request.url).searchParams.get('id') ?? '', { thumb: '64x64' })
        return new Response(body, { headers: { 'Content-Type': file.type } })
    },
    { public: true },
)
