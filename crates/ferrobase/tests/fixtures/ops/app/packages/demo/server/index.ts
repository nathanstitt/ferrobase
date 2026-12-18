// The routes of the app of the operation tests (plan 4c, Task 12): a write of a note that the hold of an operation
// queues, and a stream that stays open until the drain of the old pool cuts it.
import { log, routes } from 'ferrobase:server'

routes.post(
    '/note',
    async (request, ctx) => {
        const { id, title } = await request.json()
        log.info('demo.note', 'demo_note_sending')
        await ctx.admin.db.create('demo/notes', { id, title })
        log.info('demo.note', 'demo_note_written')
        return Response.json({ id })
    },
    { public: true },
)

routes.get(
    '/hold',
    async () =>
        new Response(
            new ReadableStream({
                start(controller) {
                    controller.enqueue(new TextEncoder().encode('open\n'))
                },
                pull() {
                    return new Promise(() => {})
                },
            }),
        ),
    { public: true, stream: true },
)
