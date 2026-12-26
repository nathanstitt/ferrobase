// The route of the tests of `files.get` with `thumb` (`tests/files_thumbs.rs`): the thumbnail as the answer, or the code
// of the refusal.
import { files, routes } from 'ferrobase:server'

routes.get(
    '/thumb',
    async (request) => {
        const query = new URL(request.url).searchParams
        try {
            const { file, body } = await files.get(query.get('id') ?? '', { thumb: query.get('size') ?? '' })
            return new Response(body, {
                headers: {
                    'Content-Type': file.type,
                    'X-File': JSON.stringify(file),
                },
            })
        } catch (error) {
            const { code } = error as { code?: string }
            return Response.json({ code }, { status: 409 })
        }
    },
    { public: true }
)
