// The parts of `@ferrobase/client/files` that the web file (files.ts) and the native files (files.native.ts,
// files-native-core.ts) share: the types of the API and FilesError.

/** The directory of a downloaded file: the cache or the documents directory of the app (on the web, of OPFS). */
export type FilesDir = 'cache' | 'documents'

export interface DownloadProgress {
    received: number
    /** Absent when the size is not known. */
    total?: number
}

export interface DownloadOptions {
    /** An absolute http or https URL. The method is GET. */
    url: string
    headers?: Record<string, string>
    /** 1-255 bytes of UTF-8, not `.` or `..`, with no `/`, `\`, NUL or control character. */
    fileName: string
    /** Default `'cache'`. */
    dir?: FilesDir
    /** Default false: an existing file gives Exists. */
    overwrite?: boolean
    /** The maximum size of the body in bytes. Absent means no limit. */
    maxBytes?: number
    onProgress?: (progress: DownloadProgress) => void
    /** An abort stops the download and rejects with Aborted. An aborted signal never starts one. */
    signal?: AbortSignal
}

export interface DownloadResult {
    /** An absolute path on Android and iOS; `opfs:<dir>/<fileName>` on the web. Give it to saveFile. */
    path: string
    size: number
    mimeType?: string
}

export interface SaveOptions {
    /** The path that downloadToFile gave. */
    path: string
    /** The name that the save dialog shows first. */
    suggestedName: string
    /** A `type/subtype` MIME type. */
    mimeType: string
}

export type SaveResult = { saved: true; uri: string } | { saved: false }

/** The codes that the native modules give in their error text (`<Code>: <text>`). */
export const NATIVE_CODES = [
    'InvalidName',
    'InvalidPath',
    'InvalidRequest',
    'Exists',
    'Busy',
    'TooLarge',
    'NoSpace',
    'HttpStatus',
    'TooManyRedirects',
    'InsecureRedirect',
    'Network',
    'Io',
    'Aborted',
    'Unsupported',
] as const

/** NotLinked and ApiVersion come from the JS layer only. */
export type FilesErrorCode = (typeof NATIVE_CODES)[number] | 'NotLinked' | 'ApiVersion'

export class FilesError extends Error {
    readonly code: FilesErrorCode
    /** The HTTP status, for HttpStatus. */
    readonly status?: number

    constructor(code: FilesErrorCode, message: string, status?: number) {
        super(message)
        this.name = 'FilesError'
        this.code = code
        if (status !== undefined) this.status = status
    }
}

/** A FilesError with the message `<code>: <text>`, as the native modules give it. */
export function filesError(code: FilesErrorCode, text: string, status?: number): FilesError {
    return new FilesError(code, `${code}: ${text}`, status)
}

// The first `<Code>: ` of a known code, after the start of the text or a character that cannot be part of a name.
const CODE_IN_TEXT = new RegExp(`(?:^|[^A-Za-z0-9_])(${NATIVE_CODES.join('|')}): `)

/**
 * The FilesError of a native rejection. On Android and iOS the message can have a prefix (the class of an exception,
 * a text of Nitro), so the first known `<Code>: ` in it gives the code, and the message starts there. A text with no
 * known code gives Io with the full text: it fails closed and the text stays.
 */
export function fromNativeError(error: unknown): FilesError {
    if (error instanceof FilesError) return error
    const text = error instanceof Error ? error.message : String(error)
    const match = CODE_IN_TEXT.exec(text)
    const code = match?.[1] as FilesErrorCode | undefined
    if (match === null || code === undefined) return new FilesError('Io', text)
    const message = text.slice(match.index + match[0].length - code.length - 2)
    if (code !== 'HttpStatus') return new FilesError(code, message)
    const status = /^HttpStatus: (\d{3})(?!\d)/.exec(message)?.[1]
    return new FilesError(code, message, status === undefined ? undefined : Number(status))
}
