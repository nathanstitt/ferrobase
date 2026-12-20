// The routes of the tests of `convert` in a served app (`tests/convert.rs`). Each route takes a file as its body: a docx
// for `/pdf`, or a file of the format of the route for `/model-<format>`.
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

// `read` of the file of the body, `write` of that model into the file, and `read` of the result: `same` is true when the
// two models are equal.
const roundTrip = (name: string) => async (request: Request) => {
    // `/model-pdf` passes a name that the type does not allow, to see the refusal of the service.
    const format = name as 'docx' | 'xlsx'
    const file = new Uint8Array(await request.arrayBuffer())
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
        model = (await convert.read(file, { format })).model
    })
    const write = await outcome(async () => {
        written = (await convert.write(model, { format, source: file })).bytes
    })
    let same = false
    try {
        const again = (await convert.read(written, { format })).model
        same = JSON.stringify(again) === JSON.stringify(model)
    } catch {
        same = false
    }
    return Response.json({ read, write, same })
}

routes.post('/model-docx', roundTrip('docx'), { public: true })
routes.post('/model-xlsx', roundTrip('xlsx'), { public: true })
routes.post('/model-pdf', roundTrip('pdf'), { public: true })
