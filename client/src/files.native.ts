// `@ferrobase/client/files` for React Native: downloadToFile and saveFile on the hybrid objects FerrobaseDownload and
// FerrobaseSave of @ferrobase/native (files-native-core.ts). The client's tsc does not check this file (it has no
// @ferrobase/native); e2e-native/fixture/tsconfig.files.json checks it against the types of @ferrobase/native and
// React Native. The web file is files.ts.
import { type FerrobaseDownload, type FerrobaseSave, getFerrobaseDownload, getFerrobaseSave } from '@ferrobase/native'
import {
    createNativeFiles,
    type NativeDownload,
    type NativeDownloadRequest,
    type NativeDownloadResult,
    type NativeSave,
    type NativeSaveRequest,
    type NativeSaveResult,
} from './files-native-core.ts'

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

// The API versions of the native modules that this JS needs. A dev binary that the dev server gives newer JS has an
// older native module: the check gives ApiVersion, not a wrong call.
const DOWNLOAD_API_VERSION = 1
const SAVE_API_VERSION = 1

// The interfaces of files-native-core.ts must be the same as the specs, so that the fakes of the tests
// (tests/fake-native-files.ts) have the shape of the real objects. Each line fails tsc when a spec changes.
type Same<A, B> = [A] extends [B] ? ([B] extends [A] ? true : false) : false
type Check<T extends true> = T
export type SpecChecks = [
    Check<Same<Parameters<FerrobaseDownload['start']>, Parameters<NativeDownload['start']>>>,
    Check<Same<Parameters<FerrobaseDownload['start']>[1], NativeDownloadRequest>>,
    Check<Same<Awaited<ReturnType<FerrobaseDownload['start']>>, NativeDownloadResult>>,
    Check<Same<Parameters<FerrobaseDownload['cancel']>, Parameters<NativeDownload['cancel']>>>,
    Check<Same<FerrobaseDownload['apiVersion'], NativeDownload['apiVersion']>>,
    Check<Same<Parameters<FerrobaseSave['save']>[0], NativeSaveRequest>>,
    Check<Same<Awaited<ReturnType<FerrobaseSave['save']>>, NativeSaveResult>>,
    Check<Same<FerrobaseSave['apiVersion'], NativeSave['apiVersion']>>,
]

const files = createNativeFiles({
    download: getFerrobaseDownload,
    save: getFerrobaseSave,
    downloadApiVersion: DOWNLOAD_API_VERSION,
    saveApiVersion: SAVE_API_VERSION,
})

/**
 * Downloads a URL to `<dir>/<fileName>` of the app (cache or documents) and gives its absolute path. The bytes go to a
 * part file first, then a rename gives the file. A redirect to another origin drops all the headers of the caller; a
 * redirect from https to http fails; no cookies are sent or stored.
 */
export const downloadToFile = files.downloadToFile

/** Shows the system save dialog for a file that downloadToFile gave. A cancel gives `{ saved: false }`. */
export const saveFile = files.saveFile
