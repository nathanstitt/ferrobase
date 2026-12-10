// The update flow of the OTA spikes (e2e-native/ota-spike.sh; design 5c, section 5): the app takes its server from
// the start link (ferrobasefixture:///?server=<url>), writes the update URL for the patched launcher, and runs the
// update that the server names. Each step writes one line `[fixture-ota] …` that the runner checks. Task 20 deletes
// this file: the client module of part 5c replaces it.
//
// Options of the start link (the runner's steps of the extra device proofs):
//   reload=no   fetch, but do not reload (an update is staged and the running update stays)
//   fetches=2   two fetch() calls at the same time for one id
// `runUpdateFlowAgain` runs the flow one more time in the same JS context (the button of app/_layout.tsx).
import { One } from 'one'
import { Linking } from 'react-native'
import { bytecodeVersion } from './app-log'

const log = (message: string) => console.error(`[fixture-ota] ${message}`)

// The patched launcher reads its URL from this file in the documents directory (design 5c, section 10, change 1).
const URL_FILE = 'ferrobase-updates-url'

function paramOf(link: string | null | undefined, name: string): string | undefined {
    const found = link?.match(new RegExp(`[?&]${name}=([^&#]+)`))
    return found ? decodeURIComponent(found[1]) : undefined
}

// The device logs cut a long line (os_log near 1 KB, logcat near 4 KB). A message of more than INLINE_BYTES UTF-8
// bytes is written in parts: `error code=<code> parts=<n>`, then `error-part <i> <text>` for i = 1..n (each part at
// most PART_CHARACTERS code points, so at most 800 bytes). e2e-native/lib/assert-log.py joins the parts again.
const INLINE_BYTES = 800
const PART_CHARACTERS = 200

function utf8Bytes(text: string): number {
    let bytes = 0
    for (const character of text) {
        const point = character.codePointAt(0) ?? 0
        bytes += point < 0x80 ? 1 : point < 0x800 ? 2 : point < 0x10000 ? 3 : 4
    }
    return bytes
}

function logError(error: unknown): void {
    const { code, message } = (error ?? {}) as { code?: unknown; message?: unknown }
    const codeText = typeof code === 'string' ? code : 'none'
    const messageText = typeof message === 'string' ? message : String(error)
    if (utf8Bytes(messageText) <= INLINE_BYTES) {
        log(`error code=${codeText} message=${messageText}`)
        return
    }
    const characters = Array.from(messageText)
    const parts: string[] = []
    for (let at = 0; at < characters.length; at += PART_CHARACTERS) {
        parts.push(characters.slice(at, at + PART_CHARACTERS).join(''))
    }
    log(`error code=${codeText} parts=${parts.length}`)
    parts.forEach((part, index) => log(`error-part ${index + 1} ${part}`))
}

async function writeUrl(link: string | null | undefined): Promise<void> {
    const server = paramOf(link, 'server')
    if (!server) {
        log('url none')
        return
    }
    const url = `${server}/hbc-${String(bytecodeVersion)}`
    const documents = One.FileSystem.getDirectories().documents
    await One.FileSystem.writeFile(`${documents}${documents.endsWith('/') ? '' : '/'}${URL_FILE}`, url)
    log(`url ${url}`)
}

// Fetches `count` times at the same time and logs each result. True when each one is `fetched`.
async function fetchAll(count: number): Promise<boolean> {
    const results = await Promise.allSettled(Array.from({ length: count }, () => One.Updates.fetch()))
    let fetchedAll = true
    for (const result of results) {
        if (result.status === 'rejected') {
            logError(result.reason)
            fetchedAll = false
        } else if (result.value.type !== 'fetched') {
            log('fetch none')
            fetchedAll = false
        } else {
            log(`fetch fetched id=${result.value.manifest.id}`)
        }
    }
    return fetchedAll
}

// Returns when the flow ended with no reload. After `reload` it does not return: the reload ends this JS context, and
// the next one runs the flow again.
async function runFlow(link: string | null | undefined): Promise<void> {
    try {
        await writeUrl(link)
        const check = await One.Updates.check()
        if (check.type !== 'available') {
            log('check none')
            return
        }
        log(`check available id=${check.manifest.id}`)
        const fetches = paramOf(link, 'fetches') === '2' ? 2 : 1
        if (!(await fetchAll(fetches))) return
        if (paramOf(link, 'reload') === 'no') {
            log('reload skipped')
            return
        }
        log('reload')
        await One.Updates.reload()
    } catch (error) {
        logError(error)
        return
    }
    await new Promise<never>(() => {})
}

// Resolves when the flow of this JS context ends with no reload (the line `end`).
export async function startUpdateFlow(): Promise<void> {
    await runFlow(await Linking.getInitialURL())
    log('end')
}

// The flow one more time, with the start link of this JS context (`again`, then the lines of the flow, then `end`).
export async function runUpdateFlowAgain(): Promise<void> {
    log('again')
    await runFlow(await Linking.getInitialURL())
    log('end')
}
