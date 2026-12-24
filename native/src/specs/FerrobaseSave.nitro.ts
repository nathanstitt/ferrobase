import type { HybridObject } from 'react-native-nitro-modules'

// The Nitro spec of FerrobaseSave. nitrogen makes the C++, Kotlin and Swift specs from it (nitrogen/generated).
// Add a value to apiVersion when the API changes: in the spec, the Kotlin and Swift code, src/index.ts, and
// SAVE_API_VERSION in client/src/files.native.ts.
//
// A save shows the system save dialog for one file of the app. The user selects the place, and the file is copied
// there. JS can give only a file below the cache or the documents directory of the app (S3). When the user cancels,
// the promise resolves with saved false: a cancel is not an error. A failed save rejects with the message
// `<Code>: <text>`. The codes:
// - InvalidPath: the path is not a regular file strictly below the cache or the documents directory, after the
//   symbolic links are resolved; or it is a part file of a download (`*.ferrobase-part`).
// - InvalidRequest: the suggested name or the MIME type breaks its rule.
// - Busy: a save dialog is open.
// - Io: a local file error, or the copy to the selected place failed. On Android, the new document is then deleted.
// - Unsupported: the platform cannot show the dialog (Android: no React context, no current activity, or the
//   activity stopped while the dialog was open; iOS: no foreground window scene or no view controller to present
//   from).
// There is no cancel API, so there is no Aborted code.
// Platform differences:
// - Android copies the file to the URI that the user selects (a content: URI). iOS gives the file to the system,
//   which copies it; the uri is the URL that the system gives (a file: URL).
// - On Android, the dialog shows the MIME type and the suggested name. iOS shows the suggested name; it does not use
//   the MIME type.

export interface SaveRequest {
    // The absolute path of the file, as FerrobaseDownload gives it.
    path: string
    // The name that the dialog shows first: 1-255 bytes of UTF-8, with no `/`, `\`, NUL or control character.
    suggestedName: string
    // A `type/subtype` MIME type of RFC 6838 characters, at most 127 characters.
    mimeType: string
}

export interface SaveResult {
    // False when the user cancelled.
    saved: boolean
    // The place of the copy, when saved is true.
    uri?: string
}

export interface FerrobaseSave extends HybridObject<{ ios: 'swift'; android: 'kotlin' }> {
    readonly apiVersion: number
    // Shows the save dialog. Only one dialog at a time: a second call while one is open rejects with Busy.
    save(request: SaveRequest): Promise<SaveResult>
}
