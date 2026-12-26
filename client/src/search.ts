// A live full-text search as a read-only TanStack DB collection (1d spec sections 8, 10 and 11).
//
// It depends on the facts of TanStack DB that `aggregate.ts` lists (a collection with no write handler is read-only;
// `markReady`, `fail`, `reportError` and `reportHealthy` (`collection.ts`, answer 2); one synced commit is one batch for a subscriber), and on fact N4 (Task 5,
// tests/search-facts.test.ts): the options carry `utils` with their type, `utils` reaches the running sync, and a sync can
// replace every row in one transaction after ready.

import type { CollectionConfig, UtilsRecord } from '@tanstack/db'
import type { FerrobaseRow } from './collection.ts'
import type { Connection, SubscriptionHandlers, SubscriptionQuery } from './connection.ts'
import { type ExpandedNode, FerrobaseError, type OrderTerm, type Row, type SearchSpec, type UntilValue } from './protocol.ts'
import { type CollectionHandle, compileFilter, type FieldsOf, type FilterExpr, type KindOf, type RowRefs, type SearchFieldsOf, type SentFieldsOf } from './schema.ts'

/** The most bytes of UTF-8 of a search text (spec section 8.1); the server has the same limit. */
export const MAX_SEARCH_TEXT_BYTES = 256
/** The most snippets of a search. */
export const MAX_SNIPPETS = 2
/** The most tokens of one snippet (the limit of FTS5). */
export const MAX_SNIPPET_TOKENS = 64
/** The `limit` of a search that gives none (plan ruling E). */
export const DEFAULT_SEARCH_LIMIT = 50

/** The largest `limit` of an ordered `sub` (the server's `MAX_LIMIT`). */
const MAX_LIMIT = 1000

/** The NUL character, which a search text cannot hold. */
const NUL = String.fromCodePoint(0)

/**
 * The code points of white space as the server reads it: Rust's `char::is_whitespace` (Unicode White_Space). JavaScript's
 * `\s` differs: it has U+FEFF and lacks U+0085.
 */
const WHITE_SPACE: ReadonlySet<number> = new Set([
    0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x20, 0x85, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004, 0x2005, 0x2006, 0x2007, 0x2008,
    0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
])

function isWhite(char: string | undefined): boolean {
    return char !== undefined && WHITE_SPACE.has(char.codePointAt(0) ?? -1)
}

/**
 * True when the text has a term (spec section 8.2): a piece that is not an excluded term. The server reads the text the
 * same way (`read_text`): pieces are cut at white space; a double quote starts a quoted piece up to the next double quote
 * or the end; a `-` before another character that is not white space excludes the piece after it; an empty piece is
 * none. A piece of any characters counts, also one of only punctuation or only emoji.
 */
export function hasTerm(text: string): boolean {
    const chars = [...text]
    let at = 0
    while (at < chars.length) {
        while (at < chars.length && isWhite(chars[at])) {
            at += 1
        }
        if (at >= chars.length) {
            return false
        }
        const next = chars[at + 1]
        const excluded = chars[at] === '-' && next !== undefined && !isWhite(next)
        if (excluded) {
            at += 1
        }
        let length = 0
        if (chars[at] === '"') {
            at += 1
            while (at < chars.length && chars[at] !== '"') {
                at += 1
                length += 1
            }
            // The closing quote.
            at += 1
        } else {
            while (at < chars.length && !isWhite(chars[at]) && (length === 0 || chars[at] !== '"')) {
                at += 1
                length += 1
            }
        }
        if (length > 0 && !excluded) {
            return true
        }
    }
    return false
}

/** What `utils` of a search collection gives (fact N4). */
export interface SearchUtils extends UtilsRecord {
    /**
     * Searches for another text: the rows of the old text stay until the rows of the new one replace them, in one
     * transaction. The promise resolves when the rows of the newest text are in the store; it rejects when the server
     * refuses the newest text (the rows of the old text stay). A call that a later call replaced settles with the later
     * one: it resolves or rejects as the newest text does. Throws `invalid_search` at once for a text that the server
     * would refuse (more than 256 bytes, a NUL).
     */
    search: (text: string) => Promise<void>
    /** The terms that the server ignored in the text of the rows in the store (the snapshot's `ignored`, spec 8.2); empty when none. */
    ignored: () => readonly string[]
}

/** A row of a search collection: a row of the collection, with the parts of its snippets under `_snippets` (spec 8.6). */
export type SearchRow<C extends CollectionHandle, S extends string = never> = FerrobaseRow<C> & { readonly _snippets?: { readonly [K in S]?: readonly string[] } }

/**
 * `id` and each field that is not a json field and not a derived field. The server checks the rest of the order
 * (`invalid_order`).
 */
export type SearchOrderField<C extends CollectionHandle> =
    | 'id'
    | { [K in Extract<keyof SentFieldsOf<C>, string>]: KindOf<FieldsOf<C>[K]> extends 'json' ? never : K }[Extract<keyof SentFieldsOf<C>, string>]

/** One term of the order of a search; a term with no `nulls` is sent with `nulls: 'last'`. */
export interface SearchOrderTerm<C extends CollectionHandle> {
    field: SearchOrderField<C>
    direction: 'asc' | 'desc'
    nulls?: 'first' | 'last'
}

/** The options of `ferrobaseSearch`. */
export interface FerrobaseSearchOptions<C extends CollectionHandle, S extends SearchFieldsOf<C> = never> {
    connection: Connection
    /** The package that declares the collection, as its directory under `packages/`. Left out for a core collection. */
    package?: string
    /** A handle whose collection declares `search`; any other handle is a type error. */
    collection: C & ([SearchFieldsOf<C>] extends [never] ? { readonly 'the collection declares no search': never } : unknown)
    /** The first text. A text with no term (`hasTerm`) sends nothing: the collection is empty. */
    text: string
    /** The last term is a prefix (spec 8.2). */
    prefix?: boolean
    /** The fields to search: 1 or more fields of the index, each one time. Left out: every field of the index. */
    fields?: readonly [SearchFieldsOf<C>, ...SearchFieldsOf<C>[]]
    /** A filter beside the search, with the filter builder of `@ferrobase/client/schema`. */
    where?: (row: RowRefs<C>) => FilterExpr
    /** The order of the rows. Default: `id` descending (a ULID: newest first). */
    orderBy?: readonly SearchOrderTerm<C>[]
    /** The most rows (1 to 1000). Default: `DEFAULT_SEARCH_LIMIT`. */
    limit?: number
    /** At most 2 snippets: a field of the index and its tokens (1 to 64). */
    snippets?: readonly { readonly field: S; readonly tokens: number }[]
}

/** The text of an `invalid_search` refusal. No message holds the search text. */
function invalid(reason: string): FerrobaseError {
    return new FerrobaseError('invalid_search', `invalid search: ${reason}`)
}

const LONE_SURROGATE = /[\uD800-\uDFFF]/u

/** Throws `invalid_search` for a text that the server would refuse. */
function checkText(text: string) {
    // A lone surrogate has no UTF-8 form: the server would refuse the whole frame (`invalid_message`). With the `u` flag a
    // pair is one code point above U+FFFF, so only a lone surrogate matches (as `!isWellFormed()`, which the lib target
    // ES2022 does not declare and not every JS engine of React Native has).
    if (LONE_SURROGATE.test(text)) {
        throw invalid('the search text holds a lone surrogate, which is not text')
    }
    if (new TextEncoder().encode(text).length > MAX_SEARCH_TEXT_BYTES) {
        throw invalid(`the search text is longer than ${MAX_SEARCH_TEXT_BYTES} bytes`)
    }
    if (text.includes(NUL)) {
        throw invalid('the search text holds a NUL character')
    }
}

/** Throws `invalid_search` for a name that is not a field of the index, or that is there two times. */
function checkNames(names: readonly string[], index: readonly string[]) {
    const seen = new Set<string>()
    for (const name of names) {
        if (!index.includes(name)) {
            throw invalid(`"${name}" is not a field of the search index`)
        }
        if (seen.has(name)) {
            throw invalid(`the field "${name}" is given more than once`)
        }
        seen.add(name)
    }
}

/** Two rows with the same content: the JSON of a row from the server has its keys in one order. */
function sameRow(a: Row, b: Row): boolean {
    return JSON.stringify(a) === JSON.stringify(b)
}

/** One subscription of a text, with the callers of `utils.search` that wait for its rows. */
interface Asked {
    text: string
    end: (() => void) | null
    waiting: { resolve: () => void; reject: (error: FerrobaseError) => void }[]
}

/** What `utils` reaches: the running sync, or none while the collection is not synced. */
interface Running {
    search: (text: string) => Promise<void>
}

/**
 * The options of a read-only TanStack DB collection of the rows of a live search:
 * `createCollection(ferrobaseSearch({ connection, package: 'notes', collection: schema.notes, text: 'fox' }))`.
 *
 * The collection is eager. Its sync sends a `sub` with `search`, calls `markReady()` after the first snapshot, applies the
 * changes of the live subscription, and ends it when TanStack DB cleans the collection up. `utils.search(text)` changes
 * the text with no empty state in between; `utils.ignored()` gives the terms that the server ignored.
 *
 * A refusal of the first `sub` makes the status `error`. An error of the live search after the first ready goes to
 * `health.failureReason`, and the rows stay; it clears when the rows of another text replace them (or a text with no
 * term empties the collection), and a later error replaces it. `too_many_rows` with the limit `search` comes on the same
 * paths: the adapter never sends the same `sub` again, as only another text can pass the budget.
 *
 * Throws `invalid_search` for options that the server would refuse (see the checks of spec section 15), before anything
 * is sent, and `unsupported_expression` or `invalid_expression` for a `where` that cannot be sent.
 */
export function ferrobaseSearch<C extends CollectionHandle, const S extends SearchFieldsOf<C> = never>(
    options: FerrobaseSearchOptions<C, S>
): CollectionConfig<SearchRow<C, S>, string, never, SearchUtils> & { utils: SearchUtils } {
    const { connection, collection: handle } = options
    type T = SearchRow<C, S>
    const address = options.package === undefined ? handle.name : `${options.package}/${handle.name}`
    if (handle.compiled.search === undefined) {
        throw invalid(`the collection "${address}" has no search index`)
    }
    const index = handle.compiled.search.fields
    checkText(options.text)
    const fields: string[] | undefined = options.fields === undefined ? undefined : [...options.fields]
    if (fields !== undefined) {
        if (fields.length === 0) {
            throw invalid('fields cannot be empty; leave the key out to search every field of the index')
        }
        checkNames(fields, index)
    }
    const snippets = options.snippets === undefined ? undefined : options.snippets.map((snippet) => ({ field: String(snippet.field), tokens: snippet.tokens }))
    if (snippets !== undefined) {
        if (snippets.length > MAX_SNIPPETS) {
            throw invalid(`a search has at most ${MAX_SNIPPETS} snippets`)
        }
        checkNames(
            snippets.map((snippet) => snippet.field),
            index
        )
        for (const { field, tokens } of snippets) {
            if (!Number.isInteger(tokens) || tokens < 1 || tokens > MAX_SNIPPET_TOKENS) {
                throw invalid(`the snippet of "${field}" asks for ${tokens} tokens; the range is 1 to ${MAX_SNIPPET_TOKENS}`)
            }
        }
    }
    const limit = options.limit ?? DEFAULT_SEARCH_LIMIT
    if (!Number.isInteger(limit) || limit < 1 || limit > MAX_LIMIT) {
        throw invalid(`the limit must be 1 to ${MAX_LIMIT}`)
    }
    const where = options.where === undefined ? null : compileFilter(handle, options.where)
    const orderBy: OrderTerm[] = (options.orderBy ?? [{ field: 'id', direction: 'desc' }]).map((term) => ({
        field: term.field,
        direction: term.direction,
        nulls: term.nulls ?? 'last',
    }))
    const prefix = options.prefix
    // The `search` of a `sub`: a key that is not given is left out (the server refuses an explicit null).
    function specOf(text: string): SearchSpec {
        const spec: SearchSpec = { text }
        if (prefix !== undefined) {
            spec.prefix = prefix
        }
        if (fields !== undefined) {
            spec.fields = fields
        }
        if (snippets !== undefined) {
            spec.snippets = snippets
        }
        return spec
    }

    let running: Running | null = null
    let ignored: readonly string[] = []
    // The text of the shown rows. A sync after a cleanup starts with it, not with `options.text`.
    let shownText = options.text
    const utils: SearchUtils = {
        search: (text) => {
            checkText(text)
            if (running === null) {
                return Promise.reject(new FerrobaseError('offline', 'The search collection does not run: preload it first'))
            }
            return running.search(text)
        },
        ignored: () => ignored,
    }

    return {
        getKey: (row) => row.id,
        syncMode: 'eager',
        utils,
        sync: {
            rowUpdateMode: 'full',
            sync: ({ begin, write, commit, markReady, reportError, reportHealthy, fail }) => {
                // The rows that this sync wrote to the store, by id.
                let held = new Map<string, Row>()
                let isReady = false
                let failed = false
                // The error in `health.failureReason`: the end of the live search of the shown text. One at a time.
                let reported: FerrobaseError | null = null
                // The subscription whose rows are shown, and the newest one that waits for its first snapshot (the
                // first text is pending until its snapshot).
                let current: Asked | null = null
                let pending: Asked | null = null

                // Brings the store from `held` to `next` in ONE transaction (as `aggregate.ts` does): delete the ids that
                // `next` lacks, insert the new ones, update the changed ones, and leave the others alone.
                function replace(next: Map<string, Row>) {
                    const deletes = [...held.keys()].filter((id) => !next.has(id))
                    const changes = [...next].filter(([id, row]) => {
                        const old = held.get(id)
                        return old === undefined || !sameRow(old, row)
                    })
                    if (deletes.length > 0 || changes.length > 0) {
                        begin()
                        try {
                            for (const key of deletes) {
                                write({ type: 'delete', key })
                            }
                            for (const [id, row] of changes) {
                                write({ type: held.has(id) ? 'update' : 'insert', value: row as unknown as T })
                            }
                        } catch (error) {
                            const abandon = new AbortController()
                            abandon.abort()
                            void Promise.resolve(commit(abandon.signal)).catch(() => undefined)
                            throw error
                        }
                        commit()
                    }
                    held = next
                }

                function ready() {
                    if (!isReady) {
                        isReady = true
                        markReady()
                    }
                }

                // The shown rows are current again (the rows of a new text, or no search): the problem of the old
                // text is over.
                function healthy() {
                    if (reported !== null) {
                        const over = reported
                        reported = null
                        reportHealthy(over)
                    }
                }

                // Ends the subscription of `asked` on the connection (`unsub`), once.
                function end(asked: Asked | null) {
                    const ending = asked?.end
                    if (asked) {
                        asked.end = null
                    }
                    ending?.()
                }

                function settle(asked: Asked, error?: FerrobaseError) {
                    for (const waiter of asked.waiting.splice(0)) {
                        if (error === undefined) {
                            waiter.resolve()
                        } else {
                            waiter.reject(error)
                        }
                    }
                }

                // A refusal of `asked` by the server (or by the connection, before it sent anything). The subscription is
                // over: it is not sent again.
                function refused(asked: Asked, error: FerrobaseError) {
                    asked.end = null
                    if (asked === pending) {
                        pending = null
                        settle(asked, error)
                        if (!isReady && !failed && error.code === 'closed') {
                            // The app closed the connection (2c spec correction 32): the collection is ready with no rows
                            // and no error. A failed first load fails its live queries, and TanStack DB logs each one.
                            failed = true
                            ready()
                        } else if (!isReady && !failed) {
                            // The first text was refused: the collection has no rows and never will.
                            failed = true
                            fail(error)
                        }
                        return
                    }
                    if (asked === current) {
                        current = null
                        if (isReady) {
                            // The server ended the live search: the rows stay (stale), and the health shows why until
                            // the rows of another text replace them.
                            healthy()
                            reported = error
                            reportError(error)
                        } else if (!failed) {
                            failed = true
                            fail(error)
                        }
                    }
                }

                function handlersOf(asked: Asked): SubscriptionHandlers {
                    const live = () => asked === current
                    const apply = (rows: Row[], names: readonly string[] | undefined) => {
                        replace(new Map(rows.map((row) => [String(row.id), row])))
                        ignored = names ?? []
                    }
                    return {
                        onSnapshot: (rows: Row[], _until?: UntilValue, _expanded?: ExpandedNode[], _seq?: number, names?: readonly string[]) => {
                            if (failed) {
                                return
                            }
                            if (asked === pending) {
                                // The newest text: its rows replace the shown rows, then the old subscription ends.
                                apply(rows, names)
                                shownText = asked.text
                                const old = current
                                current = asked
                                pending = null
                                end(old)
                                ready()
                                healthy()
                                settle(asked)
                            } else if (live()) {
                                // After a reconnect: the snapshot replaces the rows by a diff.
                                apply(rows, names)
                            }
                        },
                        onDelta: (rows: Row[], deletes: string[]) => {
                            // The server answers a search with a snapshot only; a delta is still applied as it says.
                            if (live()) {
                                const next = new Map(held)
                                for (const id of deletes) {
                                    next.delete(id)
                                }
                                for (const row of rows) {
                                    next.set(String(row.id), row)
                                }
                                replace(next)
                            }
                        },
                        onInsert: (row: Row) => {
                            if (live()) {
                                replace(new Map(held).set(String(row.id), row))
                            }
                        },
                        onUpdate: (row: Row) => {
                            if (live()) {
                                replace(new Map(held).set(String(row.id), row))
                            }
                        },
                        onDelete: (id: string) => {
                            if (live()) {
                                const next = new Map(held)
                                next.delete(id)
                                replace(next)
                            }
                        },
                        onError: (error: FerrobaseError) => refused(asked, error),
                    }
                }

                function subscribe(text: string): Asked {
                    const asked: Asked = { text, end: null, waiting: [] }
                    const query: SubscriptionQuery = { where, orderBy, limit, search: specOf(text) }
                    try {
                        asked.end = connection.subscribe(address, query, handlersOf(asked))
                    } catch (cause) {
                        // The connection checks a search query too (`invalid_search`); the options passed the same checks,
                        // but a refusal there is still a refusal of this text.
                        const error = cause instanceof FerrobaseError ? cause : new FerrobaseError('invalid_search', 'invalid search: the connection refused the query')
                        queueMicrotask(() => refused(asked, error))
                    }
                    return asked
                }

                // Asks for `text`. A text with no term sends nothing: the rows go, and the subscriptions end.
                function ask(text: string): Promise<void> {
                    const replaced = pending
                    if (!hasTerm(text)) {
                        pending = null
                        end(replaced)
                        end(current)
                        current = null
                        replace(new Map())
                        ignored = []
                        shownText = text
                        ready()
                        healthy()
                        if (replaced) {
                            settle(replaced)
                        }
                        return Promise.resolve()
                    }
                    const asked = subscribe(text)
                    pending = asked
                    if (replaced) {
                        // A call that a later call replaced resolves with it.
                        end(replaced)
                        asked.waiting.push(...replaced.waiting.splice(0))
                    }
                    return new Promise((resolve, reject) => {
                        asked.waiting.push({ resolve, reject })
                    })
                }

                const run: Running = {
                    search: (text) => {
                        if (failed) {
                            return Promise.reject(new FerrobaseError('offline', 'The search collection failed: clean it up and preload it again'))
                        }
                        return ask(text)
                    },
                }
                running = run
                ignored = []
                // The first text: `options.text`, or after a cleanup the text of the rows that were shown. A refusal of it
                // goes to `fail`: this promise has no caller.
                ask(shownText).catch(() => undefined)

                return {
                    cleanup: () => {
                        if (running === run) {
                            running = null
                        }
                        const closed = new FerrobaseError('offline', 'The search collection was cleaned up')
                        for (const asked of [pending, current]) {
                            end(asked)
                            if (asked) {
                                settle(asked, closed)
                            }
                        }
                        pending = null
                        current = null
                        held = new Map()
                    },
                }
            },
        },
    }
}
