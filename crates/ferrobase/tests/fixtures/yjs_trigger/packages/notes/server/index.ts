// The trigger of the tests of the after-append trigger (`tests/yjs_trigger.rs`). The mode of the row tells the handler
// what to do; each run that ends with no error writes its event.
import { jobs, yjs } from 'ferrobase:server'

// The update of one string item `z` of the client 77 at clock 0 in the root `t`.
const OWN = new Uint8Array([1, 1, 77, 0, 4, 1, 1, 116, 1, 122, 0])

yjs.onAppend(
    'notes/docs.body',
    async ({ target, seq, fromSeq }, ctx) => {
        const row = await ctx.db.get('notes/docs', target.id)
        if (row.mode === 'fail' && ctx.job.attempt === 1) throw new Error('the test fails this run')
        if (row.mode === 'apply') await yjs.apply(target, OWN)
        if (row.mode === 'applyFail') {
            await yjs.apply(target, OWN)
            throw new Error('the test fails each run after its own append')
        }
        if (row.mode === 'applyTx') await ctx.db.transaction(async () => await yjs.apply(target, OWN))
        if (row.mode === 'applyTwice') {
            await yjs.apply(target, OWN)
            await yjs.apply(target, OWN)
        }
        if (row.mode === 'enqueue') {
            const refused = await jobs.enqueue('yjs:notes/docs.body', {}).then(
                () => 'taken',
                (error) => error.code
            )
            if (refused !== 'unknown_job') throw new Error(`the enqueue of the trigger job: ${refused}`)
        }
        await ctx.db.create('notes/runs', { event: JSON.stringify({ target, seq, fromSeq }) })
    },
    { delayMs: 1_000 }
)
