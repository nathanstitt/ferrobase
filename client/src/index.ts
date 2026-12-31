export { ferrobaseAggregate } from './aggregate.ts'
export type { AggregateRow, FerrobaseAggregateOptions, GroupField, GroupFieldList, MeasureOf } from './aggregate.ts'
export { ferrobaseCollection, tieOf, translateLoad, translateWhere, writeMutations } from './collection.ts'
export type { FerrobaseCollectionOptions, FerrobaseRow, HandledTransaction, MutationLike, RowSchema } from './collection.ts'
export type { MutationCollection } from './restore.ts'
export { DEFAULT_SEARCH_LIMIT, ferrobaseSearch, hasTerm, MAX_SEARCH_TEXT_BYTES, MAX_SNIPPET_TOKENS, MAX_SNIPPETS } from './search.ts'
export type { FerrobaseSearchOptions, SearchOrderField, SearchOrderTerm, SearchRow, SearchUtils } from './search.ts'
export { createFerrobaseCollection } from './registered.ts'
export type { FerrobaseCollection } from './registered.ts'
export {
    CALL_WAIT_MS_MARGIN,
    callWaitMs,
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
    READ_ONLY_RETRY_MS,
    RECONNECT_DELAYS_MS,
    RECONNECT_JITTER,
    RECONNECT_NOW_GAP_MS,
    SESSION_CHANGED_JITTER_MS,
    STORAGE_RETRY_ATTEMPTS,
} from './connection.ts'
// Channels (protocol 8, sync 2d spec section 9): `connection.channel()`.
export { MAX_CHANNEL_MESSAGE_BYTES, PUBLISH_ERROR_CODES } from './channel.ts'
export type { ChannelHandle, ChannelHandlers, ChannelMessage } from './channel.ts'
// Change signals (protocol 9): `connection.watch()`.
export type { WatchHandlers } from './watch.ts'
export type { RefusedWatch } from './protocol.ts'
export type { AggregateHandlers, AggregateQuery, ConnectBase, Connection, ConnectionStatus, ConnectOptions, TokenSource, KeyHandlers, KeyQuery, KeyRows, KeySubscription, SubscriptionHandlers, SubscriptionQuery, WindowEnd, WriteOptions } from './connection.ts'
// The offline write queue (sync 2c spec, section 6). The SQL adapter for native is `@ferrobase/client/sqlite-queue`, so
// that this entry loads no SQLite binding.
export { indexedDbQueue } from './idb-queue.ts'
export { memoryQueue } from './memory-queue.ts'
export { EXPIRY_MARGIN_MS, MAX_QUEUE_BYTES, MAX_QUEUE_ENTRIES, MAX_REFUSED, QUEUE_FORMAT, RATE_RETRY_MAX_MS, STALLED_AFTER, TRANSIENT_RETRY_DELAYS_MS } from './queue.ts'
export type { QueueStatus, WriteQueue } from './queue.ts'
export type { NewEntry, QueueNotice, QueueScope, QueueStorage, QueueStore, RefusedWrite, StoredEntry, StoredLimits, StoredMutation } from './queue-storage.ts'
// A package import: a native build picks `dev-server.native.ts` (the `react-native` condition), the web and Node `dev-server.ts`.
export { devServerUrl, fromBundleOrigin } from '#dev-server'
export type { DevServerUrl } from '#dev-server'
export { FerrobaseError } from './protocol.ts'
export { newId } from './id.ts'
export { compileFilter } from './schema.ts'
export type { CollectionHandle, ExpandPath, RowRefs } from './schema.ts'
export type {
    AggregateFn,
    AggregateGroup,
    ErrorLimit,
    ExpandedNode,
    Expr,
    JsonValue,
    Measure,
    OrderTerm,
    Row,
    Scalar,
    SearchSpec,
    ServerErrorCode,
    SnippetSpec,
    UntilValue,
    WriteOp,
} from './protocol.ts'
