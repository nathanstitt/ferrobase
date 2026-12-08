// The update flow of the OTA spikes (e2e-native/ota-spike.sh; design 5c, section 5): the app takes its server from
// the start link (ferrobasefixture:///?server=<url>), writes the update URL for the patched launcher, and runs the
// update that the server names. Each step writes one line `[fixture-ota] …` that the runner checks. Task 20 deletes
// this file: the client module of part 5c replaces it.
import { One } from 'one'
import { Linking } from 'react-native'
import { bytecodeVersion } from './app-log'

const log = (message: string) => console.error(`[fixture-ota] ${message}`)

// The patched launcher reads its URL from this file in the documents directory (design 5c, section 10, change 1).
const URL_FILE = 'ferrobase-updates-url'

function serverOf(link: string | null | undefined): string | undefined {
    const found = link?.match(/[?&]server=([^&#]+)/)
    return found ? decodeURIComponent(found[1]) : undefined
}

function errorLine(error: unknown): string {
    const { code, message } = (error ?? {}) as { code?: unknown; message?: unknown }
    const codeText = typeof code === 'string' ? code : 'none'
    const messageText = typeof message === 'string' ? message : String(error)
    return `error code=${codeText} message=${messageText}`
}

async function writeUrl(): Promise<void> {
    const server = serverOf(await Linking.getInitialURL())
    if (!server) {
        log('url none')
        return
    }
    const url = `${server}/hbc-${String(bytecodeVersion)}`
    const documents = One.FileSystem.getDirectories().documents
    await One.FileSystem.writeFile(`${documents}${documents.endsWith('/') ? '' : '/'}${URL_FILE}`, url)
    log(`url ${url}`)
}

// Resolves when the flow of this JS context ends with no reload: after `check none`, `fetch none` or an error. After
// `reload` it does not resolve: the reload ends this JS context, and the next one runs the flow again.
export async function startUpdateFlow(): Promise<void> {
    try {
        await writeUrl()
        const check = await One.Updates.check()
        if (check.type !== 'available') {
            log('check none')
            return
        }
        log(`check available id=${check.manifest.id}`)
        const fetched = await One.Updates.fetch()
        if (fetched.type !== 'fetched') {
            log('fetch none')
            return
        }
        log(`fetch fetched id=${fetched.manifest.id}`)
        log('reload')
        await One.Updates.reload()
    } catch (error) {
        log(errorLine(error))
        return
    }
    await new Promise<never>(() => {})
}
