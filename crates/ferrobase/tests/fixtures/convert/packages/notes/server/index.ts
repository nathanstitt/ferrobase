// The routes of the tests of `convert` in a served app (`tests/convert.rs`). Each route takes a file as its body: a docx,
// or an xlsx for `/model-xlsx`.
import { convert, routes } from 'ferrobase:server'

const failure = (error: unknown) => {
    const { code, message } = error as { code?: string; message?: string }
    return { code, message }
}

// The docx of the body as a PDF.
routes.post(
    '/pdf',
    async (request) => {
        const docx = new Uint8Array(await request.arrayBuffer())
        try {
            const { bytes } = await convert.file(docx, { from: 'docx', to: 'pdf' })
            return new Response(bytes, { headers: { 'content-type': 'application/pdf' } })
        } catch (error) {
            return Response.json(failure(error), { status: 500 })
        }
    },
    { public: true }
)

// `read` of the docx of the body, and `write` of a model with the docx as its source.
routes.post(
    '/model',
    async (request) => {
        const docx = new Uint8Array(await request.arrayBuffer())
        const outcome = async (run: () => Promise<unknown>) => {
            try {
                await run()
                return { code: 'worked' }
            } catch (error) {
                return failure(error)
            }
        }
        return Response.json({
            read: await outcome(() => convert.read(docx, { format: 'docx' })),
            write: await outcome(() => convert.write({ body: [] }, { format: 'docx', source: docx })),
        })
    },
    { public: true }
)

// `read` of the xlsx of the body, `write` of that model into the xlsx, and `read` of the result: `same` is true when the
// two models are equal.
routes.post(
    '/model-xlsx',
    async (request) => {
        const xlsx = new Uint8Array(await request.arrayBuffer())
        let model: unknown
        let written = new Uint8Array(0)
        const outcome = async (run: () => Promise<void>) => {
            try {
                await run()
                return { code: 'worked' }
            } catch (error) {
                return failure(error)
            }
        }
        const read = await outcome(async () => {
            model = (await convert.read(xlsx, { format: 'xlsx' })).model
        })
        const write = await outcome(async () => {
            written = (await convert.write(model, { format: 'xlsx', source: xlsx })).bytes
        })
        let same = false
        try {
            const again = (await convert.read(written, { format: 'xlsx' })).model
            same = JSON.stringify(again) === JSON.stringify(model)
        } catch {
            same = false
        }
        return Response.json({ read, write, same })
    },
    { public: true }
)
