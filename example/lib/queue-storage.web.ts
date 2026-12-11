import { indexedDbQueue } from '@ferrobase/client'

/** The storage of the offline write queue on the web: IndexedDB. `queue-storage.native.ts` is the native one. */
export const queueStorage = indexedDbQueue()
