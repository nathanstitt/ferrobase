import type { HybridObject } from 'react-native-nitro-modules'

// The Nitro spec of FerrobaseDownload. nitrogen makes the C++, Kotlin and Swift specs from it (nitrogen/generated).
// Add a value to apiVersion when the API changes: in the spec, the Kotlin and Swift code, src/index.ts, and
// DOWNLOAD_API_VERSION in client/src/files.native.ts.
//
// A download writes one file below the cache or the documents directory of the app. JS gives a file name and a
// directory kind, never a path. A failed start rejects with the message `<Code>: <text>`. The codes:
// - InvalidName: the file name breaks the name rule.
// - InvalidRequest: a bad URL (or not http or https), a bad header, a bad id or a bad maxBytes.
// - Exists: the file exists and overwrite is false.
// - Busy: a download with this id runs.
// - TooLarge: the body is more than maxBytes.
// - NoSpace: the disk has less free space than Content-Length, or it became full.
// - HttpStatus: the last answer is not 2xx. The text starts with the status.
// - TooManyRedirects: more than 10 redirects.
// - InsecureRedirect: a redirect from https to http, or to a URL that is not http or https.
// - Network: a connection or read error, a redirect with a missing or bad Location, or a content coding that is not
//   identity, gzip or deflate.
// - Io: a local file error.
// - Aborted: cancel stopped the download.
// - Unsupported: the platform cannot do the download (Android: no React context; iOS: no caches or documents
//   directory).
// The request sends `Accept-Encoding: identity` when the caller gives no Accept-Encoding header. When the answer has a
// Content-Encoding of gzip or deflate, the file gets the decoded body on both platforms. Then Content-Length is the
// coded size: the TooLarge and NoSpace checks before the first byte are skipped, and the total of onProgress is -1.
// maxBytes still counts the decoded bytes while the file is written.
// Platform differences:
// - A redirect to a file: URL gives Network on iOS (URLSession refuses it first) and InsecureRedirect on Android.
// - iOS has no separate connect timeout: the 60 s timeout with no byte also limits the connect. Android: connect
//   30 s, read 60 s.
// - On iOS, an HSTS upgrade of an http URL (URLSession changes it to https by itself) fails with Network.
// onProgress can be called after the promise settles (the native side does not wait for the JS thread). The JS
// layer ignores such a call.

// The directory of the file: the cache or the documents directory of the app.
export type DownloadDir = 'cache' | 'documents'

// A request header. A redirect to a different origin drops all of them.
export interface Header {
    name: string
    value: string
}

export interface DownloadRequest {
    // An http or https URL. The method is GET.
    url: string
    headers: Header[]
    dir: DownloadDir
    // 1-255 bytes of UTF-8, not `.` or `..`, with no `/`, `\`, NUL or control character.
    fileName: string
    // When false, an existing file gives Exists.
    overwrite: boolean
    // The maximum size of the body in bytes. An absent value means no limit.
    maxBytes?: number
}

export interface DownloadResult {
    // The absolute path of the file.
    path: string
    size: number
    mimeType?: string
    // The URL of the last request, after the redirects.
    finalUrl: string
}

export interface FerrobaseDownload extends HybridObject<{ ios: 'swift'; android: 'kotlin' }> {
    readonly apiVersion: number
    // Starts a download. The id is the caller's; cancel uses it. total is -1 when the server gives no length.
    start(
        id: number,
        request: DownloadRequest,
        onProgress: (received: number, total: number) => void
    ): Promise<DownloadResult>
    // Stops the download with this id. Its promise rejects with Aborted. An unknown id does nothing.
    cancel(id: number): void
}
