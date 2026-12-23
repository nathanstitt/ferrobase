// The core of the updates module (`@ferrobase/client/updates`): the steps "At start" of section 11 of the spec
// docs/specs/2026-12-07-build-5c-ota-design.md. It imports no other module: the native file gives it One's `Updates`
// object, the file API and the clock (UpdatesDeps), so an app that imports only the updates module gets no
// `@tanstack/db`, and the tests give it a fake.

export const CHECK_GATE_MS = 3000
export const CHECK_INTERVAL_MS = 900_000
/** A failed check is tried again at most once in this time, at a foreground (review 18, item 4). */
export const RETRY_MS = 60_000
/** The file in the documents directory that holds the update URL; the launcher reads it at each start. */
export const URL_FILE = 'ferrobase-updates-url'
/** The file of the module: the last current pair (URL and update id) and the id of the last reload. */
export const STATE_FILE = 'ferrobase-updates-state'
export const DEFAULT_CHANNEL = 'production'

export type RefusalReason = 'update_app' | 'no_update' | 'bad_update' | 'server_error'
export type UpdateState =
    | { status: 'disabled' }
    | { status: 'no-server' }
    | { status: 'current'; updateId: string }
    | { status: 'staged'; updateId: string }
    | { status: 'offline'; code: string; usable: boolean }
    // `stale`: the sync server refused the bundle that runs (close 4005) and the update that it names is refused on this
    // device: the app waits for the operator (stateAfterStale).
    | { status: 'refused'; reason: RefusalReason; message: string; httpStatus?: number; stale?: true }

export type Manifest = { id: string }
export interface NativeUpdates {
    readonly isEnabled: boolean
    readonly updateId: string | null
    readonly isEmbeddedLaunch: boolean
    readonly runtimeVersion: string | null
    check(): Promise<{ type: 'none' } | { type: 'available'; manifest: Manifest }>
    fetch(): Promise<{ type: 'none' } | { type: 'fetched'; manifest: Manifest }>
    reload(): Promise<void>
}
export interface UpdatesDeps {
    native: NativeUpdates
    /** The text of a file in the documents directory; undefined when it is absent. */
    readFile(name: string): Promise<string | undefined>
    writeFile(name: string, text: string): Promise<void>
    bytecodeVersion: number | undefined
    /** A monotonic clock in ms (the native file gives the host's time since boot): a change of the wall clock does not move it. */
    now(): number
    /**
     * The wall clock in ms (`Date.now()`). The monotonic clock can stop while the phone sleeps (Android), so an interval
     * has passed when either clock moved forward by it; a wall clock that steps back is ignored (review 19).
     */
    wallNow(): number
    log(line: string): void
    /** Calls `fire` one time after `ms`; the result cancels it. */
    timer(ms: number, fire: () => void): () => void
    /** Calls `listener` each time the app comes to the foreground; the result stops it. */
    onForeground(listener: () => void): () => void
}
/** A time of the two clocks of UpdatesDeps. */
interface Stamp {
    mono: number
    wall: number
}
export interface Running {
    updateId: string
    embedded: boolean
    fingerprint: string
    bytecodeVersion: number
}
export interface Updates {
    /**
     * Connects to `server` (and `channel`) and runs the steps "At start". Call it only for a server that the user chose
     * or confirmed: a link gives a pending request (parseConnectLink) that the app must show to the user first (spec 11
     * and 13). `allowPunycode`: the app allows a host with a punycode label (`xn--`).
     */
    connectUpdates(options: ConnectOptions): Promise<UpdateState>
    /**
     * The steps "At start": a fetched update is started at once (`reload()`). During a check that is in flight it gives
     * that check's result; a check at run time stages a fetched update (`staged`), and the shell calls `applyUpdate`.
     */
    checkUpdates(): Promise<UpdateState>
    /**
     * The `onStale` of a native app (the server closed the sync connection with 4005): checkUpdates, then
     * stateAfterStale. A refused update gives the state `refused` with `stale: true` ("wait"), not "update".
     */
    checkAfterStale(): Promise<UpdateState>
    /** `reload()` onto the update when the state is `staged`; else nothing. */
    applyUpdate(): Promise<void>
    disconnectUpdates(): Promise<void>
    readonly running: Running
    /** The state for the app shell at start: the result of the check, or after CHECK_GATE_MS the state `offline` (code `E_UPDATES_GATE`); the check goes on. */
    startGate(): Promise<UpdateState>
    /** The last state (`offline` with the code `E_UPDATES_NOT_CHECKED` before the first check). */
    state(): UpdateState
    /** Calls `listener` at each change of the state; the result stops it. */
    subscribe(listener: (state: UpdateState) => void): () => void
    /** Starts the checks at the foreground; the result stops them. */
    watchForeground(): () => void
}

/**
 * The options of connectUpdates. A ConnectRequest of parseConnectLink is not one (`kind`): the app gets the options
 * from confirmConnect, after it asked the user (review 19, item 4).
 */
export interface ConnectOptions {
    readonly server: string
    readonly channel?: string
    readonly allowPunycode?: boolean
    readonly kind?: never
}

export class UpdatesError extends Error {
    readonly code: 'invalid_server_url' | 'invalid_channel'

    constructor(code: 'invalid_server_url' | 'invalid_channel', message: string) {
        super(message)
        this.name = 'UpdatesError'
        this.code = code
    }
}

const BAD_UPDATE_MESSAGE = 'This update failed on this device.'
const STALE_BAD_UPDATE_MESSAGE = 'This update failed on this device. Wait until the server withdraws it.'

/**
 * The most characters of a message that the module shows or logs: the server's refusal body is at most 1024 bytes
 * (section 15), so a longer message did not come from it whole (ruling after Task 18, review 17 probe P19).
 */
export const MAX_MESSAGE_LENGTH = 1024

/** `text` cut to MAX_MESSAGE_LENGTH characters, with no half of a surrogate pair at the end. */
function capped(text: string): string {
    if (text.length <= MAX_MESSAGE_LENGTH) return text
    const end = /[\uD800-\uDBFF]/.test(text.charAt(MAX_MESSAGE_LENGTH - 1)) ? MAX_MESSAGE_LENGTH - 1 : MAX_MESSAGE_LENGTH
    return text.slice(0, end)
}

/**
 * JSON.parse that builds each object with no prototype: a `__proto__` key is an own key with no effect, and a key that
 * the text does not have reads as undefined, also when Object.prototype has it (ruling after Task 18, probe P19).
 */
function parseJson(text: string): unknown {
    return JSON.parse(text, (_key, value: unknown) =>
        typeof value === 'object' && value !== null && !Array.isArray(value) ? Object.assign(Object.create(null) as object, value) : value
    )
}

/** The refusals of section 7 that the app shows: the status and the `error` word of the body go together. */
const REFUSALS: Record<number, { error: string; reason: RefusalReason }> = {
    426: { error: 'update_app', reason: 'update_app' },
    404: { error: 'no_update', reason: 'no_update' },
    400: { error: 'invalid_request', reason: 'server_error' },
}

// --- The update URL ---

const CHANNEL = /^[a-z][a-z0-9-]{0,31}$/
const PATH_CHARACTER = /^[A-Za-z0-9\-._~!$&'()*+,;=:@%/]$/
const HOST_CHARACTER = /^[a-z0-9.-]$/

function invalidUrl(server: string, why: string): UpdatesError {
    return new UpdatesError('invalid_server_url', `The server URL ${JSON.stringify(server)} is not valid: ${why}.`)
}

/** The 4 numbers of a dotted IPv4 address, or undefined. */
function ipv4(host: string): number[] | undefined {
    const parts = host.split('.')
    if (parts.length !== 4) return undefined
    const numbers = parts.map((part) => (/^(0|[1-9][0-9]{0,2})$/.test(part) ? Number(part) : Number.NaN))
    return numbers.every((n) => n <= 255) ? numbers : undefined
}

/** The 8 groups of an IPv6 address (the text in the brackets), or undefined. */
function ipv6(text: string): number[] | undefined {
    const halves = text.split('::')
    if (halves.length > 2) return undefined
    const groups = (part: string) => (part === '' ? [] : part.split(':'))
    const head = groups(halves[0] ?? '')
    const tail = halves.length === 2 ? groups(halves[1] ?? '') : []
    const all = [...head, ...tail]
    if (!all.every((group) => /^[0-9a-f]{1,4}$/.test(group))) return undefined
    const missing = 8 - all.length
    if (halves.length === 2 ? missing < 1 : missing !== 0) return undefined
    const numbers = (list: string[]) => list.map((group) => Number.parseInt(group, 16))
    return [...numbers(head), ...new Array<number>(halves.length === 2 ? missing : 0).fill(0), ...numbers(tail)]
}

/** May the app use plain `http:` to this host: a local name, or an address of a private or link-local range. */
function isLocalHost(host: string): boolean {
    if (host === 'localhost' || /^[a-z0-9-][a-z0-9.-]*\.local$/.test(host)) return true
    if (host.startsWith('[')) {
        const groups = ipv6(host.slice(1, -1))
        if (!groups) return false
        const first = groups[0] ?? 0
        const loopback = groups.slice(0, 7).every((g) => g === 0) && groups[7] === 1
        return loopback || (first & 0xfe00) === 0xfc00 || (first & 0xffc0) === 0xfe80
    }
    const [a = -1, b = -1] = ipv4(host) ?? []
    return a === 127 || a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) || (a === 169 && b === 254)
}

/**
 * Refuses a host name that is not a DNS name (ruling after Task 18, review 17 probe P21): each label 1 to 63
 * characters, no "-" at a label's start or end, no empty label (also no "." at the end), at most 253 characters. A host
 * whose last label is a number is an IPv4 address for a URL parser, so it must be one in dotted form with no leading
 * zero (no "1.2.3", "0x7f.0.0.1" or "01.2.3.4"). A punycode label (`xn--`) can show as a name that looks like another
 * one: it is refused unless the app allows it (review 18, item 2).
 */
function checkHostName(server: string, host: string, allowPunycode: boolean): void {
    const labels = host.split('.')
    if (host.length > 253 || !labels.every((label) => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(label))) {
        throw invalidUrl(server, 'the host must be a DNS name: labels of 1 to 63 letters, digits and "-", with no "-" at a label\'s start or end')
    }
    if (!allowPunycode && labels.some((label) => label.startsWith('xn--'))) {
        throw invalidUrl(server, 'the host has a punycode label (xn--), which can look like another name; the app must allow such hosts')
    }
    const lastLabel = labels[labels.length - 1] ?? ''
    if (/^(?:[0-9]+|0x[0-9a-f]*)$/.test(lastLabel) && !ipv4(host)) {
        throw invalidUrl(server, 'a host that ends in a number must be an IPv4 address of 4 numbers from 0 to 255, with no leading zero')
    }
}

/**
 * Refuses a path that a server or a proxy can read in another form (ruling after Task 18, probe P21): an empty part
 * ("//"), a part "." or ".." (also percent-encoded), a "%" that is not followed by two hex digits, and the parts
 * "ota/v1" (the reserved path: the URL must be of the server, not of its updates).
 */
function checkPath(server: string, path: string): void {
    if (path === '') return
    const parts = path.slice(1).split('/')
    if (/%(?![0-9A-Fa-f]{2})/.test(path)) throw invalidUrl(server, 'a "%" in the path must have two hex digits after it')
    for (const [index, part] of parts.entries()) {
        if (part === '') throw invalidUrl(server, 'the path has an empty part ("//")')
        if (/^(?:\.|%2e){1,2}$/i.test(part)) throw invalidUrl(server, 'the path has a part "." or ".."')
        if (part === 'ota' && parts[index + 1] === 'v1') {
            throw invalidUrl(server, 'the path has "ota/v1", the reserved path of updates: give the URL of the server')
        }
    }
}

/**
 * `<server>/ota/v1/<channel>/hbc-<n>`; throws UpdatesError for a URL or a channel that section 11 refuses.
 * `allowPunycode`: the app allows a host with a punycode label (`xn--`).
 */
export function updatesUrl(server: string, channel: string, bytecodeVersion: number, options: { allowPunycode?: boolean } = {}): string {
    if (!CHANNEL.test(channel)) {
        throw new UpdatesError('invalid_channel', `The channel ${JSON.stringify(channel)} is not valid: use [a-z][a-z0-9-]{0,31}.`)
    }
    if (!Number.isInteger(bytecodeVersion) || bytecodeVersion < 0 || bytecodeVersion > 99_999) {
        throw new RangeError(`the bytecode version ${bytecodeVersion} is not a number of 1 to 5 digits`)
    }
    const scheme = /^(https?):\/\//i.exec(server)?.[1]?.toLowerCase()
    if (!scheme) throw invalidUrl(server, 'it must start with https:// (or http:// to a local server)')
    const rest = server.slice(scheme.length + 3)
    const slash = rest.indexOf('/')
    const rawAuthority = slash === -1 ? rest : rest.slice(0, slash)
    // Review 19, item 5: ASCII before toLowerCase(), which maps some other characters to ASCII (the Kelvin sign U+212A
    // gives `k`).
    if ([...rawAuthority].some((c) => (c.codePointAt(0) ?? 0) > 0x7f)) throw invalidUrl(server, 'the host must have only letters, digits, "." and "-"')
    const authority = rawAuthority.toLowerCase()
    const path = (slash === -1 ? '' : rest.slice(slash)).replace(/\/+$/, '')
    if (/[?#]/.test(server)) throw invalidUrl(server, 'it must have no query and no fragment')
    if (authority.includes('@')) throw invalidUrl(server, 'it must have no user')
    let host: string
    let port = ''
    if (authority.startsWith('[')) {
        const end = authority.indexOf(']')
        host = authority.slice(0, end + 1)
        port = authority.slice(end + 1)
        if (end === -1 || !ipv6(host.slice(1, -1))) throw invalidUrl(server, 'the IPv6 address is not valid')
    } else {
        const colon = authority.indexOf(':')
        host = colon === -1 ? authority : authority.slice(0, colon)
        port = colon === -1 ? '' : authority.slice(colon)
        if (host === '' || ![...host].every((c) => HOST_CHARACTER.test(c))) {
            throw invalidUrl(server, 'the host must have only letters, digits, "." and "-"')
        }
        checkHostName(server, host, options.allowPunycode === true)
    }
    if (port !== '') {
        const value = /^:([0-9]{1,5})$/.exec(port)?.[1]
        if (value === undefined || Number(value) < 1 || Number(value) > 65_535) {
            throw invalidUrl(server, 'the port must be a number from 1 to 65535')
        }
        // One port has one form: no leading zero.
        port = `:${Number(value)}`
    }
    if (![...path].every((c) => PATH_CHARACTER.test(c))) {
        throw invalidUrl(server, 'the path has a character that a URL must encode')
    }
    checkPath(server, path)
    if (scheme === 'http' && !isLocalHost(host)) {
        throw invalidUrl(server, 'http:// is allowed only to localhost, a .local name, or a private or link-local address; use https://')
    }
    return `${scheme}://${host}${port}${path}/ota/v1/${channel}/hbc-${bytecodeVersion}`
}

// --- The rejections of the native object ---

/** The `{status, body}` of an `E_UPDATES_REFUSED` message, or undefined when the message is not of that form. */
export function parseRefusal(message: string): { status: number; body: string } | undefined {
    let value: unknown
    try {
        value = parseJson(message)
    } catch {
        return undefined
    }
    if (typeof value !== 'object' || value === null) return undefined
    const { status, body } = value as { status?: unknown; body?: unknown }
    if (typeof status !== 'number' || !Number.isInteger(status) || typeof body !== 'string') return undefined
    return { status, body }
}

/** The refused state of a refusal of section 7, or undefined for each other answer (a proxy, a captive portal). */
function refusalState(message: string): UpdateState | undefined {
    const refusal = parseRefusal(message)
    const known = refusal && REFUSALS[refusal.status]
    if (!refusal || !known) return undefined
    let body: unknown
    try {
        body = parseJson(refusal.body)
    } catch {
        return undefined
    }
    if (typeof body !== 'object' || body === null) return undefined
    const { error, message: text } = body as { error?: unknown; message?: unknown }
    if (error !== known.error || typeof text !== 'string') return undefined
    return { status: 'refused', reason: known.reason, message: capped(text), httpStatus: refusal.status }
}

function errorCode(error: unknown): string {
    const code = (error as { code?: unknown } | null)?.code
    return typeof code === 'string' && code !== '' ? capped(code) : 'E_UPDATES_UNKNOWN'
}

function errorMessage(error: unknown): string {
    const message = (error as { message?: unknown } | null)?.message
    return typeof message === 'string' ? message : String(error)
}

/**
 * The state after a close 4005 (spec 5c section 14): the sync server refuses the bundle that runs because the server
 * names another update. When that update is one that this device refused (`E_UPDATES_BAD_UPDATE`: it failed before its
 * proof, and the launcher rolled back), no update can help: the app waits until the operator withdraws the release
 * (`ferrobase ota rollback`) or publishes a new one. So a refused update gives the state `refused` with `stale: true` and
 * a message that says "wait", also when the pair rule opened the app on the bundle that runs. Each other state stays.
 */
export function stateAfterStale(state: UpdateState): UpdateState {
    const refused =
        (state.status === 'offline' && state.code === 'E_UPDATES_BAD_UPDATE') || (state.status === 'refused' && state.reason === 'bad_update')
    return refused ? { status: 'refused', reason: 'bad_update', message: STALE_BAD_UPDATE_MESSAGE, stale: true } : state
}

/**
 * The state of a rejection of check() or fetch(); `usable` is the pair rule. Final review, S1: a refused update
 * (`E_UPDATES_BAD_UPDATE`) follows the pair rule too: with the last current pair the bundle that runs was current with
 * this server, so the state is `offline` with `usable: true` and the app opens on it; with no pair it is `refused` with
 * `bad_update`.
 */
export function stateOfError(error: unknown, usable: boolean): UpdateState {
    const code = errorCode(error)
    if (code === 'E_UPDATES_BAD_UPDATE') {
        return usable ? { status: 'offline', code, usable } : { status: 'refused', reason: 'bad_update', message: BAD_UPDATE_MESSAGE }
    }
    if (code === 'E_UPDATES_REFUSED') {
        const refused = refusalState(errorMessage(error))
        if (refused) return refused
    }
    return { status: 'offline', code, usable }
}

declare const connectRequestBrand: unique symbol

/**
 * A server change that a link asks for (review 18, item 2). The module never applies it by itself: a link can come from
 * anyone. The app shows `server` (and `channel`) to the user and, after the user agrees, calls
 * `connectUpdates(confirmConnect(request))`. The type is branded: only parseConnectLink makes one, and connectUpdates
 * does not take it (review 19, item 4).
 */
export interface ConnectRequest {
    readonly kind: 'connect-request'
    readonly server: string
    readonly channel?: string
    readonly [connectRequestBrand]: true
}

/** The options of connectUpdates for a request that the user confirmed. Call it only after the user agreed. */
export function confirmConnect(request: ConnectRequest): ConnectOptions {
    return request.channel === undefined ? { server: request.server } : { server: request.server, channel: request.channel }
}

/**
 * The pending request of a link `<scheme>:///?server=<url>&channel=<name>`; undefined with no `server`. Only the query
 * before a `#` is read.
 */
export function parseConnectLink(url: string | null | undefined): ConnectRequest | undefined {
    if (!url) return undefined
    const beforeFragment = url.split('#', 1)[0] ?? ''
    const at = beforeFragment.indexOf('?')
    if (at === -1) return undefined
    const query = beforeFragment.slice(at + 1)
    const params = new Map<string, string>()
    for (const part of query.split('&')) {
        const equals = part.indexOf('=')
        if (equals === -1) continue
        try {
            const name = decodeURIComponent(part.slice(0, equals))
            if (!params.has(name)) params.set(name, decodeURIComponent(part.slice(equals + 1)))
        } catch {
            // A part that is not valid percent-encoding gives no value.
        }
    }
    const server = params.get('server')
    if (!server) return undefined
    const channel = params.get('channel')
    const fields = channel ? { kind: 'connect-request' as const, server, channel } : { kind: 'connect-request' as const, server }
    // The brand is a type only: the object has no such property.
    return Object.freeze(fields) as ConnectRequest
}

/** May the app open its screens? True for `current`, and for `offline` with `usable`. */
export function opensScreens(state: UpdateState): boolean {
    return state.status === 'current' || (state.status === 'offline' && state.usable)
}

// --- The module ---

/**
 * The state file: the last current pair; and of the last reload, the id that it was for and the id of the bundle that
 * ran before it (`reloadedFrom`), with the URL of its check.
 */
interface Stored {
    url: string | null
    updateId: string | null
    reloadedFor: string | null
    reloadedFrom: string | null
}

function parseStored(text: string | undefined): Stored {
    const empty: Stored = { url: null, updateId: null, reloadedFor: null, reloadedFrom: null }
    if (!text) return empty
    let value: unknown
    try {
        value = parseJson(text)
    } catch {
        return empty
    }
    if (typeof value !== 'object' || value === null) return empty
    const field = (name: string) => {
        const v = (value as Record<string, unknown>)[name]
        return typeof v === 'string' ? v : null
    }
    return { url: field('url'), updateId: field('updateId'), reloadedFor: field('reloadedFor'), reloadedFrom: field('reloadedFrom') }
}

/** The id of a manifest of One's check() or fetch(): a text that is not empty, else undefined. */
function manifestId(result: { manifest?: unknown }): string | undefined {
    const id = (result.manifest as { id?: unknown } | null | undefined)?.id
    return typeof id === 'string' && id !== '' ? id : undefined
}

/** A rejection with the code of the call, for a manifest whose id is not a text. */
function badManifest(code: 'E_UPDATES_CHECK' | 'E_UPDATES_FETCH', call: string): Error {
    return Object.assign(new Error(`${call}() gave a manifest whose id is not a text`), { code })
}

/** The launcher's trim of the URL file: ASCII space, tab, CR and LF at both ends. */
function trimUrl(text: string): string {
    return text.replace(/^[ \t\r\n]+|[ \t\r\n]+$/g, '')
}

function stateLine(state: UpdateState): string {
    switch (state.status) {
        case 'current':
        case 'staged':
            return `state ${state.status} updateId=${state.updateId}`
        case 'offline':
            return `state offline code=${state.code} usable=${state.usable}`
        case 'refused':
            return `state refused reason=${state.reason}${state.httpStatus === undefined ? '' : ` httpStatus=${state.httpStatus}`}${state.stale ? ' stale=true' : ''} message=${state.message}`
        default:
            return `state ${state.status}`
    }
}

/**
 * How one check ends. `reload`: a fetched update is started at once (the steps "At start" before the gate fired);
 * else it is `staged`. `background`: a check at run time, whose failure changes the state only when it is a refusal.
 */
interface Mode {
    reload: boolean
    background: boolean
}

/** The state before the first check of a binary that has updates. */
const NOT_CHECKED: UpdateState = { status: 'offline', code: 'E_UPDATES_NOT_CHECKED', usable: false }

export function createUpdates(deps: UpdatesDeps): Updates {
    const { native } = deps
    const runningId = native.updateId ?? ''
    let flight: { promise: Promise<UpdateState>; mode: Mode } | undefined
    let last: UpdateState = native.isEnabled ? NOT_CHECKED : { status: 'disabled' }
    // The count of the calls of setState: the gate sets its state only when no other state came while it read files.
    let changes = 0
    // The time at which the last check that did not fail ended; a check at the foreground waits for the interval.
    let lastChecked: Stamp | undefined
    // The time at which the last failed check ended; a check at the foreground waits RETRY_MS after it.
    let lastFailed: Stamp | undefined
    const stamp = (): Stamp => ({ mono: deps.now(), wall: deps.wallNow() })
    const listeners = new Set<(state: UpdateState) => void>()

    const readStored = async () => parseStored(await deps.readFile(STATE_FILE))
    const writeStored = (stored: Stored) => deps.writeFile(STATE_FILE, JSON.stringify(stored))
    const readUrl = async () => trimUrl((await deps.readFile(URL_FILE)) ?? '')

    const setState = (state: UpdateState): UpdateState => {
        deps.log(stateLine(state))
        const changed = JSON.stringify(state) !== JSON.stringify(last)
        last = state
        changes += 1
        if (changed) {
            for (const listener of [...listeners]) {
                try {
                    listener(state)
                } catch (error) {
                    // One listener that throws must not keep the state from the others.
                    deps.log(`listener error message=${capped(errorMessage(error))}`)
                }
            }
        }
        return state
    }

    const current = async (url: string): Promise<UpdateState> => {
        await writeStored({ url, updateId: runningId, reloadedFor: null, reloadedFrom: null })
        lastChecked = stamp()
        return setState({ status: 'current', updateId: runningId })
    }

    /**
     * Decision 6 and review 17: before each reload the module stores the id that it reloads for and the id of the bundle
     * that runs now, so that a start that still runs that bundle does not reload again, for any update.
     */
    const reloadFor = async (url: string, stored: Stored, id: string) => {
        // The pair stays only for the same URL; a pair of another server is no pair of this one.
        const pair = stored.url === url ? stored.updateId : null
        await writeStored({ url, updateId: pair, reloadedFor: id, reloadedFrom: runningId })
        deps.log('reload')
        await native.reload()
    }

    // The number of the server: connectUpdates and disconnectUpdates change it, and a check of an older number drops its
    // result (no write, no reload, no state).
    let generation = 0
    // The URL write of connectUpdates while it runs.
    let urlWrite: Promise<void> | undefined

    // True when a check of this start found the reload guard: this start follows a reload that the launcher did not
    // apply, so it reloads no more (at most one reload in each start sequence).
    let afterReload = false

    const failed = async (error: unknown, url: string, stored: Stored, mode: Mode, live: () => boolean): Promise<UpdateState> => {
        const code = errorCode(error)
        const message = errorMessage(error)
        deps.log(`error code=${code} message=${capped(message)}`)
        if (!live()) return last
        lastFailed = stamp()
        if (code === 'E_UPDATES_BAD_UPDATE') {
            const bad = parseBadUpdate(message)
            deps.log(bad ? `bad update id=${capped(bad.id)} reason=${capped(bad.reason)}` : `bad update ${capped(message)}`)
            // The launcher's refused list is the guard now; after its 24 hours the phone tries one time again.
            await writeStored({ ...stored, reloadedFor: null, reloadedFrom: null })
        }
        const usable = stored.url === url && stored.updateId === runningId
        const refusedNow = stateOfError(error, usable)
        // The wait state of a close 4005 stays while the server names the refused update: the sync connection stays
        // stale, so a later check must not open the screens or drop the "wait" message.
        const state = last.status === 'refused' && last.stale ? stateAfterStale(refusedNow) : refusedNow
        // At run time the app is open: only a refusal of the server changes what the shell shows.
        if (mode.background && state.status !== 'refused') return last
        return setState(state)
    }

    const run = async (mode: Mode): Promise<UpdateState> => {
        const mine = generation
        const live = () => mine === generation
        const dropped = () => {
            deps.log('dropped: the server changed during the check')
            return last
        }
        if (!native.isEnabled) return setState({ status: 'disabled' })
        // A check that starts while connectUpdates writes the URL file reads the new URL (Task 19: the shell calls
        // connectUpdates and then the gate with no wait); a failed write is the error of connectUpdates.
        await urlWrite?.catch(() => undefined)
        if (!live()) return dropped()
        const url = await readUrl()
        if (!live()) return dropped()
        deps.log(`url ${url === '' ? 'none' : url}`)
        if (url === '') return setState({ status: 'no-server' })
        const stored = await readStored()
        if (!live()) return dropped()
        try {
            const checked = await native.check()
            if (!live()) return dropped()
            if (checked.type === 'none') {
                deps.log('check none')
                return await current(url)
            }
            const id = manifestId(checked)
            if (id === undefined) throw badManifest('E_UPDATES_CHECK', 'check')
            deps.log(`check available id=${capped(id)}`)
            const guard = stored.url === url ? stored.reloadedFor : null
            // The launcher did not start the update of the last reload: the same id, or still the bundle from before it.
            const holds = guard !== null && (guard === id || stored.reloadedFrom === runningId)
            if (holds) afterReload = true
            if (holds || (afterReload && mode.reload)) {
                lastChecked = stamp()
                if (guard !== null && guard !== id) {
                    // Ruling after Task 18: the guard holds only for its id, so the next start tries this newer release.
                    // This start does not: at most one reload in each start sequence.
                    deps.log(`guard cleared for id=${id}`)
                    await writeStored({ ...stored, reloadedFor: null, reloadedFrom: null })
                }
                if (mode.background) return last
                return setState({ status: 'offline', code: 'E_UPDATES_NOT_APPLIED', usable: false })
            }
            const result = await native.fetch()
            if (!live()) return dropped()
            if (result.type === 'none') {
                deps.log('fetch none')
                return await current(url)
            }
            const fetchedId = manifestId(result)
            if (fetchedId === undefined) throw badManifest('E_UPDATES_FETCH', 'fetch')
            deps.log(`fetch fetched id=${fetchedId}`)
            lastChecked = stamp()
            // After the gate and at run time the app is open: the update runs at the next start, or at applyUpdate.
            if (!mode.reload) return setState({ status: 'staged', updateId: fetchedId })
            await reloadFor(url, stored, fetchedId)
            return setState({ status: 'staged', updateId: fetchedId })
        } catch (error) {
            return await failed(error, url, stored, mode, live)
        }
    }

    /** A new server: the check in flight is dropped, and the next call starts a new one. */
    const newServer = () => {
        generation += 1
        flight = undefined
    }

    /** The check in flight, or a new one of `mode`: one check at a time. */
    const startFlight = (mode: Mode) => {
        if (!flight) {
            const started = { promise: run(mode), mode }
            flight = started
            started.promise = started.promise.finally(() => {
                if (flight === started) flight = undefined
            })
        }
        return flight
    }

    const checkUpdates = (): Promise<UpdateState> => startFlight({ reload: true, background: false }).promise

    const startGate = (): Promise<UpdateState> => {
        // Review 18, item 3: a check at run time (a foreground event before the gate) is not taken over: the gate waits
        // for its end and then runs its own check, with the rules of the gate (a failure sets its state, with the pair
        // rule; a fetched update is started while the gate waits).
        const mode: Mode = { reload: true, background: false }
        const background = flight?.mode.background ? flight.promise : undefined
        const own = background
            ? background.then(
                  () => undefined,
                  () => undefined
              ).then(() => startFlight(mode).promise)
            : startFlight(mode).promise
        return new Promise((resolve, reject) => {
            let settled = false
            const cancel = deps.timer(CHECK_GATE_MS, () => {
                if (settled) return
                settled = true
                // The shell opens now: the check goes on, and a fetched update is staged, not started.
                mode.reload = false
                if (flight) flight.mode.reload = false
                const before = changes
                deps.log('gate')
                Promise.all([readUrl(), readStored()]).then(([url, stored]) => {
                    // A state that came while the files were read is newer than the gate's.
                    if (changes !== before) return resolve(last)
                    const usable = url !== '' && stored.url === url && stored.updateId === runningId
                    resolve(setState({ status: 'offline', code: 'E_UPDATES_GATE', usable }))
                }, reject)
            })
            own.then(
                (state) => {
                    if (settled) return
                    settled = true
                    cancel()
                    resolve(state)
                },
                (error: unknown) => {
                    if (settled) return
                    settled = true
                    cancel()
                    reject(error)
                }
            )
        })
    }

    return {
        async connectUpdates(options) {
            // A request of a link (also through a cast) is not options: the app calls confirmConnect after it asked the user.
            if ((options as { kind?: unknown }).kind !== undefined) {
                throw new TypeError('connectUpdates takes the options of confirmConnect(request), not a request of a link')
            }
            const { server, channel, allowPunycode } = options
            const url = updatesUrl(server, channel ?? DEFAULT_CHANNEL, deps.bytecodeVersion ?? 0, { allowPunycode })
            newServer()
            const write = deps.writeFile(URL_FILE, url)
            urlWrite = write
            try {
                await write
            } finally {
                if (urlWrite === write) urlWrite = undefined
            }
            return checkUpdates()
        },
        checkUpdates,
        async checkAfterStale() {
            const mine = generation
            // As the gate (review 18, item 3): a check at run time is not taken over, because its mode keeps a refusal
            // with the pair and a fetched update from the shell. Wait for its end, then run an own check.
            const background = flight?.mode.background ? flight.promise : undefined
            await background?.catch(() => undefined)
            const state = await startFlight({ reload: true, background: false }).promise
            // A change of server during the check: the refusal of the old server is no wait for the new one.
            if (mine !== generation) return last
            const after = stateAfterStale(state)
            return after === state ? state : setState(after)
        },
        startGate,
        state: () => last,
        subscribe(listener) {
            listeners.add(listener)
            return () => {
                listeners.delete(listener)
            }
        },
        watchForeground() {
            return deps.onForeground(() => {
                if (flight) {
                    deps.log('foreground skip check-in-flight')
                    return
                }
                const now = stamp()
                // Review 19, item 3: the time since a stamp is the larger of the monotonic and the wall clock's (the
                // monotonic clock stops while an Android phone sleeps); a wall clock that steps back counts 0. A
                // monotonic time before the stamp is no reason to wait: the check runs.
                const since = (time: Stamp | undefined) =>
                    time === undefined || now.mono < time.mono
                        ? undefined
                        : Math.max(now.mono - time.mono, now.wall - time.wall, 0)
                const sinceCheck = since(lastChecked)
                if (sinceCheck !== undefined && sinceCheck <= CHECK_INTERVAL_MS) {
                    deps.log(`foreground skip lastCheck=${sinceCheck}ms`)
                    return
                }
                const sinceFailure = since(lastFailed)
                if (sinceFailure !== undefined && sinceFailure <= RETRY_MS) {
                    deps.log(`foreground skip lastFailure=${sinceFailure}ms`)
                    return
                }
                deps.log('foreground check')
                startFlight({ reload: false, background: true }).promise.catch((error: unknown) => {
                    deps.log(`error code=${errorCode(error)} message=${capped(errorMessage(error))}`)
                })
            })
        },
        async applyUpdate() {
            if (last.status !== 'staged') return
            const id = last.updateId
            const url = await readUrl()
            await reloadFor(url, await readStored(), id)
        },
        async disconnectUpdates() {
            // Decision 5: an empty URL file is "no URL" for the launcher and the module.
            newServer()
            await deps.writeFile(URL_FILE, '')
            await deps.writeFile(STATE_FILE, '')
            lastChecked = undefined
            lastFailed = undefined
            setState({ status: 'no-server' })
        },
        running: {
            updateId: runningId,
            embedded: native.isEmbeddedLaunch,
            fingerprint: native.runtimeVersion ?? '',
            bytecodeVersion: deps.bytecodeVersion ?? 0,
        },
    }
}

function parseBadUpdate(message: string): { id: string; reason: string } | undefined {
    try {
        const value: unknown = parseJson(message)
        const { id, reason } = (value ?? {}) as { id?: unknown; reason?: unknown }
        return typeof id === 'string' && typeof reason === 'string' ? { id, reason } : undefined
    } catch {
        return undefined
    }
}
