// The native side of `@ferrobase/client/files`, with the hybrid objects as dependencies, so that the tests can give
// fakes (tests/fake-native-files.ts). files.native.ts gives the real getters of @ferrobase/native; the tsconfig of
// e2e-native/fixture (tsconfig.files.json) checks there that these interfaces are the same as the specs.
import {
    type DownloadOptions,
    type DownloadResult,
    filesError,
    fromNativeError,
    type SaveOptions,
    type SaveResult,
} from './files-common.ts'

export type NativeDir = 'cache' | 'documents'

export interface NativeHeader {
    name: string
    value: string
}

export interface NativeDownloadRequest {
    url: string
    headers: NativeHeader[]
    dir: NativeDir
    fileName: string
    overwrite: boolean
    maxBytes?: number
}

export interface NativeDownloadResult {
    path: string
    size: number
    mimeType?: string
    finalUrl: string
}

/** The members of the FerrobaseDownload spec that this module uses. */
export interface NativeDownload {
    readonly apiVersion: number
    start(
        id: number,
        request: NativeDownloadRequest,
        onProgress: (received: number, total: number) => void
    ): Promise<NativeDownloadResult>
    cancel(id: number): void
}

export interface NativeSaveRequest {
    path: string
    suggestedName: string
    mimeType: string
}

export interface NativeSaveResult {
    saved: boolean
    uri?: string
}

/** The members of the FerrobaseSave spec that this module uses. */
export interface NativeSave {
    readonly apiVersion: number
    save(request: NativeSaveRequest): Promise<NativeSaveResult>
}

export interface NativeFilesDeps {
    /** The getter of the hybrid object. It throws when the binary does not have the module. */
    download: () => NativeDownload
    save: () => NativeSave
    /** The API version that this JS expects of each module. */
    downloadApiVersion: number
    saveApiVersion: number
}

// The hybrid object of a getter, with the API version that this JS expects.
function load<T extends { readonly apiVersion: number }>(name: string, getter: () => T, expected: number): T {
    let module: T
    let version: number
    try {
        module = getter()
        version = module.apiVersion
    } catch (error) {
        const text = error instanceof Error ? error.message : String(error)
        throw filesError(
            'NotLinked',
            `the binary has no native module ${name} (${text}). Add @ferrobase/native to the dependencies of the app and rebuild the binary`
        )
    }
    if (version !== expected) {
        throw filesError(
            'ApiVersion',
            `the native module ${name} has API version ${version}, and this JS needs ${expected}. Rebuild the binary with this version of @ferrobase/native`
        )
    }
    return module
}

// The headers as the spec wants them. A value that is not a string fails closed: a header that the caller gave must
// not change or go away without a word.
function headerList(headers: unknown): NativeHeader[] {
    if (headers === undefined) return []
    if (headers === null || typeof headers !== 'object' || Array.isArray(headers)) {
        throw filesError('InvalidRequest', 'headers is not an object of strings')
    }
    return Object.entries(headers).map(([name, value]) => {
        if (typeof value !== 'string') {
            throw filesError('InvalidRequest', `the value of the header ${JSON.stringify(name)} is not a string`)
        }
        return { name, value }
    })
}

export function createNativeFiles(deps: NativeFilesDeps): {
    downloadToFile: (options: DownloadOptions) => Promise<DownloadResult>
    saveFile: (options: SaveOptions) => Promise<SaveResult>
} {
    // The ids of this instance. Each start has its own; cancel uses it.
    let lastId = 0

    async function downloadToFile(options: DownloadOptions): Promise<DownloadResult> {
        const { signal, onProgress } = options
        if (signal?.aborted) throw filesError('Aborted', 'the signal was aborted before the start')
        const request: NativeDownloadRequest = {
            url: options.url,
            headers: headerList(options.headers),
            dir: options.dir ?? 'cache',
            fileName: options.fileName,
            overwrite: options.overwrite ?? false,
        }
        if (options.maxBytes !== undefined) request.maxBytes = options.maxBytes
        const native = load('FerrobaseDownload', deps.download, deps.downloadApiVersion)

        lastId += 1
        const id = lastId
        // The native side can call onProgress after the promise settles (it does not wait for the JS thread).
        let settled = false
        const progress = (received: number, total: number) => {
            if (settled || onProgress === undefined) return
            onProgress(total >= 0 ? { received, total } : { received })
        }
        const abort = () => native.cancel(id)
        try {
            const running = native.start(id, request, progress)
            signal?.addEventListener('abort', abort, { once: true })
            const result = await running
            return result.mimeType === undefined
                ? { path: result.path, size: result.size }
                : { path: result.path, size: result.size, mimeType: result.mimeType }
        } catch (error) {
            throw fromNativeError(error)
        } finally {
            settled = true
            signal?.removeEventListener('abort', abort)
        }
    }

    async function saveFile(options: SaveOptions): Promise<SaveResult> {
        const native = load('FerrobaseSave', deps.save, deps.saveApiVersion)
        let result: NativeSaveResult
        try {
            result = await native.save({
                path: options.path,
                suggestedName: options.suggestedName,
                mimeType: options.mimeType,
            })
        } catch (error) {
            throw fromNativeError(error)
        }
        if (!result.saved) return { saved: false }
        if (result.uri === undefined) throw filesError('Io', 'the native save gave no uri')
        return { saved: true, uri: result.uri }
    }

    return { downloadToFile, saveFile }
}
