// Fakes of the browser APIs that the web file of `@ferrobase/client/files` (src/files.ts) uses: the origin private
// file system (OPFS), the Web Locks API, fetch with a body that the test writes, showSaveFilePicker and an
// `<a download>`. install() puts them on globalThis with vi.stubGlobal; the test calls vi.unstubAllGlobals after.

import { vi } from 'vitest'

function domError(name: string, message: string): DOMException {
    return new DOMException(message, name)
}

function bytesOf(data: unknown): Uint8Array {
    if (data instanceof Uint8Array) return data
    if (typeof data === 'string') return new TextEncoder().encode(data)
    if (data instanceof ArrayBuffer) return new Uint8Array(data)
    throw new TypeError('the fake writable takes bytes or a string')
}

/**
 * A writable of a file. As in the browsers, the file gets the bytes only at close (they go to a swap file first).
 * While it is open, the file has a lock: removeEntry of the file fails.
 */
export class FakeWritable {
    readonly chunks: Uint8Array[] = []
    state: 'open' | 'closed' | 'aborted' = 'open'

    constructor(
        private readonly file: FakeFileHandle,
        private readonly quota: { left: number }
    ) {
        file.writers += 1
    }

    async write(data: unknown): Promise<void> {
        if (this.state !== 'open') throw new TypeError('the writable is not open')
        const bytes = bytesOf(data)
        if (bytes.length > this.quota.left) throw domError('QuotaExceededError', 'the quota is full')
        this.quota.left -= bytes.length
        this.chunks.push(bytes)
    }

    async close(): Promise<void> {
        if (this.state !== 'open') throw new TypeError('the writable is not open')
        this.state = 'closed'
        this.file.writers -= 1
        const out = new Uint8Array(this.chunks.reduce((sum, chunk) => sum + chunk.length, 0))
        let at = 0
        for (const chunk of this.chunks) {
            out.set(chunk, at)
            at += chunk.length
        }
        this.file.data = out
    }

    async abort(): Promise<void> {
        if (this.state !== 'open') return
        this.state = 'aborted'
        this.file.writers -= 1
    }
}

/** A file handle with no createWritable (an old Safari). */
export class FakeBareFileHandle {
    readonly kind = 'file'
    data = new Uint8Array()
    writers = 0

    constructor(
        public name: string,
        public parent: FakeDirectory,
        protected readonly quota: { left: number }
    ) {}

    async getFile(): Promise<File> {
        if (this.parent.entries.get(this.name) !== this) throw domError('NotFoundError', 'the file was removed')
        return new File([this.data.slice()], this.name)
    }

    /** FileSystemHandle.remove() of Chromium. */
    async remove(): Promise<void> {
        if (this.parent.entries.get(this.name) === this) this.parent.entries.delete(this.name)
    }
}

/** A file handle with createWritable and no move (a browser before move()). */
export class FakeFileHandle extends FakeBareFileHandle {
    readonly writables: FakeWritable[] = []

    async createWritable(): Promise<FakeWritable> {
        const writable = new FakeWritable(this, this.quota)
        this.writables.push(writable)
        return writable
    }
}

/** A file handle with move(newName), as Chrome has. A file at the new name is replaced. */
export class FakeMovableFileHandle extends FakeFileHandle {
    async move(newName: string): Promise<void> {
        if (this.parent.entries.get(this.name) !== this) throw domError('NotFoundError', 'the file was removed')
        const mode = this.parent.moveMode
        if (mode === 'fail') throw domError('UnknownError', 'the move failed')
        if (mode === 'refuse-existing' && this.parent.entries.has(newName)) {
            throw domError('InvalidModificationError', `${newName} exists`)
        }
        this.parent.log.push(`move ${this.name} ${newName}`)
        this.parent.entries.delete(this.name)
        this.parent.entries.set(newName, this)
        this.name = newName
    }
}

export type FakeEntry = FakeBareFileHandle | FakeDirectory

export class FakeDirectory {
    readonly kind = 'directory'
    readonly entries = new Map<string, FakeEntry>()
    /** How move() of a file in this directory acts: it replaces a file at the new name (default), refuses one, or fails. */
    moveMode: 'replace' | 'refuse-existing' | 'fail' = 'replace'
    /** A name for which removeEntry fails. */
    refuseRemove?: (name: string) => boolean

    constructor(
        readonly name: string,
        private readonly makeFile: (name: string, parent: FakeDirectory) => FakeBareFileHandle,
        /** The creates and removes, in order. */
        readonly log: string[] = [],
        /** When false, removeEntry deletes a file that is open for write (a browser with no such lock). */
        private readonly lockOpenFiles = true
    ) {}

    async getDirectoryHandle(name: string, options: { create?: boolean } = {}): Promise<FakeDirectory> {
        const entry = this.entries.get(name)
        if (entry instanceof FakeDirectory) return entry
        if (entry !== undefined) throw domError('TypeMismatchError', `${name} is a file`)
        if (!options.create) throw domError('NotFoundError', `${name} does not exist`)
        const dir = new FakeDirectory(name, this.makeFile, this.log, this.lockOpenFiles)
        this.entries.set(name, dir)
        return dir
    }

    async getFileHandle(name: string, options: { create?: boolean } = {}): Promise<FakeBareFileHandle> {
        const entry = this.entries.get(name)
        if (entry instanceof FakeDirectory) throw domError('TypeMismatchError', `${name} is a directory`)
        if (entry !== undefined) return entry
        if (!options.create) throw domError('NotFoundError', `${name} does not exist`)
        this.log.push(`create ${name}`)
        const file = this.makeFile(name, this)
        this.entries.set(name, file)
        return file
    }

    async removeEntry(name: string): Promise<void> {
        const entry = this.entries.get(name)
        if (entry === undefined) throw domError('NotFoundError', `${name} does not exist`)
        if (this.refuseRemove?.(name)) throw domError('UnknownError', `the remove of ${name} failed`)
        if (this.lockOpenFiles && !(entry instanceof FakeDirectory) && entry.writers > 0) {
            throw domError('NoModificationAllowedError', `${name} is open for write`)
        }
        this.log.push(`remove ${name}`)
        this.entries.delete(name)
    }

    async *keys(): AsyncIterableIterator<string> {
        yield* [...this.entries.keys()]
    }

    /** The names of the entries. */
    names(): Set<string> {
        return new Set(this.entries.keys())
    }

    /** A file with this text, as an earlier download left it. */
    put(name: string, text: string): FakeBareFileHandle {
        const file = this.makeFile(name, this)
        file.data = new TextEncoder().encode(text)
        this.entries.set(name, file)
        return file
    }

    text(name: string): string {
        const entry = this.entries.get(name)
        if (entry === undefined || entry instanceof FakeDirectory) throw new Error(`${name} is not a file`)
        return new TextDecoder().decode(entry.data)
    }
}

/** The Web Locks API with exclusive locks only. A lock that is held and asked for without ifAvailable fails the test. */
export class FakeLocks {
    readonly held = new Set<string>()

    async request<T>(
        name: string,
        optionsOrCallback: { ifAvailable?: boolean } | ((lock: { name: string } | null) => Promise<T> | T),
        maybeCallback?: (lock: { name: string } | null) => Promise<T> | T
    ): Promise<T> {
        const options = typeof optionsOrCallback === 'function' ? {} : optionsOrCallback
        const callback = typeof optionsOrCallback === 'function' ? optionsOrCallback : maybeCallback
        if (callback === undefined) throw new TypeError('no callback')
        if (this.held.has(name)) {
            if (options.ifAvailable) return callback(null)
            throw new Error(`the fake has no wait for a held lock: ${name}`)
        }
        this.held.add(name)
        try {
            return await callback({ name })
        } finally {
            this.held.delete(name)
        }
    }
}

// The error function of each fakeBody stream, for an abort of its request.
const bodies = new WeakMap<ReadableStream<Uint8Array>, (error: unknown) => void>()

/** A body that the test writes chunk by chunk. An abort of the request errors it, as fetch does. */
export function fakeBody() {
    let controller!: ReadableStreamDefaultController<Uint8Array>
    let cancelled = false
    const stream = new ReadableStream<Uint8Array>({
        start(c) {
            controller = c
        },
        cancel() {
            cancelled = true
        },
    })
    bodies.set(stream, (error) => controller.error(error))
    return {
        stream,
        push: (text: string) => controller.enqueue(new TextEncoder().encode(text)),
        end: () => controller.close(),
        error: (error: unknown) => controller.error(error),
        get cancelled() {
            return cancelled
        },
    }
}

export interface FetchCall {
    url: string
    init: RequestInit
}

export interface InstallOptions {
    /** The handle class: with move (default), without move, or without createWritable. */
    files?: 'movable' | 'no-move' | 'no-writable'
    /** No navigator.storage.getDirectory. */
    noStorage?: boolean
    /** No navigator.locks. */
    noLocks?: boolean
    /** removeEntry deletes a file that is open for write, so that only Web Locks keep a running part file. */
    removeOpenFiles?: boolean
    /** The bytes that OPFS takes before QuotaExceededError. */
    quota?: number
    /** The free bytes that navigator.storage.estimate gives; absent: no estimate. */
    free?: number
    /** The answer of fetch. Absent: fetch fails the test. */
    respond?: (call: FetchCall) => Response | Promise<Response>
    /** An object for showSaveFilePicker; absent: no showSaveFilePicker. */
    picker?: (options: { suggestedName?: string }) => Promise<unknown>
}

/** Puts the fakes on globalThis. */
export function install(options: InstallOptions = {}) {
    const quota = { left: options.quota ?? Number.MAX_SAFE_INTEGER }
    const kind = options.files ?? 'movable'
    const free = options.free
    const fileClass =
        kind === 'movable' ? FakeMovableFileHandle : kind === 'no-move' ? FakeFileHandle : FakeBareFileHandle
    const root = new FakeDirectory(
        '',
        (name, parent) => new fileClass(name, parent, quota),
        [],
        !options.removeOpenFiles
    )
    const locks = new FakeLocks()
    const calls: FetchCall[] = []
    const clicks: { href: string; download: string }[] = []
    const urls = { created: [] as unknown[], revoked: [] as string[] }
    // The order of the calls of getDirectory ('opfs') and showSaveFilePicker ('picker').
    const order: string[] = []

    vi.stubGlobal('FileSystemFileHandle', fileClass)
    vi.stubGlobal('navigator', {
        ...(options.noStorage
            ? {}
            : {
                  storage: {
                      getDirectory: async () => {
                          order.push('opfs')
                          return root
                      },
                      ...(free === undefined ? {} : { estimate: async () => ({ quota: 1000 + free, usage: 1000 }) }),
                  },
              }),
        ...(options.noLocks ? {} : { locks }),
    })
    vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
        const call = { url, init }
        calls.push(call)
        if (options.respond === undefined) throw new Error('the test gave no answer for fetch')
        if (init.signal?.aborted) throw domError('AbortError', 'The operation was aborted.')
        const response = await options.respond(call)
        const body = response.body
        if (body !== null) {
            init.signal?.addEventListener('abort', () => {
                const fail = bodies.get(body)
                if (fail === undefined) throw new Error('the body of an aborted answer is not a fakeBody')
                fail(domError('AbortError', 'The operation was aborted.'))
            })
        }
        return response
    })
    const picker = options.picker
    if (picker !== undefined) {
        vi.stubGlobal('showSaveFilePicker', (pickerOptions: { suggestedName?: string }) => {
            order.push('picker')
            return picker(pickerOptions)
        })
    }
    vi.stubGlobal('document', {
        body: { appendChild: () => {}, removeChild: () => {} },
        createElement: (tag: string) => {
            if (tag !== 'a') throw new Error(`the fake document makes only <a>, not <${tag}>`)
            const anchor = {
                href: '',
                download: '',
                rel: '',
                style: {},
                click: () => clicks.push({ href: anchor.href, download: anchor.download }),
                remove: () => {},
            }
            return anchor
        },
    })
    const RealURL = globalThis.URL
    class FakeURL extends RealURL {
        static createObjectURL(object: unknown): string {
            urls.created.push(object)
            return `blob:fake/${urls.created.length}`
        }
        static revokeObjectURL(url: string): void {
            urls.revoked.push(url)
        }
    }
    vi.stubGlobal('URL', FakeURL)
    return { root, locks, calls, clicks, urls, quota, order }
}
