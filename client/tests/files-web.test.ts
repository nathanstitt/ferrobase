// The web file of `@ferrobase/client/files` (src/files.ts) with fakes of OPFS, Web Locks, fetch, showSaveFilePicker
// and `<a download>` (tests/fake-opfs.ts). No browser and no network.

import { afterEach, describe, expect, it, vi } from 'vitest'
import { downloadToFile, FilesError, saveFile } from '../src/files.ts'
import { FakeDirectory, FakeMovableFileHandle, fakeBody, install } from './fake-opfs.ts'

const URL_A = 'https://a.example/report.txt'
const PART = /^\.report\.txt\.[0-9a-f]{32}\.ferrobase-part$/

afterEach(() => {
    vi.unstubAllGlobals()
    vi.useRealTimers()
})

async function rejection(promise: Promise<unknown>): Promise<FilesError> {
    const error = await promise.then(
        () => undefined,
        (e: unknown) => e
    )
    expect(error).toBeInstanceOf(FilesError)
    return error as FilesError
}

function dirOf(root: FakeDirectory, name: string): FakeDirectory {
    const dir = root.entries.get(name)
    if (!(dir instanceof FakeDirectory)) throw new Error(`no directory ${name}`)
    return dir
}

// The step, or a failed assertion when the download settles first (the step never comes).
function reached<T>(step: Promise<T>, done: Promise<unknown>): Promise<T> {
    let came = false
    const early = done.then(
        (value) => (came ? undefined : expect.fail(`settled before the step with ${JSON.stringify(value)}`)),
        (error: unknown) => (came ? undefined : expect.fail(`rejected before the step: ${String(error)}`))
    )
    return Promise.race([
        step.then((value) => {
            came = true
            return value
        }),
        early as Promise<never>,
    ])
}

// A promise that resolves at the first progress call, and the list of all calls.
function progressProbe() {
    const seen: unknown[] = []
    let first!: () => void
    const started = new Promise<void>((resolve) => {
        first = resolve
    })
    return {
        seen,
        started,
        onProgress: (progress: unknown) => {
            seen.push(progress)
            first()
        },
    }
}

function answer(body: ReturnType<typeof fakeBody>, init: ResponseInit = {}) {
    return () => new Response(body.stream, { status: 200, ...init })
}

describe('downloadToFile on the web', () => {
    it('streams the body to a part file in OPFS, then renames it', async () => {
        const body = fakeBody()
        const env = install({
            respond: answer(body, { headers: { 'Content-Type': 'Text/Plain; charset=utf-8', 'Content-Length': '11' } }),
        })
        const probe = progressProbe()
        const signal = new AbortController().signal
        const done = downloadToFile({
            url: URL_A,
            fileName: 'report.txt',
            headers: { Authorization: 'Bearer t' },
            onProgress: probe.onProgress,
            signal,
        })
        body.push('hello ')
        await reached(probe.started, done)
        const cache = dirOf(env.root, 'cache')
        const part = [...cache.names()].find((name) => PART.test(name))
        expect(part).toBeDefined()
        expect(cache.names()).toStrictEqual(new Set([part]))
        body.push('world')
        body.end()
        expect(await done).toStrictEqual({ path: 'opfs:cache/report.txt', size: 11, mimeType: 'text/plain' })
        expect(cache.names()).toStrictEqual(new Set(['report.txt']))
        expect(cache.text('report.txt')).toBe('hello world')
        expect(probe.seen).toStrictEqual([
            { received: 6, total: 11 },
            { received: 11, total: 11 },
        ])
        expect(env.calls).toHaveLength(1)
        const init = env.calls[0]?.init
        expect(init?.credentials).toBe('omit')
        expect(init?.referrerPolicy).toBe('no-referrer')
        // With headers of the caller, no redirect: the browser would send them on to another origin (S1).
        expect(init?.redirect).toBe('error')
        expect(init?.signal).toBe(signal)
        expect(new Headers(init?.headers).get('Authorization')).toBe('Bearer t')
    })

    it('follows redirects when the caller gives no header', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body) })
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt', headers: {} })
        body.end()
        await done
        expect(env.calls[0]?.init.redirect).toBe('follow')
    })

    it('a redirect with headers of the caller gives Network and leaves no part file', async () => {
        const env = install({
            respond: ({ init }) => {
                // As fetch with redirect 'error' does for a 3xx answer.
                if (init.redirect === 'error') throw new TypeError('Failed to fetch: redirect mode is error')
                return new Response('moved')
            },
        })
        const error = await rejection(
            downloadToFile({ url: URL_A, fileName: 'report.txt', headers: { Authorization: 'Bearer t' } })
        )
        expect(error.code).toBe('Network')
        expect(dirOf(env.root, 'cache').names()).toStrictEqual(new Set())
    })

    it('an abort after the body ended and before the commit gives the file', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body) })
        const controller = new AbortController()
        // The body has its last chunk and its end before the first read, so the abort at the progress of the last
        // chunk comes after the body ended.
        body.push('abc')
        body.end()
        const result = await downloadToFile({
            url: URL_A,
            fileName: 'report.txt',
            signal: controller.signal,
            onProgress: () => controller.abort(),
        })
        expect(result).toStrictEqual({ path: 'opfs:cache/report.txt', size: 3 })
        expect(dirOf(env.root, 'cache').names()).toStrictEqual(new Set(['report.txt']))
    })

    it('an empty Content-Encoding counts as identity', async () => {
        const body = fakeBody()
        install({ respond: answer(body, { headers: { 'Content-Encoding': '', 'Content-Length': '3' } }) })
        const probe = progressProbe()
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt', onProgress: probe.onProgress })
        body.push('abc')
        body.end()
        await done
        expect(probe.seen).toStrictEqual([{ received: 3, total: 3 }])
    })

    it('overwrite with a move() that replaces: the old file is not removed first', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body) })
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        cache.put('report.txt', 'old')
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt', overwrite: true })
        body.push('new')
        body.end()
        await done
        expect(cache.log.filter((line) => line === 'remove report.txt')).toStrictEqual([])
        expect(cache.text('report.txt')).toBe('new')
    })

    it('overwrite with a move() that refuses an existing name: remove, then move', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body) })
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        cache.moveMode = 'refuse-existing'
        cache.put('report.txt', 'old')
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt', overwrite: true })
        body.push('new')
        body.end()
        await done
        expect(cache.names()).toStrictEqual(new Set(['report.txt']))
        expect(cache.text('report.txt')).toBe('new')
    })

    it('overwrite with a move() that fails for another cause keeps the old file and deletes the part', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body) })
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        cache.moveMode = 'fail'
        cache.put('report.txt', 'old')
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt', overwrite: true })
        body.push('new')
        body.end()
        expect((await rejection(done)).code).toBe('Io')
        expect(cache.names()).toStrictEqual(new Set(['report.txt']))
        expect(cache.text('report.txt')).toBe('old')
    })

    it('in the copy path, a failed delete of the part after the copy still gives the file', async () => {
        const body = fakeBody()
        const env = install({ files: 'no-move', respond: answer(body) })
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        cache.refuseRemove = (name) => PART.test(name)
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt' })
        body.push('abc')
        body.end()
        expect(await done).toStrictEqual({ path: 'opfs:cache/report.txt', size: 3 })
        expect(cache.text('report.txt')).toBe('abc')
        const part = [...cache.names()].find((name) => PART.test(name))
        expect(part).toBeDefined()
        expect(cache.names()).toStrictEqual(new Set(['report.txt', part]))
    })

    it('copies the part file to the name, then deletes the part, where move() is missing', async () => {
        const body = fakeBody()
        const env = install({ files: 'no-move', respond: answer(body) })
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt', dir: 'documents' })
        body.push('abc')
        body.end()
        expect(await done).toStrictEqual({ path: 'opfs:documents/report.txt', size: 3 })
        const documents = dirOf(env.root, 'documents')
        expect(documents.names()).toStrictEqual(new Set(['report.txt']))
        expect(documents.text('report.txt')).toBe('abc')
    })

    it('stops at maxBytes while it writes, deletes the part and cancels the body', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body) })
        const probe = progressProbe()
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt', maxBytes: 6, onProgress: probe.onProgress })
        body.push('1234')
        await reached(probe.started, done)
        body.push('5678')
        const error = await rejection(done)
        expect(error.code).toBe('TooLarge')
        expect(dirOf(env.root, 'cache').names()).toStrictEqual(new Set())
        expect(body.cancelled).toBe(true)
    })

    it('a Content-Length above maxBytes gives TooLarge before a write', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body, { headers: { 'Content-Length': '100' } }) })
        const error = await rejection(downloadToFile({ url: URL_A, fileName: 'report.txt', maxBytes: 10 }))
        expect(error.code).toBe('TooLarge')
        expect(dirOf(env.root, 'cache').names()).toStrictEqual(new Set())
    })

    it('an abort deletes the part file and rejects with Aborted', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body) })
        const probe = progressProbe()
        const controller = new AbortController()
        const done = downloadToFile({
            url: URL_A,
            fileName: 'report.txt',
            onProgress: probe.onProgress,
            signal: controller.signal,
        })
        body.push('12')
        await reached(probe.started, done)
        controller.abort()
        const error = await rejection(done)
        expect(error.code).toBe('Aborted')
        expect(dirOf(env.root, 'cache').names()).toStrictEqual(new Set())
    })

    it('an aborted signal never starts', async () => {
        const env = install({ respond: answer(fakeBody()) })
        const controller = new AbortController()
        controller.abort()
        const error = await rejection(downloadToFile({ url: URL_A, fileName: 'a', signal: controller.signal }))
        expect(error.code).toBe('Aborted')
        expect(env.calls).toStrictEqual([])
    })

    it('an existing file with overwrite false gives Exists before the request', async () => {
        const env = install({ respond: answer(fakeBody()) })
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        cache.put('report.txt', 'old')
        const error = await rejection(downloadToFile({ url: URL_A, fileName: 'report.txt' }))
        expect(error.code).toBe('Exists')
        expect(env.calls).toStrictEqual([])
        expect(cache.text('report.txt')).toBe('old')
    })

    it('overwrite true replaces the file', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body) })
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        cache.put('report.txt', 'old')
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt', overwrite: true })
        body.push('new')
        body.end()
        await done
        expect(cache.names()).toStrictEqual(new Set(['report.txt']))
        expect(cache.text('report.txt')).toBe('new')
    })

    it('a status other than 2xx gives HttpStatus with the status and no file', async () => {
        const body = fakeBody()
        const env = install({ respond: answer(body, { status: 404 }) })
        const error = await rejection(downloadToFile({ url: URL_A, fileName: 'report.txt' }))
        expect([error.code, error.status]).toStrictEqual(['HttpStatus', 404])
        expect(error.message).toMatch(/^HttpStatus: 404 /)
        expect(dirOf(env.root, 'cache').names()).toStrictEqual(new Set())
        expect(body.cancelled).toBe(true)
    })

    it('a failed request gives Network', async () => {
        install({
            respond: () => {
                throw new TypeError('Failed to fetch')
            },
        })
        expect((await rejection(downloadToFile({ url: URL_A, fileName: 'report.txt' }))).code).toBe('Network')
    })

    it('a full quota gives NoSpace and deletes the part', async () => {
        const body = fakeBody()
        const env = install({ quota: 2, respond: answer(body) })
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt' })
        body.push('12345')
        const error = await rejection(done)
        expect(error.code).toBe('NoSpace')
        expect(dirOf(env.root, 'cache').names()).toStrictEqual(new Set())
    })

    it('a Content-Length above the free quota gives NoSpace before a write', async () => {
        const body = fakeBody()
        const env = install({ free: 50, respond: answer(body, { headers: { 'Content-Length': '100' } }) })
        const error = await rejection(downloadToFile({ url: URL_A, fileName: 'report.txt' }))
        expect(error.code).toBe('NoSpace')
        expect(dirOf(env.root, 'cache').log.filter((line) => line.startsWith('create'))).toStrictEqual([])
        expect(body.cancelled).toBe(true)
    })

    it('gives Unsupported with no createWritable, before the request', async () => {
        const env = install({ files: 'no-writable', respond: answer(fakeBody()) })
        expect((await rejection(downloadToFile({ url: URL_A, fileName: 'a' }))).code).toBe('Unsupported')
        expect(env.calls).toStrictEqual([])
    })

    it('gives Unsupported with no OPFS', async () => {
        const env = install({ noStorage: true, respond: answer(fakeBody()) })
        expect((await rejection(downloadToFile({ url: URL_A, fileName: 'a' }))).code).toBe('Unsupported')
        expect(env.calls).toStrictEqual([])
    })

    const badNames: [string, string][] = [
        ['empty', ''],
        ['a dot', '.'],
        ['two dots', '..'],
        ['a slash', 'a/b'],
        ['a backslash', 'a\\b'],
        ['a NUL', 'a\u0000b'],
        ['a control character', 'a\u0085b'],
        ['a lone surrogate', 'a\ud800'],
        ['256 bytes', 'é'.repeat(128)],
        ['the form of a part file', `.x.${'0'.repeat(32)}.ferrobase-part`],
    ]
    for (const [label, fileName] of badNames) {
        it(`a file name that is ${label} gives InvalidName`, async () => {
            const env = install({ respond: answer(fakeBody()) })
            expect((await rejection(downloadToFile({ url: URL_A, fileName }))).code).toBe('InvalidName')
            expect(env.calls).toStrictEqual([])
        })
    }

    const badRequests: [string, Parameters<typeof downloadToFile>[0]][] = [
        ['a file: URL', { url: 'file:///etc/passwd', fileName: 'a' }],
        ['a relative URL', { url: '/report.txt', fileName: 'a' }],
        ['a URL with a password', { url: 'https://u:p@a.example/r', fileName: 'a' }],
        ['a header value that is not a string', { url: URL_A, fileName: 'a', headers: { A: 1 as unknown as string } }],
        ['a bad header name', { url: URL_A, fileName: 'a', headers: { 'a b': 'c' } }],
        ['a negative maxBytes', { url: URL_A, fileName: 'a', maxBytes: -1 }],
        ['a dir that is not cache or documents', { url: URL_A, fileName: 'a', dir: 'tmp' as 'cache' }],
    ]
    for (const [label, options] of badRequests) {
        it(`${label} gives InvalidRequest`, async () => {
            const env = install({ respond: answer(fakeBody()) })
            expect((await rejection(downloadToFile(options))).code).toBe('InvalidRequest')
            expect(env.calls).toStrictEqual([])
        })
    }

    it('deletes the part files that no download holds, and keeps a held one', async () => {
        const running = fakeBody()
        const later = fakeBody()
        // The answer of each request is the next body.
        const queue = [running, later]
        const env = install({
            removeOpenFiles: true,
            respond: () => {
                const body = queue.shift()
                if (body === undefined) throw new Error('no more bodies')
                return new Response(body.stream)
            },
        })
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        const stale = `.old.txt.${'a'.repeat(32)}.ferrobase-part`
        cache.put(stale, 'half')
        cache.put('keep.txt', 'mine')
        const firstProbe = progressProbe()
        const first = downloadToFile({ url: URL_A, fileName: 'report.txt', onProgress: firstProbe.onProgress })
        running.push('1')
        await reached(firstProbe.started, first)
        const held = [...cache.names()].find((name) => PART.test(name))
        expect(held).toBeDefined()
        expect(cache.names()).toStrictEqual(new Set([held, 'keep.txt']))

        const stale2 = `.old2.txt.${'b'.repeat(32)}.ferrobase-part`
        cache.put(stale2, 'half')
        const secondProbe = progressProbe()
        const second = downloadToFile({ url: URL_A, fileName: 'other.txt', onProgress: secondProbe.onProgress })
        later.push('2')
        await reached(secondProbe.started, second)
        const otherPart = [...cache.names()].find((name) => /^\.other\.txt\.[0-9a-f]{32}\.ferrobase-part$/.test(name))
        expect(otherPart).toBeDefined()
        expect(cache.names()).toStrictEqual(new Set([held, otherPart, 'keep.txt']))
        running.end()
        later.end()
        await Promise.all([first, second])
        expect(cache.names()).toStrictEqual(new Set(['report.txt', 'other.txt', 'keep.txt']))
    })

    it('keeps the part files when the browser has no Web Locks', async () => {
        const body = fakeBody()
        const env = install({ noLocks: true, respond: answer(body) })
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        const stale = `.old.txt.${'a'.repeat(32)}.ferrobase-part`
        cache.put(stale, 'half')
        const done = downloadToFile({ url: URL_A, fileName: 'report.txt' })
        body.push('x')
        body.end()
        await done
        expect(cache.names()).toStrictEqual(new Set([stale, 'report.txt']))
    })
})

describe('saveFile on the web', () => {
    async function withFile(env: ReturnType<typeof install>, text = 'data') {
        const cache = await env.root.getDirectoryHandle('cache', { create: true })
        return cache.put('report.txt', text)
    }

    it('streams the file to the handle of showSaveFilePicker', async () => {
        const target = new FakeDirectory('picked', (name, parent) => new FakeMovableFileHandle(name, parent, { left: 1e9 }))
        const handle = await target.getFileHandle('Report (1).txt', { create: true })
        const asked: unknown[] = []
        const env = install({
            picker: async (options) => {
                asked.push(options)
                return handle
            },
        })
        await withFile(env, 'the content')
        const result = await saveFile({ path: 'opfs:cache/report.txt', suggestedName: 'Report.txt', mimeType: 'text/plain' })
        expect(result).toStrictEqual({ saved: true, uri: 'Report (1).txt' })
        expect(asked).toStrictEqual([{ suggestedName: 'Report.txt' }])
        expect(target.text('Report (1).txt')).toBe('the content')
        expect(env.clicks).toStrictEqual([])
    })

    it('a cancel of the picker gives saved false', async () => {
        const env = install({
            picker: async () => {
                throw new DOMException('The user aborted a request.', 'AbortError')
            },
        })
        await withFile(env)
        expect(await saveFile({ path: 'opfs:cache/report.txt', suggestedName: 'r.txt', mimeType: 'text/plain' })).toStrictEqual({
            saved: false,
        })
    })

    it('without showSaveFilePicker, clicks an <a download> of the OPFS File and revokes the URL after the click', async () => {
        vi.useFakeTimers()
        const env = install()
        await withFile(env, 'disk')
        const result = await saveFile({ path: 'opfs:cache/report.txt', suggestedName: 'Report.txt', mimeType: 'text/plain' })
        expect(result).toStrictEqual({ saved: true, uri: 'Report.txt' })
        expect(env.clicks).toStrictEqual([{ href: 'blob:fake/1', download: 'Report.txt' }])
        expect(env.urls.created).toHaveLength(1)
        const file = env.urls.created[0]
        expect(file).toBeInstanceOf(File)
        expect(await (file as File).text()).toBe('disk')
        await vi.runAllTimersAsync()
        expect(env.urls.revoked).toStrictEqual(['blob:fake/1'])
    })

    const badPaths: [string, string][] = [
        ['an absolute path', '/data/cache/report.txt'],
        ['no opfs: scheme', 'cache/report.txt'],
        ['another dir', 'opfs:tmp/report.txt'],
        ['a .. step', 'opfs:cache/../report.txt'],
        ['a deeper path', 'opfs:cache/a/report.txt'],
        ['a part file', `opfs:cache/.report.txt.${'0'.repeat(32)}.ferrobase-part`],
    ]
    for (const [label, path] of badPaths) {
        it(`${label} gives InvalidPath before the picker`, async () => {
            const env = install({ picker: async () => expect.fail('the picker must not open') })
            await withFile(env)
            if (label === 'a part file') {
                ;(await env.root.getDirectoryHandle('cache')).put(path.slice('opfs:cache/'.length), 'x')
            }
            expect((await rejection(saveFile({ path, suggestedName: 'r.txt', mimeType: 'text/plain' }))).code).toBe(
                'InvalidPath'
            )
        })
    }

    const missing: [string, string][] = [
        ['a missing file', 'opfs:cache/missing.txt'],
        ['a missing dir', 'opfs:documents/report.txt'],
    ]
    for (const [label, path] of missing) {
        it(`${label} gives InvalidPath after the picker, and the picked file stays as the picker left it`, async () => {
            const target = new FakeDirectory('picked', (name, parent) => new FakeMovableFileHandle(name, parent, { left: 1e9 }))
            // The user picked an existing file to replace: it must not be lost.
            const handle = target.put('r.txt', 'mine')
            const env = install({ picker: async () => handle })
            await withFile(env)
            expect((await rejection(saveFile({ path, suggestedName: 'r.txt', mimeType: 'text/plain' }))).code).toBe(
                'InvalidPath'
            )
            expect(target.names()).toStrictEqual(new Set(['r.txt']))
            expect(target.text('r.txt')).toBe('mine')
        })
    }

    it('shows the picker before any wait for OPFS, so that the user activation is still valid', async () => {
        const target = new FakeDirectory('picked', (name, parent) => new FakeMovableFileHandle(name, parent, { left: 1e9 }))
        const handle = await target.getFileHandle('r.txt', { create: true })
        const env = install({ picker: async () => handle })
        await withFile(env)
        env.order.length = 0
        await saveFile({ path: 'opfs:cache/report.txt', suggestedName: 'r.txt', mimeType: 'text/plain' })
        expect(env.order).toStrictEqual(['picker', 'opfs'])
    })

    const badRequests: [string, { suggestedName: string; mimeType: string }][] = [
        ['an empty suggested name', { suggestedName: '', mimeType: 'text/plain' }],
        ['a suggested name with a slash', { suggestedName: 'a/b', mimeType: 'text/plain' }],
        ['a MIME type with parameters', { suggestedName: 'a', mimeType: 'text/plain; charset=utf-8' }],
        ['a MIME type with a wildcard', { suggestedName: 'a', mimeType: 'text/*' }],
    ]
    for (const [label, options] of badRequests) {
        it(`${label} gives InvalidRequest`, async () => {
            const env = install({ picker: async () => expect.fail('the picker must not open') })
            await withFile(env)
            expect((await rejection(saveFile({ path: 'opfs:cache/report.txt', ...options }))).code).toBe('InvalidRequest')
        })
    }

    it('gives Unsupported with no showSaveFilePicker and no document', async () => {
        const env = install()
        await withFile(env)
        vi.stubGlobal('document', undefined)
        expect(
            (await rejection(saveFile({ path: 'opfs:cache/report.txt', suggestedName: 'r', mimeType: 'text/plain' }))).code
        ).toBe('Unsupported')
    })

    it('a second save while one runs gives Busy', async () => {
        let open!: (handle: unknown) => void
        let shown!: () => void
        const dialog = new Promise<void>((resolve) => {
            shown = resolve
        })
        const env = install({
            picker: () =>
                new Promise((resolve) => {
                    open = resolve
                    shown()
                }),
        })
        await withFile(env)
        const options = { path: 'opfs:cache/report.txt', suggestedName: 'r', mimeType: 'text/plain' }
        const first = saveFile(options)
        await reached(dialog, first)
        expect((await rejection(saveFile(options))).code).toBe('Busy')
        const target = new FakeDirectory('picked', (name, parent) => new FakeMovableFileHandle(name, parent, { left: 1e9 }))
        open(await target.getFileHandle('r', { create: true }))
        expect(await first).toStrictEqual({ saved: true, uri: 'r' })
    })

    it('gives Unsupported with no OPFS', async () => {
        install({ noStorage: true })
        expect(
            (await rejection(saveFile({ path: 'opfs:cache/report.txt', suggestedName: 'r', mimeType: 'text/plain' }))).code
        ).toBe('Unsupported')
    })
})
