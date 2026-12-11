import { sqliteQueue } from '@ferrobase/client/sqlite-queue'
import { open } from '@op-engineering/op-sqlite'

/**
 * The storage of the offline write queue on native: SQLite through op-sqlite (a native app has no IndexedDB; with it the
 * queue would run in memory mode). op-sqlite 18.2.5 is the version that One bundles: the app's JavaScript and the
 * binary's native code must be the same version.
 */
export const queueStorage = sqliteQueue(open)
