# @ferrobase/playwright

Playwright fixtures for the web e2e tests of a Ferrobase app. Each worker gets one `ferrobase test-server` with its own data directory, restored from the seed snapshot. Before each test, the server goes back to its seed. All servers of a run start from one web build.

The package builds on `@ferrobase/client/testing` (see the "Tests" section of `client/README.md`). A `server` here is the `TestServer` of that module.

## Set up

1. Add the package to the app project: `"@ferrobase/playwright": "link:<path>/playwright"`. The package uses the `@playwright/test` of the app (1.64 or later). It imports only its types.
2. In `playwright.config.ts`, use `defineFerrobaseConfig`. It adds a global setup that builds the web app one time for the run:

   ```ts
   import { join } from 'node:path'
   import { defineFerrobaseConfig } from '@ferrobase/playwright'

   export default defineFerrobaseConfig({
       testDir: 'e2e',
       workers: 2,
       fullyParallel: true,
       use: { ferrobase: { app: join(import.meta.dirname, 'app'), reset: 'file' } },
   })
   ```

3. In one file of the tests, put the fixtures on the `test` of your Playwright:

   ```ts
   import { withFerrobase } from '@ferrobase/playwright'
   import { test as base, expect } from '@playwright/test'

   export const test = withFerrobase(base)
   export { expect }
   ```

   If your `test` is extended already, use `yourTest.extend(ferrobaseFixtures)`.

## Example

```ts
import { expect, test } from './fixture'

test('Ann sees her notes', async ({ page, signInPage }) => {
    await signInPage(page, 'ann@example.test')
    await page.goto('/')
    await expect(page.getByTestId('notes-count')).toHaveText('3')
})
```

`e2e/fixture/` of this repository has more examples. They run with `pnpm exec playwright test -c playwright.fixture.config.ts` in `e2e/`.

## The option `ferrobase`

`ferrobase` is a worker option. Set it in `use` of the config or of a project, or with `test.use` in a file. A file with another value gets its own workers.

| Field | Default | What it does |
|---|---|---|
| `app` | `FERROBASE_APP` | The app directory. Use an absolute path. |
| `env` | the setting `seed.env`, else `test` | The seed environment (`--env`). |
| `settings` | none | Settings of the server, each one as `--set <key>=<value>`. A link template can start with `{origin}`. |
| `trustProxy` | `false` | `true`: the loopback address is a trusted proxy (`--trusted-proxy 127.0.0.1/32`), so that `server.fetchFrom(address, …)` sets the client address of a request. |
| `reset` | `test` | `test`: the server goes back to its seed before each test. `file`: before the first test of each file. `never`: no reset. Under Flashwright with more than one worker, the default `testOrder: 'longest-first'` can run files out of order. Do not rely on file order with `reset: 'file'` or `'never'`, or set `testOrder: 'file'`. |
| `binary` | `FERROBASE_BIN`, else `ferrobase` on the PATH | The `ferrobase` binary. |
| `browserClock` | `server` | `server`: `signInPage` and `newContext` set the browser clock of their context to the time of the server. `real`: they leave it. See "The clocks". |

A value of `reset` or `browserClock` that is not in the table stops the worker at its start, before a test.

A reset keeps the process, the URL and the ports of the server. It closes the instance (open sync sockets close with 1012), opens a new instance on a new data directory from the snapshot, with the same build, and deletes the old directory.

A server that no test used yet is at its seed, so the first test of a worker gets no reset. The reset before each test is an automatic fixture that uses the worker's server. So each worker of a project with this `test` starts its server, also for a test that uses no fixture of Ferrobase. When a test fails, Playwright starts a new worker, which gets a new server.

## The cost of a reset

A reset takes about 0.25 s. A start with `--prebuilt` takes about 1.8 s. So `reset: 'test'` adds about 0.25 s to each test after the first test of a worker, and `reset: 'file'` adds it to each file. For a suite with many short tests, `reset: 'file'`, or `'never'` with rows that each test owns, saves that time.

The measurement: brokkr (Linux x86_64, 24 cores, load average 5.4 at the start), the release binary, the example app with its seed in the cache, a prebuilt build, 2026-12-23. A Node script started one server with `startServer`. Then 50 times it wrote one record (`server.records.create`) and timed `await server.reset()` with `performance.now()`. The result: median 248 ms, minimum 227 ms, 90th percentile 279 ms, maximum 290 ms. A start of a server in the same conditions took 1,760 to 1,785 ms.

A reset closes the old instance, copies the snapshot and opens a new instance. A start also computes the SHA-256 of the server binary (about 1.5 s for a binary of 214 MB), which is a part of the snapshot key. A server computes it one time, at its start, and each reset uses the same value.

## The fixtures

- `server` (worker): the test server of the worker. `baseURL` is `server.url`, so `page.goto('/')` opens the app.
- `servers.start(options?)` (test): one more server, from the same build, with its own port and data. The options are `env`, `settings`, `throttles` and `trustProxy`. The `settings` are added to the `settings` of the worker option. The fixture stops each such server at the end of the test.
- `newContext(options?)` (test): a new browser context with the `baseURL` and the `contextOptions` of the project. The options of the call come last. The fixture closes each such context at the end of the test.
- `signInPage(page, email, { server? })` (test): signs the context of `page` in as the user with `email`, with no form. It gives `{ id, token }`. See below.
- `browserLog` (test): the console messages and the page errors of the default context and of the contexts of `newContext()`. `browserLog.entries` has each entry, the oldest first: `{ type, text, url }`, where `type` is the console type (`log`, `error`, `warning`, ...) or `pageerror`. `browserLog.errors()` gives the entries of type `error` and `pageerror`. When a test fails and the log has entries, the log is attached to its report as `browser log`: plain text, one line for each entry (`<type>: <text> (<url>)`). In Chromium, a CSP refusal is a console error.

The fixtures do not change the built-in `page` and `context`.

## signInPage

`signInPage` makes the session in Node with `server.sessionClaim(email)`, which sends the control token. The browser context gets only the single-use claim code: the fixture posts `/_test/claim` with the code, and no control token, through the `request` of the context of `page`. The answer sets the refresh cookie of a browser sign-in (`__Host-fb_refresh`), which auth code writes, in the cookie jar of the context. So the control token is never in a request of the browser, nor in a trace or a report. The refresh cookie of the test user can be in a trace. The project `trace-check` of `e2e/playwright.fixture.config.ts` reads the trace of a failing spec and proves this. The fixture also writes the user id into localStorage, as the last user of the web client, by an init script of the context. At its start, the web client refreshes with the cookie only when it has a last user. The init script does not write when the page has a last user or the sign-out mark already.

Rules:

- Call `signInPage` before the page opens the app, or reload the page after it.
- Each page of the context is then signed in: two pages of one context are two tabs of one session.
- A context with the sign-out mark of the web client (after a sign-out in it) makes no refresh. `signInPage` then throws. Use a new context, or sign in with the form.
- The web client must use the page origin as its server URL.
- The cookie is `Secure` on `http://127.0.0.1`. The fixture specs prove it on Chromium. Firefox treats the local address as secure too, but no spec runs it. WebKit is not supported. `signInPage` throws when the browser does not keep the cookie.

## The clocks

The server starts at the seed clock (with no seed, at the real time). Each reset sets the server clock again in the same way. Auth reads the server clock, so the access tokens end on it. The web client judges the end of each access token on the server clock (it reads the issue time of the token). So a browser clock far from the server clock does not end its tokens.

With `browserClock: 'server'` (the default), `signInPage` and `newContext` set the browser clock of their context to the time of the server, so that the app shows the dates of the seed clock. The built-in `context` is not set: for it, call `syncBrowserClock(pageOrContext, server)` before the page opens the app. After `server.clock.advance()`, the browser clock is behind the server clock until the next `syncBrowserClock`. That is harmless for auth. The set clock is the fake clock of Playwright: in such a context, an uncaught error in a timer callback (`setTimeout`) shows in `browserLog` as a console `error`, not as a `pageerror`. `browserLog.errors()` has both types.

## The build

Without `FERROBASE_PREBUILT`, the global setup of `defineFerrobaseConfig` runs `ferrobase build` one time into a private temporary directory (mode 0700) and sets `FERROBASE_PREBUILT` for the workers. It also sets `FERROBASE_PREBUILT_APP` to the realpath of the app of the build. Each server then starts with `--prebuilt`. The teardown removes the directory. `ferrobase test e2e` sets `FERROBASE_PREBUILT` and `FERROBASE_PREBUILT_APP` itself, and the global setup then does nothing.

Before each start, the fixture compares the realpath of its app with `FERROBASE_PREBUILT_APP`. When they are not the same, the start throws an error: a server never serves the build of another app. When you set `FERROBASE_PREBUILT` yourself and do not set `FERROBASE_PREBUILT_APP`, the fixture does no check and uses your build for each app.

`ferrobase test e2e --app <app> -- <playwright args>` builds one time and then runs `<app>/node_modules/.bin/playwright test` with `FERROBASE_BIN`, `FERROBASE_APP`, `FERROBASE_PREBUILT` and `FERROBASE_PREBUILT_APP` in env (see "Web e2e" in the README of the repository). Playwright gets the `TZ` of the caller, as under `playwright test` alone, and the test servers run on UTC. The command removes the build when Playwright has ended. It sends a SIGTERM on to Playwright. It sends no SIGINT: a Ctrl-C of a terminal reaches Playwright from the terminal. So a SIGINT to the pid of `ferrobase` alone does not stop the run: send it to the process group.

A run builds one app: the global setup refuses projects with two apps or two binaries. A file that sets another app with `test.use` gets an error at the start of its server.

## Isolation

`newContext()` always makes a new context and closes it at the end of the test. The built-in `page` is the page of your Playwright, with its isolation.

Flashwright's default `isolation: 'recycled'` (Chromium only) keeps one browser context for each worker and gives each test a new tab in it, after a reset. `e2e/fixture/isolation.spec.ts` proves that the next test of the worker gets none of these states of the earlier test: cookie, localStorage, sessionStorage, IndexedDB, Cache Storage, service worker, permission, viewport, context route, init script, extra HTTP header, offline and the Playwright fake clock (a fixed time, and a clock installed with no time). It runs under Flashwright and under stock Playwright. No state of this list needs `isolation: 'strict'`. A state that is not in the list is not proven. Known gaps:

- Flashwright resets these states, but no guard proves it: the HTTP cache, the geolocation value, network throttling and HTTP credentials.
- Flashwright does not reset these states: the storage of an origin that no frame of the test visited, the state of the whole renderer process (for example the memory cache of Blink), and a SharedWorker until its last page closes.

Under 'recycled', the tabs of a context share one renderer process (`--renderer-process-limit=1`), so a crash of one tab ends the others too.

## Flashwright and the way back to stock Playwright

The suites of `e2e/` run under Flashwright. `e2e/package.json` has the npm alias `"@playwright/test": "npm:flashwright-test@1.64.1-flashwright.19"`, with an exact version. The specs, the configs and this package import only `@playwright/test`, so no import names Flashwright. `e2e/stock/` runs the specs of `e2e/fixture/` under stock `@playwright/test` 1.65.1 in CI, so the way back is tested.

To go back to stock Playwright:

1. In `e2e/package.json`, replace the alias with a stock version, for example `"@playwright/test": "1.65.1"`. Do the same in `playwright/package.json`, so that this package is checked against the types that `e2e/` runs.
2. Run `pnpm install` in `e2e/` and in `playwright/`, so that the two locks change.
3. Change `tools/check-playwright-image.sh`. Its step 3 fails when a lock of `e2e/` or `playwright/` has stock Playwright.
4. Remove `isolation: 'strict'` from the project `chromium-own-renderer` of `e2e/playwright.storage.config.ts`: the types of stock Playwright have no `isolation`.

What changes:

- Each test gets a new browser context, the isolation of stock Playwright. There is no 'recycled' isolation, and no shared renderer process.
- Stock Playwright has no `testOrder` and ignores it. The `testOrder: 'file'` of `e2e/playwright.fixture.config.ts` is a spread, so the stock types accept it.
- The fixtures, the reset modes, `signInPage` and the clocks do not change.

## No orphans

A test server stops when its stdin closes. Only the worker that started the server holds the other end of that pipe (a browser of the worker does not get a copy). So when a worker dies, also by SIGKILL, each of its servers stops and removes its data directory. A SIGINT to the runner (Ctrl-C) stops the workers, their servers and the build of the run in order. A SIGKILL of a server itself leaves its data directory. `server.pid` is the process id of a server.

`pnpm test` in this directory proves this: `tests/orphans.test.ts` (Node's test runner) kills a process that holds two servers, and interrupts a Playwright run of `tests/runner-probe/`. `e2e/fixture/orphans.spec.ts` kills a worker of the fixtures. Each test checks the pids that its probe recorded and the directories in a TMPDIR of its own. Run them after `cargo build --release`, or set `FERROBASE_BIN`.
