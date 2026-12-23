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

test('Ann sees her notes', async ({ page, server, signInPage }) => {
    await signInPage(page, 'ann@example.test')
    // The server starts at the seed clock; the browser clock must agree with it.
    await page.clock.setSystemTime(await server.clock.now())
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
| `reset` | `test` | `test`: the server goes back to its seed before each test. `file`: before the first test of each file. `never`: no reset. |
| `binary` | `FERROBASE_BIN`, else `ferrobase` on the PATH | The `ferrobase` binary. |

A server that no test used yet is at its seed, so the first test of a worker gets no reset. When a test fails, Playwright starts a new worker, which gets a new server.

## The fixtures

- `server` (worker): the test server of the worker. `baseURL` is `server.url`, so `page.goto('/')` opens the app.
- `servers.start(options?)` (test): one more server, from the same build, with its own port and data. The options are `env`, `settings` and `throttles`. The `settings` are added to the `settings` of the worker option. The fixture stops each such server at the end of the test.
- `newContext(options?)` (test): a new browser context with the `baseURL` and the `contextOptions` of the project. The options of the call come last. The fixture closes each such context at the end of the test.
- `signInPage(page, email, { server? })` (test): signs the context of `page` in as the user with `email`, with no form. It gives `{ id, token }`. See below.
- `browserLog` (test): the console messages and the page errors of the default context and of the contexts of `newContext()`. `browserLog.entries` has each entry, the oldest first: `{ type, text, url }`, where `type` is the console type (`log`, `error`, `warning`, ...) or `pageerror`. `browserLog.errors()` gives the entries of type `error` and `pageerror`. When a test fails, the log is attached to its report. In Chromium, a CSP refusal is a console error.

The fixtures do not change the built-in `page` and `context`.

## signInPage

`signInPage` posts `/_test/session` with `cookie: true` through the `request` of the context of `page`. The answer sets the refresh cookie of a browser sign-in (`__Host-fb_refresh`), which auth code writes, in the cookie jar of the context. The fixture also writes the user id into localStorage, as the last user of the web client, by an init script of the context. At its start, the web client refreshes with the cookie only when it has a last user. The init script does not write when the page has a last user or the sign-out mark already.

Rules:

- Call `signInPage` before the page opens the app, or reload the page after it.
- Each page of the context is then signed in: two pages of one context are two tabs of one session.
- A context with the sign-out mark of the web client (after a sign-out in it) makes no refresh. `signInPage` then throws. Use a new context, or sign in with the form.
- The web client must use the page origin as its server URL.
- The cookie is `Secure` on `http://127.0.0.1`. The fixture specs prove it on Chromium. Firefox treats the local address as secure too, but no spec runs it. WebKit is not supported. `signInPage` throws when the browser does not keep the cookie.

## The clocks

The server starts at the seed clock (with no seed, at the real time). Auth reads the server clock, so the access tokens end on it. The browser clock does not follow the server clock. The web client compares the end of its access token with the browser clock. With a seed clock in the past, set the browser clock before the page opens the app:

```ts
await page.clock.setSystemTime(await server.clock.now())
```

## The build

Without `FERROBASE_PREBUILT`, the global setup of `defineFerrobaseConfig` runs `ferrobase build` one time into a private temporary directory (mode 0700) and sets `FERROBASE_PREBUILT` for the workers. Each server then starts with `--prebuilt`. The teardown removes the directory. `ferrobase test e2e` sets `FERROBASE_PREBUILT` itself, and the global setup then does nothing.

A run builds one app: the global setup refuses projects with two apps or two binaries. A file that sets another app with `test.use` gets the build of the config's app.

## Isolation

`newContext()` always makes a new context and closes it at the end of the test. The built-in `page` is the page of your Playwright, with its isolation.
