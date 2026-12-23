// The routes of the tests of the email-proof code (`tests/package_sessions.rs`). Each route answers 200 with the value,
// or with the code and the message of the throw.
// `__test` is the object of the test build of the engine; the server code of a release build has no such global.
// This file is built, not type-checked: the fixture has no `package.json`.
import { codes, routes } from 'ferrobase:server'

declare const __test: {
    proof(): Promise<{ package: string; email: string } | null>
}

async function answer(run: () => Promise<unknown>): Promise<Response> {
    try {
        return Response.json({ ok: await run() })
    } catch (error) {
        const { code, message } = error as { code?: string; message?: string }
        return Response.json({ code, message })
    }
}

// The body is the options of `codes.issue`, as they are.
routes.post('/issue', async (request) => {
    const options = await request.json()
    return answer(() => codes.issue(options))
}, { public: true })

// A redeem, then the proof of this call.
routes.post('/redeem', async (request) => {
    const { id, code } = await request.json()
    return answer(async () => {
        const subject = await codes.redeem({ id, code, purpose: 'signin' })
        return { subject, proof: await __test.proof() }
    })
}, { public: true })

// The proof of a call that redeems nothing.
routes.get('/proof', async () => answer(() => __test.proof()), { public: true })
