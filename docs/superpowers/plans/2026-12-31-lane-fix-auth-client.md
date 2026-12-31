# Lane fix: auth client G175, G177, G176 + G178 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On web, a sign-in does not wait behind a held refresh or sign-out of any tab (G175). A sign-out with an old token ends the server session (G177). The app can end the refresh wait (G176) and the reconnect wait (G178) when it knows that the server answers.

**Architecture:** Each `Auth` gets a cookie lock object (`client/src/auth/refresh.ts`). A refresh and a sign-out run as "yielding" requests: their requests carry an `AbortSignal`. A sign-in aborts the yielding requests of its own `Auth`, posts `yield` on a BroadcastChannel to the other tabs, waits for the Web Lock, and steals it after `SIGN_IN_STEAL_MS`. Existing generation and `endedSessions` checks drop a late answer. G176 adds `auth.renewNow()`; G178 adds `connection.reconnectNow()`. Both have a minimum gap against a tight loop.

**Tech Stack:** TypeScript client (`client/`), vitest 5 (Node 26, with a second run under the React Native globals), Playwright (Flashwright) on Chromium for `e2e/`, the Rust server binaries `ferrobase` and `ferrobase-test`.

**Spec:** /Users/nas/code/ferrobase-control/inputs/lane-fix/tinycld-g175-g177.md, /Users/nas/code/ferrobase-control/lane-fix-brief.md ("Order" points 3 and 4), the owner ruling for G175 (copied to "G175 design" below), and the G178 addition from the controller (2026-12-31).

## Global Constraints

- TDD: each test is red on an assertion first, then green. A regression pin that is green before the change says so in its task.
- No sleeps and no time bounds in tests, except HANG_GUARD. A wait is on an event (a proxy event, a lock grant, a DOM state, `expect(...).toBeVisible()` with the config's default timeout as the hang guard). Do not set a `timeout` option on a wait.
- In unit tests, the 2 s steal and every back-off wait are driven by fake timers (`vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })`, plus `'Date'` in the G114 block of `auth-refresh.test.ts`). In the real-browser frozen-tab test the 2 s is the client's own timer (product behaviour); the test waits for the DOM.
- No fixed ports: the proxy listens on port 0; run e2e with `FERROBASE_E2E_PORT` set to a free port from the OS. No real network (loopback only).
- Tests that list keys, events or files compare sets or ordered lists of names, not counts alone.
- No new process-wide state: the yield registry, the BroadcastChannel and the listeners belong to one `Auth` or one connection. No module-level mutable variable.
- No `AbortSignal.any`, `AbortSignal.timeout`, `signal.reason` or `throwIfAborted`: the React Native run (`tests/react-native-globals.ts`) has none.
- `client/src/auth/index.ts` does not import `react-native`.
- Node 26: prefix each node command with `source ~/.nvm/nvm.sh && nvm use 26 &&`. Never `npx`; use `pnpm exec` after `pnpm install --frozen-lockfile` (in `client/`, `e2e/`, `example/`).
- Cargo env (Mac only): `CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-lane-fix/target FERROBASE_HERMESC=/Volumes/builds/cargo/hermesc/hermesc FERROBASE_REQUIRE_HERMESC=1`. Below this is `$CARGO_ENV`.
- Each command runs in the foreground. Stage named paths only. Each commit compiles. No mention of AI in commits.
- Write comments and README text in ASD-STE100, as the existing code does.

## Shared commands

- Binaries (once, and again after a Rust change; this plan changes no Rust): `cd /Users/nas/code/ferrobase-lane-fix && env $CARGO_ENV cargo build --release -p ferrobase && env $CARGO_ENV cargo build --release -p ferrobase --features test-support --bin ferrobase-test && ln -sfn /Volumes/builds/cargo/ferrobase-lane-fix/target/release target/release`
- Unit (Node): `source ~/.nvm/nvm.sh && nvm use 26 && cd /Users/nas/code/ferrobase-lane-fix/client && CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-lane-fix/target pnpm exec vitest run <files> -t '<name>'`
- Unit (React Native globals): the same with `--config vitest.react-native.config.ts`.
- Typecheck: `pnpm exec tsc --noEmit` in `client/`, `e2e/`, `example/`.
- e2e: `source ~/.nvm/nvm.sh && nvm use 26 && cd /Users/nas/code/ferrobase-lane-fix/e2e && FERROBASE_E2E_PORT=$(node -e "const s=require('net').createServer().listen(0,()=>{console.log(s.address().port);s.close()})") pnpm exec playwright test auth-yield.spec.ts`

## Facts checked against the code (5ce0e86db)

- `underCookieLock` (refresh.ts:32) runs `work` at once when no `document` exists, else under `REFRESH_LOCK` with no time limit and no abort. Callers: index.ts:1199 (`signIn`), :1207 (`adoptSession`), :1223 (`signOut`), :1234 (`signOutAll`); account.ts:102 (`acceptInvite`), :106 (`setup`); mfa.ts:120 (`verifyMfa`), :134 (`confirmMfaEnrol` with a pending step), :174 (`verifyOtp`); provider.ts:281 (`finishProvider`, sign-in purposes).
- `refresh` (index.ts:714) runs under `underRefreshLock` on every platform that has `navigator.locks` (web, Node; not React Native). One cycle is up to 2 R3 (`refreshCycle`, :496), plus 1 after `refresh_superseded` (`askRefresh`, :513), each up to `REFRESH_TIMEOUT_MS` 25 s (:142).
- `callRoute` (http.ts:327) makes its own `AbortController` for the time limit only; no caller can abort it.
- Back-off: `REFRESH_BACKOFF_MS = [5_000, 15_000, 45_000, 60_000]` (index.ts:145), `cycleFailed` ±20 % (:481-486), `inBackoff` (:492), the refresh fails at once in the wait (:724). Only `resetBackoff` at a good answer (:737) and at a sign-in (`signedInWith`, :1061) ends it.
- `bearerForSignOut` (index.ts:1002) sends one R3 and does not handle `refresh_superseded`. `sendSignOut` (:1017) then sends R4/R5 with the old access token from memory, if one exists, else rejects.
- R4 ends a session with a refresh token of any generation of its family (`sign_out_refresh`, crates/ferrobase-auth/src/sessions.rs:1326-1351; README "A sign-out ends the session with any refresh token of it, also an old one"). R5 needs a bearer (session_routes.rs:93-103) and sets no cookie. R3 never clears the cookie on `refresh_superseded` (session_routes.rs:355-372).
- The server's reissue count goes back to 0 only at a good rotation (sessions.rs:1286): the count of lost answers that a session survives does not depend on the rate.
- The client listens to `storage` only (index.ts:676-680). No `online`, no `visibilitychange`. `AppState` is used only in `updates.native.ts:85`.
- Reconnect: `RECONNECT_DELAYS_MS = [250, 500, 1000, 2000, 5000, 10_000]` (connection.ts:595), `RECONNECT_JITTER = 0.2` (:616), `retryLater` (:2642-2654) arms `reconnectTimer`; `attempt` (:732) goes back to 0 at `ready`. The last wait is 8 to 12 s. `Connection` has no "connect now" member.
- Node 26 has `navigator.locks` with `steal` and `signal` (`steal` with `signal` is `NotSupportedError`) and `BroadcastChannel` between two objects of one thread (checked with Node v26.14.0).
- The existing test `web: a sign-out and a sign-in wait for the R3 of another tab, and the jar keeps the new cookie` (auth-refresh.test.ts:287) pins the old wait. Task 3 replaces it.
- `e2e/proxy.ts` is a TCP proxy with connection-level holds only. Pages can load through a proxy origin and sign in (`e2e/offline.spec.ts:153-161`). Chromium freeze with CDP is in `e2e/storage/locks.spec.ts:417-418`.
- The example has no "sign out everywhere" button (`example/app/index.tsx:48,656`).

## G175 design (owner ruling, binding)

1. A sign-in (every path in the list above) aborts the held cookie request of its own `Auth` at once, then asks for the lock.
2. It posts `{ t: 'yield' }` on the BroadcastChannel `YIELD_CHANNEL`. Each other `Auth` of the origin aborts its yielding requests (held, or still in the lock queue). A request that gives way fails fast and releases the lock. The sign-in's request starts only after the lock is granted, so after the old fetch was aborted.
3. When the lock is not granted in `SIGN_IN_STEAL_MS` (2 000 ms), the sign-in takes it with `navigator.locks.request(REFRESH_LOCK, { steal: true }, …)`.
4. A late answer changes no state of the new session: the generation and `endedSessions` checks drop it.
   - A refresh that gives way rejects with a `TypeError` (network class), starts no back-off wait, and does not end any session.
   - A sign-out that gives way: the local sign-out already ended. `(await result.server)` is `{ serverEnded: false, error: FerrobaseError('aborted') }`. The request may have reached the server (limit B).
5. A sign-out never aborts a sign-out. Only a sign-in posts `yield`. A sign-out queued behind another tab's held sign-out is sent and confirmed when that one ends.
6. Public wait state: `auth.signInWaiting: boolean`, a field of the store. `subscribe` reports each change. It is true from the lock request of a sign-in until the grant or the steal.
7. README records the limits A, B, C (text in Task 4).
8. React Native and Node with no `document`: a sign-in runs at once, posts nothing, and steals nothing. The refresh lock stays as it is.

Decisions of this plan (reversible, made here):
- A sign-in also aborts a sign-out that is queued, not yet held, when it saw the `yield` (it leaves the lock queue through the `signal` of `locks.request`). Reason: else the lock queue order runs the older sign-out first, and after a steal that sign-out would run after the new sign-in and end the new session with the new cookie.
- A sign-in does not abort another sign-in, but it can steal the lock from one after 2 s (a frozen holder can be a sign-in). Result: the later sign-in's cookie or the earlier one wins; both are of a user who signed in on this browser; G131 catches another user at the next refresh.
- The error code of a sign-out that gave way is `aborted` (a client code, as `offline`).

## Review Focus

1. A sign-out pressed before a sign-in that the lock queue runs after it (a steal reorders the queue): it must not end the new session. Test in Task 3 (`a queued sign-out that saw a yield gives way and sends nothing`) and Task 4 (`after a steal, a sign-out queued before the sign-in sends nothing`).
2. Two sign-ins at once in two tabs: neither aborts the other; the second gets the lock after the first, or by steal after 2 s. Test in Task 4 (`two sign-ins at once: each ends signed in, one after the other`).
3. A refresh that gives way while its `shared` callers wait: every caller gets the same `TypeError`, and the next call sends R3 at once (no back-off). Test in Task 3.
4. A tab that is frozen, then resumes after the steal: its work goes on; its late answer must not change the new tab's state, and its own state stays of the same user. Test in Task 4 (unit, signal-ignoring fetch) and the e2e pin of limit A.
5. `renewNow()` / `reconnectNow()` called in a tight loop or from many events at once: at most one cycle or one attempt per gap. Tests in Task 6 and Task 7.

---

### Task 1: The hold proxy and the browser fact (STOP gate)

**Files:**
- Create: `e2e/hold-proxy.ts`
- Create: `e2e/auth-yield.spec.ts` (first test only)

**Interfaces:**
- Produces: `startHoldProxy(targetPort: number): Promise<HoldProxy>` with
  - `port: number`, `url: string` (`http://127.0.0.1:<port>`)
  - `holdNext(method: string, path: string): HeldRequest` — the next matching request waits in the proxy and does not reach the server.
  - `delayNext(method: string, path: string): HeldRequest` — the next matching request goes to the server at once; the whole answer (status, headers with `Set-Cookie`, body) waits in the proxy.
  - `HeldRequest`: `arrived: Promise<void>` (the request is in the proxy; for `delayNext`, the server answered), `aborted: Promise<void>` (the browser closed the request before it got the answer), `release(): void` (forward, or write the answer; after an abort the write goes to a closed socket and the browser gets nothing), `deliverAfterAbort(): Promise<number>` (for `holdNext`: send the request to the server after the abort; gives the status), `fail(): void` (destroy the browser's socket).
  - `seen(method, path): Promise<void>` (resolves at the arrival of such a request), `answers(path): number[]` (statuses that the proxy gave to the browser, in order), `close(): Promise<void>`.
  - WebSocket upgrades are piped to the server unchanged.
- Use `node:http` with `agent: false` upstream, so each request has its own upstream socket. Detect an abort with `res.on('close')` before `res.writableEnded`. Fire each event at most once.

- [ ] **Step 1: Write the fact test (no client code)**

`test('a fetch that the page aborts drops its late answer and its Set-Cookie', …)` in `e2e/auth-yield.spec.ts` (Chromium only, as `auth.spec.ts`):
1. Proxy to `port`; `signIn(page, 'alice', proxy.url)`; `const before = cookieValue(await context.cookies())` (the `__Host-fb_refresh` value).
2. `const held = proxy.delayNext('POST', '/api/auth/refresh')`; in the page: `fetch('/api/auth/refresh', { method:'POST', credentials:'include', headers:{'content-type':'application/json'}, body:'{}', signal })` with a controller kept on `window`.
3. `await held.arrived` (the server rotated the cookie); in the page `controller.abort()`; `await held.aborted`; `held.release()`.
4. `expect(cookieValue(await context.cookies())).toBe(before)`.
5. Positive control in the same test: a second `delayNext`, no abort, `release()`, the fetch resolves, and the cookie value is not `before`.

- [ ] **Step 2: Run it**

Run: the e2e command with `-g 'drops its late answer'`.
Expected: PASS (a fact of Chromium). **If the first assertion fails, STOP: report to the controller before any other task** (brief point 3: owner item).

- [ ] **Step 3: Typecheck `e2e/` and commit**

```bash
git add e2e/hold-proxy.ts e2e/auth-yield.spec.ts
git commit -m "test(e2e): an HTTP proxy that holds one request, and the fact that an aborted fetch drops its cookie"
```

### Task 2: Real-browser specs of G175 (red) and the example's sign-out-all button

**Files:**
- Modify: `example/app/index.tsx` (a `Pressable` `testID="sign-out-all"` next to `sign-out`, calling `void auth.signOutAll()`, in the same hook as `signOut` at :48)
- Modify: `e2e/auth-yield.spec.ts`

**Interfaces:**
- Consumes: `HoldProxy` (Task 1), `signIn`/`signInOnForm` (`e2e/sign-in.ts`).
- Each test: one browser context; every page on `proxy.url` (one origin: one lock manager, one channel, one jar). `contexts.newContext` / `closeAll` as `auth.spec.ts`. Capture the session id of a sign-in with `page.waitForResponse('**/api/auth/sign-in')` and its JSON `session.id`.

- [ ] **Step 1: Write the tests**

1. `same tab: a sign-in during a held sign-out-all leaves at once and the app shows` — A signed in; `holdNext('POST','/api/auth/sign-out-all')`; click `sign-out-all`; `await held.arrived`; `signInOnForm(A,'alice')`; `await held.aborted`; `await proxy.seen('POST','/api/auth/sign-in')`; `expect(A.getByTestId('notes-count')).toBeVisible()`. The held request is never released.
2. `other tab: a sign-in during a held sign-out-all of another tab leaves at once` — as 1, the sign-out in A, the sign-in in B.
3. `a sign-in during a held refresh and then a sign-out leaves at once` — `holdNext` R3; open tab A (its `start()` sends R3; `await held.arrived`); tab B clicks `sign-out-all` (its server call waits for the lock); tab C signs in. Expect: `held.aborted`, the app in C visible, and `proxy.answers('/api/auth/sign-out-all')` is `[]` (B sent nothing).
4. `a late R3 answer of an aborted refresh does not change the new cookie` — `delayNext` R3 in tab A; `await held.arrived`; sign-in in B; `await held.aborted`; read the cookie value `after`; `held.release()`; `expect(cookie).toBe(after)`; reload B; in B `fetch('/api/auth/refresh')` gives `session.id` equal to the sign-in's session id.
5. `a late R5 answer of an aborted sign-out-all does not end the new session` — `delayNext` R5 in tab A (the server ran it: the old session ended); sign-in in B; `held.release()`; reload B: `notes-count` visible, and B's R3 gives the sign-in's session id.
6. `a holder in a closed tab does not hold the sign-in back` — `holdNext` R3 in tab A; `await held.arrived`; `A.close()`; sign-in in B; app visible.
7. `a holder in a frozen tab does not hold the sign-in back` — `holdNext` R3 in A; `await held.arrived`; CDP `Page.setWebLifecycleState { state: 'frozen' }` on A; sign-in in B; `expect(B.getByTestId('notes-count')).toBeVisible()` (the client steals after its own 2 s; no test timer).
8. `limit A pin: the late answer of a frozen holder after the steal` — continue 7: `held.release()` (forward A's R3 with the old cookie); wait for `proxy.answers('/api/auth/refresh')` to hold A's answer (an event of the proxy); reload B; assert the observed fact: B shows `notes-count` as alice (the same user's older session) or `sign-in`. Pin the one outcome that Chromium gives on the first green run, and name it in the test title and in README limit A. Never another user (there is none in this context).
9. `limit B pin: an aborted R5 that reaches the server after the sign-in ends the new session` — `holdNext` R5 in A; sign-in in B; `await held.aborted`; `await held.deliverAfterAbort()` is 204; B gets close 4003 and shows `sign-in` (fail closed).
10. `a sign-out behind another tab's held sign-out is sent and confirmed` (regression pin; green before and after) — `holdNext` R5 in A (A pressed `sign-out-all`); B clicks `sign-out`; `held.fail()`; expect `proxy.answers('/api/auth/sign-out')` to become `[204]`, and a later R3 with the old cookie (in the page) is 401.

- [ ] **Step 2: Run them and record red**

Run: e2e command. Expected: 1-3 and 7 FAIL on `toBeVisible` / `held.aborted` (the sign-in waits up to 30-55 s; HANG_GUARD-style default expect timeout); 4, 5 FAIL on `held.aborted`; 6 and 10 PASS (closed tab releases the lock; pin). Copy the failing assertion lines to the task report.

- [ ] **Step 3: Typecheck `example/` and `e2e/`, commit**

```bash
git add example/app/index.tsx e2e/auth-yield.spec.ts
git commit -m "test(e2e): a sign-in during a held refresh or sign-out (red until the yield lands)"
```

### Task 3: Abortable cookie requests and the yield (same tab, other tab)

**Files:**
- Modify: `client/src/auth/http.ts:327` — `callRoute(fetcher, base, request, timeoutMs, signal?: AbortSignal)`: an abort of `signal` aborts the own controller (add a listener with `{ once: true }`, remove it in `finally`; no `AbortSignal.any`).
- Modify: `client/src/auth/refresh.ts` — add `YIELD_CHANNEL = 'ferrobase-refresh-yield'`, `cookieLock(...)`; remove `underCookieLock`.
- Modify: `client/src/auth/index.ts` — `refreshRoute`, `route` for sign-out take a signal; `refresh` (:714) and `sendSignOut` callers (:1223, :1234) run through `cookie.yielding`; `refreshCycle` (:496) does no second R3 and no `cycleFailed` when the signal aborted.
- Create: `client/tests/auth-yield.test.ts`
- Modify: `client/tests/auth-refresh.test.ts:287` (replace the test, see Step 1).

**Interfaces:**
- Produces (refresh.ts):
```ts
export const YIELD_CHANNEL = 'ferrobase-refresh-yield'
export interface CookieLock {
    /** A refresh or a sign-out request on web: under REFRESH_LOCK; gives way (its signal aborts) when a sign-in of this browser comes. Elsewhere: `work` with a signal that never aborts (the refresh keeps `underRefreshLock`). */
    yielding<T>(work: (signal: AbortSignal) => Promise<T>, gaveWay: () => Error): Promise<T>
    /** Aborts each yielding request of this Auth (held or queued). */
    giveWay(): void
}
export function cookieLock(): CookieLock
```
  - Web is `document !== undefined` (as `underCookieLock` today). On web, `yielding` registers an `AbortController` in a `Set` of this lock object before it asks for the lock, passes `{ signal }` to `locks.request` (a queued request leaves the queue), checks `signal.aborted` at the grant (then throws `gaveWay()` and sends nothing), and deletes the entry in `finally`. An `AbortError` of `locks.request` becomes `gaveWay()`.
  - On web, `cookieLock()` opens one `BroadcastChannel(YIELD_CHANNEL)` when `BroadcastChannel` exists; a message whose data is `{ t: 'yield' }` calls `giveWay()`; other data is ignored.
  - The refresh on a platform with `navigator.locks` and no `document` (Node) keeps `underRefreshLock` with no abort.
- Error of a refresh that gave way: `new TypeError('A sign-in in this browser came: the refresh gave way')`. Of a sign-out: `new FerrobaseError('aborted', 'A sign-in in this browser came before the server answered: the sign-out request was aborted')`.
- Task 3 adds a provisional `signInLock` in index.ts: `cookie.giveWay()`, `channel.postMessage({ t: 'yield' })`, then `underRefreshLock(work)` on web, `work()` elsewhere. Task 4 replaces it with the steal and the wait state.

- [ ] **Step 1: Write the failing tests** (`auth-yield.test.ts`; `vi.stubGlobal('document', {})` in `beforeEach`, `vi.unstubAllGlobals()` in `afterEach`; two `createAuth` objects with one `plainStorage` are two tabs; a fake fetch that records `sent <path>` and, at the abort of `init.signal`, records `aborted <path>` and rejects with `DOMException('…','AbortError')`; a "held" route never answers)

1. `same tab: a sign-in aborts the held sign-out-all, and its request goes after the abort` — `events` equals `['sent /api/auth/sign-out-all', 'aborted /api/auth/sign-out-all', 'sent /api/auth/sign-in']`; `auth.state` is `signedIn`; `(await result.server)` is `{ serverEnded: false, error: expect.objectContaining({ code: 'aborted' }) }`.
2. `other tab: a sign-in aborts the held refresh of another tab; that refresh rejects as the network does and starts no wait` — A's `accessToken()` rejects with a `TypeError` that is not a `FerrobaseError`; `A.state` stays `signedIn`; A's next `accessToken()` sends R3 at once (`count('/api/auth/refresh')` grows by 1 with no clock step).
3. `each shared caller of a refresh that gave way gets the same TypeError` — three `A.accessToken()` before the sign-in; all three reject with one error object (`toBe`).
4. `a queued sign-out that saw a yield gives way and sends nothing` — A holds R3; B `signOutAll()` (queued); C signs in. B's sent paths are `[]`; B's `server.error.code` is `aborted`; C is `signedIn`.
5. `a sign-out does not abort a sign-out: one behind another tab's held sign-out is sent and confirmed` — A `signOutAll()` held; B `signOut()`; A's R5 signal is not aborted; release A with 204; B's events include `sent /api/auth/refresh` then `sent /api/auth/sign-out`; `(await B.server)` is `{ serverEnded: true, error: null }`.
6. `a late answer of an aborted refresh changes nothing` — a fetch that ignores the signal for R3 (models a request already answered); A's own sign-in (same `Auth`) comes; the late R3 body of session `s1` resolves after; `A.session?.id` is the sign-in's `s2`; a late `401 invalid_refresh` for the aborted R3 leaves `A.state` `signedIn` with `s2`.
7. `without a document (React Native), a sign-in posts no yield and aborts nothing` — no `document` stub; a test `BroadcastChannel(YIELD_CHANNEL)` gets no message; a held R3 of the same `Auth` is not aborted.

Replace auth-refresh.test.ts:287 with `web: a sign-in aborts the R3 of another tab, and the jar keeps the new cookie` — the same set-up; no lock spy; `oldTab`'s call rejects as the network does; the proxy's `r3` entry of that R3 is `lost`; `release()` after the sign-in changes no cookie; R3 with `proxy.cookie()` is 200 and gives the sign-in's session id.

- [ ] **Step 2: Run red**

Run: unit command with `tests/auth-yield.test.ts tests/auth-refresh.test.ts`. Expected: FAIL (1-5: the sign-in waits, assertions on `events`; 6: passes only after the abort exists — if it is green before, mark it as a pin in the report; 7: PASS as a pin of today's behaviour).

- [ ] **Step 3: Implement** the interfaces above. `refreshCycle(token, began, signal)`: after a failure, `if (signal.aborted) throw gaveWay()` before the retry and before `cycleFailed`. `askRefresh` passes the signal to every R3. `bearerForSignOut` and `send` in `sendSignOut` pass it.

- [ ] **Step 4: Run green** — the same command, then with `--config vitest.react-native.config.ts`; `pnpm exec tsc --noEmit` in `client/`. Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add client/src/auth/http.ts client/src/auth/refresh.ts client/src/auth/index.ts client/tests/auth-yield.test.ts client/tests/auth-refresh.test.ts
git commit -m "fix(client/auth): a web sign-in aborts the held refresh or sign-out of each tab (G175)"
```

### Task 4: The steal, the wait state, every sign-in path, and the docs of G175

**Files:**
- Modify: `client/src/auth/refresh.ts` (`signIn` on `CookieLock`), `client/src/auth/state.ts` (`signInWaiting: boolean` in `AuthFields`, default `false`), `client/src/auth/index.ts` (getter, export `SIGN_IN_STEAL_MS`, `context.signInLock`), `client/src/auth/account.ts:102,106`, `client/src/auth/mfa.ts:120,134,174`, `client/src/auth/provider.ts:281` (use `context.signInLock`; drop the `underCookieLock` imports).
- Modify: `example/app/sign-in.tsx` (a `Text testID="sign-in-waiting"` shown while `auth.signInWaiting`, read with `useSyncExternalStore(auth.subscribe, …)` as `_layout.tsx:23`; an `isVisible` style sub-component, no `&&` in JSX).
- Modify: `e2e/auth-yield.spec.ts` (test 7: before the app shows, `expect(B.getByTestId('sign-in-waiting')).toBeVisible()`).
- Modify: `client/README.md:96-107` ("The refresh of `createAuth`").
- Test: `client/tests/auth-yield.test.ts`

**Interfaces:**
- Produces:
```ts
export const SIGN_IN_STEAL_MS = 2_000          // refresh.ts, re-exported from auth/index.ts
interface CookieLock { signIn<T>(work: () => Promise<T>): Promise<T> }   // added
interface Auth { readonly signInWaiting: boolean }                       // documented in the interface
// context of account.ts / mfa.ts / provider.ts:
signInLock<T>(work: () => Promise<T>): Promise<T>
```
- `CookieLock.signIn` on web: `giveWay()`; post `{ t: 'yield' }`; set waiting (a count of sign-ins that wait; the field is `count > 0`); `locks.request(REFRESH_LOCK, { signal: queued.signal }, run)`; a `setTimeout` of `SIGN_IN_STEAL_MS` aborts `queued` and calls `locks.request(REFRESH_LOCK, { steal: true }, run)` (no `signal` with `steal`); a flag stops a second `run`; clear the timer at the grant; waiting goes down at the grant, the steal or a failure. Elsewhere: `work()`, no wait state change.
- `cookieLock({ onWaiting: (waiting: boolean) => void })` is the final signature; index.ts passes `(waiting) => store.update({ signInWaiting: waiting })`.

- [ ] **Step 1: Write the failing tests** (fake timers `setTimeout`/`clearTimeout`)
1. `a sign-in steals the lock of a holder that does not give way, after SIGN_IN_STEAL_MS` — the test holds `REFRESH_LOCK` with `navigator.locks.request(REFRESH_LOCK, () => new Promise(() => {}))` (no channel: a frozen tab); `signIn`; `advanceTimersByTimeAsync(SIGN_IN_STEAL_MS - 1)` → no `sent /api/auth/sign-in`, `auth.signInWaiting` is `true`; `advanceTimersByTimeAsync(1)` → the sign-in resolves, `signInWaiting` is `false`, and the holder's `request` promise rejects with `name === 'AbortError'`.
2. `signInWaiting is reported through subscribe, typed boolean` — the values that a listener reads are `[true, false]`; `const waiting: boolean = auth.signInWaiting` compiles (tsc).
3. `after a steal, a sign-out queued before the sign-in sends nothing` — a raw holder; B `signOut()` queued; C signs in; steal; B's sent paths are `[]`; B's server code `aborted`; C `signedIn`.
4. `two sign-ins at once: each ends signed in, one after the other` — A and B sign in at once; both resolve `signedIn`; `sent /api/auth/sign-in` twice and never two in flight at once (the fake fetch records the most in flight: `1`).
5. `every sign-in path gives way the same` — `it.each` over `acceptInvite`, `setup`, `verifyMfa`, `confirmMfaEnrol` (pending step), `verifyOtp`, `finishProvider` (purpose `sign_in`), `adoptSession`: during a held sign-out-all of the same `Auth`, the held request is aborted before the path's own request (`events` order as Task 3 test 1). Reuse the route fakes of `auth-account.test.ts`, `auth-mfa.test.ts`, `auth-provider.test.ts`.
6. `without a document a sign-in never sets signInWaiting` — no stub; a raw holder; `signIn` resolves; the listener saw no change of `signInWaiting`.

- [ ] **Step 2: Run red** — unit command, `tests/auth-yield.test.ts`. Expected: FAIL on 1-5 (no steal, no field, the paths wait); 6 FAIL to compile until the field exists — the red is the tsc error of test 2/6, then the assertion.
- [ ] **Step 3: Implement** the interfaces.
- [ ] **Step 4: README** — in "The refresh of `createAuth`" replace "so a sign-in can wait for a refresh that runs" and add a part "**A sign-in and the lock (web).**": a sign-in aborts the refresh or sign-out of each tab that holds or waits for the lock, and takes the lock after at most `SIGN_IN_STEAL_MS` (2 s); `auth.signInWaiting` is true while it waits (show it on the sign-in button); a refresh that gives way rejects with a `TypeError`; a sign-out that gives way gives `server.error.code === 'aborted'`; a sign-out never aborts another sign-out. Then "**Known limits.**" A, B, C, in the words of the owner ruling (A with the pinned outcome of Task 2 test 8, and "Chrome's energy saver does not freeze a page that holds a Web Lock"; B; C). Add `aborted` to the client codes in the `FerrobaseError` doc comment (protocol.ts:491).
- [ ] **Step 5: Run green** — unit (Node and RN config) for `auth-yield`, `auth-refresh`, `auth-local`, `auth-account`, `auth-mfa`, `auth-provider`; tsc in `client/`, `example/`, `e2e/`; then the e2e command (all of `auth-yield.spec.ts`) and `auth.spec.ts`. Expected: PASS, with Task 2 tests 1-9 now green.
- [ ] **Step 6: Commit**

```bash
git add client/src/auth/refresh.ts client/src/auth/state.ts client/src/auth/index.ts client/src/auth/account.ts client/src/auth/mfa.ts client/src/auth/provider.ts client/src/protocol.ts client/tests/auth-yield.test.ts client/README.md example/app/sign-in.tsx e2e/auth-yield.spec.ts
git commit -m "fix(client/auth): a sign-in steals the lock after 2 s, and the app can show why it waits (G175)"
```

### Task 5: G177 — a sign-out after `refresh_superseded`

**Files:**
- Modify: `client/src/auth/index.ts:1002-1052` (`bearerForSignOut`, `sendSignOut`)
- Test: `client/tests/auth-refresh.test.ts` (G114 block: real server, `refreshProxy`, `otherProcess`)
- Modify: `client/README.md` (`refresh_superseded` part)

**Interfaces:**
- `bearerForSignOut(token, user, foundOther, signal)`: after `refresh_superseded`: with a stored token, read `storage.get(keys.refresh)` one time; when it is not null and not `token`, send R3 with it. With the cookie (`token === null`), send R3 one time more (the jar can hold the newer cookie). A second `refresh_superseded` throws it.
- `sendSignOut`: when the error is `refresh_superseded`, `refreshToken !== null`, and there is no `live` bearer: send R4 `{ refreshToken }` with no bearer and `credentials: 'omit'` (R4 ends the session with a token of any generation, sessions.rs:1326-1351). For `/sign-out` that is the result. For `/sign-out-all` the result is a rejection `FerrobaseError('refresh_superseded', 'This session ended on the server; the other sessions of the user did not end: R5 needs a live access token')` (owner decision 1).
- On web after a second `refresh_superseded`: throw it (no R4 with a cookie whose user is not known).

- [ ] **Step 1: Write the failing tests**
1. `a sign-out with a superseded stored token and no access token ends the session on the server` — A signs in (storage S, plain P); `otherProcess({ refreshToken: T1 })` rotates and uses the pair (T1 is late); B = `createAuth({ storage: S, plainStorage: P, fetch: proxy.fetch })`, not started; `(await (await B.signOut()).server)` equals `{ serverEnded: true, error: null }`; R3 with the other process's token (realFetch) is 401 `invalid_refresh`.
2. `web: a sign-out whose R3 is superseded sends R3 one time more with the cookie, and ends the session` — `vi.stubGlobal('document', {})`; proxy with `browser`; jar = T1 cookie; `otherProcess({ cookie })` gives the newer cookie; `delayNext(REFRESH)`; tab (not started) `signOutAll()`; at `held`, `proxy.setCookie(newer)`, `release()`; `server` is `{ serverEnded: true, error: null }`; `proxy.r3.map(s => s.status)` is `[409, 200]`; R3 with the newer cookie is 401.
3. `signOutAll with a superseded stored token ends this session and reports refresh_superseded` — as 1 with `signOutAll()`; `server.error.code` is `refresh_superseded`, `serverEnded` false; R3 with the other process's token is 401.
- [ ] **Step 2: Run red** — unit command, `tests/auth-refresh.test.ts -t 'superseded'`. Expected: 1 and 3 FAIL (`serverEnded: false`, error `refresh_superseded`, and the R3 check gives 200); 2 FAIL (`r3` is `[409]`).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: README** — `refresh_superseded` part: "A sign-out after `refresh_superseded` reads the newer stored token one time, or on web sends R3 one time more. With no newer token it sends R4 with the old token, which ends the session; `signOutAll()` then reports `refresh_superseded`, as the other sessions did not end."
- [ ] **Step 5: Run green** — unit (Node and RN config) `auth-refresh.test.ts`, `auth-local.test.ts`; tsc `client/`.
- [ ] **Step 6: Commit**

```bash
git add client/src/auth/index.ts client/tests/auth-refresh.test.ts client/README.md
git commit -m "fix(client/auth): a sign-out after refresh_superseded ends the session on the server (G177)"
```

### Task 6: G176 — `auth.renewNow()`

**Files:**
- Modify: `client/src/auth/index.ts` (`Auth.renewNow`, `RENEW_NOW_GAP_MS`, `start()` :1130, listeners next to :676)
- Test: `client/tests/auth-refresh.test.ts` (G114 block)
- Modify: `client/README.md` ("Backoff" part)

**Interfaces:**
- Produces:
```ts
/** The shortest time from the end of a failed refresh cycle to a cycle that `renewNow` starts. */
export const RENEW_NOW_GAP_MS = 5_000
interface Auth {
    /** Ends the wait after failed refresh cycles and renews now: as accessToken(). Within RENEW_NOW_GAP_MS of the last failed cycle it waits for the rest of that time first. The count of failed cycles stays. It also calls reconnectNow() of the attached connection (Task 7). */
    renewNow(): Promise<string | null>
}
// internal, also used by the auth link (Task 7):
function endWait(): Promise<void>   // backoff.until = min(backoff.until, backoff.from + RENEW_NOW_GAP_MS); waits until then on a timer; one shared timer
```
- Guard (decided here): (a) every caller shares one refresh (`shared`, index.ts:714); (b) `failedCycles` is not reset, so a failed early cycle starts the next, longer wait; (c) a cycle never starts sooner than `RENEW_NOW_GAP_MS` after the last failed cycle ended. Reason: the server's reissue count resets only at a good rotation (sessions.rs:1286), so the count of lost answers that a session survives is fixed; the only lever is the rate, and (c) keeps a loop of `renewNow` at the rate of the first step of the normal back-off.
- Callers (decided here):
  - `start()` called again after a start that failed offline calls `endWait()` before its refresh. Reason: an app calls `start()` again only as its own "Try again"; (c) bounds a loop.
  - `online` (`globalThis.addEventListener`, where it exists) and `visibilitychange` to `visible` (`document.addEventListener`, where it exists): when `backoff !== null` and the state is `unknown` or `signedIn`, call `renewNow()`; a network-class failure is ignored, another failure goes to `reportError`. The listeners live as long as the page, as the `storage` listener (index.ts:673-680).
  - React Native: no automatic call (the module does not import `react-native`). README: call `auth.renewNow()` at `AppState` `active` and at a NetInfo "connected" event.

- [ ] **Step 1: Write the failing tests**
1. `renewNow ends the wait after a failed cycle and renews` — two failed cycles (`offlineNext(REFRESH, 2)` each, `step(6000)` between); `step(5000)`; `accessToken()` still fails at once (r3 length 4); `await auth.renewNow()` is a string; r3 length 5.
2. `renewNow sooner than RENEW_NOW_GAP_MS after a failed cycle renews at the end of the gap` — one failed cycle; `const call = auth.renewNow()`; `step(RENEW_NOW_GAP_MS - 1)`; r3 length 2; `step(1)`; `await proxy.sent(3)`; `await call` is a string.
3. `a loop of renewNow sends at most one cycle in each gap and keeps the count of failed cycles` — `offlineNext(REFRESH, 6)`; one failed cycle; 20 calls of `renewNow()` at once, their outcomes collected; `step(RENEW_NOW_GAP_MS)`; r3 length 4 (one shared cycle); all 20 reject with one error; `accessToken()` at `step(15_000 * 0.8 - 1)` sends nothing (the next wait is the second step).
4. `the online event ends the wait` — `vi.stubGlobal('addEventListener', …)` collects the listeners before `createAuth`; one failed cycle; `step(RENEW_NOW_GAP_MS)`; call the `online` listener; `await proxy.sent(3)`; state `signedIn`.
5. `a return to visible ends the wait` — `vi.stubGlobal('document', { visibilityState: 'visible', addEventListener })`; as 4 with `visibilitychange`. Control: with `visibilityState: 'hidden'` no R3 goes.
6. `start() again after an offline start ends the wait` — new `Auth` with a stored token; `offlineNext(REFRESH, 2)`; `start()` resolves, state `unknown`; `step(RENEW_NOW_GAP_MS)`; `start()` again; state `signedIn`; r3 length 3.
- [ ] **Step 2: Run red** — unit command `tests/auth-refresh.test.ts -t 'renewNow|online|visible|start\\(\\) again'`. Expected: FAIL (`renewNow` is not a function / tsc error, then assertions on `r3`).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: README** — "Backoff" part: add `renewNow()`, the gap, the kept count, the automatic callers on web, and the React Native advice.
- [ ] **Step 5: Run green** — unit (Node and RN config) `auth-refresh`, `auth-local`, `auth-yield`; tsc `client/`.
- [ ] **Step 6: Commit**

```bash
git add client/src/auth/index.ts client/tests/auth-refresh.test.ts client/README.md
git commit -m "feat(client/auth): renewNow ends the wait after a failed refresh (G176)"
```

### Task 7: G178 — `connection.reconnectNow()`

**Files:**
- Modify: `client/src/connection.ts` (`Connection.reconnectNow`, `RECONNECT_NOW_GAP_MS`, `retryLater` :2642, `open` :2278, close paths :2440, :3093)
- Modify: `client/src/auth/link.ts:5` (`TokenReason` gets `'now'`), `client/src/auth/index.ts` (`tokenFor('now')` :1304 calls `endWait()` then `accessToken()`; `renewNow()` calls `attached?.reconnectNow()`)
- Create: `client/tests/reconnect-now.test.ts` (`FakeSocket` from `tests/fake-socket.ts`, the seams `reconnectDelaysMs` and `random`)
- Modify: `client/README.md` (a short part after "A stale client" or in the connection part: "Connect now")

**Interfaces:**
- Produces:
```ts
/** The shortest time from the start of the last attempt to connect to an attempt that reconnectNow starts. */
export const RECONNECT_NOW_GAP_MS = 1_000
interface Connection {
    /** Ends the wait of the back-off and connects now, with reason 'now' for the token (an Auth then ends its refresh wait too). No effect while the socket is open or connecting, after close(), or after 4005 (stale). Within RECONNECT_NOW_GAP_MS of the start of the last attempt it connects at the end of that time. The attempt count stays. */
    reconnectNow(): void
}
```
- Keep the time of the start of each attempt (`open`). `reconnectNow` clears `reconnectTimer` and calls `open('now')`, or re-arms the timer to the end of the gap. `attempt` is not reset.
- Each object that implements `Connection` gets the member (find them with `pnpm exec tsc --noEmit` in `client/`, `playwright/`, `e2e/`, `e2e-native/fixture`).
- Automatic (web): the connection adds `online` and `visibilitychange`-to-`visible` listeners that call `reconnectNow()`, and removes them at `close()`, `signOut()` and the stale stop. React Native: the app calls it (README).
- One app call for both waits: `connection.reconnectNow()` (its token request ends the auth wait) or `auth.renewNow()` (it calls the attached connection's `reconnectNow()`).

- [ ] **Step 1: Write the failing tests** (fake timers; `reconnectDelaysMs: [10_000]`, `random: () => 0.5`)
1. `reconnectNow ends the back-off wait and connects at once` — open, `ready`, `fireClose(1006)`; `advanceTimersByTimeAsync(RECONNECT_NOW_GAP_MS)`; `made.length` is 1; `reconnectNow()`; `await fake.until(2)` with no further clock step.
2. `reconnectNow within the gap connects at the end of the gap` — close right after the attempt started; `reconnectNow()`; `advanceTimersByTimeAsync(RECONNECT_NOW_GAP_MS - 1)` → 1 socket; `+1` → 2.
3. `a loop of reconnectNow makes at most one attempt in each gap and keeps the attempt count` — delays `[1000, 10_000]`; 50 calls; at most one new socket per gap; after that attempt fails, the next wait is 10 s × jitter (no socket at 7_999 ms after one more call-free step).
4. `reconnectNow does nothing while open, after close(), and after 4005` — the socket count does not change.
5. `the online event and a return to visible call reconnectNow; close() removes the listeners` — stubbed `addEventListener`/`removeEventListener` of `globalThis` and `document`; the set of added listener types is `{'online','visibilitychange'}`; after `close()` the removed set is the same.
6. `with an Auth in its refresh wait, reconnectNow sends R3 now` — `createAuth` with a fake fetch that fails R3 twice (one failed cycle), `connect({ auth })`; `advanceTimersByTimeAsync(RENEW_NOW_GAP_MS)`; `reconnectNow()`; the fetch saw a third R3, and the socket sent `hello` with the new token.
- [ ] **Step 2: Run red** — unit command `tests/reconnect-now.test.ts`. Expected: FAIL (`reconnectNow` is not a function; then assertions).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: README** — the call, the gap, the kept count, the web events, the React Native advice, and that one call ends both waits.
- [ ] **Step 5: Run green** — unit (Node and RN config) `reconnect-now`, `connection`, `auth-refresh`, `auth-local`; tsc in `client/`, `playwright/`, `e2e/`, `example/`.
- [ ] **Step 6: Commit**

```bash
git add client/src/connection.ts client/src/auth/link.ts client/src/auth/index.ts client/tests/reconnect-now.test.ts client/README.md
git commit -m "feat(client): reconnectNow ends the reconnect wait, with the refresh wait (G178)"
```

---

## Security checklist (every implementer brief carries it; every review checks it)

- **Threads and races.** The lock grant, the steal timer and the channel message race: one flag per sign-in makes `run` happen once; the timer is cleared at the grant; a queued request is aborted before the steal request. A yielding request checks `signal.aborted` at the grant. The order "abort, then the new request" holds in JS (the lock is released only after the aborted work fails); in the network stack it is limit C. A late answer is dropped by `generation` and `endedSessions` (index.ts:448, :440, `accept` :561). A sign-out never aborts a sign-out.
- **Scope and authority.** The channel is same-origin only. A same-origin script that posts `yield` can only make refreshes and sign-outs fail fast; it already has full access to the page. No message carries a token or a user id. The R4 fallback of G177 sends only this client's own stored token, never a cookie of an unknown user. G131 (`isAnotherUser`) stays on every R3 path.
- **Limits on size, time and count.** `SIGN_IN_STEAL_MS` 2 000 ms bounds the wait of a sign-in. The registry holds at most the requests in flight of one `Auth` (one shared refresh plus the pending sign-outs), each removed in `finally`. `RENEW_NOW_GAP_MS` and `RECONNECT_NOW_GAP_MS` bound the rate of early cycles and attempts; the counts of failed cycles and attempts stay. G177 adds at most one R3 and one R4.
- **Durability across restarts.** Nothing new is stored. A reload releases the lock; the back-off and the gaps are in memory and start empty. The sign-out mark and stores keep their order (`inOrder`).
- **Descriptors and temp files.** One `BroadcastChannel` per web `Auth` for the page's life (as the `storage` listener; `Auth` has no dispose). The connection's listeners are removed at each stop. The hold proxy closes every socket in `afterEach`. No temp files.
- **Fail-closed defaults.** A sign-out that gives way reports `serverEnded: false` with `aborted` (the app knows the server may still hold the session). A refresh that gives way is a network-class failure, never a sign-in and never an end. Limits A and B end in a sign-out or the same user's older session; another user's session is caught by G131. With no `navigator.locks`, no `BroadcastChannel` or no `document`, the code takes today's path.

## Owner decisions

1. G177: `signOutAll()` after `refresh_superseded` with no newer token and no live access token: R5 cannot go (it needs a bearer). The plan sends R4 with the old token (this session ends) and reports `serverEnded: false` with `refresh_superseded`. Accept, or another result?
2. Limit A outcome text: Task 2 test 8 pins what Chromium does with the late answer of a frozen holder; if Chromium writes that cookie, the frozen tab's older session of the same user wins in the other tabs until the next sign-in. The owner accepted the limit; confirm the README text after the pin is known (no code change).
