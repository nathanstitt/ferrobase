import type { Browser, BrowserContext, CDPSession, Page, TestInfo } from '@playwright/test'

// The browser contexts of the tests of a file, and the JS stack of a page whose main thread is blocked.
//
// Each context that a test makes is in the list from the moment it exists, so that the `afterEach` of the file closes
// it also when the test failed half way. A context that stays open keeps its pages, their sockets and their timers
// alive into the later files of the run.
//
// A page that a test watches (`watchStack`) has its debugger on from the start. When the test failed, `closeAll` asks
// the debugger of each such page to pause (Chromium does this on its IO thread, so it works while the main thread runs
// a long script) and attaches the stack of the pause to the test, before the contexts close: a page that was blocked
// shows where. A page that was idle pauses in the probe script, and the stack says so.

const PROBE_URL = 'ferrobase-stack-probe.js'

/** The debugger session of each watched page, with the URL of each of its scripts (a call frame names only its script id). */
const sessions = new WeakMap<Page, { session: CDPSession; urls: Map<string, string> }>()

export interface ContextList {
    /** A new context of `browser`, in the list. */
    newContext(browser: Browser): Promise<BrowserContext>
    /** Puts a context that the test made another way in the list. */
    track(context: BrowserContext): BrowserContext
    /** With `testInfo` of a test that failed: first attaches the stack of each watched page. Then closes every context. */
    closeAll(testInfo?: TestInfo): Promise<void>
}

export function contextList(): ContextList {
    const contexts: BrowserContext[] = []
    return {
        async newContext(browser) {
            const context = await browser.newContext()
            contexts.push(context)
            return context
        },
        track(context) {
            contexts.push(context)
            return context
        },
        async closeAll(testInfo) {
            const list = contexts.splice(0)
            if (testInfo !== undefined && testInfo.status !== testInfo.expectedStatus) {
                for (const context of list) {
                    for (const page of context.pages()) await attachStack(page, testInfo)
                }
            }
            for (const context of list) await context.close()
        },
    }
}

/** Turns the debugger of `page` on (Chromium only), so that `closeAll` can read its stack after a failure. */
export async function watchStack(page: Page): Promise<void> {
    if (page.context().browser()?.browserType().name() !== 'chromium') return
    const session = await page.context().newCDPSession(page)
    const urls = new Map<string, string>()
    session.on('Debugger.scriptParsed', (event) => urls.set(event.scriptId, event.url))
    await session.send('Debugger.enable')
    sessions.set(page, { session, urls })
}

interface CallFrame {
    functionName: string
    location: { scriptId: string; lineNumber: number; columnNumber?: number }
}

async function attachStack(page: Page, testInfo: TestInfo): Promise<void> {
    const watched = sessions.get(page)
    if (watched === undefined || page.isClosed()) return
    const { session, urls } = watched
    let body: string
    try {
        const paused = new Promise<CallFrame[]>((resolve) => session.once('Debugger.paused', (event) => resolve(event.callFrames)))
        await session.send('Debugger.pause')
        // An idle page runs no script that could pause: the probe is one. It ends after the resume; no one reads it.
        session.send('Runtime.evaluate', { expression: `void 0\n//# sourceURL=${PROBE_URL}` }).catch(() => undefined)
        const frames = await paused
        await session.send('Debugger.resume')
        const urlOf = (frame: CallFrame) => urls.get(frame.location.scriptId) ?? `script ${frame.location.scriptId}`
        const top = frames[0]
        const idle = top !== undefined && urlOf(top) === PROBE_URL
        const lines = frames.map(
            (frame) => `    at ${frame.functionName || '(anonymous)'} (${urlOf(frame)}:${frame.location.lineNumber + 1}:${(frame.location.columnNumber ?? 0) + 1})`
        )
        const where = idle ? 'the page paused in the probe: it ran no script of its own' : 'the page paused in a script of its own'
        body = `${where}\n${lines.join('\n')}`
    } catch (error) {
        body = `no stack: ${error instanceof Error ? error.message : String(error)}`
    }
    await testInfo.attach(`JS stack of ${page.url()}`, { body, contentType: 'text/plain' })
}
