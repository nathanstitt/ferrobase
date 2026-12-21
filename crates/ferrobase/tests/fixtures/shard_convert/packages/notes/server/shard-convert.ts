// The server code of the tests of the one convert service of a shard (`tests/shard_convert.rs`). The test copies the
// example and adds an import of this file to its `server/index.ts`. The route is public, so that the test calls it with
// no token: one `convert.file` of a small input to the format `to` of the body, and the code of its failure.
import { convert, routes } from 'ferrobase:server'

type Target = { to: string }

routes.post(
    '/shard-convert/file',
    async (request) => {
        const body: Target = await request.json()
        try {
            await convert.file(new TextEncoder().encode('not a document'), { from: 'docx', to: body.to })
            return Response.json({ code: 'worked' })
        } catch (error) {
            const { code } = error as { code?: string }
            return Response.json({ code })
        }
    },
    { public: true }
)
