// The native side of `@ferrobase/client/files` (src/files-native-core.ts) with fakes of the hybrid objects
// (tests/fake-native-files.ts). No device and no network.

import { describe, expect, it } from 'vitest'
import { FilesError, fromNativeError } from '../src/files-common.ts'
import { createNativeFiles } from '../src/files-native-core.ts'
import { fakeNativeFiles } from './fake-native-files.ts'

const URL = 'https://a.example/report.pdf'
const RESULT = { path: '/data/cache/report.pdf', size: 3, mimeType: 'application/pdf', finalUrl: URL }

function setup(options: { linked?: boolean } = {}) {
    const fake = fakeNativeFiles(options)
    return { fake, files: createNativeFiles(fake.deps) }
}

// The native call, or a failed assertion when the promise of the API settles first (the call never comes).
function reached<T>(call: Promise<T>, done: Promise<unknown>): Promise<T> {
    let came = false
    const early = done.then(
        (value) => (came ? undefined : expect.fail(`settled before the native call with ${JSON.stringify(value)}`)),
        (error: unknown) => (came ? undefined : expect.fail(`rejected before the native call: ${String(error)}`))
    )
    return Promise.race([
        call.then((value) => {
            came = true
            return value
        }),
        early as Promise<never>,
    ])
}

async function rejection(promise: Promise<unknown>): Promise<FilesError> {
    const error = await promise.then(
        () => undefined,
        (e: unknown) => e
    )
    expect(error).toBeInstanceOf(FilesError)
    return error as FilesError
}

describe('downloadToFile on native', () => {
    it('gives the defaults: dir cache, overwrite false, no headers and no maxBytes', async () => {
        const { fake, files } = setup()
        const done = files.downloadToFile({ url: URL, fileName: 'report.pdf' })
        const start = await reached(fake.started(0), done)
        expect(start.request).toStrictEqual({ url: URL, headers: [], dir: 'cache', fileName: 'report.pdf', overwrite: false })
        start.resolve(RESULT)
        expect(await done).toStrictEqual({ path: RESULT.path, size: 3, mimeType: 'application/pdf' })
    })

    it('gives the headers as a list, and dir, overwrite and maxBytes', async () => {
        const { fake, files } = setup()
        const done = files.downloadToFile({
            url: URL,
            fileName: 'report.pdf',
            headers: { Authorization: 'Bearer t', 'X-A': 'b' },
            dir: 'documents',
            overwrite: true,
            maxBytes: 1000,
        })
        const start = await reached(fake.started(0), done)
        expect(start.request).toStrictEqual({
            url: URL,
            headers: [
                { name: 'Authorization', value: 'Bearer t' },
                { name: 'X-A', value: 'b' },
            ],
            dir: 'documents',
            fileName: 'report.pdf',
            overwrite: true,
            maxBytes: 1000,
        })
        start.resolve({ path: '/d/report.pdf', size: 0, finalUrl: URL })
        expect(await done).toStrictEqual({ path: '/d/report.pdf', size: 0 })
    })

    const badHeaders: [string, unknown][] = [
        ['a number value', { A: 1 }],
        ['an undefined value', { A: undefined }],
        ['null', null],
        ['a string', 'A: b'],
        ['an array', ['A']],
    ]
    for (const [label, headers] of badHeaders) {
        it(`refuses headers that are ${label} with InvalidRequest before a start`, async () => {
            const { fake, files } = setup()
            const error = await rejection(
                files.downloadToFile({ url: URL, fileName: 'a', headers: headers as Record<string, string> })
            )
            expect(error.code).toBe('InvalidRequest')
            expect(fake.starts).toStrictEqual([])
        })
    }

    it('an abort of the signal cancels the download with its id and rejects with Aborted', async () => {
        const { fake, files } = setup()
        const controller = new AbortController()
        const first = files.downloadToFile({ url: URL, fileName: 'a' })
        const second = files.downloadToFile({ url: URL, fileName: 'b', signal: controller.signal })
        const [one, two] = [await reached(fake.started(0), first), await reached(fake.started(1), second)]
        expect(one.id).not.toBe(two.id)
        controller.abort()
        const error = await rejection(second)
        expect(error.code).toBe('Aborted')
        expect(fake.cancels).toStrictEqual([two.id])
        one.resolve(RESULT)
        expect((await first).path).toBe(RESULT.path)
    })

    it('an aborted signal never starts and rejects with Aborted at once', async () => {
        const { fake, files } = setup()
        const controller = new AbortController()
        controller.abort()
        const error = await rejection(files.downloadToFile({ url: URL, fileName: 'a', signal: controller.signal }))
        expect(error.code).toBe('Aborted')
        expect(fake.starts).toStrictEqual([])
        expect(fake.cancels).toStrictEqual([])
    })

    it('an abort after the download settled does not cancel', async () => {
        const { fake, files } = setup()
        const controller = new AbortController()
        const done = files.downloadToFile({ url: URL, fileName: 'a', signal: controller.signal })
        ;(await reached(fake.started(0), done)).resolve(RESULT)
        await done
        controller.abort()
        expect(fake.cancels).toStrictEqual([])
    })

    it('gives progress as { received, total }, with no total for -1, and ignores progress after the settle', async () => {
        const { fake, files } = setup()
        const seen: unknown[] = []
        const done = files.downloadToFile({ url: URL, fileName: 'a', onProgress: (p) => seen.push(p) })
        const start = await reached(fake.started(0), done)
        start.onProgress(10, 100)
        start.onProgress(20, -1)
        start.resolve(RESULT)
        await done
        start.onProgress(30, 100)
        expect(seen).toStrictEqual([{ received: 10, total: 100 }, { received: 20 }])
    })

    it('ignores progress after a reject', async () => {
        const { fake, files } = setup()
        const seen: unknown[] = []
        const done = files.downloadToFile({ url: URL, fileName: 'a', onProgress: (p) => seen.push(p) })
        const start = await reached(fake.started(0), done)
        start.reject(new Error('Network: the connection failed'))
        await rejection(done)
        start.onProgress(1, 1)
        expect(seen).toStrictEqual([])
    })

    it('gives ApiVersion when the native module has another API version, before a start', async () => {
        const { fake, files } = setup()
        fake.download.apiVersion = 2
        const error = await rejection(files.downloadToFile({ url: URL, fileName: 'a' }))
        expect(error.code).toBe('ApiVersion')
        expect(error.message).toMatch(/FerrobaseDownload/)
        expect(fake.starts).toStrictEqual([])
    })

    it('gives NotLinked when the binary has no module', async () => {
        const { files } = setup({ linked: false })
        const error = await rejection(files.downloadToFile({ url: URL, fileName: 'a' }))
        expect(error.code).toBe('NotLinked')
        expect(error.message).toMatch(/@ferrobase\/native/)
        expect(error.message).toMatch(/rebuild/i)
    })

    it('maps the native error text to the code, the message and the status', async () => {
        const { fake, files } = setup()
        const done = files.downloadToFile({ url: URL, fileName: 'a' })
        ;(await reached(fake.started(0), done)).reject(
            new Error('com.margelo.nitro.ferrobase.DownloadException: HttpStatus: 404 the server did not answer 2xx')
        )
        const error = await rejection(done)
        expect(error.code).toBe('HttpStatus')
        expect(error.status).toBe(404)
        expect(error.message).toBe('HttpStatus: 404 the server did not answer 2xx')
    })
})

describe('saveFile on native', () => {
    const OPTIONS = { path: '/data/cache/report.pdf', suggestedName: 'report.pdf', mimeType: 'application/pdf' }

    it('gives the request and the result', async () => {
        const { fake, files } = setup()
        const done = files.saveFile(OPTIONS)
        const call = await reached(fake.saved(0), done)
        expect(call.request).toStrictEqual(OPTIONS)
        call.resolve({ saved: true, uri: 'content://x/1' })
        expect(await done).toStrictEqual({ saved: true, uri: 'content://x/1' })
    })

    it('a cancel of the dialog gives saved false', async () => {
        const { fake, files } = setup()
        const done = files.saveFile(OPTIONS)
        ;(await reached(fake.saved(0), done)).resolve({ saved: false })
        expect(await done).toStrictEqual({ saved: false })
    })

    it('a saved result with no uri fails closed with Io', async () => {
        const { fake, files } = setup()
        const done = files.saveFile(OPTIONS)
        ;(await reached(fake.saved(0), done)).resolve({ saved: true })
        expect((await rejection(done)).code).toBe('Io')
    })

    it('maps Busy', async () => {
        const { fake, files } = setup()
        const done = files.saveFile(OPTIONS)
        ;(await reached(fake.saved(0), done)).reject(new Error('Busy: a save dialog is open'))
        const error = await rejection(done)
        expect(error.code).toBe('Busy')
        expect(error.status).toBeUndefined()
    })

    it('gives ApiVersion and NotLinked', async () => {
        const mismatch = setup()
        mismatch.fake.save.apiVersion = 0
        expect((await rejection(mismatch.files.saveFile(OPTIONS))).code).toBe('ApiVersion')
        expect(mismatch.fake.saves).toStrictEqual([])
        const unlinked = setup({ linked: false })
        expect((await rejection(unlinked.files.saveFile(OPTIONS))).code).toBe('NotLinked')
    })
})

describe('fromNativeError', () => {
    const cases: [string, string, string][] = [
        ['InvalidName: the file name cannot be . or ..', 'InvalidName', 'InvalidName: the file name cannot be . or ..'],
        ['Error: TooLarge: the body is more than maxBytes', 'TooLarge', 'TooLarge: the body is more than maxBytes'],
        // A Nitro wrapper text and an exception class before the code.
        [
            'Failed to call start: java.lang.Exception: InsecureRedirect: https to http',
            'InsecureRedirect',
            'InsecureRedirect: https to http',
        ],
        ['java.io.IOException: Network: x', 'Network', 'Network: x'],
        // The first known code gives the code; a later one is part of the text.
        ['Network: a read failed (Io: b)', 'Network', 'Network: a read failed (Io: b)'],
        // A code inside a longer name is no code.
        ['XInvalidName: y', 'Io', 'XInvalidName: y'],
        // Codes of the JS layer do not come from native.
        ['NotLinked: x', 'Io', 'NotLinked: x'],
        ['something odd', 'Io', 'something odd'],
        ['Unsupported: no current activity', 'Unsupported', 'Unsupported: no current activity'],
    ]
    for (const [text, code, message] of cases) {
        it(`${JSON.stringify(text)} gives ${code}`, () => {
            const error = fromNativeError(new Error(text))
            expect(error).toBeInstanceOf(FilesError)
            expect([error.code, error.message]).toStrictEqual([code, message])
        })
    }

    it('takes a rejection that is not an Error', () => {
        const error = fromNativeError('Busy: a save dialog is open')
        expect([error.code, error.message]).toStrictEqual(['Busy', 'Busy: a save dialog is open'])
    })

    it('HttpStatus with no status gives no status', () => {
        expect(fromNativeError(new Error('HttpStatus: the server did not answer')).status).toBeUndefined()
    })
})
