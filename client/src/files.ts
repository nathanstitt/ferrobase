// `@ferrobase/client/files` on the web. The native build uses files.native.ts.
//
// downloadToFile streams the body of fetch into the origin private file system (OPFS), in the directory `cache` or
// `documents`, and gives the path `opfs:<dir>/<fileName>`. A browser without OPFS or without createWritable gives
// Unsupported (ruling N5): there is no copy into memory, because a large file in memory is the failure that this module
// removes.
//
// The differences from Android and iOS:
// - S1 on the web: the page cannot see a redirect, and on a redirect to another origin the browser drops only the
//   Authorization header and sends the other headers of the caller again. So a request with headers of the caller
//   follows no redirect (`redirect: 'error'`): a redirect gives Network. A request with no header follows the
//   redirects with the rules of the browser (Fetch Standard). A request from an https page to http is blocked as
//   mixed content; from an http page it is not. To download through a redirect, give a signed URL and no header.
// - A cross-origin request with headers other than the CORS-safelisted ones needs a CORS preflight that the server
//   allows. No cookies are sent (`credentials: 'omit'`), and no Referer (`referrerPolicy: 'no-referrer'`), as on
//   native.
// - onProgress comes once for each chunk of the body. With a Content-Encoding that the page can read, the total is
//   absent (Content-Length is the coded size). For a cross-origin answer the page cannot read Content-Encoding, so the
//   total can then be smaller than the bytes received.
// - saveFile with showSaveFilePicker (Chromium) streams the file to the place that the user selects, and a cancel
//   gives `{ saved: false }`; uri is the name of the new file. When the source is missing after the pick, or the copy
//   fails, the picked file stays as the picker left it (it can be a file of the user that they chose to replace).
//   Without showSaveFilePicker (Firefox, Safari), saveFile clicks an `<a download>` of the OPFS file: the browser saves
//   it in its downloads, the page cannot see a cancel, and uri is the suggested name.
import {
    type DownloadOptions,
    type DownloadResult,
    type FilesDir,
    FilesError,
    filesError,
    type SaveOptions,
    type SaveResult,
} from './files-common.ts'

export {
    type DownloadOptions,
    type DownloadProgress,
    type DownloadResult,
    FilesError,
    type FilesDir,
    type FilesErrorCode,
    type SaveOptions,
    type SaveResult,
} from './files-common.ts'

// The parts of the browser APIs that this file uses. The DOM library of TypeScript does not have all of them (move,
// showSaveFilePicker, the async iterator of a directory).
interface Writable {
    write(data: Uint8Array): Promise<void>
    close(): Promise<void>
    abort(reason?: unknown): Promise<void>
}

interface FileHandle {
    readonly name: string
    getFile(): Promise<File>
    createWritable(): Promise<Writable>
    move?(newName: string): Promise<void>
}

interface DirHandle {
    getDirectoryHandle(name: string, options?: { create?: boolean }): Promise<DirHandle>
    getFileHandle(name: string, options?: { create?: boolean }): Promise<FileHandle>
    removeEntry(name: string): Promise<void>
    keys(): AsyncIterable<string>
}

interface Locks {
    request<T>(name: string, callback: () => Promise<T>): Promise<T>
    request<T>(name: string, options: { ifAvailable: true }, callback: (lock: unknown) => Promise<T>): Promise<T>
}

interface BrowserGlobals {
    navigator?: {
        storage?: {
            getDirectory?: () => Promise<DirHandle>
            estimate?: () => Promise<{ quota?: number; usage?: number }>
        }
        locks?: Locks
    }
    FileSystemFileHandle?: { prototype?: { createWritable?: unknown } }
    showSaveFilePicker?: (options: { suggestedName: string }) => Promise<FileHandle>
}

// Each member can be absent in a browser, so the code reads globalThis through this view (not through the DOM types,
// which say that each member exists).
const browser = globalThis as unknown as BrowserGlobals

const MAX_NAME_BYTES = 255
const PART_SUFFIX = '.ferrobase-part'
const PART_FILE = /^\..+\.[0-9a-f]{32}\.ferrobase-part$/s
// As Character.isISOControl in Java (the native rule): U+0000-U+001F and U+007F-U+009F.
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/
const LONE_SURROGATE = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/
// RFC 6838 restricted-name, as the native rule: a letter or a digit, then letters, digits and `!#$&-^_.+`.
const MIME_TYPE = /^[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*\/[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]*$/
const MAX_MIME_CHARS = 127
const TOKEN = "[A-Za-z0-9!#$%&'*+.^_`{|}~-]+"
const CONTENT_TYPE = new RegExp(`^\\s*(${TOKEN})/(${TOKEN})\\s*(?:;.*)?$`, 's')
// An object URL of `<a download>` stays this long after the click. Firefox and Safari read the URL after click()
// returns, so an at-once revoke can stop the download. The URL holds a reference to the file on disk, not its bytes.
const REVOKE_DELAY_MS = 60_000

const encoder = new TextEncoder()

// The problem of a name (the native name rule, without the part-file rule), or undefined.
function nameProblem(name: unknown, what: string): string | undefined {
    if (typeof name !== 'string') return `${what} is not a string`
    if (name === '.' || name === '..') return `${what} cannot be . or ..`
    if (name.includes('/') || name.includes('\\') || CONTROL.test(name)) {
        return `${what} has a separator or a control character`
    }
    if (LONE_SURROGATE.test(name)) return `${what} is not valid Unicode`
    const bytes = encoder.encode(name).length
    if (bytes < 1 || bytes > MAX_NAME_BYTES) return `${what} is not 1-${MAX_NAME_BYTES} bytes of UTF-8`
    return undefined
}

function checkFileName(name: string): void {
    const problem = nameProblem(name, 'the file name')
    if (problem !== undefined) throw filesError('InvalidName', problem)
    // A later start in the directory could delete a file with the form of a part file.
    if (PART_FILE.test(name)) throw filesError('InvalidName', 'the file name has the form of a part file')
}

function checkDir(dir: unknown): FilesDir {
    if (dir === 'cache' || dir === 'documents') return dir
    throw filesError('InvalidRequest', 'dir is not cache or documents')
}

function checkUrl(url: unknown): string {
    let parsed: URL
    try {
        parsed = new URL(String(url))
    } catch {
        throw filesError('InvalidRequest', 'the URL is not an absolute URL')
    }
    if (typeof url !== 'string' || (parsed.protocol !== 'http:' && parsed.protocol !== 'https:')) {
        throw filesError('InvalidRequest', 'the URL is not http or https')
    }
    // fetch refuses such a URL with a TypeError, which would look like a network error.
    if (parsed.username !== '' || parsed.password !== '') {
        throw filesError('InvalidRequest', 'the URL has a user name or a password')
    }
    return url
}

// The headers of the caller. A value that is not a string, or a name or value that fetch refuses, fails closed.
function checkHeaders(headers: unknown): Headers {
    if (headers === undefined) return new Headers()
    if (headers === null || typeof headers !== 'object' || Array.isArray(headers)) {
        throw filesError('InvalidRequest', 'headers is not an object of strings')
    }
    const out = new Headers()
    for (const [name, value] of Object.entries(headers)) {
        if (typeof value !== 'string') {
            throw filesError('InvalidRequest', `the value of the header ${JSON.stringify(name)} is not a string`)
        }
        try {
            out.append(name, value)
        } catch {
            throw filesError('InvalidRequest', `the header ${JSON.stringify(name)} is not a valid header`)
        }
    }
    return out
}

function checkMaxBytes(maxBytes: unknown): number | undefined {
    if (maxBytes === undefined) return undefined
    if (typeof maxBytes === 'number' && Number.isSafeInteger(maxBytes) && maxBytes >= 0) return maxBytes
    throw filesError('InvalidRequest', 'maxBytes is not an integer from 0 to 2^53 - 1')
}

function errorName(error: unknown): string | undefined {
    return typeof error === 'object' && error !== null && 'name' in error && typeof error.name === 'string'
        ? error.name
        : undefined
}

function errorText(error: unknown): string {
    return error instanceof Error ? error.message : String(error)
}

// The root of OPFS. Unsupported when the browser has no OPFS, or (for a download) no createWritable.
async function opfsRoot(needsWritable: boolean): Promise<DirHandle> {
    const storage = browser.navigator?.storage
    const writable = typeof browser.FileSystemFileHandle?.prototype?.createWritable === 'function'
    if (typeof storage?.getDirectory !== 'function' || (needsWritable && !writable)) {
        throw filesError('Unsupported', 'this browser has no origin private file system with createWritable')
    }
    try {
        return await storage.getDirectory()
    } catch (error) {
        // Some browsers refuse OPFS in a private window.
        if (errorName(error) === 'SecurityError') throw filesError('Unsupported', errorText(error))
        throw filesError('Io', errorText(error))
    }
}

async function fileExists(directory: DirHandle, name: string): Promise<boolean> {
    try {
        await directory.getFileHandle(name)
        return true
    } catch (error) {
        if (errorName(error) === 'NotFoundError') return false
        // A directory with the name.
        if (errorName(error) === 'TypeMismatchError') return true
        throw error
    }
}

function lockName(dir: FilesDir, partName: string): string {
    return `ferrobase-part:${dir}/${partName}`
}

// Runs work with the lock of the part file, when the browser has Web Locks. The lock is released when work settles,
// or when the page goes away.
function withPartLock<T>(dir: FilesDir, partName: string, work: () => Promise<T>): Promise<T> {
    const locks = browser.navigator?.locks
    return locks === undefined ? work() : locks.request(lockName(dir, partName), work)
}

// Deletes each part file in the directory whose lock no page holds: its download stopped with its page. Without Web
// Locks it deletes nothing, because a part file of a download in another tab looks the same. An error of a delete is
// ignored: the file stays, and the next start tries again.
async function sweepParts(directory: DirHandle, dir: FilesDir): Promise<void> {
    const locks = browser.navigator?.locks
    if (locks === undefined) return
    const parts: string[] = []
    for await (const name of directory.keys()) {
        if (PART_FILE.test(name)) parts.push(name)
    }
    for (const name of parts) {
        await locks.request(lockName(dir, name), { ifAvailable: true }, async (lock) => {
            if (lock === null) return
            await directory.removeEntry(name).catch(() => {})
        })
    }
}

function randomToken(): string {
    const bytes = crypto.getRandomValues(new Uint8Array(16))
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('')
}

// `.<fileName>.<token>.ferrobase-part`, with the file name cut at a code point when it is more than 255 bytes (as
// the native code).
function partFileName(fileName: string, token: string): string {
    const suffix = `.${token}${PART_SUFFIX}`
    const room = MAX_NAME_BYTES - 1 - suffix.length
    let used = 0
    let cut = ''
    for (const codePoint of fileName) {
        const size = encoder.encode(codePoint).length
        if (used + size > room) break
        cut += codePoint
        used += size
    }
    return `.${cut}${suffix}`
}

function mimeTypeOf(contentType: string | null): string | undefined {
    const match = contentType === null ? null : CONTENT_TYPE.exec(contentType)
    if (match === null) return undefined
    return `${match[1]?.toLowerCase()}/${match[2]?.toLowerCase()}`
}

function contentLength(text: string | null): number | undefined {
    if (text === null || !/^\s*\d+\s*$/.test(text)) return undefined
    const length = Number(text)
    return Number.isSafeInteger(length) ? length : undefined
}

// The error of a read of the body or of fetch: Aborted after an abort, else Network.
function readError(error: unknown, signal: AbortSignal | undefined): FilesError {
    if (error instanceof FilesError) return error
    if (signal?.aborted || errorName(error) === 'AbortError') return filesError('Aborted', 'the signal was aborted')
    return filesError('Network', errorText(error))
}

// The error of a write to OPFS: NoSpace when the quota is full, else Io.
function writeError(error: unknown): FilesError {
    if (error instanceof FilesError) return error
    if (errorName(error) === 'QuotaExceededError') return filesError('NoSpace', errorText(error))
    return filesError('Io', errorText(error))
}

// Copies a file to a writable, a chunk at a time, and closes the writable.
async function copyTo(file: File, writable: Writable): Promise<void> {
    const reader = file.stream().getReader()
    for (;;) {
        const { done, value } = await reader.read()
        if (done) break
        await writable.write(value)
    }
    await writable.close()
}

// Gives the part file the name of the file. move() renames it in one step. Where move() is missing, a copy to the
// name, then a delete of the part: createWritable writes to a swap file and replaces the file only at close, so the
// name never has a half file.
async function commitPart(directory: DirHandle, part: FileHandle, partName: string, fileName: string): Promise<void> {
    const there = await fileExists(directory, fileName)
    if (typeof part.move === 'function') {
        try {
            await part.move(fileName)
        } catch (error) {
            // The File System Standard does not say that move() replaces a file in all browsers. Only when it refused
            // an existing file does the old file go first; between the two steps the name has no file, never a half
            // file. When the second move() fails, the name is left with no file. Each other failure keeps the old
            // file.
            if (!there || errorName(error) !== 'InvalidModificationError') throw error
            await directory.removeEntry(fileName)
            await part.move(fileName)
        }
        return
    }
    const target = await directory.getFileHandle(fileName, { create: true })
    const writable = await target.createWritable()
    try {
        await copyTo(await part.getFile(), writable)
    } catch (error) {
        await writable.abort().catch(() => {})
        // getFileHandle with create made an empty file, which must not stay as if it were complete.
        if (!there) await directory.removeEntry(fileName).catch(() => {})
        throw error
    }
    // The file is complete. A part that stays is deleted by the sweep of a later start.
    await directory.removeEntry(partName).catch(() => {})
}

/**
 * Downloads a URL to `opfs:<dir>/<fileName>`. The bytes go to a part file first, then a rename gives the file. See the
 * comment at the top of this file for the differences from Android and iOS.
 */
export async function downloadToFile(options: DownloadOptions): Promise<DownloadResult> {
    const { signal, onProgress } = options
    if (signal?.aborted) throw filesError('Aborted', 'the signal was aborted before the start')
    const { fileName } = options
    checkFileName(fileName)
    const dir = checkDir(options.dir ?? 'cache')
    const url = checkUrl(options.url)
    const headers = checkHeaders(options.headers)
    const maxBytes = checkMaxBytes(options.maxBytes)
    const overwrite = options.overwrite ?? false

    const root = await opfsRoot(true)
    let directory: DirHandle
    try {
        directory = await root.getDirectoryHandle(dir, { create: true })
        if (!overwrite && (await fileExists(directory, fileName))) {
            throw filesError('Exists', `${dir}/${fileName} exists and overwrite is false`)
        }
        await sweepParts(directory, dir)
    } catch (error) {
        throw writeError(error)
    }
    const partName = partFileName(fileName, randomToken())
    return withPartLock(dir, partName, async () => {
        let response: Response
        try {
            // With headers of the caller, a redirect fails (Network): the browser would send them on to the new
            // origin, and S1 says that they must be dropped.
            const redirect = Object.keys(options.headers ?? {}).length > 0 ? 'error' : 'follow'
            response = await fetch(url, { headers, credentials: 'omit', referrerPolicy: 'no-referrer', redirect, signal })
        } catch (error) {
            throw readError(error, signal)
        }
        const body = response.body
        const cancelBody = () => body?.cancel().catch(() => {})
        if (!response.ok) {
            await cancelBody()
            throw filesError('HttpStatus', `${response.status} the server did not answer 2xx`, response.status)
        }
        const coding = response.headers.get('Content-Encoding')
        // An empty value is identity, as on native.
        const identity = coding === null || ['', 'identity'].includes(coding.trim().toLowerCase())
        const total = identity ? contentLength(response.headers.get('Content-Length')) : undefined
        if (maxBytes !== undefined && total !== undefined && total > maxBytes) {
            await cancelBody()
            throw filesError('TooLarge', `Content-Length ${total} is more than maxBytes ${maxBytes}`)
        }

        let part: FileHandle | undefined
        let writable: Writable | undefined
        const reader = body?.getReader()
        let received = 0
        try {
            const estimate = await browser.navigator?.storage?.estimate?.()
            const free =
                estimate?.quota === undefined || estimate.usage === undefined ? undefined : estimate.quota - estimate.usage
            if (total !== undefined && free !== undefined && free < total) {
                throw filesError('NoSpace', `Content-Length ${total} is more than the free quota ${free}`)
            }
            part = await directory.getFileHandle(partName, { create: true })
            writable = await part.createWritable()
            for (;;) {
                let chunk: ReadableStreamReadResult<Uint8Array> | undefined
                try {
                    chunk = await reader?.read()
                } catch (error) {
                    throw readError(error, signal)
                }
                if (chunk === undefined || chunk.done) break
                received += chunk.value.byteLength
                if (maxBytes !== undefined && received > maxBytes) {
                    throw filesError('TooLarge', `the body is more than maxBytes ${maxBytes}`)
                }
                await writable.write(chunk.value)
                onProgress?.(total === undefined ? { received } : { received, total })
            }
            await writable.close()
            writable = undefined
            if (!overwrite && (await fileExists(directory, fileName))) {
                throw filesError('Exists', `${dir}/${fileName} exists and overwrite is false`)
            }
            await commitPart(directory, part, partName, fileName)
        } catch (error) {
            await reader?.cancel().catch(() => {})
            await writable?.abort().catch(() => {})
            if (part !== undefined) await directory.removeEntry(partName).catch(() => {})
            throw writeError(error)
        }
        const mimeType = mimeTypeOf(response.headers.get('Content-Type'))
        const result: DownloadResult = { path: `opfs:${dir}/${fileName}`, size: received }
        if (mimeType !== undefined) result.mimeType = mimeType
        return result
    })
}

// The directory and the name of an `opfs:<dir>/<name>` path, as downloadToFile gives it. Each other path fails (S3).
function parseOpfsPath(path: unknown): { dir: FilesDir; name: string } {
    const match = typeof path === 'string' ? /^opfs:(cache|documents)\/(.+)$/s.exec(path) : null
    const dir = match?.[1]
    const name = match?.[2]
    if (dir !== 'cache' && dir !== 'documents') {
        throw filesError('InvalidPath', 'the path is not opfs:cache/<name> or opfs:documents/<name>')
    }
    if (name === undefined || nameProblem(name, 'the name') !== undefined) {
        throw filesError('InvalidPath', 'the path is not a file directly in the directory')
    }
    if (PART_FILE.test(name)) throw filesError('InvalidPath', 'the path is a part file of a download')
    return { dir, name }
}

function checkSaveRequest(options: SaveOptions): void {
    const problem = nameProblem(options.suggestedName, 'the suggested name')
    if (problem !== undefined) throw filesError('InvalidRequest', problem)
    if (
        typeof options.mimeType !== 'string' ||
        options.mimeType.length > MAX_MIME_CHARS ||
        !MIME_TYPE.test(options.mimeType)
    ) {
        throw filesError(
            'InvalidRequest',
            `the MIME type is not a type/subtype of RFC 6838 characters, at most ${MAX_MIME_CHARS} characters`
        )
    }
}

async function openFile(root: DirHandle, dir: FilesDir, name: string): Promise<File> {
    try {
        const directory = await root.getDirectoryHandle(dir)
        return await (await directory.getFileHandle(name)).getFile()
    } catch (error) {
        const kind = errorName(error)
        if (kind === 'NotFoundError' || kind === 'TypeMismatchError') {
            throw filesError('InvalidPath', `${dir}/${name} is not a file`)
        }
        throw filesError('Io', errorText(error))
    }
}

// The picker is shown before any wait for OPFS: it needs the user activation of the click, which ends after a time.
async function saveWithPicker(
    openSource: () => Promise<File>,
    suggestedName: string,
    picker: NonNullable<BrowserGlobals['showSaveFilePicker']>
): Promise<SaveResult> {
    let handle: FileHandle
    try {
        handle = await picker({ suggestedName })
    } catch (error) {
        const kind = errorName(error)
        if (kind === 'AbortError') return { saved: false }
        // No user activation, or a page that may not show the dialog.
        if (kind === 'SecurityError' || kind === 'NotAllowedError') throw filesError('Unsupported', errorText(error))
        throw filesError('Io', errorText(error))
    }
    // When the source is missing, or the copy fails, the picked file stays as the picker left it. The user can have
    // picked an existing file to replace, and a remove would delete it.
    const file = await openSource()
    let writable: Writable | undefined
    try {
        writable = await handle.createWritable()
        await copyTo(file, writable)
    } catch (error) {
        await writable?.abort().catch(() => {})
        throw filesError('Io', errorText(error))
    }
    return { saved: true, uri: handle.name }
}

function saveWithAnchor(file: File, suggestedName: string): SaveResult {
    if (typeof document === 'undefined') {
        throw filesError('Unsupported', 'this context has no document and no showSaveFilePicker')
    }
    // The File of OPFS is on disk: the object URL refers to it and does not read it into memory.
    const url = URL.createObjectURL(file)
    const anchor = document.createElement('a')
    anchor.href = url
    anchor.download = suggestedName
    anchor.rel = 'noopener'
    anchor.style.display = 'none'
    document.body.appendChild(anchor)
    try {
        anchor.click()
    } finally {
        anchor.remove()
        setTimeout(() => URL.revokeObjectURL(url), REVOKE_DELAY_MS)
    }
    return { saved: true, uri: suggestedName }
}

// One save at a time, as on Android and iOS.
let saving = false

/**
 * Saves a file that downloadToFile gave (`opfs:<dir>/<name>`) to a place outside the page. See the comment at the top
 * of this file for the two ways and their differences.
 */
export async function saveFile(options: SaveOptions): Promise<SaveResult> {
    const { dir, name } = parseOpfsPath(options.path)
    checkSaveRequest(options)
    if (saving) throw filesError('Busy', 'a save is running')
    saving = true
    try {
        const openSource = async () => openFile(await opfsRoot(false), dir, name)
        const picker = browser.showSaveFilePicker
        if (typeof picker === 'function') {
            return await saveWithPicker(openSource, options.suggestedName, (pickerOptions) =>
                picker.call(globalThis, pickerOptions)
            )
        }
        return saveWithAnchor(await openSource(), options.suggestedName)
    } finally {
        saving = false
    }
}
