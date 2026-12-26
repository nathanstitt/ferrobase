# Small fixes 7 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The TinyCld batch of the controller queue (HANDOFF.md, lane small-fixes-7): eight small fixes, then G117..G112 and jobs-end-refused, with the `hook_timeout` fix first.

**Architecture:** Each task is independent and touches one area: the TS client, the dev guard, the data error text, the README, the JS hook context of offboard, the seed/auth error, ferrobase-listen STARTTLS, and the JS jobs enqueue.

**Tech Stack:** Rust (workspace crates), TypeScript client (vitest), README.md.

**Spec:** docs/specs/2026-12-06-js-runtime-3-design.md (hooks, limits), docs/specs/2026-12-07-sync-2c-offline-design.md (queue codes), docs/specs/2026-12-07-build-5d-web-dev-design.md (dev guard, spec 17 rule 5). The queue lines in /Users/nas/code/ferrobase-control/HANDOFF.md are the binding text for each item.

## Global Constraints

- TDD: each task shows a red test on an assertion before the fix. No sleeps or time bounds in tests except HANG_GUARD. No fixed ports. No real network.
- No unwrap/expect/unreachable on production paths. No `unsafe`. Never build SQL text from a variable. No new process-wide state. Spawn tasks with the ferrobase_spawn helpers.
- Builds and tests run only through `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-small-fixes-7 -- <cmd>` with `CARGO_BUILD_JOBS=16`. Client tests: `buri-run ... -- sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec vitest run <file>'`.
- Locally run only the task's own new or changed tests, `cargo fmt --all --check`, and one `cargo clippy` on the changed crates (`-- -D warnings`). Never `npx`.
- Edit files with Edit/Write only. Stage named paths only. Each commit compiles. No mention of Claude or AI in commits.
- README text is ASD-STE100 style, as the rest of README.md.

## Review Focus

1. A queued write (offline queue) that gets `hook_timeout` must not loop forever: it goes to the refused list with code `hook_timeout` (Task 1 test).
2. A direct `connection.write` that gets `hook_timeout` rejects on the first answer, and the later writes behind it go on (Task 1 test).
3. Dev guard: a cross-site `<img>` of `/api/files/.../thumb` loads; a cross-site `<script>` of a source module still gets 403 (Task 2 tests, both sides).
4. STARTTLS: a client that never reads the go-reply must not hold a connection task or a handshake place without end (Task 7 test).
5. Offboard mark: an after hook of a normal client write must NOT see the mark (Task 5 negative test).

---

### Task 1: The client does not repeat a write after `hook_timeout`

**Files:**
- Modify: `client/src/connection.ts` (`RESENT_WRITE_CODES` ~619, the comment ~613-618, the `writeResult` branch ~2835)
- Modify: `client/src/queue.ts` (`TRANSIENT_CODES` ~24 and its doc lines ~16, ~37)
- Modify: `client/src/protocol.ts` (doc of `hook_timeout` ~372-375 and `server_busy` ~366-369)
- Modify: `client/README.md:66,80`, `README.md` (~4074, ~4111, and any other line that says the client sends a write again after `hook_timeout`; ~6020 "the client write gets `hook_timeout`" stays)
- Test: `client/tests/write-retry.test.ts` (~399), `client/tests/queue-transient.test.ts` (~109), `client/tests/queue-core.test.ts` (~141-146)

Decision (controller ruling, owner-approved 2026-12-24): `hook_timeout` is a refusal everywhere in the client, as `server_error` is. The refused entry and the rejected direct write carry code `hook_timeout` and the limit name in `reason` (server: `WriteError::reason()` gives `limit.as_str()` for `HookTimeout`; test it in Rust and in the client). A direct write rejects with `FerrobaseError('hook_timeout', <server message>)` on the first answer, with no wait. A queued write is refused (the refused list and `onRefused`, code `hook_timeout`). `server_busy` and `storage` keep their current resend rules.

- [ ] **Step 1: Change the tests first.** In `write-retry.test.ts`, the loop at ~399 keeps only `server_busy`; add test `hook_timeout rejects a direct write at once, with no second send`: the fake server answers the first `write` frame with `{ok:false, error:{code:'hook_timeout', message:'the server could not do this write in time'}}`; assert the promise rejects with `code === 'hook_timeout'`, the server got exactly 1 write frame, and a later write sent after it is sent and settles. In `queue-transient.test.ts` the `it.each` keeps `storage` and `server_busy`; add test `hook_timeout refuses a queued write`: assert the entry leaves the queue, `refused()` holds one entry with code `hook_timeout`, `onRefused` was called once, and only 1 write frame was sent. In `queue-core.test.ts` the sets become `['server_busy', 'storage']` and `answerKind('hook_timeout') === 'refusal'`.
- [ ] **Step 2: Run them; show red** (assertion failures: a second write frame / `transient`).
- [ ] **Step 3: Implement.** Remove `hook_timeout` from `RESENT_WRITE_CODES` and `TRANSIENT_CODES`; fix their comments and the doc text listed above (say why: the hook limit counts CPU time, so a repeat gives the same answer).
- [ ] **Step 4: Run the three test files; green.** Also `pnpm exec tsc --noEmit -p client` and biome via `pnpm exec`, if the client has them.
- [ ] **Step 5: Commit** `client: hook_timeout reaches the caller at once, with no repeat`.

### Task 2: G117 dev guard: public files and file downloads answer as serve

Binding text (HANDOFF.md:182 and away-log 2026-12-24 lines 851, 853): `public/` and `/api/files/...` (download and thumb) answer as serve does: no CORP, and no 403 for `Sec-Fetch-Site` cross-site. Source modules, chunks and data keep the checks. The away-log ruling widens the item to file routes because `files_http` `Admit::Any` means a signed URL, a bearer or a public file. It never means a cookie, so a cross-site page cannot read a signed-in developer's file.

**Files:**
- Modify: `crates/ferrobase/src/dev/guard.rs`. The module doc is at 1-3. `check` is at 108-145 (the doc of `check` is at 108-120, and the `Sec-Fetch-Site` block is at 131-138). `protect` is at 147-153. The tests module starts at 156.
- Modify: `crates/ferrobase/src/dev/session.rs`. The `router_on` middleware layer is at 2145-2162: `guard::check` at 2150 and `guard::protect(response.headers_mut())` at 2159. `shared.site` is used at 2121, and `read_site` is at 1303.
- Modify: `crates/ferrobase/src/dev/site.rs`. Add `DevSite::is_public_file(&self, path: &str) -> bool` beside `is_web_payload` (321). Use the lookup of `answer` at 298-306: `lookup_key(path)`, then not `index.html`, not in `self.files` or `self.style`, and in `self.public`. A built file of the same key wins over a public file, as in `answer`. Update the doc of `respond` (270-273): the layer removes CORP for a public file.
- Modify: `README.md`. Dev rules 4 and 5 are at 596 and 597. "Scripts and fetch from another site" (serve) is at 968, and "Development" is at 969. The "refuses requests from other sites" paragraph is at 6406. The queue line's 547/548/893/6090 are those lines before later merges.
- Test: unit tests in the `guard.rs` tests module (helpers: `headers(&[(name, value)])`, `with_host`, `PORT`, `LOOPBACK`, `local`). A router-level test goes in `crates/ferrobase/tests/dev_session.rs`. Its helpers are `start()`, `h.raw(&format!("GET {path} HTTP/1.1\r\n{host}\r\n{header}"))` (it gives `(status, headers)`), `protected(&headers)` at 873 and `each_path(client)` at 882. The neighbour tests are `a_cross_site_request_is_403` (906) and `each_answer_has_corp_and_nosniff` (921). The fixture public file is `/hello.txt` with the body `HELLO_ONE\n` (see `a_public_file_change_gives_reload_and_the_new_bytes`, 607).

**Interfaces (new):**
- `guard::check_open(headers: &HeaderMap, lists: &Lists, peer: IpAddr) -> Result<(), StatusCode>`. It is `check` with no `Sec-Fetch-Site` step: the peer, Host and Origin checks stay. `check` and `check_open` share one private `fn check_with(.., sites: bool)`.
- `guard::protect_open(headers: &mut HeaderMap)`. It removes `cross-origin-resource-policy` (site.rs `respond` inserts it) and inserts `X-Content-Type-Options: nosniff`.
- `guard::is_file_route(method: &Method, path: &str) -> bool`. It is true for GET or HEAD of `/api/files/{id}` (one segment that is not `sign` or `limits`) and of `/api/files/{id}/thumb/{size}`. The routes are at files_http.rs:247-251. Note that `/api/files/limits` is a GET whose path has the same shape as `{id}`, so it must stay guarded.
- The middleware computes `open = is_file_route(..) || read_site(&site).is_public_file(path)` (GET/HEAD only) before `next.run`. It then calls `check_open`/`protect_open` when `open`, and `check`/`protect` when not. `clients.rs:517` (dev socket) keeps `check`.

Controller ruling (fact-check): the `Origin` check, the Host check and the peer list still hold on open paths. Only the `Sec-Fetch-Site` 403 and CORP go. A no-cors `<img>`/`<script>` from another site sends no `Origin`, so it loads. — cost if wrong: a cross-site `<img crossorigin>` or a CORS fetch of a public file gets 403 in dev, where serve answers 200 with no ACAO. The page cannot read the answer either way.

Controller ruling (fact-check): the v1 data API file paths (data_http, "the two file paths of the v1 data API", files_http.rs:243) and `/api/files/limits`/`sign` stay guarded. The item names only download and thumb. — cost if wrong: a later item opens them.

- [ ] Step 1, red tests:
  - guard.rs `check_open_skips_only_the_sec_fetch_site_check`: `check_open` with `Sec-Fetch-Site: cross-site` and with `same-site` gives `Ok(())`. With `Origin: http://evil.com`, with a foreign Host and with a peer outside the LAN list, it gives `Err(FORBIDDEN)`. `check` with `cross-site` still gives `Err(FORBIDDEN)`.
  - guard.rs `protect_open_removes_the_resource_policy`: start from a map that `protect` filled. After `protect_open`, there is no `cross-origin-resource-policy` and `x-content-type-options` is `nosniff`.
  - guard.rs `only_download_and_thumb_are_file_routes`: true for `GET /api/files/abc`, `HEAD /api/files/abc` and `GET /api/files/abc/thumb/100x100`. False for `GET /api/files/limits`, `POST /api/files/sign`, `POST /api/files`, `GET /api/files`, `GET /api/files/a/b`, `DELETE /api/files/abc` and `GET /assets/entry.js`.
  - dev_session.rs `a_cross_site_request_for_a_public_file_or_a_file_download_passes`: `GET /hello.txt` with `Sec-Fetch-Site: cross-site` gives 200 and the body `HELLO_ONE\n`, with no `cross-origin-resource-policy` and with `x-content-type-options: nosniff`. The same goes for `same-site`. `GET /api/files/<test_id("nofile")>` and `/api/files/<id>/thumb/100x100` with `cross-site` are not 403 and have no CORP (the file route answers its own 404/401). With `Origin: http://evil.com`, `/hello.txt` is still 403.
  - dev_session.rs `a_cross_site_request_for_a_source_module_is_refused`: each path of `each_path` (the page `/`, `/assets/entry.js`, the dev client, lazy, `/ws`, the dev socket) and a data route (`/api/v1/...`, or `/api/auth/me`) with `cross-site` give 403 with `protected(&headers)`. This is the twin. `a_cross_site_request_is_403` already covers most of it; extend it rather than copy it.
  - Run; show red (the 403 and the CORP header of the open paths).
- [ ] Step 2: implement as in Interfaces; green. `site.rs:1026` (`assert_dev_headers`) keeps CORP: it tests `respond` alone, and the layer strips the header after it.
- [ ] Step 3: README:
  - Rule 4 (596): add "except a file of `public/` and a download or thumbnail of `/api/files/`".
  - Rule 5 (597): CORP is on each response except those paths, which have only `nosniff`.
  - 969: say that dev, like serve, lets another site load a file of `public/` and a file download. It still refuses a frame and each other request of another site.
  - 6406: the same exception.
  - Commit `dev: public files and file downloads answer as serve does`.

---

### Task 3: README "Pacing" names `call`

**Files:** `README.md:5578` (the Pacing bullet). Facts from the code:
- `client/src/connection.ts:601` `RATE_MARGIN = 0.8`.
- connection.ts:2645-2646: the bucket capacity is `floor(rateBurst*0.8)` and the rate is `ratePerSecond*0.8`. `hello` takes one token.
- Server defaults at `crates/ferrobase-sync/src/limits.rs:27,30`: `RATE_PER_SECOND = 50` and `RATE_BURST = 200`. So the client paces at 40 frames/s with bursts of 160. The queue line's numbers are correct for the default limits.
- One send queue (`sendPaced`, connection.ts:878) carries `sub` (1051), `agg` (1079), `write` (1156), `call` (3210), `token` (3245), and `keys` and channel `chsub`/`chpub` (853, 1888).
- A `call` refused with `rate_limited` is NOT sent again. It rejects (an `error` frame with the call id, `handleError` at 2998-3004; README 5602 and 7120). So the bullet's "is sent again after 1 s; the app gets no error" is wrong for `call`.
- A queued write waits `RATE_RETRY_MS` doubled per answer up to `RATE_RETRY_MAX_MS` (1162-1214).

Controller ruling (fact-check): the bullet names every paced frame and the numbers for the default limits. A refused `call` rejects with `rate_limited`. — cost if wrong: none (docs).

- [ ] Replace the bullet with text that says:
  - The client sends its `sub`, `agg`, `keys`, `write`, `call`, `token`, `chsub` and `chpub` frames through one queue, no faster than 80% of `ready.limits` (`ratePerSecond`, `rateBurst`).
  - With the default limits (50 a second, bursts of 200), that is 40 frames a second with bursts of 160.
  - A `sub`, `agg`, `keys` or `write` frame that the server still refuses with `rate_limited` is sent again after 1 s (a queued write waits longer after each refusal), and the app gets no error. A `call` that the server refuses with `rate_limited` rejects with `rate_limited`.

  Check `client/README.md` for the same claim (`grep -n rate_limited client/README.md`). Docs only; no test. Commit `docs: Pacing names call and the other paced frames`.

---

### Task 4: An `after` hook of an offboard write has a mark

Binding text (HANDOFF.md:164): an `after` hook of an offboard write gets a mark in its context, so a handler can skip a message per reassigned row. README: after hooks run for the users row, each reassigned row and each `hooks.offboard` write. `beforeCommit` runs for none.

**Facts:**
- `ActorKind` (`crates/ferrobase-data/src/audit.rs:94-116`) is stored in `audit.actor_kind`. Do not touch it.
- The hook-context origin is `WriteSource` (`crates/ferrobase-data/src/session.rs:84-97`). It is `#[non_exhaustive]`, and its doc says a new variant is safe because the JS runtime fails closed on an unknown source. The field `Origin::source` (52-55) "changes no authority, no rule check and no audit row".
- The text of a source is `crates/ferrobase-js/src/lease.rs:711-720` `source_text`. The after context is `crates/ferrobase-js/src/after.rs:566` (`input_text`), with `AfterRun::source` from the commit's origin (after.rs:53-55). A run's own writes use `WriteSource::Server` (after.rs:224-231).
- The offboard commit publishes at `crates/ferrobase-data/src/database.rs:5636-5644`: `let commit_of = (&plain_origin(caller.as_ref()), HookAuthority::Full);` (`plain_origin` at 3566). Every user delete passes here: R44, `auth.admin.remove`, self-delete, the CLI and the seed `ctx.users.delete`, through `ferrobase-auth/src/ops.rs:1636` `offboard_write_by`.
- TS types: `client/src/server.d.ts:453` `export type HookOrigin = 'client' | 'server' | 'hook'`. Guard/before contexts use `HookOrigin` (461-509), beforeCommit uses `Exclude<HookOrigin,'hook'>` (530), and after contexts use `Exclude<HookOrigin,'hook'>` (543, 552, 561).

**Files:**
- `crates/ferrobase-data/src/session.rs` (the `WriteSource::Offboard` variant and its doc).
- `crates/ferrobase-data/src/database.rs:5643` (`Origin { source: WriteSource::Offboard, ..plain_origin(caller.as_ref()) }`, and the comment at 5637-5642).
- `crates/ferrobase-js/src/lease.rs:713-720` (`WriteSource::Offboard => Ok("offboard")`, and the doc at 711).
- `client/src/server.d.ts` (453 and the context types).
- `README.md:264`, `:3501`, `:5686`, `:5967`.

**Interfaces:** `WriteSource::Offboard`: the commit of a user delete (the offboard write), as its `after` hooks see it. Only `Database::offboard_write*` makes it. The `after` context gets `origin: 'offboard'`. The writes of such an `after` run are `server`, as for any run.

Controller ruling (fact-check): use the origin kind `'offboard'` (a new `WriteSource` variant), not `ctx.offboard = true`. It follows the existing `ctx.origin` style, `WriteSource` is designed for a new variant (non_exhaustive, fail closed), and it is not `ActorKind`, so no stored audit value changes. TS: `HookOrigin = 'client' | 'server' | 'hook' | 'offboard'`; guard and before contexts get `Exclude<HookOrigin, 'offboard'>`, beforeCommit gets `Exclude<HookOrigin, 'hook' | 'offboard'>`, and after contexts get `Exclude<HookOrigin, 'hook'>`. — cost if wrong: an app `after` hook that tests `origin === 'server'` no longer matches for an offboard commit. TinyCld must use `origin !== 'client'` or handle `'offboard'`. The name is public; see Hard-to-reverse.

**Tests (where):**
- `crates/ferrobase/tests/admin_after_user.rs`. The fixture `tests/fixtures/after_user` keeps `[op, record, user, authority, origin]` for each `users` after hook, and `row()` at 136 hard-codes `"server"`. The test `an_after_hook_of_an_admin_route_write_gets_the_signed_in_user` (145) has the R44 delete row `row("update", &m2, &by_owner)`.
- `crates/ferrobase-js/tests/offboard.rs`. The harness `server()` (222) has `on_commit: Box::new(pool.after_listener())` and the bundles `ALPHA`/`BETA` (100-155). The case `commit` writes `alpha/log` and `beta/log`, and the reassign is of `alpha/notes.owner`. Use `Pool::settled()` (pool.rs:1056) to wait for the after runs; no sleep.

- [ ] Step 1, red tests:
  - admin_after_user.rs: give `row()` an `origin` argument. The R44 delete row of `m2` expects `"offboard"`. The R40/R43/CLI rows keep `"server"`: they are the negative of a non-offboard write of the same route family.
  - ferrobase-js/tests/offboard.rs `an_after_hook_of_an_offboard_write_has_the_origin_offboard`: in ALPHA, add `hooks.after` for `alpha/notes` update, `alpha/log` create and `users` update. Each keeps `${collection}:${op}:${ctx.origin}` in a new `alpha/seen` collection (add it to `schema()` at 162 and `access`), or in KV if the harness has it.
    - Run a delete with transfer to `heir` and the case `commit`, then `within(pool.settled())`.
    - Assert that the seen rows are exactly `alpha/notes:update:offboard` (the reassigned row), `alpha/log:create:offboard` (the `hooks.offboard` write) and `users:update:offboard` (the users row).
    - Negative in the same test: a `db.system_write` update of `alpha/notes` gives `alpha/notes:update:server`, and the writes of the after runs themselves (`alpha/seen` creates) have no after hook. If a client-batch path exists in this harness, also assert `client`. `crates/ferrobase-sync/tests/client_write.rs:141` already pins the `client` source.
  - Run; red (`server` in place of `offboard`).
- [ ] Step 2: implement (the 3 Rust edits, then server.d.ts). Green. Also run `client` tsc (server.d.ts) if the client has a type test of `HookOrigin`.
- [ ] Step 3: README:
  - 264 and 5967: "Its `after` hooks run after the commit for the users row, each reassigned row and each write of `hooks.offboard`, with `origin` `offboard` and `user` = …". Keep "The delete runs no `beforeCommit` hook".
  - 5686: add "`offboard` for the commit of a user delete (an `after` hook only)".
  - 3501: add `offboard` to the list.
  - Commit `js: an after hook of a user delete sees origin offboard`.

---

### Task 5: Seed and a restrict relation to a deleted user

Binding text (HANDOFF.md:178): (1) README: a restrict relation to a deleted user (a row of a package that the seed did not delete first) makes `ctx.users.delete` and the seed fail, and the user stays marked deleted until a seed with the correct order runs. (2) The error says "the sessions cannot be read or written": give the foreign-key cause and a named code.

**Facts:**
- `ctx.users.delete` is `delete_and_purge` (`crates/ferrobase/src/seed_run.rs:1074-1082`): `ops::user_delete` commits the state "deleted", then `ops::user_purge` (`crates/ferrobase-auth/src/ops.rs:1706-1719`) runs in a second transaction. The purge of a deleted row goes through `purge_deleted_seed_user` (1089-1129) and `purge_deleted_before_create` (991-1023). All three call `user_purge`.
- `user_purge` maps errors with `refusal.or(error, map_guard)`. `map_guard` (ops.rs:154-192) ends in `_ => storage(error)`, which is `crate::sessions::storage` (`crates/ferrobase-auth/src/sessions.rs:387-389`): `AuthError::storage(format!("the sessions cannot be read or written: {error}"))`. The queue said 347; it is 388 now.
- The data layer maps a restrict FK on a DELETE to `WriteError::Referenced { collection, id }` (`crates/ferrobase-data/src/database.rs:1772-1779`, code `conflict` at 1085). Its Display is at 938-945. SQLite does not name the referencing table or field.
- Seed side: `refusal()` (seed_run.rs:797-799) keeps the auth code and message, so a named auth code reaches `ctx.users.delete` as is.

**Files:** `crates/ferrobase-auth/src/ops.rs` (`map_guard`, a new arm before the text matches, after the `Offboard`/`ReassignConflict` arms), `README.md:2061` (the `ctx.users.delete` text) and `:274` (Seeds bullet of "User delete and offboard").

**Interfaces:** `WriteError::Referenced { collection, id }` where `collection` is `users` maps to `AuthError::new("user_referenced", 409, "the user cannot be removed: a row of another collection points to it with a relation of onDelete restrict; delete or change that row first").with_detail(json!({"id": id}))`. A `Referenced` of another collection stays `storage`; that should not happen in auth.

Controller ruling (fact-check): the code name is `user_referenced` (409). The message names the restrict foreign key as the cause but not the table or field, because SQLite does not give them. Do not add a schema scan. — cost if wrong: a developer finds the referencing row without help. A later change can add `detail.collection`/`field` without a new code.

Implementer note: if the red test shows that the purge error is not `WriteError::Referenced` (for example `Storage` with "FOREIGN KEY constraint failed" because the users delete takes another path), fix the mapping at its source in `sqlite_error` (database.rs:1757). Do not match the text in `map_guard`.

**Tests (where):** `crates/ferrobase-auth/tests/manage.rs`. Next to it is `purge_takes_only_a_deleted_row` (723), with the helpers `TestAuth::start(tinycld())`, `target`, `exists`, `is_deleted` and `count_of`, and `purge = |id| ops::user_purge(..).map_err(|e| e.code)`. A schema with a restrict relation to `users` is in `crates/ferrobase-auth/tests/offboard.rs:30-31` (`members.user`, `notes.owner`, both `onDelete: restrict`).

- [ ] (b) Red test `purge_of_a_user_that_a_restrict_relation_holds_is_user_referenced`. Use the offboard.rs schema (or add one relation to the manage.rs settings):
  - Make a user and a `notes` row whose `owner` is that user, then `user_delete` (Keep mode, so the owner stays).
  - `user_purge` gives code `user_referenced`, status 409, and a message that contains `onDelete restrict` and not `sessions`.
  - The user still exists and `is_deleted`. A second purge after the note is deleted gives `Ok(())`: the twin.
  - Add a unit case in the ops.rs tests (2246 area): `map_guard(WriteError::Referenced { collection: users, id })` gives `("user_referenced", 409)`, and a `Referenced` of `notes` gives `storage`.
  - Red, implement, green.
- [ ] (a) README:
  - 2061, after "a refusal of a package fails the seed step, and the user stays": "A row that points to the user with a relation of `onDelete: 'restrict'` (for example a row of a package that the seed did not delete first) also fails `ctx.users.delete` and the seed, with `user_referenced`. The user stays in the state "deleted" until a seed run deletes that row first and then deletes the user."
  - Repeat it briefly at 274.
  - Commit `auth: a purge that a restrict relation blocks is user_referenced`.

---

### Task 6: ferrobase-listen `Conn::start_tls` time limits

Binding text (HANDOFF.md:151): a time limit on the go-reply write+flush and on the wait for a handshake place (the handshake itself has 10 s at tls.rs:107). Red-first test with a client that does not read.

**Facts:**
- `crates/ferrobase-listen/src/conn.rs`:
  - `start_tls` is at 192-211 (doc at 179-191): the write at 207, the flush at 208 and the place at 209 (`self.handshakes.place().await.ok_or(ListenError::Handshake)?`). There is no time bound.
  - `upgrade` is at 132-153.
- `crates/ferrobase-listen/src/tls.rs`:
  - `Handshakes { places, limit }` is at 27-32. `limit` is private to the module. `place()` is at 71-90; under `test-support` it counts waits in `probes.waiting`.
  - `handshake()` is at 94-120, with `tokio::time::timeout(self.limit, ..)` at 107, the count `closed_handshake` and the debug line `listen_handshake_failed` with a reason.
- The limit value is `ListenLimits::handshake` (`crates/ferrobase-listen/src/lib.rs:45-69`; mail = 10 s), passed to `Handshakes::new` at listener.rs:166.
- `ListenError` is at lib.rs:86-118, with `Handshake` = "the TLS handshake failed or took too long".
- Tests: `crates/ferrobase-listen/tests/tls.rs`.
  - Helpers: `HANG_GUARD` (24), `within` (33), `pki()`, `events()`, `serve(mode, tls, limits(pending, handshake), handler)` (191), `limits(pending_handshakes, handshake)` (186), `connect`, `tls_client`, `read_all`, `next(&mut seen)`, `reaches(watch, n)`.
  - Handlers: `Probe` (162-178, `start_tls(GO)` at once), `Seen::{Started, Tls, Refused(ListenError)}`, and `listener.handshakes_started()`/`waiting_for_place()` (listener.rs:207, 215, test-support).
  - Precedent for controlling time with no sleep: `the_handshake_limit_cuts_a_silent_client` (308) uses `limits(8, Duration::ZERO)`. `tokio::time::timeout` polls the inner future once before it reads the delay, so a ZERO limit ends a future at once only when that future is Pending.

**Files:** `crates/ferrobase-listen/src/conn.rs` (start_tls and its doc), `crates/ferrobase-listen/src/tls.rs` (`pub(crate) fn limit(&self) -> Duration`, and a test-support hold of a place), `crates/ferrobase-listen/src/listener.rs` (test-support accessor), `crates/ferrobase-listen/tests/tls.rs`.

**Interfaces:**
- In `start_tls`, after the drop: `let end = tokio::time::Instant::now() + self.handshakes.limit();`, then `tokio::time::timeout_at(end, async { write_all(reply); flush() })` and `tokio::time::timeout_at(end, self.handshakes.place())`. The handshake then runs with its own full limit (unchanged).
- On the end: count `closed_handshake`, write one debug line `event = "listen_handshake_failed"` with `reason = "reply_timeout"` or `"place_timeout"` (no client byte), drop the connection, and return `Err(ListenError::Handshake)`. A place that was not taken stays free: the cancelled `place()` future releases its wait (`Waiting` guard).
- Test-support: `Listener::hold_handshake_place(&self) -> Option<OwnedSemaphorePermit>` (`try_acquire_owned` of the places), so a test can hold the only place with no handshake.

Controller ruling (fact-check): the limit is the listener's `ListenLimits::handshake` (10 s for mail), used as one deadline for the reply write, the flush and the place wait together. The handshake keeps its own limit after it. The error is the existing `ListenError::Handshake`, not a new variant. It is counted in `closed_handshake`, because both are the STARTTLS handshake stage and the connection closes either way. The tests control time with `limits(1, Duration::ZERO)` (as at tls.rs:308), with no paused clock and no sleep. `HANG_GUARD` is only a failure path. — cost if wrong: a handler cannot tell a slow reader from a failed handshake (both close). A new variant later is an additive change to a public enum.

- [ ] Step 1, red tests in tls.rs:
  - `a_starttls_reply_that_the_client_does_not_read_ends_at_the_limit`:
    - A handler `BigReply` calls `conn.start_tls(&vec![b'x'; 64 * 1024 * 1024])`. That is larger than the loopback send and receive buffers together, so the write is Pending against a client that does not read.
    - `serve(TlsMode::StartTls, Some(tls), limits(1, Duration::ZERO), BigReply)`, then connect and never read. Hold the stream.
    - Assert `next(&mut seen)` gives `Seen::Started { .. }` and then `Seen::Refused(ListenError::Handshake)`, with `counts().closed_handshake == 1` and `*handshakes_started().borrow() == 0`.
    - Twin with the limit `HOUR`: the client reads the whole reply, then `tls_client` completes, giving `Seen::Tls { .. }`.
  - `a_starttls_wait_for_a_handshake_place_ends_at_the_limit`:
    - `limits(1, Duration::ZERO)`. The test holds the only place with `listener.hold_handshake_place()`. A `Probe` connection gives `Seen::Refused(ListenError::Handshake)`. `waiting_for_place()` reaches 0 again, `handshakes_started()` stays 0, and `closed_handshake == 1`.
    - Twin with `HOUR`: `reaches(&mut waiting, 1)`, then drop the held place, then `tls_client` completes, giving `Seen::Tls`.
  - Run; red. The first test hangs until `HANG_GUARD` on main: the `within(..)` around `next` gives the failure message, not a hang.
- [ ] Step 2: implement; green. Update the doc of `start_tls` (the `# Errors` part: `Handshake` also when the reply or the place wait passes the handshake limit). Commit `listen: STARTTLS reply and place wait end at the handshake limit`.

---

### Task 7: `jobs.enqueue` in one JSON pass

Binding text (HANDOFF.md:175): G115, only "jobs.enqueue one JSON pass (drop the cycle pre-pass)".

**Facts:**
- `crates/ferrobase-js/src/server_module.js` `enqueue` is at 888-921. Lines 902-909 are:

  ```js
  // `JSON.stringify` first: it refuses a cycle and a `bigint`, on which the strict writer would recurse or pass.
  JSONStringify(payload)
  json = JSONStringify(plainValue(payload, 'payload'))
  ```

  The catch throws `new FerrobaseError('invalid_row', 'the payload of a job must be JSON')`.
- The comment is stale. `plainValue` → `safeCopy` (1693-1745) already refuses a `bigint` and any non-JSON type in strict mode (1718-1720). It also refuses depth > `MAX_VALUE_DEPTH` (64), which stops a cycle (1727), as `invalid_row`. So the pre-pass only walks the payload again and runs its getters a second time.
- The same pre-pass pattern is in `cronPayloadText` (490-491), `channelsPublish` (778-779) and the tokens `data` (1417-1418). These are out of scope for this item.
- The existing test is `crates/ferrobase-js/tests/primitives.rs` `a_payload_that_is_not_json_throws_before_a_row_is_written` (~1705). It uses a function, `10n`, a cycle, 300 KiB of text and `new Date(0)`, which give `invalid_row` with no row written. Helpers: `server(code)`, `server.run(name, payload)` gives `Ok(json text)`, and `server.job_rows()`.

**Files:** `crates/ferrobase-js/src/server_module.js:903-905` (and the doc of `enqueue` at 881-887 if it names the order), `crates/ferrobase-js/tests/primitives.rs`.

Controller ruling (fact-check): remove only the `JSONStringify(payload)` pre-pass and its comment in `enqueue`. One strict copy (`plainValue`) and one `JSONStringify` of the copy remain. The code and message stay `invalid_row` / `the payload of a job must be JSON`. The three other sites with the same pre-pass stay as they are, because the item names only `jobs.enqueue`. — cost if wrong: those sites keep a second walk until a later item. The controller should ask the owner whether to include them here, per the no-deferral rule.

- [ ] Step 1, red test `enqueue_reads_the_payload_once` in primitives.rs (next to the E6 test). The server code is:

  ```js
  jobs.define('j', () => {})
  jobs.define('add', async () => { let reads = 0; const payload = { get a() { reads += 1; return 1 } }; await jobs.enqueue('j', payload); return reads })
  ```

  Assert `server.run("add", "null") == Ok("1".to_string())`. Main gives `"2"`. Also assert that `job_rows()[0]`'s payload is `{"a":1}`.
- [ ] Step 2: run; red. Implement; green. Also run `a_payload_that_is_not_json_throws_before_a_row_is_written`: it must keep each code (the cycle gives `invalid_row` through the depth bound).
- [ ] Step 3: commit `js: jobs.enqueue writes its payload in one pass`.

---

### Task 8: G106 kv.limit `cost`

**Files:** `crates/ferrobase-js/src/server_module.js` (`kvLimit` 1314-1326), `crates/ferrobase-js/src/primitives.rs` (`kv_of` `"limit"` 1043-1048), `crates/ferrobase-data/src/kv.rs` (`KvOp::Limit` 97-106 + `cost: i64`; check 187-196; SQL 290-326), `client/src/server.d.ts` (1243-1250), `README.md` (5772-5792), tests `crates/ferrobase-data/tests/kv.rs` (helper `limit` 65, `allowed` 70, `refused` 75), `crates/ferrobase-js/tests/kv.rs`.

**Rules:**
- `kv.limit({ key, max, windowMs, cost })`; `cost` whole number 0..=1,000,000 (`MAX_KV_LIMIT`), default 1; else `TypeError` in JS and `invalid_request` (field `cost`) in Rust.
- A hit is allowed when (live window) `count + cost <= max`, or (no live window) `cost <= max`. An allowed hit adds `cost` (a new window starts at `cost`). A refused hit counts nothing and writes nothing. `cost: 1` gives exactly today's behaviour.
- SQL (static text, all values bound): `INSERT INTO _kv_limits (package, key, count, window_end) SELECT ?1, ?2, ?6, ?3 + ?4 WHERE ?6 <= ?5 ON CONFLICT (package, key) DO UPDATE SET count = CASE WHEN _kv_limits.window_end <= ?3 THEN ?6 ELSE _kv_limits.count + ?6 END, window_end = CASE ... END WHERE (_kv_limits.window_end <= ?3 AND ?6 <= ?5) OR (_kv_limits.window_end > ?3 AND _kv_limits.count + ?6 <= ?5) RETURNING count, window_end` (the `SELECT ... WHERE` form needs the `WHERE` before `ON CONFLICT`, per SQLite upsert parsing).
- **Controller ruling (design):** on a refusal `remaining = max(0, max - count)` of the live window (with cost 1 this is 0, as today), and `retryAfterMs` = ms to the window end (at least 1); a hit whose `cost > max` can never pass: `allowed: false`, `remaining` as above (`max` with no live window), `retryAfterMs: 0`, and no row is made (the refusal read finds no row: answer that, not the current `storage` error at kv.rs:316-322). `cost: 0` probes: allowed when `count <= max`, counts nothing — cost if wrong: answer numbers of an edge case.

**Red tests:** data `a_hit_with_a_cost_counts_its_cost`: max 10, cost 4 → allowed rem 6; cost 4 → rem 2; cost 4 → refused, count stays 8 (next cost 2 → allowed rem 0). `a_refused_costly_hit_counts_nothing`. `a_cost_above_max_is_refused_with_no_row`: max 5 cost 6 → refused `retry_after_ms 0`, then cost 5 → allowed rem 0 (no row was left by the refusal). `a_zero_cost_hit_counts_nothing`. JS: `kv.limit({key,max:3,windowMs:1000,cost:2})` twice → `[{allowed:true,remaining:1,..},{allowed:false,remaining:1,..}]`; `cost: -1`, `1.5`, `'2'` → `TypeError`.

**Docs:** README kv.limit bullets ("The window", "The answer", "The bounds") with `cost`; example line for a byte limit in KiB (`cost: Math.ceil(bytes / 1024)`), because `max` is at most 1,000,000.

**Security checklist:** one statement under the single writer, so parallel hits never pass `max` with any cost; bounds on `cost` in both halves; no SQL text from a value.

**Commit:** `server code: kv.limit takes a cost`

---

### Task 9: G109 push.send `tag`

**Files:** `crates/ferrobase-push/src/message.rs` (`MessageParts` 22-37 + `tag: Option<String>`; `MessageError` + `Tag`, `TagNeedsAlert`; `check` ~212; `apns_headers` ~167; `fcm_message` 280-330), `crates/ferrobase-js/src/push.rs` (`AppPushRequest` + `tag`; `read` 205-215, `MAX_TAG_BYTES = 64`), `crates/ferrobase-js/src/web/push.js` (`PUSH_OPTIONS` 9, request ~115), `crates/ferrobase/src/push_service.rs` (destructure 137, `MessageParts` 140), `crates/ferrobase/src/server_ops.rs:423` (`tag: None`), `client/src/server.d.ts` `PushSendOptions` (1334-1347), `README.md` "Push in server code" options and limits bullets (4983, 4986). Tests: `crates/ferrobase-push/tests/message.rs`, `crates/ferrobase-js/tests/push.rs`.

**Rules:**
- `tag`: 1 to 64 bytes of printable ASCII (the `collapseKey` rule). FCM: `android.notification.tag`. APNs: `apns-collapse-id`.
- **Controller ruling (design):** with both `tag` and `collapseKey`, APNs gets `apns-collapse-id = tag` (tag wins: it replaces the shown notification, which is what both services do with the APNs header), FCM gets both (`android.collapse_key` and `android.notification.tag`) — cost if wrong: one line of precedence.
- **Controller ruling (design):** `tag` with no `title` and no `body` is `invalid_request` ("tag needs a title or a body"): FCM has no `android.notification` block then (`fcm_message` adds it only `has_notification`), so the tag would be dropped with no error — cost if wrong: a refusal becomes a pass.

**Red tests:** `message.rs` `a_tag_goes_to_the_fcm_notification_and_the_apns_collapse_id` (`fcm_message` JSON has `message.android.notification.tag == "chat-1"`; APNs headers `collapse_id == Some("chat-1")`); `the_tag_wins_the_apns_header_over_the_collapse_key`; `a_bad_tag_is_refused` (65 bytes, a control byte); `a_tag_on_a_background_push_is_refused`. JS `push.rs`: a send with `tag` reaches the stub `AppPush` with `tag == Some(..)`; a send with `tag: 5` → `invalid_request`/`TypeError` per the existing option rule.

**Docs:** README options list + limits bullet; `server.d.ts` `tag?: string` with the text "a later push with the same tag replaces the shown one (Android `notification.tag`, iOS `apns-collapse-id`)".

**Security checklist:** a new header value is checked printable ASCII (no header injection); length bound; no tag value in a log line (`Debug` of `MessageParts` prints `is_some()` only — add the field so).

**Commit:** `push: push.send takes a tag`

---

### Task 10: G110 push.send per-device results

**Files:** `crates/ferrobase-js/src/push.rs` (`AppPushCounts` 85-93 → add `devices: Vec<AppPushDevice>`; struct loses `Copy`; `counts_answer` 218-220), `crates/ferrobase/src/push_service.rs` (`send` 136-171, `Tally` 274-330, `targets_of` 258-271 keeps the rejected rows' ids, `disable` 205-219), `crates/ferrobase-auth/src/push_devices.rs` (`push_disable` 322-345 returns the ids it disabled: `Vec<String>`), `crates/ferrobase-packages/src/package_handles.rs:270` (`PushCount` alias follows), `crates/ferrobase-js/src/web/push.js:131` (pass `devices`), `client/src/server.d.ts` `PushSent` (1349-1357), `README.md` 4984 (the answer bullet), `crates/ferrobase/src/server_ops.rs` (push test command keeps its three numbers). Tests: `crates/ferrobase/tests/push_send.rs` (helpers `counts` 70, `register` 79, `request` 53), `crates/ferrobase-js/tests/push.rs`.

**Interface:** `pub struct AppPushDevice { pub id: String, pub user: String, pub platform: &'static str /* "ios"|"android"|"unknown" */, pub result: PushResult, pub reason: Option<&'static str>, pub disabled: bool }`, `pub enum PushResult { Sent, Failed, Gone }`. JS: `devices: ReadonlyArray<{ id: string; user: string; platform: 'ios' | 'android' | 'unknown'; result: 'sent' | 'failed' | 'gone'; reason: string | null; disabled: boolean }>`.

**Rules (Controller ruling (shape)):** one entry for each device tried, in the order of the devices read; `gone` = the service called the token invalid (`Delivery::Invalid`: APNs 410/`BadDeviceToken`, FCM `UNREGISTERED`), `reason` `unregistered`/`bad_token`, `disabled` true only when this call's write disabled the row (false when a new registration kept it or the write failed); `failed` with `reason` = the delivery code (`timeout`, `not_configured`, `rejected`, `capture`, `internal`, `unavailable`, or the service code) ; `sent` with `reason: null`. `sent`, `failed`, `disabled` counts stay as they are (no change of meaning). An empty target gives `devices: []`. Cost if wrong: a field name or value spelling before release.

**Red tests:** `push_send.rs` `the_answer_lists_each_device_with_its_result`: two devices of one user, the stub service answers OK for one and `UNREGISTERED` for the other → `devices` has 2 entries with `result` `sent` and `gone`, the gone one `disabled: true`, `reason: "unregistered"`; `a_device_kept_by_a_new_registration_is_gone_but_not_disabled` (register again during the send, as the existing keep test does); JS `push.rs`: the answer object has `devices` with the stub's entries, frozen shape of plain values.

**Docs:** README answer bullet: "`devices` gives each device: `id`, `user`, `platform`, `result` and `reason`. Remove a device whose `result` is `gone`, or count deliveries from it." `server.d.ts` doc.

**Security checklist:** no token in the answer, `Debug` or a log line (the entry has the row id, not the token); full-authority server code already can read device rows, so the ids open nothing new; the list is bounded by the 500-device cap.

**Commit:** `push: push.send gives the result of each device`

---

### Task 11: jobs-end-refused: a refused End is reported, not hidden

**Files:** `crates/ferrobase-js/src/jobs.rs` (`run_job` 645-680: the `Err(error)` arm 671-674; `Inner` + `unended: Mutex<UnendedRuns>` with a total count and the last 20 entries; `pub fn unended(&self) -> Vec<UnendedRun>`), `crates/ferrobase/src/seed_run.rs` (`check_jobs` 624-641 also fails for unended runs), `crates/ferrobase/src/test_server.rs` (`Control::jobs_idle` result → `Result<(), UserRefusal>`; `Running::jobs_idle` 1182-1210 reports; handler 1624-1627 → 500 `job_end_failed`), `client/src/testing.ts` (`jobs.idle` rejects with the code), the stub in `crates/ferrobase/tests/test_server.rs:635`, `crates/ferrobase-data/src/database.rs` (test seam, below), README Jobs + `client/README.md:436`, spec 11.4/11.6 (one line each).

**Rules:**
- **Controller ruling (design): a reported failure, not a stored state.** The writer refused the write, so a new stored state cannot be relied on; the row stays `running` and the next start recovers it (spec 11.5, unchanged). The run's end failure is logged as `error` with the named event `job_end_failed` (today an unnamed message, jobs.rs:671-674), counted, and kept (last 20) in the runner. Every wait that reports job state reports it: `Jobs::unended()` is read by `seed_run::check_jobs` (`seed_job_failed: ... <package>/<name> (the end of its run was not stored: <error>)`) and by `/_test/jobs-idle` (500 `{"error":{"code":"job_end_failed","message":...}}` once any run since the start is unended; `server.jobs.idle()` rejects). `Jobs::idle()` itself keeps its `()` contract (a future that only waits), so `serve` and the drain of an old pool are unchanged. Cost if wrong: a stored `lost` state needs a DDL `CHECK` change of `_jobs` and a second write that can fail the same way.
- Read-only refusals keep today's wait-and-retry loop (jobs.rs:661-667); only the other errors count.
- Test seam (feature `test-support`): `Database::refuse_job_ends_for_tests(on: bool)`: while on, `JobCommand::End` answers `WriteError::Storage("refused for the test")` before it touches the row. **Controller ruling (design)** — cost if wrong: a test helper.

**Red tests:**
- `crates/ferrobase-js/tests/jobs.rs` `a_refused_end_is_reported_and_the_row_stays_running`: seam on; enqueue a job that succeeds; `jobs.idle()` resolves (as today); assert `jobs.unended()` has one entry with the job id/name (red today: method absent → write the test against the new API, red on the assertion `unended().len() == 1` by first adding a stub that returns empty), `_jobs` row `state = 'running'`, one captured `error` event `job_end_failed`.
- `crates/ferrobase/tests/test_server.rs` `jobs_idle_answers_job_end_failed_after_a_refused_end` using the stub `Control` (returns the refusal) → 500 with the code; and a fresh-seed test in the seed tests (`crates/ferrobase/tests/seed*.rs`) where a seed enqueues a job with the seam on → the seed fails with `seed_job_failed` naming the end.

**Docs:** README Jobs: "When the server cannot store the end of a run, the row stays `running` until the next start, the log gets `job_end_failed`, a fresh seed fails, and `server.jobs.idle()` of a test rejects with `job_end_failed`." 

**Security checklist:** durability — no new stored state; the recovery at start (spec 11.5) still ends the row; the kept list is bounded (20) and holds ids, names and the error text (no payload); no lock held across an await (`std::sync::Mutex` only around the push); fail closed for tests and seeds (a hidden failure now fails them).

**Commit:** `jobs: a refused end of a run is reported to the waits of tests and seeds`

---

### Task 12: G101 test server jobs.drain and jobs.list

**Files:**
- Modify: `crates/ferrobase/src/test_server.rs` (`Control`: `fn jobs_drain(&self, within_ms: i64) -> Pin<Box<dyn Future<Output = Result<Drained, UserRefusal>> + Send>>`, `fn jobs_list(&self) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, UserRefusal>> + Send>>`; `Running` impl ~1178; `control_routes` 1537 (array 9 → 11: `("/_test/jobs-drain", post(jobs_drain))`, `("/_test/jobs-list", post(jobs_list))`); handlers next to `jobs_idle` 1624).
- Modify: `crates/ferrobase-data/src/database.rs` + `crates/ferrobase-data/src/jobs.rs`: `Database::queued_jobs(limit: usize) -> Result<(Vec<QueuedJob>, bool), QueryError>` on a reader (static SQL `SELECT id, package, name, attempts, run_at, key FROM _jobs WHERE state = 'waiting' ORDER BY run_at, id LIMIT ?1`, limit+1 for `more`).
- Modify: `client/src/testing.ts` (type 79-82, impl 731-735), `client/README.md:436`, `README.md` (the test-server part where `/_test/*` routes are listed; grep `jobs-idle`), the stub `Control` in `crates/ferrobase/tests/test_server.rs:635`.
- Test: `crates/ferrobase/tests/test_server.rs` (fixture app with a delayed job and a job that throws twice), `client/tests/testing.test.ts`.

**Rules (rulings marked):**
- `POST /_test/jobs-drain {"withinMs": n}`: `n` whole, 0..=2,592,000,000 (30 days), else 400 `bad_request`. Let `bound = clock_now_at_start + n`. Loop: `until_quiet(cron idle, jobs idle, IDLE_ROUNDS)`; `next = next_job_at()`; `None` or `next > bound` → stop; else advance the shifted clock by `max(0, next - now)` and loop. **Controller ruling (design):** the bound is fixed at the start of the call, so a chain of retries cannot push it; at most 1,000 rounds, past that 409 `drain_limit` (the clock stays where it got) — cost if wrong: a number. **Controller ruling (design):** drain advances to job run times only, not to cron fire times (the binding says jobs; a cron fire that the advance passes still fires, as `clock.advance` does) — cost if wrong: an added `Cron::next_fire_at` later, additive.
- Answer `{ "now": <clock ms>, "rounds": <advances made> }`. **Controller ruling (shape)** — cost if wrong: client field rename.
- `POST /_test/jobs-list {}` → `{ "jobs": [{ "id", "name", "package", "attempt", "nextRunAt", "key" }], "more": bool }`, the waiting rows in run order, at most 1,000. **Controller ruling (shape):** `attempt` is the number of the next run (`attempts + 1`, the `job.attempt` its handler will see); `key` null when none; running rows are not listed (not queued) — cost if wrong: a field meaning.
- Client: `server.jobs.drain(options?: { withinMs?: number }): Promise<{ now: number; rounds: number }>` (default `withinMs: 0` = only what is due now, after idle), `server.jobs.list(): Promise<{ jobs: QueuedJob[]; more: boolean }>`; a 409 throws an `Error` with `drain_limit`.
- Docs: `jobs.idle()` resolves when nothing is due NOW at the server clock: a delayed job or a retry in backoff is not run; use `jobs.drain({ withinMs })` for those.

**Red tests:**
- Rust `jobs_drain_runs_a_retry_and_a_delayed_job_within_the_bound`: fixture route enqueues job A with `delay: 60_000` and job B that throws on attempt 1 (retry at +10 s); `/_test/jobs-idle` leaves both waiting (`/_test/jobs-list` shows 2 rows, B with `attempt: 2`); `/_test/jobs-drain {withinMs: 120000}` → both ran (route reads their result rows), `jobs-list` empty, answer `rounds >= 2`, `now >= start + 60000`.
- `jobs_drain_stops_at_the_bound`: A with `delay: 600_000`, `withinMs: 60_000` → A still listed, `now` unchanged by the advance (no job inside the bound).
- `the_drain_and_list_routes_are_guarded`: covered by the existing guard test that reads `control_paths()` (assert the two paths are in it).
- `client/tests/testing.test.ts`: `jobs.drain runs a delayed job` and `jobs.list gives the queued jobs`.

**Security checklist:** the routes are behind `control_guard` (loopback, Host, JSON, token) like the others and exist only in test-server; the loop has a round bound and each wait is the existing bounded `until_quiet`; the clock only moves forward (`advance` refuses overflow); the list has a row limit.

**Commit:** `test-server: jobs.drain and jobs.list`

---

### Task 13: G100 jobs.enqueue of another package's job

Depends on Task 8 of the plan (both edit `enqueue` in `server_module.js` 888-921): run B2 after Task 8, or fold the JS part into one commit order.

**Files:**
- Modify: `crates/ferrobase-js/src/server_module.js` (`enqueue` 888: option `package`; the local `P.jobNames` check (890) only when no `package` or `package` is the own package — JS does not know its own package name, so: when `package` is given, skip the local check and send it; Rust checks).
- Modify: `crates/ferrobase-js/src/primitives.rs` (`"enqueue"` arm 696: read `package` (absent/null → the caller's package; else `PackageName::parse`, else `invalid`); new `fn check_enqueue(registrations: &Registrations, caller: &PackageName, job: &NewJob) -> Result<(), DbError>`; call it in `serve_parsed` for every view before dispatch (replace the outside-only check at 1988) and in `lease.rs:117` after `hook_request` for a `TxRequest::Enqueue`).
- Modify: `client/src/server.d.ts:752`, `README.md` "Jobs" (6044 bullet + a new bullet), `docs/specs/2026-12-06-js-runtime-3-design.md` 11.2 (one line: cross-package enqueue).
- Test: `crates/ferrobase-js/tests/jobs.rs` (helpers `server_with_jobs` 95, `server_with` 101) — a two-package bundle: see `crates/ferrobase-js/tests/packages_primitives.rs` for the two-package fixture pattern.

**Rules:**
- `jobs.enqueue(name, payload, { delay, key, package })`. `package` is the npm name of an installed package with server code. **Controller ruling (design):** the target is an option `package`, not a `"<package>/<name>"` text (package names hold `/`; a job name is `[a-z][a-z0-9_.:-]*`) — cost if wrong: an API rename before release.
- No opt-in, no peer rule (owner 2026-12-23). The row gets `package = target`, so the run uses the target's instance, registration, capabilities and attempts (the runner already runs by `(package, name)`, `jobs.rs:722`). The `key` dedupes in the target's namespace (one waiting job for each target package, name and key).
- Unknown target package, a package with no server code in this generation, or no job of that name → `unknown_job` with the message `jobs.enqueue: the package <p> defines no job named <n>` (the code exists; "closed" = not installed / not in the current generation). Checked at enqueue in Rust for all paths (outside, `db.transaction`, `before`/`beforeCommit` hooks). **Controller ruling (design):** no build-time check (the binding allows "at build or enqueue"; names are runtime values) — cost if wrong: an added generated-type check later, additive.
- Payload: unchanged JSON rule (Task 8's one pass).
- **Controller ruling (design) "audited":** a cross-package enqueue (target ≠ caller) writes one `info` line `job_enqueued_cross` with `package` (caller), `target`, `job`, `job_id`, `request_id` (to stderr and the `_logs` table); the job run span already has `enqueued_by` (request id). No `_jobs` column and no `_audit` event (a hook transaction refuses audit events, spec audit 12.5) — cost if wrong: an `_audit` event is additive later.

**Red tests:**
- `a_package_enqueues_a_job_of_another_package`: package `a` route calls `jobs.enqueue('work', {n:1}, { package: 'b' })`; after `jobs.idle()`, b's job wrote a row whose value proves it ran in b (b's `kv` or b's collection), and the `_jobs` row had `package = 'b'` (assert before the run with `hold_claims_for_tests`, or assert the run's result row).
- `the_job_of_another_package_runs_with_its_owner_capabilities`: b has the `fetch`/secret grant and a has not; the job reads `secrets.get` of b → succeeds (proves owner capabilities).
- `an_unknown_package_or_job_is_unknown_job`: `{ package: 'nope' }` and `{ package: 'b' }` with a name b lacks → both throw `unknown_job`, outside and inside `db.transaction`, and from a `before` hook (the hook path through `lease.rs`), and no `_jobs` row exists.
- `a_cross_package_enqueue_is_logged`: captured log has one `job_enqueued_cross` with `package=a target=b`.

**Docs:** README Jobs: "`package` enqueues a job of another installed package. The job runs as a job of that package: its code, its grants and its attempts. No declaration is needed. An unknown package or job gives `unknown_job`. The server logs `job_enqueued_cross`." `server.d.ts`: `readonly package?: string` with the same text.

**Security checklist:** scope — the target runs with its own grants, never the caller's (no confused deputy: capabilities follow the row's package, not the call site); fail closed on unknown/closed target; the Rust check now covers the tx and hook paths that before relied on the JS half; payload size bound unchanged (256 KiB).

**Commit:** `server code: jobs.enqueue takes the job of another package`

---

### Task 14: G111 jobs.define `concurrency`

**Files:** `crates/ferrobase-js/src/server_module.js` (`jobsOf.define` 471-473, a `concurrencyOf(options)` beside `attemptsOf` 331; `register` record gets `concurrency`), `crates/ferrobase-js/src/runtime.rs` (record read ~1587 + `RawRegistration.concurrency`), `crates/ferrobase-js/src/table.rs` (`RawRegistration` 173-176, `Registration` 211-213 + `concurrency: Option<u32>`, check beside attempts 929-937, `MAX_JOB_CONCURRENCY = 1000`), `crates/ferrobase-js/src/jobs.rs` (`Inner` + `per_name: Mutex<HashMap<(String,String), usize>>`; `run_loop` claim ~419 and the wait ~468-495; `Claim` 527-588 decrements; `concurrency_limit(registrations, package, name)` beside `attempts_limit` 343), `crates/ferrobase-data/src/jobs.rs` (`JobCommand::Claim { full: String }` (JSON text), `CLAIM` 193-195, new static `next_run_at_free`), `crates/ferrobase-data/src/database.rs` (`claim_job(full_json: &str)` 7634, `next_job_at_free(full_json)` beside 7688), `client/src/server.d.ts:751`, `README.md` Jobs (6044-6048), spec 11.3 line on the claim. Tests: `crates/ferrobase-js/tests/jobs.rs`, `crates/ferrobase-data/tests/jobs_table.rs`.

**Rules:**
- `jobs.define(name, run, { attempts, concurrency })`; `concurrency` whole number 1..=1000, else the load is refused (`registration`, the same path and message form as attempts). No value = no cap (today's behaviour). **Controller ruling (design):** default is no cap — cost if wrong: a default value later.
- The cap is per `(package, name)`, counted in the runner from the claim to the end of the row (the `Claim` drop), also for a run that still runs on an old pool after a swap.
- The claim skips names at their cap: `CLAIM` gets `AND (package || char(0) || name) NOT IN (SELECT value FROM json_each(?2))`, `?2` the JSON array of the full names (static SQL text, one bound value). The overall job permits stay as they are.
- **Controller ruling (design):** after a claim that finds no free due job, the runner waits for the next run time of a free name (`next_run_at_free`, the same filter) or a run end (`run_ends`, which it already selects on) — never on a due-now row of a full name (that would spin: `sleep_until(past)` returns at once). `Jobs::idle()` is unchanged: a due row behind a full name is held by a running claim (`in_claim > 0`), so idle waits for that run.

**Red tests:**
- `jobs.rs` `a_job_name_runs_at_most_its_concurrency_at_once`: `jobs.define('slow', fn, { concurrency: 1 })` with a job that awaits a KV flag; enqueue 3 with a pool of 4+ permits; `hold`/counter shows at most 1 `running` row at a time (read `_jobs` rows with `state='running'` via `read_for_tests` while the first run waits) and another name still runs in parallel (proves the cap is per name).
- `a_full_name_does_not_make_the_runner_spin`: with the cap full and the other row due, `claims` count stays bounded across a `run_ends` wait (assert claim count before and after a yield-loop with a HANG_GUARD; no sleeps).
- `a_bad_concurrency_refuses_the_load`: `0`, `1.5`, `1001`, `'2'` → load error names `concurrency` and the job.
- data `jobs_table.rs` `the_claim_skips_a_full_name`: rows a/x (older) and a/y; `claim_job("[\"a\\u0000x\"]")` returns a/y.

**Docs:** README Jobs bullet: "`concurrency` caps the runs of one job name at one time (1 to 1,000). A job that hangs then holds only its own places. With no value there is no cap." `server.d.ts` `readonly concurrency?: number`.

**Security checklist:** no SQL text from a value (JSON list bound); the map lives in the runner `Inner` (not process-wide); counts are decremented in `Drop` so a cancelled run cannot leak a slot; the wait has no spin; bound 1..=1000.

**Commit:** `jobs: jobs.define takes a concurrency cap for each job name`

---

### Task 15: G119 files.get thumbnail

**Files:**
- Modify: `crates/ferrobase/src/thumbs_http.rs` — split the HTTP layer from the work: new `pub(crate) async fn thumb_blob(work: &Arc<ThumbWork>, clock: &Arc<dyn Clock>, files: &Arc<Files>, record: &FileRecord, size_text: &str) -> Result<(String, u64), ThumbFailure>` that holds today's steps after the access check (`place`/mark check, `field_has_size` 368-376, `SourceFormat::of_type`, `thumb_of` 379-440, `wait_for_turn`, `recorded`, `failed`, `source_fault`); `pub(crate) enum ThumbFailure { NotFound, Busy, ReadOnly, Unsupported(&'static str), Fault(String) }`; `serve` (342-364) maps it to the same responses as today (`thumb_fault` keeps the request id and the one error line).
- Modify: `crates/ferrobase/src/files_http.rs` (`FileService::new` 121-178 takes or is given the shared `Arc<ThumbWork>`: `with_thumbs`), `crates/ferrobase/src/backend.rs` (`Services` 796-806 + `thumbs: Arc<ThumbWork>`; `attach_services` 813 → `pool.attach_thumbs(..)`), `crates/ferrobase/src/instance.rs:495` and `crates/ferrobase/src/dev/session.rs:1974` (FileService gets the same `ThumbWork` as the backend services), new `crates/ferrobase/src/thumbs_bridge.rs` (`impl AppThumbs`).
- Modify: `crates/ferrobase-js/src/files.rs` (`get` 202-221: optional `thumb`), `crates/ferrobase-js/src/side.rs` (`SideContext` + `thumbs: Option<Arc<dyn AppThumbs>>`), `crates/ferrobase-js/src/pool.rs` (`attach_thumbs` beside `attach_files` 1504), `crates/ferrobase-js/src/web/files.js` (`filesGet` 69-77: `fileOptions`, own option `thumb`, a text that matches `^[0-9]{1,4}x[0-9]{1,4}$`, else `TypeError`), `client/src/server.d.ts:1291`, `README.md` "Files in server code" (4757) and "Thumbnails" (4725), and a route example.
- Test: `crates/ferrobase-js/tests/files.rs` (stub `AppThumbs`), `crates/ferrobase/tests/files_thumbs.rs` (helpers `png_bytes` 42, `webp_size` 91, `bomb_png` 50) for the real path and a route response.

**Interface:** in ferrobase-js: `pub trait AppThumbs: Send + Sync { fn thumb(&self, files: Arc<Files>, record: FileRecord, size: String) -> AppThumbFuture; }`, `pub type AppThumbFuture = Pin<Box<dyn Future<Output = Result<AppThumb, AppThumbRefusal>> + Send + 'static>>`, `pub struct AppThumb { pub hash: String, pub size: u64 }`, `pub struct AppThumbRefusal { pub code: &'static str, pub message: String }`. JS: `files.get(id, { thumb: '200x200' })`.

**Rules:**
- Same sizes and rules as `GET /api/files/<id>/thumb/<size>` (README 4725-4737) except the access check (server code has full authority, as `files.get`): the size text must equal an entry of `thumbs` of the field that holds the file; an unattached file, a replace mark, a field with no `thumbs` or another size → `not_found`; a type the server cannot decode or a recorded failure → `thumb_unsupported`; the 64-request / 30 s wait / copy and decode caps → `server_busy`; read-only mode → `read_only`; a store fault → `server_error` (one error line, as today). The thumbnail is made at the first request and recorded, shared with the HTTP route (one `ThumbWork` per instance, so the 2-decode cap holds for both).
- **Controller ruling (shape):** the answer is `{ file, body }`; `file` describes the bytes of `body`: `id` and `name` and `createdAt` of the source file, `type: 'image/webp'`, `size` = the thumbnail bytes — so a route can answer `new Response(body, { headers: { 'Content-Type': file.type, 'Content-Length': String(file.size) } })` — cost if wrong: two field values.
- The body stream uses the same call permit and pump as `files.get` (`call_permit`, `pump` 230+), and opens the thumbnail blob by its hash (add `Files::open_hash(&hash)` or reuse the store open that `send_served` uses).
- "Also for a route response (G63)": the returned `body` passed to `new Response(body)` in a route streams the WebP; covered by a test.

**Red tests:**
- `files_thumbs.rs` `server_code_gets_the_thumbnail_of_a_held_file`: record with `cover: file({ thumbs: ['20x20'] })` holding a 64×48 PNG; a route `return new Response((await files.get(id, { thumb: '20x20' })).body, ...)`; GET it → 200, `Content-Type: image/webp`, `webp_size(body) == (20, 20)`; and the HTTP thumb route afterwards reads the same recorded blob (decodes counter stays 1: `thumb_work().decodes()`).
- `server_code_thumbnail_follows_the_route_rules`: unattached file → `not_found`; size `30x30` not in `thumbs` → `not_found`; `bomb_png` → `thumb_unsupported`; a held decode (`hold_decode`) + 64 waiters is not needed: assert `server_busy` mapping with a unit test of the `ThumbFailure` → code map.
- `crates/ferrobase-js/tests/files.rs` `get_with_a_thumb_asks_the_thumb_service`: stub `AppThumbs` returns a known hash; the JS answer `file.type === 'image/webp'` and the body bytes are the blob of that hash; no service attached → `unavailable_here`; `thumb: 'big'` → `TypeError`.

**Docs:** README Files in server code: "`files.get(id, { thumb: '<w>x<h>' })` answers the thumbnail: the same sizes and errors as the thumbnail route, with no access check. `file` then has the type `image/webp` and the size of the thumbnail. Return `body` in a route as `new Response(body)`." Thumbnails section: one line that server code shares the work and the limits. `server.d.ts` overload doc.

**Security checklist:** no access check skipped for HTTP (the route still runs `access_of` before `thumb_blob`); bounds and waits unchanged and shared (one `ThumbWork`); no file name/byte in a log line (existing rule); a dropped call drops the lease and gives the waiting place back (existing `Drop` of `KeyLease`/`Waiting`); temp copies stay bounded (4).

**Commit:** `server code: files.get gives a thumbnail`

---

### Task 16: G99 + G113 frame origins: same-site and http-on-https refused; isSameSite, isAllowedFrameOrigin, publicUrl

**Files:**
- Modify: `Cargo.toml` (workspace dep `psl`), `crates/ferrobase-js/Cargo.toml`, `Cargo.lock` (by cargo).
- Modify: `crates/ferrobase-js/src/pages.rs` (new `frame_origin_check`, `same_site`; call in `Pool::frame_ancestors` after `frame_answer`, ~92-100), `crates/ferrobase-js/src/pool.rs` (`PoolSettings` + `public_url`, `development`; `Default` ~140-180), `crates/ferrobase-js/src/runtime.rs` (`State` gets `public_url: Option<Arc<str>>`; `set_natives` sets `publicUrl` (string or null) and natives `isSameSite`, `isAllowedFrameOrigin`), `crates/ferrobase-js/src/server_module.js` (`bind()` export list: `isSameSite`, `isAllowedFrameOrigin`, `publicUrl`).
- Modify: `crates/ferrobase/src/server_code_settings.rs` (`ServerCodeSettings` gets a non-key field `public_url: Option<url::Url>` that `pool_for` copies; `pool_for` 273), the starts that know the auth settings set it: `crates/ferrobase/src/lib.rs` (~646, serve), `test_server.rs` (run, ~150), the dev session start (`crates/ferrobase/src/dev/session.rs`, where it builds `Settings`), `seed_command.rs`/`seed_run.rs` (seed has `http.publicUrl` too). `development: true` for the pools of `dev` and `test-server`.
- Modify: `client/src/server.d.ts` (after `pages` ~968 and next to `build` ~1578), `README.md` "A page in a frame of another site" (946-972: new bullet "Same site and http" + update "Fail closed" list; the "Signed out in the frame" bullet at 966 that says "list only origins of other sites" becomes the rule), `README.md` server-code export list near `build` (2983), `client/README.md` "Pages in a frame of another site" (243).
- Test: unit tests in `pages.rs` (`mod tests`, ~240+); `crates/ferrobase-js/tests/pages_call.rs` (helpers `server_with(code, settings)` 100, `origins` 206, `names_the_pattern` 200); a JS natives test in `crates/ferrobase-js/tests/web_globals.rs` or a new `tests/frame_origins.rs` registered in `tests/main.rs`.

**Interfaces:**
- `pub fn same_site(origin: &str, public: &url::Url) -> bool` and `pub fn frame_origin_check(origin: &str, public: Option<&url::Url>) -> Result<(), FrameOriginRefusal>` in `pages.rs`; `pub enum FrameOriginRefusal { NotAnOrigin, NoPublicUrl, SameSite, Insecure }` with `fn reason(&self) -> &'static str` = `frame_origin_invalid` / `frame_origin_no_public_url` / `frame_origin_same_site` / `frame_origin_insecure`.
- `PoolSettings { public_url: Option<url::Url>, development: bool, .. }` (defaults `None`, `false`).
- JS: `export function isSameSite(origin: string): boolean`, `export function isAllowedFrameOrigin(origin: string): boolean`, `export function publicUrl(): string | null`.

**Rules (binding + rulings):**
- Same-site = same scheme and same site host: the registrable domain by the PSL (ICANN and private sections, as browsers use) of both hosts; a host with no registrable domain (an IP address, `localhost`, a bare public suffix) compares as the whole host. The port does not count. Both hosts are ASCII (an origin passes `web_origin` first; `url` gives the public host in punycode).
- `frame_origin_check(o)`: `o` must pass `web_origin(o, ["http","https"])` (else `NotAnOrigin`); no public URL → `NoPublicUrl`; public scheme `https` and `o` scheme `http` → `Insecure`; `same_site(o, public)` → `SameSite`; else `Ok`.
- `Pool::frame_ancestors`: for `FrameAncestors::Origins(list)`, check each origin; the first refusal makes the whole answer `FrameAncestors::None` (so `'none'` + `X-Frame-Options: DENY` by the existing headers code), with one line `frame_ancestors_failed: <reason>: ...` naming the reason (never the origin text past `MAX_ECHO_CHARS`, escaped with `escape_control`). **Controller ruling (design):** `'any'` stays allowed (it is the explicit choice of the package; the rule is for listed origins only) — cost if wrong: one match arm and a doc line. **Controller ruling (design):** the line is `warn` in `serve`, and `error` when `PoolSettings::development` is true (`dev` and `test-server`; `dev` calls no frame function today, so in practice `test-server`): that is the "dev error" of the binding — cost if wrong: the level of one line plus one settings field.
- **Controller ruling (design):** a pool with no public URL refuses every listed origin (`frame_origin_no_public_url`), fail closed; only unit-test pools and tool pools have none, and `serve`/`test-server` always have one. Existing `pages_call.rs` tests that expect `Origins` set `public_url` in their `PoolSettings` — cost if wrong: a test-settings change only.
- `isSameSite(o)`: false for a text that is not a web origin and false with no public URL (never throws for a string; a non-string is a `TypeError`). `isAllowedFrameOrigin(o)` = `frame_origin_check(o).is_ok()`. Both run in Rust (one native each), so the JS and the header use one rule. They work at load too (pure, no request).
- `publicUrl()` gives `public_url` as `url.as_str()` (the origin with the trailing `/`, as `http.publicUrl` is stored) or `null`; a function, not a constant, as the binding names it; it is read from `State`, set once per runtime from `PoolSettings` (no new process-wide state).
- **Controller ruling (dependency):** add the crate `psl` (list compiled into the binary, no network, no runtime file; licence MIT OR Apache-2.0 — the implementer confirms the licence and the latest 2.x version in the crate's `Cargo.toml` when cargo fetches it, and stops if it is not MIT/Apache). No PSL crate is in `Cargo.lock` today. There is no local cargo vendor directory: `.cargo/config.toml` has no `[source]` replacement, and `vendor/` holds only patched copies (`vendor/Cargo.toml` workspace; do not add `psl` there). Cost if wrong: swap to `publicsuffix` + an embedded list file.

**Red tests (each red on an assertion first):**
- `pages.rs` unit `a_same_site_origin_is_refused_and_another_site_passes`: public `https://app.example.co.uk/`: `frame_origin_check("https://forms.example.co.uk", ..) == Err(SameSite)`; `"https://example.co.uk:8443"` → `Err(SameSite)` (port ignored); `"https://other.co.uk"` → `Ok`; public `https://a.github.io/`: `"https://b.github.io"` → `Ok` (private suffix); public `https://192.0.2.7/`: `"https://192.0.2.7:9000"` → `Err(SameSite)`, `"https://192.0.2.8"` → `Ok`.
- unit `an_http_origin_is_refused_when_the_public_url_is_https`: public `https://app.example/` + `"http://partner.test"` → `Err(Insecure)`; public `http://localhost:4000/` + `"http://partner.test"` → `Ok`, `"https://localhost:5000"` → `Ok` (other scheme = other site).
- unit `no_public_url_refuses_each_origin`: `frame_origin_check("https://a.example", None) == Err(NoPublicUrl)`.
- `pages_call.rs` `a_same_site_origin_in_the_answer_gives_none` (settings with `public_url = https://app.example/`, function answers `['https://partner.test','https://www.app.example']`): result `FrameAncestors::None`, one captured `warn` event whose message has `frame_origin_same_site`; and `an_http_origin_gives_none_on_an_https_server` (reason `frame_origin_insecure`); and the positive control `another_site_still_frames_the_page` → `Origins(["https://partner.test"])`; `'any'` → `Any` unchanged.
- `pages_call.rs` `the_refusal_is_an_error_line_on_a_development_pool`: `development: true` → the event level is `ERROR`.
- JS: a route (or job) returns `[isSameSite('https://x.app.example'), isSameSite('https://partner.test'), isAllowedFrameOrigin('http://partner.test'), isAllowedFrameOrigin('https://partner.test'), isSameSite('not an origin'), publicUrl()]` with public `https://app.example/` → `[true, false, false, true, false, 'https://app.example/']`; with no public URL: `publicUrl() === null`, `isAllowedFrameOrigin(...) === false`.

**Docs:** README frames section: new bullet "**Same site and http.**" (the two refusals, `'none'` + `DENY`, the warn reasons, the PSL rule, `isAllowedFrameOrigin` to check an origin before it is stored); add the reasons to "Fail closed"; the "Signed out in the frame" bullet points to the new rule. Server code export list: `publicUrl()` (for links in mail from jobs and hooks), `isSameSite`, `isAllowedFrameOrigin`. `server.d.ts` doc comments with the same rules. `client/README.md` 243: one line.

**Security checklist:** fail closed (unknown/invalid/no public URL refuse; one bad origin refuses the whole answer); no origin text in a log line beyond the existing escaped echo; no new shared mutable state (public URL in settings and per-runtime `State`); the PSL is static data in the binary, no network; the check runs on every list answer (no cache), so a later public URL change at restart applies at once.

**Commit:** `server code: frame origins of the same site or http on https are refused; isSameSite, isAllowedFrameOrigin, publicUrl`

---

### Task 17: G64 change signals — protocol and server

**Files:**
- Modify: `crates/ferrobase-sync/src/protocol.rs` (version doc :5-28, `PROTOCOL_VERSION` :28, `MIN_PROTOCOL_VERSION` :37 and its doc :30-36; `ClientMessage` add `Watch`, `Unwatch` after `ChPub` :224; `ServerMessage` add `Watching`, `Changed` after `ChClosed` :897)
- Modify: `crates/ferrobase-sync/src/limits.rs` (`Limits` :~100-200: new field `signal_window`, const `SIGNAL_WINDOW = 250 ms` beside `AGGREGATE_INTERVAL` :48)
- Modify: `crates/ferrobase-sync/src/server.rs`:
  - the id checks of `on_text` (:2733-2790: add `Watch`/`Unwatch` to the long-id, control-character and not-ready lists), the free-of-rate list (:2726-2727: `Unwatch` is free, as `Unsub`), `scope_refusal` (:3697-3704: `Watch` needs `read`), the dispatch `match` (:2797-2932).
  - `Session` (:~2090-2160): `watches: BTreeMap<String, Watch>`; `holder` (:2140) names `"watch"`; `live` (:2151) counts watches.
  - `Connection::on_commit` (:4521): before the early returns that need subscriptions, mark each watch whose names meet `commit.changes[].collection` as pending, and open the window (`signal_due = Some(now + signal_window)`) when none is open.
  - the loop of `serve` (:5534-5610): one arm `sleep_until(signal_due)` beside `aggregate_due` (:5608), which sends one `changed` per pending watch and clears the window.
- Modify: `crates/ferrobase-sync/src/test_support.rs` (`start_with_signal_window(schema, window)` beside `start_with_aggregate_interval` :1325; a test-support hub method `end_signal_windows()` that ends each open window now, through a `watch::Sender<u64>` that each connection loop selects on, as `rule_changes` :1255 does)
- Test: new `crates/ferrobase-sync/tests/signals.rs` (+ `mod signals;` in `tests/main.rs`); `crates/ferrobase-sync/tests/protocol.rs` (version tests)

**Interfaces (wire, protocol 9):**
```json
{"t":"watch","id":"w1","collections":["reports/reports","crm/contacts"]}
{"t":"watching","id":"w1","refused":[{"collection":"crm/contacts","code":"not_allowed","message":"the collection has no read rule"}]}
{"t":"changed","id":"w1","collections":["reports/reports"]}
{"t":"unwatch","id":"w1"}
```
- `watch.collections`: 1 to `MAX_WATCH_NAMES` (64) names; a name given twice counts once. A watch takes one place of `MAX_SUBSCRIPTIONS` (100); its id is in the id space of `sub`/`agg`/`chsub`.
- `watching.refused`: per name, `unknown_collection` (no such collection in the schema now) or `not_allowed` (the collection has no read rule: `Collection.rules.read.is_none()`, `crates/ferrobase-data/src/schema.rs:324`). The other names stay watched. A watch with every name refused still holds its id and place until `unwatch` (so the client gets one answer shape). Whole-frame refusals are an `error` with the id: `invalid_message` (0 or > 64 names, id in use), `too_many_subscriptions`, `insufficient_scope`.
- `changed`: the id and the watched names that had a commit in the window, sorted. No rows, ids, counts, seq or user.

**Decisions:**
- Controller ruling (design): the window is per connection. The first commit that touches a watched name, at the time the connection takes it from its feed, opens a window of `Limits::signal_window` (250 ms); at its end one `changed` frame goes for each watch with a pending name; the next commit after that opens a new window. A steady stream gives one frame per window per watch. — cost if wrong: a window per hub (one timer for all connections) is a rewrite of the timer part only; the wire does not change.
- A rolled-back write makes no `Commit` (`Ended::RolledBack`, `tx.rs:443`; `on_commit` of the hub runs only for a committed seq, `server.rs:1205`), so it gives no signal with no extra code. A commit with no net change (`Ended::Unchanged`) has no publish either. A cascade change (FK action) is in `commit.changes` (`database.rs:163-165`), so it signals its collection.
- The signal ignores row rules on purpose (binding text: "also a write to a row that the user cannot read"). The read-rule check is at `watch` time only. A rule change of an operation closes the socket (`close_generation`, `server.rs:1290`), so the check runs again on the new socket. `on_rules` (audit-set change) cannot make a read rule absent, so no recheck there.
- `on_raise` writes (no `_seq`) close every socket with 1012 (`server.rs:1226-1240`): a watcher reconnects; the client then reports all names as changed (Task 10).
- Controller ruling (design): protocol 9, and `MIN_PROTOCOL_VERSION` 9 too, as every earlier bump moved both (git: `a4861bde9`, `34acf41dc`, `5809442d1`, `b2824c038`, `674fe8d92`, `f1f9118e2`) and "No backward compat: not live". A protocol-8 `hello` gets `unsupported_protocol` and 4001. — cost if wrong: a deployed client of protocol 8 cannot connect until it updates; keeping MIN at 8 needs a per-version gate of `watch` that does not exist today.
- Controller ruling (name): frames `watch` / `unwatch` / `watching` / `changed`; constant `MAX_WATCH_NAMES = 64`. — cost if wrong: wire names are hard to change after a client release.

**Red tests (`tests/signals.rs`, each first red on an assertion; `HANG_GUARD` only):**
- `a_commit_gives_one_changed_frame_with_no_data` (window ZERO): watch `notes`; another user's client writes a row; the watcher gets `changed` whose JSON object has exactly the keys `t`, `id`, `collections`, and `collections == ["notes"]`.
- `writes_in_one_window_give_one_frame` (window 1 h): 3 committed writes, wait for their 3 `commit` frames, then `hub.end_signal_windows()`; exactly one `changed`, then a `ping` → `pong` with no second `changed` before it.
- `a_rolled_back_write_gives_no_signal` (window ZERO): a write refused by the create rule (`writeResult ok:false`), then a `db.transaction` that throws in server code (use the `FakeCalls`/hook session of `test_support` that the hooks tests use, `tests/hooks.rs`); `ping` → `pong` arrives with no `changed`.
- `a_write_to_a_row_the_user_cannot_read_still_signals`: user B writes a row of B's that A's read rule hides; A gets `changed`.
- `a_name_with_no_read_rule_is_refused_and_the_others_stay` : watch `[notes, secret]` where `secret` has no `read` rule; `watching.refused == [{collection:"secret", code:"not_allowed", ..}]`; a write to `notes` signals; a write to `secret` (by server code or superuser) does not.
- `an_unknown_name_is_refused_alone`: `unknown_collection` for that name only.
- `watch_limits`: 65 names → `invalid_message`; 100 subs then a watch → `too_many_subscriptions`; id of an existing `sub` → `invalid_message`.
- `an_api_token_with_no_read_scope_cannot_watch`: `insufficient_scope` (`tests/auth.rs` has the token helpers).
- `unwatch_ends_the_signals`: after `unwatch`, a write gives no `changed`; `unwatch` takes no token of the rate.
- In `tests/protocol.rs`: the version test reads 9; a `hello` with protocol 8 gets `unsupported_protocol` with `supported {min:9,max:9}`.

**Security checklist:** threads — no new task; the window is a field of the connection loop. Scope/authority — read rule must exist (fail closed: no rule → refused); API token needs `read`; no row data leaves (frame key test). Limits — 64 names per watch, one place of 100 per watch, one frame per watch per 250 ms, the frame rate token for `watch`. Durability — none (a reconnect re-watches). Fail-closed — a name the schema does not have is refused, never kept for later.

**Docs:** README "Sync protocol" (:5534: version 9 sentence, refusal text "speaks protocol 9 to 9"), new "### Change signals" after "### Channels" (:5604), "## Sync errors" (:7091) new "### Errors of a change signal". Spec: add a short section to `docs/specs/2026-12-17-sync-2d-design.md` (or a ruling note in this plan; the controller picks).

### Task 18: G64 change signals — client

**Files:**
- Modify: `client/src/protocol.ts` (`PROTOCOL_VERSION` :30 → 9, the doc :1-29; client frame union :~204: `watch`, `unwatch`; server frame union :~327: `watching`, `changed`; strict parse :~739-753)
- Create: `client/src/watch.ts` (state of each handle across sockets, the pattern of `client/src/channel.ts`)
- Modify: `client/src/connection.ts` (`Connection` interface :249-311: `watch`; message switch :~2869; re-send at each `ready` as channels do, :848)
- Modify: `client/src/index.ts` (export types)
- Test: new `client/tests/watch.test.ts` (fake server as in `client/tests/channel*.test.ts`)

**Interfaces:**
```ts
export interface WatchHandlers {
    /** Names of the watch with a commit in the last window; after a reconnect, every accepted name (writes while away are unknown). */
    onChange(collections: string[]): void
    /** Names the server refused (`not_allowed`, `unknown_collection`) at the first `watching` of each socket. */
    onRefused?(refused: { collection: string; code: string; message: string }[]): void
    /** A refusal of the whole watch (`too_many_subscriptions`, `insufficient_scope`, `invalid_message`) or `closed`; the handle ends. */
    onError?(error: FerrobaseError): void
}
watch(collections: readonly string[], handlers: WatchHandlers): () => void
```
- Controller ruling (design): after a reconnect, at the `watching` of the new socket, the client calls `onChange` once with all accepted names, because a commit while the socket was down gives no frame. — cost if wrong: one extra report run per reconnect.
- The `watch` frame goes through the paced send queue (one token), as `chsub`. The result function sends `unwatch` (free of the rate).

**Red tests (`watch.test.ts`):** `a changed frame calls onChange with its names`; `refused names go to onRefused and the rest stay`; `a reconnect sends watch again with a new id and calls onChange with all accepted names once`; `the result sends unwatch and no handler runs after it`; `a whole-watch error calls onError once and ends the handle`; `protocol 9 in hello`.

**Docs:** `client/README.md` new "## Change signals: `watch()`" after "## Channels: `channel()`" (:102); the errors table "## Errors" (:62) if it lists codes.

### Task 19: G65a — `WritableStream`, `TransformStream`, `pipeThrough`, `pipeTo` to a JS sink

**Files:**
- Modify: `crates/ferrobase-js/src/web/streams.js` (header :1-10; `pipeTo` :638-646 takes a `WritableStream` too and keeps the Rust sink path `pipeToOutgoing` :461; add `pipeThrough`; new classes `WritableStream`, `WritableStreamDefaultWriter`, `WritableStreamDefaultController`, `TransformStream`, `TransformStreamDefaultController`; `defineGlobal` list :757-759)
- Modify: `crates/ferrobase-js/src/web.rs` only if a new file is added to the concatenation (:13-46); prefer one file
- Test: `crates/ferrobase-js/tests/web_bodies.rs` (change `pipe_to_takes_only_a_sink_of_rust` :508 to `pipe_to_takes_a_writable_stream_or_a_sink_of_rust`; new tests below), `crates/ferrobase-js/tests/route_calls.rs` (one route test)

**Decisions:**
- Scope: the WHATWG default (non-byte) forms. Queuing strategy: `highWaterMark` counts chunks as `ReadableStream` does now (`highWaterMarkOf` :313; no `size()`); `size` in a strategy throws `TypeError` (same rule as `source.type` :577-579). Defaults per the standard: `WritableStream` hwm 1, `TransformStream` writable hwm 1 and readable hwm 0.
- `pipeTo(dest, { preventClose, preventAbort, preventCancel, signal })`: back-pressure by `writer.ready` (desiredSize ≤ 0 waits; no read from the source while it waits). Error and close propagate both ways as the standard says. `signal` only when the server has `AbortSignal` (check `server_module.js` globals :3111; if it is absent, an option `signal` throws `TypeError`).
- `pipeThrough({ writable, readable }, options)` = `pipeTo` with the promise marked handled, returns `readable`.
- No new limit: a JS stream holds only JS memory, which the runtime memory limit counts (`engine.rs:335`); a Rust sink keeps its limit of 16 (`MAX_OUTGOING_STREAMS`, `side.rs:476`).

**Red tests:** `a_transform_stream_maps_chunks_and_runs_flush` (upper-case transform; flush enqueues a last chunk; reader gets them in order); `pipe_through_stops_the_source_while_the_reader_waits` (a source that counts `pull` calls; read 1 chunk of a 3-stage pipe; assert pulls ≤ 3 (one per stage hwm) and no more after a microtask drain); `a_writable_stream_write_waits_for_ready` (sink `write` returns a held promise; `writer.ready` stays pending; `desiredSize` 0); `an_error_in_the_transform_errors_the_readable_and_cancels_the_source` (source `cancel` called with the reason); `pipe_to_takes_a_writable_stream_or_a_sink_of_rust` (a JS sink gets the chunks; a Rust sink still works); route: `a_route_body_from_pipe_through_streams_out` (`new Response(src.pipeThrough(new TransformStream(...)))`, body bytes as expected, `head().status == 200`).

**Docs:** README "What server code does not have" (:6293-6295: drop `WritableStream`, `TransformStream`); `client/README.md` "Web globals" (:291-295); spec ruling 15 of `docs/specs/2026-12-06-js-runtime-3-design.md` (:1570) and the deferred list (:31, :43), and `docs/specs/2026-11-30-ferrobase-design.md:284`: one line each. `client/src/server.d.ts` needs no change (the DOM lib declares these classes, :6-7).

**Security checklist:** threads — JS only. Limits — memory limit of the call; no unbounded queue (hwm counts chunks and back-pressure holds the source). Fail-closed — a strategy with `size` or a byte source throws.

### Task 20: G65b — `CompressionStream('deflate-raw' | 'deflate' | 'gzip')`

**Files:**
- Modify: `crates/ferrobase-js/Cargo.toml` (`flate2.workspace = true`; workspace pin `Cargo.toml:162` is `=1.1.11` with `zlib-rs`; no new crate in `Cargo.lock`)
- Create: `crates/ferrobase-js/src/compress.rs` (a table of compressors of one runtime, keyed by a handle number; `flate2::Compress`)
- Modify: `crates/ferrobase-js/src/runtime.rs` (natives object :1985-2005: add `compress(handle | format, bytes, finish)`; the sync model is `native.subtle`, :1736-1760); free the table of a call at its end (where the call state is dropped) and of the runtime at its drop
- Modify: `crates/ferrobase-js/src/web/streams.js` (class `CompressionStream` built on `TransformStream` of Task 11; global)
- Test: `crates/ferrobase-js/tests/web_bodies.rs`, `crates/ferrobase-js/tests/route_calls.rs`, unit tests in `compress.rs`

**Decisions:**
- Formats: `deflate-raw` (`Compress::new(level, false)`), `deflate` (`new(level, true)`), `gzip` (`Compress::new_gzip(level, 15)`; present with the `zlib-rs` feature, which enables `any_zlib`: `flate2-1.1.11/src/mem.rs:244-245`). Any other format: `TypeError` (the standard). Level 6 (default). `DecompressionStream` is not in this task (it needs a bomb limit; say so in README).
- Controller ruling (design): compression is a sync native on the JS thread, one call per input piece of at most 64 KiB (`CHUNK_BYTES`, `side.rs:313`; JS splits a larger chunk), so one native call is short and the turn and call limits still apply between pieces (a native cannot be interrupted: `engine.rs:223-252`). Output of one piece goes back as one `ArrayBuffer` (empty pieces are not enqueued). — cost if wrong: a pool-thread design is larger and adds a wait per chunk.
- Controller ruling (limit): at most 16 open compressors per call (`MAX_COMPRESSORS`, same number as outgoing streams); one more throws `FerrobaseError('limit_exceeded')`. A compressor's zlib state (~300 KiB) is outside the QuickJS memory limit, so the count is the bound; the table also counts its bytes in the bytes that Rust holds for the call if that counter exists (`CallStart::memory_bytes`, `call.rs`). Freed at `finish`, at stream cancel/error, and at the end of the call. — cost if wrong: a later raise is easy; a lower one breaks apps.
- Handle numbers are per runtime and checked against the calling call (a handle of another call is `TypeError`), so a kept runtime (G105 idle runtimes) never sees another call's compressor.

**Red tests:** `compression_stream_deflate_raw_round_trips` (job compresses 200 KiB of text in chunks of 10 KiB; Rust inflates the base64 result with `flate2::read::DeflateDecoder` and compares; and size < 30% of input for repetitive text); `deflate_and_gzip_have_their_headers` (zlib header `0x78`, gzip `1f 8b`, both inflate); `an_unknown_format_is_a_type_error`; `a_chunk_over_64_kib_is_compressed_in_pieces` (1 MiB chunk; result inflates; test seam counts native calls ≥ 16); `the_seventeenth_compressor_is_limit_exceeded`; `the_compressors_of_a_call_are_freed_at_its_end` (test-support count of the table is 0 after the job); route: `a_route_streams_a_gzip_body_with_back_pressure` (route_calls.rs pattern of `the_request_body_streams_in_and_the_response_streams_out` :619; body inflates to the source).

**Docs:** README "What server code does not have" (:6295: drop `CompressionStream`, keep `DecompressionStream`), the limits text of `limit_exceeded` (:6022: "more than 16 compressors"); `client/README.md` "Web globals" (:293-295); spec ruling 15 line.

**Security checklist:** threads — runs on the JS thread, no spawn. Limits — 16 per call, 64 KiB per native call, memory outside QuickJS bounded by the count. Descriptors — none. Fail-closed — unknown format throws; a stale or foreign handle throws.

### Task 21: The `hook_timeout` message names the kind of operation

Binding text (HANDOFF.md:163, :188): a read that passes its deadline says "the server could not do this write in time". Word the message by the kind of operation.

**Files:**
- Modify: `crates/ferrobase-data/src/database.rs:920-926` (`WriteError::HookTimeout { limit }`, `#[error("the server could not do this write in time")]`). The code mapping at 1080 and the `is_decided` list at 1140 keep `{ .. }`.
- Add `OpKind` in `crates/ferrobase-data/src/session.rs` beside `Limit` (289-329), and export it in `lib.rs` (136 area).
- Construction sites (each gets `op`):
  - database.rs:2660 (`call_hook` used up): `Write`.
  - database.rs:2684 (a pattern: use `{ limit, .. }`).
  - stamp.rs:233: `Write`.
  - tx.rs:341 (`past_end`) and tx.rs:360-364 (`dispatch_in_time`): by the request; see the ruling below.
  - session.rs:776-777 (`write_error`, a hook): `Write`.
  - session.rs:467 (a pattern: `{ limit, .. }`).
  - raw_sql.rs:818 (`prepare_error`) and :1035 (`step_error`): `Write`. tx.rs overrides it for a read request of an explicit transaction.
  - raw_sql.rs:1519 (a unit test).
  - user_read.rs:659 and :1207 (`Limit::ReadStatement`, a read as a user): `Read`.
  - ferrobase-js `pool.rs:2409` (guards): `Write`, and the pattern at 2438.
  - `crates/ferrobase/src/data_http/errors.rs:319` (pattern) and :352 (a test value).
- Tests that build `WriteError::HookTimeout { limit: X }` must add `op: OpKind::Write`:
  - `ferrobase-data/tests/{write_keys.rs:260,301; before_commit.rs:650,663,697,738,746; hook_session.rs:369,388,401,420,735,783,804,819,837,860,962,1223,1288,1302}`
  - `ferrobase-js/tests/{hook_cpu.rs:312,342,378,411,493,509,536,550; limits.rs:224; primitives.rs:1536}`

  `pool_model.rs:690` and `logging.rs:237` use `{ .. }` and do not change. The compiler finds every site: a struct pattern with no `..` fails to compile.
- Test: `crates/ferrobase-data/tests/transaction.rs`.
  - `a_read_past_the_end_of_db_transaction_does_not_run` (537) uses `open_timed`, `begin`, `all_notes()` and `failed()`, and `timer.advance(3601 s)`.
  - `the_end_of_db_transaction_stops_a_find_that_runs` (877) and `..._an_aggregate_that_runs` (890) use `open_moved` and `assert_stopped_at_the_end` (864).
  - `the_end_of_db_transaction_stops_the_sql_of_a_record_write_that_runs` (941) is the write twin.
  - Also `crates/ferrobase-data/tests/hook_session.rs:389` and `crates/ferrobase/tests/faults.rs:265`. Both keep the write text.

**Interfaces:**
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind { Read, Write }   // Display: "read" / "write"
// WriteError:
#[error("the server could not do this {op} in time")]
HookTimeout { limit: Limit, op: OpKind },
// TxRequest::op_kind(&self) -> OpKind: Get | Find | Aggregate | Check | SeedOwned => Read; every other => Write.
```
`DbError::from` (session.rs:462-471) takes the message from `to_string()`, so the read text reaches `ctx.db`/`tx` callers. The code stays `hook_timeout`, and `reason` stays `Limit::as_str()`.

Controller ruling (fact-check): carry the kind as a field `op: OpKind` on `HookTimeout`. Do not use a new variant, so every `{ limit }` pattern becomes a compile error and no `matches!(.., HookTimeout { .. })` site misses a new variant. In tx.rs the op is the request's kind only for an explicit-transaction scope (`self.outer.is_none()`). A hook scope (`self.outer.is_some()`) is always `Write`: a find inside a `before` hook that runs out of time is still the write's timeout, and the client of the write must keep "write" (faults.rs:265). `dispatch_in_time` sets the op on the timeout it returns, also on a nested one that it keeps from `batch.fatal`. `past_end` gets the op as a parameter. The commit check at tx.rs:540 passes `Write`. A raw `sql` request counts as `Write`. `Limit::ReadStatement` is always `Read`. — cost if wrong: a raw `SELECT` in `db.transaction` past the end still says "write". The field form touches about 45 test lines mechanically.

- [ ] Step 1, red test. In transaction.rs, extend `a_read_past_the_end_of_db_transaction_does_not_run` and `the_end_of_db_transaction_stops_a_find_that_runs` (through `assert_stopped_at_the_end`, or a second assert in the test) with `assert_eq!(late.message, "the server could not do this read in time")`. Add the same for the aggregate test. In `the_end_of_db_transaction_stops_the_sql_of_a_record_write_that_runs`, assert `"the server could not do this write in time"` (the twin). Keep hook_session.rs:389 and faults.rs:265 as they are: the write text, through a hook. Add a test in user_read's tests (or `crates/ferrobase-data/tests/` for read sessions) for the read text at `Limit::ReadStatement`, if a test of `over_budget` exists. Find it with `grep -rn read_statement crates/ferrobase-data/tests`.
- [ ] Step 2: run; red (the message says "write").
- [ ] Step 3: implement; green. Run the changed test files of ferrobase-data and ferrobase-js, and `faults.rs` f1.
- [ ] Step 4: update the spec table at `docs/specs/2026-12-06-js-runtime-3-design.md:1228` to name both texts. Commit `data: the hook_timeout message names a read or a write`.

---

### Task 22: (after G105 merges; merge origin/main first) G67 — a package function at the first start of a new build

**Files:**
- Modify: `crates/ferrobase-js/src/server_module.js` (`hooks` object :432-464: `hooks.build(handler)`; `runCall` dispatch :2791-2840: kind `build`; runner that opens `P.db.transaction`, calls the handler with `{ db: tx, buildId, previousBuildId, package }`, then sends `{op:'build.done'}` on the tx before the commit)
- Modify: `crates/ferrobase-js/src/table.rs` (`RegistrationKind` :49-125: `Build`; `Registrations` :266: `builds: BTreeMap<PackageName, usize>`; check: at most one per package, else load error)
- Modify: `crates/ferrobase-js/src/engine.rs` (registration kind list ~:797), `crates/ferrobase-js/src/shared.rs` (`TopTarget` :66: `Build`; resolve beside `Seed` :1560, :1853), `crates/ferrobase-js/src/primitives.rs` (op `build.done` → `TxRequest::BuildDone`, allowed only for a call of kind build)
- Create: `crates/ferrobase-js/src/build_hook.rs` (`Pool::run_build_hooks(build_id) -> Vec<BuildHookOutcome>`, modelled on `Pool::run_seed`, `pool.rs:1587`)
- Create: `crates/ferrobase-data/src/build_runs.rs` (DDL + read of the previous id + the `BuildDone` serve); modify `crates/ferrobase-data/src/database.rs` (DDL list at open :4507-4538; `TxRequest` in `session.rs` :~470), `crates/ferrobase-data/src/uninstall.rs:94` (delete the package's row on uninstall)
- Modify: `crates/ferrobase/src/backend.rs` (`finish_backend` :1018: run after `pool.attach` :1040 and before `Jobs::start_with_source` :1104 and `Cron::start_with_source` :1112), `crates/ferrobase/src/operation/live.rs` (after the swap, ~:1258, before `drain` :1629), `crates/ferrobase/src/reload.rs` (`ServeTarget::install` :439-470, after the swap)
- Modify: `client/src/server.d.ts` (`hooks` :699: `build(handler: (ctx: BuildContext) => void | Promise<void>): void`; `BuildContext`)
- Test: new `crates/ferrobase/tests/build_hook.rs` (+ `mod` in `tests/main.rs`; helpers `common/package_server.rs::write_server` :21, `common/mod.rs::start_test_server` :151 / `start_app_with` :402), `crates/ferrobase-js/tests/` unit test of the table check, `crates/ferrobase-data/tests/` for the mark

**Interfaces:**
```ts
// ferrobase:server
hooks.build(async ({ db, buildId, previousBuildId, package: name }) => { /* db = a full-authority tx */ })
```
- Stored: `_build_runs(package TEXT PRIMARY KEY NOT NULL, build_id TEXT NOT NULL, done_at INTEGER NOT NULL) STRICT`.
- Log: span `ferrobase.build_hook` (`info`) with `package`, `build_id`, `previous_build_id`, `duration_us`, `outcome`, `reason`; an `error` event `build_hook_failed` on a failure.

**Decisions:**
- Controller ruling (name): a registration `hooks.build(handler)` in the package's server entry (same place and mechanism as `jobs.define`, `server_module.js:265` → `runtime.rs:1548`), not a manifest key: no build-tool change (the `seed` key needs generated code, `ferrobase-build/src/server_module.rs:1539-1563`). — cost if wrong: renaming a public API after TinyCld uses it.
- The run: once per package with a handler, in package load order, each in its own `db.transaction` with full authority (`Authority::Full`, no user, origin source `build`), when `_build_runs.build_id` of the package differs from the current `buildId` (`LoadedBuild.build_id`, `lib.rs:879-882`) or is absent. The done-mark is written by `build.done` inside the same transaction, so the mark and the work commit together: a throw, a time-out or a crash leaves no mark, and the next start, operation or reload runs it again. A package that is new in an operation runs at once.
- Controller ruling (design, time): the call runs as a job-class call (limit `--call-limit-ms`, 10 s) and its transaction is under `--transaction-limit-ms` (1 s today; Task 16 makes it CPU time). Not `--migration-step-limit-ms` (10 min): that would let one package hold the writer for minutes at start. — cost if wrong: a package whose work needs more than 1 s of one transaction cannot finish; it can split work over several calls only if the API allows several transactions (then the done-mark goes in the last; out of scope).
- Controller ruling (design, failure): a failure never stops the server. At start: `error` event, no mark, the server serves; in an operation or a reload: `error` event, the operation result stays as it is (it committed before the swap), no mark. — cost if wrong: if the owner wants fail-closed, a failure at start becomes `StartFailure::After` (`backend.rs:667`) and in an operation the hook must move inside the hold, which cannot run record writes against the new schema before the swap (data steps have `sql` only for that reason, `migration_step.rs:1-6`).
- Controller ruling (design, "before the first request"): at start the run is before any socket is bound (`TcpListener::bind` is at `lib.rs:2178`) and before jobs and cron start. In a live operation and a `SIGHUP` reload it runs right after the swap, and a request of the new build can come before it ends; README says so, and TinyCld keeps its route check (its own text allows this: "If Ferrobase cannot hold the requests, the check in our routes stays"). A request gate for operations is a separate item if the owner wants it. — cost if wrong: adding a gate later changes no API.
- `dev` restarts its backend at each change through `finish_backend` (`dev/session.rs:2881` → `backend.rs:742`), so it runs at each new build id; `test-server` runs it at start. Shards use the same `start` (`shard/mod.rs:877`, :1397).
- Backup/restore: the mark is in the database, so a restore of an older database with a newer build runs the handler again (wanted).

**Red tests (`crates/ferrobase/tests/build_hook.rs`):** `a_build_hook_runs_once_before_the_first_request` (handler writes a row with `buildId`; the first HTTP request after the ready line sees the row; a restart with the same build does not run it again: row count stays 1, log has no second `ferrobase.build_hook` span); `a_new_build_runs_it_again_with_the_previous_id` (change the server code, restart: `previousBuildId` = old id); `a_failed_hook_leaves_no_mark_and_runs_at_the_next_start` (handler throws once — a kv-free way: it throws when a row `fail` exists; the server still answers; `_build_runs` has no row; after removing the row and restarting, it runs); `a_failed_hook_rolls_back_its_writes`; `a_live_operation_runs_the_hook_of_the_new_build` (`tests/operation_live.rs` fixture `tests/fixtures/ops`); `a_second_hooks_build_in_one_package_is_a_load_error`; `uninstall_removes_the_mark` (ferrobase-data test on `uninstall.rs`); `build_done_from_another_call_kind_is_refused` (a route sends `build.done` → `unavailable_here`).

**Docs:** README "### The four hook kinds" (:5909; becomes "hook kinds" + build), "### The exports of `ferrobase:server`" (:5651), "### At start and `SIGHUP`" (:1797: one paragraph on the order), "### What `build.json` holds" (:652: `buildId` triggers it); `client/src/server.d.ts` types; spec: a section in `docs/specs/2026-12-14-packages-4-design.md` near 13.2 (:475) or a ruling note.

**Security checklist:** authority — full authority, no user, only the package's own handler; `build.done` only from a call of kind build and only for its own package (Rust takes the package from the call, never from JS). Durability — the mark commits with the work in one transaction; crash = rerun. Limits — one handler per package; call limit and transaction limit apply; a failure does not loop within one start (one try per start/operation/reload). Fail behaviour — fail-open on availability, by ruling above. Private table — `_build_runs` starts with `_`, so the raw-SQL authorizer refuses it (`migration_step.rs:4`: no `_` table); check `check_shape` (`operation/steps.rs:1348`) and `PRIVATE_OBJECTS` (`crates/ferrobase-auth/src/schema.rs:~20-46`) for whether a data table must be listed.

### Task 23: G115a — the payload of `jobs.enqueue` goes beside the request

Depends on plan Task 8 (same function; do it after Task 8).

**Files:** `crates/ferrobase-js/src/server_module.js` (`enqueue` :888-920; a variant of `askVia` :1883 that sends `P.requestBytes(text, bytes)` and reads the text of the `[text, buffer]` answer, `runtime.rs:976`, :1713-1719), `crates/ferrobase-js/src/primitives.rs` ("enqueue" :696-709 reads the payload from the bytes of the request, UTF-8 checked, and refuses a field `payload` in the JSON), test in `crates/ferrobase-js/tests/` (jobs tests; find the file with `jobs.enqueue` tests, e.g. `tests/jobs.rs`).

**Decision:** Controller ruling (design): reuse `requestBytes` with the UTF-8 bytes of the payload JSON (`native.utf8Encode`, `web_natives.rs:238-278`), so no new native; the payload text is no longer escaped inside the request JSON and Rust does not unescape it. Size check stays in Rust (`MAX_JOB_PAYLOAD` 256 KiB, `ferrobase-data/src/jobs.rs:13`, :71). — cost if wrong: small; internal only.

**Red tests:** `the_payload_of_enqueue_is_not_in_the_request_json` (test seam: the request text that Rust gets for op `enqueue` has no key `payload`; the job runs with the same payload, including a text with quotes and `\u2028`); `a_payload_over_the_limit_is_still_invalid_row`; `an_enqueue_request_with_a_payload_key_is_invalid` (a package that calls the native by hand).

### Task 24: G115b — the changes of a `beforeCommit` hook are parsed outside its CPU budget; G115c — the CPU time of a hook in the log

Needs G105 merged (engine call start and lease change there).

**Files:**
- `crates/ferrobase-js/src/engine.rs`: at the start of a hook call on a write runtime, parse the `input` text to a JS value before the call's CPU meter starts (main: meter set at the first turn, `engine.rs:1348-1357`; g105 branch: same function, lines moved), and pass the value to `runCall` instead of the text.
- `crates/ferrobase-js/src/server_module.js` (`runCall` :2791, `JSONParse(input)` :2799: take a parsed value for hook kinds).
- `crates/ferrobase-js/src/lease.rs` (`span_of` :262-297: field `cpu_us`; `call` :246-254: record `cpu` of the outcome).
- Test: `crates/ferrobase-js/tests/logging.rs` (`assert_common` :206-212 or a new test), a hook test with a fake `HookTimer` whose `thread_cpu` moves while the parse runs (pattern: `engine.rs:1789-1820` test timer).

**Decisions:**
- Controller ruling (design): option "parse outside the CPU budget", for `beforeCommit` only (the `before` hook input is G120's, which makes it lazy). Not paging: paging changes the shape of `ctx.changes` (public API). The parse still counts in the wall limit for hooks (`hook_wall`, 5 s) and in the memory limit of the write runtime (128 MiB), so it stays bounded. — cost if wrong: if the owner wants pages, `ctx.changes` becomes an async iterator (API change, larger task).
- `cpu_us` is the CPU time that the writer counts for the call (`HookOutcome.cpu`, `session.rs:352-357`), the same value as the limits use; when the engine sent none, it is the wall time (fail closed, `lease.rs:240-245`), and the span then also has `cpu_measured = false`.

**Red tests:** `the_parse_of_before_commit_changes_does_not_count_in_its_cpu` (fake timer adds 50 ms of thread CPU for the parse; limit 20 ms; empty `beforeCommit` hook on a 20,000-change write commits); `a_before_commit_hook_that_spins_still_times_out` (negative: CPU in the body counts); `each_hook_span_has_cpu_us` (logging.rs: `field(span, "cpu_us").parse::<u64>()` for guard, before, before_commit).

**Docs:** README "Limits and their flags" paragraph at :6020 (the parse of `ctx.changes` does not count in the CPU limits; the wall limit and memory do), "### The log" (:6173: `cpu_us`).

### Task 25: G112 — the limit of `db.transaction` counts CPU time, with a wall backstop

Needs G105 merged. Depends on G105 code (g105 branch names):
- `crates/ferrobase-js/src/pool.rs:480` `Shared::writer_hold` and :893 `writer_hold: settings.guard_limits.db_transaction` — must become the new wall backstop, or the hold of G107 ends before a CPU-limited transaction does.
- `crates/ferrobase-js/src/shared.rs:1916-1930` (`Place::attempt`, the `CallEvent::Answer` arm: `runtime.hold_writer(id)`, `end_after(shared.timer.now(), shared.writer_hold)`, `runtime.release_writer`).
- `crates/ferrobase-js/src/runtime.rs:629` `Control::writer_hold` and the `writer_holds` map (:643-647 region) — the engine learns here which call holds the writer; G112 adds the CPU meter to the hold.
- `crates/ferrobase-js/src/engine.rs:1133` (start gate `HoldGate::pick`) and the turn loop where turn CPU is read (main `engine.rs:1351`).

**Files:** `crates/ferrobase-data/src/tx.rs` (`serve_transaction` :470-560; `Open` struct; `TxHandle` :~680-720; `transaction_for` :731-739), `crates/ferrobase-data/src/database.rs` (`Deadline` :2091-2135: a CPU part for a transaction end; `crate::progress` stops with a CPU end too, `progress.rs:41-90`), `crates/ferrobase-data/src/session.rs` (`HookLimits` :410-446: field `db_transaction_wall`; `Limit` :288-325: `DbTransactionWall` → `"db_transaction_wall"`), `crates/ferrobase-js/src/primitives.rs` (`begin` :1870-1891 gives the handle's CPU meter to the pool hold), the G105 files above, `crates/ferrobase/src/server_code_settings.rs` (key `serverCode.transactionWallLimitMs` beside :206, flag `--transaction-wall-limit-ms` beside :725, check `>= transactionLimitMs` as `hookWallLimitMs` is checked, default fill :973), README.

**Decisions:**
- What counts (Controller ruling, design): the CPU time of the writer thread while it serves the requests and the commit of the transaction (thread-CPU difference around `TxScope::serve` and the commit step, `SystemTimer::thread_cpu`, `database.rs:447-457`), plus the CPU time of the JS thread in the turns of the call that holds the transaction, from "begun" to the commit. The engine adds each turn's CPU of the holding call to an `Arc<AtomicU64>` (nanoseconds) that `TxHandle` carries; the writer reads it at each request and at the commit. This is the same split as the hook limits ("the runtime thread while the hook runs, and the writer thread while it serves", README :6020). With no CPU clock (`thread_cpu() == None`), the wall time counts (fail closed, as `HookTimer` doc `database.rs:371-373`). — cost if wrong: counting only writer CPU would let JS work between requests be free; counting turn wall time keeps part of the load problem.
- The checks: at each request and at the commit (as `past_end` today) and inside a running statement (the progress handler, G93) with the rest of the CPU budget; a JS loop with no request is ended by the wall backstop or by the call's own limit, and its commit is refused.
- The wall backstop (Controller ruling, value): new `--transaction-wall-limit-ms`, default 3 s, at least `--transaction-limit-ms`. It bounds the time that one transaction holds the single writer: `recv_timeout` (:512-517) waits until the wall end, and the G105 hold (`writer_hold`) uses the same value. — cost if wrong: every other write can wait up to this long behind one transaction (today 1 s); 5 s (the hook wall) doubles the worst case for clients.
- Error: the CPU end is `hook_timeout` with `limit`/`reason` `db_transaction` (unchanged for apps); the wall end is `hook_timeout` with `db_transaction_wall` (new name). Coordinate with plan Task 3, which adds an op kind to `WriteError::HookTimeout`.
- Raw `db.sql` outside a transaction and user reads keep the wall `db_transaction` end (`database.rs:7886`, :7918, :7996; `raw_sql.rs:1144`, :1239): not in this item.

**Red tests:** `ferrobase-data/tests/transaction.rs`: `a_transaction_that_waits_on_the_clock_but_uses_little_cpu_commits` (held/fake timer: wall moves 2 s, thread CPU 10 ms, limit 1 s, backstop 3 s → commit ok); `a_transaction_past_its_cpu_limit_fails_at_the_next_request` (fake CPU 1.1 s → `hook_timeout`, reason `db_transaction`); `the_wall_backstop_ends_a_transaction_that_waits` (wall 3 s, CPU 0 → `transaction_closed`/`hook_timeout` with `db_transaction_wall`, and a write queued behind it runs after); `the_js_cpu_of_the_holding_call_counts` (meter set to 1.1 s by the test → refused at commit). `ferrobase-js/tests/shared_start.rs` (G105 file): `the_writer_hold_lasts_to_the_wall_backstop` (hold ends at `writer_hold` = backstop, not at `db_transaction`). `crates/ferrobase/tests/settings.rs`: `transaction_wall_below_transaction_limit_is_refused`.

**Docs:** README limits table row "One `db.transaction`" (:5995) split in two rows (CPU limit; wall backstop), the paragraph at :6020, `db.transaction` text at :5725 ("keep it short (1 s of CPU by default; it holds the writer for at most 3 s)"); spec `docs/specs/2026-12-06-js-runtime-3-design.md` 8.7 / 8.5 (:818): one ruling note.

**Security checklist:** threads — no new thread; an atomic shared between the engine thread and the writer. Limits — the backstop bounds writer occupancy (fail closed when the CPU clock is missing). The hold of G105 must use the same backstop, or calls start while a transaction still holds the writer.

---

### Task 26: `ota patch` keeps the app's own hunks; `--check` covers every file it owns

(Owner add 2026-12-24. Run it after Task 7; it is independent.)

**Files:**
- Modify: `crates/ferrobase/src/ota/patch.rs` (`write_patch` ~221-280, `check_installed` ~283-320, `Written`), `crates/ferrobase/src/ota_command.rs` (the output of `ota patch`)
- Modify: README.md (the `ota patch` section; grep `ota patch`)
- Test: `crates/ferrobase/tests/ota_patch.rs` (existing fixtures and helpers there), unit tests in `patch.rs`

Controller ruling (keep, not refuse): `ota patch` keeps the app's own file sections. A file section (`diff --git a/<p> b/<p>` to the next one) of the existing `patches/one@<ver>.patch` whose path is NOT a file of the embedded patch is kept byte for byte; the sections of the paths that the embedded patch owns are replaced by the embedded text (an older ferrobase wrote them; they cannot be told apart from an app edit). The output is the embedded sections, then the kept sections in path order. `ota patch` prints one line for each kept path (`kept <path> (not a file of the ferrobase patch)`). Owner add: nothing is replaced silently — when an existing section of an owned file differs from the embedded text, `ota patch` prints `replaced <path>` as a warning before it writes (test: `ota_patch_warns_for_each_replaced_owned_section`, the old owned section gives one `replaced <path>` line; an identical section gives none). The README tells an app not to edit those files and lists the owned files. A file that cannot be split into sections (not UTF-8, or text before the first `diff --git` that is not a pnpm/git header) is refused with the new code `patch_unreadable` (`PatchError::Unreadable { path, reason }`), and nothing is written. --check: the set of files that `check_installed` checks is the set of `diff --git` paths of the embedded patch (derived from PATCH, not a hand list), and each must be in the lock; a unit test asserts lock paths == patch paths as sets. First find what "router files" in the queue line means (HANDOFF line: "its --check ignores router files"): a file of One that the embedded patch changes but the lock or the check misses, at this main or at a recent tag. If the check at this main already covers all eleven files, say so in the report; the set-equality test still goes in.

- [ ] Step 1: red tests in `ota_patch.rs`: `ota_patch_keeps_the_apps_own_hunks` (an existing patch file = an old text of an owned file + one section for `dist/esm/router/foo.mjs`; after `ota patch` the file = embedded PATCH + that section byte for byte; the output names the kept path); `ota_patch_refuses_an_unreadable_patch_file` (code `patch_unreadable`, file unchanged); unit `the_lock_lists_every_file_of_the_patch` (sets equal). Run; show red.
- [ ] Step 2: implement; green. The combined file is a valid git patch (each section ends with a newline), so pnpm applies it.
- [ ] Step 3: README: `ota patch` keeps the sections of files that it does not own; a hunk of the app in a file that the ferrobase patch owns is replaced at the next `ota patch`. Commit `ota: patch keeps the app's own hunks; check covers every patched file`.

### Task 27: G124 users(role, id) index, and the README rule for a filter with an id cursor

(Owner add 2026-12-24. Independent; run after Task 26.)

**Files:**
- Modify: `crates/ferrobase/core/schema.ts` (declare the index on `users` the way other indexes of core are declared), `crates/ferrobase/core/schema.compiled.json` (regenerate with the repo's own command, not by hand — find it: grep `schema.compiled.json` in crates/ferrobase and tools/)
- Create: `crates/ferrobase/core/migrations/0010_users_role_id.sql` (the next number at this main; the format of the others: `-- ferrobase migration, format 1`, `-- up` / `-- down`; generate it with the repo's migration command if there is one). Do not edit a released migration (0001-0009).
- Modify: `crates/ferrobase/src/core_package.rs` (the migration list, ~21-30)
- Modify: README.md, at the `db.find` cursor / paging text.
- Test: a test beside the existing core-schema tests (grep `core_package` in crates/ferrobase/tests and src).

Rule: index name follows the core naming (`"ix_users:role,id"` style; match what the migration generator writes for a two-column index). Test `the_users_role_index_serves_a_role_read_with_an_id_range`: open a core database with all core migrations, seed 20,000 users (several roles; random roles are fine), run `ANALYZE`, then `EXPLAIN QUERY PLAN` of `SELECT ... FROM users WHERE role = ?1 AND id > ?2 ORDER BY id LIMIT ?3` (bound values, never SQL text from a variable) uses the new index (the plan detail names it). Red first: before the migration the plan names another index or the primary key. README (ASD-STE100): an index for a filter that goes with a cursor over `id` must end with `id`; else, after `ANALYZE`, SQLite can pick the `id` index and read each row (measured 92-370 ms, against 3-11 ms with the index that ends with `id`).

- [ ] Red test; migration + schema + list; green; README; commit `core: users(role, id) index; README: an index for a cursor ends with id`.

### Task 28: G125 the call memory limit counts only the call (after G105 merges; merge origin/main first)

(Owner add 2026-12-24. Same group as Tasks 22-25. After the first G118 merge: do not repeat G118's conversion-error fix.)

**Files:** `crates/ferrobase-js/src/engine.rs` (~335 `set_memory_limit` in `Unit::create`, and the call start/end), the setting in `crates/ferrobase/src/server_code_settings.rs` (keep its key; its meaning becomes "memory of one call"), README (server code memory limit part; "The memory limit of server code is not exact"), tests in `crates/ferrobase-js/tests/limits.rs` (or where the memory-limit tests are now).

Controller ruling (name and rule): re-measure after each call. After a runtime loads its packages, it runs a GC, reads its use (`rquickjs` `memory_usage().memory_used_size`), and sets the limit to `loaded + call memory`. At the end of each call on a kept runtime, it runs the GC it already runs (or one), reads the use again, and sets the limit for the next call to `used_now + call memory`. So a lazy chunk that a call loads counts against that call (it must fit in its call memory), and the next call gets its full call memory again. The start log has event `runtime_memory_loaded` with `bytes` (and package count). Owner add (out_of_memory is never seen by JS; G118 R42): measured in TinyCld: in a job, a read inside `try` reaches the memory limit, the `catch` runs with `null` (QuickJS throws null when it cannot allocate the error), the code goes on, the job ends DONE with no job_failed. Fix at the root in Rust, not a JS wrapper: when the allocator refuses (the memory limit is hit), set a flag on the call; the interrupt handler returns "interrupt" at the next check (no `catch` can stop it); at the call's end a set flag makes the result out_of_memory whatever JS returned or caught: the transaction rolls back, a job gets job_failed with code out_of_memory, a hook or route gives its out_of_memory answer, and the runtime is retired. Red tests, each with `try { allocate past the limit } catch (e) { return 'caught' }`: `oom_in_a_job_fails_the_job`, `oom_in_a_hook_fails_the_write`, `oom_in_a_route_answers_out_of_memory`, `oom_in_a_read_result_inside_try_ends_the_call` (TinyCld shape: 300 runs, each 75 results of 500 characters, inside try): each gives out_of_memory, never 'caught', never DONE, and no write of that call is kept. README: an out_of_memory cannot be caught and always ends the call. This replaces test (b) below. Cover all three forms that TinyCld measured, each inside try/catch: (a) many small objects, and a large JSON.parse (today the catch gets null and the call goes on); (b) one 20 MB string or buffer (today it ends with no catch reached); (c) an `InternalError: out of memory` thrown as an Error (see crates/ferrobase-js/src/error.rs). After the fix JS sees none of them: every form ends the call as out_of_memory, with no write kept. Owner add (keep rule): `finish_one` (engine.rs ~1511-1523) keeps a runtime only when `malloc_size <= unit.memory / 2` (~1518), which counts code, so a package with much code (TinyCld's report engine: 7.5 MiB in use) never keeps a runtime. Replace that test with the G125 rule: kept when used-after-GC <= loaded + retained-growth cap. A lazy chunk is code too: when a call loads a new module or chunk (track a count of modules loaded per runtime), the runtime's loaded baseline after that call becomes the used size after GC. Growth from data in calls that load no new module still counts against the cap. Tests: `a_route_that_imports_a_6_mib_chunk_keeps_its_runtime` (same runtime across calls), and the 1 MiB-per-call global test below (retired at the cap). Report how this interacts with G105's idle default. Before numbers (TinyCld, Mac, pin 6fcd7676, 16,384 KiB route call that does nothing, 15 runs each): engine alone (one package, one route) 1,117 KiB used; TinyCld core only 6,106 KiB; core plus one small package 6,160 KiB (core code ~4.9 MiB = 30% of each call). Use them as the before numbers in test (a) and the README; measure the same three shapes on brokkr (Linux) after the change and put both in the README and the report. Confirm in the quickjs source that rquickjs builds (find it: the rquickjs-sys crate source in the cargo registry/vendor dir) that `MALLOC_OVERHEAD` is 8 on Linux and 0 on macOS (QuickJS counts 8 more bytes per allocation on Linux: ~1 MiB less for 100,000 allocations); quote the lines in the report. README: the row count of one call differs between Linux and macOS, and why. Test (a) must pass on both (no OS-specific number in it; the daily macOS CI job covers macOS). Owner conditions (2026-12-24): (1) retained-growth cap = call memory / 4: when the used size after a call is above `loaded + cap`, the runtime is not kept; it is retired the way G105 retires runtimes, and the next call gets a new one (log `runtime_retired_memory` with `used`, `loaded`, `cap`). Test `a_runtime_that_keeps_data_in_globals_is_retired_at_the_growth_cap`: a package that adds 1 MiB to a global each call; assert the runtime is retired once used > loaded + cap and the used size of the runtime never passes loaded + cap + call memory. (2) Measure the GC after each call on brokkr with the G105 burst harness (S1 settle time), before and after; put the numbers in the report. If the GC adds more than 5% to S1 settle, stop and report a cheaper rule (e.g. GC only when used > loaded + cap/2) to the controller before you commit the rule. The README states the rule and the measured empty-app size (measure it in the test run; write the number). Tell the owner the rule name "call memory = the limit above the loaded size".

- [ ] Red tests: `a_large_module_of_package_b_does_not_lower_the_rows_of_package_a` (package A reads N rows in one call near its limit; adding a large module to package B keeps A's call passing — fails today); `a_call_that_runs_out_of_memory_ends_with_out_of_memory` (aligned with G118 ruling R42: out-of-memory stays QuickJS's uncatchable error; do NOT make it catchable. Assert: the call ends with the named error `out_of_memory` reported to the caller and in the log; never `null`, never a second error such as "cannot read property 'message' of null"; a JS `catch` around the allocation does not run — e.g. it would set a KV mark or return a value, and that mark/value is absent). Implement; green.
- [ ] Check G105's place counting (`places_of(memory)`) and the 160 MiB/org figure: say in the report how they change (the place size now = loaded + call memory per runtime), and update README text that names them. Commit.

### Task 29: after hook with one KV write: settle 12-16 s for 2,000 runs (after G105 merges)

(Owner add 2026-12-24, post-G105 group with Tasks 22-25 and 28; same harness.) The G105 S1 gate found: an `after` hook that does one KV write in a transaction makes settle 12-16 s and CPU 18-22 s for 2,000 runs (empty hooks: 0.5 s). Cause unknown (maybe writer contention).

- [ ] Step 1: measure with the G105 `after_burst` harness on brokkr (find it in the merged G105 code: grep `after_burst`); profile the KV-write case (per-run time in writer wait, transaction start/commit, fsync, hook CPU; `perf` if available without sudo, else tracing spans with timings). Write the numbers and the cause in the report.
- [ ] Step 2: if the cause is outside this lane's code or the fix is large (> ~1 day), STOP and report to the controller before you build.
- [ ] Step 3: red test or benchmark gate that shows the cause (a deterministic test of the mechanism where one is possible, e.g. a count of writer round trips or fsyncs per hook write); fix at the cause; before/after numbers of the harness in the report and the commit message body.

### Task 30: an entry file with no export builds when a lazy chunk shares code with it (owner add)

Cause: the package entry is `export * from <entry file>` (crates/ferrobase-build server_module.rs ~1545); BundlerOptions (~2260) leave `preserve_entry_signatures` at Rolldown's `exports-only`, which for an entry with no export is `AllowExtension` (rolldown code_splitting.rs ~844-856), so shared code goes into the entry chunk and the lazy chunk imports `./core.js`; `output_imports` refuses it with `chain: Vec::new()` (~2598). Controller ruling (design): set `preserve_entry_signatures: Strict` (shared code goes to a `<package>_<hash>` chunk; only entries with no export change); the output scan always gives a chain (the source file from the map, else `server/<module>`); an import of an entry module is the internal error `server_bundle_failed`. Red tests: `a_lazy_import_from_an_entry_with_no_export_builds`, `an_import_of_an_entry_module_is_a_fault_of_the_build`; the existing `chain.is_empty()` test changes. Full task text (files, lines, assertions): `.superpowers/sdd/2026-12-24-small-fixes-7/fc-cd.md`, "Task C".

### Task 31: the seed module loads only in the runtimes of a seed run (G125 add; after Task 28)

Controller ruling (design): the generated entry becomes `__registerSeed(() => import(seed))`, so the seed and its imports are a lazy chunk; only a seed pool calls the loader during the package load (new internal native `P.seeded`); top-level seed code still reads no seed value and "default export is not a function" still fails the load. The resolver's `ImportTable::of` shares chunk text as `Arc<str>` instead of a copy per runtime (no deferral). Test: the loaded size of a runtime (`runtime_memory_loaded` of Task 28) does not include the seed's imports. Full task text: `.superpowers/sdd/2026-12-24-small-fixes-7/fc-cd.md`, "Task D".

### Task 32: G126 tuple form of `_exists` with N row fields (owner add; before Task 33)

Fold::exists (crates/ferrobase-data/src/read_fragment.rs) gives the column form to any N >= 1 fields (N = 1 = today's text): up to `MAX_LISTED_VALUES` (64, now counting tuples) an OR of `+r.f COLLATE BINARY IS ?`; above it the tuples are grouped by null pattern, a row value `IN (SELECT value ->> 0, … FROM json_each(?))` per group, each in `IS 1` unless the fields cannot be null. `Fold::tuple_form` replaces `column_form`. Tests: the_rule_keeps_the_plan_of_no_rule for 2 fields with 0, 1, 64, 65 pairs (SEARCH r USING INDEX, no CORRELATED), rule-path rows with nulls, under `_not`, texts that differ only in case. Full text: `.superpowers/sdd/2026-12-24-small-fixes-7/fc-g126.md` Task 1.

### Task 33: G126 (B) SECURITY: a caller expression never runs on a row the rule hides (owner add; names and design sent to the owner before build)

Controller ruling (design, sent to owner): `LIMIT -1` (the existing barrier) on each fragment whose rule is not true when the caller's text can raise an error (`ScanFacts.can_raise`: any function not on the allow-list `TOTAL_SQL_FUNCTIONS`, `LIKE`/`GLOB`/`MATCH`/`REGEXP`, `||`, `->`, `->>`; fail closed: unknown = can raise). A correlated fragment keeps its barrier always. The index under the barrier: a new seek `read.table(c, where)` (`Piece::TableWhere`, wire `{tw:[c,expr]}`) puts bound comparisons inside the barrier; a seek on a field with a field read rule is refused. Tests: the TinyCld attack forms (/Users/nas/code/tinycld-v1-reports/scratch/formula191/run.py, run2.py: 14 forms × 3 index sets, plus the visible-row control that still errors) for the one-field and tuple forms; `each_total_function_never_raises`; canary `the_barrier_is_still_a_barrier_on_the_bundled_sqlite`. README "Hidden rows". Full text: `.superpowers/sdd/2026-12-24-small-fixes-7/fc-g126.md` Task 2 and "Security design (B)".

Owner approval 2026-12-24 with two additions: (1) Structured paths: check every path where a caller other than server code supplies an expression that runs beside a rule fragment — the client filter language of find/subscribe over HTTP and sync, sort, expand filters, aggregate and groupBy, and the json path operators in filters. For each, show from the code that builds it that it cannot raise on a hidden row, or apply the same barrier rule; add one hidden-row error test for each form that the filter language makes possible. These matter more than db.read (a user reaches them directly). (2) The allow-list is security code: each entry of `TOTAL_SQL_FUNCTIONS` has a one-line reason why it cannot raise for any input (watch abs(), printf/format, json functions, char(), zeroblob, CAST to large text, and `%`). The final review checks the list entry by entry. README "Hidden rows" states the rule, the cost (a join by key in a statement that can raise reads the joined table whole), and that a timing channel is not covered.

### Task 34: G129 (PRIVACY) a push device ends with the session that registered it (owner add)

**Files:** `crates/ferrobase-auth/src/schema.rs` (~139 `_push_devices`: add `"session" TEXT NOT NULL` and an index on it; nothing is live, so no backfill: every row has a session), `crates/ferrobase-auth/src/sessions.rs` (~1063 `sign_out_session_revoking` and every other end of a session: sign-out, end from another device, refresh reuse, expiry and the sweep, plus every path that already removes devices — grep `_push_devices` across crates), the device register path (grep the route or primitive that inserts into `_push_devices`), the JS push primitive (`crates/ferrobase-js/src/push*.rs`, `server_module.js`), `client/src/server.d.ts` (~1336-1370), README (~4704 and the push section).

Controller ruling (names): one server-code function in the style of `push.send` (exactly one of `users` and `devices`): `push.removeDevices({ users } | { devices }) -> Promise<{ removed: number }>`; 1 to 500 ids as `send`; refused where `push.send` is refused (not in before/beforeCommit hooks, migration steps). Rules: a device row keeps the session that registered it; each end of that session deletes its device rows in the same transaction as the end; a register call from a session that has already ended is refused (`session_ended`, the existing code). Red tests first: `a_signed_out_session_has_no_device`, `a_session_ended_from_another_device_has_no_device`, `an_expired_session_has_no_device` (expiry and the sweep), `a_refresh_reuse_ends_the_devices_of_the_family` (if reuse ends the session family), `a_device_of_an_ended_session_is_refused`, and after each end a `push.send` to that user reaches no device (stub push service count = 0); `push_remove_devices_removes_by_user_and_by_id`. Owner add: list every path that ends a session in the README and in the tests; a password change by the user is one of them: it ends the other sessions, so it deletes their devices in the same transaction and keeps the device of the session that stays. Red test `a_password_change_removes_the_devices_of_the_other_sessions` (two sessions with a device each; a password change from session A: B's device is gone, A's stays). Remove the README text in "The routes of devices" that says a password change keeps the devices. README: replace the line that says a lost phone whose session ended still gets pushes.

- [ ] Red tests; schema + session ends + register check + removeDevices; green; README + server.d.ts; commit.

### Task 35: G130 (privacy; data loss with no error) a job run again replays a transaction only when its ops are the same (owner add)

**Files:** `crates/ferrobase-data/src/database.rs` (~2905 `transaction_hash` and the job write-key path; `job_write_hash`), `crates/ferrobase-data/src/tx.rs` (the commit of a `db.transaction` in a job run), the job-run diverged state (grep `diverged`, `job_replay_diverged`), README (the job text "Each write of a run has a write key"). Test: crates/ferrobase-data/tests (jobs tests) and crates/ferrobase-js/tests (a job loop through server code).

Rule (owner): a `db.transaction` in a job run is keyed by its place (fixed hash) today; at the first commit, store the hash of the transaction's ops (`job_write_hash` of the ops that it wrote) with its key. On a run again, run the transaction function; if its ops hash equals the stored one, roll it back and give the stored answer; if it differs, it is a divergence: set diverged, log `job_replay_diverged` once, and commit the new work for real, as for a record write. Check it with G118's diverged-run changes (`records: false`, `written_not_sent`) so the two rules stay one rule: merge origin/main first if G118 has merged; else read the G118 branch (/Users/nas/code/ferrobase-g118) and keep the same state names and log. Overlap: g118 changes these write paths — run this task after G118 merges.

- [ ] Red tests: `a_job_loop_cut_at_its_limit_and_run_again_deletes_every_row` (20,000 rows; the loop "read what remains, delete it in a transaction" is cut at its time limit by a test seam, not a sleep; after the run again, 0 rows remain), `a_rerun_that_writes_the_same_ops_does_not_write_twice` (the stored answer comes back; one commit), `a_rerun_with_some_same_and_some_new_transactions` (same ones replay, the first new one diverges, `job_replay_diverged` logged once, all new work committed). Implement; green; README rule; commit.

### Task 36: G131 (security, low) a refresh that returns another user is never used (owner add)

**Files:** `client/src/auth/index.ts` (~630 `bearerForSignOut`, and the refresh path it and every request use), client tests beside the existing auth tests (grep `bearerForSignOut`, `refresh` in client/tests), README (the web auth / sign-out part) and client/README.md if it lists auth errors.

Rule (owner): fix it in the refresh path, not per call. Each refresh knows the user it was started for. If the new token's user is not that user, the client uses the token for no pending request (sign-out, any write, any read); each pending request fails with the named error `user_changed`; the client then acts as signed out for that user (the existing sign-out event). For `signOut`/`signOutAll` the result says that the user's sessions on this browser are already gone and nothing was sent. Red tests: `a_sign_out_after_a_refresh_that_returns_another_user_sends_no_sign_out` (no /sign-out or /sign-out-all request), `a_pending_write_after_a_refresh_to_another_user_fails_with_user_changed` (not sent). README line. Name `user_changed` is the owner's.

### Task 37: G133 field option `maxBytes` for `json` and `text` (owner add; after G118 merges)

**Files:** the schema compiler (schema.rs ~890-1121, where `file` has `maxBytes`; find the crate: grep `maxBytes`), the compiled schema format version and its rules (bump as the rules for a new field option say; grep `formatVersion`), write validation in ferrobase-data (the field checks that run before a hook copy, on every write path: sync frames, HTTP, server db writes, batch records), `client/src` schema types/builders, README (field options; the before-hook cost note).

Rule (owner): null or an integer from 1 to 2^53-1, optional, no default. A json field counts the bytes of its canonical JSON text (use G118's stored text form, `StoredJson::text()`, never a second serialisation), a text field its UTF-8 bytes. Checked in write validation BEFORE any copy into a hook, for create and update on every write path. Refusal: the existing field validation error, naming the field and the bound; no hook runs. Controller ruling (d): an update checks only the fields it writes, so a row whose unchanged field is above a later lower bound is not refused for it — cost if wrong: one check on read of the stored size. Red tests: `a_json_field_above_max_bytes_is_refused_before_any_hook` (256 KiB into 128 KiB with a before hook that counts calls: refused, 0 calls), `a_json_field_at_max_bytes_is_accepted`, the same two for text, `an_update_that_does_not_write_the_field_is_not_checked_against_it`, and one per write path (sync, HTTP, server db write, batch). README: the option, and "a large json value costs hook time in the copy, so set maxBytes on any json field that a before hook reads".

### Task 38: G136 (high) a page load waits for a frame call place before it fails closed (owner add)

**Files:** `crates/ferrobase/src/page_frames.rs` (`frame_policy`: `calls.try_acquire()` ~83; `WebPages` state; new constants beside `FRAME_CALL_PERMITS`), `crates/ferrobase/tests/page_frames.rs`, `README.md` "A page in a frame of another site" (Fail closed list).

Rule (owner): today `try_acquire` gives `'none'` when the 4 places are busy (40 loads at once: 36 empty frames). Now a call that finds no free place waits for one in a bounded queue: at most `FRAME_QUEUE_LEN` waiting calls, each waits at most `FRAME_QUEUE_WAIT`. A call that finds the queue full, or whose wait ends, gives `'none'` (fail closed stays for a real overload) with a rate-limited warn `frame_calls_busy` (use an existing rate-limited log helper if there is one; else at most one line per second, with the count of the skipped lines). No result cache (the answer can depend on the request). The permits stay 4. The queue wait and the place wait of the pool are separate. **Controller ruling:** `FRAME_QUEUE_WAIT` = 1 s (the same as `FRAME_PLACE_WAIT`; 250 ms leaves too small a margin over 40 × 20 ms / 4 = 200 ms on a slow CI machine), `FRAME_QUEUE_LEN` = 64 — cost if wrong: an overloaded page load waits up to 1 s more before `'none'`. Red tests: `forty_page_loads_at_once_all_get_the_answer_of_the_function` (40 concurrent loads, a handler that waits 20 ms, all get its answer); `a_page_load_past_the_queue_wait_gets_none_and_a_log` (hold the 4 places with handlers that wait on a flag; use paused tokio time or a held flag, not a real sleep); `a_page_load_when_the_queue_is_full_gets_none_at_once`. README: the queue, its two bounds, and when `'none'` comes.

### Task 39: G141 (security) a sign-out reads the refresh token before its local delete (owner add)

**Files:** `client/src/auth/index.ts` (`signOut`, `signOutAll`, `readRefresh`, the signed-out step that calls `storage.set(keys.refresh, null)`), `client/src/auth/storage.ts` and `client/src/auth/native.ts` (`secureStorage`, the storage contract), client tests beside the auth and storage tests, README / client/README.md (storage contract, sign-out result).

Seen by TinyCld on an Android emulator 3 of 3 times: signOut and signOutAll start `readRefresh()` (`storage.get`) and do not wait for it; the signed-out step then calls `storage.set(keys.refresh, null)`. With `secureStorage` on Android (react-native-keychain) the delete removes the key while the read still decrypts; the read throws "Empty key extracted!", the server call never goes out, and the session stays valid on the server.

Rule (owner), fix at the root, all three parts:
1. `secureStorage` and the storage contract run the calls of one key in order: a set or delete of a key waits for the running get of that key. A contract test for every storage adapter: a get started before a set returns the old value and never throws.
2. The local sign-out's delete of the refresh token starts after `readRefresh` has ended (it need not wait for the server call).
3. A sign-out whose server call could not go out says so: the result's `server` is an error with code `storage`, never success; nothing is swallowed.

Red test first: a fake storage whose get resolves after a concurrent set reproduces the bug (the server call is missing) before the fix.

## Order notes

- Owner notes 2026-12-24: Task 4 README says origin 'server' no longer matches offboard after hooks. Task 17 release note says a protocol-8 client is refused. Task 15 has a test that the thumb type is image/webp, as the HTTP thumb route. Task 7 covers all four cycle pre-pass sites (enqueue, cronPayloadText, channels.publish, tokens data). Task 26 runs after Task 7.

- Tasks 22-25 start only after G105 merges into main and main is merged into this branch (owner rule).
- Task 21 (OpKind in WriteError) overlaps g118 heavily: merge main before it.
- Source sections: Task 2 = fc-a 2; Task 3 = fc-a 4; Task 4 = fc-a 5; Task 5 = fc-a 6; Task 6 = fc-a 7; Task 7 = fc-a 8; Task 8 = fc-b B4; Task 9 = fc-b B5; Task 10 = fc-b B6; Task 11 = fc-b B9; Task 12 = fc-b B3; Task 13 = fc-b B2; Task 14 = fc-b B7; Task 15 = fc-b B8; Task 16 = fc-b B1; Task 17 = fc-c 9; Task 18 = fc-c 10; Task 19 = fc-c 11; Task 20 = fc-c 12; Task 21 = fc-a 3; Task 22 = fc-c 13; Task 23 = fc-c 14; Task 24 = fc-c 15; Task 25 = fc-c 16

## Hard-to-reverse choices (part A, task names in that part's own numbering)

| Task | New public item | Proposed value |
|---|---|---|
| 2 | Dev guard functions (crate-internal `dev` module) | `guard::check_open`, `guard::protect_open`, `guard::is_file_route`, `DevSite::is_public_file`. These are internal and easy to reverse. The behaviour is public: dev drops CORP and the `Sec-Fetch-Site` 403 for `public/` files and GET/HEAD `/api/files/{id}` and `/api/files/{id}/thumb/{size}`. |
| 3 | `ferrobase_data::OpKind { Read, Write }`; field `WriteError::HookTimeout { limit, op }` | Wire message `the server could not do this read in time` (new). `…write in time` is kept. |
| 5 | `ferrobase_data::WriteSource::Offboard`; the hook ctx value | `ctx.origin === 'offboard'` in `after` hooks of a user delete. TS `HookOrigin` gets `'offboard'`. |
| 6 | Auth error code | `user_referenced`, HTTP 409, message `the user cannot be removed: a row of another collection points to it with a relation of onDelete restrict; delete or change that row first`, detail `{ id }` |
| 7 | Test-support API | `Listener::hold_handshake_place()` (feature `test-support` only). There is no new `ListenError` variant: `ListenError::Handshake` is reused. Debug reasons are `reply_timeout` and `place_timeout`. |
| 8 | none | — |

## Overlap (part A, task names in that part's own numbering) with the other lanes

- **g118 (ferrobase-data write paths, json storage):**
  - Task 3 HIGH: `database.rs` WriteError (920-926) and write-path sites 2660/2684, `tx.rs`, `raw_sql.rs`, `stamp.rs` and `session.rs`, plus about 30 test asserts in `ferrobase-data/tests`.
  - Task 5 LOW: one line at `database.rs:5643` (the offboard publish) and `session.rs` `WriteSource`.
  - Task 6 LOW: only if the red test forces a fix in `database.rs:1757` `sqlite_error`.
- **g123 (server_read.rs / find / get):**
  - Task 3 MEDIUM: `user_read.rs:659,1207` (read-as-user timeouts) and `tx.rs` dispatch of `Find`/`Get`/`Aggregate`.
  - Task 3 also adds `TxRequest::op_kind()` in `session.rs`.
  - Task 3 does not touch `server_read.rs`; check that it does not build its own `HookTimeout` (`grep -n HookTimeout crates/*/src/server_read.rs`). It had none at 218d37c0e.
- **rawvalue-guard (every serde_json parse site):** no task adds or changes a serde_json parse. Task 5 edits `after.rs`/`lease.rs`, which build JSON (`serde_json::to_value`/`json!`) beside the parse sites. Task 8 is JS only.
- **shards-9-3 (router):**
  - Task 2 edits the dev server router (`crates/ferrobase/src/dev/session.rs:2145-2162`). That is not the serve/shards router; flag it only if shards-9-3 also edits `dev/session.rs` or `files_http.rs` routes.
  - Task 6 touches no router.
- **No overlap:** Task 4 (README/docs), Task 7 (ferrobase-listen only).

## Hard-to-reverse choices (part B, task names in that part's own numbering)

| Item | Proposed value | Reason |
|---|---|---|
| New dependency | `psl` crate (MIT OR Apache-2.0; list compiled in) | One crate, no network, no runtime file; confirm licence/version at add |
| Export | `isSameSite(origin: string): boolean` | Binding name |
| Export | `isAllowedFrameOrigin(origin: string): boolean` | Binding name; same Rust rule as the header |
| Export | `publicUrl(): string \| null` (function; `https://host/` form) | Binding says `publicUrl()`; stored form of `http.publicUrl` |
| Log reasons | `frame_origin_same_site`, `frame_origin_insecure`, `frame_origin_no_public_url`, `frame_origin_invalid` in `frame_ancestors_failed` lines | Named, greppable, fit the existing line |
| Pool settings | `PoolSettings::public_url: Option<Url>`, `PoolSettings::development: bool` | Per pool, no process-wide state |
| Option key | `jobs.enqueue(..., { package })` | Package names hold `/`; job names do not |
| Log event | `job_enqueued_cross` (info) | "Audited" with no schema change |
| Routes | `POST /_test/jobs-drain {withinMs}` → `{now, rounds}`; `POST /_test/jobs-list {}` → `{jobs:[{id,name,package,attempt,nextRunAt,key}], more}` | Binding names; small answers |
| Error code | `drain_limit` (409) | Bounded loop |
| Client API | `server.jobs.drain({ withinMs })`, `server.jobs.list()` | Binding |
| Option key | `kv.limit({ ..., cost })` 0..=1,000,000 | Binding; same bound as `max` |
| Option key | `push.send({ ..., tag })` 1-64 printable ASCII; refused with no title/body | Binding; FCM would drop it silently |
| Return shape | `push.send` → `{ sent, failed, disabled, devices: [{ id, user, platform, result: 'sent'\|'failed'\|'gone', reason, disabled }] }` | Counts unchanged; per-device list for cleanup and counting |
| Rust API | `AppPushCounts` gains `devices: Vec<AppPushDevice>` (no longer `Copy`); `push_disable` returns ids | Rust packages see the same result |
| Option key | `jobs.define(..., { concurrency })` 1..=1000, default none | Binding; default keeps behaviour |
| Option key / shape | `files.get(id, { thumb: 'WxH' })` → `{ file: {..., type: 'image/webp', size: <thumb bytes>}, body }` | `file` describes `body`, ready for a route `Response` |
| Rust trait | `ferrobase_js::AppThumbs` + `Pool::attach_thumbs` | Same attach pattern as files/mail/push |
| Error code / event | `job_end_failed` (event; 500 code of `/_test/jobs-idle`) | Named, reported failure |
| Control trait | `Control::jobs_idle` returns `Result<(), UserRefusal>`; new `jobs_drain`, `jobs_list` | Public trait (test-server release build); one change |

## Size/blockers (part B, task names in that part's own numbering)

- B8 (G119) is the largest: ~1-1.5 days. The thumbnail work lives in the `ferrobase` crate behind HTTP `Response` errors; it needs a typed-error split of `thumbs_http.rs`, a new trait in ferrobase-js, and one shared `ThumbWork` passed to `Services`, `instance.rs` and the dev session. Not blocked.
- B1 (G99/G113) ~1 day: new crate + plumbing of the public URL into every pool start; needs network on brokkr for the first cargo fetch of `psl` (buri-run). The "dev error" wording is ambiguous (dev calls no frame function); ruled as `error` level on `dev`/`test-server` pools — say so to the owner if that is wrong.
- B7 (G111) ~1 day: claim SQL + runner bookkeeping + the no-spin wait.
- B2, B3, B6, B9 ~0.5-1 day each; B4, B5 ~0.5 day or less.
- B2 must run after plan Task 8 (same `enqueue` function).
- No item is blocked.

## Overlap (part B, task names in that part's own numbering)

- **g118 (ferrobase-data write paths, json storage):** g118 has uncommitted edits in `crates/ferrobase-js/src/server_module.js`, `crates/ferrobase-js/src/primitives.rs`, `crates/ferrobase-data/src/tx.rs`, `crates/ferrobase-data/src/database.rs`, `client/src/server.d.ts`, and `Cargo.lock`/`Cargo.toml`. B2 (primitives `enqueue` arm, `serve_parsed`), B4 (`kv_of`, `kvLimit`), B7 (`database.rs` claim), B9 (`database.rs` seam), B1 (`server_module.js` export list, `Cargo.lock`) touch the same files; expect text conflicts, not logic conflicts (kv/jobs are not the record write path). B4's `kv.rs` is not in g118's list.
- **g123 (server_read.rs/find/get):** edits `crates/ferrobase-data/src/database.rs` and `tx.rs`. B7/B9 add small functions in `database.rs`; no shared logic. None of my tasks touch `server_read.rs`.
- **rawvalue-guard (serde_json parse sites):** edits `Cargo.lock`, `crates/ferrobase/src/files_http.rs`, `crates/ferrobase/src/push_http.rs`, and Cargo.toml of ferrobase/auth/sync. B8 edits `files_http.rs` (`FileService::new`/`with_thumbs`); B1 adds a crate to `Cargo.lock`. New JSON parse sites in my tasks (B3 route bodies via `Json<..>`, B5/B6 push request parse in `push.rs`, B8 `files.rs` request) should follow whatever parse guard that lane adds.
- **shards-9-3 (router crate):** edits `crates/ferrobase-router/*` and `crates/ferrobase/src/rust_runtime.rs`, `Cargo.lock`. No task here edits the router crate; only `Cargo.lock` (B1).
- **G105 (server QuickJS runtime/pool/limits, branch in /Users/nas/code/ferrobase-g105):** changes `crates/ferrobase-js/src/{pool.rs (PoolSettings: always_reuse_runtimes), runtime.rs, shared.rs, engine.rs, call.rs, lease.rs}`, `crates/ferrobase/src/{server_code_settings.rs, test_server.rs, backend.rs, app.rs, seed_run.rs, operation/*}`, `client/src/testing.ts`, `client/tests/testing.test.ts`, `crates/ferrobase/tests/test_server.rs`, README, `client/README.md`. Conflicts: B1 (`PoolSettings`, `pool_for` in `server_code_settings.rs`, `runtime.rs` `State`/`set_natives`), B3 and B9 (`test_server.rs` Control/handlers, `testing.ts`, `tests/test_server.rs`, `client/README.md`), B2 (`lease.rs`), B7 (`table.rs`/`runtime.rs` register read). Land these after G105 or rebase carefully; the PoolSettings field additions merge mechanically.
- **Within this plan:** B2 and Task 8 edit `enqueue` (server_module.js 888-921). B3 and B9 both change `Control::jobs_idle`/the stub `Control` in `tests/test_server.rs` and `testing.ts` `jobs`: do B3 and B9 in one order (B9 first: it changes the `jobs_idle` signature). B5 and B6 both edit `push.rs`/`push_service.rs`/`web/push.js`/`PushSendOptions`: run in sequence. G88 (durable after hooks, not on main) extends the same job End path as B9 for `after` rows.

## Hard-to-reverse choices (part C, task names in that part's own numbering)

- Protocol 9, `MIN_PROTOCOL_VERSION` 9 (G64) — precedent: each bump moved both; a protocol-8 client is refused.
- Frames `watch`, `unwatch`, `watching` (with `refused[]`), `changed` (with `collections[]`) — wire names; same style as `chsub`/`chready`.
- `MAX_WATCH_NAMES = 64`; a watch counts in `MAX_SUBSCRIPTIONS` — a lower cap later breaks clients.
- Client API `connection.watch(collections, { onChange, onRefused?, onError? }) → () => void` — mirrors `channel()`/`subscribe()`.
- Server code `hooks.build(handler)`, ctx `{ db, buildId, previousBuildId, package }` (G67) — registration like `jobs.define`, no build-tool change.
- Table `_build_runs(package PK, build_id, done_at)` (G67) — the done-mark, committed with the work.
- G67 failure = log and serve (no stop) — reversible in code but a contract.
- Globals `WritableStream`, `TransformStream`, `pipeThrough`, `CompressionStream` with formats `deflate-raw`, `deflate`, `gzip` — web standard names.
- `limit_exceeded` at 17 compressors per call (G65b) — same number as outgoing streams.
- Dependency edge `ferrobase-js → flate2` (workspace pin `=1.1.11`, `zlib-rs`) — already in `Cargo.lock`; no new crate.
- Span field `cpu_us` on hook spans (G115c) — log consumers read it.
- Setting `serverCode.transactionWallLimitMs` / `--transaction-wall-limit-ms`, default 3 s, and limit name `db_transaction_wall` (G112) — new public key and error reason.

## Size/blockers (part C, task names in that part's own numbering)

- G64 (Tasks 9-10): about 1.5 days (server + client + docs). Not blocked.
- G65 (Tasks 11-12): about 2-3 days; 11 is the large part (WHATWG `WritableStream`/`TransformStream`/`pipeTo` close/abort/cancel propagation). Not blocked.
- G67 (Task 13): about 2 days (new registration kind through table/engine/shared/pool, a new table, three call sites in the binary). Owner input wanted on two rulings: fail-open vs fail-closed, and no request gate in live operations.
- G115a: < 0.5 day, after plan Task 8. G115b/c: about 1 day, blocked on G105 merge.
- G112 (Task 16): about 2 days, blocked on G105 merge; needs the controller to confirm the 3 s backstop.

## Overlap (part C, task names in that part's own numbering)

- g118 (ferrobase-data write paths, json storage): G67 adds `TxRequest::BuildDone` and a DDL at `Database::open` (`database.rs:4507-4538`); G112 changes `tx.rs::serve_transaction`, `Deadline`, `progress.rs`. G120 (queued after G118) owns the `before` hook input in `lease.rs::input_text` — Task 15 touches only the beforeCommit parse and the span, not `input_text`.
- g123 (`server_read.rs`, find/get, text max length): no file in common found.
- rawvalue-guard (serde_json parse sites): G64 adds serde frames in `protocol.rs` (`ClientMessage` strict parse); G115a changes the `enqueue` parse in `primitives.rs:696-709`; G67 adds a primitive op. Each new parse site must follow that lane's rule.
- shards-9-3 (router crate): none. G67 runs inside `start`, which shard open uses (`shard/mod.rs:877`, :1397), with no router change.
- G105: Task 16 (G112) depends on `pool.rs:480/:893` `writer_hold`, `shared.rs:1916-1930` hold start/release, `runtime.rs:629` `Control::writer_hold`, `engine.rs:1133` start gate and the turn CPU read. Task 15 depends on the call start in `engine.rs` (G105 changed `start_shared`/`load_call`/`run_turn`) and `lease.rs` (G105 +4 lines). Task 13 adds a `TopTarget` in `shared.rs` and a pool method in `pool.rs`, both heavily changed by G105: rebase after G105. Task 12 adds natives in `runtime.rs` (G105 +181 lines there): minor.
- This plan: Task 3 (op kind on `HookTimeout`) and Task 16 both change `WriteError::HookTimeout` construction in `tx.rs`; Task 8 and Task 14 change the same `enqueue` function (14 after 8).

