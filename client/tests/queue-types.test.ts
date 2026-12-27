// The types of the public API of the offline write queue (sync 2c spec, section 6). `expectTypeOf` does nothing at run
// time: `tsc` and the vitest type check read this file. The code that would open a socket is inside `typeOnly`, which is
// never called.

import { createTransaction } from '@tanstack/db'
import { describe, expectTypeOf, it } from 'vitest'
import schema from '../../example/packages/notes/schema.ts'
import {
    type Connection,
    connect,
    createFerrobaseCollection,
    EXPIRY_MARGIN_MS,
    type HandledTransaction,
    indexedDbQueue,
    MAX_QUEUE_BYTES,
    MAX_QUEUE_ENTRIES,
    MAX_REFUSED,
    memoryQueue,
    type MutationCollection,
    type MutationLike,
    type NewEntry,
    QUEUE_FORMAT,
    type QueueNotice,
    type QueueScope,
    type QueueStatus,
    type QueueStorage,
    type QueueStore,
    RATE_RETRY_MAX_MS,
    type RefusedWrite,
    STALLED_AFTER,
    type StoredEntry,
    type StoredLimits,
    type StoredMutation,
    TRANSIENT_RETRY_DELAYS_MS,
    type WriteOp,
    type WriteQueue,
    writeMutations,
} from '../src/index.ts'
import { type OpSqliteOpen, type SqlDatabase, type SqlDriver, type SqlRunner, type SqlValue, sqliteQueue, sqlQueue } from '../src/sqlite-queue.ts'
import type { Auth } from '../src/auth/index.ts'

/** Code that only the type check reads: it is not run (it would open a socket). */
function typeOnly(_code: () => void): void {}

/** The `Auth` of the app (`createAuth` of `@ferrobase/client/auth`): the queue's user comes from it. */
declare const auth: Auth

/** The two parameters of React's `useSyncExternalStore`, as React 19 declares them. */
declare function useSyncExternalStore<Snapshot>(subscribe: (onStoreChange: () => void) => () => void, getSnapshot: () => Snapshot): Snapshot

/** The `open` of `@op-engineering/op-sqlite` 18.2.5, as the facts file gives it (row S4.0). */
type Scalar = string | number | boolean | null | ArrayBuffer | ArrayBufferView
interface QueryResult {
    insertId?: number
    rowsAffected: number
    rows: Array<Record<string, Scalar>>
}
interface OpSqliteTransaction {
    execute: (query: string, params?: Scalar[]) => Promise<QueryResult>
    commit: () => QueryResult
    rollback: () => QueryResult
}
interface OpSqliteDB {
    execute: (query: string, params?: Scalar[]) => Promise<QueryResult>
    transaction: (fn: (tx: OpSqliteTransaction) => Promise<void>) => Promise<void>
    close: () => void
    delete: () => void
}
declare function opSqliteOpen(params: { name: string; location?: string; encryptionKey?: string; failOnCreate?: boolean; readOnly?: boolean }): OpSqliteDB

describe('the types of the offline write queue', () => {
    it('connect with indexedDbQueue gives a connection whose queue is a WriteQueue or undefined', () => {
        typeOnly(() => {
            const connection = connect({ url: 'wss://server.test/sync', auth, queue: indexedDbQueue() })
            expectTypeOf(connection.queue).toEqualTypeOf<WriteQueue | undefined>()
            expectTypeOf(connect({ url: 'wss://server.test/sync', auth, queue: memoryQueue() })).toEqualTypeOf<Connection>()
        })
    })

    it('status() is a QueueStatus, refused() a promise of RefusedWrite[], signOut required', () => {
        typeOnly(() => {
            const connection = connect({ url: 'wss://server.test/sync', auth, queue: indexedDbQueue() })
            const queue = connection.queue
            if (queue === undefined) return
            expectTypeOf(queue.status()).toEqualTypeOf<QueueStatus>()
            expectTypeOf(queue.refused()).toEqualTypeOf<Promise<RefusedWrite[]>>()
            expectTypeOf(connection.signOut).toEqualTypeOf<() => Promise<void>>()
        })
    })

    it('QueueStatus and RefusedWrite hold only what the spec names', () => {
        expectTypeOf<QueueStatus>().toEqualTypeOf<{
            mode: 'persistent' | 'memory'
            entries: number
            bytes: number
            stalled: { key: string; code: string; attempts: number } | null
            durable: boolean | null
        }>()
        // `field` and `reason`: the field at fault and the app's code of a refusal of protocol 6 (part 3a), when the server
        // gave them.
        expectTypeOf<RefusedWrite>().toEqualTypeOf<{
            key: string
            ops: WriteOp[]
            code: string
            message: string
            field?: string
            reason?: string
            createdAt: number
            refusedAt: number
        }>()
    })

    it('answered takes the transaction of a collection write and of createTransaction', () => {
        typeOnly(() => {
            const connection = connect({ url: 'wss://server.test/sync', auth, queue: indexedDbQueue() })
            const queue = connection.queue
            if (queue === undefined) return
            expectTypeOf(queue.answered).toEqualTypeOf<(transaction: object) => Promise<void>>()
            const notes = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
            const inserted = notes.insert({ id: 'n1', title: 'One', private: false, owner: 'u1', author: null })
            expectTypeOf(queue.answered).toBeCallableWith(inserted)
            const transaction = createTransaction({ mutationFn: writeMutations(connection) })
            expectTypeOf(queue.answered).toBeCallableWith(transaction)
        })
    })

    it('writeMutations(connection) is a mutationFn of createTransaction', () => {
        typeOnly(() => {
            const connection = connect({ url: 'wss://server.test/sync', auth })
            type MutationFn = Parameters<typeof createTransaction>[0]['mutationFn']
            expectTypeOf(writeMutations(connection)).toExtend<MutationFn>()
        })
    })

    it('the types of the return type of writeMutations are exported', () => {
        expectTypeOf(writeMutations).returns.toEqualTypeOf<(params: { transaction: HandledTransaction }) => Promise<void>>()
        expectTypeOf<HandledTransaction['mutations'][number]>().toEqualTypeOf<MutationLike>()
        expectTypeOf<MutationLike['collection']>().toEqualTypeOf<MutationCollection>()
    })

    it('status and subscribe fit useSyncExternalStore', () => {
        typeOnly(() => {
            const queue = connect({ url: 'wss://server.test/sync', auth, queue: indexedDbQueue() }).queue
            if (queue === undefined) return
            expectTypeOf(queue.subscribe).toExtend<(onChange: () => void) => () => void>()
            expectTypeOf(queue.status).toExtend<() => QueueStatus>()
            expectTypeOf(useSyncExternalStore(queue.subscribe, queue.status)).toEqualTypeOf<QueueStatus>()
        })
    })

    it('sqliteQueue takes the open of op-sqlite (row S4.0)', () => {
        typeOnly(() => {
            expectTypeOf(sqliteQueue).toBeCallableWith(opSqliteOpen)
            expectTypeOf(opSqliteOpen).toExtend<OpSqliteOpen>()
            expectTypeOf(sqliteQueue(opSqliteOpen)).toEqualTypeOf<QueueStorage>()
        })
        expectTypeOf(sqlQueue).parameter(0).toEqualTypeOf<SqlDriver>()
        expectTypeOf<SqlDriver['open']>().returns.toEqualTypeOf<Promise<SqlDatabase>>()
        expectTypeOf<SqlDatabase>().toExtend<SqlRunner>()
        expectTypeOf<SqlValue>().toEqualTypeOf<string | number | Uint8Array | null>()
    })

    it('the public storage factories take no format (the format is a seam of the tests only)', () => {
        expectTypeOf(indexedDbQueue).parameters.toEqualTypeOf<[]>()
        expectTypeOf(memoryQueue).parameters.toEqualTypeOf<[]>()
        expectTypeOf(sqlQueue).parameters.toEqualTypeOf<[driver: SqlDriver]>()
        expectTypeOf(sqliteQueue).parameters.toEqualTypeOf<[open: OpSqliteOpen, location?: string]>()
    })

    it('an object with only open is a QueueStorage', () => {
        const own = {
            open: (_scope: QueueScope, _owner: string): Promise<QueueStore> => Promise.reject(new Error('not used')),
        }
        expectTypeOf(own).toExtend<QueueStorage>()
    })

    it('the storage types and the constants', () => {
        expectTypeOf<StoredEntry>().toExtend<NewEntry>()
        expectTypeOf<QueueStore['load']>().returns.toEqualTypeOf<Promise<{ entries: StoredEntry[]; refused: RefusedWrite[]; limits: StoredLimits | null }>>()
        expectTypeOf<QueueNotice['code']>().toEqualTypeOf<'queue_unavailable' | 'queue_format' | 'queue_purged'>()
        expectTypeOf<StoredMutation['type']>().toEqualTypeOf<'insert' | 'update' | 'delete'>()
        // The constants are literal types: their values are part of the API.
        expectTypeOf<typeof MAX_QUEUE_ENTRIES>().toEqualTypeOf<10_000>()
        expectTypeOf<typeof MAX_QUEUE_BYTES>().toEqualTypeOf<67_108_864>()
        expectTypeOf<typeof MAX_REFUSED>().toEqualTypeOf<100>()
        expectTypeOf<typeof EXPIRY_MARGIN_MS>().toEqualTypeOf<3_600_000>()
        expectTypeOf<typeof STALLED_AFTER>().toEqualTypeOf<3>()
        expectTypeOf<typeof RATE_RETRY_MAX_MS>().toEqualTypeOf<30_000>()
        expectTypeOf<typeof QUEUE_FORMAT>().toEqualTypeOf<1>()
        expectTypeOf(TRANSIENT_RETRY_DELAYS_MS).toEqualTypeOf<readonly number[]>()
    })
})
