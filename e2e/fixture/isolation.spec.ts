import { expect, test } from './fixture'
import {
    chromiumContextId,
    expectsRecycled,
    GUARD_PATH,
    installedClockState,
    offlineState,
    pageStates,
    statesWhere,
} from './isolation-states'

// The isolation guards of the built-in `page` (ruling 16). Under Flashwright's default `isolation: 'recycled'` (Chromium
// only), a worker keeps one browser context and gives each test a new tab in it after a reset; under stock Playwright,
// each test gets a new context. Test A leaves every state of isolation-states.ts in its context and page; test B, the
// next test of the same worker, finds none of them. `serial` only puts B right after A on one worker (the config is
// `fullyParallel`); the pair is the test. A checks each state with the probe of B after it set it, so a probe that
// cannot see its state fails A, not passes B. Under 'recycled' Flashwright also starts Chromium with
// --renderer-process-limit=1: the tab of B runs in the renderer process of the tab of A.
test.describe.configure({ mode: 'serial' })
// The check that B ran in the context of A reads the Chromium context id over CDP.
test.skip(({ browserName }) => browserName !== 'chromium', 'CDP context id')

const earlier: { origin?: string; contextId?: string } = {}

test('A: a test leaves every guarded state in its context and page', async ({ page, baseURL }) => {
    await page.goto(GUARD_PATH)
    earlier.origin = new URL(page.url()).origin
    earlier.contextId = await chromiumContextId(page)
    // The installed clock on its own first: `fake clock` below sets the same global, so only this check proves that the
    // probe sees a clock with no fixed time.
    await installedClockState.set(page, page.context())
    await page.goto(GUARD_PATH)
    expect(await installedClockState.present(page, page.context()), 'the probe sees a clock installed with no time').toBe(true)
    for (const state of pageStates) await state.set(page, page.context())
    // A new document, as B has: the init script runs only from the next document on.
    await page.goto(GUARD_PATH)
    expect(await statesWhere(pageStates, page, false), 'states that the probes of B do not see').toEqual([])
    await offlineState.set(page, page.context())
    expect(await offlineState.present(page, page.context())).toBe(true)
    expect(earlier.origin).toBe(new URL(baseURL ?? '').origin)
})

test('B: the next test of the worker has none of the states of A', async ({ page, browserName }, info) => {
    // Offline first: while it is on, the goto below does not load.
    expect(await statesWhere([offlineState], page, true), 'states left by A').toEqual([])
    await page.goto(GUARD_PATH)
    expect(new URL(page.url()).origin).toBe(earlier.origin)
    expect(await statesWhere([installedClockState, ...pageStates], page, true), 'states left by A').toEqual([])
    // The guard proves something only if B ran in the recycled context of A under Flashwright, and in a new one under
    // stock Playwright.
    const sameContext = earlier.contextId === (await chromiumContextId(page))
    expect(sameContext, 'B is in the Chromium context of A').toBe(expectsRecycled(info, browserName))
})
