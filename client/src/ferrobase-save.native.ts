import { getFerrobaseSave } from '@ferrobase/native'

// FerrobaseSave on Android and iOS: the hybrid object of @ferrobase/native. The example is a save with an empty
// path, which rejects with InvalidPath before any dialog. Task 6 replaces this file with @ferrobase/client/files.
export async function ferrobaseSaveExample(): Promise<void> {
    await getFerrobaseSave().save({ path: '', suggestedName: 'example.txt', mimeType: 'text/plain' })
}
