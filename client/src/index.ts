export { ferrobaseAggregate } from './aggregate.ts'
export type { AggregateRow, FerrobaseAggregateOptions, GroupField, GroupFieldList, MeasureOf } from './aggregate.ts'
export { ferrobaseCollection, tieOf, translateLoad, translateWhere, writeMutations } from './collection.ts'
export type { FerrobaseCollectionOptions, FerrobaseRow, HandledTransaction, MutationLike, RowSchema } from './collection.ts'
export type { MutationCollection } from './restore.ts'
export { createFerrobaseCollection } from './registered.ts'
export type { FerrobaseCollection } from './registered.ts'
export {
    connect,
    DEFAULT_MAX_FRAME_BYTES,
    KEY_ADD_CHUNK,
    MAX_KEY_SET_BYTES,
    MAX_KEY_VALUES,
    MAX_WRITE_WAIT_MS,
    newWriteKey,
    PING_AFTER_MS,
    PONG_TIMEOUT_MS,
    RATE_MARGIN,
    RATE_RETRY_MS,
    RECONNECT_DELAYS_MS,
    RECONNECT_JITTER,
    STORAGE_RETRY_ATTEMPTS,
} from './connection.ts'
export type { AggregateHandlers, AggregateQuery, Connection, ConnectionStatus, ConnectOptions, KeyHandlers, KeyQuery, KeyRows, KeySubscription, SubscriptionHandlers, SubscriptionQuery, WindowEnd, WriteOptions } from './connection.ts'
// The offline write queue (sync 2c spec, section 6). The SQL adapter for native is `@ferrobase/client/sqlite-queue`, so
// that this entry loads no SQLite binding.
export { indexedDbQueue } from './idb-queue.ts'
export { memoryQueue } from './memory-queue.ts'
export { EXPIRY_MARGIN_MS, MAX_QUEUE_BYTES, MAX_QUEUE_ENTRIES, MAX_REFUSED, QUEUE_FORMAT, RATE_RETRY_MAX_MS, STALLED_AFTER, TRANSIENT_RETRY_DELAYS_MS } from './queue.ts'
export type { QueueStatus, WriteQueue } from './queue.ts'
export type { NewEntry, QueueNotice, QueueScope, QueueStorage, QueueStore, RefusedWrite, StoredEntry, StoredLimits, StoredMutation } from './queue-storage.ts'
export { FerrobaseError } from './protocol.ts'
export { newId } from './id.ts'
export { compileFilter } from './schema.ts'
export type { CollectionHandle, ExpandPath, RowRefs } from './schema.ts'
export type { AggregateFn, AggregateGroup, ErrorLimit, ExpandedNode, Expr, JsonValue, Measure, OrderTerm, Row, Scalar, ServerErrorCode, UntilValue, WriteOp } from './protocol.ts'
