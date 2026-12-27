// The write of an upload (spec 2d section 16.4): `yjs.apply` with the sequence of the `If-Match` tag, then the source
// file. It takes `yjs` as an argument, so a test gives a double: the test server cannot fail a slice on order. The
// import of `ferrobase:server` is of types only, so a test in Node can load this module.
import type { yjs, YjsTarget } from 'ferrobase:server'

/** The part of `yjs` that an upload uses. */
export type Documents = Pick<typeof yjs, 'apply' | 'state'>

export interface Upload {
    readonly target: YjsTarget
    readonly update: Uint8Array
    /** The sequence of the `If-Match` tag. */
    readonly expectSeq: number
    /** The source file of the item before the upload. */
    readonly source: string | null
    /** Makes the uploaded file the source of the item, and gives its id. */
    setSource(): Promise<string>
    /** The `ETag` of the item at the sequence `seq` with the source file `source`. */
    tagOf(seq: number, source: string | null): Promise<string>
    /** Logs a failure that the answer does not show. */
    warn(message: string, extra: Record<string, string>): void
}

/** The `Retry-After` of each 503 of the files of a document. */
export const RETRY_AFTER_SECONDS = 5

/** The causes of a `partial_apply` that can pass later (spec 15.1). Each other cause is permanent. */
const TRANSIENT: ReadonlySet<string> = new Set(['storage', 'server_busy', 'hook_timeout', 'server_error', 'read_only'])

/** The status of the answer for a permanent cause or code; each one that is not here is a 500. */
const PERMANENT: Readonly<Record<string, number>> = {
    not_allowed: 403,
    unknown_document: 404,
    document_too_large: 413,
    invalid_update: 422,
}

/** The member `name` of a thrown value, when it is a text. */
export function memberOf(error: unknown, name: 'code' | 'cause'): string {
    if (typeof error !== 'object' || error === null || !(name in error)) return ''
    const value: unknown = Reflect.get(error, name)
    return typeof value === 'string' ? value : ''
}

export async function applyUpload(documents: Documents, upload: Upload): Promise<Response> {
    const { target, update, expectSeq, source } = upload
    const refused = async (status: number, code: string, withTag: boolean) => {
        const headers: Record<string, string> = withTag ? { ETag: await upload.tagOf((await documents.state(target)).seq, source) } : {}
        if (status === 503) headers['Retry-After'] = String(RETRY_AFTER_SECONDS)
        return Response.json({ error: { code } }, { status, headers })
    }
    let seq: number
    try {
        seq = await documents.apply(target, update, { expectSeq, version: 'Before upload' })
    } catch (error) {
        const code = memberOf(error, 'code')
        // With no code, it is a defect and not an answer of `yjs`.
        if (code === '') throw error
        if (code === 'stale_revision') return refused(412, code, true)
        // A failure of the first slice: nothing of the upload is in the document, so the client can send it again.
        if (code !== 'partial_apply') {
            upload.warn('the first apply of an upload failed', { code })
            if (TRANSIENT.has(code)) return refused(503, code, true)
            return refused(PERMANENT[code] ?? 500, code, false)
        }
        const cause = memberOf(error, 'cause')
        if (!TRANSIENT.has(cause)) return refused(PERMANENT[cause] ?? 500, cause, false)
        // The same update again: the committed slices are duplicates and pass. No `expectSeq`: the check of `If-Match`
        // passed at the first slice.
        try {
            seq = await documents.apply(target, update)
        } catch (second) {
            upload.warn('the second apply of an upload failed', { cause, code: memberOf(second, 'code') })
            return refused(503, cause, true)
        }
    }
    const uploaded = await upload.setSource()
    return new Response(null, { status: 204, headers: { ETag: await upload.tagOf(seq, uploaded) } })
}
