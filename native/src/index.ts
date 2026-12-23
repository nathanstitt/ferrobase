// The typed getters of the hybrid objects. Each module adds its getter here (scripts/new-module.mjs).
import { NitroModules } from 'react-native-nitro-modules'
import type { FerrobaseDownload } from './specs/FerrobaseDownload.nitro.ts'
import type { FerrobaseSave } from './specs/FerrobaseSave.nitro.ts'

export type { FerrobaseDownload }

// The API version of FerrobaseDownload that this JS expects. The native code gives its own value in apiVersion.
export const ferrobaseDownloadApiVersion = 1

// The prefix keeps a JS reserved word out of the name (a module can have the name New).
let cachedFerrobaseDownload: FerrobaseDownload | undefined

// The hybrid object of FerrobaseDownload. Nitro makes it at the first call.
export function getFerrobaseDownload(): FerrobaseDownload {
    cachedFerrobaseDownload ??= NitroModules.createHybridObject<FerrobaseDownload>('FerrobaseDownload')
    return cachedFerrobaseDownload
}

export type { FerrobaseSave }

// The API version of FerrobaseSave that this JS expects. The native code gives its own value in apiVersion.
export const ferrobaseSaveApiVersion = 1

// The prefix keeps a JS reserved word out of the name (a module can have the name New).
let cachedFerrobaseSave: FerrobaseSave | undefined

// The hybrid object of FerrobaseSave. Nitro makes it at the first call.
export function getFerrobaseSave(): FerrobaseSave {
    cachedFerrobaseSave ??= NitroModules.createHybridObject<FerrobaseSave>('FerrobaseSave')
    return cachedFerrobaseSave
}
