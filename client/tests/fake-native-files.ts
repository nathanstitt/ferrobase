// Fakes of the hybrid objects FerrobaseDownload and FerrobaseSave of @ferrobase/native, for the tests of
// src/files-native-core.ts. They have the types of the interfaces there, which e2e-native/fixture/tsconfig.files.json
// checks against the specs. Each start and each save waits until the test settles it.

import type {
    NativeDownload,
    NativeDownloadRequest,
    NativeDownloadResult,
    NativeFilesDeps,
    NativeSave,
    NativeSaveRequest,
    NativeSaveResult,
} from '../src/files-native-core.ts'

export interface FakeStart {
    id: number
    request: NativeDownloadRequest
    onProgress: (received: number, total: number) => void
    resolve: (result: NativeDownloadResult) => void
    reject: (error: unknown) => void
}

export interface FakeSaveCall {
    request: NativeSaveRequest
    resolve: (result: NativeSaveResult) => void
    reject: (error: unknown) => void
}

export interface FakeNativeFiles {
    deps: NativeFilesDeps
    download: NativeDownload & { apiVersion: number }
    save: NativeSave & { apiVersion: number }
    starts: FakeStart[]
    cancels: number[]
    saves: FakeSaveCall[]
    /** How many times each getter ran. */
    loads: { download: number; save: number }
    /** Resolves with the start of this index (0 = the first) when it comes. */
    started: (index: number) => Promise<FakeStart>
    /** Resolves with the save call of this index when it comes. */
    saved: (index: number) => Promise<FakeSaveCall>
}

// A list that resolves the waits for an index when its item comes.
function waitable<T>(): { items: T[]; push: (item: T) => void; at: (index: number) => Promise<T> } {
    const items: T[] = []
    const waits: { index: number; resolve: (item: T) => void }[] = []
    return {
        items,
        push(item) {
            items.push(item)
            for (const wait of waits.filter((w) => w.index < items.length)) {
                waits.splice(waits.indexOf(wait), 1)
                wait.resolve(items[wait.index] as T)
            }
        },
        at(index) {
            if (index < items.length) return Promise.resolve(items[index] as T)
            return new Promise((resolve) => waits.push({ index, resolve }))
        },
    }
}

/** The fakes. `linked: false` makes each getter throw, as a binary without the module does. */
export function fakeNativeFiles(options: { linked?: boolean } = {}): FakeNativeFiles {
    const starts = waitable<FakeStart>()
    const cancels: number[] = []
    const saves = waitable<FakeSaveCall>()
    const loads = { download: 0, save: 0 }
    const download = {
        apiVersion: 1,
        start(id: number, request: NativeDownloadRequest, onProgress: (received: number, total: number) => void) {
            return new Promise<NativeDownloadResult>((resolve, reject) => {
                starts.push({ id, request, onProgress, resolve, reject })
            })
        },
        // As the native module: the promise of the download rejects with Aborted.
        cancel(id: number) {
            cancels.push(id)
            starts.items.find((start) => start.id === id)?.reject(new Error('Aborted: the download was cancelled'))
        },
    }
    const save = {
        apiVersion: 1,
        save(request: NativeSaveRequest) {
            return new Promise<NativeSaveResult>((resolve, reject) => {
                saves.push({ request, resolve, reject })
            })
        },
    }
    const unlinked = (name: string) =>
        new Error(`Failed to create HybridObject "${name}": no HybridObject with this name is registered`)
    const deps: NativeFilesDeps = {
        download: () => {
            loads.download += 1
            if (options.linked === false) throw unlinked('FerrobaseDownload')
            return download
        },
        save: () => {
            loads.save += 1
            if (options.linked === false) throw unlinked('FerrobaseSave')
            return save
        },
        downloadApiVersion: 1,
        saveApiVersion: 1,
    }
    return {
        deps,
        download,
        save,
        starts: starts.items,
        cancels,
        saves: saves.items,
        loads,
        started: starts.at,
        saved: saves.at,
    }
}
