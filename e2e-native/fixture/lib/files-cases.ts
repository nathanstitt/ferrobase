// The cases of the page app/files.tsx (flows files, files-reload and files-save of e2e-native/run.sh): downloads from
// the test server e2e-native/lib/files-server.py and saves with the system dialog. Each case gives a verdict and a
// detail; the page shows `<case>:<verdict>` and logs `[fixture] files <case> <verdict> <detail>`. The server is the
// oracle: its /info gives the size and sha256 of each body. The sha256 of a file comes from One's file API, which
// reads the file natively in blocks (no copy of a big file into JS memory).
//
// The try/catch blocks are in these plain functions, not in the component: the React Compiler does not compile a
// component that uses a catch parameter, and the runner checks the set of skipped components.
import { downloadToFile, FilesError, saveFile } from '@ferrobase/client/files'
import { One } from 'one'
import { Linking } from 'react-native'

export type Verdict = 'pass' | 'fail' | 'running' | 'saved' | 'cancelled'
export interface Outcome {
    verdict: Verdict
    detail: string
}

export interface Info {
    a: string
    b: string
    big: { size: number; sha256: string }
    small: { size: number; sha256: string }
    gzip: { size: number; sha256: string; encodedSize: number }
    slow: { size: number; first: number }
}

// The caller headers of each download. A redirect to another origin must drop both (S1).
const CALLER = { Authorization: 'Bearer fixture-token', 'X-Ferrobase-Test': 'fixture-1' }
// The native rule of progress events (DownloadRules.ProgressGate): at most one per 256 KiB or per whole percent, and
// one at the end.
const PROGRESS_BYTES = 256 * 1024
// The lists of the cache directory that a check makes while it waits for the native side to delete a part file after
// a cancel (the promise rejects before the worker deletes it). A guard against a hang, not a time bound.
const LIST_GUARD = 5000

const pass = (detail = ''): Outcome => ({ verdict: 'pass', detail })
const fail = (detail: string): Outcome => ({ verdict: 'fail', detail })

function errorText(error: unknown): string {
    if (error instanceof FilesError) return `${error.code}${error.status === undefined ? '' : ` ${error.status}`}: ${error.message}`
    return `other: ${String(error)}`
}

function codeOf(error: unknown): string {
    return error instanceof FilesError ? error.code : 'other'
}

// --- The server address ---

const SERVER_FILE = 'fixture-files-server.txt'

function documentsUri(name: string): string {
    const dir = One.FileSystem.getDirectories().documents
    return `${dir}${dir.endsWith('/') ? '' : '/'}${name}`
}

/**
 * Origin A of the test server: the `files=<url>` parameter of the start link (maestro/files*.yaml). The page also
 * keeps it in a file of the documents directory, so that the page after a JS reload has it when the start link is
 * gone.
 */
export async function serverA(): Promise<string> {
    const link = await Linking.getInitialURL()
    const found = link?.match(/[?&]files=([^&#]*)/)
    if (found?.[1]) {
        const url = decodeURIComponent(found[1])
        await One.FileSystem.writeFile(documentsUri(SERVER_FILE), url)
        return url
    }
    return (await new One.FileSystem.File(documentsUri(SERVER_FILE)).text()).trim()
}

export async function loadInfo(): Promise<Info> {
    const a = await serverA()
    const response = await fetch(`${a}/info`)
    if (!response.ok) throw new Error(`GET /info gave ${response.status}`)
    const info = (await response.json()) as Info
    // The ready line uses the host that the device uses for the host's loopback (run.sh gives it).
    if (info.a !== a) throw new Error(`the server says it is ${info.a}, the start link says ${a}`)
    return info
}

// --- The cache directory ---

function cacheDir(): string {
    const dir = One.FileSystem.getDirectories().cache
    return dir.endsWith('/') ? dir : `${dir}/`
}

function fileUri(path: string): string {
    return `file://${encodeURI(path)}`
}

async function names(): Promise<string[]> {
    return (await One.FileSystem.readDirectory(cacheDir())).map((entry) => entry.name)
}

function escaped(text: string): string {
    return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

/** The part files of a target name in the cache directory (the native name form `.<name>.<32 hex>.ferrobase-part`). */
async function parts(fileName: string): Promise<string[]> {
    const form = new RegExp(`^\\.${escaped(fileName)}\\.[0-9a-f]{32}\\.ferrobase-part$`)
    return (await names()).filter((name) => form.test(name))
}

/** The names of the cache directory that a download of <fileName> made: the file itself and its part files. */
async function leftOf(fileName: string): Promise<string[]> {
    const form = new RegExp(`^(${escaped(fileName)}|\\.${escaped(fileName)}\\..*)$`)
    return (await names()).filter((name) => form.test(name))
}

/** Lists until no name of <fileName> is left (at most LIST_GUARD lists). Gives the number of lists, or -1. */
async function untilGone(fileName: string): Promise<number> {
    for (let n = 1; n <= LIST_GUARD; n += 1) {
        if ((await leftOf(fileName)).length === 0) return n
    }
    return -1
}

function sha256(path: string): Promise<string> {
    return new One.FileSystem.File(fileUri(path)).digest('SHA-256')
}

// --- Progress ---

interface Progress {
    count: number
    last: number
    totals: Set<string>
    backwards: boolean
    onProgress: (p: { received: number; total?: number }) => void
}

function progress(onFirst?: () => void): Progress {
    const state: Progress = {
        count: 0,
        last: 0,
        totals: new Set(),
        backwards: false,
        onProgress: ({ received, total }) => {
            state.count += 1
            if (received < state.last) state.backwards = true
            state.last = received
            state.totals.add(String(total))
            if (state.count === 1) onFirst?.()
        },
    }
    return state
}

/** The facts of the progress events of a whole body of <size> bytes with a known total: '' when all hold. */
function progressFaults(p: Progress, size: number, total: string): string {
    const most = Math.floor(size / PROGRESS_BYTES) + 102
    const faults: string[] = []
    if (p.count < 2 || p.count > most) faults.push(`count ${p.count} not in 2..${most}`)
    if (p.last !== size) faults.push(`last ${p.last} != ${size}`)
    if (p.backwards) faults.push('received went back')
    if (p.totals.size !== 1 || !p.totals.has(total)) faults.push(`totals ${[...p.totals].join(',')} != ${total}`)
    return faults.join('; ')
}

// --- The download cases ---

/** A download that must give the whole body: its size, sha256, progress, and no part file after. */
async function whole(
    url: string,
    fileName: string,
    want: { size: number; sha256: string },
    total: string,
): Promise<Outcome & { path?: string }> {
    const p = progress()
    let result: Awaited<ReturnType<typeof downloadToFile>>
    try {
        result = await downloadToFile({ url, headers: CALLER, fileName, overwrite: true, onProgress: p.onProgress })
    } catch (error) {
        return fail(errorText(error))
    }
    const faults: string[] = []
    if (result.size !== want.size) faults.push(`size ${result.size} != ${want.size}`)
    const digest = await sha256(result.path)
    if (digest !== want.sha256) faults.push(`sha256 ${digest} != ${want.sha256}`)
    const progressFault = progressFaults(p, want.size, total)
    if (progressFault) faults.push(progressFault)
    const left = await parts(fileName)
    if (left.length > 0) faults.push(`part files left: ${left.join(',')}`)
    const detail = `size=${result.size} sha256=${digest} events=${p.count}`
    return faults.length === 0 ? { ...pass(detail), path: result.path } : fail(`${faults.join('; ')} (${detail})`)
}

/** A download that must fail with <code>, with no file and no part file after, and no progress event. */
async function refused(options: Parameters<typeof downloadToFile>[0], code: string, status?: number): Promise<Outcome> {
    const p = progress()
    let error: unknown
    try {
        await downloadToFile({ ...options, onProgress: p.onProgress })
        return fail(`no error (want ${code})`)
    } catch (caught) {
        error = caught
    }
    const faults: string[] = []
    if (codeOf(error) !== code) faults.push(`error ${errorText(error)} (want ${code})`)
    if (status !== undefined && (!(error instanceof FilesError) || error.status !== status)) {
        faults.push(`status ${error instanceof FilesError ? String(error.status) : 'none'} (want ${status})`)
    }
    if (p.count > 0) faults.push(`${p.count} progress events`)
    const left = await leftOf(options.fileName)
    if (left.length > 0) faults.push(`left: ${left.join(',')}`)
    return faults.length === 0 ? pass(code) : fail(faults.join('; '))
}

interface Echo {
    origin: string
    headers: [string, string][]
}

/** The request that the server's /echo saw at the end of the redirects of <url>, from the downloaded file. */
async function echoOf(url: string, fileName: string): Promise<Echo | string> {
    try {
        const result = await downloadToFile({ url, headers: CALLER, fileName, overwrite: true })
        return JSON.parse(await new One.FileSystem.File(fileUri(result.path)).text()) as Echo
    } catch (error) {
        return errorText(error)
    }
}

function header(echo: Echo, name: string): string | undefined {
    return echo.headers.find(([key]) => key.toLowerCase() === name.toLowerCase())?.[1]
}

/** A redirect case: the origin that answered, and whether the caller headers arrived. No cookie ever arrives (S2). */
async function redirected(url: string, fileName: string, origin: string, keepsHeaders: boolean): Promise<Outcome> {
    const echo = await echoOf(url, fileName)
    if (typeof echo === 'string') return fail(echo)
    const faults: string[] = []
    if (echo.origin !== origin) faults.push(`origin ${echo.origin} (want ${origin})`)
    const auth = header(echo, 'Authorization')
    const custom = header(echo, 'X-Ferrobase-Test')
    if (keepsHeaders && (auth !== CALLER.Authorization || custom !== CALLER['X-Ferrobase-Test'])) {
        faults.push(`caller headers lost: Authorization=${String(auth)} X-Ferrobase-Test=${String(custom)}`)
    }
    if (!keepsHeaders && (auth !== undefined || custom !== undefined)) {
        faults.push(`caller headers sent to another origin: Authorization=${String(auth)} X-Ferrobase-Test=${String(custom)}`)
    }
    const cookie = header(echo, 'Cookie')
    if (cookie !== undefined) faults.push(`a cookie was sent: ${cookie}`)
    const detail = `origin=${echo.origin} auth=${auth === undefined ? 'absent' : 'present'} custom=${custom === undefined ? 'absent' : 'present'} cookie=absent`
    return faults.length === 0 ? pass(detail) : fail(faults.join('; '))
}

function both(first: Outcome, second: Outcome): Outcome {
    if (first.verdict !== 'pass') return fail(`first: ${first.detail}`)
    if (second.verdict !== 'pass') return fail(`second: ${second.detail}`)
    return pass(`${first.detail}; ${second.detail}`)
}

export const cases: Record<string, (info: Info) => Promise<Outcome>> = {
    // G94: the old path died at about 72 MB on the emulator.
    big: (info) => whole(`${info.a}/big`, 'big.bin', info.big, String(info.big.size)),
    same: (info) => redirected(`${info.a}/redir-same`, 'same.json', 'a', true),
    cross: (info) => redirected(`${info.a}/redir-cross`, 'cross.json', 'b', false),
    // A → B → A: the headers stay dropped after the visit to B.
    round: (info) => redirected(`${info.a}/redir-round`, 'round.json', 'a', false),
    missing: (info) => refused({ url: `${info.a}/missing`, headers: CALLER, fileName: 'missing.bin' }, 'HttpStatus', 404),
    // Content-Length is above maxBytes: TooLarge before the first byte.
    limit: (info) =>
        refused({ url: `${info.a}/small`, fileName: 'limit.bin', maxBytes: info.small.size - 1 }, 'TooLarge'),
    // The file holds the decoded text, and the total is not known (the Content-Length is that of the coded bytes).
    gzip: (info) => whole(`${info.a}/gzip`, 'gzip.txt', info.gzip, 'undefined'),
    // The coded body is far below maxBytes, so only the count while it writes can give TooLarge.
    'gzip-limit': async (info) => {
        const p = progress()
        try {
            await downloadToFile({ url: `${info.a}/gzip`, fileName: 'gzip-limit.txt', maxBytes: info.gzip.size - 1, onProgress: p.onProgress })
            return fail('no error (want TooLarge)')
        } catch (error) {
            if (codeOf(error) !== 'TooLarge') return fail(`error ${errorText(error)} (want TooLarge)`)
        }
        const left = await untilGone('gzip-limit.txt')
        return left > 0 ? pass(`TooLarge after ${p.count} events`) : fail('the part file stays')
    },
    chain: async (info) =>
        both(
            await whole(`${info.a}/chain/10`, 'chain.bin', info.small, String(info.small.size)),
            await refused({ url: `${info.a}/chain/11`, fileName: 'chain-11.bin' }, 'TooManyRedirects'),
        ),
    exists: async (info) => {
        const first = await whole(`${info.a}/small`, 'exists.bin', info.small, String(info.small.size))
        if (first.verdict !== 'pass' || first.path === undefined) return fail(`first: ${first.detail}`)
        // Another body (/echo), so that a replaced file would show as another size and sha256.
        try {
            await downloadToFile({ url: `${info.a}/echo`, fileName: 'exists.bin' })
            return fail('no error (want Exists)')
        } catch (error) {
            if (codeOf(error) !== 'Exists') return fail(`error ${errorText(error)} (want Exists)`)
        }
        const left = await leftOf('exists.bin')
        if (left.length !== 1 || left[0] !== 'exists.bin') return fail(`left: ${left.join(',')}`)
        const size = (await One.FileSystem.getInfo(fileUri(first.path))).size
        const digest = await sha256(first.path)
        if (size !== info.small.size || digest !== info.small.sha256) {
            return fail(`the first file changed: size=${String(size)} sha256=${digest}`)
        }
        return pass(`Exists; the first file is unchanged (size=${size} sha256=${digest})`)
    },
}

// --- Cancel and reload: a slow body, and a step that the flow takes after the first progress event ---

/**
 * Starts a download of the slow body to <fileName>. At the first progress event it lists the part files: exactly one
 * must be there. `onRunning` gets that outcome; the promise gives the outcome of the end of the download.
 */
export function slowDownload(info: Info, fileName: string, signal: AbortSignal | undefined, onRunning: (o: Outcome) => void): Promise<Outcome> {
    const p = progress(() => {
        parts(fileName).then(
            (found) => onRunning(found.length === 1 ? { verdict: 'running', detail: found[0] ?? '' } : fail(`part files at the first event: ${found.join(',') || 'none'}`)),
            (error: unknown) => onRunning(fail(`list: ${String(error)}`)),
        )
    })
    return downloadToFile({ url: `${info.a}/slow`, fileName, overwrite: true, signal, onProgress: p.onProgress }).then(
        () => fail('the slow body ended'),
        (error: unknown) => (codeOf(error) === 'Aborted' ? pass('Aborted') : fail(errorText(error))),
    )
}

/** After an abort: the rejection must be Aborted, then the part file must go (the native worker deletes it). */
export async function afterCancel(end: Outcome, fileName: string): Promise<Outcome> {
    if (end.verdict !== 'pass') return end
    const lists = await untilGone(fileName)
    return lists > 0 ? pass(`Aborted; nothing left after ${lists} lists`) : fail(`left: ${(await leftOf(fileName)).join(',')}`)
}

export async function reload(): Promise<Outcome> {
    try {
        await One.Updates.reload()
        return pass('')
    } catch (error) {
        return fail(`One.Updates.reload: ${String(error)}`)
    }
}

async function slowOpen(info: Info): Promise<number> {
    const response = await fetch(`${info.a}/slow-state`)
    return ((await response.json()) as { open: number }).open
}

/**
 * After a JS reload during the download of reload.bin (the old JS instance is gone). Two outcomes pass:
 * - kept: the part file of the old download is still there, also after a new download in the same directory (whose
 *   start deletes each part file whose lock it can take), and the server still sends to it. The lock of the old
 *   instance holds in the same process (Task 3).
 * - gone: the old download ended with the old instance: no part file before and after the new download, and no file.
 * Each other result fails, also a part file that goes in between (the new start could have deleted a live part).
 */
export async function reloadCheck(info: Info): Promise<Outcome> {
    const before = await parts('reload.bin')
    const after = await whole(`${info.a}/small`, 'after-reload.bin', info.small, String(info.small.size))
    if (after.verdict !== 'pass') return fail(`the download after the reload: ${after.detail}`)
    const still = await parts('reload.bin')
    const open = await slowOpen(info)
    const file = (await names()).includes('reload.bin')
    const detail = `before=${before.length} after=${still.length} open=${open} file=${file}`
    if (before.length === 1 && still.length === 1 && before[0] === still[0] && open >= 1 && !file) return { verdict: 'pass', detail: `kept ${detail}` }
    if (before.length === 0 && still.length === 0 && !file) return { verdict: 'pass', detail: `gone ${detail}` }
    return fail(detail)
}

export async function slowStop(info: Info): Promise<Outcome> {
    const response = await fetch(`${info.a}/slow-stop`)
    return response.ok ? pass('') : fail(`GET /slow-stop gave ${response.status}`)
}

// --- Save ---

let savePath: string | undefined

/** Downloads the big body for the save steps (the G95 case: a big file through the save dialog). */
export async function savePrepare(info: Info): Promise<Outcome> {
    const { path, ...outcome } = await whole(`${info.a}/big`, 'save.bin', info.big, String(info.big.size))
    savePath = path
    return outcome
}

/**
 * Downloads the small body into the documents directory for a save from there: the path rule of the save (on Android
 * the kernel's path of the open file, readlink of /proc/self/fd) must accept the documents root too. The flows cancel
 * that dialog; a refused path gives `fail` (InvalidPath) before any dialog.
 */
export async function savePrepareDocuments(info: Info): Promise<Outcome> {
    savePath = undefined
    let result: Awaited<ReturnType<typeof downloadToFile>>
    try {
        result = await downloadToFile({ url: `${info.a}/small`, fileName: 'save-documents.bin', dir: 'documents', overwrite: true })
    } catch (error) {
        return fail(errorText(error))
    }
    const digest = await sha256(result.path)
    if (result.size !== info.small.size || digest !== info.small.sha256) {
        return fail(`size=${result.size} sha256=${digest} (want ${info.small.size} ${info.small.sha256})`)
    }
    savePath = result.path
    return pass(`path=${result.path}`)
}

/** The private copies of iOS's save dialog (`ferrobase-save-<uuid>` in the temporary directory); none on Android. */
async function saveCopies(): Promise<string[]> {
    const entries = await One.FileSystem.readDirectory(One.FileSystem.getDirectories().temporary)
    return entries.map((entry) => entry.name).filter((name) => name.startsWith('ferrobase-save-'))
}

async function saveDialog(path: string, suggestedName: string): Promise<Outcome> {
    try {
        const result = await saveFile({ path, suggestedName, mimeType: 'application/octet-stream' })
        return result.saved ? { verdict: 'saved', detail: `uri=${result.uri}` } : { verdict: 'cancelled', detail: '' }
    } catch (error) {
        return fail(errorText(error))
    }
}

/**
 * Shows the save dialog for the prepared file. After the dialog settles, no private copy may stay. The runner checks
 * the bytes of the saved file on the device.
 */
export async function save(suggestedName: string): Promise<Outcome> {
    if (savePath === undefined) return fail('no prepared file')
    const outcome = await saveDialog(savePath, suggestedName)
    const copies = await saveCopies()
    if (copies.length > 0) return fail(`${outcome.verdict}, but the private copies stay: ${copies.join(',')}`)
    return outcome
}
